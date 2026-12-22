// SDR only. Port of vk/compose/grade.rs, using the same normalized gains.
// The scene is an encoded UNORM view. Decode once, then apply the S-curve
// in display space. Later display planes never enter this function.
float3 grade_scene(float3 rgb) {
    const float3 luma = float3(0.2126, 0.7152, 0.0722);
    float3 e = saturate(rgb);
    float3 c = lerp(e / 12.92, pow((e + 0.055) / 1.055, 2.4), step(0.04045, e));
    float fade = saturate((pow(max(dot(c, luma), 0.0), 1.0 / 2.2) - 0.6) / 0.4);
    c *= lerp(GAINS, float3(1, 1, 1), HIGHLIGHTS * fade);
    float high = max(c.r, max(c.g, c.b));
    float low = min(c.r, min(c.g, c.b));
    float chroma = (high - low) / max(high, 1e-6);
    float factor = SATURATION * (1.0 + VIBRANCE * (1.0 - chroma));
    float y = dot(c, luma);
    c = saturate(y + (c - y) * factor);
    e = saturate(lerp(c * 12.92, 1.055 * pow(c, 1.0 / 2.4) - 0.055, step(0.0031308, c)));
    float3 a = pow(e, CONTRAST);
    return a / (a + pow(1.0 - e, CONTRAST));
}
