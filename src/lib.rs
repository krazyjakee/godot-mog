//! Godot 4 GDExtension addon: imports MoGen `.mog` source files.
//!
//! The pipeline mirrors the `mogen build` CLI: parse → validate AST → lower to
//! `SceneGraph` → validate graph → build a GLB into a `Vec<u8>`. The resulting
//! bytes are handed to Godot's own `GltfDocument`, which produces a node tree.
//!
//! Two entry points are registered:
//! - `MogImportPlugin` ([`import_plugin`]) — `EditorImportPlugin` subclass.
//!   Runs at editor import time and saves a `PackedScene` next to the source.
//! - `MogLoader` ([`runtime_loader`]) — `RefCounted` class callable from
//!   GDScript at runtime, returns a live `Node` without packing to disk.

mod colliders;
mod compile;
mod compile_cache;
mod godot_paths;
mod import_plugin;
mod imposter;
mod runtime_loader;
mod scene_build;
mod scene_cache;

use godot::prelude::*;

struct GodotMogExtension;

#[gdextension]
unsafe impl ExtensionLibrary for GodotMogExtension {}
