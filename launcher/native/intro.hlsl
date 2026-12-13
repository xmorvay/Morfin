// Full screen procedural title sequence. Distances are measured in viewport heights.
cbuffer Frame : register(b0) {
    float time;
    float width;
    float height;
}

float4 vs(uint i : SV_VertexID) : SV_Position {
    return float4(float2((i << 1) & 2, i & 2) * 2 - 1, 0, 1);
}

float hash(float2 p) {
    float3 q = frac(p.xyx * float3(.1031, .103, .0973));
    q += dot(q, q.yzx + 33.33);
    return frac((q.x + q.y) * q.z);
}

float noise(float2 p) {
    float2 i = floor(p), f = frac(p);
    f = f * f * (3 - 2 * f);
    return lerp(lerp(hash(i), hash(i + float2(1, 0)), f.x),
                lerp(hash(i + float2(0, 1)), hash(i + 1), f.x), f.y);
}

float field(float2 p) {
    float sum = 0, amp = .54;
    [unroll] for (int i = 0; i < 5; i++) {
        sum += amp * noise(p);
        p = mul(float2x2(1.72, 1.18, -1.18, 1.72), p) + 7.1;
        amp *= .48;
    }
    return sum;
}

// A single twisted ribbon. Solve for the closest point on each half
// independently so the front strand occludes the return at the crossing.
float3 ribbon(float2 p, float phase, float aa, float wet, float reveal) {
    [branch] if (abs(p.x) > .23 || abs(p.y) > .185) return 0;
    // A raised loop becomes a figure eight as the left side passes
    // through the crossing. Use the same curve for surface and normals.
    float twist = time < 0 ? 1 : smoothstep(2.32, 2.99, time);
    // Balance the wider lower strand around the optical center.
    p += float2(.0048, .0092) * twist;
    float loop = .068 * (1 - twist);
    float waist = .076 * twist;
    float tilt = .31;
    p = mul(float2x2(cos(tilt), -sin(tilt), sin(tilt), cos(tilt)), p);
    float3 color = 0;
    [unroll] for (int j = 0; j < 2; j++) {
        float side = j == 0 ? -1 : 1;
        float2 q = p * float2(1, side);
        // Start on the nearer arc then refine its normal projection.
        // A second seed avoids a jump near the inside of each lobe.
        float a = 0, best = 100;
        [unroll] for (int seed = 0; seed < 2; seed++) {
            float u = seed == 0 ? clamp((q.x + .9 * q.y) * 3.28, -.88, .88) : sign(q.x) * 1.28;
            [unroll] for (int k = 0; k < 6; k++) {
                float2 v = float2(.167 * sin(u), loop * cos(u) + waist * sin(2 * u));
                float2 tangent = float2(.167 * cos(u), -loop * sin(u) + 2 * waist * cos(2 * u));
                float curvature = dot(tangent, tangent) -
                                  dot(v - q, float2(v.x, loop * cos(u) + 4 * waist * sin(2 * u)));
                float stepSize = dot(v - q, tangent) / max(curvature, .006);
                u = clamp(u - clamp(stepSize, -.37, .37), -1.570796, 1.570796);
            }
            float2 diff = q - float2(.167 * sin(u), loop * cos(u) + waist * sin(2 * u));
            if (dot(diff, diff) < best) {
                a = u;
                best = dot(diff, diff);
            }
        }
        float2 delta = q - float2(.167 * sin(a), loop * cos(a) + waist * sin(2 * a));
        float2 tangentNormal = float2(loop * sin(a) - 2 * waist * cos(2 * a), .167 * cos(a));
        float2 normal = tangentNormal * rsqrt(max(dot(tangentNormal, tangentNormal), 1e-9));
        float path = j == 0 ? 3.141593 - a : a;
        float w = lerp(.014, .021 + .011 * sin(path * 2 + .55), twist);
        // Join at the vertical tangent without a second rounded cap.
        // Round the fold when the two tangents meet on the left.
        float foldRadius = 1 - smoothstep(.0, .045, abs(loop - 2 * waist));
        if (a < 0)
            w += .008 * foldRadius * smoothstep(.115, .167, -q.x);
        if (abs(a) > 1.57079 && (loop + 2 * waist * sign(q.x)) * q.y < 0 &&
            (a > 0 || foldRadius < .01))
            continue;
        float d = length(delta) - w;
        float h = clamp(dot(normal, delta) / w, -1, 1);
        float stripe = h + .47 * sin(path * 3 + phase) + .14 * sin(path * 6 - phase);
        float spec = exp(-abs(stripe) * 8) + .52 * exp(-abs(stripe + .36) * 26);
        float edge = exp(-abs(d) * 460);
        float metal = .14 + .28 * (.5 + .5 * cos(h * 5 - path * 4 + phase)) + .88 * spec;
        metal += .47 * exp(-abs(h - .79) * 22) + .29 * exp(-abs(h + .84) * 29);
        float water = .13 + .64 * exp(-abs(stripe) * 22) + .43 * exp(-abs(abs(h) - .64) * 20);
        float shine = .71 + .29 * cos(phase - 4 * path);
        water += .43 * pow(saturate(cos(3 * path + phase * 2)), 6) * exp(-3 * abs(h));
        float3 silver = .8 + .2 * shine;
        float shadow = j == 0 ? lerp(.25, 1, smoothstep(.01, .077, abs(p.x))) : 1;
        color = lerp(color, silver * lerp(metal, water, wet) * shine * shadow,
                     1 - smoothstep(-aa, aa, d));
        color += silver * shadow * edge * (.65 + .55 * wet) * (1 - smoothstep(aa, 2 * aa, d));
    }
    return color * reveal;
}

// Each group is released from a different part of the wet edge.
// An expanding local grid keeps each drop on a continuous trajectory.
float beads(float2 p, float t, float layer) {
    float age = t - 1.955 - .06 * layer;
    float dt = max(age, 0);
    float outward = 1 - exp(-dt * (2.6 + layer * .46));
    float spread = .092 + outward * (.045 + .016 * layer);
    float side = layer == 1 ? 1 : -1;
    float2 drift = float2(.055 * side * dt, .168 * dt * dt - .109 * dt);
    float density = 3.35 + .85 * layer;
    float2 grid = (p - drift) * (density / spread) + layer * 15.71;
    // Include adjacent cells so a moving reflection never clips at a tile boundary.
    float2 base = floor(grid - .5);
    float light = 0;
    [unroll] for (int i = 0; i < 4; i++) {
        float2 cell = base + float2(i % 2, i / 2);
        float seed = hash(cell + layer * 74);
        float seed2 = hash(cell + 12.71);
        float2 pos = .5 + .44 * (float2(seed, seed2) - .5);
        float2 center = (cell + pos - layer * 15.71) / density;
        float radius = length(center);
        if (radius > 1.58 || radius < .38 || seed2 < .46)
            continue;
        float life = dt - .19 * hash(cell + 84.7);
        float visible =
            smoothstep(.0, .14, life) * (1 - smoothstep(.42 + .15 * seed, .78 + .24 * seed, life));
        float2 delta =
            grid - cell - pos - .05 * float2(sin(life * 5 + seed * 16), cos(life * 4 + seed2 * 12));
        float liquid = 1 - smoothstep(.11, .48, life);
        float2 radial = center / radius;
        delta -= radial * dot(delta, radial) * (.15 * liquid);
        float size =
            (.165 + .25 * seed * seed + .066 * liquid) * (1 - .48 * smoothstep(.34, .76, life));
        float2 v = delta / size;
        float r = length(v);
        if (r > 1.22)
            continue;
        float2 n = v / max(.001, r);
        float angle = -2.2 + 1.7 * life + .59 * sin(seed * 24);
        float2 l = float2(cos(angle), sin(angle));
        float facing = dot(n, l);
        float distortion = liquid * noise(center * 23 + v * 3 + dt * 6);
        float edge = r - .81 + .16 * (distortion - .5 * liquid);
        float blur = .045 + .03 * seed2 + .066 * liquid;
        float rim = exp(-abs(edge) / blur);
        float spec = pow(abs(facing), 7);
        float2 spot = v - l * .48;
        float flash = exp(-dot(spot, spot) * 51) * (.5 + .5 * sin(seed * 87 + dt * 15));
        float intensity =
            (.32 + .55 * spec) * rim + 1.14 * flash + .13 * exp(-abs(r - .63) * 15) * spec;
        intensity *= lerp(1, distortion * distortion * 1.28, liquid);
        intensity += .075 * saturate(1 - r);
        light += intensity * visible * (.33 + .61 * seed) * (1 - smoothstep(1.02, 1.58, radius));
    }
    return light;
}

// Project fixed angular lanes through an expanding logarithmic star field.
// The integer number of lanes makes the seam wrap at the negative X axis.
float dust(float2 p, float travel, float speed, float lanes, float seed, float pixel) {
    float r = max(length(p), pixel);
    float angle = frac(atan2(p.y, p.x) / 6.2831853 + .5);
    float lane = angle * lanes;
    float q = log(r) * 5 - travel * 5 + seed;
    q += hash(float2(floor(lane), seed)) * 11;
    float2 id = float2(floor(lane), floor(q));
    float k = hash(id + seed);
    float span = min(.24, .014 + .051 * speed) * lerp(.44, 1, smoothstep(.22, .65, r));
    float transverse = abs(frac(lane) - (.24 + .52 * hash(id + 4.7))) * r * 6.2831853 / lanes;
    float longitudinal = (frac(q) - .5) * r * .2;
    float size = pixel * .58 + .00072 * k * k + .0036 * pow(k, 68);
    float len = span * r * .36 + size;
    // Integrate a radial line with a soft end cap over the shutter interval.
    float tail = max(0, abs(longitudinal) - .45 * len) / (.25 * len + .5 * size);
    float shape = exp2(-1.65 * pow(transverse / size, 2) - 1.6 * tail * tail);
    return shape * (.026 + .99 * pow(k, 6)) * smoothstep(.045, .27, r);
}

// Elliptical light falloff over a finite interval. Negative weights model
// shadow cast by the near layer of dust on the expanding cloud.
float plume(float2 p, float t, float2 center, float2 width, float peak, float duration) {
    float3 q = float3((p - center) / width, (t - peak) / duration);
    return exp(-dot(q, q));
}

// Accelerate into the stellar cloud, then let the exposure settle.
float sky(float2 p, float t) {
    float r = length(p);
    // The camera crosses the bright cloud before it coasts to a stop.
    float burst = smoothstep(.04, .44, t) * (1 - smoothstep(.49, .68, t));
    float speed = 1.38 + 3.26 * (1 - smoothstep(.67, 1.05, t));
    float x = saturate((t - .67) / .38);
    float travel = 1.38 * t + 3.26 * (min(t, .67) + .38 * (x - x * x * x + .5 * x * x * x * x));
    float coast = smoothstep(.51, .64, t) * (1 - smoothstep(.8, 1.0, t));
    float roll = .67 * t;
    float2 rays = mul(float2x2(cos(roll), -sin(roll), sin(roll), cos(roll)), p);
    float stars = dust(rays, travel, speed, 145, 2, 1 / height) +
                  dust(rays, travel * .61, speed * .61, 173, 13, 1 / height) * .64;
    float angle = 1.72 - .88 * (1 - exp(-2.2 * t));
    float2 uv = mul(float2x2(cos(angle), sin(angle), -sin(angle), cos(angle)), p);
    uv *= .45 + 3.05 * exp(-t * 1.86);
    // Fine dust and the dark ridge share the same camera transform.
    float cloud = field(uv * float2(3, 5) + float2(.12 * t, 7));
    float wisps = field(uv * 8 + cloud * 2 - .09 * t);
    float crossAxis = uv.y + .33 * (cloud - .5) - .065 * sin(6 * uv.x);
    float band = exp(-abs(crossAxis) * 4.5);
    float ridge = exp(-abs(crossAxis + .046 * (wisps - .5)) * 9);
    float veil = exp(-abs(crossAxis - .47) * 4.2);
    float core = smoothstep(.065, .49, r + .28 * (wisps - .5));
    float fog = field(uv * 5 + float2(.34 * t, .23 * t) + wisps);
    float mist = band * (.10 + .74 * pow(saturate(wisps * cloud * 2), 2));
    float flash = burst * (.048 + core * (.205 + cloud * wisps * .85) + .25 * fog * fog);
    float wake = exp(-134 * (t - .803) * (t - .803));
    float grain = noise(uv * 437);
    float coreDust = pow(grain, 6) * band * (1 - smoothstep(.67, 1.12, t));
    flash += wake * .19 * core + .12 * band * (1 - smoothstep(.7, 1.13, t));
    flash += coreDust * (.48 + .65 * burst);
    float drift = smoothstep(.0, .31, t) * (1 - smoothstep(.51, .65, t));
    float side = smoothstep(.02, .67, abs(p.x));
    flash += drift * (.13 * side * wisps + .19 * pow(noise(uv * 274), 6));
    flash += drift * (.36 * veil + .06 * band) * (.42 + cloud);
    flash *= 1 - .58 * ridge * drift;
    // Turbulent foreground crossing the view faster than the distant band.
    float2 stream = p * (1.03 + 3.2 * exp(-t * 4));
    float turbulence = field(stream * 9.6 + float2(t * 3.7, cloud));
    float contrast = smoothstep(.15, .33, t) * (1 - .61 * smoothstep(.47, .67, t)) *
                     (1 - smoothstep(.75, .93, t));
    float clearing = coast * smoothstep(.12, .67, p.x) * (1 - smoothstep(.23, .47, abs(p.y)));
    stars *= (1 - .24 * smoothstep(.3, .73, r)) * (1 - .62 * smoothstep(.61, 1.08, t));
    float light =
        mist * (.48 + .22 * core) * (1 - .68 * smoothstep(1.08, 1.55, t)) +
        stars * (.28 + burst * 2.04 + 1.8 * wake + 1.38 * drift + coast * .88 + 7 * clearing) *
            smoothstep(.11, .29, t) * smoothstep(.11, .44, r) +
        flash + .069 * fog * fog;
    light += dust(rays, travel * 1.19, speed * 1.4, 41, 31, 4 / height) * (.88 + burst * 4.7) *
             (1 - .95 * smoothstep(.79, 1.25, t)) * smoothstep(.07, .3, t);
    // Near particles cross the lens in a fraction of a second.
    float nearRadius = .67 * exp(5.2 * (t - .5));
    float2 ray = float2(.97, .242);
    float2 lens = float2(dot(p, ray), dot(p, float2(-ray.y, ray.x)) - .036);
    float2 nearTrail = float2((abs(lens.x) - nearRadius) / (.172 * nearRadius + .003),
                              lens.y / (.002 + .018 * nearRadius));
    light += smoothstep(.43, .49, t) * burst * 3.7 * exp(-dot(nearTrail, nearTrail));
    float2 spark = p - float2(.024, -.058) * exp(4.6 * (t - .59));
    light += 3.6 * exp(-dot(spark, spark) * 2720) * exp(-235 * (t - .595) * (t - .595));
    // Keep a soft afterimage while the foreground trails fade.
    light += .115 * fog * smoothstep(.49, .61, t) * (1 - smoothstep(.74, 1.02, t));
    light += .034 * exp(-510 * (t - .61) * (t - .61));
    float2 flake = p - float2(-.68, -.29) * exp((t - .607) * 5);
    float2 trail = float2(flake.x + .37 * flake.y, flake.y - .37 * flake.x);
    light += 3 * exp(-dot(trail * float2(21, 43), trail * float2(21, 43))) * smoothstep(.49, .6, t);
    float2 streak = p - float2(.63, .058) * exp(5.3 * (t - .71));
    light += 4 * exp(-dot(streak, streak) * 3600) * smoothstep(.58, .69, t);
    // Scattered light within the plume is strongest close to the optical axis.
    float innerDust = dust(rays, travel * .83, speed * .61, 123, 53, 1 / height);
    light += innerDust * exp(-r * r * 9) * (1.8 * drift + 3.1 * burst);
    light += .115 * exp(-9 * r * r) * smoothstep(.47, .61, t) * (1 - smoothstep(.72, .99, t));
    // A brief asymmetric light front crosses the camera before the wind.
    float front = exp(-pow(abs(r - .09 - 1.48 * (t - .18)) * 7, 2));
    light += front * burst * (.06 + .32 * wisps) * (.65 - .35 * p.x);
    float exposed = 1 - exp(-light);
    float edge = smoothstep(.44, .92, r);
    float flank = exp(-18 * (p.x + .38) * (p.x + .38));
    exposed += drift * (.093 * flank - .029 - .045 * edge);
    exposed += .033 * exp(-145 * (t - .12) * (t - .12)) * (.35 + band);
    exposed += coast * (.017 - .035 * edge);
    float pivot = .135 + .267 * burst;
    exposed += contrast * (.29 * (exposed - pivot) + .29 * (turbulence - .51) - .022);
    if (t < 1.6) {
        float lightBand = .16 * plume(p, t, float2(.55, -.42), float2(.53, .28), .19, .15) -
                          .11 * plume(p, t, float2(-.35, .38), float2(.36, .29), .23, .19) -
                          .20 * plume(p, t, float2(-.18, -.42), float2(.34, .32), .49, .093) +
                          .15 * plume(p, t, float2(.24, .17), float2(.28, .39), .465, .132) +
                          .10 * plume(p, t, float2(.83, .24), float2(.26, .57), .48, .12) +
                          .11 * plume(p, t, float2(-.84, .06), float2(.24, .61), .395, .18) -
                          .08 * plume(p, t, float2(.025, -.14), float2(.26, .6), .67, .16);
        exposed += lightBand * (.76 + .45 * wisps);
        exposed -= .084 * plume(p, t, float2(-.30, -.41), float2(.42, .25), 1.06, .34);
        exposed += .066 * plume(p, t, float2(.19, .28), float2(.22, .29), 1.02, .29);
    }
    return saturate(exposed) * smoothstep(-.035, .20, t) * (1 - smoothstep(1.16, 2.88, t));
}

// Fine turbulent strands advect along the wind without a closed outline.
float wind(float2 p, float t) {
    float a = .92 - .47 * smoothstep(.79, 2.17, t);
    float2 q = mul(float2x2(cos(a), sin(a), -sin(a), cos(a)), p);
    float travel = .87 * t - .33 * smoothstep(1.25, 2.4, t);
    float2 uv = float2(q.x - travel, q.y);
    float warp = field(uv * float2(3.2, 8) + t * .31) - .5;
    uv.y += .10 * warp + .024 * sin(uv.x * 6 + t * 3);
    float flow = field(uv * float2(4, 32));
    float fibers = noise(uv * float2(13, 138) + flow * 2);
    float plumeWidth = .14 + .16 * flow;
    float falloff = exp(-pow(abs(uv.y) / plumeWidth, 2));
    float dusting = pow(noise(uv * float2(117, 310)), 10);
    float breaks = .36 + .64 * noise(uv * float2(7, 19) - t * .67);
    float rush = .025 + .08 * flow * flow + .033 * fibers * fibers + .12 * dusting;
    rush *= breaks;
    float head = exp(-dot(q - float2(.44, 0), q - float2(.44, 0)) * 14);
    float sweep = smoothstep(.76, 1.24, t) * (1 - smoothstep(1.43, 2.45, t));
    // Ripples travel at different speeds along the two edges of the wake.
    float w = .078 + .053 * smoothstep(1.12, 1.85, t);
    float bend = .018 * sin(12 * q.x - 5 * t) + .023 * warp;
    float edge = abs(uv.y + bend) - w * (.88 + .22 * flow);
    float outer = exp(-abs(edge) * 44);
    float center = exp(-abs(uv.y - .7 * bend) * 58);
    float lengthMask = smoothstep(-.84, -.26, q.x) * (1 - smoothstep(.03, .46, q.x));
    float wake = lengthMask * (.14 * outer + .18 * center) * (.47 + .65 * flow);
    float2 grains = float2(uv.x * 149, uv.y * 352);
    float sparks = pow(noise(grains), 13) * (.4 + .6 * flow);
    wake += .21 * sparks * exp(-abs(uv.y) * 2.7);
    return sweep * (rush * falloff + .13 * head * flow) +
           wake * smoothstep(.97, 1.37, t) * (1 - smoothstep(1.87, 2.47, t));
}

// A smooth union forms a liquid bridge only where two surfaces touch.
float mergeDrops(float a, float b, float k) {
    float h = saturate(.5 + .5 * (b - a) / k);
    return lerp(b, a, h) - k * h * (1 - h);
}

float pool(float2 p, float t) {
    // Two lobes converge across the flow. Their shared seam bends into
    // the middle of the mark as the film pulls away from the tail.
    float gather = smoothstep(1.79, 2.46, t);
    float gap = 1 - gather;
    float a = .60 - .53 * gather;
    float2 q = mul(float2x2(cos(a), sin(a), -sin(a), cos(a)), p);
    q.x += .064 * gap;
    float ripple = sin(23 * q.x - 8 * t) * sin(15 * q.y + 5 * t);
    q.y += gap * (.014 * ripple + .009 * sin(31 * q.x + 7 * t));
    float2 shape = float2(1.03 + 3.15 * gap, 1.03 - .45 * gap);
    float2 top = (q - float2(-.115, -.078) * gap) / shape;
    float2 bottom = (q - float2(.008, .078) * gap) / shape;
    float d = mergeDrops(length(top) - .118, length(bottom) - .128, .012 + .024 * gather);
    return d + .006 * ripple + .006 * (noise(q * 25 + t * 2) - .5);
}

// Droplets ride a spreading sheet of air. Local coordinates stay attached
// to the sheet, so every highlight moves with its own curved surface.
float airborne(float2 p, float t, float layer) {
    float age = t - 1.26;
    float speed = .37 + .19 * layer;
    float expansion = exp(speed * age - 1.35 * smoothstep(1.64, 3.04, t));
    float2 drift = float2(-.12 * age, .036 * age * age - .068 * age) * expansion;
    float2 uv = (p - drift) * (14 - 6 * layer) / expansion + layer * 31.4;
    float2 id = floor(uv);
    float seed = hash(id + 3.12);
    if (seed < .4)
        return 0;
    float key = hash(id + 47.1);
    float2 off = frac(uv) - .5 - .54 * (float2(hash(id + 13), key) - .5);
    float radius = .028 + .075 * pow(hash(id + 92), 3);
    float2 q = off / radius;
    float r = length(q);
    if (r > 1.65)
        return 0;
    float a = atan2(q.y, q.x);
    float pulse = sin(age * 4 + seed * 38);
    float focus = .5 + .5 * cos(age * 3 + key * 17);
    float arc = pow(abs(sin(a + key * 3 + .45 * pulse)), 6);
    float d = abs(r - .88 + .045 * sin(a * 3 + age * 6));
    float rim = exp(-d * (5 + 11 * focus));
    float spot = exp(-length(q - float2(.24 * pulse, .54)) * 9);
    float reflection = rim * (.14 + .73 * arc) + .53 * spot + .042 * saturate(1 - r);
    float exposure = .24 + .74 * focus;
    float centerMask = smoothstep(.13, .29, length(p));
    return centerMask * reflection * exposure * smoothstep(.40, .80, seed);
}

// Nearby drops pass through the focal plane at different times.
// The bright arc follows the deforming surface normal.
float lensDrop(float2 p, float age, float2 center, float2 velocity, float2 radius, float phase) {
    if (abs(age) > .32)
        return 0;
    float2 q = (p - center - age * velocity) / radius;
    if (dot(q, q) > 2.8)
        return 0;
    float a = atan2(q.y, q.x);
    float d = length(q) - 1 + .043 * sin(3 * a + phase + age * 7) + .026 * sin(5 * a - age * 17);
    float focus = exp(-age * age * 156);
    float rim = exp(-abs(d) * (5 + 32 * focus));
    float arc = pow(saturate(.5 + .5 * cos(2 * a + phase + age * 8)), 4);
    float shine = exp(-length(q - float2(.22, -.13)) * 17);
    float innerArc = exp(-abs(d + .16 + .09 * sin(a * 3 + age * 16)) * 17);
    shine += .56 * innerArc * pow(saturate(cos(a + phase + age * 7)), 6);
    // Transmit the scene through the film and gather light on its lower lip.
    float film = 1 - smoothstep(-.13, .03, d);
    float2 spot = (q - float2(.14 * sin(phase + age * 5), .55)) * float2(3, 4);
    float caustic = exp(-dot(spot, spot));
    float lip = exp(-abs(d + .23) * 8) * smoothstep(.36, .85, q.y);
    return focus * (rim * (.064 + 2.48 * arc) + .36 * shine +
                    film * (.017 + .024 * length(q) + .28 * caustic + .12 * lip));
}

float spray(float2 p, float t) {
    float s = smoothstep(1.5, 1.58, t) *
              lensDrop(p, t - 1.618, float2(-.74, .092), float2(-1.22, .7), float2(.083, .085), .9);
    s += lensDrop(p, t - 1.69, float2(.42, -.22), float2(-1.21, -.77), float2(.079, .085), 2.4);
    s += smoothstep(1.5, 1.59, t) *
         lensDrop(p, t - 1.64, float2(.77, -.09), float2(-.63, -.66), float2(.078, .087), 1.1);
    float2 passing = p - float2(.54, -.20) - float2(-.95, -.54) * (t - 1.98);
    s += lensDrop(passing, t - 1.98, 0, 0, float2(.068, .054), .4);
    float glint = exp(-abs(passing.y + .87 * passing.x) * 423);
    s += .95 * glint * exp(-dot(passing, passing) * 380 - 136 * (t - 1.98) * (t - 1.98));
    float2 beam = p - float2(.48, .35);
    float shaft = exp(-dot(beam, beam) * 6) * exp(-26 * (t - 1.455) * (t - 1.455));
    s += .068 * plume(p, t, float2(.1, .07), float2(.67, .38), 1.615, .107);
    return s + shaft * (.174 + .185 * field(p * 7 + t));
}

// Pull two streams of spray into the left and right folds. Negative
// logarithmic travel brings each streak inward along a curved trajectory.
float inflow(float2 p, float t, float side) {
    float pull = smoothstep(1.21, 2.92, t);
    float2 q = p - side * float2(.125, -.032) * pull;
    float r = length(q);
    float a = side * (.72 * r - .21 * t);
    float2 ray = mul(float2x2(cos(a), -sin(a), sin(a), cos(a)), q);
    float travel = -1.18 * t - 1.6 * pull;
    float streak = dust(ray, travel, 1.65, 67, 13 + side * 7, 1 / height);
    float grain = dust(ray, .76 * travel, .82, 107, 38 + side * 9, 1 / height);
    float pulse = exp(-37 * (r - .79 + .72 * (t - 1.72)) * (r - .79 + .72 * (t - 1.72)));
    float light = exp(-45 * dot(q, q)) * smoothstep(1.85, 2.88, t);
    return (.39 * streak + .17 * grain) *
               (.41 + .72 * pulse + .40 * (1 - smoothstep(.18, .46, r))) +
           .12 * light;
}

// Droplets and the film share a signed distance. Each moving drop
// joins the outline at a point on the same evolving two-lobed curve.
float gatherDrops(float2 q, float t, float pull, float surface, out float glints) {
    glints = 0;
    float arrivalWindow = smoothstep(1.52, 2.02, t) * (1 - smoothstep(2.94, 3.13, t));
    if (arrivalWindow <= 0)
        return surface;

    [loop] for (int i = 0; i < 28; ++i) {
        float seed = hash(float2(i, 12));
        float phase = i * 2.399963 + .52 * (seed - .5);
        float arrival = 2.26 + .79 * seed;
        float age = saturate((t - arrival + .82) / .82);
        if (age <= 0 || age >= 1)
            continue;

        float2 dir = float2(sin(phase), cos(phase));
        float2 tangent = float2(-dir.y, dir.x);
        float x = dir.x;
        float2 landing = float2(lerp(.135, .167, pull) * x,
                                lerp(.155, .152, pull) * dir.y * sqrt(lerp(1, x * x, pull)));
        float remaining = 1 - age;
        float angle = phase + age * 3;
        float2 center = landing * (.91 + .09 * remaining) +
                        remaining * (dir * (.11 + .78 * remaining) + tangent * .145 * sin(angle));
        float2 delta = q - center;
        if (dot(delta, delta) > .012)
            continue;

        float2 axis = normalize(dir * (.11 + 1.56 * remaining) +
                                tangent * .145 * (sin(angle) - 3 * remaining * cos(angle)));
        float2 uv = float2(dot(delta, axis), dot(delta, float2(-axis.y, axis.x)));
        uv.x /= 1 + 1.25 * remaining;
        float radius = (.004 + .016 * pow(hash(float2(i, 83)), 2)) * smoothstep(0, .19, age) *
                       (1 - smoothstep(.78, 1, age)) * arrivalWindow;
        if (radius < .0001)
            continue;
        // Only the narrow contact band shares the film. Distant beads
        // reflect the key light independently of the central surface.
        float bead = length(uv) - radius;
        float contact = 1 - smoothstep(.002, .054, abs(surface));
        float attach = 1 - smoothstep(.028, .084, abs(surface));
        float joined = mergeDrops(surface, bead, min(radius * 1.35, .003 + .016 * contact));
        surface = lerp(surface, joined, attach);
        float rimLight = .12 + .67 * pow(saturate(abs(uv.y) / radius), 5);
        glints += (1 - attach) * rimLight * exp(-abs(bead) * 630) * smoothstep(0, .005, radius);
        float2 spec = uv / radius - float2(.18, -.7);
        glints += smoothstep(.001, .009, radius) *
                  (.85 * exp(-dot(spec, spec) * 28) + .085 * exp(-abs(bead) * 360) +
                   .08 * saturate(-bead / radius));
    }
    return surface;
}

float3 resolveMark(float3 c, float2 p, float2 m, float t, float wet, float lift) {
    // A single liquid boundary stretches and pinches into two lobes.
    // The final outline obeys x = sin(u), y = sin(2u) on both sides.
    float gather = smoothstep(2.03, 2.38, t);
    float pull = smoothstep(2.32, 2.99, t);
    float resolve = smoothstep(2.89, 3.23, t);
    float tilt = .31 * pull;
    float2 q =
        mul(float2x2(cos(tilt), -sin(tilt), sin(tilt), cos(tilt)), m + float2(.0048, .0092) * pull);
    float x = q.x / lerp(.135, .167, pull);
    float h = lerp(.155, .152, pull);
    float circular = length(float2(x, q.y / h)) - 1;
    float distanceToFilm = lerp(pool(p, t), circular * .14, gather);
    // Contract the waist in the same coordinates as the polished ribbon.
    // Close the waist gradually so both lobes become visible before the metal settles.
    float waist = 1 - pow(1 - pull, 2.5);
    float implicitFilm = q.y * q.y - h * h * (1 - x * x) * lerp(1, x * x, waist);
    float slope = 2 * x * h * h * (1 - 2 * waist + 2 * waist * x * x) / lerp(.135, .167, pull);
    float sd = implicitFilm / max(.044, length(float2(slope, 2 * q.y)));
    distanceToFilm = lerp(distanceToFilm, sd, waist);
    float glints;
    distanceToFilm = gatherDrops(q, t, pull, distanceToFilm, glints);
    c += glints * (1 - resolve);
    float arc = atan2(q.y, q.x);
    float key = .5 + .5 * cos(3 * arc - 6 * t + .7 * sin(7 * arc + t));
    float shimmer = .54 + .55 * noise(q * 92 + 3 * t);
    float edge = abs(distanceToFilm);
    float rim = exp(-edge * lerp(110, 455, gather));
    float glint = exp(-abs(distanceToFilm + .009 + .004 * sin(5 * arc + 7 * t)) * 380);
    float film = (.16 + .84 * key * key) * rim * (.28 + .72 * gather) + .42 * glint * gather +
                 .064 * exp(-edge * 33);
    float inside = 1 - smoothstep(-.03, .01, distanceToFilm);
    // A soft reflected band slides over the curved shell as it collapses.
    float2 uv = q / float2(.135, .155);
    float depth = sqrt(saturate(1 - dot(uv, uv)));
    float highlight = uv.y - .68 * depth + .16 * sin(uv.x * 3 + 5 * t);
    float light = .29 * exp(-highlight * highlight * 55) * pow(depth, 3);
    float3 normal = float3(uv, depth);
    float3 source = normalize(float3(-.46 + .25 * sin(6 * t), -.63, .66));
    light += .77 * pow(saturate(dot(normal, source)), 65) * smoothstep(.05, .4, depth);
    light += .12 * exp(-abs(distanceToFilm + .019) * 110) * key;
    film += light * gather * (1 - pull);
    c *= 1 - .16 * lift * (1 - resolve) * inside;
    c += lift * (1 - resolve) * film * shimmer;
    c += ribbon(m, 1.48 + 1.74 * (t - 3), 1 / height, wet, resolve * (.93 + .025 * wet));
    return c;
}

float4 ps(float4 pos : SV_Position) : SV_Target {
    float2 p = (pos.xy - .5 * float2(width, height)) / min(height, width * 700 / 1201);
    if (time >= 100) {
        float clock = time - 100;
        float2 q = p;
        float phase = clock * (6.2831853 / 4.8);
        float3 mark = ribbon(q * .739, phase, .739 / height, 0, .91);
        float glint = exp(-abs(q.x + .43 * q.y - .42 * sin(phase * .5)) * 32);
        return float4(mark * (1 + glint * .58), 1);
    }
    if (time < 0) {
        float phase = (-time - 1) * 6.2831853;
        return float4(ribbon(p * .5, phase, .5 / height, 0, 1), 1);
    }
    float t = time;
    // Continue the forward dolly and roll through the liquid transition.
    // Integrate the ease out so the camera stops without a velocity jump.
    float ct = clamp(t - .67, 0, 1.75);
    float ramp = saturate(ct / .35);
    float flight = ct * ramp * (1 - .5 * ramp);
    float brake = saturate((ct - 1.33) / .42);
    flight -= .21 * brake * brake;
    float roll = .27 * flight;
    float2 axis = mul(float2x2(cos(roll), -sin(roll), sin(roll), cos(roll)), p);
    float space = 0;
    if (t < 2.88)
        space = sky(axis * exp(-.91 * flight) + float2(.012, .029) * smoothstep(.05, .82, t), t) *
                (1 - smoothstep(1.07, 2.44, t));
    if (t > .76 && t < 2.72) {
        space *= 1 - .48 * smoothstep(.87, 1.24, t);
        space += wind(p, t);
        space += .86 * spray(p, t);
    }
    if (t < 3.32) {
        float suction = smoothstep(.57, 1.18, t) * (1 - smoothstep(2.9, 3.32, t));
        space += suction * (inflow(p, t, -1) + inflow(p, t, 1));
        float2 flash = p * float2(1, 1.7);
        space += .33 * exp(-dot(flash, flash) * 8 - 41 * (t - .73) * (t - .73));
    }
    if (t < 1.07)
        return float4(space.xxx, 1);
    if (t >= 5.98) {
        float glow = smoothstep(6.05, 10.42, t) * (1 - smoothstep(10.47, 11.04, t));
        float2 mark = (p + float2(0, .078)) * float2(.98, 1.38);
        return float4(ribbon(mark, 1.3 + .23 * t, 1.1 / height, 0, .39 * glow),
                      1 - smoothstep(10.79, 11.22, t));
    }
    if (t > 4.22)
        return float4(ribbon(p * float2(.83, 1.08), 1.48 + 1.74 * (t - 3), 1 / height, 0, .93) *
                          (1 - smoothstep(5.32, 5.96, t)),
                      1);
    float lift = smoothstep(1.04, 1.55, t);
    float wet = 1 - smoothstep(3.09, 3.71, t);
    float breeze = smoothstep(1.02, 1.64, t) * (1 - smoothstep(3.27, 4.13, t));
    float scatter = smoothstep(1.03, 1.57, t) * (1 - smoothstep(3.09, 3.86, t));
    float2 v = float2(p.x + .22, p.y - .23 * p.x);
    float cloud = field(v * float2(3.1, 6) - float2(t * .31, t * .06));
    float haze = exp(-dot(v * float2(1.33, 3.55), v * float2(1.33, 3.55)));
    float3 c = space + breeze * (.04 + haze * (.074 + .30 * cloud));
    if (scatter > 0) {
        float drops = .95 * airborne(p, t, 0) + .72 * airborne(p, t, 1);
        drops += .84 * airborne(-p.yx, t, .32) * smoothstep(2.2, 2.83, t);
        c += scatter * drops * (.65 + .97 * smoothstep(2.24, 2.86, t));
        c += scatter * .073 * dust(p, .55 * t, 1.2, 91, 7, 1 / height);
    }

    // Carry the residual camera drift into the resolving liquid.
    float settle = smoothstep(2.48, 3.74, t);
    float2 current = p * (1 + .22 * (1 - settle));
    float2 m = current * float2(.83, 1.08);
    if (t >= 2.7 && (abs(p.x) > .55 || abs(p.y) > .44))
        return float4(c, 1);
    float2 waves = float2(field(p * 7 + t * 1.7), field(p * 8 - t * 1.55)) - .5;
    m += wet * (waves * .029 + .008 * float2(sin(26 * p.y + t * 6), cos(28 * p.x + t * 5)));
    c = resolveMark(c, p, m, t, wet, lift);
    if (t > 2.37 && t < 3.92) {
        float2 trail = current * lerp(.39, .82, smoothstep(2.41, 3.04, t));
        // A larger bead catches the key light just before the mark settles.
        float2 lens = (trail - float2(-.046 - .16 * (t - 2.76), -.175 - .03 * sin(t * 17))) / .017;
        float lr = length(lens);
        float2 glint = lens - float2(.23, -.19);
        c += smoothstep(2.71, 2.94, t) * (1 - smoothstep(3.09, 3.24, t)) *
             (.58 * exp(-abs(lr - .89) * 12) + .91 * exp(-dot(glint, glint) * 17) + .12 * exp(-lr) +
              .07 * saturate(1 - lr));
        trail.x += .014 * sin(p.y * 10 + t * 3) * (1 - smoothstep(2.65, 3.13, t));
        float b = t - .32;
        float clearText =
            smoothstep(.017, .055, length(float2(max(abs(p.x) - .15, 0), p.y - .193)));
        c += smoothstep(2.37, 2.55, t) * .65 * clearText * (1 - smoothstep(3.24, 3.67, t)) *
             (beads(trail, b, 0) + beads(trail, b, 1) + beads(trail, b, 2));
    }
    c *= 1 - smoothstep(5.32, 5.96, t);
    return float4(c, 1);
}
