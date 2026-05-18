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

@export_group("Impostor")
## Atlas of N silhouette renders around the Y axis (laid out 1×N as a wide
## strip). Sampled by mog_impostor.gdshader on the billboard quad: the
## fragment shader picks the tile whose angle is closest to the camera-to-
## instance direction in world space. Populated by `MogImpostorBaker` (which
## needs a rendering context — runs from a scene-based tool, not headless
## --script). Null means impostors are disabled for this prefab.
@export var impostor_atlas: Texture2D
## Number of Y-axis angles captured into the atlas (atlas width = this ×
## impostor_resolution). 8 is enough for trees; below 6 visible angle pops
## become obvious as the camera orbits.
@export_range(4, 16) var impostor_angles: int = 8
## Per-tile resolution. 256² × 8 angles = 2048×256 atlas (~2 MB at RGBA8).
@export_range(64, 1024) var impostor_resolution: int = 256
## World-space (width, height) of the billboard quad that consumers should
## draw with this impostor. Computed at bake time from the mesh AABB so the
## quad matches the captured silhouette extent.
@export var impostor_size: Vector2 = Vector2(2.0, 3.0)
## Y offset (world units) applied to the billboard pivot relative to the
## instance origin. Trees pivot at the trunk base, so impostor_y_offset =
## mesh_height * 0.5 keeps the silhouette centered when the quad is placed
## at the same transform as the LOD mesh. Captured by the baker.
@export var impostor_y_offset: float = 0.0
## SHA256 marker for the (mesh + angles + resolution) combo at bake time.
## Lets a consumer detect "atlas exists but is stale relative to the mesh"
## without re-baking the impostor on every load.
@export var impostor_hash: String = ""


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

	var generated_v: Variant = loader.call("load_source", src, "")
	var generated: Node = generated_v as Node
	if generated == null:
		push_warning("MogPrefab: MogLoader failed to compile source "
			+ "(see godot_mog diagnostics in Output).")
		return null

	var arr_mesh: ArrayMesh = bake_node_to_mesh(generated)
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


# Hash inputs: source string plus every bake-affecting param. Anything not in
# this list cannot trigger a self-heal rebake — make sure new params land
# here as they're added.
func _compute_hash() -> String:
	var key := "%s|%.4f|%s|%.3f|%.3f" % [
		source,
		mogen_lod_scale,
		"1" if generate_lods else "0",
		normal_split_angle,
		normal_merge_angle,
	]
	return key.sha256_text()


# Flattens every MeshInstance3D under `root` into a single ArrayMesh with
# surfaces merged by material. One output surface per distinct material —
# MoGen trees / buildings emit hundreds of MeshInstance3D, easily blowing
# RenderingServer::MAX_MESH_SURFACES (256) without this pass.
#
# Exposed as a static helper so other consumers (e.g. a future "freeze this
# Building.gd to a prefab" action) can re-use the logic without going
# through bake().
static func bake_node_to_mesh(root: Node) -> ArrayMesh:
	var by_mat: Dictionary = {}
	_bake_walk(root, Transform3D.IDENTITY, true, by_mat)
	if by_mat.is_empty():
		return null
	var out := ArrayMesh.new()
	for entry in by_mat.values():
		var st: SurfaceTool = entry[0]
		var mat: Material = entry[1]
		var src_mesh: ArrayMesh = st.commit()
		if src_mesh == null or src_mesh.get_surface_count() == 0:
			continue
		var arrays: Array = src_mesh.surface_get_arrays(0)
		out.add_surface_from_arrays(Mesh.PRIMITIVE_TRIANGLES, arrays)
		if mat != null:
			out.surface_set_material(out.get_surface_count() - 1, mat)
	if out.get_surface_count() == 0:
		return null
	return out


# Walks the generated scene graph and funnels each source surface into the
# SurfaceTool bucket for its material. `SurfaceTool.append_from` applies the
# accumulated transform inline, so we don't need to massage vertex / normal /
# tangent arrays by hand. The wrapper's own transform is intentionally
# skipped (is_root branch) so the bake is authored in wrapper-local space —
# e.g. a tree's origin sits at the trunk base regardless of any pos attr.
static func _bake_walk(node: Node, parent_xf: Transform3D, is_root: bool,
		by_mat: Dictionary) -> void:
	var xf: Transform3D = parent_xf
	if node is Node3D and not is_root:
		xf = parent_xf * (node as Node3D).transform

	if node is MeshInstance3D:
		var mi := node as MeshInstance3D
		var src: Mesh = mi.mesh
		if src != null:
			for i in range(src.get_surface_count()):
				var mat: Material = mi.get_active_material(i)
				if mat == null:
					mat = src.surface_get_material(i)
				var key: String = ("_null" if mat == null
					else str(mat.get_instance_id()))
				var bucket_v: Variant = by_mat.get(key, null)
				var st: SurfaceTool
				if bucket_v == null:
					st = SurfaceTool.new()
					st.begin(Mesh.PRIMITIVE_TRIANGLES)
					by_mat[key] = [st, mat]
				else:
					st = (bucket_v as Array)[0]
				st.append_from(src, i, xf)

	for c in node.get_children():
		_bake_walk(c, xf, false, by_mat)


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
