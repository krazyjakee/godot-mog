//! Smoke-test the .mog → GLB pipeline outside Godot. The Rust portion of the
//! addon doesn't depend on any Godot runtime, so we can exercise it from a
//! plain integration test.

use std::path::PathBuf;

#[path = "../src/compile.rs"]
mod compile;

#[test]
fn chair_mog_compiles_to_glb() {
    let mog_path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("examples/chair.mog");
    let src = std::fs::read_to_string(&mog_path).expect("read chair.mog");
    let dir = mog_path.parent().map(|p| p.to_path_buf());

    let ok = compile::compile_mog(&src, dir.as_deref())
        .unwrap_or_else(|e| panic!("compile failed in stage {}: {}", e.stage, e.message));

    // GLB header: magic 'glTF' + version 2.
    assert!(ok.glb.len() > 12, "GLB unexpectedly small: {} bytes", ok.glb.len());
    assert_eq!(&ok.glb[0..4], b"glTF", "GLB missing magic");
}
