//! Decoder for the `extras.collider` sidecar that `mogen-export` writes onto
//! glTF nodes (see `mogen-export/src/writer.rs`, function `node_extras_object`).
//! The encoder writes one of three shapes per node:
//!
//! ```json
//! { "type": "aabb", "min": [x,y,z], "max": [x,y,z] }
//! { "type": "trimesh" }
//! { "type": "convex" }
//! ```
//!
//! We parse the GLB's JSON chunk ourselves rather than route through Godot's
//! `GltfDocument`, because gdext 0.4.5 doesn't expose per-node `extras` in a
//! stable way — and because the JSON is tiny so re-parsing is cheap.
//!
//! The decoded map is keyed by **glTF node index** (not node name). The
//! `building` expander emits many nodes that share a name across storeys —
//! `slab_floor`, `step_0..7`, `wall_N/E/S/W`, `interior_wall_*` — and Godot's
//! glTF importer rewrites duplicates with a numeric suffix to enforce
//! globally-unique scene node names. A name-keyed map silently dropped every
//! collider whose name lost the duplicate-name lottery (upper floors, upper
//! stair flights, second-storey walls). Indexing by glTF node index dodges
//! that entirely — `GltfState::get_scene_node(idx)` resolves the (possibly
//! renamed) runtime node for us.

use std::collections::HashMap;

#[derive(Debug, Clone)]
pub enum ColliderSpec {
    /// Axis-aligned box in node-local space. Bounds are post-deformation
    /// (mogen computes them after attach / conform / skin binding).
    Aabb { min: [f32; 3], max: [f32; 3] },
    /// Use the node's own mesh as a concave (trimesh) collider. Auto-tagged
    /// by mogen's `building` expander on every wall/floor/ceiling/roof/stair.
    Trimesh,
    /// Convex hull of the node's mesh. Reserved by mogen for future DSL use.
    Convex,
}

/// Parse the GLB and return a map from glTF **node index** → collider spec.
/// Returns an empty map if the bytes don't look like a GLB, the JSON chunk
/// is malformed, or no nodes carry colliders. Never panics — collider data
/// is advisory; a corrupt sidecar shouldn't sink the whole import.
pub fn extract_colliders(glb: &[u8]) -> HashMap<i32, ColliderSpec> {
    let mut out = HashMap::new();
    let Some(json) = read_glb_json_chunk(glb) else { return out };
    let Ok(doc) = serde_json::from_slice::<serde_json::Value>(json) else { return out };
    let Some(nodes) = doc.get("nodes").and_then(|v| v.as_array()) else { return out };

    for (idx, node) in nodes.iter().enumerate() {
        let Some(collider) = node.get("extras").and_then(|e| e.get("collider")) else { continue };
        if let Some(spec) = parse_collider_spec(collider) {
            out.insert(idx as i32, spec);
        }
    }
    out
}

fn parse_collider_spec(v: &serde_json::Value) -> Option<ColliderSpec> {
    match v.get("type")?.as_str()? {
        "aabb" => Some(ColliderSpec::Aabb {
            min: parse_vec3(v.get("min")?)?,
            max: parse_vec3(v.get("max")?)?,
        }),
        "trimesh" => Some(ColliderSpec::Trimesh),
        "convex" => Some(ColliderSpec::Convex),
        _ => None,
    }
}

fn parse_vec3(v: &serde_json::Value) -> Option<[f32; 3]> {
    let arr = v.as_array()?;
    if arr.len() != 3 { return None; }
    Some([
        arr[0].as_f64()? as f32,
        arr[1].as_f64()? as f32,
        arr[2].as_f64()? as f32,
    ])
}

/// Returns the body bytes of the JSON chunk (chunk 0) of a GLB container.
/// The spec guarantees chunk 0 is JSON and starts immediately after the
/// 12-byte container header. Trailing 0x20 padding inside the chunk is
/// harmless — `serde_json` skips whitespace.
fn read_glb_json_chunk(glb: &[u8]) -> Option<&[u8]> {
    if glb.len() < 20 || &glb[0..4] != b"glTF" { return None; }
    let chunk_len = u32::from_le_bytes(glb[12..16].try_into().ok()?) as usize;
    if &glb[16..20] != b"JSON" { return None; }
    glb.get(20..20 + chunk_len)
}
