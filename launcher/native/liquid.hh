#pragma once
#include <algorithm>
#include <array>
#include <cmath>
#include <cstdint>

// Fixed-step particle system. The ring can pinch through itself at the origin.
// Local cohesion keeps neighbouring drops together even during fast camera motion.
class LiquidMark {
    struct Vec {
        float x, y;

        Vec operator+(Vec b) const {
            return {x + b.x, y + b.y};
        }

        Vec operator-(Vec b) const {
            return {x - b.x, y - b.y};
        }

        Vec operator*(float k) const {
            return {x * k, y * k};
        }

        float length() const {
            return std::sqrt(x * x + y * y);
        }
    };

    struct Particle {
        Vec p, velocity, direction;
        float delay, size;
    };

    static constexpr int count = 48;
    static constexpr float dt = 1.f / 120.f;
    std::array<Particle, count> drops{};
    int step = 0;

    static float ease(float a, float b, float t) {
        float x = std::clamp((t - a) / (b - a), 0.f, 1.f);
        return x * x * (3 - 2 * x);
    }

    void reset() {
        step = 0;
        uint32_t state = 0x41f38;
        auto random = [&]() {
            state = state * 1664525u + 1013904223u;
            return float(state >> 8) / 16777216.f;
        };
        for (int i = 0; i < count; ++i) {
            float angle = (i + .5f) * 6.2831853f / count;
            Vec dir{std::sin(angle), std::cos(angle)};
            Vec normal{-dir.y, dir.x};
            float radius = .51f + .63f * random();
            Vec start = dir * radius + normal * ((random() - .5f) * .4f);
            start.y += .56f * start.x;
            drops[i] = {start, normal * (.26f + .4f * random()), dir, 1.28f + .91f * random(),
                        .004f + .013f * random()};
        }
    }

    static Vec destination(Vec dir, float t) {
        // Follow the wind in two stretched folds, then tighten the crossing.
        // Each particle retains its place along the final ribbon.
        // Lead the spring response by the time needed to reach the moving surface.
        float phase = t + .105f;
        float gather = ease(1.51f, 2.87f, phase);
        float k = ease(1.89f, 2.92f, phase);
        float neck = 1 - ease(1.63f, 2.67f, phase);
        float reach = .59f - .423f * gather;
        float x = dir.x * reach - .135f * (1 - gather);
        float y = dir.y * std::hypot(.155f * neck, .152f * dir.x * std::sqrt(1 - neck * neck));
        float a = -.68f + .99f * gather;
        return {x * std::cos(a) + y * std::sin(a) - .0048f * k,
                y * std::cos(a) - x * std::sin(a) - .0092f * k};
    }

    void integrate() {
        float t = ++step * dt;
        std::array<Vec, count> forces{};
        for (int i = 0; i < count; ++i) {
            const auto& d = drops[i];
            float age = t - d.delay;
            if (age < 0)
                continue;
            Vec delta = destination(d.direction, t) - d.p;
            float settle = ease(.27f, .84f, age);
            float spring = 55 + 146 * settle + 245 * ease(2.55f, 3.22f, t);
            Vec vortex{-delta.y, delta.x};
            forces[i] = delta * spring + vortex * (16 * (1 - settle)) -
                        d.velocity * (1.65f * std::sqrt(spring));
        }
        // Pairwise surface attraction and short-range pressure. Ease out the
        // pressure at the crossing so the front and rear strands can overlap.
        float tension = 1 - ease(2.47f, 3.05f, t);
        for (int i = 0; i < count && tension > 0; ++i) {
            for (int j = i + 1; j < count; ++j) {
                Vec offset = drops[j].p - drops[i].p;
                float r = offset.length();
                if (r >= .073f || r < .00001f || t < std::max(drops[i].delay, drops[j].delay))
                    continue;
                Vec force = offset * (tension * 17.f * (r - .025f) * (1 - r / .073f) / r);
                forces[i] = forces[i] + force;
                forces[j] = forces[j] - force;
            }
        }
        for (int i = 0; i < count; ++i) {
            auto& d = drops[i];
            if (t < d.delay)
                continue;
            d.velocity = d.velocity + forces[i] * dt;
            d.p = d.p + d.velocity * dt;
        }
    }

  public:
    struct Sample {
        float x, y, radius, speed;
    };

    using Frame = std::array<Sample, count>;

    LiquidMark() {
        reset();
    }

    Frame sample(float seconds) {
        int target = int(std::clamp(seconds, 0.f, 4.f) / dt + .5f);
        if (target < step)
            reset();
        while (step < target)
            integrate();
        Frame frame{};
        for (int i = 0; i < count; ++i) {
            const auto& d = drops[i];
            float age = seconds - d.delay;
            float r = d.size * ease(0, .25f, age);
            // The last part of the flight feeds the ribbon rather than
            // switching on a fixed ring of beads around it.
            float joined = ease(.36f, .77f, age);
            float thickness = .017f + .005f * ease(2.45f, 3.16f, seconds);
            r += (thickness - r) * joined;
            r *= ease(1.31f, 1.80f, seconds);
            frame[i] = {d.p.x, d.p.y, r, d.velocity.length()};
        }
        return frame;
    }
};
