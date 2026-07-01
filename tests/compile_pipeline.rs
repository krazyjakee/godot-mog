//! Smoke-test the .mog → GLB pipeline outside Godot. The Rust portion of the
//! addon doesn't depend on any Godot runtime, so we can exercise it from a
//! plain integration test.

use std::path::PathBuf;

#[path = "../src/colliders.rs"]
mod colliders;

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

    let ok = compile::compile_mog(&src, dir.as_deref(), compile::CompileOptions::default())
        .unwrap_or_else(|e| panic!("compile failed in stage {}: {}", e.stage, e.message));

    // GLB header: 12-byte preamble of magic 'glTF', u32 version, u32 length.
    assert!(ok.glb.len() > 12, "GLB unexpectedly small: {} bytes", ok.glb.len());
    assert_eq!(&ok.glb[0..4], b"glTF", "GLB missing magic");
    let version = u32::from_le_bytes(ok.glb[4..8].try_into().unwrap());
    assert_eq!(version, 2, "GLB version should be 2");
}

#[test]
fn imposter_shader_resource_is_shipped_with_the_addon() {
    // The Rust patch in src/imposter.rs loads
    // `res://addons/godot_mog/imposter.gdshader` by name. If anyone moves
    // or renames the file, the patch silently falls back to the baked
    // spritesheet (visually broken from off-bake angles). This test
    // guards the on-disk layout so a rename surfaces at PR time.
    let shader = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("addons")
        .join("godot_mog")
        .join("imposter.gdshader");
    assert!(
        shader.exists(),
        "imposter shader missing at {} — godot_mog::imposter::patch_imposters \
         loads this by path and will degrade silently if it's gone",
        shader.display()
    );
    let body = std::fs::read_to_string(&shader).expect("read imposter.gdshader");
    // The shader's contract with the Rust patch is two named uniforms +
    // the spatial shader type — guard each one so a refactor that
    // renames `atlas` or drops the cylindrical-billboard vertex pass
    // breaks the test rather than the import.
    assert!(body.contains("shader_type spatial"));
    assert!(body.contains("uniform sampler2D atlas"));
    assert!(body.contains("uniform int view_count"));
}

#[test]
fn parse_error_surfaces_as_parse_stage() {
    let err = compile::compile_mog(
        "this is not a mog file {{{",
        None,
        compile::CompileOptions::default(),
    )
    .err()
    .expect("garbage input should fail");
    assert_eq!(err.stage, "parse", "expected parse stage, got: {}", err.message);
}

#[test]
fn empty_input_compiles_to_valid_glb() {
    // Empty source is a legal (if useless) .mog program. Pin that down so a
    // future grammar tightening that rejects it shows up as a deliberate
    // change here rather than a silent break for users with empty stubs.
    let ok = compile::compile_mog("", None, compile::CompileOptions::default())
        .unwrap_or_else(|e| panic!("empty input failed in stage {}: {}", e.stage, e.message));
    assert!(ok.glb.len() > 12);
    assert_eq!(&ok.glb[0..4], b"glTF");
}

#[test]
fn collider_aabb_round_trips_through_glb_extras() {
    // Compiles a tiny .mog that declares one `collider="aabb"` slab, then
    // checks that the decoder pulled the right shape + bounds out of the
    // GLB's JSON chunk. This is the load-bearing channel for the Godot
    // side, so it deserves a direct test independent of the engine.
    let src = r#"
        material "wood" (color=[0.5, 0.3, 0.2])
        scene {
          slab "floor" (size=[6, 0.1, 4], mat="wood", collider="aabb")
        }
    "#;
    let ok = compile::compile_mog(src, None, compile::CompileOptions::default())
        .unwrap_or_else(|e| panic!("compile failed: {} ({})", e.stage, e.message));

    // Colliders are keyed by glTF node index now (names aren't unique under
    // building expansion). Pull the single entry out — this test only emits
    // one collider so there's nothing to disambiguate.
    assert_eq!(ok.colliders.len(), 1, "expected exactly one collider entry");
    let spec = ok.colliders.values().next().expect("collider missing");
    match spec {
        colliders::ColliderSpec::Aabb { min, max } => {
            // Slabs anchor to their bottom face, so y goes [0, 0.1].
            assert!((max[0] - min[0] - 6.0).abs() < 1e-3, "x extent: {min:?}..{max:?}");
            assert!((max[1] - min[1] - 0.1).abs() < 1e-3, "y extent: {min:?}..{max:?}");
            assert!((max[2] - min[2] - 4.0).abs() < 1e-3, "z extent: {min:?}..{max:?}");
        }
        other => panic!("expected aabb collider, got {other:?}"),
    }
}

#[test]
fn duplicate_named_collider_nodes_each_get_an_entry() {
    // Regression: the building expander emits many nodes that share a name
    // across storeys (every `slab_floor`, every `step_0..7`, every `wall_N`,
    // etc.). The old name-keyed map collapsed them into one entry, and Godot
    // then renamed the duplicates at scene-generation time — net effect was
    // upper floors and the upper stair flight had no collision. Indexing by
    // glTF node index preserves every entry.
    let src = r#"
        material "concrete" (color=[0.78, 0.78, 0.75])
        building "office" (
          seed=2, style="office-core",
          floor_area=120, floors_above=2, rooms=4,
          windows=4, entrances=1, ceiling_height=2.8,
          door_w=0.95, door_h=2.1, staircases=1,
          mat="concrete",
        ) {
          room_type "office"   (kind=staff_only, density=2)
          room_type "corridor" (kind=public,     density=1)
        }
    "#;
    let ok = compile::compile_mog(src, None, compile::CompileOptions::default())
        .unwrap_or_else(|e| panic!("compile failed: {} ({})", e.stage, e.message));

    // Parse the GLB nodes array ourselves and count how many carry a
    // `collider`. The decoded map must have an entry per such node — no
    // collisions, no drops.
    let chunk_len = u32::from_le_bytes(ok.glb[12..16].try_into().unwrap()) as usize;
    let json = &ok.glb[20..20 + chunk_len];
    let doc: serde_json::Value = serde_json::from_slice(json).expect("parse glb json");
    let nodes = doc["nodes"].as_array().expect("nodes array");
    let collider_nodes = nodes
        .iter()
        .filter(|n| n.pointer("/extras/collider").is_some())
        .count();
    assert!(collider_nodes > 0, "test fixture should produce colliders");
    assert_eq!(
        ok.colliders.len(),
        collider_nodes,
        "every collider-bearing glTF node should appear once in the decoded map",
    );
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
    let err = compile::compile_mog(src, Some(tmp.as_path()), compile::CompileOptions::default())
        .err()
        .expect("missing module should fail");
    assert!(
        matches!(err.stage, "parse" | "validate-ast" | "lower"),
        "unexpected stage for missing module: {} ({})",
        err.stage,
        err.message,
    );
}

/// Read the GLB's JSON chunk (the `glTF` BIN container's first chunk) as a
/// `serde_json::Value`. Shared by the mesh/material-count assertions below.
fn glb_json(glb: &[u8]) -> serde_json::Value {
    let chunk_len = u32::from_le_bytes(glb[12..16].try_into().unwrap()) as usize;
    let json = &glb[20..20 + chunk_len];
    serde_json::from_slice(json).expect("parse glb json")
}

#[test]
fn hull_primitive_compiles_to_glb() {
    // `hull` lives in mogen-geom behind the `csg` feature this crate enables.
    // Guard that the convex-hull primitive survives the full lower → export
    // path the addon ships, so a mogen change that drops it surfaces here.
    let src = r#"
        material "concrete" (color=[0.55, 0.55, 0.52], roughness=0.9)
        scene {
          hull "blk" (
            points=[
              [-1, 0, -0.6], [1, 0, -0.6], [1, 0, 0.6], [-1, 0, 0.6],
              [-0.4, 0.8, -0.3], [0.7, 1.1, -0.3], [0.7, 1.1, 0.3], [-0.4, 0.8, 0.3]
            ],
            mat="concrete"
          )
        }
    "#;
    let ok = compile::compile_mog(src, None, compile::CompileOptions::default())
        .unwrap_or_else(|e| panic!("hull compile failed in stage {}: {}", e.stage, e.message));
    assert_eq!(&ok.glb[0..4], b"glTF", "GLB missing magic");
    let doc = glb_json(&ok.glb);
    assert!(
        !doc["meshes"].as_array().expect("meshes array").is_empty(),
        "hull should export at least one mesh",
    );
}

#[test]
fn per_face_box_materials_compile_to_glb() {
    // `box (faces=[…])` lowers to a meshless wrapper plus one frozen child per
    // distinct material. At the GLB boundary that means several meshes, each
    // bound to its own material — verify both made it through export.
    let src = r#"
        material "timber" (color=[0.55, 0.38, 0.20], roughness=0.7)
        material "lid"    (color=[0.72, 0.72, 0.78], metallic=0.85)
        scene {
          box "crate" (
            size=[1.2, 0.9, 1.2],
            faces=["timber", "timber", "lid", "timber", "timber", "timber"]
          )
        }
    "#;
    let ok = compile::compile_mog(src, None, compile::CompileOptions::default())
        .unwrap_or_else(|e| panic!("faced box compile failed in stage {}: {}", e.stage, e.message));
    assert_eq!(&ok.glb[0..4], b"glTF", "GLB missing magic");
    let doc = glb_json(&ok.glb);
    // Two distinct face materials → two meshes (5 timber faces grouped, 1 lid).
    assert_eq!(
        doc["meshes"].as_array().expect("meshes array").len(),
        2,
        "faced box should export one mesh per distinct face material",
    );
    assert_eq!(
        doc["materials"].as_array().expect("materials array").len(),
        2,
        "both face materials should reach the GLB",
    );
}
