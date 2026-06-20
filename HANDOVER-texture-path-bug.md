# Handover: texture-path bug report — verification + where to dig next

**For:** mogen core dev
**From:** godot-mog investigation (2026-06-20)
**Status:** Original bug report's diagnosis is misattributed. There *may* be a
real texture-path bug, but if so it lives in `mogen` (the library), not in the
`godot-mog` GDExtension. This doc hands off the parts I couldn't see from the
`godot-mog` side.

---

## TL;DR

A bug report claimed: *"a path-resolution bug in the MoGen Rust GDExtension
fires when it imports `template.glb`, generating a cached `.tres` that
references textures at the wrong paths; the importer strips the subdirectory,
goes up two levels, and prepends `..` to the bare filename."*

That diagnosis is **wrong for `godot-mog`**:

- `godot-mog` only registers an importer for `.mog` (`get_recognized_extensions`
  returns `["mog"]`). It **never imports `.glb`**. On-disk `.glb` files are
  handled by Godot's built-in `scene` importer (engine code), confirmed by
  `examples/repro_building.glb.import` → `importer="scene"`.
- `godot-mog` produces a `.scn` (PackedScene) with textures **embedded** in an
  in-memory GLB. It does **not** emit a `.tres`, and it holds **no external
  texture-path references** in its output.
- The "strip subdir / up two levels / prepend `..`" manipulation does not exist
  anywhere in `godot-mog`.
- Version confusion: the report says "MoGen v0.1.8"; `godot-mog` is `0.2.0`.
  `0.1.8/0.1.9` are the `mogen` path-dep versions.

So: if a real texture-path bug exists, it's in `mogen`'s texture resolution /
export, exercised through `godot-mog`'s `.mog` pipeline. **This is for you.**

---

## How godot-mog drives mogen (the call path that matters)

`.mog` import/runtime load → `compile::compile_mog` (`src/compile.rs`):

1. `mogen_dsl::parse(source)`
2. `mogen_validate::validate_ast_with_source(&ast, source_dir)`
3. `mogen_dsl::lower::lower_with_loader(&ast, source_dir, &mut FsLoader::new())`
4. `mogen_validate::validate_graph(&scene)`
5. **`scene.resolve_texture_paths(base)`** ← `base = source_dir` (the `.mog`
   file's directory). **This is the prime suspect.**
6. `mogen_export::build_glb_with_options(&scene, &opts, |_| {})` — reads texture
   files from disk (`FsTextureSource` / `std::fs::read`) and embeds them.

Important wrinkle from the `godot-mog` side (`src/godot_paths.rs`): before
compile, we rewrite every `res://…` / `user://…` URI in the source to an
**absolute** filesystem path via `ProjectSettings::globalize_path`. The doc
comment there asserts:

> "After this pass, `Scene::resolve_texture_paths` sees absolute paths and
> leaves them alone."

**That assumption is the thing to verify in mogen** (see Q1 below).

---

## What I could verify (godot-mog side) — all consistent, no bug found here

- Only `.mog` is imported; `.glb` is Godot's importer. (`examples/*.import`)
- Textures embedded, not referenced; no `.tres` emitted. (`grep` → 0 `.tres`)
- `source_dir` is correctly the `.mog` file's parent dir
  (`src/import_plugin/pipeline.rs:38-41`, globalized via ProjectSettings).
- `mogen` is consumed as a path-dep sibling checkout (`../mogen/crates/...`),
  features: dsl=`csg`, export=`textures,merge,lod,imposter`. (`Cargo.toml`)

## What I could NOT see (needs you — mogen source not in this repo)

The actual resolution + export logic. Specifically:

- `mogen_dsl`: `Scene::resolve_texture_paths(base)`
- `mogen_dsl`: how `texture = "…"` strings are parsed/stored pre-resolution
- `mogen_export`: `build_glb_with_options` / `FsTextureSource` read path
- `mogen_validate`: `validate_ast_with_source` (does it also touch tex paths?)

---

## Concrete questions to answer in mogen

**Q1 — Absolute-path passthrough.** In `resolve_texture_paths(base)`, what
happens when a `texture = "…"` value is **already an absolute path** (because
godot-mog globalized a `res://` URI before handing over the source)? Does it
truly "leave it alone," or does it unconditionally do
`base.join(texture)` / strip components / walk up parents? If it manipulates an
already-absolute path, that reproduces exactly the "wrong path" symptom the
report hand-waved at.

**Q2 — Relative subdir resolution.** For a relative `texture = "textures/uvexp/x_albedo.png"`
next to a `.mog` in `assets/models/levels/template/`, what absolute path comes
out? Report *claimed* the subdir gets stripped and `..` prepended. I can't
confirm or deny — please trace it. A unit test with a nested `textures/uvexp/`
layout would nail it.

**Q3 — Failure mode.** If resolution yields a non-existent path, where does it
fail? In this flow `build_glb_with_options` should hit a `std::fs::read` error
and bubble up as the `"export"` stage error (godot-mog logs
`godot_mog [export] …: …`). If instead a bad path is silently embedded /
written, that's a separate bug. Which is it?

**Q4 — `use "…"` imports vs textures.** Same `base` resolves both module
imports (`FsLoader`) and texture paths. Do they share resolution code? If a
relative-vs-absolute inconsistency exists, it may affect both.

---

## How to reproduce / instrument

1. Get the reporter's actual asset: the `.mog` (or `.glb`) + the
   `textures/uvexp/*.png` layout, and **which workflow** they used
   (`.mog` import via godot-mog, or `mogen build` → `.glb` → Godot's importer).
   These are different code paths; the report mixes them.
2. If `.mog`: write a `mogen` unit/integration test that calls
   `resolve_texture_paths` with (a) a relative `textures/uvexp/…` path and
   (b) an already-absolute path, asserting the resulting absolute path.
3. If `.glb`: this is **not** a mogen issue at import time — inspect the GLB's
   image URIs (e.g. `gltf-transform inspect`, or read the JSON chunk). Either
   the GLB embeds images (fine) or references external URIs that are wrong
   relative to the `.glb` — which points at `mogen-export`'s GLB writer or at
   how the file was authored, and is read by Godot's importer, not godot-mog.

## Notes / loose ends

- `examples/repro_building.glb` in this repo is a **git-LFS pointer stub**
  (the working tree has the 132-byte pointer text, real size 171748). If you
  test against it, make sure LFS is pulled. The report's opening line ("LFS is
  not the problem") may itself be wrong depending on the consumer's checkout —
  worth re-checking on the reporter's machine.
- The report's mention of a `.tres` and `.glb.import/template.scn.*.scn` cache
  naming does not match godot-mog's artifacts (`.godot/imported/<name>-<hash>.scn`).
  Treat the report's specifics as unreliable; rely on the reporter's raw repro,
  not their diagnosis.

## Decision needed from reporter before deep-diving

Which path produced the bug?
- **`.mog` via godot-mog** → mogen `resolve_texture_paths` / `mogen-export`
  (Q1–Q4 above).
- **`.glb` via Godot** → inspect GLB image URIs; likely `mogen-export` GLB
  writer or authoring, not the importer.
