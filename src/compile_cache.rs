//! On-disk cache for `compile_mog()` outputs.
//!
//! Per-source compile dominates startup when many `.mog` strings need to be
//! turned into GLBs at once — slop-land's POI building system needs 26 of
//! them, ~500ms each (90% spent in the imposter yaw-grid bake). Imposter
//! atlases are pure functions of the source text: bake once, store the GLB
//! bytes on disk, hand them back next time.
//!
//! Format on disk is a tiny binary envelope, NOT a Serde container — we
//! want zero serde dependency overhead and the data we need to store is
//! small enough that hand-rolling beats pulling in bincode.
//!
//! Layout per cache file:
//!   magic   : 4 bytes  "MGC1"
//!   version : u32 LE   bump when envelope changes
//!   glb_len : u32 LE
//!   glb     : `glb_len` bytes
//!   tm_count: u32 LE   transmissive_materials count
//!   tm[i]   : { name_len: u16 LE, name: utf8 bytes, factor: f32 LE }
//!
//! Colliders are NOT cached because `extract_colliders()` re-parses them
//! directly from the GLB's `extras.collider` entries — running it on the
//! cached GLB at load time is sub-millisecond.

use std::fs;
use std::io::{Read, Write};
use std::path::Path;

use crate::colliders::extract_colliders;
use crate::compile::{compile_mog, CompileErr, CompileOk, CompileOptions};

const MAGIC: &[u8; 4] = b"MGC1";
const ENVELOPE_VERSION: u32 = 1;

/// Compute the cache key for the GLB compile cache (`.mgc` files).
///
/// Includes the package version so a bump that changes mogen-export output
/// invalidates every entry transparently — no manual cache busting needed.
///
/// `colliders_enabled` is **not** part of this key: colliders are encoded in
/// glTF extras and extracted from the GLB at assemble time (see
/// [`crate::colliders::extract_colliders`]), so the same `.mgc` serves both
/// colliders-on and colliders-off callers. The *scene* cache, which stores
/// the post-assembly Godot tree, does have to discriminate — see
/// [`scene_cache_key`].
pub fn cache_key(source: &str, options: CompileOptions) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(env!("CARGO_PKG_VERSION").as_bytes());
    hasher.update(&[0u8]);
    hasher.update(source.as_bytes());
    hasher.update(&[0u8, options.bundle_imposter as u8]);
    // First 16 bytes = 32 hex chars — plenty for collision avoidance on the
    // tens-of-thousands of sources a project might cache over its lifetime.
    let hash = hasher.finalize();
    let hex: String = hash.as_bytes().iter().take(16)
        .map(|b| format!("{:02x}", b))
        .collect();
    hex
}

/// Compute the cache key for the scene cache (`.scn` files).
///
/// Same hash inputs as [`cache_key`] plus `colliders_enabled`, because the
/// assembled tree either contains or omits `StaticBody3D` / `CollisionShape3D`
/// leaves depending on that flag. Using a flag-aware key here means callers
/// that toggle the flag between runs see fresh cache entries instead of
/// recycling a tree that doesn't match the requested physics state.
pub fn scene_cache_key(
    source: &str,
    options: CompileOptions,
    colliders_enabled: bool,
) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(env!("CARGO_PKG_VERSION").as_bytes());
    hasher.update(&[0u8]);
    hasher.update(source.as_bytes());
    hasher.update(&[0u8, options.bundle_imposter as u8, colliders_enabled as u8]);
    let hash = hasher.finalize();
    let hex: String = hash.as_bytes().iter().take(16)
        .map(|b| format!("{:02x}", b))
        .collect();
    hex
}

/// Read `path` as a cache envelope. Returns `Ok(None)` for "missing or
/// malformed" so the caller transparently falls back to compile-from-scratch.
/// Returns `Err` only for genuinely surprising I/O conditions.
fn read_cache(path: &Path) -> std::io::Result<Option<(Vec<u8>, Vec<(String, f32)>)>> {
    let mut f = match fs::File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let mut header = [0u8; 12];
    if f.read_exact(&mut header).is_err() {
        return Ok(None);
    }
    if &header[0..4] != MAGIC {
        return Ok(None);
    }
    let version = u32::from_le_bytes([header[4], header[5], header[6], header[7]]);
    if version != ENVELOPE_VERSION {
        return Ok(None);
    }
    let glb_len = u32::from_le_bytes([header[8], header[9], header[10], header[11]]) as usize;
    // Sanity bound — any well-formed cache file is bytes, not gigabytes.
    if glb_len > 256 * 1024 * 1024 {
        return Ok(None);
    }
    let mut glb = vec![0u8; glb_len];
    if f.read_exact(&mut glb).is_err() {
        return Ok(None);
    }
    let mut tm_count_buf = [0u8; 4];
    if f.read_exact(&mut tm_count_buf).is_err() {
        return Ok(None);
    }
    let tm_count = u32::from_le_bytes(tm_count_buf) as usize;
    if tm_count > 1_000_000 {
        return Ok(None);
    }
    let mut tm = Vec::with_capacity(tm_count);
    for _ in 0..tm_count {
        let mut name_len_buf = [0u8; 2];
        if f.read_exact(&mut name_len_buf).is_err() {
            return Ok(None);
        }
        let name_len = u16::from_le_bytes(name_len_buf) as usize;
        let mut name_bytes = vec![0u8; name_len];
        if f.read_exact(&mut name_bytes).is_err() {
            return Ok(None);
        }
        let name = match String::from_utf8(name_bytes) {
            Ok(s) => s,
            Err(_) => return Ok(None),
        };
        let mut factor_buf = [0u8; 4];
        if f.read_exact(&mut factor_buf).is_err() {
            return Ok(None);
        }
        let factor = f32::from_le_bytes(factor_buf);
        tm.push((name, factor));
    }
    Ok(Some((glb, tm)))
}

/// Write a cache envelope. Cache misses on read are non-fatal; write
/// failures are too — log via the caller and move on with the freshly
/// compiled result.
fn write_cache(
    path: &Path,
    glb: &[u8],
    transmissive_materials: &[(String, f32)],
) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    // Write to a sibling temp file then rename so a concurrent read never
    // sees a half-written file (matters when several parallel compiles
    // produce the same key, e.g. duplicate sources in a batch).
    let tmp = path.with_extension("tmp");
    {
        let mut f = fs::File::create(&tmp)?;
        f.write_all(MAGIC)?;
        f.write_all(&ENVELOPE_VERSION.to_le_bytes())?;
        f.write_all(&(glb.len() as u32).to_le_bytes())?;
        f.write_all(glb)?;
        f.write_all(&(transmissive_materials.len() as u32).to_le_bytes())?;
        for (name, factor) in transmissive_materials {
            let bytes = name.as_bytes();
            // Names are short identifiers; u16 is plenty (mogen caps at
            // ~64 chars typical).
            let trimmed_len = bytes.len().min(u16::MAX as usize);
            f.write_all(&(trimmed_len as u16).to_le_bytes())?;
            f.write_all(&bytes[..trimmed_len])?;
            f.write_all(&factor.to_le_bytes())?;
        }
    }
    fs::rename(&tmp, path)
}

/// Try the cache. On miss, run `compile_mog` and best-effort write the result.
/// Returns the same shape as `compile_mog` so the call site is a drop-in.
///
/// `source_dir` is forwarded to `compile_mog` unchanged. It does NOT enter
/// the cache key — the same source text resolved against two different
/// import roots is a different scene, but Building.gd (the only current
/// caller) always passes the same empty base so the distinction is moot for
/// now. If a future caller needs per-source-dir variation, hash
/// `source_dir` into the key.
pub fn compile_mog_cached(
    source: &str,
    source_dir: Option<&Path>,
    options: CompileOptions,
    cache_dir: Option<&Path>,
) -> Result<(CompileOk, bool), CompileErr> {
    let cache_dir = match cache_dir {
        Some(d) => d,
        None => {
            // No cache configured — straight passthrough.
            return compile_mog(source, source_dir, options).map(|ok| (ok, false));
        }
    };

    let key = cache_key(source, options);
    let path = cache_dir.join(format!("{key}.mgc"));

    if let Ok(Some((glb, transmissive_materials))) = read_cache(&path) {
        let colliders = extract_colliders(&glb);
        return Ok((
            CompileOk { glb, warnings: Vec::new(), transmissive_materials, colliders },
            true, // cache hit
        ));
    }

    let compiled = compile_mog(source, source_dir, options)?;
    // Best-effort write — failure is non-fatal; the caller logs at most one
    // aggregate warning so a write-protected cache dir doesn't spam the log.
    let _ = write_cache(&path, &compiled.glb, &compiled.transmissive_materials);
    Ok((compiled, false))
}
