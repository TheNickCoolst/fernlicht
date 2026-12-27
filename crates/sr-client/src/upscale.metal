// Single-pass bilinear upscale + FidelityFX-style Contrast Adaptive Sharpening (CAS).
// Pairs with lower-resolution transport (e.g. 540p30 -> 1080p + between.metal 60 fps)
// to cut encoded video traffic ~88-98% while restoring perceived edge crispness on the GPU.

#include <metal_stdlib>
using namespace metal;

constexpr sampler lin(coord::normalized, address::clamp_to_edge, filter::linear);

struct UpscaleParams {
    float sharpness;   // 0.0 (soft) .. 1.0 (crisp)
    float inv_src_w;
    float inv_src_h;
};

static inline float luma(float3 c) {
    return dot(c, float3(0.299f, 0.587f, 0.114f));
}

kernel void cas_upscale(
    texture2d<float, access::sample> src [[texture(0)]],
    texture2d<float, access::write> dst [[texture(1)]],
    constant UpscaleParams &p [[buffer(0)]],
    uint2 gid [[thread_position_in_grid]])
{
    if (gid.x >= dst.get_width() || gid.y >= dst.get_height()) {
        return;
    }
    float2 uv = (float2(gid) + 0.5f) / float2(dst.get_width(), dst.get_height());
    float2 dx = float2(p.inv_src_w, 0.0f);
    float2 dy = float2(0.0f, p.inv_src_h);

    float3 c = src.sample(lin, uv).rgb;
    float3 n = src.sample(lin, uv - dy).rgb;
    float3 s = src.sample(lin, uv + dy).rgb;
    float3 w = src.sample(lin, uv - dx).rgb;
    float3 e = src.sample(lin, uv + dx).rgb;

    float lc = luma(c);
    float ln = luma(n);
    float ls = luma(s);
    float lw = luma(w);
    float le = luma(e);

    float lo = min(lc, min(min(ln, ls), min(lw, le)));
    float hi = max(lc, max(max(ln, ls), max(lw, le)));
    float amp = clamp(min(lo, 1.0f - hi) / max(hi, 1e-4f), 0.0f, 1.0f);
    float weight = -sqrt(amp) * mix(0.125f, 0.2f, clamp(p.sharpness, 0.0f, 1.0f));
    float3 out = clamp((c + weight * (n + s + w + e)) / (1.0f + 4.0f * weight), 0.0f, 1.0f);
    dst.write(float4(out, 1.0f), gid);
}
