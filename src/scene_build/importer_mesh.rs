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

    // replace_by transfers children, signals, owner, scene path, and slots
    // the new node into the same position in the parent's child list.
    let mut as_node: Gd<Node> = imp_inst.clone().upcast();
    as_node.replace_by(&new_inst);
    imp_inst.queue_free();
    true
}
