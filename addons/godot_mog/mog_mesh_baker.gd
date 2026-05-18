@tool
class_name MogMeshBaker extends RefCounted

# Flattens a MoGen scene graph into a single ArrayMesh, surfaces merged by
# material. Split out of MogPrefab so other consumers (e.g. a future "freeze
# this Building.gd to a prefab" action) can re-use the logic without going
# through MogPrefab.bake().


# Flattens every MeshInstance3D under `root` into a single ArrayMesh with
# surfaces merged by material. One output surface per distinct material —
# MoGen trees / buildings emit hundreds of MeshInstance3D, easily blowing
# RenderingServer::MAX_MESH_SURFACES (256) without this pass.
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
