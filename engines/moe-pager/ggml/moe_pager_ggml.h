// Connects the pager to ggml's CPU mixture-of-experts matrix multiply (needs engines/patches/mm-moe-pager.patch).
#pragma once

#include "moe_pager.h"

#include <memory>
#include <string>

namespace mmpager {

struct ModelShape {
    bool moe = false;            // has 3-D expert tensors
    bool pageable = false;       // and is a single file this adapter can page
    uint64_t expert_bytes = 0;   // all expert tensors together
    uint64_t core_bytes = 0;     // every other tensor
};

ModelShape inspect(const std::string & path);

// While one of these exists, the CPU backend takes this model's experts from a budgeted pool. Load the model memory
// mapped, without weight repacking, and with LLAMA_NO_PREFETCH set, or the whole file is read in anyway.
class ModelPager {
public:
    // Returns null when the file has no experts to page. Throws std::runtime_error on an unreadable file.
    static std::unique_ptr<ModelPager> attach(const std::string & path, const Options & options);
    ~ModelPager();
    Stats stats() const;

    struct Impl;

private:
    explicit ModelPager(std::unique_ptr<Impl> impl);
    std::unique_ptr<Impl> impl_;
};

}  // namespace mmpager
