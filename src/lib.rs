//! Godot 4 GDExtension addon: imports MoGen `.mog` source files.
//!
//! The pipeline mirrors the `mogen build` CLI: parse → validate AST → lower to
//! `SceneGraph` → validate graph → build a GLB into a `Vec<u8>`. The resulting
//! bytes are handed to Godot's own `GltfDocument`, which produces a
//! `PackedScene` saved next to the source file.

mod compile;
mod import_plugin;

use godot::prelude::*;

struct GodotMogExtension;

#[gdextension]
unsafe impl ExtensionLibrary for GodotMogExtension {}
