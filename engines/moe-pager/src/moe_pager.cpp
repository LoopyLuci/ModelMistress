#include "moe_pager.h"

#include <algorithm>
#include <cstdlib>
#include <cstring>
#include <stdexcept>

#ifdef _WIN32
#define NOMINMAX
#include <malloc.h>
#include <windows.h>
#else
#include <cerrno>
#include <fcntl.h>
#include <unistd.h>
#endif

namespace mmpager {

namespace {

constexpr size_t kPage = 4096;

size_t page_up(size_t n) { return (n + kPage - 1) / kPage * kPage; }

uint8_t * aligned_new(size_t bytes) {
#ifdef _WIN32
    return static_cast<uint8_t *>(_aligned_malloc(bytes, kPage));
#else
    void * p = nullptr;
    return posix_memalign(&p, kPage, bytes) == 0 ? static_cast<uint8_t *>(p) : nullptr;
#endif
}

void aligned_delete(uint8_t * p) {
#ifdef _WIN32
    _aligned_free(p);
#else
    free(p);
#endif
}

}  // namespace

class File {
public:
#ifdef _WIN32
    File(const std::string & path, bool) {
        const int n = MultiByteToWideChar(CP_UTF8, 0, path.c_str(), -1, nullptr, 0);
        std::wstring wide(n > 0 ? n : 1, L'\0');
        MultiByteToWideChar(CP_UTF8, 0, path.c_str(), -1, &wide[0], n);
        handle_ = CreateFileW(wide.c_str(), GENERIC_READ, FILE_SHARE_READ, nullptr, OPEN_EXISTING, FILE_ATTRIBUTE_NORMAL, nullptr);
        if (handle_ == INVALID_HANDLE_VALUE) throw std::runtime_error("moe pager: cannot open " + path);
    }
    ~File() { CloseHandle(handle_); }
    int64_t read(void * dst, size_t n, uint64_t offset) {
        OVERLAPPED at{};
        at.Offset = static_cast<DWORD>(offset);
        at.OffsetHigh = static_cast<DWORD>(offset >> 32);
        DWORD got = 0;
        if (!ReadFile(handle_, dst, static_cast<DWORD>(n), &got, &at)) return GetLastError() == ERROR_HANDLE_EOF ? 0 : -1;
        return got;
    }

private:
    HANDLE handle_;
#else
    File(const std::string & path, bool direct) {
        buffered_ = open(path.c_str(), O_RDONLY | O_CLOEXEC);
        if (buffered_ < 0) throw std::runtime_error("moe pager: cannot open " + path);
#ifdef O_DIRECT
        if (direct) direct_ = open(path.c_str(), O_RDONLY | O_CLOEXEC | O_DIRECT);
#else
        (void) direct;
#endif
    }
    ~File() {
        if (direct_ >= 0) close(direct_);
        close(buffered_);
    }
    int64_t read(void * dst, size_t n, uint64_t offset) {
        if (direct_ >= 0) {
            const ssize_t got = pread(direct_, dst, n, static_cast<off_t>(offset));
            if (got >= 0 || errno != EINVAL) return got;
        }
        const ssize_t got = pread(buffered_, dst, n, static_cast<off_t>(offset));
#ifdef POSIX_FADV_DONTNEED
        if (got > 0) posix_fadvise(buffered_, static_cast<off_t>(offset), got, POSIX_FADV_DONTNEED);
#endif
        return got;
    }

private:
    int buffered_ = -1;
    int direct_ = -1;
#endif
};

Pager::Pager(const std::string & path, std::vector<TensorInfo> tensors, const Options & options)
    : tensors_(std::move(tensors)), read_(options.read) {
    size_t largest = 0;
    size_t all = 0;
    for (const TensorInfo & t : tensors_) {
        largest = std::max(largest, t.expert_bytes);
        all += static_cast<size_t>(t.n_expert);
    }
    if (!read_) {
        file_.reset(new File(path, options.direct));
        File * file = file_.get();
        read_ = [file](void * dst, size_t n, uint64_t offset) { return file->read(dst, n, offset); };
    }
    // One extra page on each side: an expert rarely starts or ends on a page boundary.
    stride_ = page_up(largest) + 2 * kPage;
    const size_t count = largest == 0 ? 0 : std::min(options.budget_bytes / stride_, all);
    if (count > 0) {
        pool_ = aligned_new(count * stride_);
        if (pool_ == nullptr) throw std::runtime_error("moe pager: cannot allocate the expert pool");
    }
    slots_.resize(count);
    for (size_t i = 0; i < count; ++i) {
        slots_[i].buffer = pool_ + i * stride_;
        lru_.push_back(static_cast<int>(i));
        slots_[i].age = std::prev(lru_.end());
    }
    const int threads = std::max(1, options.io_threads);
    for (int i = 0; i < threads; ++i) workers_.emplace_back([this] { worker(); });
}

Pager::~Pager() {
    {
        std::lock_guard<std::mutex> hold(lock_);
        stop_ = true;
    }
    work_.notify_all();
    for (std::thread & t : workers_) t.join();
    aligned_delete(pool_);
}

bool Pager::valid(int tensor, int32_t expert) const {
    return tensor >= 0 && tensor < static_cast<int>(tensors_.size()) && expert >= 0 && expert < tensors_[tensor].n_expert;
}

int Pager::claim_locked(uint64_t key) {
    for (auto it = lru_.rbegin(); it != lru_.rend(); ++it) {
        Slot & s = slots_[*it];
        if (s.pins > 0 || s.state == State::Loading) continue;
        const int index = *it;
        if (s.state == State::Ready) where_.erase(s.key);
        s.key = key;
        s.state = State::Loading;
        where_[key] = index;
        lru_.splice(lru_.begin(), lru_, s.age);
        queue_.push_back(index);
        return index;
    }
    return -1;
}

void Pager::acquire(int tensor, const int32_t * experts, int n, const void ** rows, int32_t * held) {
    std::unique_lock<std::mutex> hold(lock_);
    for (int i = 0; i < n; ++i) {
        held[i] = -1;
        if (!valid(tensor, experts[i])) continue;
        const uint64_t key = key_of(tensor, experts[i]);
        const auto found = where_.find(key);
        int index;
        if (found != where_.end()) {
            index = found->second;
            lru_.splice(lru_.begin(), lru_, slots_[index].age);
            ++stats_.hits;
        } else {
            index = claim_locked(key);
            if (index < 0) {
                ++stats_.bypass;
                continue;
            }
            ++stats_.misses;
        }
        ++slots_[index].pins;
        held[i] = index;
    }
    work_.notify_all();
    loaded_.wait(hold, [&] {
        for (int i = 0; i < n; ++i)
            if (held[i] >= 0 && slots_[held[i]].state == State::Loading) return false;
        return true;
    });
    for (int i = 0; i < n; ++i) {
        if (held[i] < 0) continue;
        Slot & s = slots_[held[i]];
        if (s.state == State::Ready) {
            rows[i] = s.buffer + s.skew;
        } else {
            ++stats_.failed;
            if (--s.pins == 0) s.state = State::Empty;
            held[i] = -1;
        }
    }
}

void Pager::release(const int32_t * held, int n) {
    std::lock_guard<std::mutex> hold(lock_);
    for (int i = 0; i < n; ++i)
        if (held[i] >= 0) --slots_[held[i]].pins;
}

void Pager::prefetch(int tensor, const int32_t * experts, int n) {
    std::lock_guard<std::mutex> hold(lock_);
    for (int i = 0; i < n; ++i) {
        if (!valid(tensor, experts[i])) continue;
        const uint64_t key = key_of(tensor, experts[i]);
        if (where_.count(key) == 0) {
            if (claim_locked(key) < 0) break;
            ++stats_.misses;
        }
    }
    work_.notify_all();
}

bool Pager::load(int slot, uint64_t key) {
    const TensorInfo & t = tensors_[key >> 32];
    const uint64_t at = t.file_offset + (key & 0xffffffffu) * t.expert_bytes;
    const uint64_t from = at / kPage * kPage;
    const size_t skew = static_cast<size_t>(at - from);
    const size_t need = skew + t.expert_bytes;
    Slot & s = slots_[slot];   // the fields written here are the loader's while the slot is Loading
    size_t got = 0;
    while (got < need) {
        const int64_t n = read_(s.buffer + got, page_up(need) - got, from + got);
        if (n <= 0) return false;
        got += static_cast<size_t>(n);
    }
    s.skew = skew;
    return true;
}

void Pager::worker() {
    std::unique_lock<std::mutex> hold(lock_);
    for (;;) {
        work_.wait(hold, [this] { return stop_ || !queue_.empty(); });
        if (stop_) return;
        const int index = queue_.front();
        queue_.pop_front();
        const uint64_t key = slots_[index].key;
        hold.unlock();
        const bool ok = load(index, key);
        hold.lock();
        Slot & s = slots_[index];
        if (ok) {
            s.state = State::Ready;
            stats_.bytes_read += tensors_[key >> 32].expert_bytes;
        } else {
            where_.erase(key);
            s.state = s.pins > 0 ? State::Failed : State::Empty;
        }
        loaded_.notify_all();
    }
}

Stats Pager::stats() const {
    std::lock_guard<std::mutex> hold(lock_);
    return stats_;
}

}  // namespace mmpager
