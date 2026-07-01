//! The `.mog` → `.scn` import pipeline.
//!
//! Read the source via Godot `FileAccess`, compile it to GLB in memory,
//! assemble the node tree (via [`crate::scene_build`]), then pack and save a
//! `PackedScene` at the engine-provided `save_path`.

use std::path::PathBuf;

use godot::classes::file_access::ModeFlags;
use godot::classes::{FileAccess, Node, PackedScene, ResourceSaver};
use godot::global::Error as GError;
use godot::prelude::*;

use crate::compile::{compile_mog, CompileErr, CompileOk, CompileOptions};
use crate::godot_paths::globalize_godot_uris;
use crate::scene_build::{build_scene_from_glb, BuiltScene, SceneBuildOptions};

pub(super) fn do_import(source_file: GString, save_path: GString, bundle_imposter: bool) -> GError {
    let source_str = source_file.to_string();

    // Read the .mog source via Godot's FileAccess so res:// and user:// paths
    // both work (the engine maps them to the right place on disk).
    let Some(file) = FileAccess::open(&source_file, ModeFlags::READ) else {
        let open_err = FileAccess::get_open_error();
        godot_error!("godot_mog: failed to open {}: {:?}", source_str, open_err);
        return if open_err == GError::OK { GError::ERR_CANT_OPEN } else { open_err };
    };
    let src = file.get_as_text().to_string();
    let read_err = file.get_error();
    if read_err != GError::OK {
        godot_error!("godot_mog: failed to read {}: {:?}", source_str, read_err);
        return GError::ERR_FILE_CANT_READ;
    }

    // The DSL resolves `use "…"` and `texture = "…"` relative to the source
    // file's directory. Godot gives us a `res://` path; convert to an
    // absolute filesystem path via ProjectSettings so `FsLoader` can hit it.
    let abs_source = godot::classes::ProjectSettings::singleton()
        .globalize_path(&source_file)
        .to_string();
    let source_dir = PathBuf::from(&abs_source).parent().map(|p| p.to_path_buf());

    let src = globalize_godot_uris(&src);

    // The imposter (billboard-quad LOD baked at the scene root) is opt-in via
    // the per-file `bundle_imposter` import option — off by default, because
    // the quad otherwise shows up as stray geometry downstream. When it *is*
    // requested, the imposter bake needs a headless EGL/GL context, and
    // bringing one up *inside the running editor process* fails on some
    // drivers (it works fine standalone). A failed imposter bake must NOT
    // sink the whole import: without a `.scn` the file silently refuses to
    // open on double-click. So fall back to a plain compile (no imposter)
    // and warn, rather than hard-failing.
    let compiled = if bundle_imposter {
        match compile_mog(
            &src,
            source_dir.as_deref(),
            CompileOptions { bundle_imposter: true },
        ) {
            Ok(ok) => {
                for w in &ok.warnings {
                    godot_warn!("godot_mog [{}] {}: {}", w.code, source_str, w.message);
                }
                ok
            }
            Err(CompileErr { stage: "export", message, .. }) => {
                godot_warn!(
                    "godot_mog: imposter bundling failed for {} ({}); \
                     importing without imposter. Bake one separately via \
                     MogPrefab capture if you need it.",
                    source_str,
                    message
                );
                match compile_plain(&src, source_dir.as_deref(), &source_str) {
                    Ok(ok) => ok,
                    Err(e) => return e,
                }
            }
            Err(CompileErr { stage, diagnostics, message }) => {
                godot_error!("godot_mog: {} failed for {}: {}", stage, source_str, message);
                for d in &diagnostics {
                    godot_error!("  [{}] {}", d.code, d.message);
                }
                return GError::ERR_PARSE_ERROR;
            }
        }
    } else {
        match compile_plain(&src, source_dir.as_deref(), &source_str) {
            Ok(ok) => ok,
            Err(e) => return e,
        }
    };

    let built = match build_scene_from_glb(
        &compiled.glb,
        SceneBuildOptions {
            base_path: source_dir.as_deref(),
            transmissive_materials: &compiled.transmissive_materials,
            colliders: &compiled.colliders,
        },
    ) {
        Ok(b) => b,
        Err(e) => {
            godot_error!("godot_mog: scene assembly failed for {}: {:?}", source_str, e);
            return e;
        }
    };

    let BuiltScene {
        mut root,
        importer_meshes_converted,
        transmission_surfaces_patched,
        colliders_attached,
        imposters_patched,
    } = built;

    // `RootNodeMode::SINGLE_ROOT` wraps the glTF in a fresh, *unnamed* Node3D.
    // A PackedScene with an empty-named root won't open in the editor on
    // double-click (the FileSystem dock's scene-open path bails silently),
    // so name the root after the source file — matching the scene-tab title
    // users expect.
    root.set_name(&scene_root_name(&source_str));

    log_build_stats(
        &source_str,
        importer_meshes_converted,
        transmission_surfaces_patched,
        colliders_attached,
        imposters_patched,
    );

    // PackedScene::pack only serializes descendants whose `owner` is the
    // root being packed. GltfDocument leaves owners unset, so without this
    // walk every mesh would be stripped and the imported scene would open
    // empty.
    set_owner_recursive(&root, &root);

    let mut packed = PackedScene::new_gd();
    let pack_err = packed.pack(&root);
    if pack_err != GError::OK {
        godot_error!("godot_mog: PackedScene.pack failed: {:?}", pack_err);
        return pack_err;
    }

    // Godot expects the save path to carry the extension we declared in
    // get_save_extension(). It doesn't pass the extension on the path, so we
    // append it here.
    let final_path_str = format!("{}.scn", save_path);
    let final_path: GString = GString::from(final_path_str.as_str());
    let save_err = ResourceSaver::singleton().save_ex(&packed).path(&final_path).done();
    if save_err != GError::OK {
        godot_error!(
            "godot_mog: ResourceSaver.save({}) failed: {:?}",
            final_path,
            save_err
        );
        return save_err;
    }

    GError::OK
}

/// Compile without bundling an imposter, logging any warnings and mapping a
/// compile failure to the import `GError`. Shared by the imposter-off path and
/// the imposter-bake fallback.
fn compile_plain(
    src: &str,
    source_dir: Option<&std::path::Path>,
    source_str: &str,
) -> Result<CompileOk, GError> {
    match compile_mog(src, source_dir, CompileOptions { bundle_imposter: false }) {
        Ok(ok) => {
            for w in &ok.warnings {
                godot_warn!("godot_mog [{}] {}: {}", w.code, source_str, w.message);
            }
            Ok(ok)
        }
        Err(CompileErr { stage, diagnostics, message }) => {
            godot_error!("godot_mog: {} failed for {}: {}", stage, source_str, message);
            for d in &diagnostics {
                godot_error!("  [{}] {}", d.code, d.message);
            }
            Err(GError::ERR_PARSE_ERROR)
        }
    }
}

/// Derive a node-safe scene root name from the `.mog` source path, e.g.
/// `res://a/b/train_exterior.mog` → `train_exterior`. Falls back to a
/// constant when the path has no usable stem.
fn scene_root_name(source_str: &str) -> String {
    PathBuf::from(source_str)
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "MogScene".to_string())
}

fn log_build_stats(
    source_str: &str,
    importer_meshes_converted: u32,
    transmission_surfaces_patched: u32,
    colliders_attached: u32,
    imposters_patched: u32,
) {
    godot_print!(
        "godot_mog: converted {} ImporterMeshInstance3D node(s) for {}",
        importer_meshes_converted,
        source_str
    );
    if transmission_surfaces_patched > 0 {
        godot_print!(
            "godot_mog: applied transmission alpha fallback to {} surface(s) for {}",
            transmission_surfaces_patched,
            source_str
        );
    }
    if colliders_attached > 0 {
        godot_print!(
            "godot_mog: attached {} collider(s) for {}",
            colliders_attached,
            source_str
        );
    }
    if imposters_patched > 0 {
        godot_print!(
            "godot_mog: rebound {} imposter billboard(s) to yaw-grid shader for {}",
            imposters_patched,
            source_str
        );
    }
}

fn set_owner_recursive(parent: &Gd<Node>, owner: &Gd<Node>) {
    let count = parent.get_child_count();
    for i in 0..count {
        let Some(mut child) = parent.get_child(i) else { continue };
        child.set_owner(owner);
        set_owner_recursive(&child, owner);
    }
}
