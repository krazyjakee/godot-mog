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
// `unshaded` is deliberately OFF: the atlas bake captures the model under
// mogen-render's fixed-direction light, but a forest of imposters mixed
// with lit terrain looks obviously wrong if the imposters don't also
// respond to the scene's directional/ambient light. We pay a "double
// lighting" cost (baked + runtime) for that consistency — the bake is
// uniform enough that the result reads correctly at distance.
//
// `cull_disabled` keeps both sides of the quad visible (the cylindrical
// billboard math can flip the apparent winding).
//
// NOTE: we deliberately do NOT use `blend_mix` + `depth_prepass_alpha`.
// That pair runs the fragment shader once in the depth prepass (for the
// alpha discard check) AND again in the transparent pass, and the discard
// happens in BOTH. Switching to plain opaque-with-discard puts imposters
// in the opaque pass: each instance writes depth for its solid pixels, so
// any terrain pixel rasterised after the imposter and occluded by it gets
// early-Z rejected — terrain's ~60-tap fragment shader never runs for
// those pixels. The discard cost itself is paid once per pixel (in the
// opaque pass + an automatic depth prepass that uses the same discard).
// Loss vs the old setup: imposter alpha edges are hard-cutoff at
// `alpha_cutoff` rather than smoothly blended — at the 60-90m cutover
// distance the difference is invisible, and the early-Z win dwarfs it.
render_mode cull_disabled;

uniform sampler2D atlas : source_color, filter_linear_mipmap, repeat_disable, hint_default_white;
uniform int view_count : hint_range(1, 64) = 8;
uniform float yaw_offset = 0.0;
uniform float alpha_cutoff : hint_range(0.0, 1.0) = 0.1;
// Per-instance distance cull. Imposters under this many world units from
// the camera are collapsed to a degenerate point so they don't render —
// works correctly for MultiMesh because `MODEL_MATRIX[3]` is each
// instance's own world position. Set this to the same value consumers
// use as the main-mesh `visibility_range_end` so the swap is seamless.
// 0 disables (imposter visible at all distances).
uniform float min_distance : hint_range(0.0, 1000.0) = 0.0;

// World-space position of the imposter's local origin. Computed once per
// vertex from `MODEL_MATRIX[3]` so the fragment shader can recover the
// camera-to-quad direction without a separate uniform.
varying vec3 v_world_origin;

void vertex() {
	vec3 origin = MODEL_MATRIX[3].xyz;
	v_world_origin = origin;

	// Per-instance distance cull. MultiMesh's GeometryInstance3D-level
	// visibility_range is computed from the MMI node's origin, not the
	// per-instance origin, so it can't gate individual instances of a
	// scattered MultiMesh (a forest of N trees). Do the cull here using
	// MODEL_MATRIX[3] (per-instance under MultiMesh) and collapse the
	// quad to a clipped point if we're within min_distance — the
	// rasterizer drops the triangle, no fragment work.
	//
	// `if/else` rather than `return`: Godot's shader compiler rejects
	// early returns inside `vertex`/`fragment`.
	vec3 cam_to_origin = CAMERA_POSITION_WORLD - origin;
	bool culled = (min_distance > 0.0
			&& dot(cam_to_origin, cam_to_origin) < min_distance * min_distance);
	if (culled) {
		POSITION = vec4(2.0, 2.0, 2.0, 1.0);  // outside NDC clip volume.
	} else {
		// Cylindrical billboard: keep the local Y axis aligned with world
		// Y and rotate the local XZ plane so it faces the camera. The
		// bake's pitch was applied to the camera at bake time, so we
		// don't re-tilt around X.
		vec3 to_cam = cam_to_origin;
		to_cam.y = 0.0;
		if (length(to_cam) < 1e-5) {
			// Edge case: camera directly above/below the quad. Fall back
			// to world +Z so the math stays defined; the imposter will
			// look "edge-on" but at least won't NaN out.
			to_cam = vec3(0.0, 0.0, 1.0);
		}
		vec3 fwd = normalize(to_cam);
		vec3 right = normalize(cross(vec3(0.0, 1.0, 0.0), fwd));
		vec3 up = vec3(0.0, 1.0, 0.0);

		// Apply the model matrix's scale so a node-scaled imposter still
		// has the right footprint. Rotation is replaced by `billboard`.
		vec3 scale = vec3(
			length(MODEL_MATRIX[0].xyz),
			length(MODEL_MATRIX[1].xyz),
			length(MODEL_MATRIX[2].xyz)
		);
		mat3 billboard = mat3(right, up, fwd);
		vec3 world_pos = origin + billboard * (VERTEX * scale);

		POSITION = PROJECTION_MATRIX * VIEW_MATRIX * vec4(world_pos, 1.0);

		// Rewrite NORMAL so the lighting pipeline treats the billboarded
		// quad as a camera-facing surface. Without `unshaded`, the source
		// quad's hardcoded +Z normal would produce arbitrary shading
		// depending on the camera angle. The cleanest billboard-friendly
		// normal is the same world-space `fwd` we billboarded toward —
		// fed through MODEL_NORMAL_MATRIX's inverse so Godot's automatic
		// model→view normal transform reproduces it. For our quads the
		// inverse-transpose is just the transpose (uniform scale, no
		// shear) so we use the transpose path.
		NORMAL = transpose(mat3(MODEL_MATRIX)) * fwd;
	}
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
	// Godot's spatial-shader preamble already defines TAU as a global
	// constant, so don't redeclare it here (4.6 raises "Redefinition of
	// 'TAU'" and refuses to compile the shader).
	float yaw = atan(to_cam.x, to_cam.z) + yaw_offset;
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
