#include "ue_engine.h"

#include <algorithm>
#include <chrono>
#include <cmath>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <string>
#include <vector>

namespace {

struct Timing {
    double ms;
};

double now_ms() {
    using clock = std::chrono::steady_clock;
    return std::chrono::duration<double, std::milli>(clock::now().time_since_epoch()).count();
}

uint64_t mix(uint64_t x) {
    x ^= x >> 33;
    x *= 0xff51afd7ed558ccdULL;
    x ^= x >> 33;
    x *= 0xc4ceb9fe1a85ec53ULL;
    x ^= x >> 33;
    return x;
}

uint64_t parse_u64(const char* text, uint64_t fallback) {
    if (!text || !*text) return fallback;
    char* end = nullptr;
    unsigned long long v = std::strtoull(text, &end, 10);
    if (end == text) return fallback;
    return static_cast<uint64_t>(v);
}

} // namespace

int main(int argc, char** argv) {
    uint64_t entities = 100'000;
    uint64_t steps = 20;
    uint32_t threads = 0;
    uint32_t mode = UE_NUMERIC_STRICT;
    double cutoff = 2.5;
    if (argc > 1) entities = parse_u64(argv[1], entities);
    if (argc > 2) steps = parse_u64(argv[2], steps);
    if (argc > 3) threads = static_cast<uint32_t>(parse_u64(argv[3], 0));
    if (argc > 4) mode = static_cast<uint32_t>(parse_u64(argv[4], 0));
    if (argc > 5) cutoff = std::strtod(argv[5], nullptr);

    ue_ruleset r;
    ue_ruleset_defaults(&r);
    r.dimensions = 3;
    r.dt = 1.0 / 60.0;
    r.numeric_mode = mode;
    r.threads = threads;
    r.gravity_constant = 0.05;
    r.coulomb_constant = 0.0;
    r.softening = 0.05;
    r.interaction_radius = cutoff;
    r.boundary_mode = UE_BOUNDARY_PERIODIC;
    r.bounds_min[0] = r.bounds_min[1] = r.bounds_min[2] = 0;
    r.bounds_max[0] = r.bounds_max[1] = r.bounds_max[2] = 200;
    r.max_entities = 20'000'000;
    r.ruleset_hash[0] = 0x42;
    r.ruleset_hash[31] = 0x11;
    ue_error err{};
    ue_world* world = ue_world_create(&r, 1, &err);
    if (!world) {
        std::fprintf(stderr, "create failed: %s\n", err.message);
        return 1;
    }

    std::printf("entities=%llu steps=%llu threads=%u mode=%u cutoff=%.3f\n",
                static_cast<unsigned long long>(entities),
                static_cast<unsigned long long>(steps), threads, mode, cutoff);
    double t0 = now_ms();
    constexpr size_t kBatch = 100'000;
    std::vector<ue_entity> batch;
    batch.reserve(kBatch);
    for (uint64_t base = 0; base < entities; base += kBatch) {
        batch.clear();
        uint64_t end = std::min(entities, base + kBatch);
        for (uint64_t i = base; i < end; ++i) {
            ue_entity e{};
            e.id = i + 1;
            e.material = static_cast<uint32_t>(i % 8);
            uint64_t a = mix(i + 1);
            uint64_t b = mix(a);
            uint64_t c = mix(b);
            e.position[0] = 200.0 * (static_cast<double>(a & 0xFFFFFF) / 16777216.0);
            e.position[1] = 200.0 * (static_cast<double>(b & 0xFFFFFF) / 16777216.0);
            e.position[2] = 200.0 * (static_cast<double>(c & 0xFFFFFF) / 16777216.0);
            e.velocity[0] = 0.1;
            e.velocity[1] = -0.05;
            e.velocity[2] = 0.02;
            e.mass = 1.0 + static_cast<double>(i % 5) * 0.1;
            e.radius = 0.1;
            e.charge = 0;
            batch.push_back(e);
        }
        int32_t rc = ue_world_add_entities(world, batch.data(), batch.size(), &err);
        if (rc != UE_OK) {
            std::fprintf(stderr, "add failed: %s\n", err.message);
            ue_world_destroy(world);
            return 1;
        }
    }
    double t1 = now_ms();
    std::printf("insert_ms=%.3f\n", t1 - t0);

    double t2 = now_ms();
    int32_t rc = ue_world_step(world, steps, &err);
    if (rc != UE_OK) {
        std::fprintf(stderr, "step failed: %s\n", err.message);
        ue_world_destroy(world);
        return 1;
    }
    double t3 = now_ms();
    double step_ms = t3 - t2;
    ue_world_stats stats{};
    ue_world_get_stats(world, &stats, &err);
    double entity_steps = static_cast<double>(entities) * static_cast<double>(steps);
    std::printf("step_total_ms=%.3f\n", step_ms);
    std::printf("step_mean_ms=%.3f\n", step_ms / static_cast<double>(steps));
    std::printf("entity_steps_per_sec=%.3f\n", entity_steps / (step_ms / 1000.0));
    std::printf("interactions_last_step=%llu\n",
                static_cast<unsigned long long>(stats.interactions_last_step));
    std::printf("entities_final=%llu\n",
                static_cast<unsigned long long>(stats.entity_count));

    double t4 = now_ms();
    uint8_t hash[32];
    rc = ue_world_state_hash(world, hash, &err);
    double t5 = now_ms();
    if (rc != UE_OK) {
        std::fprintf(stderr, "hash failed: %s\n", err.message);
        ue_world_destroy(world);
        return 1;
    }
    std::printf("hash_ms=%.3f\n", t5 - t4);
    std::printf("state_hash=");
    for (int i = 0; i < 32; ++i) std::printf("%02x", hash[i]);
    std::printf("\n");

    double t6 = now_ms();
    uint8_t* bytes = nullptr;
    size_t len = 0;
    rc = ue_world_state_export(world, &bytes, &len, &err);
    double t7 = now_ms();
    if (rc != UE_OK) {
        std::fprintf(stderr, "export failed: %s\n", err.message);
        ue_world_destroy(world);
        return 1;
    }
    std::printf("snapshot_export_ms=%.3f bytes=%zu\n", t7 - t6, len);
    ue_bytes_free(bytes, len);
    ue_world_destroy(world);
    return 0;
}
