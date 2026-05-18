//! Shared pipeline: compiled `.mog` GLB bytes → fully assembled scene `Node`.
//!
//! Used by both the editor import plugin (which then packs into a `.scn`) and
//! the runtime loader (which hands the node tree straight back to GDScript).

use std::collections::HashMap;
use std::path::Path;

use godot::classes::base_material_3d::Transparency;
use godot::classes::gltf_document::RootNodeMode;
use godot::classes::{
    BoxShape3D, CollisionShape3D, GltfDocument, GltfNode, GltfState, ImporterMeshInstance3D,
    MeshInstance3D, Node, Node3D, Shape3D, StandardMaterial3D, StaticBody3D,
};
use godot::global::Error as GError;
use godot::prelude::*;

use crate::colliders::ColliderSpec;
use crate::imposter;

pub struct SceneBuildOptions<'a> {
    pub base_path: Option<&'a Path>,
    pub transmissive_materials: &'a [(String, f32)],
    /// Per-node collider specs decoded from the GLB. Keyed by glTF node
    /// **index** (not name) — Godot's glTF importer renames duplicate-named
    /// nodes (`slab_floor` → `slab_floor2`, …) to enforce globally-unique
    /// scene names, so a name-keyed map drops colliders for everything past
    /// the first instance. Pass an empty map to skip collider creation.
    pub colliders: &'a HashMap<i32, ColliderSpec>,
}

pub struct BuiltScene {
    pub root: Gd<Node>,
    pub importer_meshes_converted: u32,
    pub transmission_surfaces_patched: u32,
    pub colliders_attached: u32,
    /// Number of imposter billboards rebound from the imported
    /// `StandardMaterial3D` to a `ShaderMaterial` using the addon's
    /// yaw-grid sampler. 0 when the asset wasn't exported with
    /// `bundle_lods_and_imposter`.
    pub imposters_patched: u32,
}

pub fn build_scene_from_glb(
    glb: &[u8],
    options: SceneBuildOptions<'_>,
) -> Result<BuiltScene, GError> {
    let mut doc = GltfDocument::new_gd();
    let mut state = GltfState::new_gd();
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

    // Mogen stores collider shapes per node in `extras.collider`; we decoded
    // them up in `compile::compile_mog`. Translate each one into a
    // StaticBody3D + CollisionShape3D pair attached under the target node.
    //
    // We pair glTF nodes to runtime nodes by walking both trees in lockstep:
    // `GltfState::get_root_nodes()` gives us the entry glTF index, and
    // `GltfNode::get_children()` gives us the per-level child indices that
    // match positionally with `runtime.get_child(i)`. Godot's glTF importer
    // preserves child order and (for mogen output, which has no skins or
    // empty intermediate transforms) doesn't inline anything, so positional
    // pairing is exact.
    //
    // Don't try to use `GltfState::get_scene_node(idx)` or `get_node_index`
    // here: `state.scene_nodes` is a `HashMap<int, Node*>` of raw pointers,
    // and the entries for mesh-bearing nodes are dangling by the time
    // `generate_scene` returns (Godot replaces the in-tree mesh node with
    // a different `ImporterMeshInstance3D` instance during scene generation;
    // scene_nodes never gets updated). Diagnostics on a 407-node building
    // showed scene_nodes only matches the 124 wrapper/group nodes — every
    // one of the 73 collider-bearing mesh nodes points at freed memory.
    // `get_scene_node(mesh_idx)` panics on those (null instance ID);
    // `get_node_index(live_mesh_node)` returns -1.
    //
    // This MUST still run before `convert_importer_meshes`: that pass calls
    // `Node::replace_by` + `queue_free` on every `ImporterMeshInstance3D`.
    // The StaticBody3D we attach here gets transferred to the replacement
    // `MeshInstance3D` by `replace_by` (which moves all children), and
    // `mesh_for_collider` reads the underlying `ArrayMesh` directly out of
    // the `ImporterMesh` while it's still alive.
    let colliders_attached = if options.colliders.is_empty() {
        0
    } else {
        attach_colliders(&mut state, &root, options.colliders)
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

    // Imposter billboards baked by mogen-export's `bundle_lods_and_imposter`
    // come in as a `MeshInstance3D` named "imposter" with a plain
    // `StandardMaterial3D` carrying the yaw-grid spritesheet as
    // `albedo_texture`. The static-yaw render is technically correct from
    // the bake angle, but a runtime cell-picking shader looks right from
    // every angle — swap the material here so consumers don't have to.
    let imposters_patched = imposter::patch_imposters(&root);

    Ok(BuiltScene {
        root,
        importer_meshes_converted,
        transmission_surfaces_patched,
        colliders_attached,
        imposters_patched,
    })
}

fn attach_colliders(
    state: &mut Gd<GltfState>,
    root: &Gd<Node>,
    by_index: &HashMap<i32, ColliderSpec>,
) -> u32 {
    let root_indices = state.get_root_nodes();
    let gltf_nodes = state.get_nodes();

    // `RootNodeMode::SINGLE_ROOT` always wraps the glTF root(s) in a fresh,
    // unnamed `Node3D`, even when the glTF has exactly one root. So the
    // runtime `root` we got back from `generate_scene` is the wrapper, and
    // its children are the actual glTF roots in `get_root_nodes()` order.
    // Pair those off here, then `walk_pair` handles each glTF root's
    // subtree by positional descent.
    let runtime_root_count = root.get_child_count();
    if runtime_root_count != root_indices.len() as i32 {
        godot_warn!(
            "godot_mog: glTF root count ({}) doesn't match runtime root-wrapper child count ({}); \
             collider attachment may be partial",
            root_indices.len(),
            runtime_root_count,
        );
    }

    let mut attached = 0u32;
    let pair_count = (root_indices.len() as i32).min(runtime_root_count);
    for i in 0..pair_count {
        let gltf_idx = root_indices.get(i as usize).unwrap_or(-1);
        if gltf_idx < 0 {
            continue;
        }
        let Some(runtime_child) = root.get_child(i) else { continue };
        walk_pair(&gltf_nodes, gltf_idx, &runtime_child, by_index, &mut attached);
    }
    attached
}

fn walk_pair(
    gltf_nodes: &godot::prelude::Array<Gd<GltfNode>>,
    gltf_idx: i32,
    runtime: &Gd<Node>,
    by_index: &HashMap<i32, ColliderSpec>,
    attached: &mut u32,
) {
    // Snapshot the runtime children before we attach anything: `add_child`
    // appends to the parent's child list, and we don't want the recursive
    // walk to descend into the StaticBody3D we just attached.
    let runtime_child_count = runtime.get_child_count();
    let runtime_children: Vec<Gd<Node>> =
        (0..runtime_child_count).filter_map(|i| runtime.get_child(i)).collect();

    if let Some(spec) = by_index.get(&gltf_idx) {
        if let Ok(mut node3d) = runtime.clone().try_cast::<Node3D>() {
            let name = node3d.get_name().to_string();
            if let Some((shape, local_offset)) = build_shape(spec, &node3d, &name) {
                let mut body = StaticBody3D::new_alloc();
                body.set_name(&format!("{name}_col"));

                let mut cs = CollisionShape3D::new_alloc();
                cs.set_shape(&shape);
                if local_offset != Vector3::ZERO {
                    cs.set_position(local_offset);
                }

                body.add_child(&cs);
                node3d.add_child(&body);
                *attached += 1;
            }
        }
    }

    // Recurse into children, pairing glTF child indices with runtime
    // children positionally. Godot's glTF importer preserves child order
    // and (for mogen output) doesn't inline intermediate nodes, so the
    // i-th runtime child corresponds to the i-th glTF child index.
    let Some(mut gltf_node) = gltf_nodes.get(gltf_idx as usize) else { return };
    let child_indices = gltf_node.get_children();
    let pair_count = (child_indices.len()).min(runtime_children.len());
    for i in 0..pair_count {
        let child_gltf_idx = child_indices.get(i).unwrap_or(-1);
        if child_gltf_idx < 0 {
            continue;
        }
        walk_pair(
            gltf_nodes,
            child_gltf_idx,
            &runtime_children[i],
            by_index,
            attached,
        );
    }
}

fn build_shape(
    spec: &ColliderSpec,
    node: &Gd<Node3D>,
    name: &str,
) -> Option<(Gd<Shape3D>, Vector3)> {
    match spec {
        ColliderSpec::Aabb { min, max } => {
            let min_v = Vector3::new(min[0], min[1], min[2]);
            let max_v = Vector3::new(max[0], max[1], max[2]);
            let mut s = BoxShape3D::new_gd();
            s.set_size(max_v - min_v);
            Some((s.upcast(), (min_v + max_v) * 0.5))
        }
        ColliderSpec::Trimesh => {
            let mesh = mesh_for_collider(node, name, "trimesh")?;
            let shape = mesh.create_trimesh_shape()?;
            Some((shape.upcast(), Vector3::ZERO))
        }
        ColliderSpec::Convex => {
            let mesh = mesh_for_collider(node, name, "convex")?;
            // Defaults: clean = true (de-dup vertices), simplify = false
            // (preserve hull fidelity). Matches Godot's own defaults.
            let shape = mesh.create_convex_shape_ex().done()?;
            Some((shape.upcast(), Vector3::ZERO))
        }
    }
}

fn mesh_for_collider(
    node: &Gd<Node3D>,
    name: &str,
    kind: &str,
) -> Option<Gd<godot::classes::Mesh>> {
    // Post-conversion path: MeshInstance3D exposes the live Mesh directly.
    if let Ok(mi) = node.clone().try_cast::<MeshInstance3D>() {
        return mi.get_mesh();
    }
    // Pre-conversion path (this is what `attach_colliders` sees when it runs
    // before `convert_importer_meshes`): the glTF mesh node is still an
    // ImporterMeshInstance3D. `ImporterMesh::get_mesh()` finalises the
    // surfaces and returns a fully-populated ArrayMesh that `create_*_shape`
    // can read positions+indices from.
    if let Ok(imp) = node.clone().try_cast::<ImporterMeshInstance3D>() {
        let mut imp_mesh = imp.get_mesh()?;
        return imp_mesh.get_mesh().map(|m| m.upcast());
    }
    godot_warn!(
        "godot_mog: {kind} collider on '{name}' but node has no mesh, skipping"
    );
    None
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
