#include "ue_engine.h"
#include "../src/sha256.h"

#include <cmath>
#include <cstdio>
#include <cstring>
#include <string>
#include <vector>

namespace {

int g_failures = 0;
int g_checks = 0;

#define CHECK(cond)                                                                       \
    do {                                                                                  \
        ++g_checks;                                                                       \
        if (!(cond)) {                                                                    \
            std::fprintf(stderr, "FAIL %s:%d: %s\n", __FILE__, __LINE__, #cond);          \
            ++g_failures;                                                                 \
        }                                                                                 \
    } while (0)

void check_error(const ue_error& err, int32_t expected) {
    CHECK(err.code == expected);
    if (err.code != expected) {
        std::fprintf(stderr, "  got code %d: %s\n", err.code, err.message);
    }
}

std::vector<uint8_t> hex_decode(const std::string& hex) {
    std::vector<uint8_t> out;
    for (size_t i = 0; i + 1 < hex.size(); i += 2) {
        auto nib = [](char c) -> int {
            if (c >= '0' && c <= '9') return c - '0';
            if (c >= 'a' && c <= 'f') return c - 'a' + 10;
            return c - 'A' + 10;
        };
        out.push_back(static_cast<uint8_t>((nib(hex[i]) << 4) | nib(hex[i + 1])));
    }
    return out;
}

void test_sha256() {
    struct Case {
        const char* input;
        const char* expected;
    };
    const Case cases[] = {
        {"", "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"},
        {"abc", "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"},
        {"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq",
         "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"},
    };
    for (const auto& c : cases) {
        auto digest = ue::sha256(c.input, std::strlen(c.input));
        auto expected = hex_decode(c.expected);
        CHECK(std::memcmp(digest.data(), expected.data(), 32) == 0);
    }
    std::string big(1'000'000, 'a');
    auto big_digest = ue::sha256(big.data(), big.size());
    auto expected =
        hex_decode("cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0");
    CHECK(std::memcmp(big_digest.data(), expected.data(), 32) == 0);
}

ue_ruleset make_ruleset() {
    ue_ruleset r;
    ue_ruleset_defaults(&r);
    return r;
}

ue_world* make_world(const ue_ruleset& r, uint64_t seed = 42) {
    ue_error err{};
    ue_world* w = ue_world_create(&r, seed, &err);
    CHECK(w != nullptr);
    if (!w) std::fprintf(stderr, "  create error: %s\n", err.message);
    return w;
}

void put_hash(ue_ruleset& r, uint32_t tag) {
    std::memset(r.ruleset_hash, 0, 32);
    r.ruleset_hash[0] = static_cast<uint8_t>(tag);
    r.ruleset_hash[31] = 0xAB;
}

void test_drift_and_hash() {
    ue_ruleset r = make_ruleset();
    r.dimensions = 2;
    r.dt = 0.5;
    r.boundary_mode = UE_BOUNDARY_OPEN;
    r.bounds_min[0] = -1000;
    r.bounds_min[1] = -1000;
    r.bounds_max[0] = 1000;
    r.bounds_max[1] = 1000;
    put_hash(r, 1);
    ue_world* w = make_world(r);
    ue_entity e{};
    e.id = 7;
    e.flags = UE_ENTITY_OWNED;
    e.material = 3;
    e.position[0] = 0;
    e.position[1] = 0;
    e.velocity[0] = 2;
    e.velocity[1] = -1;
    e.mass = 1;
    ue_error err{};
    CHECK(ue_world_add_entities(w, &e, 1, &err) == UE_OK);
    uint8_t h1[32], h2[32];
    CHECK(ue_world_state_hash(w, h1, &err) == UE_OK);
    CHECK(ue_world_step(w, 1, &err) == UE_OK);
    ue_entity* got = nullptr;
    size_t n = 0;
    ue_query q{};
    q.min[0] = -1000;
    q.min[1] = -1000;
    q.min[2] = -1000;
    q.max[0] = 1000;
    q.max[1] = 1000;
    q.max[2] = 1000;
    CHECK(ue_world_query_entities(w, &q, &got, &n, &err) == UE_OK);
    CHECK(n == 1);
    if (n == 1) {
        CHECK(got[0].position[0] == 1.0);
        CHECK(got[0].position[1] == -0.5);
        CHECK(got[0].velocity[0] == 2.0);
    }
    ue_entities_free(got, n);
    CHECK(ue_world_state_hash(w, h2, &err) == UE_OK);
    CHECK(std::memcmp(h1, h2, 32) != 0);
    uint64_t step = 0;
    CHECK(ue_world_step_index(w, &step, &err) == UE_OK);
    CHECK(step == 1);
    ue_world_destroy(w);
}

void test_periodic_wrap() {
    ue_ruleset r = make_ruleset();
    r.dimensions = 2;
    r.dt = 1;
    r.boundary_mode = UE_BOUNDARY_PERIODIC;
    r.bounds_min[0] = -10;
    r.bounds_min[1] = -10;
    r.bounds_max[0] = 10;
    r.bounds_max[1] = 10;
    put_hash(r, 2);
    ue_world* w = make_world(r);
    ue_entity e{};
    e.id = 1;
    e.position[0] = 9.5;
    e.position[1] = -9.5;
    e.velocity[0] = 2;
    e.velocity[1] = -2;
    e.mass = 1;
    ue_error err{};
    CHECK(ue_world_add_entities(w, &e, 1, &err) == UE_OK);
    CHECK(ue_world_step(w, 1, &err) == UE_OK);
    ue_query q{};
    q.min[0] = -10;
    q.min[1] = -10;
    q.max[0] = 10;
    q.max[1] = 10;
    ue_entity* got = nullptr;
    size_t n = 0;
    CHECK(ue_world_query_entities(w, &q, &got, &n, &err) == UE_OK);
    CHECK(n == 1);
    if (n == 1) {
        CHECK(std::abs(got[0].position[0] - (-8.5)) < 1e-12);
        CHECK(std::abs(got[0].position[1] - 8.5) < 1e-12);
    }
    ue_entities_free(got, n);
    ue_world_destroy(w);
}

void test_reflect_and_open() {
    {
        ue_ruleset r = make_ruleset();
        r.dimensions = 2;
        r.dt = 1;
        r.boundary_mode = UE_BOUNDARY_REFLECT;
        r.bounds_min[0] = 0;
        r.bounds_min[1] = 0;
        r.bounds_max[0] = 10;
        r.bounds_max[1] = 10;
        r.wall_restitution = 1.0;
        put_hash(r, 3);
        ue_world* w = make_world(r);
        ue_entity e{};
        e.id = 1;
        e.position[0] = 9.5;
        e.position[1] = 5;
        e.velocity[0] = 2;
        e.mass = 1;
        ue_error err{};
        CHECK(ue_world_add_entities(w, &e, 1, &err) == UE_OK);
        CHECK(ue_world_step(w, 1, &err) == UE_OK);
        ue_query q{};
        q.max[0] = 10;
        q.max[1] = 10;
        ue_entity* got = nullptr;
        size_t n = 0;
        CHECK(ue_world_query_entities(w, &q, &got, &n, &err) == UE_OK);
        CHECK(n == 1);
        if (n == 1) {
            CHECK(std::abs(got[0].position[0] - 8.5) < 1e-12);
            CHECK(got[0].velocity[0] == -2.0);
        }
        ue_entities_free(got, n);
        ue_world_destroy(w);
    }
    {
        ue_ruleset r = make_ruleset();
        r.dimensions = 2;
        r.dt = 1;
        r.boundary_mode = UE_BOUNDARY_OPEN;
        r.bounds_min[0] = 0;
        r.bounds_min[1] = 0;
        r.bounds_max[0] = 10;
        r.bounds_max[1] = 10;
        put_hash(r, 4);
        ue_world* w = make_world(r);
        ue_entity e{};
        e.id = 1;
        e.position[0] = 9.5;
        e.position[1] = 5;
        e.velocity[0] = 2;
        e.mass = 1;
        ue_error err{};
        CHECK(ue_world_add_entities(w, &e, 1, &err) == UE_OK);
        CHECK(ue_world_step(w, 1, &err) == UE_OK);
        uint64_t count = 99;
        CHECK(ue_world_entity_count(w, &count, &err) == UE_OK);
        CHECK(count == 0);
        ue_world_destroy(w);
    }
}

void test_batch_atomicity() {
    ue_ruleset r = make_ruleset();
    r.dimensions = 2;
    put_hash(r, 5);
    ue_world* w = make_world(r);
    ue_entity e{};
    e.id = 1;
    e.position[0] = 5;
    e.position[1] = 5;
    e.mass = 1;
    ue_error err{};
    CHECK(ue_world_add_entities(w, &e, 1, &err) == UE_OK);

    ue_entity dup[2]{};
    dup[0] = e;
    dup[0].id = 2;
    dup[1] = e;
    dup[1].id = 2;
    CHECK(ue_world_add_entities(w, dup, 2, &err) == UE_ERROR_DUPLICATE);
    uint64_t count = 0;
    CHECK(ue_world_entity_count(w, &count, &err) == UE_OK);
    CHECK(count == 1);

    ue_impulse imp[2]{};
    imp[0].id = 1;
    imp[0].delta_velocity[0] = 3;
    imp[1].id = 999;
    imp[1].delta_velocity[0] = 3;
    CHECK(ue_world_apply_impulses(w, imp, 2, &err) == UE_ERROR_NOT_FOUND);
    uint64_t ids[2] = {1, 999};
    CHECK(ue_world_remove_entities(w, ids, 2, &err) == UE_ERROR_NOT_FOUND);
    CHECK(ue_world_entity_count(w, &count, &err) == UE_OK);
    CHECK(count == 1);
    ue_world_destroy(w);
}

void test_state_roundtrip() {
    ue_ruleset r = make_ruleset();
    r.dimensions = 2;
    r.gravity_constant = 1.5;
    r.coulomb_constant = 0.25;
    r.softening = 0.1;
    r.interaction_radius = 50;
    r.dt = 0.01;
    r.boundary_mode = UE_BOUNDARY_PERIODIC;
    put_hash(r, 6);
    ue_world* w = make_world(r, 1234);
    std::vector<ue_entity> ents;
    for (uint64_t i = 0; i < 200; ++i) {
        ue_entity e{};
        e.id = i + 1;
        e.material = static_cast<uint32_t>(i % 4);
        e.position[0] = 20 + (i * 7 % 60);
        e.position[1] = 20 + (i * 13 % 60);
        e.position[2] = 0;
        e.velocity[0] = (static_cast<double>(i) - 100) * 0.01;
        e.velocity[1] = (static_cast<double>(i % 17) - 8) * 0.02;
        e.mass = 1 + static_cast<double>(i % 5);
        e.radius = 0.2;
        e.charge = static_cast<double>(static_cast<int>(i % 7) - 3) * 0.1;
        ents.push_back(e);
    }
    ue_error err{};
    CHECK(ue_world_add_entities(w, ents.data(), ents.size(), &err) == UE_OK);
    CHECK(ue_world_step(w, 5, &err) == UE_OK);
    uint8_t hash1[32];
    CHECK(ue_world_state_hash(w, hash1, &err) == UE_OK);
    uint8_t* bytes = nullptr;
    size_t len = 0;
    CHECK(ue_world_state_export(w, &bytes, &len, &err) == UE_OK);
    CHECK(len > 0);
    ue_world* w2 = ue_world_import(&r, 1234, bytes, len, &err);
    CHECK(w2 != nullptr);
    ue_bytes_free(bytes, len);
    if (w2) {
        uint8_t hash2[32];
        CHECK(ue_world_state_hash(w2, hash2, &err) == UE_OK);
        CHECK(std::memcmp(hash1, hash2, 32) == 0);
        CHECK(ue_world_step(w2, 5, &err) == UE_OK);
        CHECK(ue_world_step(w, 5, &err) == UE_OK);
        uint8_t hash3[32], hash4[32];
        CHECK(ue_world_state_hash(w, hash3, &err) == UE_OK);
        CHECK(ue_world_state_hash(w2, hash4, &err) == UE_OK);
        CHECK(std::memcmp(hash3, hash4, 32) == 0);
        ue_world_destroy(w2);
    }
    ue_world_destroy(w);
}

void test_thread_determinism() {
    auto run = [](uint32_t threads) {
        ue_ruleset r = make_ruleset();
        r.dimensions = 3;
        r.threads = threads;
        r.gravity_constant = 0.05;
        r.coulomb_constant = 0.01;
        r.softening = 0.2;
        r.interaction_radius = 15;
        r.dt = 0.02;
        r.boundary_mode = UE_BOUNDARY_PERIODIC;
        r.numeric_mode = UE_NUMERIC_STRICT;
        put_hash(r, 7);
        ue_world* w = make_world(r, 99);
        std::vector<ue_entity> ents;
        for (uint64_t i = 0; i < 3000; ++i) {
            ue_entity e{};
            e.id = i + 1;
            e.position[0] = 50 + (static_cast<double>((i * 37) % 1000) / 10.0 - 50);
            e.position[1] = 50 + (static_cast<double>((i * 91) % 1000) / 10.0 - 50);
            e.position[2] = 50 + (static_cast<double>((i * 53) % 1000) / 10.0 - 50);
            e.velocity[0] = 0.1;
            e.mass = 1 + (i % 3);
            e.charge = (static_cast<int>(i % 5) - 2) * 0.05;
            ents.push_back(e);
        }
        ue_error err{};
        CHECK(ue_world_add_entities(w, ents.data(), ents.size(), &err) == UE_OK);
        CHECK(ue_world_step(w, 3, &err) == UE_OK);
        uint8_t hash[32];
        CHECK(ue_world_state_hash(w, hash, &err) == UE_OK);
        ue_world_destroy(w);
        return std::vector<uint8_t>(hash, hash + 32);
    };
    auto a = run(1);
    auto b = run(4);
    CHECK(a == b);
    auto c = run(8);
    CHECK(a == c);
}

void test_collisions() {
    ue_ruleset r = make_ruleset();
    r.dimensions = 2;
    r.dt = 0.1;
    r.collision_mode = UE_COLLISION_ELASTIC;
    r.restitution = 1.0;
    r.boundary_mode = UE_BOUNDARY_OPEN;
    r.bounds_min[0] = -100;
    r.bounds_min[1] = -100;
    r.bounds_max[0] = 100;
    r.bounds_max[1] = 100;
    put_hash(r, 8);
    ue_world* w = make_world(r);
    ue_entity e1{}, e2{};
    e1.id = 1;
    e1.position[0] = 0;
    e1.position[1] = 0;
    e1.velocity[0] = 1;
    e1.mass = 1;
    e1.radius = 1;
    e2.id = 2;
    e2.position[0] = 1.5;
    e2.position[1] = 0;
    e2.velocity[0] = -1;
    e2.mass = 1;
    e2.radius = 1;
    ue_entity ents[2] = {e1, e2};
    ue_error err{};
    CHECK(ue_world_add_entities(w, ents, 2, &err) == UE_OK);
    CHECK(ue_world_step(w, 1, &err) == UE_OK);
    ue_query q{};
    q.min[0] = -100;
    q.min[1] = -100;
    q.max[0] = 100;
    q.max[1] = 100;
    ue_entity* got = nullptr;
    size_t n = 0;
    CHECK(ue_world_query_entities(w, &q, &got, &n, &err) == UE_OK);
    CHECK(n == 2);
    if (n == 2) {
        CHECK(std::abs(got[0].velocity[0] + 1.0) < 1e-9);
        CHECK(std::abs(got[1].velocity[0] - 1.0) < 1e-9);
    }
    ue_entities_free(got, n);
    ue_world_destroy(w);
}

void test_validation() {
    ue_ruleset r = make_ruleset();
    r.dimensions = 4;
    ue_error err{};
    CHECK(ue_world_create(&r, 0, &err) == nullptr);
    check_error(err, UE_ERROR_INVALID_ARGUMENT);

    r = make_ruleset();
    r.numeric_mode = UE_NUMERIC_FAST;
    r.collision_mode = UE_COLLISION_ELASTIC;
    CHECK(ue_world_create(&r, 0, &err) == nullptr);
    check_error(err, UE_ERROR_UNSUPPORTED);

    r = make_ruleset();
    r.abi_version = 2;
    CHECK(ue_world_create(&r, 0, &err) == nullptr);
    check_error(err, UE_ERROR_INCOMPATIBLE_VERSION);

    CHECK(ue_world_create(nullptr, 0, &err) == nullptr);
    check_error(err, UE_ERROR_NULL_POINTER);

    CHECK(ue_world_step(nullptr, 1, &err) == UE_ERROR_NULL_POINTER);
}

void test_ghosts_and_owners() {
    ue_ruleset r = make_ruleset();
    r.dimensions = 2;
    r.boundary_mode = UE_BOUNDARY_OPEN;
    r.bounds_min[0] = 0;
    r.bounds_min[1] = 0;
    r.bounds_max[0] = 100;
    r.bounds_max[1] = 100;
    put_hash(r, 9);
    ue_world* w = make_world(r);
    ue_entity e{};
    e.id = 1;
    e.position[0] = 10;
    e.position[1] = 10;
    e.velocity[0] = 1;
    e.mass = 1;
    ue_error err{};
    CHECK(ue_world_add_entities(w, &e, 1, &err) == UE_OK);
    uint64_t ids[1] = {1};
    CHECK(ue_world_set_ghosts(w, ids, 1, &err) == UE_OK);
    uint8_t h1[32];
    CHECK(ue_world_state_hash(w, h1, &err) == UE_OK);
    CHECK(ue_world_step_owned(w, 1, &err) == UE_OK);
    ue_world_stats stats{};
    CHECK(ue_world_get_stats(w, &stats, &err) == UE_OK);
    CHECK(stats.ghost_count == 1);
    CHECK(stats.owned_count == 0);
    ue_world_destroy(w);
}

} // namespace

int main() {
    test_sha256();
    test_drift_and_hash();
    test_periodic_wrap();
    test_reflect_and_open();
    test_batch_atomicity();
    test_state_roundtrip();
    test_thread_determinism();
    test_collisions();
    test_validation();
    test_ghosts_and_owners();
    std::printf("%d checks, %d failures\n", g_checks, g_failures);
    return g_failures == 0 ? 0 : 1;
}
