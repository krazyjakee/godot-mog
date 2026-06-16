@tool
class_name MogPrefab extends Resource

# A MoGen-baked "thing" ready for efficient instancing.
#
# Lifecycle:
#   source (DSL string) → MogLoader.load_source → scene-graph Node
#     → walk & merge MeshInstance3D surfaces by material (SurfaceTool)
#     → one ArrayMesh, one surface per material
#     → ImporterMesh.generate_lods to bake distance LODs in-place
#     → exposed on `mesh` for MeshInstance3D / MultiMeshInstance3D
#
# MultiMeshInstance3D honours per-instance LOD on the shared mesh, so a
# single MM rendering N copies still picks the right LOD per copy by
# screen-space size — no consumer code required. This is the main reason
# MogPrefab exists: collapse the raw MoGen scene-graph into a form Godot's
# built-in LOD + culling pipelines can drive directly.
#
# The bake is **persisted into the .tres** via `@export var mesh` so the
# slow MogLoader compile + meshoptimizer LOD pass runs once in the editor,
# never at runtime. `source_hash` is a SHA256 over (source + lod params)
# captured at bake time; `get_mesh()` compares it to the current params and
# transparently rebakes if anything drifted (so an out-of-date .tres
# self-heals on first use, just slowly). The inspector "Rebake" toggle
# forces immediate regeneration.

signal baked

@export_multiline var source: String = ""

@export_group("LOD")
## Multiplier applied to MoGen's generation-time mesh density via the DSL
## `lod_scale (value=N)` directive. Scales segment / ring / sample counts on
## every primitive — `0.5` ≈ half the polys, `2.0` ≈ double. Affects LOD0
## (the base mesh produced by MoGen) *before* meshoptimizer's distance LODs.
## For dense scatter content (forests, grass, debris) `0.3 – 0.6` is usually
## the right range; for hero props leave at `1.0`. NOTE: as of mogen 0.1.5
## `lod_scale` is honoured by primitives but NOT by `branch`, so tree-style
## consumers (Forest.gd) scale their per-branch attrs directly instead.
@export_range(0.05, 4.0, 0.05) var mogen_lod_scale: float = 1.0
## When true, the bake runs through ImporterMesh.generate_lods (meshoptimizer)
## to produce additional distance LODs on top of the MoGen-generation LOD0.
## Disable for very small meshes where LOD adds overhead without payoff, or
## for debugging.
@export var generate_lods: bool = true
## Normals whose neighbour angle is above this are kept hard during LOD
## simplification (preserves silhouette edges). Degrees.
@export_range(0.0, 90.0) var normal_split_angle: float = 25.0
## Normals whose neighbour angle is below this are merged during LOD
## simplification (smooths shallow folds). Degrees.
@export_range(0.0, 180.0) var normal_merge_angle: float = 60.0

@export_group("Bake")
## Inspector "button": flipping this re-runs `bake()` even if the hash matches,
## then clears itself. Use after upstream MoGen / addon updates where the same
## source might now produce a different mesh.
@export var rebake: bool = false:
	set(v):
		rebake = false
		bake()

## Persisted bake artifact. Saved into the .tres so consumers pay zero compile
## cost at runtime. If null on load (fresh resource, never baked), `get_mesh()`
## will produce it lazily.
@export var mesh: ArrayMesh

## SHA256 of (source + lod params) at the moment `bake()` ran. `get_mesh()`
## compares against the current params and re-bakes if anything drifted. Lets
## the user edit `source` and have the next consumer call self-heal.
@export var source_hash: String = ""

@export_group("Imposter")
## When true, `bake()` asks MogLoader for the imposter chain
## (`bundle_imposter=true`) and captures the resulting billboard quad +
## yaw-grid material into `imposter_mesh` below. mogen-export bakes the
## atlas as part of the GLB; the addon's import-side patch rebinds it to
## the yaw-grid shader before we see it, so the captured mesh is
## ready-to-render for a MeshInstance3D / MultiMeshInstance3D placed at
## the same world position as the main mesh.
@export var bundle_imposter: bool = true
## The "imposter" quad extracted from the compiled scene, with the
## yaw-grid `ShaderMaterial` already bound to surface 0. Null when
## `bundle_imposter` is off or mogen-export didn't emit one. Consumers
## render this past a distance threshold (Godot's `visibility_range_*` on
## a paired MeshInstance3D / MultiMeshInstance3D) to swap from the full
## mesh to the cheap billboard at far range.
@export var imposter_mesh: ArrayMesh


# Lazy accessor. Returns the cached mesh when it matches the current source/
# params, otherwise rebakes transparently. Most consumers call this on the
# resource straight off `preload(...)` and get the in-.tres bake for free.
func get_mesh() -> ArrayMesh:
	if mesh != null and source_hash == _compute_hash():
		return mesh
	bake()
	return mesh


# Compiles source via MogLoader, flattens the resulting scene graph into one
# ArrayMesh (surfaces merged by material), and (optionally) generates LODs.
# Updates `mesh` + `source_hash`, emits `baked` + `changed`. Idempotent.
func bake() -> ArrayMesh:
	mesh = null
	imposter_mesh = null

	var src := source.strip_edges()
	if src.is_empty():
		source_hash = ""
		emit_changed()
		return null
	if not ClassDB.class_exists("MogLoader"):
		push_warning("MogPrefab: MogLoader class missing — is the godot_mog "
			+ "GDExtension built and present in addons/godot_mog/bin/?")
		return null

	# Prepend a `lod_scale (value=N)` directive when the user has dialled
	# mogen_lod_scale off 1.0. The mogen-dsl lower pass reads any top-level
	# `lod_scale` node and applies it to every segment/ring/sample count
	# emitted below (see mogen/crates/mogen-dsl/src/lower/lod.rs). Skip at
	# exactly 1.0 so the source stays byte-identical to what the user
	# authored — keeps cache keys stable for any downstream consumer.
	if not is_equal_approx(mogen_lod_scale, 1.0):
		src = "lod_scale (value=%.4f)\n%s" % [mogen_lod_scale, src]

	var loader: Object = ClassDB.instantiate("MogLoader")
	# Prefabs intentionally skip MogLoader's per-element StaticBody3D pass:
	# physics for prefab-instanced content is the consumer's call (e.g.
	# MogField would attach a proximity-budgeted body pool for buildings).
	# Each generated MeshInstance3D's StaticBody sibling would just get
	# baked into nothing here anyway since we only walk visual surfaces.
	if "colliders_enabled" in loader:
		loader.set("colliders_enabled", false)
	# Ask mogen-export to bundle the imposter quad — peeled out below and
	# persisted alongside the main mesh so consumers can render it past a
	# distance threshold without a second MogLoader call.
	if "bundle_imposter" in loader:
		loader.set("bundle_imposter", bundle_imposter)

	var generated_v: Variant = loader.call("load_source", src, "")
	var generated: Node = generated_v as Node
	if generated == null:
		push_warning("MogPrefab: MogLoader failed to compile source "
			+ "(see godot_mog diagnostics in Output).")
		return null

	# One-shot audit dump of the post-import scene tree. Tells us where the
	# imposter node landed (or didn't), so _extract_imposter's depth-1
	# assumption can be validated against what Godot's glTF importer
	# actually emits. Remove once the imposter pipeline is settled.
	_dbg_dump_tree(generated, 0)

	# Peel out the "imposter" node before the surface-merge so it doesn't
	# get folded into the main mesh. Returns null if mogen-export didn't
	# emit one (or `bundle_imposter` was off) — main bake still proceeds.
	imposter_mesh = _extract_imposter(generated)
	print("[MogPrefab][audit] _extract_imposter returned: %s (surfaces=%d)"
		% [
			"null" if imposter_mesh == null else "ArrayMesh",
			0 if imposter_mesh == null else imposter_mesh.get_surface_count()
		])

	var arr_mesh: ArrayMesh = MogMeshBaker.bake_node_to_mesh(generated)
	generated.free()
	if arr_mesh == null:
		push_warning("MogPrefab: bake produced no geometry from the compiled "
			+ "MoGen scene graph.")
		return null

	if generate_lods:
		arr_mesh = _generate_lods(arr_mesh)

	mesh = arr_mesh
	source_hash = _compute_hash()
	baked.emit()
	emit_changed()
	return mesh


# Walks `root` looking for the mogen-export imposter node (MeshInstance3D
# named "imposter" at scene root). When found, copies its mesh out, normalises
# the atlas texture into a serializable form, and frees the node so the
# subsequent material-merge walk doesn't pull the imposter quad into the
# main mesh.
#
# Mogen places the imposter at the scene root (alongside the wrapper that
# holds the real geometry), and the godot-mog post-import rebinds its
# material to the yaw-grid ShaderMaterial — so by the time we see it the
# mesh is consumer-ready apart from the texture-serialization fix below.
static func _dbg_dump_tree(node: Node, depth: int) -> void:
	var indent := "  ".repeat(depth)
	var extra := ""
	if node is MeshInstance3D:
		var mi := node as MeshInstance3D
		var m: Mesh = mi.mesh
		var sc: int = m.get_surface_count() if m != null else 0
		var mat_cls := "<null>"
		if m != null and sc > 0:
			var mat: Material = m.surface_get_material(0)
			mat_cls = mat.get_class() if mat != null else "<null>"
		extra = " [MeshInstance3D mesh_surfaces=%d surface0_mat=%s]" % [sc, mat_cls]
	print("[MogPrefab][tree]%s%s (%s)%s" % [indent, node.name, node.get_class(), extra])
	for c in node.get_children():
		_dbg_dump_tree(c, depth + 1)


static func _extract_imposter(root: Node) -> ArrayMesh:
	for child in root.get_children():
		if child is MeshInstance3D and child.name == &"imposter":
			var mi := child as MeshInstance3D
			var out_mesh: Mesh = mi.mesh
			# Detach without freeing so the ArrayMesh ref stays alive past
			# the parent's free below. queue_free defers the destruction
			# until after we've stored the mesh on `self`.
			root.remove_child(child)
			child.queue_free()
			if out_mesh is ArrayMesh:
				_normalize_imposter_atlas(out_mesh as ArrayMesh)
				return out_mesh as ArrayMesh
			return null
	return null


# The atlas texture handed to us by the GLTF importer is a runtime-only
# Texture2D backed by the in-memory PNG bytes pulled out of the GLB's BIN
# chunk. ResourceSaver doesn't embed that as a sub-resource — the saved
# .tres ends up with a ShaderMaterial that has the shader bound but NO
# `shader_parameter/atlas` line, and the prefab renders white at runtime.
#
# Round-trip the atlas through `ImageTexture.create_from_image(tex.get_image())`
# so it becomes a fresh ImageTexture with no resource_path, which the
# saver does happily embed as a sub-resource. Cheap (no GPU copy — we just
# re-wrap the same Image) and idempotent.
static func _normalize_imposter_atlas(mesh: ArrayMesh) -> void:
	if mesh.get_surface_count() == 0:
		return
	var mat: Material = mesh.surface_get_material(0)
	if not (mat is ShaderMaterial):
		return
	var sm := mat as ShaderMaterial
	var atlas_v: Variant = sm.get_shader_parameter("atlas")
	if not (atlas_v is Texture2D):
		return
	var atlas := atlas_v as Texture2D
	var img: Image = atlas.get_image()
	if img == null:
		return
	# Decompress so the embedded sub-resource is uncompressed RGBA8 (the
	# bake target). PortableCompressedTexture2D would be smaller but
	# can't be created from GDScript without an explicit compress call.
	if img.is_compressed():
		var dec := img.decompress()
		if dec == OK:
			pass  # img mutated in place.
	var fresh := ImageTexture.create_from_image(img)
	sm.set_shader_parameter("atlas", fresh)


# Hash inputs: source string plus every bake-affecting param. Anything not in
# this list cannot trigger a self-heal rebake — make sure new params land
# here as they're added.
func _compute_hash() -> String:
	var key := "%s|%.4f|%s|%.3f|%.3f|%s" % [
		source,
		mogen_lod_scale,
		"1" if generate_lods else "0",
		normal_split_angle,
		normal_merge_angle,
		"1" if bundle_imposter else "0",
	]
	return key.sha256_text()


# Runs ImporterMesh.generate_lods over the merged ArrayMesh — the same path
# the GLTF importer uses. Result is an ArrayMesh with LOD index buffers
# baked in; MultiMeshInstance3D picks the appropriate LOD per instance by
# screen-space size automatically.
func _generate_lods(src: ArrayMesh) -> ArrayMesh:
	var importer := ImporterMesh.new()
	for i in range(src.get_surface_count()):
		var arrays: Array = src.surface_get_arrays(i)
		var mat: Material = src.surface_get_material(i)
		# add_surface(primitive, arrays, blend_shapes, lods, material, name, flags)
		importer.add_surface(Mesh.PRIMITIVE_TRIANGLES, arrays, [], {}, mat)
	importer.generate_lods(normal_merge_angle, normal_split_angle, [])
	var lod_mesh: ArrayMesh = importer.get_mesh()
	if lod_mesh == null:
		# Generation failed (rare — only on degenerate input). Fall back to
		# the un-LOD'd source so the caller still gets a usable mesh.
		return src
	return lod_mesh
