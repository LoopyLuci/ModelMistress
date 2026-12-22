#include "moe_pager.h"

#include <algorithm>
#include <atomic>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <random>
#include <thread>
#include <vector>

using mmpager::Options;
using mmpager::Pager;
using mmpager::TensorInfo;

static int failures = 0;
#define CHECK(x) do { if (!(x)) { std::fprintf(stderr, "%s:%d: CHECK(%s) failed\n", __FILE__, __LINE__, #x); ++failures; } } while (0)

namespace {

constexpr size_t kExpert = 5000;   // not a multiple of the page size, so experts straddle pages
constexpr int kExperts = 16;

// A fake file: byte i is a function of i, so any misplaced read shows.
uint8_t byte_at(uint64_t i) { return static_cast<uint8_t>(i * 131 + (i >> 8) * 7 + 3); }

struct FakeFile {
    std::vector<uint8_t> data;
    std::atomic<int> reads{0};
    std::atomic<bool> fail{false};
    size_t chunk = SIZE_MAX;       // largest read it will serve at once (short reads)
    FakeFile() : data(100 + 2 * kExperts * kExpert) {
        for (size_t i = 0; i < data.size(); ++i) data[i] = byte_at(i);
    }
    mmpager::ReadFn fn() {
        return [this](void * dst, size_t n, uint64_t off) -> int64_t {
            ++reads;
            if (fail) return -1;
            if (off >= data.size()) return 0;
            const size_t got = std::min({n, chunk, data.size() - static_cast<size_t>(off)});
            std::memcpy(dst, data.data() + off, got);
            return static_cast<int64_t>(got);
        };
    }
};

std::vector<TensorInfo> two_tensors() {
    return { TensorInfo{100, kExpert, kExperts}, TensorInfo{100 + kExperts * kExpert, kExpert, kExperts} };
}

// The budget that yields exactly `slots` slots (a slot is the page-rounded expert plus two pages).
size_t budget(size_t slots) { return slots * (8192 + 2 * 4096); }

bool same(const void * row, const FakeFile & f, int tensor, int expert) {
    return std::memcmp(row, f.data.data() + two_tensors()[tensor].file_offset + expert * kExpert, kExpert) == 0;
}

struct Got {
    std::vector<const void *> rows;
    std::vector<int32_t> held;
};

Got acquire(Pager & p, int tensor, std::vector<int32_t> experts) {
    Got g{std::vector<const void *>(experts.size(), nullptr), std::vector<int32_t>(experts.size(), -1)};
    p.acquire(tensor, experts.data(), static_cast<int>(experts.size()), g.rows.data(), g.held.data());
    return g;
}

void release(Pager & p, const Got & g) { p.release(g.held.data(), static_cast<int>(g.held.size())); }

Pager make(FakeFile & f, size_t slots, int threads = 3) {
    Options o;
    o.budget_bytes = budget(slots);
    o.io_threads = threads;
    o.read = f.fn();
    return Pager("unused", two_tensors(), o);
}

void reads_the_right_bytes_and_then_hits() {
    FakeFile f;
    Pager p = make(f, 4);
    CHECK(p.slots() == 4);
    Got g = acquire(p, 1, {0, 7, 15});
    CHECK(same(g.rows[0], f, 1, 0) && same(g.rows[1], f, 1, 7) && same(g.rows[2], f, 1, 15));
    release(p, g);
    const int reads = f.reads;
    g = acquire(p, 1, {7, 15});
    CHECK(f.reads == reads);
    CHECK(p.stats().hits == 2 && p.stats().misses == 3);
    release(p, g);
}

void evicts_the_least_recently_used() {
    FakeFile f;
    Pager p = make(f, 2);
    release(p, acquire(p, 0, {1}));
    release(p, acquire(p, 0, {2}));
    release(p, acquire(p, 0, {1}));   // 2 is now the oldest
    release(p, acquire(p, 0, {3}));   // evicts 2
    const int reads = f.reads;
    release(p, acquire(p, 0, {1}));
    CHECK(f.reads == reads);
    release(p, acquire(p, 0, {2}));
    CHECK(f.reads > reads);
}

void a_pinned_slot_is_never_evicted_and_overflow_keeps_the_callers_pointer() {
    FakeFile f;
    Pager p = make(f, 2);
    Got held = acquire(p, 0, {4, 5});
    const void * own = "caller";
    int32_t h = 99;
    const int32_t e = 6;
    p.acquire(0, &e, 1, &own, &h);
    CHECK(h == -1 && std::strcmp(static_cast<const char *>(own), "caller") == 0);
    CHECK(p.stats().bypass == 1);
    CHECK(same(held.rows[0], f, 0, 4) && same(held.rows[1], f, 0, 5));
    release(p, held);
    Got after = acquire(p, 0, {6});
    CHECK(same(after.rows[0], f, 0, 6));
    release(p, after);
}

void a_failed_read_keeps_the_callers_pointer_and_the_slot_recovers() {
    FakeFile f;
    Pager p = make(f, 2);
    f.fail = true;
    Got g = acquire(p, 0, {3});
    CHECK(g.held[0] == -1 && g.rows[0] == nullptr);
    CHECK(p.stats().failed == 1);
    f.fail = false;
    g = acquire(p, 0, {3});
    CHECK(g.held[0] >= 0 && same(g.rows[0], f, 0, 3));
    release(p, g);
}

void short_reads_are_completed() {
    FakeFile f;
    f.chunk = 1000;
    Pager p = make(f, 2);
    Got g = acquire(p, 0, {kExperts - 1});
    CHECK(same(g.rows[0], f, 0, kExperts - 1));
    release(p, g);
}

void the_last_expert_of_the_file_reads_past_no_end() {
    FakeFile f;
    Pager p = make(f, 2);
    Got g = acquire(p, 1, {kExperts - 1});
    CHECK(g.held[0] >= 0 && same(g.rows[0], f, 1, kExperts - 1));
    release(p, g);
}

void prefetch_makes_the_next_acquire_a_hit() {
    FakeFile f;
    Pager p = make(f, 4);
    const int32_t wanted[] = {2, 3};
    p.prefetch(0, wanted, 2);
    Got g = acquire(p, 0, {2, 3});
    CHECK(same(g.rows[0], f, 0, 2) && same(g.rows[1], f, 0, 3));
    CHECK(p.stats().misses == 2 && p.stats().hits == 2);
    release(p, g);
}

void no_budget_and_bad_ids_change_nothing() {
    FakeFile f;
    Pager p = make(f, 0);
    Got g = acquire(p, 0, {1});
    CHECK(p.slots() == 0 && g.held[0] == -1 && g.rows[0] == nullptr);
    Pager q = make(f, 2);
    g = acquire(q, 0, {-1, kExperts});
    CHECK(g.held[0] == -1 && g.held[1] == -1);
    g = acquire(q, 5, {1});
    CHECK(g.held[0] == -1);
}

void many_threads_always_see_their_own_expert() {
    FakeFile f;
    f.chunk = 3000;
    Pager p = make(f, 6, 4);
    std::atomic<int> wrong{0};
    std::vector<std::thread> threads;
    for (int t = 0; t < 8; ++t) {
        threads.emplace_back([&, t] {
            std::mt19937 rng(t);
            for (int i = 0; i < 300; ++i) {
                const int tensor = rng() % 2;
                std::vector<int32_t> ids = { static_cast<int32_t>(rng() % kExperts), static_cast<int32_t>(rng() % kExperts) };
                if (i % 3 == 0) p.prefetch(1 - tensor, ids.data(), 2);
                Got g = acquire(p, tensor, ids);
                for (int k = 0; k < 2; ++k)
                    if (g.held[k] >= 0 && !same(g.rows[k], f, tensor, ids[k])) ++wrong;
                release(p, g);
            }
        });
    }
    for (std::thread & t : threads) t.join();
    CHECK(wrong == 0);
}

}  // namespace

int main() {
    reads_the_right_bytes_and_then_hits();
    evicts_the_least_recently_used();
    a_pinned_slot_is_never_evicted_and_overflow_keeps_the_callers_pointer();
    a_failed_read_keeps_the_callers_pointer_and_the_slot_recovers();
    short_reads_are_completed();
    the_last_expert_of_the_file_reads_past_no_end();
    prefetch_makes_the_next_acquire_a_hit();
    no_budget_and_bad_ids_change_nothing();
    many_threads_always_see_their_own_expert();
    if (failures) { std::fprintf(stderr, "%d failed\n", failures); return 1; }
    std::puts("moe_pager: all tests passed");
    return 0;
}
