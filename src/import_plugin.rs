//! `EditorImportPlugin` for `.mog` files.
//!
//! Godot calls `import()` whenever it sees a new or changed `.mog` file under
//! `res://`. We compile it to GLB in memory, hand the bytes to `GltfDocument`
//! (via [`scene_build`]), and pack the resulting node tree into a
//! `PackedScene` saved at `save_path`.

use std::path::PathBuf;

use godot::classes::file_access::ModeFlags;
use godot::classes::{
    EditorImportPlugin, FileAccess, IEditorImportPlugin, PackedScene, ResourceSaver,
};
use godot::global::Error as GError;
use godot::prelude::*;

use crate::compile::{compile_mog, CompileErr};
use crate::godot_paths::globalize_godot_uris;
use crate::scene_build::{build_scene_from_glb, BuiltScene, SceneBuildOptions};

#[derive(GodotClass)]
#[class(tool, init, base = EditorImportPlugin)]
pub struct MogImportPlugin {
    base: Base<EditorImportPlugin>,
}

#[godot_api]
impl IEditorImportPlugin for MogImportPlugin {
    fn get_importer_name(&self) -> GString {
        "godot_mog.mog".into()
    }

    fn get_visible_name(&self) -> GString {
        "MoGen Scene".into()
    }

    fn get_recognized_extensions(&self) -> PackedStringArray {
        let mut a = PackedStringArray::new();
        a.push("mog");
        a
    }

    fn get_save_extension(&self) -> GString {
        "scn".into()
    }

    fn get_resource_type(&self) -> GString {
        "PackedScene".into()
    }

    fn get_priority(&self) -> f32 {
        1.0
    }

    fn get_import_order(&self) -> i32 {
        0
    }

    fn get_preset_count(&self) -> i32 {
        1
    }

    fn get_preset_name(&self, _preset_index: i32) -> GString {
        "Default".into()
    }

    fn get_import_options(&self, _path: GString, _preset_index: i32) -> Array<VarDictionary> {
        Array::new()
    }

    fn get_option_visibility(
        &self,
        _path: GString,
        _option_name: StringName,
        _options: VarDictionary,
    ) -> bool {
        // No options are exposed via get_import_options, so this is unreachable
        // in practice. Keep it `false` to match that reality.
        false
    }

    fn import(
        &self,
        source_file: GString,
        save_path: GString,
        _options: VarDictionary,
        _platform_variants: Array<GString>,
        _gen_files: Array<GString>,
    ) -> GError {
        do_import(source_file, save_path)
    }
}

fn do_import(source_file: GString, save_path: GString) -> GError {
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

    let compiled = match compile_mog(&src, source_dir.as_deref()) {
        Ok(ok) => {
            for w in &ok.warnings {
                godot_warn!("godot_mog [{}] {}: {}", w.code, source_str, w.message);
            }
            ok
        }
        Err(CompileErr { stage, diagnostics, message }) => {
            godot_error!(
                "godot_mog: {} failed for {}: {}",
                stage,
                source_str,
                message
            );
            for d in &diagnostics {
                godot_error!("  [{}] {}", d.code, d.message);
            }
            return GError::ERR_PARSE_ERROR;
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
        root,
        importer_meshes_converted,
        transmission_surfaces_patched,
        colliders_attached,
        imposters_patched,
    } = built;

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

fn set_owner_recursive(parent: &Gd<godot::classes::Node>, owner: &Gd<godot::classes::Node>) {
    let count = parent.get_child_count();
    for i in 0..count {
        let Some(mut child) = parent.get_child(i) else { continue };
        child.set_owner(owner);
        set_owner_recursive(&child, owner);
    }
}
