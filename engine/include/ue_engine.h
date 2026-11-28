/*
 * Universe Engine C ABI
 * =====================
 *
 * Stable, versioned C ABI used by the Rust control plane. Rules:
 *
 *  - All handles are opaque. A handle is owned by the caller and must be
 *    released exactly once with the matching destroy/free function.
 *  - No C++ exception crosses this boundary. Every entry point catches all
 *    exceptions and reports an error through ue_error.
 *  - No Rust panic may cross this boundary. Rust never implements functions
 *    in this header; it only calls them.
 *  - Memory returned by the engine is freed only by ue_bytes_free. The
 *    allocator that made the allocation must free it.
 *  - Strings returned in ue_error.message are fixed-size and NUL terminated.
 *  - Structures carry explicit sizes where they are likely to grow.
 *  - Entity and world values are copied at the boundary; the engine never
 *    retains caller pointers.
 *
 * ABI history:
 *   1  initial ABI (engine 0.1.0)
 */
#ifndef UNIVERSE_ENGINE_H
#define UNIVERSE_ENGINE_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

#define UE_ABI_VERSION 1u
#define UE_ENGINE_VERSION "0.1.0"

#define UE_ERROR_MESSAGE_SIZE 192u

typedef struct ue_world ue_world;

typedef enum ue_status {
    UE_OK = 0,
    UE_ERROR_INVALID_ARGUMENT = 1,
    UE_ERROR_NOT_FOUND = 2,
    UE_ERROR_DUPLICATE = 3,
    UE_ERROR_CAPACITY = 4,
    UE_ERROR_INCOMPATIBLE_VERSION = 5,
    UE_ERROR_CORRUPT_STATE = 6,
    UE_ERROR_INTERNAL = 7,
    UE_ERROR_NULL_POINTER = 8,
    UE_ERROR_UNSUPPORTED = 9
} ue_status;

typedef enum ue_numeric_mode {
    /* Strictly reproducible: sorted neighbor summation, scalar IEEE-754
     * arithmetic. Parallel execution does not change per-entity summation
     * order, so results are independent of thread count. */
    UE_NUMERIC_STRICT = 0,
    /* Throughput-oriented: neighbor iteration order is a property of the
     * spatial index and may change with layout, threads, compiler or CPU.
     * Results are not promised to be bit-reproducible. */
    UE_NUMERIC_FAST = 1
} ue_numeric_mode;

typedef enum ue_boundary_mode {
    UE_BOUNDARY_PERIODIC = 0,
    UE_BOUNDARY_REFLECT = 1,
    UE_BOUNDARY_OPEN = 2
} ue_boundary_mode;

typedef enum ue_collision_mode {
    UE_COLLISION_NONE = 0,
    /* Deterministic inelastic/elastic pair response. Only supported with
     * UE_NUMERIC_STRICT in this release. */
    UE_COLLISION_ELASTIC = 1
} ue_collision_mode;

typedef enum ue_entity_flags {
    UE_ENTITY_OWNED = 1u << 0,
    /* Ghosts are force sources but are not integrated or exported. Used by
     * distributed shards. */
    UE_ENTITY_GHOST = 1u << 1
} ue_entity_flags;

typedef struct ue_error {
    int32_t code;
    uint32_t reserved;
    char message[UE_ERROR_MESSAGE_SIZE];
} ue_error;

typedef struct ue_ruleset {
    uint32_t struct_size;
    uint32_t abi_version;
    uint32_t dimensions;       /* 2 or 3 */
    uint32_t numeric_mode;     /* ue_numeric_mode */
    uint32_t boundary_mode;    /* ue_boundary_mode */
    uint32_t collision_mode;   /* ue_collision_mode */
    uint32_t threads;          /* 0 = auto */
    uint32_t flags;            /* reserved, must be 0 */

    double dt;
    double field_acceleration[3];
    double gravity_constant;
    double coulomb_constant;
    double softening;
    double interaction_radius; /* 0 disables pair interactions */
    double drag;               /* per-second fractional damping, [0,1] */
    double max_speed;          /* <= 0 disables */
    double restitution;        /* collision restitution [0,1] */
    double wall_restitution;   /* boundary reflection damping [0,1] */
    double bounds_min[3];
    double bounds_max[3];

    uint64_t max_entities;
    uint8_t ruleset_hash[32];  /* canonical hash computed by the platform */
} ue_ruleset;

typedef struct ue_entity {
    uint64_t id;
    uint32_t material;
    uint32_t flags;            /* ue_entity_flags */
    uint32_t owner;            /* shard id, informational */
    uint32_t reserved;
    double position[3];
    double velocity[3];
    double mass;
    double radius;
    double charge;
} ue_entity;

typedef struct ue_impulse {
    uint64_t id;
    double delta_velocity[3];
} ue_impulse;

typedef struct ue_query {
    double min[3];
    double max[3];
    uint32_t limit;            /* 0 = default (10000), hard cap 1,000,000 */
    uint32_t include_ghosts;   /* 0 or 1 */
} ue_query;

typedef struct ue_world_stats {
    uint64_t step_index;
    uint64_t entity_count;
    uint64_t owned_count;
    uint64_t ghost_count;
    uint64_t interactions_last_step;
    uint64_t total_steps;
    double last_step_ms;
} ue_world_stats;

typedef struct ue_build_info {
    uint32_t abi_version;
    uint32_t compiler_major;
    uint32_t simd_level;       /* 0 scalar, 1 SSE2, 2 AVX2 */
    uint32_t reserved;
    char version[32];
    char compiler[64];
} ue_build_info;

/* ------------------------------------------------------------------ */
/* Lifecycle                                                          */
/* ------------------------------------------------------------------ */

uint32_t ue_engine_abi_version(void);
void ue_engine_build_info(ue_build_info* out);
void ue_ruleset_defaults(ue_ruleset* out);

/* Returns a new world or NULL. On failure err is populated when non-NULL. */
ue_world* ue_world_create(const ue_ruleset* ruleset, uint64_t seed, ue_error* err);
void ue_world_destroy(ue_world* world);

/* Recreate a world from canonical state bytes. ruleset_hash must match the
 * hash recorded in the state. */
ue_world* ue_world_import(const ue_ruleset* ruleset, uint64_t seed,
                          const uint8_t* state, size_t state_len, ue_error* err);

/* ------------------------------------------------------------------ */
/* Transitions                                                        */
/* ------------------------------------------------------------------ */

/* All batch operations are atomic: either every item is validated and applied
 * or the world is unchanged. */
int32_t ue_world_add_entities(ue_world* world, const ue_entity* entities,
                              size_t count, ue_error* err);
int32_t ue_world_remove_entities(ue_world* world, const uint64_t* ids,
                                 size_t count, ue_error* err);
int32_t ue_world_apply_impulses(ue_world* world, const ue_impulse* impulses,
                                size_t count, ue_error* err);
int32_t ue_world_step(ue_world* world, uint64_t steps, ue_error* err);
/* Integrates only entities flagged OWNED. Ghost entities act as force
 * sources. Intended for shard executors. */
int32_t ue_world_step_owned(ue_world* world, uint64_t steps, ue_error* err);

/* ------------------------------------------------------------------ */
/* Inspection                                                         */
/* ------------------------------------------------------------------ */

int32_t ue_world_state_hash(ue_world* world, uint8_t out[32], ue_error* err);
/* Canonical state bytes. Caller frees *out with ue_bytes_free. */
int32_t ue_world_state_export(ue_world* world, uint8_t** out, size_t* out_len,
                              ue_error* err);
void ue_bytes_free(uint8_t* bytes, size_t len);

int32_t ue_world_entity_count(ue_world* world, uint64_t* out, ue_error* err);
int32_t ue_world_entity_exists(ue_world* world, uint64_t id, uint32_t* out_exists,
                               ue_error* err);
/* Copies entity `id` into `out` (owned by caller; free with ue_entities_free).
 * Returns UE_NOT_FOUND if the entity does not exist. */
int32_t ue_world_get_entity(ue_world* world, uint64_t id, ue_entity* out,
                            ue_error* err);
int32_t ue_world_step_index(ue_world* world, uint64_t* out, ue_error* err);
int32_t ue_world_get_stats(ue_world* world, ue_world_stats* out, ue_error* err);
/* Returns entities ordered by id. Caller frees the array with ue_entities_free. */
int32_t ue_world_query_entities(ue_world* world, const ue_query* query,
                                ue_entity** out, size_t* out_count,
                                ue_error* err);
void ue_entities_free(ue_entity* entities, size_t count);

/* Set ownership for shard execution. Existing entities whose ids are not in
 * the list are left unchanged. */
int32_t ue_world_set_owners(ue_world* world, const uint64_t* ids,
                            const uint32_t* owners, size_t count,
                            ue_error* err);
/* Mark entities as ghosts (owned = 0), used when creating halo copies. */
int32_t ue_world_set_ghosts(ue_world* world, const uint64_t* ids,
                            size_t count, ue_error* err);

#ifdef __cplusplus
} /* extern "C" */
#endif

#endif /* UNIVERSE_ENGINE_H */
