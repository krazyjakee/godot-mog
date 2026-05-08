//! Smoke-test the .mog → GLB pipeline outside Godot. The Rust portion of the
//! addon doesn't depend on any Godot runtime, so we can exercise it from a
//! plain integration test.

use std::path::PathBuf;

#[path = "../src/compile.rs"]
mod compile;

fn examples_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("examples")
}

#[test]
fn chair_mog_compiles_to_glb() {
    let mog_path = examples_dir().join("chair.mog");
    let src = std::fs::read_to_string(&mog_path).expect("read chair.mog");
    let dir = mog_path.parent().map(|p| p.to_path_buf());

    let ok = compile::compile_mog(&src, dir.as_deref())
        .unwrap_or_else(|e| panic!("compile failed in stage {}: {}", e.stage, e.message));

    // GLB header: 12-byte preamble of magic 'glTF', u32 version, u32 length.
    assert!(ok.glb.len() > 12, "GLB unexpectedly small: {} bytes", ok.glb.len());
    assert_eq!(&ok.glb[0..4], b"glTF", "GLB missing magic");
    let version = u32::from_le_bytes(ok.glb[4..8].try_into().unwrap());
    assert_eq!(version, 2, "GLB version should be 2");
}

#[test]
fn parse_error_surfaces_as_parse_stage() {
    let err = compile::compile_mog("this is not a mog file {{{", None)
        .err()
        .expect("garbage input should fail");
    assert_eq!(err.stage, "parse", "expected parse stage, got: {}", err.message);
}

#[test]
fn empty_input_compiles_to_valid_glb() {
    // Empty source is a legal (if useless) .mog program. Pin that down so a
    // future grammar tightening that rejects it shows up as a deliberate
    // change here rather than a silent break for users with empty stubs.
    let ok = compile::compile_mog("", None)
        .unwrap_or_else(|e| panic!("empty input failed in stage {}: {}", e.stage, e.message));
    assert!(ok.glb.len() > 12);
    assert_eq!(&ok.glb[0..4], b"glTF");
}

#[test]
fn missing_module_import_is_diagnosed() {
    // `use "…"` is resolved relative to source_dir by FsLoader. Pointing it at
    // a non-existent module should produce a diagnostic rather than panic.
    let src = r#"
        use "definitely_does_not_exist.mog"
        meta (name = "x", version = "0.0", mogen_version = "0.1.1")
        scene { }
    "#;
    let tmp = std::env::temp_dir();
    let err = compile::compile_mog(src, Some(tmp.as_path()))
        .err()
        .expect("missing module should fail");
    assert!(
        matches!(err.stage, "parse" | "validate-ast" | "lower"),
        "unexpected stage for missing module: {} ({})",
        err.stage,
        err.message,
    );
}
