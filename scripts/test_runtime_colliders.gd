#!/usr/bin/env -S godot --headless -s
# Smoke test for the MogLoader runtime collider pipeline.
#
# Compiles a small building .mog, walks the resulting node tree, and asserts
# that every mesh-bearing node ends up with a StaticBody3D + CollisionShape3D
# child. Run as:
#
#   godot --headless --path . -s scripts/test_runtime_colliders.gd
#
# Exits 0 on pass, 1 on any failure. Prints a summary either way so CI logs
# stay useful even when nothing's wrong.
extends SceneTree

const BUILDING_MOG := """
material "shell" (color=[0.78, 0.78, 0.75])
material "floor_mat" (color=[0.42, 0.40, 0.45])

building "structure" (
	seed=1, style="grid", roof="flat",
	floor_area=120, floors_above=2, rooms=4,
	windows=4, entrances=1, ceiling_height=2.8,
	door_w=0.95, door_h=2.1, staircases=1,
	mat="shell",
) {
	room_type "room"   (kind=private, density=2, mat="floor_mat")
	room_type "common" (kind=public,  density=1, mat="floor_mat")
}
"""

const CHAIR_MOG := """
material "wood" (color=[0.5, 0.3, 0.2])
scene {
	slab "seat" (size=[0.5, 0.05, 0.5], mat="wood", collider="aabb")
}
"""

var failures: int = 0

# mogen's building expander skips slot wrappers (doors, windows, skylights):
# those nodes are placeholders the host engine replaces with its own prefabs,
# which ship their own collision. Identify them by name prefix so the test
# doesn't expect colliders on the door/window frame meshes underneath.
const SLOT_NAME_PREFIXES := ["ext_door_", "int_door_", "window_", "skylight_"]

func _initialize() -> void:
	if not ClassDB.class_exists("MogLoader"):
		_fail("MogLoader class is not registered — is libgodot_mog.so loaded?")
		_finish()
		return

	# Chair: one slab with collider="aabb" → exactly one StaticBody3D, on the slab.
	_run_chair_case()
	# Building: every mesh node outside a door/window/skylight subtree gets a
	# trimesh collider; everything inside one gets none.
	_run_building_case()

	_finish()


func _run_chair_case() -> void:
	print("\n=== chair (single aabb collider) ===")
	var loader: Object = ClassDB.instantiate("MogLoader")
	var scene: Node = loader.call("load_source", CHAIR_MOG, "") as Node
	if scene == null:
		_fail("[chair] MogLoader.load_source returned null")
		return

	var meshes: Array[Node3D] = []
	var bodies: Array[StaticBody3D] = []
	_collect(scene, meshes, bodies)

	print("  total mesh nodes: %d" % meshes.size())
	print("  StaticBody3D nodes (anywhere): %d" % bodies.size())
	if meshes.size() != 1:
		_fail("[chair] expected 1 mesh node, got %d" % meshes.size())
	if bodies.size() != 1:
		_fail("[chair] expected 1 StaticBody3D, got %d" % bodies.size())
	if meshes.size() == 1 and not _has_collider_child(meshes[0]):
		_fail("[chair] StaticBody3D not parented under the seat mesh")
	scene.free()


func _run_building_case() -> void:
	print("\n=== building (trimesh on every non-slot mesh node) ===")
	var loader: Object = ClassDB.instantiate("MogLoader")
	var scene: Node = loader.call("load_source", BUILDING_MOG, "") as Node
	if scene == null:
		_fail("[building] MogLoader.load_source returned null")
		return

	var meshes: Array[Node3D] = []
	var bodies: Array[StaticBody3D] = []
	_collect(scene, meshes, bodies)

	# Partition mesh nodes by whether they live under a slot wrapper.
	var expected: Array[Node3D] = []
	var unexpected: Array[Node3D] = []
	for m in meshes:
		if _is_under_slot(m):
			unexpected.append(m)
		else:
			expected.append(m)

	var got_expected := 0
	var missing: Array[String] = []
	for m in expected:
		if _has_collider_child(m):
			got_expected += 1
		else:
			missing.append(m.name)

	var wrongly_attached: Array[String] = []
	for m in unexpected:
		if _has_collider_child(m):
			wrongly_attached.append(m.name)

	print("  total mesh nodes: %d (expected colliders: %d, slot-subtree: %d)" % [
		meshes.size(), expected.size(), unexpected.size()
	])
	print("  StaticBody3D nodes (anywhere): %d" % bodies.size())
	print("  colliders on expected nodes: %d / %d" % [got_expected, expected.size()])
	print("  colliders wrongly on slot-subtree meshes: %d" % wrongly_attached.size())

	if expected.size() == 0:
		_fail("[building] zero expected-collider nodes — pipeline failed to import")
		scene.free()
		return

	if got_expected != expected.size():
		_fail("[building] %d non-slot mesh node(s) missing a collider: %s" % [
			expected.size() - got_expected,
			_truncate_list(missing, 10)
		])
	if wrongly_attached.size() > 0:
		_fail("[building] %d slot-subtree mesh node(s) got an unwanted collider: %s" % [
			wrongly_attached.size(),
			_truncate_list(wrongly_attached, 10)
		])
	if bodies.size() != expected.size():
		_fail("[building] StaticBody3D total %d doesn't match expected %d (stray bodies somewhere?)" % [
			bodies.size(), expected.size()
		])

	scene.free()


func _is_under_slot(node: Node) -> bool:
	var n := node.get_parent()
	while n != null:
		var nm := str(n.name)
		for prefix in SLOT_NAME_PREFIXES:
			if nm.begins_with(prefix):
				return true
		n = n.get_parent()
	return false


func _truncate_list(items: Array, limit: int) -> String:
	var head := items.slice(0, limit)
	var s := ", ".join(head)
	if items.size() > limit:
		s += " ... (+%d more)" % (items.size() - limit)
	return s


func _collect(node: Node, meshes: Array[Node3D], bodies: Array[StaticBody3D]) -> void:
	if node is MeshInstance3D or ClassDB.is_parent_class(node.get_class(), "ImporterMeshInstance3D"):
		meshes.append(node as Node3D)
	if node is StaticBody3D:
		bodies.append(node as StaticBody3D)
	for child in node.get_children():
		_collect(child, meshes, bodies)


func _has_collider_child(node: Node) -> bool:
	for c in node.get_children():
		if c is StaticBody3D:
			for sc in c.get_children():
				if sc is CollisionShape3D:
					return true
	return false


func _fail(msg: String) -> void:
	failures += 1
	push_error(msg)
	print("FAIL: %s" % msg)


func _finish() -> void:
	if failures > 0:
		print("\nRESULT: %d failure(s)" % failures)
		quit(1)
	else:
		print("\nRESULT: all checks passed")
		quit(0)
