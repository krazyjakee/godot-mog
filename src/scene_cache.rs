//! Main-thread cache layer that sits on top of [`crate::compile_cache`].
//!
//! Where `compile_cache` caches the GLB bytes (skipping the mogen pipeline
//! on hit), this layer caches the **assembled Godot scene** as a binary
//! `.scn` resource — skipping `GltfDocument::generate_scene`, the importer-
//! mesh conversion, the collider walk, the transmission patch, and the
//! imposter material rebind on hit. Together they collapse a ~1s
//! per-building cold compile+assemble into a ~ms per-building
//! `ResourceLoader::load` + `PackedScene::instantiate`.
//!
//! The save path is necessarily main-thread (Godot resource creation), so
//! this lives in its own module rather than sharing a file with
//! `compile_cache`. The two caches use the same blake3 key (`compile_cache::
//! cache_key`) so they invalidate atomically when the source changes.

use std::path::{Path, PathBuf};

use godot::classes::{Node, PackedScene, ResourceLoader, ResourceSaver};
use godot::global::Error as GError;
use godot::prelude::*;

/// Resolve the on-disk path for a given cache key. Layout:
///   {cache_dir}/{key}.scn  — assembled PackedScene
///   {cache_dir}/{key}.mgc  — compiled GLB envelope (managed by compile_cache)
fn scene_cache_path(cache_dir: &Path, key: &str) -> PathBuf {
    cache_dir.join(format!("{key}.scn"))
}

/// Try to load and instantiate a cached scene for `key`. Returns `None` if
/// the cache file doesn't exist or fails to load (which is non-fatal — the
/// caller falls back to compile + assemble).
///
/// The returned `Node` is a fresh instance — safe to add to the scene tree
/// and modify; the underlying PackedScene resource is shared but
/// `instantiate()` deep-copies the node hierarchy.
pub fn try_load_scene(cache_dir: &Path, key: &str) -> Option<Gd<Node>> {
    let path = scene_cache_path(cache_dir, key);
    if !path.exists() {
        return None;
    }
    // ResourceLoader speaks Godot path strings (res:// or absolute) — we
    // already have an absolute filesystem path from the caller globalizing
    // the user:// dir, so pass it through.
    let path_g: GString = GString::from(path.to_string_lossy().as_ref());
    let resource = ResourceLoader::singleton().load(&path_g)?;
    let packed = resource.try_cast::<PackedScene>().ok()?;
    if !packed.can_instantiate() {
        return None;
    }
    packed.instantiate()
}

/// Batch-load N cached scenes using Godot's threaded loader so disk I/O
/// and resource deserialisation overlap across worker threads. `keys[i]`
/// is the cache key for output slot `i`; the returned vector mirrors that
/// indexing — `Some(node)` on cache hit, `None` on miss (file absent, load
/// failed, or resource isn't a PackedScene).
///
/// `instantiate()` is necessarily sequential (Godot Node construction is
/// main-thread-only) but each call is fast; the parallel win is in the
/// `load_threaded_request` / `load_threaded_get` pair which Godot's
/// loader thread pool services concurrently.
pub fn try_load_scenes_batch(cache_dir: &Path, keys: &[String]) -> Vec<Option<Gd<Node>>> {
    let mut out: Vec<Option<Gd<Node>>> = (0..keys.len()).map(|_| None).collect();
    if keys.is_empty() {
        return out;
    }

    // Build (path, on_disk) pairs. Skip keys whose .scn isn't on disk so
    // we don't queue a guaranteed-to-fail load.
    let mut paths: Vec<Option<GString>> = Vec::with_capacity(keys.len());
    for k in keys {
        let p = scene_cache_path(cache_dir, k);
        if p.exists() {
            paths.push(Some(GString::from(p.to_string_lossy().as_ref())));
        } else {
            paths.push(None);
        }
    }

    // Phase 1: fire every load_threaded_request. Godot adds them to its
    // loader pool; multiple requests for distinct paths run concurrently.
    let mut loader = ResourceLoader::singleton();
    for path_opt in &paths {
        if let Some(p) = path_opt {
            let _ = loader.load_threaded_request(p);
        }
    }

    // Phase 2: collect results. load_threaded_get blocks until the named
    // path is ready, so iterating in order is fine — the loader's already
    // working on the others in parallel.
    for (i, path_opt) in paths.iter().enumerate() {
        let Some(path) = path_opt else { continue };
        let Some(resource) = loader.load_threaded_get(path) else { continue };
        let Ok(packed) = resource.try_cast::<PackedScene>() else { continue };
        if !packed.can_instantiate() {
            continue;
        }
        out[i] = packed.instantiate();
    }
    out
}

/// Pack `root`'s entire subtree to a PackedScene and write it to
/// `{cache_dir}/{key}.scn`. Best-effort: any failure (pack error, write
/// error) is logged at most once at the call site, never propagated.
///
/// CRITICAL: PackedScene only serializes nodes whose `owner` is the
/// packed root. The mog node tree comes out of `build_scene_from_glb`
/// with unset owners (matching glTF import behaviour), so we set owners
/// recursively on the entire subtree first.
pub fn save_scene(cache_dir: &Path, key: &str, root: &Gd<Node>) -> Result<(), GError> {
    if let Err(e) = std::fs::create_dir_all(cache_dir) {
        godot_warn!("godot_mog: scene-cache mkdir({}) failed: {}",
            cache_dir.display(), e);
        return Err(GError::ERR_CANT_CREATE);
    }
    // Mark every descendant as owned by `root` so PackedScene::pack picks
    // them up. Editor-spawned nodes (CollisionShape3D etc.) honour this
    // exactly the same way. Internal-mode children stay internal.
    set_owner_recursive(root, root);

    let mut packed = PackedScene::new_gd();
    let pack_err = packed.pack(root);
    if pack_err != GError::OK {
        godot_warn!(
            "godot_mog: PackedScene.pack failed for cache key {}: {:?}",
            key, pack_err
        );
        return Err(pack_err);
    }

    let path = scene_cache_path(cache_dir, key);
    let path_g: GString = GString::from(path.to_string_lossy().as_ref());
    let save_err = ResourceSaver::singleton().save_ex(&packed).path(&path_g).done();
    if save_err != GError::OK {
        godot_warn!(
            "godot_mog: ResourceSaver.save({}) failed: {:?}",
            path.display(), save_err
        );
        return Err(save_err);
    }
    Ok(())
}

/// Recursively walk the tree under `parent` and set every non-internal
/// child's owner to `owner`. Mirror of import_plugin/pipeline.rs's
/// `set_owner_recursive`; kept separate to avoid coupling cache code to
/// the editor pipeline module.
fn set_owner_recursive(parent: &Gd<Node>, owner: &Gd<Node>) {
    let count = parent.get_child_count();
    for i in 0..count {
        // get_child_ex().include_internal(false) skips engine-internal
        // children that PackedScene::pack would refuse to serialize.
        let Some(mut child) = parent
            .get_child_ex(i)
            .include_internal(false)
            .done()
        else {
            continue;
        };
        child.set_owner(owner);
        set_owner_recursive(&child, owner);
    }
}
