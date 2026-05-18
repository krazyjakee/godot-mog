//! Bridge between Godot's resource URIs (`res://`, `user://`) and the
//! filesystem paths the mogen compile pipeline expects.
//!
//! The `.mog` DSL knows nothing about Godot — it resolves `texture = "…"` and
//! `import "…"` paths as plain filesystem strings. So before handing source
//! text to `compile_mog` we rewrite any embedded `res://…` / `user://…` URIs
//! to absolute paths via `ProjectSettings::globalize_path`. After this pass,
//! `Scene::resolve_texture_paths` sees absolute paths and leaves them alone,
//! and `FsTextureSource` reads them with `std::fs::read` just like any other
//! file the CLI would have on disk.

use godot::classes::ProjectSettings;
use godot::prelude::*;

/// Replace every `res://…` and `user://…` URI in `source` with its absolute
/// filesystem path. URIs are terminated by `"`, `'`, or whitespace — which
/// matches how paths are written in the DSL (always inside a quoted string).
pub fn globalize_godot_uris(source: &str) -> String {
    let ps = ProjectSettings::singleton();
    let mut out = String::with_capacity(source.len());
    let mut rest = source;
    loop {
        let Some(pos) = next_uri_start(rest) else {
            out.push_str(rest);
            return out;
        };
        out.push_str(&rest[..pos]);
        let after = &rest[pos..];
        let end = after
            .find(|c: char| matches!(c, '"' | '\'') || c.is_whitespace())
            .unwrap_or(after.len());
        let uri = &after[..end];
        let abs = ps.globalize_path(&GString::from(uri)).to_string();
        out.push_str(&abs);
        rest = &after[end..];
    }
}

fn next_uri_start(s: &str) -> Option<usize> {
    match (s.find("res://"), s.find("user://")) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    }
}
