//! Metal Shading Language for ASTRIX Vision.
//!
//! The engine compiles these kernels at runtime; there is no Xcode Metal build step and no
//! checked-in `.metallib`. The flow kernel is a bounded block search because ScreenCaptureKit
//! supplies colour only. The interpolation kernel warps both real frames toward the midpoint,
//! checks forward/backward consistency and falls back to the current real frame where the
//! estimate is unreliable. A scene cut is a real-frame passthrough, never a generated frame.

pub const SHADERS: &str = r#"
#include <metal_stdlib>
using namespace metal;

struct FlowParams {
    uint width;
    uint height;
    uint flowWidth;
    uint flowHeight;
    int radius;
    int step;
};

struct InterpolateParams {
    uint width;
    uint height;
    uint flowWidth;
    uint flowHeight;
    float phase;
    uint sceneCut;
};

// One flow vector per flow-grid cell. The search compares 3x3 luma samples around each
// candidate offset and writes the best offset scaled back to source pixels.
kernel void vision_flow(texture2d<float, access::sample> previous [[texture(0)]],
                        texture2d<float, access::sample> current [[texture(1)]],
                        texture2d<float, access::write> flow [[texture(2)]],
                        constant FlowParams &params [[buffer(0)]],
                        uint2 gid [[thread_position_in_grid]]) {
    if (gid.x >= params.flowWidth || gid.y >= params.flowHeight) { return; }

    constexpr sampler linearSampler(coord::normalized, address::clamp_to_edge, filter::linear);
    const float2 sourceSize = float2(params.width, params.height);
    const float2 center = (float2(gid) + 0.5) * float(params.step);

    int bestX = 0;
    int bestY = 0;
    float bestScore = 1.0e20;

    for (int dy = -params.radius; dy <= params.radius; ++dy) {
        for (int dx = -params.radius; dx <= params.radius; ++dx) {
            float score = 0.0;
            for (int sy = -1; sy <= 1; ++sy) {
                for (int sx = -1; sx <= 1; ++sx) {
                    float2 offset = float2(sx, sy) * float(params.step) * 0.5;
                    float2 puv = (center + offset) / sourceSize;
                    float2 cuv = (center + offset + float2(dx, dy) * float(params.step)) / sourceSize;
                    float3 a = previous.sample(linearSampler, puv).rgb;
                    float3 b = current.sample(linearSampler, cuv).rgb;
                    float la = dot(a, float3(0.299, 0.587, 0.114));
                    float lb = dot(b, float3(0.299, 0.587, 0.114));
                    score += abs(la - lb);
                }
            }
            // Prefer the smallest motion when a flat region gives several equal scores.
            score += 0.001 * float(abs(dx) + abs(dy));
            if (score < bestScore) {
                bestScore = score;
                bestX = dx;
                bestY = dy;
            }
        }
    }

    flow.write(float4(float2(bestX, bestY) * float(params.step), 0.0, 1.0), gid);
}

// Full-resolution midpoint synthesis. Warp previous by -phase*forward flow and current by
// +phase*backward flow, then blend only where the two estimates agree. A large colour
// disagreement, inconsistent flow, or a scene cut keeps the current real frame.
kernel void vision_interpolate(texture2d<float, access::sample> previous [[texture(0)]],
                               texture2d<float, access::sample> current [[texture(1)]],
                               texture2d<float, access::sample> forwardFlow [[texture(2)]],
                               texture2d<float, access::sample> backwardFlow [[texture(3)]],
                               texture2d<float, access::write> output [[texture(4)]],
                               constant InterpolateParams &params [[buffer(0)]],
                               uint2 gid [[thread_position_in_grid]]) {
    if (gid.x >= params.width || gid.y >= params.height) { return; }

    constexpr sampler linearSampler(coord::normalized, address::clamp_to_edge, filter::linear);
    const float2 size = float2(params.width, params.height);
    const float2 uv = (float2(gid) + 0.5) / size;

    if (params.sceneCut != 0) {
        output.write(float4(current.sample(linearSampler, uv).rgb, 1.0), gid);
        return;
    }

    float2 forward = forwardFlow.sample(linearSampler, uv).rg;
    float2 backward = backwardFlow.sample(linearSampler, uv).rg;
    float2 previousUV = uv - (forward * params.phase) / size;
    // `backwardFlow` maps current pixels to previous pixels, so its displacement is
    // subtracted when moving from the midpoint toward the current source.
    float2 currentUV = uv - (backward * params.phase) / size;

    float3 previousColour = previous.sample(linearSampler, previousUV).rgb;
    float3 currentColour = current.sample(linearSampler, currentUV).rgb;
    float3 realColour = current.sample(linearSampler, uv).rgb;

    // At the midpoint the forward and backward vectors for the same correspondence must
    // cancel. Sampling both at the same point is the consistency test; comparing them at
    // two already-warped points would reject valid motion.
    float consistency = length(forward + backward) /
                        (length(forward) + length(backward) + 1.0);
    float colourError = length(previousColour - currentColour);
    bool unreliable = consistency > 0.70 || colourError > 0.24;

    float3 warped = mix(previousColour, currentColour, 0.5);
    float3 result = unreliable ? realColour : warped;
    output.write(float4(result, 1.0), gid);
}

struct PresentVertexOut {
    float4 position [[position]];
    float2 uv;
};

vertex PresentVertexOut vision_present_vertex(uint vertexID [[vertex_id]]) {
    // One oversized triangle covers the drawable with no vertex buffer.
    float2 positions[3] = { float2(-1.0, -1.0), float2(3.0, -1.0), float2(-1.0, 3.0) };
    float2 position = positions[vertexID];
    PresentVertexOut out;
    out.position = float4(position, 0.0, 1.0);
    out.uv = float2((position.x + 1.0) * 0.5, 1.0 - (position.y + 1.0) * 0.5);
    return out;
}

fragment float4 vision_present_fragment(PresentVertexOut in [[stage_in]],
                                        texture2d<float> frame [[texture(0)]]) {
    constexpr sampler linearSampler(coord::normalized, address::clamp_to_edge, filter::linear);
    return frame.sample(linearSampler, in.uv);
}
"#;

#[cfg(test)]
mod tests {
    use super::SHADERS;

    #[test]
    fn shaders_define_the_three_passes() {
        assert!(SHADERS.contains("kernel void vision_flow"));
        assert!(SHADERS.contains("kernel void vision_interpolate"));
        assert!(SHADERS.contains("vertex PresentVertexOut vision_present_vertex"));
        assert!(SHADERS.contains("fragment float4 vision_present_fragment"));
        assert!(!SHADERS.contains('\0'));
    }
}
