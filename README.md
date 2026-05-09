# godot_mog

A Godot 4 GDExtension addon that imports [MoGen](https://moghub.org/download) `.mog` source files
as Godot scenes.

When Godot's editor sees a `.mog` file under `res://`, the addon parses it,
lowers it through the same pipeline `mogen build` uses, exports a glTF binary
in memory, and hands the bytes to Godot's `GltfDocument`. The result is saved
as a `PackedScene` you can instance like any other `.scn`.

## Layout

```
godot-mog/
├── Cargo.toml             # Rust crate (cdylib)
├── src/
│   ├── lib.rs             # gdext entry point
│   ├── compile.rs         # .mog → GLB bytes (no Godot types)
│   └── import_plugin.rs   # EditorImportPlugin subclass
├── addons/godot_mog/
│   ├── plugin.cfg         # editor plugin manifest
│   ├── plugin.gd          # registers MogImportPlugin on enter_tree
│   └── godot_mog.gdextension
├── examples/chair.mog     # sample asset
└── project.godot
```

The Cargo build artifact lives at `target/{debug,release}/libgodot_mog.{dylib,so,dll}`,
which is exactly where `godot_mog.gdextension` looks for it.
A `target/.gdignore` keeps the editor from scanning the build tree.

## Build

The crate path-depends on a sibling `mogen` checkout — clone it next to this
repo before building:

```
parent/
├── mogen/         # https://github.com/<…>/mogen
└── godot-mog/     # this repo
```

Then build the GDExtension library:

```sh
cargo build           # debug build → target/debug/libgodot_mog.{dylib,so,dll}
cargo build --release # release build → target/release/...
```

`godot_mog.gdextension` points at `res://target/{debug,release}/...`, so the
Rust crate **must be built before opening the project in Godot** — otherwise
the editor will fail to load the addon.

After a successful build, open this folder in Godot 4.3+. The first import of
any `.mog` file will run the Rust pipeline; output goes to Godot's
`.godot/imported/` cache as a `PackedScene`.

## Dependencies

- A sibling `../mogen` checkout (see above).
- A working C++ toolchain plus `cmake`: the `mogen-geom` CSG feature pulls in
  [`manifold-csg`](https://crates.io/crates/manifold-csg), which builds
  Google's Manifold C++ library on the first build.
- The `godot` crate is pinned to `=0.4.5` in `Cargo.toml` — the gdext ABI
  moves between point releases, so bump that pin deliberately rather than
  letting `cargo update` walk it forward.

## Trying the demo

1. `cargo build`
2. Open the project folder in Godot 4.
3. Enable `godot_mog` under **Project → Project Settings → Plugins** if it
   isn't already on.
4. Double-click `examples/chair.mog` in the FileSystem dock — Godot will
   import it and you can drag the resulting scene into a `Node3D`.

Editor errors and warnings (parse, validation, lowering, export failures)
are printed to Godot's Output panel with the `godot_mog [code] file: message`
prefix.
