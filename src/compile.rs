//! Pure-Rust .mog → .glb compilation. No Godot types here so this stays
//! straightforward to unit-test outside the engine.

use std::path::Path;

use mogen_core::{has_errors, Diagnostic};
use mogen_dsl::module::FsLoader;
use mogen_export::{build_glb_with_options, ExportOptions};

pub struct CompileOk {
    pub glb: Vec<u8>,
    pub warnings: Vec<Diagnostic>,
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

    let mut warnings = ast_diags;
    warnings.extend(graph_diags);
    Ok(CompileOk { glb, warnings })
}
