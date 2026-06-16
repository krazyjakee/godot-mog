//! Shared pipeline: compiled `.mog` GLB bytes → fully assembled scene `Node`.
//!
//! Used by both the editor import plugin (which then packs into a `.scn`) and
//! the runtime loader (which hands the node tree straight back to GDScript).
//!
//! `build_scene_from_glb` orchestrates four post-import passes, each in its
//! own submodule:
//! - [`collider_attach`] — `StaticBody3D` + `CollisionShape3D` from glTF extras
//! - [`importer_mesh`] — `ImporterMeshInstance3D` → renderable `MeshInstance3D`
//! - [`transmission`] — KHR_materials_transmission alpha fallback
//! - [`crate::imposter`] — yaw-grid imposter billboard rebind

mod collider_attach;
mod importer_mesh;
mod transmission;

use std::collections::HashMap;
use std::path::Path;

use godot::classes::gltf_document::RootNodeMode;
use godot::classes::{GltfDocument, GltfState, Node};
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

    // HANDLE_BINARY_EMBED_AS_UNCOMPRESSED (=3): keep glTF-embedded images (the
    // baked imposter yaw-atlas) inside the generated scene as ImageTextures
    // rather than extracting them to an external PNG. The default
    // EXTRACT_TEXTURES writes `<dir>/_imposter_atlas.png` next to the asset,
    // which the editor then re-imports into a renderer-specific `.ctex`
    // (plain under OpenGL, `.s3tc.ctex` under Forward+/Vulkan). That external
    // dependency goes stale on every `.mog` reimport and breaks "Error loading
    // scene" under Vulkan. Embedding makes the `.scn` self-contained and
    // renderer-agnostic.
    state.set_handle_binary_image(3);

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

    // Colliders must be attached before `convert_importer_meshes` runs: see
    // the module docs on `collider_attach` for why the pre-conversion
    // ImporterMesh is the only place the shape geometry is readable.
    let colliders_attached = if options.colliders.is_empty() {
        0
    } else {
        collider_attach::attach_colliders(&mut state, &root, options.colliders)
    };

    let importer_meshes_converted = importer_mesh::convert_importer_meshes(&root);

    let transmission_surfaces_patched = if options.transmissive_materials.is_empty() {
        0
    } else {
        let by_name: HashMap<String, f32> =
            options.transmissive_materials.iter().cloned().collect();
        transmission::apply_transmission_fallback(&root, &by_name)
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
