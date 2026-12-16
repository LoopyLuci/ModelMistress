// Greedy generation with plain mmap, then with the pager at several budgets: every logit must be identical.
// usage: equivalence model.gguf [n_predict] [budget_MiB ...]
#include "llama.h"
#include "moe_pager_ggml.h"

#include <chrono>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <vector>

static std::vector<float> run(llama_model * model, int n_predict, double & seconds) {
    llama_context_params cp = llama_context_default_params();
    cp.n_ctx = 512;
    const char * threads = std::getenv("MM_THREADS");
    cp.n_threads = cp.n_threads_batch = threads ? std::atoi(threads) : 8;
    llama_context * ctx = llama_init_from_model(model, cp);
    if (!ctx) std::exit(1);
    const llama_vocab * vocab = llama_model_get_vocab(model);
    const char * prompt = "Explain how a refrigerator works, then write a Python function that reverses a list.";
    std::vector<llama_token> tokens(256);
    tokens.resize(llama_tokenize(vocab, prompt, (int32_t) std::strlen(prompt), tokens.data(), 256, true, true));
    const int n_vocab = llama_vocab_n_tokens(vocab);
    std::vector<float> all;
    llama_token next = 0;
    const auto start = std::chrono::steady_clock::now();
    for (int i = 0; i <= n_predict; ++i) {
        const llama_batch batch = i == 0 ? llama_batch_get_one(tokens.data(), (int32_t) tokens.size()) : llama_batch_get_one(&next, 1);
        if (llama_decode(ctx, batch) != 0) std::exit(1);
        const float * logits = llama_get_logits_ith(ctx, -1);
        all.insert(all.end(), logits, logits + n_vocab);
        next = 0;
        for (int v = 1; v < n_vocab; ++v)
            if (logits[v] > logits[next]) next = v;
    }
    seconds = std::chrono::duration<double>(std::chrono::steady_clock::now() - start).count();
    llama_free(ctx);
    return all;
}

int main(int argc, char ** argv) {
    if (argc < 2) return 2;
    const int n_predict = argc > 2 ? std::atoi(argv[2]) : 32;
    std::vector<size_t> budgets;
    for (int i = 3; i < argc; ++i) budgets.push_back(std::strtoull(argv[i], nullptr, 10) << 20);
    if (budgets.empty()) budgets = { size_t(64) << 20, size_t(1) << 30, size_t(8) << 30 };
#ifdef _WIN32
    _putenv_s("LLAMA_NO_PREFETCH", "1");
#else
    setenv("LLAMA_NO_PREFETCH", "1", 1);
#endif
    llama_log_set([](ggml_log_level level, const char * text, void *) { if (level == GGML_LOG_LEVEL_ERROR) std::fputs(text, stderr); }, nullptr);
    llama_backend_init();
    llama_model_params mp = llama_model_default_params();
    mp.n_gpu_layers = 0;
    mp.use_extra_bufts = false;
    llama_model * model = llama_model_load_from_file(argv[1], mp);
    if (!model) return 1;

    double plain_s = 0;
    const std::vector<float> plain = run(model, n_predict, plain_s);
    std::printf("mmap:            %6.1f s\n", plain_s);
    int bad = 0;
    for (const size_t budget : budgets) {
        mmpager::Options options;
        options.budget_bytes = budget;
        auto pager = mmpager::ModelPager::attach(argv[1], options);
        if (!pager) { std::printf("budget %zu MiB: not paged\n", budget >> 20); ++bad; continue; }
        double paged_s = 0;
        const std::vector<float> paged = run(model, n_predict, paged_s);
        const mmpager::Stats s = pager->stats();
        const bool same = paged.size() == plain.size() && std::memcmp(paged.data(), plain.data(), paged.size() * sizeof(float)) == 0;
        std::printf("budget %5zu MiB: %6.1f s  %s  hits %llu misses %llu bypass %llu failed %llu read %.2f GB\n", budget >> 20, paged_s,
                    same ? "IDENTICAL" : "DIFFERENT", (unsigned long long) s.hits, (unsigned long long) s.misses,
                    (unsigned long long) s.bypass, (unsigned long long) s.failed, s.bytes_read / 1e9);
        if (!same || s.hits + s.misses == 0 || s.failed != 0) ++bad;
    }
    llama_model_free(model);
    return bad == 0 ? 0 : 1;
}
