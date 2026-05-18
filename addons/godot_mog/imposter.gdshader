// MoGen imposter sampler — yaw-grid spritesheet.
//
// Pairs with the `bundle_lods_and_imposter` export option in mogen-export.
// The exporter bakes the source scene from N equally-spaced yaw angles into
// one horizontal spritesheet (default N = 8) and emits a billboard quad
// referencing that atlas. This shader:
//
//  - rotates the quad to face the camera around Y (cylindrical billboard),
//    so it always presents its full surface to the viewer;
//  - picks the atlas cell whose baked yaw is closest to the current
//    camera-to-quad direction, and samples that cell with the quad's own
//    UVs (which span [0, 1]^2 across the full atlas in the GLB);
//  - alpha-tests transparent atlas pixels (the bake clears to alpha=0) so
//    the silhouette is preserved.
//
// `view_count` is uniformised so the shader survives the exporter changing
// its default later. `yaw_offset` lets callers re-align cell 0 to a
// different world direction without re-baking.

shader_type spatial;
render_mode unshaded, cull_disabled, depth_prepass_alpha, blend_mix;

uniform sampler2D atlas : source_color, filter_linear_mipmap, repeat_disable;
uniform int view_count : hint_range(1, 64) = 8;
uniform float yaw_offset = 0.0;
uniform float alpha_cutoff : hint_range(0.0, 1.0) = 0.1;

// World-space position of the imposter's local origin. Computed once per
// vertex from `MODEL_MATRIX[3]` so the fragment shader can recover the
// camera-to-quad direction without a separate uniform.
varying vec3 v_world_origin;

void vertex() {
	vec3 origin = MODEL_MATRIX[3].xyz;
	v_world_origin = origin;

	// Cylindrical billboard: keep the local Y axis aligned with world Y and
	// rotate the local XZ plane so it faces the camera. The bake's pitch
	// was applied to the camera at bake time, so we don't re-tilt around X.
	vec3 to_cam = CAMERA_POSITION_WORLD - origin;
	to_cam.y = 0.0;
	if (length(to_cam) < 1e-5) {
		// Edge case: camera directly above/below the quad. Fall back to
		// world +Z so the math stays defined; the imposter will look
		// "edge-on" but at least won't NaN out.
		to_cam = vec3(0.0, 0.0, 1.0);
	}
	vec3 fwd = normalize(to_cam);
	vec3 right = normalize(cross(vec3(0.0, 1.0, 0.0), fwd));
	vec3 up = vec3(0.0, 1.0, 0.0);

	// Apply the model matrix's scale so a node-scaled imposter still has
	// the right footprint. Rotation is replaced by `billboard`.
	vec3 scale = vec3(
		length(MODEL_MATRIX[0].xyz),
		length(MODEL_MATRIX[1].xyz),
		length(MODEL_MATRIX[2].xyz)
	);
	mat3 billboard = mat3(right, up, fwd);
	vec3 world_pos = origin + billboard * (VERTEX * scale);

	POSITION = PROJECTION_MATRIX * VIEW_MATRIX * vec4(world_pos, 1.0);
}

void fragment() {
	vec3 to_cam = CAMERA_POSITION_WORLD - v_world_origin;
	to_cam.y = 0.0;
	float len = length(to_cam);
	if (len < 1e-5) {
		// Same degenerate-camera guard as the vertex shader.
		to_cam = vec3(0.0, 0.0, 1.0);
	} else {
		to_cam /= len;
	}

	// atan(x, z): yaw measured from +Z (the bake's cell-0 direction)
	// toward +X. Add yaw_offset before normalising so callers can rotate
	// the cell-0 alignment without re-baking the atlas.
	float yaw = atan(to_cam.x, to_cam.z) + yaw_offset;
	const float TAU = 6.28318530717958647692;
	yaw = mod(yaw + TAU, TAU);
	float t = yaw / TAU;
	int n = view_count;
	int cell = int(floor(t * float(n))) % n;

	float cell_w = 1.0 / float(n);
	vec2 cell_uv = vec2((float(cell) + UV.x) * cell_w, UV.y);

	vec4 src = texture(atlas, cell_uv);
	if (src.a < alpha_cutoff) {
		discard;
	}
	ALBEDO = src.rgb;
	ALPHA = src.a;
}
