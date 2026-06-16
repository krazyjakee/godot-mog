//! `ImporterMeshInstance3D` → `MeshInstance3D` conversion pass.
//!
//! `GltfDocument::generate_scene` leaves meshes wrapped in
//! `ImporterMeshInstance3D` — a Node3D-derived placeholder that doesn't
//! render at runtime. The standard scene importer normally swaps these
//! out via `GLTFDocumentExtensionConvertImporterMesh`; we run the same
//! pass manually so the live node tree shows up with materials intact.

use godot::classes::{ImporterMeshInstance3D, MeshInstance3D, Node, Node3D};
use godot::prelude::*;

pub(super) fn convert_importer_meshes(parent: &Gd<Node>) -> u32 {
    let count = parent.get_child_count();
    let children: Vec<Gd<Node>> =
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

    // Capture name + meta BEFORE the swap. `replace_by` is documented to
    // transfer children, signals, owner, and the scene path, but in
    // practice (Godot 4.6 editor mode at least) it does NOT preserve the
    // node's name or attached metadata — the replacement gets an auto-
    // generated `@MeshInstance3D@N`. That breaks downstream passes that
    // match by name: `imposter::patch_imposters` looks for the node named
    // `"imposter"` and silently does nothing if it can't find one, leaving
    // the static atlas-as-albedo material in place. Restore both
    // explicitly after the swap so any downstream identification works.
    let imp_name = imp_inst.get_name();
    let meta_key = StringName::from("extras");
    let imp_meta: Option<Variant> = if imp_inst.has_meta(&meta_key) {
        Some(imp_inst.get_meta(&meta_key))
    } else {
        None
    };

    let mut as_node: Gd<Node> = imp_inst.clone().upcast();
    as_node.replace_by(&new_inst);

    let mut new_as_node: Gd<Node> = new_inst.clone().upcast();
    new_as_node.set_name(&imp_name);
    if let Some(extras) = imp_meta {
        new_as_node.set_meta(&meta_key, &extras);
    }

    imp_inst.queue_free();
    true
}
