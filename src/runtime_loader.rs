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
use std::path::PathBuf;

use godot::classes::file_access::ModeFlags;
use godot::classes::{FileAccess, Node, ProjectSettings, RefCounted};
use godot::global::Error as GError;
use godot::prelude::*;

use crate::colliders::ColliderSpec;
use crate::compile::{compile_mog, CompileErr, CompileOptions};
use crate::godot_paths::globalize_godot_uris;
use crate::scene_build::{build_scene_from_glb, BuiltScene, SceneBuildOptions};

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
    base: Base<RefCounted>,
}

#[godot_api]
impl MogLoader {
    /// Load a `.mog` file from a Godot path (`res://` or `user://`) and
    /// return the compiled scene root. Returns `null` on failure; errors
    /// are printed to the Output panel.
    #[func]
    fn load_path(&self, path: GString) -> Option<Gd<Node>> {
        load_from_path(path, self.colliders_enabled, self.bundle_imposter)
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
        )
    }
}

fn load_from_path(
    source_file: GString,
    colliders_enabled: bool,
    bundle_imposter: bool,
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

    load_from_source(&src, &base_path_str, colliders_enabled, bundle_imposter)
}

fn load_from_source(
    source: &str,
    base_path: &str,
    colliders_enabled: bool,
    bundle_imposter: bool,
) -> Option<Gd<Node>> {
    let base_path_buf = if base_path.is_empty() {
        None
    } else {
        Some(PathBuf::from(base_path))
    };

    let source = globalize_godot_uris(source);

    let compile_options = CompileOptions { bundle_imposter };
    let compiled = match compile_mog(&source, base_path_buf.as_deref(), compile_options) {
        Ok(ok) => {
            for w in &ok.warnings {
                godot_warn!("godot_mog [{}]: {}", w.code, w.message);
            }
            ok
        }
        Err(CompileErr { stage, diagnostics, message }) => {
            godot_error!("godot_mog: {} failed: {}", stage, message);
            for d in &diagnostics {
                godot_error!("  [{}] {}", d.code, d.message);
            }
            return None;
        }
    };

    let empty: HashMap<i32, ColliderSpec> = HashMap::new();
    let colliders = if colliders_enabled { &compiled.colliders } else { &empty };

    let built = match build_scene_from_glb(
        &compiled.glb,
        SceneBuildOptions {
            base_path: base_path_buf.as_deref(),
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
