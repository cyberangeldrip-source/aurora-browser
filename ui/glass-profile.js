'use strict';

const glassProfile = `
  // Signed distance to a rounded rectangle and its outward normal.
  vec3 glassContour(vec2 point, vec2 size, float radius) {
    vec2 centered = point - size * 0.5;
    vec2 q = abs(centered) - (size * 0.5 - radius);
    vec2 corner = max(q, vec2(0.0));
    float distance = length(corner) + min(max(q.x, q.y), 0.0) - radius;
    vec2 side = q.x > q.y ? vec2(1.0, 0.0) : vec2(0.0, 1.0);
    vec2 normal = max(q.x, q.y) > 0.0 ? normalize(corner) : side;
    return vec3(normal * sign(centered), distance);
  }

  vec3 glassBevel(vec3 edge, vec2 size, out float slope) {
    float width = clamp(min(size.x, size.y) * 0.18, 8.0, 25.0);
    slope = 1.0 - smoothstep(0.0, width, -edge.z);
    float facing = sqrt(1.0 - pow(slope * 0.97, 2.0));
    vec3 normal = vec3(edge.xy * slope * 0.97, facing);
    vec3 ray = refract(vec3(0.0, 0.0, -1.0), normal, 1.0 / 1.49);
    return vec3(-ray.xy * ((10.0 + width) / max(0.35, -ray.z)), facing);
  }

  vec3 lightGlassEdge(vec3 color, vec3 edge, float interaction, float brightness) {
    float depth = -edge.z;
    float upper = pow(max(0.0, dot(edge.xy, normalize(vec2(-0.58, -0.81)))), 2.6);
    float lower = pow(max(0.0, dot(edge.xy, normalize(vec2(0.66, 0.75)))), 3.7);
    float stroke = 1.0 - smoothstep(0.45, 1.9, depth);
    float innerRim = (depth - 2.5) / 2.8;
    float bevelLight = exp(-innerRim * innerRim);
    float glint = interaction * (1.0 - smoothstep(0.0, 7.0, depth));
    color *= 1.0 - (0.025 + 0.055 * lower) * bevelLight;
    color = mix(color, vec3(0.77, 0.90, 1.0), brightness * upper * bevelLight * 0.17);
    color = mix(color, vec3(0.86, 0.94, 1.0), glint * 0.14);
    return mix(color, vec3(0.94, 0.97, 1.0),
               stroke * (0.11 + 0.47 * upper + 0.17 * lower + 0.22 * interaction));
  }
`;
