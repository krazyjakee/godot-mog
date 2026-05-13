//! Shared pipeline: compiled `.mog` GLB bytes → fully assembled scene `Node`.
//!
//! Used by both the editor import plugin (which then packs into a `.scn`) and
//! the runtime loader (which hands the node tree straight back to GDScript).

use std::collections::HashMap;
use std::path::Path;

use godot::classes::base_material_3d::Transparency;
use godot::classes::gltf_document::RootNodeMode;
use godot::classes::{
    GltfDocument, GltfState, ImporterMeshInstance3D, MeshInstance3D, Node, Node3D,
    StandardMaterial3D,
};
use godot::global::Error as GError;
use godot::prelude::*;

pub struct SceneBuildOptions<'a> {
    pub base_path: Option<&'a Path>,
    pub transmissive_materials: &'a [(String, f32)],
}

pub struct BuiltScene {
    pub root: Gd<Node>,
    pub importer_meshes_converted: u32,
    pub transmission_surfaces_patched: u32,
}

pub fn build_scene_from_glb(
    glb: &[u8],
    options: SceneBuildOptions<'_>,
) -> Result<BuiltScene, GError> {
    let mut doc = GltfDocument::new_gd();
    let state = GltfState::new_gd();
    let bytes = PackedByteArray::from(glb);
    let base_path_str = options
        .base_path
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    let base_path: GString = GString::from(base_path_str.as_str());

    let load = doc.append_from_buffer(&bytes, &base_path, &state);
    if load != GError::OK {
        return Err(load);
    }

    // RootNodeMode::SINGLE_ROOT keeps the .mog's top-level wrapper as the
    // scene's root, matching how the CLI's GLBs look in the editor.
    doc.set_root_node_mode(RootNodeMode::SINGLE_ROOT);
    let Some(root) = doc.generate_scene(&state) else {
        return Err(GError::ERR_CANT_CREATE);
    };

    // GltfDocument::generate_scene leaves meshes wrapped in
    // ImporterMeshInstance3D — a Node3D-derived placeholder that doesn't
    // render at runtime. The standard scene importer normally swaps these
    // out via GLTFDocumentExtensionConvertImporterMesh; we run the same
    // pass manually so the live node tree shows up with materials intact.
    let importer_meshes_converted = convert_importer_meshes(&root);

    // Godot's core glTF importer ignores KHR_materials_transmission, so any
    // material the .mog declared with `transmission > 0` lands as a fully
    // opaque StandardMaterial3D. Patch translucency on by name — albedo alpha
    // = 1 - transmission, blended via depth pre-pass so depth still writes.
    let transmission_surfaces_patched = if options.transmissive_materials.is_empty() {
        0
    } else {
        let by_name: HashMap<String, f32> =
            options.transmissive_materials.iter().cloned().collect();
        apply_transmission_fallback(&root, &by_name)
    };

    Ok(BuiltScene {
        root,
        importer_meshes_converted,
        transmission_surfaces_patched,
    })
}

fn apply_transmission_fallback(root: &Gd<Node>, by_name: &HashMap<String, f32>) -> u32 {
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

fn walk_mesh_instances<F>(parent: &Gd<Node>, visit: &mut F)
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

fn convert_importer_meshes(parent: &Gd<Node>) -> u32 {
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
