//! KHR_materials_transmission fallback pass.
//!
//! Godot's core glTF importer ignores KHR_materials_transmission, so any
//! material the .mog declared with `transmission > 0` lands as a fully
//! opaque `StandardMaterial3D`. Patch translucency on by name — albedo alpha
//! = 1 - transmission, blended via depth pre-pass so depth still writes.

use std::collections::HashMap;

use godot::classes::base_material_3d::Transparency;
use godot::classes::{MeshInstance3D, Node, StandardMaterial3D};
use godot::prelude::*;

pub(super) fn apply_transmission_fallback(
    root: &Gd<Node>,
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
