//! Pure-Rust .mog → .glb compilation. No Godot types here so this stays
//! straightforward to unit-test outside the engine.

use std::collections::HashMap;
use std::path::Path;

use mogen_core::{has_errors, Diagnostic};
use mogen_dsl::module::FsLoader;
use mogen_export::{build_glb_with_options, ExportOptions};

use crate::colliders::{extract_colliders, ColliderSpec};

pub struct CompileOk {
    pub glb: Vec<u8>,
    pub warnings: Vec<Diagnostic>,
    /// Materials with `transmission > 0`. The GLB carries this as
    /// `KHR_materials_transmission`, but Godot's core glTF importer doesn't
    /// recognise that extension and produces a fully opaque StandardMaterial3D.
    /// We carry the (name, factor) pairs here so the import plugin can patch
    /// transparency back on after Godot's import runs.
    pub transmissive_materials: Vec<(String, f32)>,
    /// Per-node collider specs decoded from the GLB's `extras.collider`
    /// sidecar (see [`crate::colliders`]). Keyed by glTF node **index** so the
    /// import plugin can resolve the (possibly renamed) runtime node via
    /// `GltfState::get_scene_node` without colliding on shared names.
    pub colliders: HashMap<i32, ColliderSpec>,
}

pub struct CompileErr {
    pub stage: &'static str,
    pub diagnostics: Vec<Diagnostic>,
    pub message: String,
}

/// Compile a `.mog` source string to GLB bytes.
///
/// `source_dir` is the directory the file was read from — used to resolve
/// `use "module"` imports and `texture = "…"` paths exactly the way the CLI
/// does.
pub fn compile_mog(source: &str, source_dir: Option<&Path>) -> Result<CompileOk, CompileErr> {
    let ast = mogen_dsl::parse(source).map_err(|e| CompileErr {
        stage: "parse",
        diagnostics: Vec::new(),
        message: format!("{e}"),
    })?;

    let ast_diags = mogen_validate::validate_ast_with_source(&ast, source_dir);
    if has_errors(&ast_diags) {
        return Err(CompileErr {
            stage: "validate-ast",
            diagnostics: ast_diags,
            message: "DSL validation failed".into(),
        });
    }

    let mut loader = FsLoader::new();
    let mut scene = mogen_dsl::lower::lower_with_loader(&ast, source_dir, &mut loader)
        .map_err(|e| CompileErr {
            stage: "lower",
            diagnostics: Vec::new(),
            message: format!("{e}"),
        })?;

    let graph_diags = mogen_validate::validate_graph(&scene);
    if has_errors(&graph_diags) {
        return Err(CompileErr {
            stage: "validate-graph",
            diagnostics: graph_diags,
            message: "scene-graph validation failed".into(),
        });
    }

    if let Some(base) = source_dir {
        scene.resolve_texture_paths(base);
    }

    let glb = build_glb_with_options(&scene, &ExportOptions::default(), |_| {})
        .map_err(|e| CompileErr {
            stage: "export",
            diagnostics: Vec::new(),
            message: format!("{e}"),
        })?;

    let transmissive_materials: Vec<(String, f32)> = scene
        .materials
        .iter()
        .filter(|m| m.transmission > 0.0)
        .map(|m| (m.name.clone(), m.transmission))
        .collect();

    let colliders = extract_colliders(&glb);

    let mut warnings = ast_diags;
    warnings.extend(graph_diags);
    Ok(CompileOk { glb, warnings, transmissive_materials, colliders })
}
