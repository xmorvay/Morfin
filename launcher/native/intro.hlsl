// Full screen procedural title sequence. Distances are measured in viewport heights.
cbuffer Frame : register(b0) {
    float time;
    float width;
    float height;
    float launch;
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
        // A highlight travels along the actual strand, through both crossings.
        if (time >= 100) {
            float arc = 1 - cos(path - phase);
            metal += (.48 * exp(-arc * 18) + .95 * exp(-arc * 160)) *
                     (.22 + .78 * exp(-abs(h - .28) * 5));
        }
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
    // Only mist and fine spray here. All visible edges belong to the liquid.
    float sparks = pow(noise(uv * float2(149, 352)), 13);
    return sweep * (rush * falloff + .13 * head * flow + .15 * sparks * exp(-abs(uv.y) * 3));
}

// A smooth union forms a liquid bridge only where two surfaces touch.
float mergeDrops(float a, float b, float k) {
    float h = saturate(.5 + .5 * (b - a) / k);
    return lerp(b, a, h) - k * h * (1 - h);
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
    return (.30 * streak + .14 * grain) *
               (.41 + .72 * pulse + .40 * (1 - smoothstep(.18, .46, r))) +
           .12 * light;
}

cbuffer Liquid : register(b1) {
    float4 drops[48];
}

// Warp the liquid and the incoming particles together. Two waves travel
// in opposite directions and dissipate as the crossing tightens.
float2 rippleSurface(float2 p, float t) {
    float gather = smoothstep(1.51, 2.87, t);
    float angle = -.68 + .99 * gather;
    float2 along = float2(cos(angle), -sin(angle));
    float2 across = float2(-along.y, along.x);
    float x = (dot(p, along) + .135 * (1 - gather)) / lerp(.59, .167, gather);
    float y = dot(p, across);
    float amplitude = smoothstep(1.23, 1.89, t) * (1 - smoothstep(2.30, 3.09, t));
    amplitude *= 1 - .55 * smoothstep(.68, 1.15, abs(x));
    float bend = .016 * sin(5.7 * x - 7.6 * t) + .006 * sin(10.3 * x + 5.2 * t);
    float wave = .012 * sin(8.2 * x + 9 * t) + .003 * sin(17 * x - 11.7 * t);
    float flank = y * rsqrt(.009 + y * y);
    return p + amplitude * (across * (bend + wave * flank) + along * (.008 * sin(y * 24 - 7 * t)));
}

// Follow one continuous surface from two wind channels to the crossed ribbon.
// Each channel's outer edge becomes a lobe. Its inner edge forms the crossing.
float liquidSurface(float2 p, float t, out float speed) {
    float gather = smoothstep(1.51, 2.87, t);
    float fold = smoothstep(1.89, 2.92, t);
    float angle = -.68 + .99 * gather;
    float2 q = mul(float2x2(cos(angle), -sin(angle), sin(angle), cos(angle)),
                   p + float2(.0048, .0092) * fold);
    q.x += .135 * (1 - gather);
    float reach = lerp(.59, .167, gather);
    float x = q.x / reach;
    float flow = field(float2(6 * q.x - 2 * t, 18 * q.y + t)) - .5;
    q.y += (1 - fold) * (.048 * flow + .012 * sin(13 * q.x - 5 * t));
    // Pinch the waist while the wind is still stretched diagonally.
    // Both lobes share the same moving contour and settle without a reversal.
    float neck = 1 - smoothstep(1.63, 2.67, t);
    float pinch = 1 - neck * neck;
    float h2 = lerp(.155 * .155, .152 * .152 * x * x, pinch);
    float f = q.y * q.y - (1 - x * x) * h2;
    float slope = 2 * x * (h2 - .152 * .152 * pinch * (1 - x * x)) / reach;
    float contour = abs(f) / max(.013, length(float2(slope, 2 * q.y)));
    float d = contour - lerp(.002, .017, fold);
    // Let the wind seam meet the narrowing waist.
    float seam = abs(q.y) + .28 * max(0, abs(x) - .86);
    d = mergeDrops(d, seam + .11 * smoothstep(1.79, 2.17, t), .017);
    speed = 0;
    [loop] for (int i = 0; i < 48; ++i) {
        float4 drop = drops[i];
        if (drop.z < .0002)
            continue;
        float2 offset = p - drop.xy;
        float dist = length(offset) - drop.z;
        // A capillary bridge pulls the film out toward a nearby bead.
        float contact = 1 - smoothstep(.001, .058, abs(d));
        float softness = min(.026, drop.z * (.53 + .92 * contact));
        float weight = saturate(.5 + .5 * (d - dist) / softness);
        speed = lerp(speed, drop.w, weight);
        d = mergeDrops(d, dist, softness);
    }
    return d;
}

float backgroundLight(float2 p, float t) {
    float2 windAxis = float2(p.x + .21, p.y - .28 * p.x);
    float band = exp(-dot(windAxis * float2(1.4, 4), windAxis * float2(1.4, 4)));
    return band * (.045 + .29 * field(windAxis * float2(3, 6) - float2(.28, .05) * t));
}

float shadeLiquid(float2 p, float2 m, float t, float back) {
    float speed;
    float d = liquidSurface(m, t, speed);
    float2 gradient = float2(ddx(d), ddy(d)) * height;
    float focus = smoothstep(2.04, 2.66, t);
    float moving = smoothstep(.22, 1.6, speed);
    float blur = lerp(.019, .00115, max(focus, .89 * moving)) + .00065 * moving;
    float edge = exp(-abs(d) / blur);
    // Fade the optical contribution continuously before the empty region.
    float coverage = 1 - smoothstep(.045, .095, d);

    if (coverage <= 0)
        return 0;
    float depth = saturate(-d / .036);
    float3 normal = normalize(float3(gradient, .19 + 2.1 * depth));
    float3 incident = float3(0, 0, -1);
    float3 transmitted = refract(incident, normal, 1 / 1.333);
    float3 reflected = reflect(incident, normal);
    float fresnel = .02 + .98 * pow(1 - saturate(normal.z), 5);
    float inside = 1 - smoothstep(-blur, blur, d);
    float bend = backgroundLight(p + .14 * transmitted.xy, t) - back;
    float key = pow(saturate(dot(reflected, normalize(float3(.46 * sin(5 * t), -.74, .48)))), 14);
    float strip = exp(-abs(reflected.y - .37 * sin(4 * t + reflected.x * 3)) * 25);
    // Double-angle identity stays finite where the surface normal faces the camera.
    float2 n = normal.xy;
    float2 axis = float2(n.x * n.x - n.y * n.y, 2 * n.x * n.y) / max(dot(n, n), 1e-6);
    float rimLight = .5 + .5 * dot(axis, float2(cos(t * 5), -sin(t * 5)));
    float inner = exp(-abs(d + .007) * 415);
    float exposure = lerp(1, .65, moving);
    focus = max(focus, .82 * moving);
    float mist = edge * (.18 + .15 * field(p * 12 + t)) + .046 * exp(-abs(d) * 23);
    return coverage *
           ((1 - focus) * mist +
            focus * exposure *
                (inside * (.8 * bend + .075 * fresnel + .59 * key + .14 * strip) +
                 (.26 + .73 * rimLight) * edge + .31 * inner * rimLight + .06 * exp(-abs(d) * 98)));
}

float3 opening(float2 p, float t) {
    float rush = smoothstep(.03, .69, t);
    float brake = smoothstep(.68, 1.95, t);
    float angle = .31 * rush - .24 * brake;
    float2 ray = mul(float2x2(cos(angle), -sin(angle), sin(angle), cos(angle)), p);
    float light = 0;
    if (t < 2.25)
        light = sky(ray * exp(-.65 * brake), t) * (1 - smoothstep(.92, 2.25, t));
    if (t > .64 && t < 2.72) {
        light += wind(p, t) + .87 * spray(p, t);
        float2 front = p - float2(.37, .27) * (1 - brake);
        light += .065 * exp(-dot(front, front) * 18 - 14 * (t - 1.43) * (t - 1.43));
    }
    float suction = smoothstep(.57, 1.14, t) * (1 - smoothstep(2.76, 3.35, t));
    light += suction * (inflow(p, t, -1) + inflow(p, t, 1));
    if (t < .98)
        return light.xxx;

    float back = backgroundLight(p, t);
    float air = smoothstep(.98, 1.69, t) * (1 - smoothstep(3.42, 4.37, t));
    light += air * (.033 + back + .79 * airborne(p, t, 0) + .65 * airborne(p, t, 1));
    float settle = smoothstep(2.52, 3.74, t);
    float2 current = p * (1 + .22 * (1 - settle));
    float2 m = current * float2(.83, 1.08);
    float wet = 1 - smoothstep(3.25, 4.05, t);
    float polish = smoothstep(2.88, 3.53, t);
    if (t < 3.53) {
        float2 ripple = float2(field(p * 8 + t * 1.8), field(p * 9 - t * 1.5)) - .5;
        m = rippleSurface(m, t) + (1 - polish) * .025 * ripple;
        light += smoothstep(1.36, 2.23, t) * (1 - polish) * shadeLiquid(p, m, t, back);
    }
    if (t > 2.35 && t < 3.95) {
        float fade = smoothstep(2.35, 2.69, t) * (1 - smoothstep(2.81, 3.27, t));
        float2 trail = current * lerp(.39, 1.06, smoothstep(2.35, 3.26, t));
        light += fade * .52 * (beads(trail, t - .41, 0) + beads(trail, t - .41, 1));
    }
    return max(0, light).xxx + ribbon(m, 1.48 + 1.74 * (t - 3), 1 / height, wet, polish * .93);
}

float4 ps(float4 pos : SV_Position) : SV_Target {
    float2 p = (pos.xy - .5 * float2(width, height)) / min(height, width * 700 / 1201);
    if (time >= 100) {
        float clock = time - 100;
        float2 q = p;
        float phase = clock * (6.2831853 / 4.8);
        float sway = .052 * sin(phase * .5);
        q = mul(float2x2(cos(sway), -sin(sway), sin(sway), cos(sway)), q);
        q.y *= 1 + .035 * sin(phase);
        float collapse = smoothstep(.06, .81, launch) * (1 - smoothstep(1.1, 1.6, launch));
        float zoom = (.60 + .012 * cos(phase)) / max(.018, 1 - collapse);
        phase += 2.6 * collapse;
        float3 mark = ribbon(q * zoom, phase, zoom / min(height, width * 700 / 1201), 0, .76);
        float glint = exp(-abs(q.x + .43 * q.y - .42 * sin(phase * .5)) * 32);
        float3 silver = mark * (1 + glint * .58) * (1 - smoothstep(.94, 1, collapse));
        if (launch > .36 && launch < 1.1) {
            float pulse = smoothstep(.36, .78, launch) * (1 - smoothstep(.78, 1.1, launch));
            float2 beam = p * float2(12, 410);
            float light = 1.6 * exp(-length(p) * 93) + .72 * exp(-dot(beam, beam));
            silver += pulse * (light + .26 * exp(-length(p) * 22));
        }
        return float4(silver, 1);
    }
    if (time < 0) {
        float phase = (-time - 1) * 6.2831853;
        return float4(ribbon(p * .5, phase, .5 / height, 0, 1), 1);
    }
    float t = time;
    if (t >= 5.98) {
        float glow = smoothstep(6.05, 10.42, t) * (1 - smoothstep(10.47, 11.04, t));
        float2 mark = (p + float2(0, .078)) * float2(.98, 1.38);
        return float4(ribbon(mark, 1.3 + .23 * t, 1.1 / height, 0, .39 * glow),
                      1 - smoothstep(10.79, 11.22, t));
    }
    float fade = 1 - smoothstep(5.32, 5.96, t);
    if (t >= 4.37)
        return float4(
            ribbon(p * float2(.83, 1.08), 1.48 + 1.74 * (t - 3), 1 / height, 0, .93) * fade, 1);
    return float4(opening(p, t), 1);
}
