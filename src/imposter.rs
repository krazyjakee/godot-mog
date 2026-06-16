//! Post-import patch for mogen's `bundle_lods_and_imposter` billboard.
//!
//! mogen-export emits a single billboard quad at scene root named
//! `"imposter"` and carrying `extras = { tags: ["imposter"], imposter: {
//! view_count, layout, … } }`. Godot's core glTF importer turns that into
//! a `MeshInstance3D` with a `StandardMaterial3D` whose `albedo_texture`
//! is the baked yaw-grid spritesheet — visually correct only when viewed
//! from the bake's reference angle.
//!
//! This pass walks the imported scene, finds those imposters by node name,
//! and rebinds their surface material to a [`ShaderMaterial`] backed by
//! `addons/godot_mog/imposter.gdshader`. The shader does cylindrical
//! billboarding + per-pixel cell selection so the imposter looks right
//! from every camera yaw without baking a separate octahedral atlas.
//!
//! `view_count` flows through: we read `extras.imposter.view_count` from
//! the imported node's metadata (Godot's glTF importer copies node
//! `extras` into `Node.metadata` under the key `extras`) and pass it as a
//! shader uniform. Falls back to 8 — the exporter's current default.

use godot::classes::{MeshInstance3D, Node, ResourceLoader, Shader, ShaderMaterial, Texture2D};
use godot::prelude::*;

/// `res://` path to the GDShader resource shipped with the addon.
const IMPOSTER_SHADER_PATH: &str = "res://addons/godot_mog/imposter.gdshader";

/// Default cell count baked by mogen-export when the user doesn't author
/// a custom `view_count` in extras. Matches `mogen-render::imposter::
/// ImposterOptions::default()` — keep this in sync if either side ever
/// changes its default.
const DEFAULT_VIEW_COUNT: i32 = 8;

/// Walk the scene under `root`, swap the billboard material on every node
/// named `imposter`, and return the number patched. Callers (the editor
/// import path and the runtime loader) report the count up to the editor
/// so a misnamed asset is visible in build logs.
pub fn patch_imposters(root: &Gd<Node>) -> u32 {
    let Some(shader) = load_shader() else {
        // Loader already logged the failure. Skip patching but don't
        // abort the import — the imposter renders as the static-yaw
        // baked image, which is still better than nothing.
        return 0;
    };
    let mut patched = 0u32;
    visit_imposters(root, &mut |mut mi| {
        if patch_one(&mut mi, &shader) {
            patched += 1;
        }
    });
    patched
}

/// Try to read the shader resource. Returns `None` if the addon was
/// installed without its `imposter.gdshader` file — we log once and let
/// the rest of the import proceed.
fn load_shader() -> Option<Gd<Shader>> {
    let mut loader = ResourceLoader::singleton();
    let path = GString::from(IMPOSTER_SHADER_PATH);
    let Some(res) = loader.load(&path) else {
        godot_warn!(
            "godot_mog: imposter shader missing at {} — leaving baked spritesheet \
             as-is. Reinstall the addon to restore.",
            IMPOSTER_SHADER_PATH
        );
        return None;
    };
    match res.try_cast::<Shader>() {
        Ok(s) => Some(s),
        Err(_) => {
            godot_warn!(
                "godot_mog: resource at {} is not a Shader; skipping imposter patch",
                IMPOSTER_SHADER_PATH
            );
            None
        }
    }
}

/// Walk the scene tree, invoking `visit` for every descendant
/// `MeshInstance3D` that mogen-export tagged as an imposter — either by
/// node name ("imposter") or by `extras.tags` containing "imposter". The
/// name match was historically enough, but Godot's
/// `convert_importer_meshes` swap in some configurations doesn't preserve
/// names (4.6 editor mode is the motivating case — a fresh
/// `MeshInstance3D` ends up with auto-name `@MeshInstance3D@N`). The
/// extras-tag fallback survives even when the name is lost, as long as
/// `importer_mesh::replace_importer_mesh_instance` copies `meta["extras"]`
/// across the swap (which it now does).
fn visit_imposters<F>(parent: &Gd<Node>, visit: &mut F)
where
    F: FnMut(Gd<MeshInstance3D>),
{
    let count = parent.get_child_count();
    for i in 0..count {
        let Some(child) = parent.get_child(i) else {
            continue;
        };
        visit_imposters(&child, visit);
        if !looks_like_imposter(&child) {
            continue;
        }
        if let Ok(mi) = child.try_cast::<MeshInstance3D>() {
            visit(mi);
        }
    }
}

/// True if `node` is a mogen-emitted imposter billboard — checks node
/// name first (cheap), then `extras.tags == [..., "imposter"]` as the
/// fallback for when the name was stripped during importer-mesh swap.
fn looks_like_imposter(node: &Gd<Node>) -> bool {
    if node.get_name().to_string() == "imposter" {
        return true;
    }
    let key = StringName::from("extras");
    if !node.has_meta(&key) {
        return false;
    }
    let extras = node.get_meta(&key);
    let Ok(extras) = extras.try_to::<VarDictionary>() else {
        return false;
    };
    let Some(tags_v) = extras.get("tags") else {
        return false;
    };
    let Ok(tags) = tags_v.try_to::<VarArray>() else {
        return false;
    };
    tags.iter_shared().any(|v| {
        v.try_to::<GString>()
            .map(|s| s.to_string() == "imposter")
            .unwrap_or(false)
    })
}

/// Rebind the imposter's surface 0 to a freshly-minted [`ShaderMaterial`]
/// using `shader` and the original material's `albedo_texture` as the
/// atlas uniform. Returns `true` when the swap happened — surface count
/// of zero, a missing albedo texture, or a non-StandardMaterial3D surface
/// returns `false` without warning so a hand-edited asset doesn't spam
/// the log.
fn patch_one(mi: &mut Gd<MeshInstance3D>, shader: &Gd<Shader>) -> bool {
    let Some(mut mesh) = mi.get_mesh() else {
        return false;
    };
    if mesh.get_surface_count() == 0 {
        return false;
    }

    // Pull the spritesheet off the imported StandardMaterial3D so the new
    // ShaderMaterial can carry it through as the `atlas` uniform. We
    // accept any BaseMaterial3D-derived material that exposes
    // `get_albedo_texture` — the import path is StandardMaterial3D in
    // practice but the upcast keeps this robust to future Godot versions.
    let Some(material) = mesh.surface_get_material(0) else {
        return false;
    };
    let Ok(base_mat) = material.try_cast::<godot::classes::BaseMaterial3D>() else {
        return false;
    };
    let Some(albedo) = base_mat.get_texture(godot::classes::base_material_3d::TextureParam::ALBEDO)
    else {
        return false;
    };
    let albedo: Gd<Texture2D> = albedo;

    let view_count = view_count_from_meta(mi.clone().upcast());

    let mut mat = ShaderMaterial::new_gd();
    mat.set_shader(shader);
    mat.set_shader_parameter("atlas", &Variant::from(albedo));
    mat.set_shader_parameter("view_count", &Variant::from(view_count));

    mesh.surface_set_material(0, &mat);
    true
}

/// Pull `view_count` out of `node.extras.imposter.view_count` if Godot's
/// glTF importer surfaced the extras as metadata. Returns
/// [`DEFAULT_VIEW_COUNT`] when any link in the chain is missing — the
/// exporter's current default is 8, and an asset baked at the default
/// doesn't need to round-trip the value.
fn view_count_from_meta(node: Gd<Node>) -> i32 {
    let key = StringName::from("extras");
    if !node.has_meta(&key) {
        return DEFAULT_VIEW_COUNT;
    }
    let extras = node.get_meta(&key);
    let Ok(extras) = extras.try_to::<VarDictionary>() else {
        return DEFAULT_VIEW_COUNT;
    };
    let Some(inner) = extras.get("imposter") else {
        return DEFAULT_VIEW_COUNT;
    };
    let Ok(inner) = inner.try_to::<VarDictionary>() else {
        return DEFAULT_VIEW_COUNT;
    };
    let Some(v) = inner.get("view_count") else {
        return DEFAULT_VIEW_COUNT;
    };
    v.try_to::<i64>()
        .map(|n| n as i32)
        .unwrap_or(DEFAULT_VIEW_COUNT)
}
