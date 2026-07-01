//! `EditorImportPlugin` for `.mog` files.
//!
//! Godot calls `import()` whenever it sees a new or changed `.mog` file under
//! `res://`. The actual compile → assemble → pack → save work lives in
//! [`pipeline`]; this module is just the `EditorImportPlugin` registration
//! and metadata surface the editor queries.

mod pipeline;

use godot::classes::{EditorImportPlugin, IEditorImportPlugin};
use godot::global::Error as GError;
use godot::prelude::*;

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
        // The imposter is a billboard-quad LOD baked at the scene root. It is
        // off by default: most imports want the bare mesh, and the imposter
        // quad shows up as stray geometry (e.g. a rogue trimesh collider when
        // a downstream baker wraps every MeshInstance3D). Opt in per-file when
        // you actually want the LOD chain.
        let mut opt = VarDictionary::new();
        opt.set("name", "bundle_imposter");
        opt.set("default_value", false);
        let mut arr = Array::new();
        arr.push(&opt);
        arr
    }

    fn get_option_visibility(
        &self,
        _path: GString,
        _option_name: StringName,
        _options: VarDictionary,
    ) -> bool {
        true
    }

    fn import(
        &self,
        source_file: GString,
        save_path: GString,
        options: VarDictionary,
        _platform_variants: Array<GString>,
        _gen_files: Array<GString>,
    ) -> GError {
        let bundle_imposter = options
            .get("bundle_imposter")
            .map(|v| v.booleanize())
            .unwrap_or(false);
        pipeline::do_import(source_file, save_path, bundle_imposter)
    }
}
