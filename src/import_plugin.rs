//! `EditorImportPlugin` for `.mog` files.
//!
//! Godot calls `import()` whenever it sees a new or changed `.mog` file under
//! `res://`. We compile it to GLB in memory, hand the bytes to `GltfDocument`,
//! and pack the resulting node tree into a `PackedScene` saved at `save_path`.

use std::collections::HashMap;
use std::path::PathBuf;

use godot::classes::base_material_3d::Transparency;
use godot::classes::file_access::ModeFlags;
use godot::classes::gltf_document::RootNodeMode;
use godot::classes::{
    EditorImportPlugin, FileAccess, GltfDocument, GltfState, IEditorImportPlugin,
    ImporterMeshInstance3D, MeshInstance3D, Node3D, PackedScene, ResourceSaver,
    StandardMaterial3D,
};
use godot::global::Error as GError;
use godot::prelude::*;

use crate::compile::{compile_mog, CompileErr};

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

    // Hand the GLB bytes to Godot's own glTF loader.
    let mut doc = GltfDocument::new_gd();
    let state = GltfState::new_gd();
    let bytes = PackedByteArray::from(compiled.glb.as_slice());
    let base_path_str = source_dir
        .as_ref()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    let base_path: GString = GString::from(base_path_str.as_str());

    let load = doc.append_from_buffer(&bytes, &base_path, &state);
    if load != GError::OK {
        godot_error!("godot_mog: GltfDocument.append_from_buffer failed: {:?}", load);
        return load;
    }

    // RootNodeMode::SINGLE_ROOT keeps the .mog's top-level wrapper as the
    // scene's root, matching how the CLI's GLBs look in the editor.
    doc.set_root_node_mode(RootNodeMode::SINGLE_ROOT);
    let Some(root) = doc.generate_scene(&state) else {
        godot_error!("godot_mog: GltfDocument.generate_scene returned null");
        return GError::ERR_CANT_CREATE;
    };

    // GltfDocument.generate_scene leaves meshes wrapped in
    // ImporterMeshInstance3D — a Node3D-derived placeholder that doesn't
    // render at runtime. The standard scene importer normally swaps these
    // out via GLTFDocumentExtensionConvertImporterMesh; we run the same
    // pass manually so the saved scene shows up with materials intact.
    let converted = convert_importer_meshes(&root);
    godot_print!(
        "godot_mog: converted {} ImporterMeshInstance3D node(s) for {}",
        converted,
        source_str
    );

    // Godot's core glTF importer ignores KHR_materials_transmission, so any
    // material the .mog declared with `transmission > 0` lands as a fully
    // opaque StandardMaterial3D. Patch translucency on by name — albedo alpha
    // = 1 - transmission, blended via depth pre-pass so depth still writes.
    if !compiled.transmissive_materials.is_empty() {
        let by_name: HashMap<String, f32> = compiled
            .transmissive_materials
            .iter()
            .cloned()
            .collect();
        let patched = apply_transmission_fallback(&root, &by_name);
        godot_print!(
            "godot_mog: applied transmission alpha fallback to {} surface(s) for {}",
            patched,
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

fn apply_transmission_fallback(
    root: &Gd<godot::classes::Node>,
    by_name: &HashMap<String, f32>,
) -> u32 {
    let mut patched = 0u32;
    walk_mesh_instances(root, &mut |mi| {
        let Some(mut mesh) = mi.get_mesh() else { return };
        for i in 0..mesh.get_surface_count() {
            let Some(material) = mesh.surface_get_material(i) else { continue };
            let Ok(sm) = material.try_cast::<StandardMaterial3D>() else { continue };
            let name = sm.get_name().to_string();
            let Some(&transmission) = by_name.get(&name) else { continue };
            // Godot may share a single StandardMaterial3D across multiple
            // surfaces/instances — duplicating before mutating keeps us from
            // re-stamping the same resource on every visit. Subsequent visits
            // see the already-patched alpha and skip via the early-exit below.
            if (sm.get_albedo().a - 1.0).abs() > f32::EPSILON
                && sm.get_transparency() != Transparency::DISABLED
            {
                continue;
            }
            let Some(dup) = sm.duplicate() else { continue };
            let Ok(mut dup) = dup.try_cast::<StandardMaterial3D>() else { continue };
            let mut col = dup.get_albedo();
            col.a = (1.0 - transmission).clamp(0.05, 1.0);
            dup.set_albedo(col);
            dup.set_transparency(Transparency::ALPHA_DEPTH_PRE_PASS);
            mesh.surface_set_material(i, &dup);
            patched += 1;
        }
    });
    patched
}

fn walk_mesh_instances<F>(parent: &Gd<godot::classes::Node>, visit: &mut F)
where
    F: FnMut(Gd<MeshInstance3D>),
{
    let count = parent.get_child_count();
    for i in 0..count {
        let Some(child) = parent.get_child(i) else { continue };
        walk_mesh_instances(&child, visit);
        if let Ok(mi) = child.try_cast::<MeshInstance3D>() {
            visit(mi);
        }
    }
}

fn set_owner_recursive(parent: &Gd<godot::classes::Node>, owner: &Gd<godot::classes::Node>) {
    let count = parent.get_child_count();
    for i in 0..count {
        let Some(mut child) = parent.get_child(i) else { continue };
        child.set_owner(owner);
        set_owner_recursive(&child, owner);
    }
}

fn convert_importer_meshes(parent: &Gd<godot::classes::Node>) -> u32 {
    let count = parent.get_child_count();
    let children: Vec<Gd<godot::classes::Node>> =
        (0..count).filter_map(|i| parent.get_child(i)).collect();
    let mut converted = 0u32;
    for child in children {
        converted += convert_importer_meshes(&child);
        if let Ok(imp_inst) = child.try_cast::<ImporterMeshInstance3D>() {
            if replace_importer_mesh_instance(imp_inst) {
                converted += 1;
            }
        }
    }
    converted
}

fn replace_importer_mesh_instance(mut imp_inst: Gd<ImporterMeshInstance3D>) -> bool {
    let Some(mut imp_mesh) = imp_inst.get_mesh() else {
        godot_warn!("godot_mog: ImporterMeshInstance3D has no mesh, skipping");
        return false;
    };
    let Some(array_mesh) = imp_mesh.get_mesh() else {
        godot_warn!("godot_mog: ImporterMesh::get_mesh returned null, skipping");
        return false;
    };

    let mut new_inst = MeshInstance3D::new_alloc();

    // ImporterMeshInstance3D is a Node3D, so copy spatial + visibility state.
    let imp_n3d: Gd<Node3D> = imp_inst.clone().upcast();
    new_inst.set_transform(imp_n3d.get_transform());
    new_inst.set_visible(imp_n3d.is_visible());

    // Properties ImporterMeshInstance3D mirrors from GeometryInstance3D.
    new_inst.set_skeleton_path(&imp_inst.get_skeleton_path());
    if let Some(skin) = imp_inst.get_skin() {
        new_inst.set_skin(&skin);
    }
    new_inst.set_cast_shadows_setting(imp_inst.get_cast_shadows_setting());
    new_inst.set_layer_mask(imp_inst.get_layer_mask());
    new_inst.set_visibility_range_begin(imp_inst.get_visibility_range_begin());
    new_inst.set_visibility_range_end(imp_inst.get_visibility_range_end());
    new_inst.set_visibility_range_begin_margin(imp_inst.get_visibility_range_begin_margin());
    new_inst.set_visibility_range_end_margin(imp_inst.get_visibility_range_end_margin());
    new_inst.set_visibility_range_fade_mode(imp_inst.get_visibility_range_fade_mode());

    new_inst.set_mesh(&array_mesh);

    // replace_by transfers children, signals, owner, scene path, and slots
    // the new node into the same position in the parent's child list.
    let mut as_node: Gd<godot::classes::Node> = imp_inst.clone().upcast();
    as_node.replace_by(&new_inst);
    imp_inst.queue_free();
    true
}
