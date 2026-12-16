// A budgeted pool of mixture-of-experts weights, read from the model file on demand. No ggml dependency.
//
// The caller keeps its own (memory-mapped) pointer for every expert and lets the pager replace it with a pool slot when
// the pager has the expert. Whatever the pager cannot serve (pool too small, a failed read) keeps the caller's pointer,
// so a problem here costs speed, never correctness.
#pragma once

#include <condition_variable>
#include <cstddef>
#include <cstdint>
#include <deque>
#include <functional>
#include <list>
#include <memory>
#include <mutex>
#include <string>
#include <thread>
#include <unordered_map>
#include <vector>

namespace mmpager {

// Reads up to n bytes at offset into dst; returns the count read, or a negative number on error.
using ReadFn = std::function<int64_t(void * dst, size_t n, uint64_t offset)>;

struct TensorInfo {
    uint64_t file_offset = 0;   // of expert 0 in the file
    size_t   expert_bytes = 0;  // experts are contiguous: expert e starts at file_offset + e * expert_bytes
    int32_t  n_expert = 0;
};

struct Options {
    size_t budget_bytes = 0;    // memory for the slots
    int    io_threads = 4;
    bool   direct = true;       // try unbuffered reads, so the system cache holds no second copy
    ReadFn read;                // replaces the file reads (tests)
};

struct Stats {
    uint64_t hits = 0;          // wanted and already in a slot, or already being read
    uint64_t misses = 0;        // wanted and had to be read
    uint64_t bypass = 0;        // wanted but no slot was free: the caller's pointer was used
    uint64_t failed = 0;        // the read failed: the caller's pointer was used
    uint64_t bytes_read = 0;
};

class File;

class Pager {
public:
    // Throws std::runtime_error when the file cannot be opened or the pool cannot be allocated.
    Pager(const std::string & path, std::vector<TensorInfo> tensors, const Options & options);
    ~Pager();
    Pager(const Pager &) = delete;
    Pager & operator=(const Pager &) = delete;

    // For each i: makes expert experts[i] of `tensor` resident if possible. On success rows[i] is its slot pointer and
    // held[i] the slot to give back to release(); otherwise rows[i] is left as it was and held[i] is -1. Blocks until
    // the reads finish.
    void acquire(int tensor, const int32_t * experts, int n, const void ** rows, int32_t * held);
    void release(const int32_t * held, int n);
    // Starts reading experts that will be wanted soon. Never blocks and never evicts a slot in use.
    void prefetch(int tensor, const int32_t * experts, int n);

    Stats stats() const;
    size_t slots() const { return slots_.size(); }

private:
    enum class State { Empty, Loading, Ready, Failed };
    struct Slot {
        uint64_t key = 0;
        State state = State::Empty;
        int pins = 0;
        uint8_t * buffer = nullptr;
        size_t skew = 0;        // the expert starts this far into the buffer (reads are page aligned)
        std::list<int>::iterator age;
    };

    static uint64_t key_of(int tensor, int32_t expert) { return (uint64_t(uint32_t(tensor)) << 32) | uint32_t(expert); }
    bool valid(int tensor, int32_t expert) const;
    int claim_locked(uint64_t key);   // a slot now Loading for key, or -1
    void worker();
    bool load(int slot, uint64_t key);

    std::vector<TensorInfo> tensors_;
    std::unique_ptr<File> file_;
    ReadFn read_;
    std::vector<Slot> slots_;
    uint8_t * pool_ = nullptr;
    size_t stride_ = 0;

    mutable std::mutex lock_;
    std::condition_variable work_, loaded_;
    std::unordered_map<uint64_t, int> where_;
    std::list<int> lru_;              // front = used last
    std::deque<int> queue_;
    std::vector<std::thread> workers_;
    Stats stats_;
    bool stop_ = false;
};

}  // namespace mmpager
