@tool
extends RefCounted
class_name MogImposter

# Helpers for the imposter billboard mogen-export bakes alongside the main
# LOD chain. The shader handles cell selection per pixel; this script is the
# thin GDScript layer for the bits the shader can't see — finding the
# billboard inside an imported scene and toggling it against the MSFT_lod
# chain by camera distance.
#
# Usage:
#
#   var scene := load("res://my_prop.mog").instantiate()
#   add_child(scene)
#   var imposter := MogImposter.find_in(scene)
#   MogImposter.set_far_distance(imposter, 30.0)  # imposter shows past 30m
#
# `set_far_distance` configures Godot's built-in visibility-range fields so
# Godot itself does the swap on the render thread — no per-frame _process
# work required. Pair it with the MSFT_lod thresholds Godot already wired
# up on the source mesh (LOD0/1/2/3) for a clean four-stage transition.


## Find the first `MeshInstance3D` named "imposter" under `root`, or null
## if the asset wasn't exported with `bundle_lods_and_imposter`. Searches
## depth-first — assumes the imposter is at scene root, which is what
## mogen-export emits.
static func find_in(root: Node) -> MeshInstance3D:
	if root == null:
		return null
	if root is MeshInstance3D and root.name == &"imposter":
		return root
	for child in root.get_children():
		var hit := find_in(child)
		if hit != null:
			return hit
	return null


## Set the camera distance beyond which the imposter takes over. The
## imposter mesh becomes visible past `meters` and stays visible to
## infinity; pair with the MSFT_lod chain's last threshold so the swap is
## seamless. Passing 0 disables the cutover (imposter visible at all
## distances).
static func set_far_distance(imposter: MeshInstance3D, meters: float) -> void:
	if imposter == null:
		return
	imposter.visibility_range_begin = max(meters, 0.0)
	imposter.visibility_range_end = 0.0  # Godot convention: 0 = no max.
	imposter.visibility_range_fade_mode = GeometryInstance3D.VISIBILITY_RANGE_FADE_SELF


## Re-align the bake's cell 0 to a different world direction without
## re-baking the atlas. `radians` rotates the cell-pick lookup around the
## world Y axis. Useful when the source `.mog` was authored with its
## natural front facing a non-+Z direction.
static func set_yaw_offset(imposter: MeshInstance3D, radians: float) -> void:
	if imposter == null:
		return
	var mat := imposter.get_active_material(0)
	if mat is ShaderMaterial:
		mat.set_shader_parameter("yaw_offset", radians)


## Per-instance distance cull for MultiMesh consumers. Godot's
## `visibility_range_*` on a MultiMeshInstance3D tests the MMI node's
## origin, not the per-instance position, so it can't gate individual
## copies of a scattered MultiMesh (a forest of N trees). The shader
## reads `MODEL_MATRIX[3]` (which IS per-instance under MultiMesh) and
## discards the quad to a degenerate point when within `meters` of the
## camera, so each tree's imposter only shows past the cutover regardless
## of where the MMI node sits in the world. Pass 0 to disable.
##
## For single-Node consumers (a building's own imposter MeshInstance3D),
## prefer `set_far_distance` — Godot's engine-side visibility-range path
## is cheaper than touching the shader, and works correctly for
## non-MultiMesh cases.
static func set_min_distance_on_material(mat: Material, meters: float) -> void:
	if mat is ShaderMaterial:
		mat.set_shader_parameter("min_distance", max(meters, 0.0))
