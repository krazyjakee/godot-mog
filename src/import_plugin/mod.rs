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
        pipeline::do_import(source_file, save_path)
    }
}
