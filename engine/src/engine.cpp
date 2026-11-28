#include "ue_engine.h"

#include "sha256.h"

#include <algorithm>
#include <array>
#include <atomic>
#include <bit>
#include <chrono>
#include <cmath>
#include <cstdio>
#include <cstring>
#include <limits>
#include <memory>
#include <new>
#include <stdexcept>
#include <string>
#include <thread>
#include <unordered_map>
#include <unordered_set>
#include <vector>

namespace ue {
namespace {

constexpr uint64_t kMaxEntitiesHard = 100'000'000ull;
constexpr uint32_t kMaxThreads = 64;
constexpr uint64_t kMaxQueryLimit = 1'000'000ull;
constexpr uint32_t kStateFormatVersion = 1;
constexpr char kStateMagic[8] = {'U', 'E', 'S', 'T', 'A', 'T', 'E', '\0'};
constexpr char kHashDomain[] = "UE-STATE-v1";

struct EngineError : std::runtime_error {
    int32_t code;
    EngineError(int32_t c, const std::string& message) : std::runtime_error(message), code(c) {}
};

[[noreturn]] void fail(int32_t code, const std::string& message) {
    throw EngineError(code, message);
}

bool is_finite(double v) { return std::isfinite(v); }

uint32_t effective_threads(uint32_t configured) {
    uint32_t hw = std::thread::hardware_concurrency();
    if (hw == 0) hw = 1;
    uint32_t t = configured == 0 ? hw : configured;
    if (t > hw) t = hw;
    if (t > kMaxThreads) t = kMaxThreads;
    return t == 0 ? 1 : t;
}

struct Config {
    uint32_t dimensions = 3;
    uint32_t numeric_mode = UE_NUMERIC_STRICT;
    uint32_t boundary_mode = UE_BOUNDARY_PERIODIC;
    uint32_t collision_mode = UE_COLLISION_NONE;
    uint32_t threads = 1;
    double dt = 1.0 / 60.0;
    double field[3] = {0, 0, 0};
    double gravity = 0;
    double coulomb = 0;
    double softening = 0;
    double cutoff = 0;
    double drag = 0;
    double max_speed = 0;
    double restitution = 1.0;
    double wall_restitution = 1.0;
    double min[3] = {0, 0, 0};
    double max[3] = {100, 100, 100};
    uint64_t max_entities = 10'000'000;
    std::array<uint8_t, 32> ruleset_hash{};
};

Config validate_ruleset(const ue_ruleset& r) {
    if (r.struct_size < sizeof(ue_ruleset)) {
        fail(UE_ERROR_INCOMPATIBLE_VERSION, "ue_ruleset struct_size is smaller than ABI v1");
    }
    if (r.abi_version != UE_ABI_VERSION) {
        fail(UE_ERROR_INCOMPATIBLE_VERSION, "ue_ruleset ABI version mismatch");
    }
    if (r.dimensions != 2 && r.dimensions != 3) {
        fail(UE_ERROR_INVALID_ARGUMENT, "dimensions must be 2 or 3");
    }
    if (r.numeric_mode != UE_NUMERIC_STRICT && r.numeric_mode != UE_NUMERIC_FAST) {
        fail(UE_ERROR_INVALID_ARGUMENT, "unknown numeric mode");
    }
    if (r.boundary_mode > UE_BOUNDARY_OPEN) {
        fail(UE_ERROR_INVALID_ARGUMENT, "unknown boundary mode");
    }
    if (r.collision_mode > UE_COLLISION_ELASTIC) {
        fail(UE_ERROR_INVALID_ARGUMENT, "unknown collision mode");
    }
    if (r.collision_mode == UE_COLLISION_ELASTIC && r.numeric_mode != UE_NUMERIC_STRICT) {
        fail(UE_ERROR_UNSUPPORTED, "collisions are only supported in strict numeric mode");
    }
    if (r.flags != 0) fail(UE_ERROR_INVALID_ARGUMENT, "ruleset flags must be zero");
    if (!is_finite(r.dt) || r.dt <= 0 || r.dt > 1e9) {
        fail(UE_ERROR_INVALID_ARGUMENT, "dt must be finite and positive");
    }
    if (r.threads > kMaxThreads) fail(UE_ERROR_INVALID_ARGUMENT, "threads exceeds limit");

    for (int i = 0; i < 3; ++i) {
        if (!is_finite(r.field_acceleration[i])) {
            fail(UE_ERROR_INVALID_ARGUMENT, "field acceleration must be finite");
        }
        if (!is_finite(r.bounds_min[i]) || !is_finite(r.bounds_max[i])) {
            fail(UE_ERROR_INVALID_ARGUMENT, "bounds must be finite");
        }
    }
    if (!(r.bounds_max[0] > r.bounds_min[0]) || !(r.bounds_max[1] > r.bounds_min[1])) {
        fail(UE_ERROR_INVALID_ARGUMENT, "x and y bounds must have positive extent");
    }
    if (r.dimensions == 3 && !(r.bounds_max[2] > r.bounds_min[2])) {
        fail(UE_ERROR_INVALID_ARGUMENT, "z bounds must have positive extent");
    }
    if (!is_finite(r.gravity_constant) || !is_finite(r.coulomb_constant) ||
        !is_finite(r.softening) || !is_finite(r.interaction_radius) ||
        !is_finite(r.drag) || !is_finite(r.max_speed) || !is_finite(r.restitution) ||
        !is_finite(r.wall_restitution)) {
        fail(UE_ERROR_INVALID_ARGUMENT, "ruleset constants must be finite");
    }
    if (r.softening < 0) fail(UE_ERROR_INVALID_ARGUMENT, "softening must be non-negative");
    if (r.interaction_radius < 0) {
        fail(UE_ERROR_INVALID_ARGUMENT, "interaction_radius must be non-negative");
    }
    if (r.drag < 0 || r.drag > 1e12) fail(UE_ERROR_INVALID_ARGUMENT, "drag out of range");
    if (r.restitution < 0 || r.restitution > 1) {
        fail(UE_ERROR_INVALID_ARGUMENT, "restitution must be in [0,1]");
    }
    if (r.wall_restitution < 0 || r.wall_restitution > 1) {
        fail(UE_ERROR_INVALID_ARGUMENT, "wall_restitution must be in [0,1]");
    }
    if (r.max_entities == 0 || r.max_entities > kMaxEntitiesHard) {
        fail(UE_ERROR_INVALID_ARGUMENT, "max_entities must be in [1, 100000000]");
    }

    Config c;
    c.dimensions = r.dimensions;
    c.numeric_mode = r.numeric_mode;
    c.boundary_mode = r.boundary_mode;
    c.collision_mode = r.collision_mode;
    c.threads = effective_threads(r.threads);
    c.dt = r.dt;
    c.field[0] = r.field_acceleration[0];
    c.field[1] = r.field_acceleration[1];
    c.field[2] = r.field_acceleration[2];
    c.gravity = r.gravity_constant;
    c.coulomb = r.coulomb_constant;
    c.softening = r.softening;
    c.cutoff = r.interaction_radius;
    c.drag = r.drag;
    c.max_speed = r.max_speed;
    c.restitution = r.restitution;
    c.wall_restitution = r.wall_restitution;
    if (r.dimensions == 3) {
        for (int i = 0; i < 3; ++i) {
            c.min[i] = r.bounds_min[i];
            c.max[i] = r.bounds_max[i];
        }
    } else {
        for (int i = 0; i < 2; ++i) {
            c.min[i] = r.bounds_min[i];
            c.max[i] = r.bounds_max[i];
        }
        c.min[2] = r.bounds_min[2];
        c.max[2] = r.bounds_max[2];
    }
    c.max_entities = r.max_entities;
    std::memcpy(c.ruleset_hash.data(), r.ruleset_hash, 32);
    return c;
}

// ---------------------------------------------------------------------------
// Little-endian encoding helpers
// ---------------------------------------------------------------------------

void append_u32(std::vector<uint8_t>& out, uint32_t v) {
    for (int i = 0; i < 4; ++i) out.push_back(static_cast<uint8_t>(v >> (i * 8)));
}
void append_u64(std::vector<uint8_t>& out, uint64_t v) {
    for (int i = 0; i < 8; ++i) out.push_back(static_cast<uint8_t>(v >> (i * 8)));
}
void append_f64(std::vector<uint8_t>& out, double v) {
    uint64_t bits = std::bit_cast<uint64_t>(v);
    append_u64(out, bits);
}

struct Reader {
    const uint8_t* data;
    size_t len;
    size_t off = 0;
    void require(size_t n) const {
        if (n > len - off) fail(UE_ERROR_CORRUPT_STATE, "truncated canonical state");
    }
    uint32_t u32() {
        require(4);
        uint32_t v = 0;
        for (int i = 0; i < 4; ++i) v |= static_cast<uint32_t>(data[off + i]) << (i * 8);
        off += 4;
        return v;
    }
    uint64_t u64() {
        require(8);
        uint64_t v = 0;
        for (int i = 0; i < 8; ++i) v |= static_cast<uint64_t>(data[off + i]) << (i * 8);
        off += 8;
        return v;
    }
    double f64() { return std::bit_cast<double>(u64()); }
    void bytes(void* dst, size_t n) {
        require(n);
        std::memcpy(dst, data + off, n);
        off += n;
    }
};

// ---------------------------------------------------------------------------
// Entity store (structure of arrays)
// ---------------------------------------------------------------------------

struct EntityStore {
    std::vector<uint64_t> id;
    std::vector<uint32_t> material;
    std::vector<uint8_t> owned;
    std::vector<uint32_t> owner;
    std::vector<double> px, py, pz;
    std::vector<double> vx, vy, vz;
    std::vector<double> mass, radius, charge;
    std::vector<uint8_t> alive;
    std::unordered_map<uint64_t, uint32_t> index;

    size_t size() const { return id.size(); }

    uint64_t alive_count() const {
        uint64_t n = 0;
        for (uint8_t a : alive) n += a ? 1 : 0;
        return n;
    }

    void reserve_more(size_t extra) {
        size_t want = id.size() + extra;
        id.reserve(want);
        material.reserve(want);
        owned.reserve(want);
        owner.reserve(want);
        px.reserve(want);
        py.reserve(want);
        pz.reserve(want);
        vx.reserve(want);
        vy.reserve(want);
        vz.reserve(want);
        mass.reserve(want);
        radius.reserve(want);
        charge.reserve(want);
        alive.reserve(want);
        index.reserve(want);
    }

    void compact() {
        size_t w = 0;
        size_t n = id.size();
        for (size_t r = 0; r < n; ++r) {
            if (!alive[r]) continue;
            if (w != r) {
                id[w] = id[r];
                material[w] = material[r];
                owned[w] = owned[r];
                owner[w] = owner[r];
                px[w] = px[r];
                py[w] = py[r];
                pz[w] = pz[r];
                vx[w] = vx[r];
                vy[w] = vy[r];
                vz[w] = vz[r];
                mass[w] = mass[r];
                radius[w] = radius[r];
                charge[w] = charge[r];
                alive[w] = 1;
            }
            ++w;
        }
        id.resize(w);
        material.resize(w);
        owned.resize(w);
        owner.resize(w);
        px.resize(w);
        py.resize(w);
        pz.resize(w);
        vx.resize(w);
        vy.resize(w);
        vz.resize(w);
        mass.resize(w);
        radius.resize(w);
        charge.resize(w);
        alive.resize(w);
        index.clear();
        index.reserve(w);
        for (size_t i = 0; i < w; ++i) index.emplace(id[i], static_cast<uint32_t>(i));
    }
};

// ---------------------------------------------------------------------------
// Spatial grid (CSR counting sort)
// ---------------------------------------------------------------------------

struct Grid {
    bool active = false;
    double cell = 1;
    std::array<uint32_t, 3> dims{1, 1, 1};
    std::array<double, 3> min{0, 0, 0};
    std::vector<uint32_t> starts; // dims product + 1
    std::vector<uint32_t> items;

    uint64_t cell_count() const {
        return static_cast<uint64_t>(dims[0]) * dims[1] * dims[2];
    }

    uint32_t coord(double p, int axis) const {
        double rel = (p - min[axis]) / cell;
        if (!(rel > 0)) return 0;
        double f = std::floor(rel);
        uint32_t maxc = dims[axis] - 1;
        if (f >= static_cast<double>(maxc)) return maxc;
        return static_cast<uint32_t>(f);
    }

    uint32_t cell_index(double x, double y, double z) const {
        uint32_t cx = coord(x, 0);
        uint32_t cy = coord(y, 1);
        uint32_t cz = coord(z, 2);
        return (cz * dims[1] + cy) * dims[0] + cx;
    }
};

Grid build_grid(const EntityStore& s, const Config& c, double requested_cell) {
    Grid g;
    if (s.size() == 0) return g;
    double cell = requested_cell;
    if (!(cell > 0)) return g;
    double lo[3] = {c.min[0], c.min[1], c.min[2]};
    double hi[3] = {c.max[0], c.max[1], c.max[2]};
    int axes = c.dimensions == 2 ? 2 : 3;
    double ext[3] = {hi[0] - lo[0], hi[1] - lo[1], hi[2] - lo[2]};
    if (axes == 2) ext[2] = 1.0;

    constexpr uint64_t kMaxCells = 6'000'000;
    auto compute_dims = [&](double cs, std::array<uint32_t, 3>& dims) {
        uint64_t prod = 1;
        for (int a = 0; a < 3; ++a) {
            double e = a < axes ? ext[a] : 1.0;
            double d = std::ceil(e / cs);
            if (!(d >= 1)) d = 1;
            if (d > 100'000.0) d = 100'000.0;
            dims[a] = static_cast<uint32_t>(d);
            prod *= dims[a];
            if (prod > 20'000'000ull) return false;
        }
        return prod <= kMaxCells;
    };
    std::array<uint32_t, 3> dims{1, 1, 1};
    if (!compute_dims(cell, dims)) {
        double scale = 1.0;
        while (true) {
            for (int a = 0; a < axes; ++a) {
                dims[a] = static_cast<uint32_t>(
                    std::max(1.0, std::ceil(ext[a] / (cell * scale))));
            }
            dims[2] = axes == 2 ? 1 : dims[2];
            uint64_t prod = static_cast<uint64_t>(dims[0]) * dims[1] * dims[2];
            if (prod <= kMaxCells) break;
            scale *= 1.7;
            if (!std::isfinite(scale)) {
                dims = {1, 1, 1};
                break;
            }
        }
        cell *= scale;
    }
    g.active = true;
    g.cell = cell;
    g.dims = dims;
    g.min = {lo[0], lo[1], lo[2]};

    uint64_t ncells = g.cell_count();
    std::vector<uint32_t> counts(ncells, 0);
    // Compute cell per entity once (counts phase recomputes cheaply).
    for (size_t i = 0; i < s.size(); ++i) {
        if (!s.alive[i]) continue;
        ++counts[g.cell_index(s.px[i], s.py[i], s.pz[i])];
    }
    g.starts.assign(ncells + 1, 0);
    for (uint64_t i = 0; i < ncells; ++i) g.starts[i + 1] = g.starts[i] + counts[i];
    std::vector<uint32_t> cursor(g.starts.begin(), g.starts.end() - 1);
    g.items.resize(g.starts[ncells]);
    for (size_t i = 0; i < s.size(); ++i) {
        if (!s.alive[i]) continue;
        uint32_t ci = g.cell_index(s.px[i], s.py[i], s.pz[i]);
        g.items[cursor[ci]++] = static_cast<uint32_t>(i);
    }
    return g;
}

inline double min_image(double d, double len) {
    if (!(len > 0)) return d;
    double half = 0.5 * len;
    // Ties resolve toward the negative image. Positions are wrapped, so this
    // loop executes at most once in normal operation.
    int guard = 0;
    while (d > half && guard++ < 4) d -= len;
    while (d < -half && guard++ < 4) d += len;
    return d;
}

void gather_neighbors(const Grid& g, const EntityStore& s, const Config& c, uint32_t i,
                      double cutoff2, std::vector<uint32_t>& out) {
    out.clear();
    if (!g.active) return;
    int axes = c.dimensions == 2 ? 2 : 3;
    int base[3] = {static_cast<int>(g.coord(s.px[i], 0)),
                   static_cast<int>(g.coord(s.py[i], 1)),
                   static_cast<int>(g.coord(s.pz[i], 2))};
    if (axes == 2) base[2] = 0;
    int dmax = 3;

    for (int dz = 0; dz < (axes == 3 ? dmax : 1); ++dz) {
        for (int dy = 0; dy < dmax; ++dy) {
            for (int dx = 0; dx < dmax; ++dx) {
                int cx = base[0] + dx - 1;
                int cy = base[1] + dy - 1;
                int cz = base[2] + (axes == 3 ? dz - 1 : 0);
                if (c.boundary_mode == UE_BOUNDARY_PERIODIC) {
                    int nx = static_cast<int>(g.dims[0]);
                    int ny = static_cast<int>(g.dims[1]);
                    int nz = static_cast<int>(g.dims[2]);
                    cx = ((cx % nx) + nx) % nx;
                    cy = ((cy % ny) + ny) % ny;
                    cz = ((cz % nz) + nz) % nz;
                } else {
                    if (cx < 0 || cy < 0 || cz < 0) continue;
                    if (cx >= static_cast<int>(g.dims[0]) ||
                        cy >= static_cast<int>(g.dims[1]) ||
                        cz >= static_cast<int>(g.dims[2]))
                        continue;
                }
                uint32_t ci = (static_cast<uint32_t>(cz) * g.dims[1] +
                               static_cast<uint32_t>(cy)) * g.dims[0] +
                              static_cast<uint32_t>(cx);
                uint32_t begin = g.starts[ci];
                uint32_t end = g.starts[ci + 1];
                for (uint32_t k = begin; k < end; ++k) {
                    uint32_t j = g.items[k];
                    if (j == i || !s.alive[j]) continue;
                    double dxv = s.px[j] - s.px[i];
                    double dyv = s.py[j] - s.py[i];
                    double dzv = axes == 3 ? s.pz[j] - s.pz[i] : 0.0;
                    if (c.boundary_mode == UE_BOUNDARY_PERIODIC) {
                        dxv = min_image(dxv, c.max[0] - c.min[0]);
                        dyv = min_image(dyv, c.max[1] - c.min[1]);
                        if (axes == 3) dzv = min_image(dzv, c.max[2] - c.min[2]);
                    }
                    double r2 = dxv * dxv + dyv * dyv + dzv * dzv;
                    if (r2 > 0 && r2 <= cutoff2) out.push_back(j);
                }
            }
        }
    }
    // Neighbor cells may overlap when a dimension has fewer than three cells.
    std::sort(out.begin(), out.end());
    out.erase(std::unique(out.begin(), out.end()), out.end());
}

// ---------------------------------------------------------------------------
// World
// ---------------------------------------------------------------------------

struct World {
    Config cfg;
    uint64_t seed = 0;
    uint64_t step_index = 0;
    uint64_t total_steps = 0;
    EntityStore store;

    std::vector<double> ax, ay, az;
    std::vector<uint32_t> work_indices;

    double last_step_ms = 0;
    uint64_t interactions_last_step = 0;

    explicit World(const Config& c, uint64_t s) : cfg(c), seed(s) {}

    bool has_pair_forces() const {
        return (cfg.gravity != 0 || cfg.coulomb != 0) && cfg.cutoff > 0;
    }

    void add_entities(const ue_entity* entities, size_t count) {
        if (count == 0) return;
        if (count > cfg.max_entities) fail(UE_ERROR_CAPACITY, "batch exceeds max_entities");
        uint64_t alive = store.alive_count();
        if (count > cfg.max_entities - alive) fail(UE_ERROR_CAPACITY, "entity capacity exceeded");

        std::unordered_set<uint64_t> seen;
        seen.reserve(count * 2);
        for (size_t k = 0; k < count; ++k) {
            const ue_entity& e = entities[k];
            if (!seen.insert(e.id).second) {
                fail(UE_ERROR_DUPLICATE, "duplicate entity id in batch");
            }
            if (store.index.find(e.id) != store.index.end()) {
                fail(UE_ERROR_DUPLICATE, "entity id already exists");
            }
            if (!is_finite(e.position[0]) || !is_finite(e.position[1]) ||
                !is_finite(e.position[2]) || !is_finite(e.velocity[0]) ||
                !is_finite(e.velocity[1]) || !is_finite(e.velocity[2]) ||
                !is_finite(e.mass) || !is_finite(e.radius) || !is_finite(e.charge)) {
                fail(UE_ERROR_INVALID_ARGUMENT, "entity contains non-finite numeric value");
            }
            if (e.mass < 0) fail(UE_ERROR_INVALID_ARGUMENT, "entity mass must be non-negative");
            if (e.radius < 0) fail(UE_ERROR_INVALID_ARGUMENT, "entity radius must be non-negative");
            if (cfg.collision_mode == UE_COLLISION_ELASTIC && e.mass <= 0) {
                fail(UE_ERROR_INVALID_ARGUMENT, "collisions require positive mass");
            }
            if ((e.flags & UE_ENTITY_OWNED) && (e.flags & UE_ENTITY_GHOST)) {
                fail(UE_ERROR_INVALID_ARGUMENT, "entity cannot be both owned and ghost");
            }
            for (int a = 0; a < cfg.dimensions; ++a) {
                if (e.position[a] < cfg.min[a] || e.position[a] > cfg.max[a]) {
                    fail(UE_ERROR_INVALID_ARGUMENT, "entity position outside world bounds");
                }
            }
        }

        store.reserve_more(count);
        for (size_t k = 0; k < count; ++k) {
            const ue_entity& e = entities[k];
            uint32_t idx = static_cast<uint32_t>(store.id.size());
            store.id.push_back(e.id);
            store.material.push_back(e.material);
            bool ghost = (e.flags & UE_ENTITY_GHOST) != 0;
            bool owned = !ghost;
            store.owned.push_back(owned ? 1 : 0);
            store.owner.push_back(e.owner);
            store.px.push_back(e.position[0]);
            store.py.push_back(e.position[1]);
            store.pz.push_back(e.position[2]);
            store.vx.push_back(e.velocity[0]);
            store.vy.push_back(e.velocity[1]);
            store.vz.push_back(e.velocity[2]);
            store.mass.push_back(e.mass);
            store.radius.push_back(e.radius);
            store.charge.push_back(e.charge);
            store.alive.push_back(1);
            store.index.emplace(e.id, idx);
        }
    }

    void remove_entities(const uint64_t* ids, size_t count) {
        if (count == 0) return;
        std::vector<uint32_t> idxs;
        idxs.reserve(count);
        for (size_t k = 0; k < count; ++k) {
            auto it = store.index.find(ids[k]);
            if (it == store.index.end() || !store.alive[it->second]) {
                fail(UE_ERROR_NOT_FOUND, "entity id not found");
            }
            idxs.push_back(it->second);
        }
        for (size_t k = 0; k < count; ++k) {
            uint32_t idx = idxs[k];
            store.alive[idx] = 0;
            store.index.erase(ids[k]);
        }
        compact_if_needed();
    }

    void apply_impulses(const ue_impulse* impulses, size_t count) {
        if (count == 0) return;
        std::vector<uint32_t> idxs;
        idxs.reserve(count);
        for (size_t k = 0; k < count; ++k) {
            if (!is_finite(impulses[k].delta_velocity[0]) ||
                !is_finite(impulses[k].delta_velocity[1]) ||
                !is_finite(impulses[k].delta_velocity[2])) {
                fail(UE_ERROR_INVALID_ARGUMENT, "impulse contains non-finite value");
            }
            auto it = store.index.find(impulses[k].id);
            if (it == store.index.end() || !store.alive[it->second]) {
                fail(UE_ERROR_NOT_FOUND, "entity id not found");
            }
            idxs.push_back(it->second);
        }
        for (size_t k = 0; k < count; ++k) {
            uint32_t idx = idxs[k];
            store.vx[idx] += impulses[k].delta_velocity[0];
            store.vy[idx] += impulses[k].delta_velocity[1];
            store.vz[idx] += impulses[k].delta_velocity[2];
        }
    }

    void set_owners(const uint64_t* ids, const uint32_t* owners, size_t count) {
        for (size_t k = 0; k < count; ++k) {
            auto it = store.index.find(ids[k]);
            if (it == store.index.end()) fail(UE_ERROR_NOT_FOUND, "entity id not found");
            store.owned[it->second] = 1;
            store.owner[it->second] = owners[k];
        }
    }

    void set_ghosts(const uint64_t* ids, size_t count) {
        for (size_t k = 0; k < count; ++k) {
            auto it = store.index.find(ids[k]);
            if (it == store.index.end()) fail(UE_ERROR_NOT_FOUND, "entity id not found");
            store.owned[it->second] = 0;
        }
    }

    void compact_if_needed() {
        size_t dead = 0;
        for (uint8_t a : store.alive) dead += a ? 0 : 1;
        if (dead > 4096 && dead * 4 > store.size()) store.compact();
    }

    template <class Fn>
    void parallel_ranges(size_t count, Fn&& fn) {
        uint32_t threads = cfg.threads;
        if (threads <= 1 || count < 2048) {
            fn(static_cast<size_t>(0), count);
            return;
        }
        size_t chunks = std::min<size_t>(threads, (count + 1023) / 1024);
        if (chunks <= 1) {
            fn(static_cast<size_t>(0), count);
            return;
        }
        std::vector<std::thread> workers;
        workers.reserve(chunks - 1);
        size_t chunk = (count + chunks - 1) / chunks;
        for (size_t t = 1; t < chunks; ++t) {
            size_t begin = t * chunk;
            size_t end = std::min(count, begin + chunk);
            if (begin >= end) break;
            workers.emplace_back([&fn, begin, end] { fn(begin, end); });
        }
        fn(0, std::min(count, chunk));
        for (auto& w : workers) w.join();
    }

    void ensure_work_buffers() {
        size_t n = store.size();
        if (ax.size() < n) {
            ax.resize(n);
            ay.resize(n);
            az.resize(n);
        }
    }

    void compute_forces(std::vector<uint32_t>& owned_list, int axes, uint64_t& interactions) {
        size_t n = store.size();
        if (n == 0) return;
        for (size_t i = 0; i < n; ++i) {
            ax[i] = cfg.field[0];
            ay[i] = cfg.field[1];
            az[i] = axes == 3 ? cfg.field[2] : 0.0;
        }
        if (!has_pair_forces()) return;

        Grid grid = build_grid(store, cfg, cfg.cutoff);
        if (!grid.active) return;
        const double cutoff2 = cfg.cutoff * cfg.cutoff;
        const double soft2 = cfg.softening * cfg.softening;
        const bool strict = cfg.numeric_mode == UE_NUMERIC_STRICT;
        std::atomic<uint64_t> total{0};

        size_t n_owned = owned_list.size();
        parallel_ranges(n_owned, [&](size_t begin, size_t end) {
            std::vector<uint32_t> cand;
            uint64_t local_interactions = 0;
            for (size_t k = begin; k < end; ++k) {
                uint32_t i = owned_list[k];
                if (!store.alive[i]) continue;
                gather_neighbors(grid, store, cfg, i, cutoff2, cand);
                if (strict) {
                    std::sort(cand.begin(), cand.end(), [&](uint32_t a, uint32_t b) {
                        return store.id[a] < store.id[b];
                    });
                }
                double sx = 0, sy = 0, sz = 0;
                double q_self = store.charge[i];
                for (uint32_t j : cand) {
                    double dx = store.px[j] - store.px[i];
                    double dy = store.py[j] - store.py[i];
                    double dz = axes == 3 ? store.pz[j] - store.pz[i] : 0.0;
                    if (cfg.boundary_mode == UE_BOUNDARY_PERIODIC) {
                        dx = min_image(dx, cfg.max[0] - cfg.min[0]);
                        dy = min_image(dy, cfg.max[1] - cfg.min[1]);
                        if (axes == 3) dz = min_image(dz, cfg.max[2] - cfg.min[2]);
                    }
                    double raw2 = dx * dx + dy * dy + dz * dz;
                    if (!(raw2 > 0) || raw2 > cutoff2) continue;
                    double denom = raw2 + soft2;
                    double inv = 1.0 / std::sqrt(denom);
                    double inv3 = inv * inv * inv;
                    double coeff = cfg.gravity * store.mass[j] - cfg.coulomb * q_self * store.charge[j];
                    if (coeff == 0) continue;
                    sx += coeff * dx * inv3;
                    sy += coeff * dy * inv3;
                    if (axes == 3) sz += coeff * dz * inv3;
                    ++local_interactions;
                }
                ax[i] += sx;
                ay[i] += sy;
                if (axes == 3) az[i] += sz;
            }
            total.fetch_add(local_interactions, std::memory_order_relaxed);
        });
        interactions = total.load(std::memory_order_relaxed);
    }

    void integrate_one(uint32_t i, int axes) {
        double dt = cfg.dt;
        double vx = store.vx[i] + ax[i] * dt;
        double vy = store.vy[i] + ay[i] * dt;
        double vz = store.vz[i] + (axes == 3 ? az[i] * dt : 0.0);
        if (cfg.drag > 0) {
            double factor = 1.0 - cfg.drag * dt;
            if (factor < 0) factor = 0;
            vx *= factor;
            vy *= factor;
            if (axes == 3) vz *= factor;
        }
        if (cfg.max_speed > 0) {
            double speed2 = vx * vx + vy * vy + (axes == 3 ? vz * vz : 0.0);
            double max2 = cfg.max_speed * cfg.max_speed;
            if (speed2 > max2 && speed2 > 0) {
                double scale = cfg.max_speed / std::sqrt(speed2);
                vx *= scale;
                vy *= scale;
                if (axes == 3) vz *= scale;
            }
        }
        double px = store.px[i] + vx * dt;
        double py = store.py[i] + vy * dt;
        double pz = store.pz[i] + (axes == 3 ? vz * dt : 0.0);

        if (cfg.boundary_mode == UE_BOUNDARY_PERIODIC) {
            double spanx = cfg.max[0] - cfg.min[0];
            double spany = cfg.max[1] - cfg.min[1];
            px = cfg.min[0] + (px - cfg.min[0] - std::floor((px - cfg.min[0]) / spanx) * spanx);
            py = cfg.min[1] + (py - cfg.min[1] - std::floor((py - cfg.min[1]) / spany) * spany);
            if (axes == 3) {
                double spanz = cfg.max[2] - cfg.min[2];
                pz = cfg.min[2] + (pz - cfg.min[2] - std::floor((pz - cfg.min[2]) / spanz) * spanz);
            }
        } else if (cfg.boundary_mode == UE_BOUNDARY_REFLECT) {
            auto reflect = [&](double& p, double& v, double lo, double hi) {
                for (int k = 0; k < 8; ++k) {
                    if (p < lo) {
                        p = lo + (lo - p);
                        v = -v * cfg.wall_restitution;
                    } else if (p > hi) {
                        p = hi - (p - hi);
                        v = -v * cfg.wall_restitution;
                    } else {
                        return;
                    }
                }
                if (p < lo) p = lo;
                if (p > hi) p = hi;
            };
            reflect(px, vx, cfg.min[0], cfg.max[0]);
            reflect(py, vy, cfg.min[1], cfg.max[1]);
            if (axes == 3) reflect(pz, vz, cfg.min[2], cfg.max[2]);
        } else { // open
            bool outside = px < cfg.min[0] || px > cfg.max[0] || py < cfg.min[1] ||
                           py > cfg.max[1];
            if (axes == 3) outside = outside || pz < cfg.min[2] || pz > cfg.max[2];
            if (outside) store.alive[i] = 0;
        }

        store.vx[i] = vx;
        store.vy[i] = vy;
        store.vz[i] = vz;
        store.px[i] = px;
        store.py[i] = py;
        if (axes == 3) store.pz[i] = pz;
    }

    void resolve_collisions() {
        if (cfg.collision_mode != UE_COLLISION_ELASTIC) return;
        size_t n = store.size();
        if (n < 2) return;
        double max_radius = 0;
        for (size_t i = 0; i < n; ++i) {
            if (store.alive[i] && store.radius[i] > max_radius) max_radius = store.radius[i];
        }
        if (!(max_radius > 0)) return;
        Grid grid = build_grid(store, cfg, std::max(1e-12, 2.0 * max_radius));
        if (!grid.active) return;
        int axes = cfg.dimensions == 2 ? 2 : 3;
        std::vector<std::pair<uint32_t, uint32_t>> pairs;
        for (size_t i = 0; i < n; ++i) {
            if (!store.alive[i] || !store.owned[i]) continue;
            // Gather with an artificial cutoff of the largest possible contact.
            std::vector<uint32_t> cand;
            double contact = store.radius[i] + max_radius;
            gather_neighbors(grid, store, cfg, static_cast<uint32_t>(i), contact * contact, cand);
            for (uint32_t j : cand) {
                if (!store.alive[j] || !store.owned[j]) continue;
                if (store.id[i] < store.id[j]) pairs.emplace_back(static_cast<uint32_t>(i), j);
            }
        }
        std::sort(pairs.begin(), pairs.end(), [&](auto a, auto b) {
            if (store.id[a.first] != store.id[b.first]) return store.id[a.first] < store.id[b.first];
            return store.id[a.second] < store.id[b.second];
        });
        pairs.erase(std::unique(pairs.begin(), pairs.end()), pairs.end());
        for (auto [i, j] : pairs) {
            if (!store.alive[i] || !store.alive[j]) continue;
            double dx = store.px[j] - store.px[i];
            double dy = store.py[j] - store.py[i];
            double dz = axes == 3 ? store.pz[j] - store.pz[i] : 0.0;
            if (cfg.boundary_mode == UE_BOUNDARY_PERIODIC) {
                dx = min_image(dx, cfg.max[0] - cfg.min[0]);
                dy = min_image(dy, cfg.max[1] - cfg.min[1]);
                if (axes == 3) dz = min_image(dz, cfg.max[2] - cfg.min[2]);
            }
            double dist2 = dx * dx + dy * dy + dz * dz;
            double rsum = store.radius[i] + store.radius[j];
            if (!(dist2 < rsum * rsum) || !(dist2 > 0)) continue;
            double dist = std::sqrt(dist2);
            double nx = dx / dist, ny = dy / dist, nz = axes == 3 ? dz / dist : 0.0;
            double rvx = store.vx[j] - store.vx[i];
            double rvy = store.vy[j] - store.vy[i];
            double rvz = store.vz[j] - store.vz[i];
            double vrel = rvx * nx + rvy * ny + (axes == 3 ? rvz * nz : 0.0);
            double inv_i = 1.0 / store.mass[i];
            double inv_j = 1.0 / store.mass[j];
            double inv_sum = inv_i + inv_j;
            if (vrel < 0) {
                double jimp = -(1.0 + cfg.restitution) * vrel / inv_sum;
                store.vx[i] -= jimp * nx * inv_i;
                store.vy[i] -= jimp * ny * inv_i;
                if (axes == 3) store.vz[i] -= jimp * nz * inv_i;
                store.vx[j] += jimp * nx * inv_j;
                store.vy[j] += jimp * ny * inv_j;
                if (axes == 3) store.vz[j] += jimp * nz * inv_j;
            }
            double overlap = rsum - dist;
            if (overlap > 0) {
                double ci = overlap * (inv_i / inv_sum);
                double cj = overlap * (inv_j / inv_sum);
                store.px[i] -= nx * ci;
                store.py[i] -= ny * ci;
                if (axes == 3) store.pz[i] -= nz * ci;
                store.px[j] += nx * cj;
                store.py[j] += ny * cj;
                if (axes == 3) store.pz[j] += nz * cj;
            }
        }
    }

    void step(uint64_t steps, bool owned_only) {
        if (steps == 0) return;
        int axes = cfg.dimensions == 2 ? 2 : 3;
        for (uint64_t s = 0; s < steps; ++s) {
            auto t0 = std::chrono::steady_clock::now();
            ensure_work_buffers();
            std::vector<uint32_t> owned_list;
            owned_list.reserve(store.size());
            for (size_t i = 0; i < store.size(); ++i) {
                if (!store.alive[i] || (owned_only && !store.owned[i])) continue;
                owned_list.push_back(static_cast<uint32_t>(i));
            }
            uint64_t interactions = 0;
            compute_forces(owned_list, axes, interactions);

            parallel_ranges(owned_list.size(), [&](size_t begin, size_t end) {
                for (size_t k = begin; k < end; ++k) integrate_one(owned_list[k], axes);
            });
            resolve_collisions();
            ++step_index;
            ++total_steps;
            interactions_last_step = interactions;
            auto t1 = std::chrono::steady_clock::now();
            last_step_ms =
                std::chrono::duration<double, std::milli>(t1 - t0).count();
            compact_if_needed();
        }
    }

    std::vector<uint8_t> canonical_state() const {
        std::vector<uint32_t> order;
        order.reserve(store.size());
        for (size_t i = 0; i < store.size(); ++i) {
            if (store.alive[i] && store.owned[i]) order.push_back(static_cast<uint32_t>(i));
        }
        std::sort(order.begin(), order.end(),
                  [&](uint32_t a, uint32_t b) { return store.id[a] < store.id[b]; });

        std::vector<uint8_t> out;
        out.reserve(96 + order.size() * 84);
        out.insert(out.end(), kStateMagic, kStateMagic + 8);
        append_u32(out, kStateFormatVersion);
        append_u32(out, cfg.dimensions);
        append_u32(out, cfg.numeric_mode);
        append_u32(out, cfg.boundary_mode);
        append_u32(out, cfg.collision_mode);
        append_u32(out, 0);
        append_u64(out, step_index);
        append_u64(out, seed);
        out.insert(out.end(), cfg.ruleset_hash.begin(), cfg.ruleset_hash.end());
        append_u64(out, static_cast<uint64_t>(order.size()));
        for (uint32_t i : order) {
            append_u64(out, store.id[i]);
            append_u32(out, store.material[i]);
            append_f64(out, store.px[i]);
            append_f64(out, store.py[i]);
            append_f64(out, store.pz[i]);
            append_f64(out, store.vx[i]);
            append_f64(out, store.vy[i]);
            append_f64(out, store.vz[i]);
            append_f64(out, store.mass[i]);
            append_f64(out, store.radius[i]);
            append_f64(out, store.charge[i]);
        }
        return out;
    }

    std::array<uint8_t, 32> state_hash() const {
        std::vector<uint8_t> bytes = canonical_state();
        Sha256 h;
        h.update(kHashDomain, sizeof(kHashDomain));
        h.update(bytes.data(), bytes.size());
        return h.finish();
    }
};

World* world_from_buf(const void* raw) {
    if (!raw) fail(UE_ERROR_NULL_POINTER, "null world handle");
    return static_cast<World*>(const_cast<void*>(raw));
}

void set_error(ue_error* err, int32_t code, const std::string& message) {
    if (!err) return;
    err->code = code;
    err->reserved = 0;
    std::snprintf(err->message, sizeof(err->message), "%s", message.c_str());
}

void clear_error(ue_error* err) {
    if (!err) return;
    err->code = 0;
    err->reserved = 0;
    err->message[0] = '\0';
}

std::unique_ptr<World> import_state(const Config& cfg, uint64_t seed, const uint8_t* state,
                                    size_t len) {
    Reader r{state, len, 0};
    char magic[8];
    r.bytes(magic, 8);
    if (std::memcmp(magic, kStateMagic, 8) != 0) {
        fail(UE_ERROR_CORRUPT_STATE, "bad canonical state magic");
    }
    uint32_t format = r.u32();
    if (format != kStateFormatVersion) {
        fail(UE_ERROR_INCOMPATIBLE_VERSION, "unsupported canonical state version");
    }
    uint32_t dims = r.u32();
    uint32_t numeric = r.u32();
    uint32_t boundary = r.u32();
    uint32_t collision = r.u32();
    uint32_t reserved = r.u32();
    if (reserved != 0) fail(UE_ERROR_CORRUPT_STATE, "reserved state field is non-zero");
    uint64_t step_index = r.u64();
    uint64_t state_seed = r.u64();
    std::array<uint8_t, 32> ruleset_hash{};
    r.bytes(ruleset_hash.data(), 32);
    uint64_t count = r.u64();
    if (dims != cfg.dimensions || numeric != cfg.numeric_mode ||
        boundary != cfg.boundary_mode || collision != cfg.collision_mode) {
        fail(UE_ERROR_INCOMPATIBLE_VERSION, "state execution parameters do not match ruleset");
    }
    if (ruleset_hash != cfg.ruleset_hash) {
        fail(UE_ERROR_INCOMPATIBLE_VERSION, "state ruleset hash does not match ruleset");
    }
    if (seed != state_seed) fail(UE_ERROR_INVALID_ARGUMENT, "seed does not match state");
    if (count > cfg.max_entities) fail(UE_ERROR_CAPACITY, "state exceeds max_entities");

    std::vector<ue_entity> entities;
    entities.reserve(static_cast<size_t>(count));
    std::unordered_set<uint64_t> seen;
    seen.reserve(static_cast<size_t>(count) * 2 + 1);
    for (uint64_t k = 0; k < count; ++k) {
        ue_entity e{};
        e.id = r.u64();
        e.material = r.u32();
        e.flags = UE_ENTITY_OWNED;
        if (!seen.insert(e.id).second) fail(UE_ERROR_CORRUPT_STATE, "duplicate id in state");
        e.position[0] = r.f64();
        e.position[1] = r.f64();
        e.position[2] = r.f64();
        e.velocity[0] = r.f64();
        e.velocity[1] = r.f64();
        e.velocity[2] = r.f64();
        e.mass = r.f64();
        e.radius = r.f64();
        e.charge = r.f64();
        entities.push_back(e);
    }
    if (r.off != len) fail(UE_ERROR_CORRUPT_STATE, "trailing bytes in canonical state");

    auto world = std::make_unique<World>(cfg, seed);
    world->step_index = step_index;
    try {
        world->add_entities(entities.data(), entities.size());
    } catch (const EngineError& e) {
        fail(UE_ERROR_CORRUPT_STATE, std::string("invalid entity in state: ") + e.what());
    }
    return world;
}

} // namespace
} // namespace ue

using ue::Config;
using ue::EngineError;
using ue::World;

// ---------------------------------------------------------------------------
// C ABI
// ---------------------------------------------------------------------------

extern "C" {

uint32_t ue_engine_abi_version(void) { return UE_ABI_VERSION; }

void ue_engine_build_info(ue_build_info* out) {
    if (!out) return;
    std::memset(out, 0, sizeof(*out));
    out->abi_version = UE_ABI_VERSION;
#if defined(_MSC_VER)
    out->compiler_major = static_cast<uint32_t>(_MSC_VER);
    std::snprintf(out->compiler, sizeof(out->compiler), "MSVC %d", _MSC_VER);
#elif defined(__clang__)
    out->compiler_major = __clang_major__;
    std::snprintf(out->compiler, sizeof(out->compiler), "Clang %d.%d", __clang_major__,
                  __clang_minor__);
#elif defined(__GNUC__)
    out->compiler_major = __GNUC__;
    std::snprintf(out->compiler, sizeof(out->compiler), "GCC %d.%d.%d", __GNUC__,
                  __GNUC_MINOR__, __GNUC_PATCHLEVEL__);
#else
    std::snprintf(out->compiler, sizeof(out->compiler), "unknown");
#endif
#if defined(__AVX2__)
    out->simd_level = 2;
#elif defined(__SSE2__) || defined(_M_X64)
    out->simd_level = 1;
#else
    out->simd_level = 0;
#endif
    std::snprintf(out->version, sizeof(out->version), "%s", UE_ENGINE_VERSION);
}

void ue_ruleset_defaults(ue_ruleset* out) {
    if (!out) return;
    std::memset(out, 0, sizeof(*out));
    out->struct_size = sizeof(ue_ruleset);
    out->abi_version = UE_ABI_VERSION;
    out->dimensions = 3;
    out->numeric_mode = UE_NUMERIC_STRICT;
    out->boundary_mode = UE_BOUNDARY_PERIODIC;
    out->collision_mode = UE_COLLISION_NONE;
    out->threads = 0;
    out->dt = 1.0 / 60.0;
    out->softening = 0.01;
    out->restitution = 1.0;
    out->wall_restitution = 1.0;
    out->bounds_min[0] = out->bounds_min[1] = out->bounds_min[2] = 0;
    out->bounds_max[0] = out->bounds_max[1] = out->bounds_max[2] = 100;
    out->max_entities = 10'000'000;
}

ue_world* ue_world_create(const ue_ruleset* ruleset, uint64_t seed, ue_error* err) {
    ue::clear_error(err);
    try {
        if (!ruleset) ue::fail(UE_ERROR_NULL_POINTER, "ruleset is null");
        Config cfg = ue::validate_ruleset(*ruleset);
        return reinterpret_cast<ue_world*>(new World(cfg, seed));
    } catch (const EngineError& e) {
        ue::set_error(err, e.code, e.what());
    } catch (const std::exception& e) {
        ue::set_error(err, UE_ERROR_INTERNAL, e.what());
    } catch (...) {
        ue::set_error(err, UE_ERROR_INTERNAL, "unknown engine exception");
    }
    return nullptr;
}

void ue_world_destroy(ue_world* world) {
    if (!world) return;
    try {
        delete reinterpret_cast<World*>(world);
    } catch (...) {
        // Destruction must not throw across the ABI.
    }
}

ue_world* ue_world_import(const ue_ruleset* ruleset, uint64_t seed, const uint8_t* state,
                          size_t state_len, ue_error* err) {
    ue::clear_error(err);
    try {
        if (!ruleset) ue::fail(UE_ERROR_NULL_POINTER, "ruleset is null");
        if (!state) ue::fail(UE_ERROR_NULL_POINTER, "state is null");
        Config cfg = ue::validate_ruleset(*ruleset);
        auto world = ue::import_state(cfg, seed, state, state_len);
        return reinterpret_cast<ue_world*>(world.release());
    } catch (const EngineError& e) {
        ue::set_error(err, e.code, e.what());
    } catch (const std::exception& e) {
        ue::set_error(err, UE_ERROR_INTERNAL, e.what());
    } catch (...) {
        ue::set_error(err, UE_ERROR_INTERNAL, "unknown engine exception");
    }
    return nullptr;
}

int32_t ue_world_add_entities(ue_world* world, const ue_entity* entities, size_t count,
                              ue_error* err) {
    ue::clear_error(err);
    try {
        auto* w = ue::world_from_buf(world);
        if (count > 0 && !entities) ue::fail(UE_ERROR_NULL_POINTER, "entities is null");
        w->add_entities(entities, count);
        return UE_OK;
    } catch (const EngineError& e) {
        ue::set_error(err, e.code, e.what());
        return e.code;
    } catch (const std::exception& e) {
        ue::set_error(err, UE_ERROR_INTERNAL, e.what());
        return UE_ERROR_INTERNAL;
    } catch (...) {
        ue::set_error(err, UE_ERROR_INTERNAL, "unknown engine exception");
        return UE_ERROR_INTERNAL;
    }
}

int32_t ue_world_remove_entities(ue_world* world, const uint64_t* ids, size_t count,
                                 ue_error* err) {
    ue::clear_error(err);
    try {
        auto* w = ue::world_from_buf(world);
        if (count > 0 && !ids) ue::fail(UE_ERROR_NULL_POINTER, "ids is null");
        w->remove_entities(ids, count);
        return UE_OK;
    } catch (const EngineError& e) {
        ue::set_error(err, e.code, e.what());
        return e.code;
    } catch (const std::exception& e) {
        ue::set_error(err, UE_ERROR_INTERNAL, e.what());
        return UE_ERROR_INTERNAL;
    } catch (...) {
        ue::set_error(err, UE_ERROR_INTERNAL, "unknown engine exception");
        return UE_ERROR_INTERNAL;
    }
}

int32_t ue_world_apply_impulses(ue_world* world, const ue_impulse* impulses, size_t count,
                                ue_error* err) {
    ue::clear_error(err);
    try {
        auto* w = ue::world_from_buf(world);
        if (count > 0 && !impulses) ue::fail(UE_ERROR_NULL_POINTER, "impulses is null");
        w->apply_impulses(impulses, count);
        return UE_OK;
    } catch (const EngineError& e) {
        ue::set_error(err, e.code, e.what());
        return e.code;
    } catch (const std::exception& e) {
        ue::set_error(err, UE_ERROR_INTERNAL, e.what());
        return UE_ERROR_INTERNAL;
    } catch (...) {
        ue::set_error(err, UE_ERROR_INTERNAL, "unknown engine exception");
        return UE_ERROR_INTERNAL;
    }
}

static int32_t step_impl(ue_world* world, uint64_t steps, bool owned_only, ue_error* err) {
    ue::clear_error(err);
    try {
        auto* w = ue::world_from_buf(world);
        w->step(steps, owned_only);
        return UE_OK;
    } catch (const EngineError& e) {
        ue::set_error(err, e.code, e.what());
        return e.code;
    } catch (const std::exception& e) {
        ue::set_error(err, UE_ERROR_INTERNAL, e.what());
        return UE_ERROR_INTERNAL;
    } catch (...) {
        ue::set_error(err, UE_ERROR_INTERNAL, "unknown engine exception");
        return UE_ERROR_INTERNAL;
    }
}

int32_t ue_world_step(ue_world* world, uint64_t steps, ue_error* err) {
    return step_impl(world, steps, false, err);
}

int32_t ue_world_step_owned(ue_world* world, uint64_t steps, ue_error* err) {
    return step_impl(world, steps, true, err);
}

int32_t ue_world_state_hash(ue_world* world, uint8_t out[32], ue_error* err) {
    ue::clear_error(err);
    try {
        auto* w = ue::world_from_buf(world);
        if (!out) ue::fail(UE_ERROR_NULL_POINTER, "hash output is null");
        std::array<uint8_t, 32> hash = w->state_hash();
        std::memcpy(out, hash.data(), 32);
        return UE_OK;
    } catch (const EngineError& e) {
        ue::set_error(err, e.code, e.what());
        return e.code;
    } catch (const std::exception& e) {
        ue::set_error(err, UE_ERROR_INTERNAL, e.what());
        return UE_ERROR_INTERNAL;
    } catch (...) {
        ue::set_error(err, UE_ERROR_INTERNAL, "unknown engine exception");
        return UE_ERROR_INTERNAL;
    }
}

int32_t ue_world_state_export(ue_world* world, uint8_t** out, size_t* out_len,
                              ue_error* err) {
    ue::clear_error(err);
    try {
        auto* w = ue::world_from_buf(world);
        if (!out || !out_len) ue::fail(UE_ERROR_NULL_POINTER, "output pointer is null");
        *out = nullptr;
        *out_len = 0;
        std::vector<uint8_t> bytes = w->canonical_state();
        std::unique_ptr<uint8_t[]> buffer(new (std::nothrow) uint8_t[bytes.size()]);
        if (!buffer && !bytes.empty()) ue::fail(UE_ERROR_INTERNAL, "allocation failed");
        if (!bytes.empty()) std::memcpy(buffer.get(), bytes.data(), bytes.size());
        *out_len = bytes.size();
        *out = buffer.release();
        return UE_OK;
    } catch (const EngineError& e) {
        ue::set_error(err, e.code, e.what());
        return e.code;
    } catch (const std::exception& e) {
        ue::set_error(err, UE_ERROR_INTERNAL, e.what());
        return UE_ERROR_INTERNAL;
    } catch (...) {
        ue::set_error(err, UE_ERROR_INTERNAL, "unknown engine exception");
        return UE_ERROR_INTERNAL;
    }
}

void ue_bytes_free(uint8_t* bytes, size_t) { delete[] bytes; }

int32_t ue_world_entity_count(ue_world* world, uint64_t* out, ue_error* err) {
    ue::clear_error(err);
    try {
        auto* w = ue::world_from_buf(world);
        if (!out) ue::fail(UE_ERROR_NULL_POINTER, "output is null");
        *out = w->store.alive_count();
        return UE_OK;
    } catch (const EngineError& e) {
        ue::set_error(err, e.code, e.what());
        return e.code;
    } catch (...) {
        ue::set_error(err, UE_ERROR_INTERNAL, "unknown engine exception");
        return UE_ERROR_INTERNAL;
    }
}

int32_t ue_world_entity_exists(ue_world* world, uint64_t id, uint32_t* out_exists,
                               ue_error* err) {
    ue::clear_error(err);
    try {
        auto* w = ue::world_from_buf(world);
        if (!out_exists) ue::fail(UE_ERROR_NULL_POINTER, "output is null");
        auto it = w->store.index.find(id);
        *out_exists = (it != w->store.index.end() && w->store.alive[it->second]) ? 1u : 0u;
        return UE_OK;
    } catch (const EngineError& e) {
        ue::set_error(err, e.code, e.what());
        return e.code;
    } catch (...) {
        ue::set_error(err, UE_ERROR_INTERNAL, "unknown engine exception");
        return UE_ERROR_INTERNAL;
    }
}

int32_t ue_world_get_entity(ue_world* world, uint64_t id, ue_entity* out, ue_error* err) {
    ue::clear_error(err);
    try {
        auto* w = ue::world_from_buf(world);
        if (!out) ue::fail(UE_ERROR_NULL_POINTER, "output is null");
        std::memset(out, 0, sizeof(*out));
        auto it = w->store.index.find(id);
        if (it == w->store.index.end() || !w->store.alive[it->second]) {
            ue::fail(UE_ERROR_NOT_FOUND, "entity does not exist");
        }
        uint32_t i = it->second;
        out->id = w->store.id[i];
        out->material = w->store.material[i];
        out->flags = w->store.owned[i] ? UE_ENTITY_OWNED : UE_ENTITY_GHOST;
        out->owner = w->store.owner[i];
        out->position[0] = w->store.px[i];
        out->position[1] = w->store.py[i];
        out->position[2] = w->store.pz[i];
        out->velocity[0] = w->store.vx[i];
        out->velocity[1] = w->store.vy[i];
        out->velocity[2] = w->store.vz[i];
        out->mass = w->store.mass[i];
        out->radius = w->store.radius[i];
        out->charge = w->store.charge[i];
        return UE_OK;
    } catch (const EngineError& e) {
        ue::set_error(err, e.code, e.what());
        return e.code;
    } catch (...) {
        ue::set_error(err, UE_ERROR_INTERNAL, "unknown engine exception");
        return UE_ERROR_INTERNAL;
    }
}

int32_t ue_world_step_index(ue_world* world, uint64_t* out, ue_error* err) {
    ue::clear_error(err);
    try {
        auto* w = ue::world_from_buf(world);
        if (!out) ue::fail(UE_ERROR_NULL_POINTER, "output is null");
        *out = w->step_index;
        return UE_OK;
    } catch (const EngineError& e) {
        ue::set_error(err, e.code, e.what());
        return e.code;
    } catch (...) {
        ue::set_error(err, UE_ERROR_INTERNAL, "unknown engine exception");
        return UE_ERROR_INTERNAL;
    }
}

int32_t ue_world_get_stats(ue_world* world, ue_world_stats* out, ue_error* err) {
    ue::clear_error(err);
    try {
        auto* w = ue::world_from_buf(world);
        if (!out) ue::fail(UE_ERROR_NULL_POINTER, "output is null");
        std::memset(out, 0, sizeof(*out));
        out->step_index = w->step_index;
        out->entity_count = w->store.alive_count();
        for (size_t i = 0; i < w->store.size(); ++i) {
            if (!w->store.alive[i]) continue;
            if (w->store.owned[i]) ++out->owned_count;
            else ++out->ghost_count;
        }
        out->interactions_last_step = w->interactions_last_step;
        out->total_steps = w->total_steps;
        out->last_step_ms = w->last_step_ms;
        return UE_OK;
    } catch (const EngineError& e) {
        ue::set_error(err, e.code, e.what());
        return e.code;
    } catch (...) {
        ue::set_error(err, UE_ERROR_INTERNAL, "unknown engine exception");
        return UE_ERROR_INTERNAL;
    }
}

int32_t ue_world_query_entities(ue_world* world, const ue_query* query, ue_entity** out,
                                size_t* out_count, ue_error* err) {
    ue::clear_error(err);
    try {
        auto* w = ue::world_from_buf(world);
        if (!query || !out || !out_count) {
            ue::fail(UE_ERROR_NULL_POINTER, "query output pointer is null");
        }
        *out = nullptr;
        *out_count = 0;
        for (int a = 0; a < 3; ++a) {
            if (!std::isfinite(query->min[a]) || !std::isfinite(query->max[a])) {
                ue::fail(UE_ERROR_INVALID_ARGUMENT, "query bounds must be finite");
            }
            if (query->max[a] < query->min[a] && a < w->cfg.dimensions) {
                ue::fail(UE_ERROR_INVALID_ARGUMENT, "query max must be >= min");
            }
        }
        uint64_t limit = query->limit == 0 ? 10'000 : query->limit;
        if (limit > ue::kMaxQueryLimit) limit = ue::kMaxQueryLimit;

        std::vector<uint32_t> hits;
        for (size_t i = 0; i < w->store.size(); ++i) {
            if (!w->store.alive[i]) continue;
            if (!query->include_ghosts && !w->store.owned[i]) continue;
            bool inside = true;
            for (int a = 0; a < w->cfg.dimensions; ++a) {
                double p = a == 0 ? w->store.px[i] : (a == 1 ? w->store.py[i] : w->store.pz[i]);
                if (p < query->min[a] || p > query->max[a]) {
                    inside = false;
                    break;
                }
            }
            if (!inside) continue;
            hits.push_back(static_cast<uint32_t>(i));
        }
        std::sort(hits.begin(), hits.end(),
                  [&](uint32_t a, uint32_t b) { return w->store.id[a] < w->store.id[b]; });
        if (hits.size() > limit) hits.resize(static_cast<size_t>(limit));
        if (hits.empty()) return UE_OK;
        std::unique_ptr<ue_entity[]> arr(new (std::nothrow) ue_entity[hits.size()]);
        if (!arr) ue::fail(UE_ERROR_INTERNAL, "allocation failed");
        for (size_t k = 0; k < hits.size(); ++k) {
            uint32_t i = hits[k];
            ue_entity& e = arr[k];
            std::memset(&e, 0, sizeof(e));
            e.id = w->store.id[i];
            e.material = w->store.material[i];
            e.flags = w->store.owned[i] ? UE_ENTITY_OWNED : UE_ENTITY_GHOST;
            e.owner = w->store.owner[i];
            e.position[0] = w->store.px[i];
            e.position[1] = w->store.py[i];
            e.position[2] = w->store.pz[i];
            e.velocity[0] = w->store.vx[i];
            e.velocity[1] = w->store.vy[i];
            e.velocity[2] = w->store.vz[i];
            e.mass = w->store.mass[i];
            e.radius = w->store.radius[i];
            e.charge = w->store.charge[i];
        }
        *out_count = hits.size();
        *out = arr.release();
        return UE_OK;
    } catch (const EngineError& e) {
        ue::set_error(err, e.code, e.what());
        return e.code;
    } catch (const std::exception& e) {
        ue::set_error(err, UE_ERROR_INTERNAL, e.what());
        return UE_ERROR_INTERNAL;
    } catch (...) {
        ue::set_error(err, UE_ERROR_INTERNAL, "unknown engine exception");
        return UE_ERROR_INTERNAL;
    }
}

void ue_entities_free(ue_entity* entities, size_t) { delete[] entities; }

int32_t ue_world_set_owners(ue_world* world, const uint64_t* ids, const uint32_t* owners,
                            size_t count, ue_error* err) {
    ue::clear_error(err);
    try {
        auto* w = ue::world_from_buf(world);
        if (count > 0 && (!ids || !owners)) ue::fail(UE_ERROR_NULL_POINTER, "null array");
        w->set_owners(ids, owners, count);
        return UE_OK;
    } catch (const EngineError& e) {
        ue::set_error(err, e.code, e.what());
        return e.code;
    } catch (...) {
        ue::set_error(err, UE_ERROR_INTERNAL, "unknown engine exception");
        return UE_ERROR_INTERNAL;
    }
}

int32_t ue_world_set_ghosts(ue_world* world, const uint64_t* ids, size_t count,
                            ue_error* err) {
    ue::clear_error(err);
    try {
        auto* w = ue::world_from_buf(world);
        if (count > 0 && !ids) ue::fail(UE_ERROR_NULL_POINTER, "ids is null");
        w->set_ghosts(ids, count);
        return UE_OK;
    } catch (const EngineError& e) {
        ue::set_error(err, e.code, e.what());
        return e.code;
    } catch (...) {
        ue::set_error(err, UE_ERROR_INTERNAL, "unknown engine exception");
        return UE_ERROR_INTERNAL;
    }
}

} // extern "C"
