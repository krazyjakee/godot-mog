//! Collider attachment pass.
//!
//! Mogen stores collider shapes per node in `extras.collider`; we decoded
//! them up in `compile::compile_mog`. This pass translates each one into a
//! `StaticBody3D` + `CollisionShape3D` pair attached under the target node.
//!
//! We pair glTF nodes to runtime nodes by walking both trees in lockstep:
//! `GltfState::get_root_nodes()` gives us the entry glTF index, and
//! `GltfNode::get_children()` gives us the per-level child indices that
//! match positionally with `runtime.get_child(i)`. Godot's glTF importer
//! preserves child order and (for mogen output, which has no skins or
//! empty intermediate transforms) doesn't inline anything, so positional
//! pairing is exact.
//!
//! Don't try to use `GltfState::get_scene_node(idx)` or `get_node_index`
//! here: `state.scene_nodes` is a `HashMap<int, Node*>` of raw pointers,
//! and the entries for mesh-bearing nodes are dangling by the time
//! `generate_scene` returns (Godot replaces the in-tree mesh node with
//! a different `ImporterMeshInstance3D` instance during scene generation;
//! scene_nodes never gets updated). Diagnostics on a 407-node building
//! showed scene_nodes only matches the 124 wrapper/group nodes — every
//! one of the 73 collider-bearing mesh nodes points at freed memory.
//! `get_scene_node(mesh_idx)` panics on those (null instance ID);
//! `get_node_index(live_mesh_node)` returns -1.
//!
//! This MUST still run before `convert_importer_meshes`: that pass calls
//! `Node::replace_by` + `queue_free` on every `ImporterMeshInstance3D`.
//! The StaticBody3D we attach here gets transferred to the replacement
//! `MeshInstance3D` by `replace_by` (which moves all children), and
//! `mesh_for_collider` reads the underlying `ArrayMesh` directly out of
//! the `ImporterMesh` while it's still alive.

use std::collections::HashMap;

use godot::classes::{
    BoxShape3D, CollisionShape3D, GltfNode, GltfState, ImporterMeshInstance3D, MeshInstance3D,
    Node, Node3D, Shape3D, StaticBody3D,
};
use godot::prelude::*;

use crate::colliders::ColliderSpec;

pub(super) fn attach_colliders(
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
