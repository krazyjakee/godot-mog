//! Runtime API for compiling `.mog` source into a live scene `Node`.
//!
//! Unlike [`crate::import_plugin`], this path has nothing to do with the
//! editor — it's exposed to GDScript as a `RefCounted` class so games can
//! load `.mog` files at runtime:
//!
//! ```gdscript
//! var loader := MogLoader.new()
//! var scene := loader.load_path("res://my.mog")
//! if scene:
//!     add_child(scene)
//! ```
//!
//! Compilation is synchronous and can be slow for CSG-heavy `.mog` files
//! (Manifold isn't free). Call it off the main thread if you care about
//! frame pacing — gdext is built with `experimental-threads`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use godot::classes::file_access::ModeFlags;
use godot::classes::{FileAccess, Node, ProjectSettings, RefCounted};
use godot::global::Error as GError;
use godot::prelude::*;
use mogen_core::Diagnostic;
use rayon::prelude::*;

use crate::colliders::ColliderSpec;
use crate::compile::{CompileErr, CompileOk, CompileOptions};
use crate::compile_cache::{compile_mog_cached, scene_cache_key};
use crate::godot_paths::globalize_godot_uris;
use crate::scene_build::{build_scene_from_glb, BuiltScene, SceneBuildOptions};
use crate::scene_cache;

// `tool`: without it the editor hands out a *placeholder* MogLoader whose
// `#[func]` methods can't be called ("Cannot call GDExtension method bind
// '...' on placeholder instance"). @tool scripts that compile .mog in the
// editor (e.g. a procedural Building node) need the real class there too.
#[derive(GodotClass)]
#[class(tool, init, base = RefCounted)]
pub struct MogLoader {
    /// When `true` (the default), any `collider="aabb"` annotations and any
    /// `building`-auto-tagged trimesh colliders ride through as
    /// `StaticBody3D` + `CollisionShape3D` pairs under the matching node.
    /// Set to `false` for visual-only loads (faster, smaller scene tree).
    #[var]
    #[init(val = true)]
    colliders_enabled: bool,
    /// When `true`, the compiled GLB carries an MSFT_lod chain plus a
    /// billboard-quad imposter (tagged `"imposter"` at scene root). The
    /// post-import in `scene_build` rebinds the imposter to the addon's
    /// yaw-grid shader; consumers find it via `MogImposter.find_in(...)`.
    /// Off by default — imposter generation is a measurable cost and only
    /// pays off for distant / scattered content.
    #[var]
    #[init(val = false)]
    bundle_imposter: bool,
    /// Absolute filesystem path of a directory used to cache compiled GLBs
    /// (keyed by content hash of the source + flags). Empty string disables
    /// caching — every compile goes through mogen-export fresh. Set this
    /// once at startup, typically to the globalized `user://godot_mog_cache`.
    ///
    /// Cache hits skip the entire mogen pipeline (parse → validate → CSG
    /// → imposter bake) and just re-extract colliders from the cached GLB.
    /// For CSG-light, imposter-heavy sources (procedural buildings) this is
    /// the difference between a 500 ms compile and a sub-millisecond load.
    #[var]
    #[init(val = GString::new())]
    cache_dir: GString,
    base: Base<RefCounted>,
}

#[godot_api]
impl MogLoader {
    /// Emitted during `load_sources_parallel` at phase boundaries and per
    /// assembled item, so GDScript can drive a determinate loading bar.
    ///
    /// `phase` is one of:
    /// - `"scene_load"` — fired once after the batch scene-cache lookup.
    ///   `current` = number of `.scn` cache hits, `total` = batch size.
    /// - `"compile"`    — fired once before and once after the parallel
    ///   GLB compile (`current` = 0 / `n_misses` respectively).
    /// - `"assemble"`   — fired once per assembled scene; `current` is the
    ///   running count of assemblies completed, `total` is the number of
    ///   sources that needed assembly (NOT the original batch size).
    ///
    /// Because `load_sources_parallel` blocks the main thread, the signal
    /// observer cannot redraw the UI between emissions inside a single
    /// call. To get a live-updating bar, split the batch into smaller
    /// chunks on the GDScript side and await `process_frame` between them.
    #[signal]
    fn batch_progress(current: i64, total: i64, phase: GString);

    /// Load a `.mog` file from a Godot path (`res://` or `user://`) and
    /// return the compiled scene root. Returns `null` on failure; errors
    /// are printed to the Output panel.
    #[func]
    fn load_path(&self, path: GString) -> Option<Gd<Node>> {
        load_from_path(
            path,
            self.colliders_enabled,
            self.bundle_imposter,
            cache_dir_opt(&self.cache_dir),
        )
    }

    /// Compile `.mog` source text directly. `base_path` is the absolute
    /// filesystem directory used to resolve `use "…"` imports and
    /// `texture = "…"` paths; pass an empty string to disable resolution
    /// (sources that don't reference external files will still work).
    #[func]
    fn load_source(&self, source: GString, base_path: GString) -> Option<Gd<Node>> {
        load_from_source(
            &source.to_string(),
            &base_path.to_string(),
            self.colliders_enabled,
            self.bundle_imposter,
            cache_dir_opt(&self.cache_dir),
        )
    }

    /// Batch + parallel variant of `load_source`. Compiles every source on
    /// a Rayon thread pool (mogen DSL → CSG → GLB is pure CPU and `Send`),
    /// then assembles the Godot scene tree for each result serially on the
    /// main thread (mandatory — Godot `Node` construction is not thread-safe).
    ///
    /// Returns an Array with one entry per source, in the same order:
    /// `Node` on success, `null` on failure (errors are logged per source so
    /// one bad source doesn't fail the whole batch).
    ///
    /// Use this when you have N sources to compile up-front (e.g. spawning
    /// 27 buildings at level load) — near-linear speedup vs calling
    /// `load_source` in a loop, dominated by the longest single compile.
    #[func]
    fn load_sources_parallel(&mut self, sources: PackedStringArray, base_path: GString) -> Array<Variant> {
        let colliders_enabled = self.colliders_enabled;
        let bundle_imposter = self.bundle_imposter;
        let cache_dir = cache_dir_opt(&self.cache_dir);
        // Build a closure the inner function can call without holding the
        // signal handle across thread boundaries — emission only ever
        // happens on the main thread between phases.
        let base = self.base().clone();
        let emit = |current: i64, total: i64, phase: &str| {
            let loader: Gd<MogLoader> = base.clone().cast();
            loader.signals().batch_progress().emit(current, total, &GString::from(phase));
        };
        load_from_sources_parallel(
            sources,
            &base_path.to_string(),
            colliders_enabled,
            bundle_imposter,
            cache_dir,
            &emit,
        )
    }
}

/// Translate the `GString` cache_dir property into an `Option<PathBuf>` for
/// the cache layer. Empty string disables the cache entirely; non-empty
/// is treated as an absolute filesystem path (callers globalize `user://`
/// or similar before assignment).
fn cache_dir_opt(s: &GString) -> Option<PathBuf> {
    let s = s.to_string();
    if s.is_empty() { None } else { Some(PathBuf::from(s)) }
}

fn load_from_path(
    source_file: GString,
    colliders_enabled: bool,
    bundle_imposter: bool,
    cache_dir: Option<PathBuf>,
) -> Option<Gd<Node>> {
    let source_str = source_file.to_string();

    let Some(file) = FileAccess::open(&source_file, ModeFlags::READ) else {
        let open_err = FileAccess::get_open_error();
        godot_error!("godot_mog: failed to open {}: {:?}", source_str, open_err);
        return None;
    };
    let src = file.get_as_text().to_string();
    let read_err = file.get_error();
    if read_err != GError::OK {
        godot_error!("godot_mog: failed to read {}: {:?}", source_str, read_err);
        return None;
    }

    // The DSL resolves `use "…"` and `texture = "…"` relative to the source
    // file's directory. Godot gives us a `res://` path; convert to an
    // absolute filesystem path via ProjectSettings so `FsLoader` can hit it.
    let abs_source = ProjectSettings::singleton()
        .globalize_path(&source_file)
        .to_string();
    let base_path_str = PathBuf::from(&abs_source)
        .parent()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();

    load_from_source(&src, &base_path_str, colliders_enabled, bundle_imposter, cache_dir)
}

fn load_from_source(
    source: &str,
    base_path: &str,
    colliders_enabled: bool,
    bundle_imposter: bool,
    cache_dir: Option<PathBuf>,
) -> Option<Gd<Node>> {
    let base_path_buf = if base_path.is_empty() {
        None
    } else {
        Some(PathBuf::from(base_path))
    };

    let options = CompileOptions { bundle_imposter };
    let key = cache_dir
        .as_deref()
        .map(|_| scene_cache_key(source, options, colliders_enabled));

    // Scene cache: hand a fully-instantiated PackedScene back if available.
    // This skips both compile and Godot's glTF importer.
    if let (Some(cd), Some(k)) = (cache_dir.as_deref(), key.as_deref()) {
        if let Some(node) = scene_cache::try_load_scene(cd, k) {
            return Some(node);
        }
    }

    let compiled = match compile_one(
        source,
        base_path_buf.as_deref(),
        bundle_imposter,
        cache_dir.as_deref(),
    ) {
        Ok((ok, _hit)) => ok,
        Err(()) => return None,
    };

    let node = assemble_scene(compiled, base_path_buf.as_deref(), colliders_enabled)?;

    // Best-effort: write the assembled tree back to the scene cache so the
    // next load goes straight through `try_load_scene`. Only do this when
    // the caller supplied a cache dir.
    if let (Some(cd), Some(k)) = (cache_dir.as_deref(), key.as_deref()) {
        let _ = scene_cache::save_scene(cd, k, &node);
    }
    Some(node)
}

/// Pure-Rust compile phase. Splits out of `load_from_source` so it can run
/// on a worker thread (no Godot types touched). Errors / warnings are NOT
/// emitted here — caller is expected to drain `CompileOk::warnings` and act
/// on any `Err` it gets back, since `godot_warn!` / `godot_error!` are only
/// safe from the main thread.
///
/// Second tuple element is `true` on cache hit, `false` on miss / cache
/// disabled. Callers in the batch path aggregate this for telemetry.
fn compile_one(
    source: &str,
    base_path: Option<&Path>,
    bundle_imposter: bool,
    cache_dir: Option<&Path>,
) -> Result<(CompileOk, bool), ()> {
    let source = globalize_godot_uris(source);
    match compile_mog_cached(&source, base_path, CompileOptions { bundle_imposter }, cache_dir) {
        Ok(pair) => Ok(pair),
        Err(CompileErr { stage, diagnostics, message }) => {
            // Safe — caller invokes us on the main thread for the single-load
            // path; in the parallel path we'd surface diagnostics differently.
            // Both paths re-route through here for the single case, so log here.
            godot_error!("godot_mog: {} failed: {}", stage, message);
            for d in &diagnostics {
                godot_error!("  [{}] {}", d.code, d.message);
            }
            Err(())
        }
    }
}

/// Main-thread phase: turn a `CompileOk` GLB blob into a Godot scene tree.
/// Mandatory on the main thread because Godot Node construction is not
/// thread-safe under `experimental-threads`.
fn assemble_scene(
    compiled: CompileOk,
    base_path: Option<&Path>,
    colliders_enabled: bool,
) -> Option<Gd<Node>> {
    for w in &compiled.warnings {
        godot_warn!("godot_mog [{}]: {}", w.code, w.message);
    }

    let empty: HashMap<i32, ColliderSpec> = HashMap::new();
    let colliders = if colliders_enabled { &compiled.colliders } else { &empty };

    let built = match build_scene_from_glb(
        &compiled.glb,
        SceneBuildOptions {
            base_path,
            transmissive_materials: &compiled.transmissive_materials,
            colliders,
        },
    ) {
        Ok(b) => b,
        Err(e) => {
            godot_error!("godot_mog: scene assembly failed: {:?}", e);
            return None;
        }
    };

    let BuiltScene { root, .. } = built;
    Some(root)
}

/// Compile every source in parallel, then assemble each scene serially on
/// the main thread. Order is preserved. A `null` in slot i means that
/// source failed to compile or assemble (logged via godot_error!).
///
/// Layered cache: scene cache (instantiated PackedScene .scn) is checked
/// first per source on the main thread; misses fall through to the
/// parallel compile cache (GLB bytes), then to mogen compile. On miss,
/// the freshly assembled scene is written back to both caches so the next
/// run hits at the scene-cache layer and skips the entire pipeline.
fn load_from_sources_parallel(
    sources: PackedStringArray,
    base_path: &str,
    colliders_enabled: bool,
    bundle_imposter: bool,
    cache_dir: Option<PathBuf>,
    emit_progress: &dyn Fn(i64, i64, &str),
) -> Array<Variant> {
    let base_path_buf = if base_path.is_empty() {
        None
    } else {
        Some(PathBuf::from(base_path))
    };

    // Snapshot the GStrings into owned Strings so the worker threads don't
    // share any non-Send Godot types. PackedStringArray itself isn't Send.
    let owned_sources: Vec<String> = (0..sources.len())
        .map(|i| sources.get(i).map(|s| s.to_string()).unwrap_or_default())
        .collect();

    let base_path_ref = base_path_buf.as_deref();
    let cache_dir_ref = cache_dir.as_deref();
    let options = CompileOptions { bundle_imposter };
    let n_sources = owned_sources.len();

    let mut out: Array<Variant> = Array::new();
    out.resize(n_sources, &Variant::nil());

    // --- Scene-cache phase: batch-load every assembled .scn in parallel. ---
    let all_keys: Vec<String> = if cache_dir_ref.is_some() {
        owned_sources
            .iter()
            .map(|s| scene_cache_key(s, options, colliders_enabled))
            .collect()
    } else {
        vec![String::new(); n_sources]
    };
    let loaded_scenes: Vec<Option<Gd<Node>>> = if let Some(cd) = cache_dir_ref {
        scene_cache::try_load_scenes_batch(cd, &all_keys)
    } else {
        (0..n_sources).map(|_| None).collect()
    };

    let mut scene_hits: usize = 0;
    let mut needs_compile: Vec<(usize, String)> = Vec::with_capacity(n_sources);
    let mut compile_keys: Vec<String> = Vec::with_capacity(n_sources);
    for (i, scene_opt) in loaded_scenes.into_iter().enumerate() {
        if let Some(node) = scene_opt {
            out.set(i, &node.to_variant());
            scene_hits += 1;
        } else {
            needs_compile.push((i, owned_sources[i].clone()));
            compile_keys.push(all_keys[i].clone());
        }
    }
    emit_progress(scene_hits as i64, n_sources as i64, "scene_load");

    if needs_compile.is_empty() {
        return out;
    }

    // --- Compile phase: parallel GLB build for everything that missed. ---
    enum CompileSlot {
        Ok { compiled: CompileOk },
        Err { stage: &'static str, message: String, diagnostics: Vec<Diagnostic> },
    }
    let n_misses = needs_compile.len() as i64;
    emit_progress(0, n_misses, "compile");
    let compile_results: Vec<CompileSlot> = needs_compile
        .par_iter()
        .map(|(_, src)| {
            let src = globalize_godot_uris(src);
            match compile_mog_cached(&src, base_path_ref, options, cache_dir_ref) {
                Ok((compiled, _hit)) => CompileSlot::Ok { compiled },
                Err(CompileErr { stage, diagnostics, message }) => {
                    CompileSlot::Err { stage, message, diagnostics }
                }
            }
        })
        .collect();
    emit_progress(n_misses, n_misses, "compile");

    // --- Assemble phase: main-thread Godot scene build + scene-cache write. ---
    let mut assembled_count: i64 = 0;
    for (slot_idx, slot) in compile_results.into_iter().enumerate() {
        let (out_idx, _src) = &needs_compile[slot_idx];
        let assembled = match slot {
            CompileSlot::Ok { compiled } => {
                assemble_scene(compiled, base_path_ref, colliders_enabled)
            }
            CompileSlot::Err { stage, message, diagnostics } => {
                godot_error!("godot_mog[{}]: {} failed: {}", out_idx, stage, message);
                for d in &diagnostics {
                    godot_error!("  [{}] {}", d.code, d.message);
                }
                None
            }
        };
        if let Some(node) = assembled {
            if let Some(cd) = cache_dir_ref {
                let k = &compile_keys[slot_idx];
                if !k.is_empty() {
                    let _ = scene_cache::save_scene(cd, k, &node);
                }
            }
            out.set(*out_idx, &node.to_variant());
        }
        assembled_count += 1;
        emit_progress(assembled_count, n_misses, "assemble");
    }
    out
}
