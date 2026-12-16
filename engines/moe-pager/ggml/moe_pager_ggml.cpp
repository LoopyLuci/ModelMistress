#include "moe_pager_ggml.h"

#include "ggml-cpu.h"
#include "ggml.h"
#include "gguf.h"

#include <algorithm>
#include <cstdio>
#include <cstring>
#include <mutex>
#include <stdexcept>
#include <unordered_map>
#include <vector>

namespace mmpager {

namespace {

struct Tensor {
    TensorInfo info;
    int64_t ne0 = 0, ne1 = 0;
};

struct Parsed {
    ModelShape shape;
    std::unordered_map<std::string, int> index;
    std::vector<Tensor> tensors;
};

Parsed parse(const std::string & path) {
    ggml_context * meta = nullptr;
    gguf_init_params params = { /*no_alloc*/ true, /*ctx*/ &meta };
    gguf_context * file = gguf_init_from_file(path.c_str(), params);
    if (file == nullptr) throw std::runtime_error("moe pager: cannot read the GGUF header of " + path);
    Parsed out;
    const int64_t split = gguf_find_key(file, "split.count");
    const bool whole = split < 0 || gguf_get_val_u16(file, split) <= 1;
    const uint64_t data = gguf_get_data_offset(file);
    for (int64_t i = 0; i < gguf_get_n_tensors(file); ++i) {
        const char * name = gguf_get_tensor_name(file, i);
        const ggml_tensor * t = ggml_get_tensor(meta, name);
        if (t == nullptr) continue;
        const bool experts = std::strstr(name, "_exps.weight") != nullptr && t->ne[2] > 1 && t->ne[3] == 1;
        if (!experts) {
            out.shape.core_bytes += ggml_nbytes(t);
            continue;
        }
        out.shape.expert_bytes += ggml_nbytes(t);
        Tensor entry;
        entry.info.file_offset = data + gguf_get_tensor_offset(file, i);
        entry.info.expert_bytes = t->nb[2];
        entry.info.n_expert = static_cast<int32_t>(t->ne[2]);
        entry.ne0 = t->ne[0];
        entry.ne1 = t->ne[1];
        out.index.emplace(name, static_cast<int>(out.tensors.size()));
        out.tensors.push_back(entry);
    }
    gguf_free(file);
    ggml_free(meta);
    out.shape.moe = !out.tensors.empty();
    out.shape.pageable = out.shape.moe && whole;
    return out;
}

}  // namespace

struct ModelPager::Impl {
    Parsed parsed;
    std::string path;
    std::unique_ptr<Pager> pager;

    // The tensor in memory is this file's when its bytes match the file at the first, middle and last expert.
    bool owns(const ggml_tensor * t, int id) const {
        const Tensor & mine = parsed.tensors[id];
        if (t->ne[0] != mine.ne0 || t->ne[1] != mine.ne1 || t->ne[2] != mine.info.n_expert || t->nb[2] != mine.info.expert_bytes) return false;
        std::FILE * f = std::fopen(path.c_str(), "rb");
        if (f == nullptr) return false;
        const size_t n = std::min<size_t>(4096, mine.info.expert_bytes);
        std::vector<char> bytes(n);
        bool same = true;
        for (const int e : { 0, mine.info.n_expert / 2, mine.info.n_expert - 1 }) {
            const uint64_t at = mine.info.file_offset + static_cast<uint64_t>(e) * mine.info.expert_bytes;
#ifdef _WIN32
            same = same && _fseeki64(f, static_cast<long long>(at), SEEK_SET) == 0;
#else
            same = same && fseeko(f, static_cast<off_t>(at), SEEK_SET) == 0;
#endif
            same = same && std::fread(bytes.data(), 1, n, f) == n
                   && std::memcmp(bytes.data(), static_cast<const char *>(t->data) + static_cast<size_t>(e) * t->nb[2], n) == 0;
        }
        std::fclose(f);
        return same;
    }
};

namespace {

struct Bound {
    ModelPager::Impl * model = nullptr;   // null: this tensor is not paged
    int id = -1;
    std::vector<int> siblings;            // the layer's other expert tensors, to read at the same time
};

std::mutex g_lock;
std::vector<ModelPager::Impl *> g_models;
std::unordered_map<const void *, Bound> g_bound;   // by the tensor's data pointer

const Bound & bind_locked(const ggml_tensor * t) {
    const auto found = g_bound.find(t->data);
    if (found != g_bound.end()) return found->second;
    Bound bound;
    for (ModelPager::Impl * model : g_models) {
        const auto it = model->parsed.index.find(t->name);
        if (it == model->parsed.index.end() || !model->owns(t, it->second)) continue;
        bound.model = model;
        bound.id = it->second;
        const std::string name = t->name;   // blk.N.ffn_{up,gate,down}_exps.weight
        const size_t kind = name.find(".ffn_");
        // "down" runs last, so by then the others have been used.
        if (kind != std::string::npos && name.find(".ffn_down_") == std::string::npos) {
            for (const char * other : { "up", "gate", "down" }) {
                const auto sibling = model->parsed.index.find(name.substr(0, kind) + ".ffn_" + other + "_exps.weight");
                if (sibling != model->parsed.index.end() && sibling->second != bound.id) bound.siblings.push_back(sibling->second);
            }
        }
        break;
    }
    return g_bound.emplace(t->data, std::move(bound)).first->second;
}

void * on_acquire(void *, const ggml_tensor * weights, const int32_t * experts, int n, const void ** rows, int32_t * held) {
    Bound bound;
    {
        std::lock_guard<std::mutex> hold(g_lock);
        bound = bind_locked(weights);
    }
    if (bound.model == nullptr) return nullptr;
    Pager & pager = *bound.model->pager;
    pager.acquire(bound.id, experts, n, rows, held);
    for (const int sibling : bound.siblings) pager.prefetch(sibling, experts, n);
    return &pager;
}

void on_release(void *, void * ticket, const int32_t * held, int n) {
    static_cast<Pager *>(ticket)->release(held, n);
}

const ggml_cpu_mmid_pager g_hook = { on_acquire, on_release, nullptr };

}  // namespace

ModelShape inspect(const std::string & path) { return parse(path).shape; }

std::unique_ptr<ModelPager> ModelPager::attach(const std::string & path, const Options & options) {
    std::unique_ptr<Impl> impl(new Impl());
    impl->parsed = parse(path);
    if (!impl->parsed.shape.pageable) return nullptr;
    impl->path = path;
    std::vector<TensorInfo> infos;
    for (const Tensor & t : impl->parsed.tensors) infos.push_back(t.info);
    impl->pager.reset(new Pager(path, std::move(infos), options));
    if (impl->pager->slots() == 0) return nullptr;
    {
        std::lock_guard<std::mutex> hold(g_lock);
        g_models.push_back(impl.get());
        g_bound.clear();
    }
    ggml_cpu_set_mmid_pager(&g_hook);
    return std::unique_ptr<ModelPager>(new ModelPager(std::move(impl)));
}

ModelPager::ModelPager(std::unique_ptr<Impl> impl) : impl_(std::move(impl)) {}

ModelPager::~ModelPager() {
    std::lock_guard<std::mutex> hold(g_lock);
    g_models.erase(std::remove(g_models.begin(), g_models.end(), impl_.get()), g_models.end());
    g_bound.clear();
    if (g_models.empty()) ggml_cpu_set_mmid_pager(nullptr);
}

Stats ModelPager::stats() const { return impl_->pager->stats(); }

}  // namespace mmpager
