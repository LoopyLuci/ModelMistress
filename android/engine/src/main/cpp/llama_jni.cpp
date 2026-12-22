#include <android/log.h>
#include <jni.h>

#include <algorithm>
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <memory>
#include <atomic>
#include <mutex>
#include <stdexcept>
#include <string>
#include <vector>

#include "llama.h"
#include "moe_pager_ggml.h"

// Handle-based bridge: a model is loaded once and kept until nativeFree, and each reply clears the KV cache and decodes
// the whole conversation again. Replies stream back through the Kotlin TokenCallback one piece at a time.

namespace {

constexpr int32_t kDefaultContextTokens = 2048;
constexpr int32_t kMinContextTokens = 128;
constexpr int32_t kBatchTokens = 256;
constexpr int32_t kMaxMessages = 256;
constexpr int32_t kMaxNewTokens = 4096;
constexpr jint kReasonStop = 0;
constexpr jint kReasonLength = 1;

std::once_flag g_backend_init;

// llama.cpp prints why a load failed to stderr, which Android drops. Keep the last few warning and error lines so the
// message the person sees says why, and copy every line to logcat for adb.
std::mutex g_log_lock;
std::atomic<bool> g_loading{false};  // debug/info lines go to logcat only while a model loads; per-token graph logs would stall the UI
struct LoadingScope { LoadingScope() { g_loading = true; } ~LoadingScope() { g_loading = false; } };
std::string g_last_problem;

void onLlamaLog(ggml_log_level level, const char* text, void*) {
    if (text == nullptr) return;
    const int priority = level == GGML_LOG_LEVEL_ERROR ? ANDROID_LOG_ERROR
                         : level == GGML_LOG_LEVEL_WARN ? ANDROID_LOG_WARN
                                                        : ANDROID_LOG_DEBUG;
    if (priority == ANDROID_LOG_DEBUG && !g_loading) return;
    __android_log_write(priority, "mm-llama", text);
    if (level != GGML_LOG_LEVEL_ERROR && level != GGML_LOG_LEVEL_WARN) return;
    std::lock_guard<std::mutex> hold(g_log_lock);
    std::string line(text);
    while (!line.empty() && (line.back() == '\n' || line.back() == '\r')) line.pop_back();
    if (line.empty()) return;
    if (!g_last_problem.empty()) g_last_problem += " | ";
    g_last_problem += line;
    if (g_last_problem.size() > 600) g_last_problem.erase(0, g_last_problem.size() - 600);
}

std::string lastProblem() {
    std::lock_guard<std::mutex> hold(g_log_lock);
    return g_last_problem;
}

void clearProblem() {
    std::lock_guard<std::mutex> hold(g_log_lock);
    g_last_problem.clear();
}

struct Engine {
    llama_model* model = nullptr;
    llama_context* context = nullptr;
    const llama_vocab* vocab = nullptr;
    int32_t context_tokens = 0;
    std::unique_ptr<mmpager::ModelPager> pager;  // set when the model's experts are paged

    ~Engine() {
        if (context != nullptr) llama_free(context);
        if (model != nullptr) llama_model_free(model);
        if (pager != nullptr) {
            const mmpager::Stats s = pager->stats();
            __android_log_print(ANDROID_LOG_INFO, "mm-pager", "hits %llu misses %llu bypass %llu failed %llu read %llu MB",
                                static_cast<unsigned long long>(s.hits), static_cast<unsigned long long>(s.misses),
                                static_cast<unsigned long long>(s.bypass), static_cast<unsigned long long>(s.failed),
                                static_cast<unsigned long long>(s.bytes_read / 1000000));
        }
    }
};

// What the owner chose for mixture-of-experts models; the numbers match Kotlin's PagedExperts.
constexpr jint kPagedAuto = 0;
constexpr jint kPagedOn = 1;
constexpr uint64_t kMiB = 1024ull * 1024ull;
constexpr uint64_t kSystemFloor = 2048 * kMiB;   // left for Android and the other apps
constexpr uint64_t kSmallestPool = 256 * kMiB;

// The memory Android says can be had without swapping, or 0 when it cannot be read.
uint64_t availableMemory() {
    std::FILE* f = std::fopen("/proc/meminfo", "r");
    if (f == nullptr) return 0;
    char line[128];
    unsigned long long kib = 0;
    while (std::fgets(line, sizeof line, f) != nullptr) {
        if (std::sscanf(line, "MemAvailable: %llu kB", &kib) == 1) break;
    }
    std::fclose(f);
    return static_cast<uint64_t>(kib) * 1024;
}

void throwJava(JNIEnv* env, const char* className, const char* message) {
    jclass cls = env->FindClass(className);
    if (cls != nullptr) {
        env->ThrowNew(cls, message);
        env->DeleteLocalRef(cls);
    }
}

std::string copyString(JNIEnv* env, jstring value, const char* what) {
    if (value == nullptr) throw std::invalid_argument(std::string(what) + " must not be null.");
    const char* chars = env->GetStringUTFChars(value, nullptr);
    if (chars == nullptr) throw std::runtime_error(std::string("Could not read ") + what + ".");
    std::string result(chars);
    env->ReleaseStringUTFChars(value, chars);
    return result;
}

std::string copyBytes(JNIEnv* env, jbyteArray bytes) {
    if (bytes == nullptr) throw std::invalid_argument("A chat message field must not be null.");
    const jsize length = env->GetArrayLength(bytes);
    std::string result(static_cast<size_t>(length), '\0');
    if (length > 0) {
        env->GetByteArrayRegion(bytes, 0, length, reinterpret_cast<jbyte*>(&result[0]));
        if (env->ExceptionCheck()) throw std::runtime_error("Could not read a chat message.");
    }
    return result;
}

Engine* engineFrom(jlong handle) {
    if (handle == 0) throw std::invalid_argument("The model is not loaded.");
    return reinterpret_cast<Engine*>(handle);
}

void decodePrompt(llama_context* context, std::vector<llama_token>& tokens) {
    for (size_t offset = 0; offset < tokens.size(); offset += kBatchTokens) {
        const auto count = static_cast<int32_t>(
            std::min(static_cast<size_t>(kBatchTokens), tokens.size() - offset)
        );
        llama_batch batch = llama_batch_get_one(tokens.data() + offset, count);
        if (llama_decode(context, batch) != 0) {
            throw std::runtime_error("llama.cpp could not process the conversation.");
        }
    }
}

// Sends one piece of reply text to Kotlin. A false answer, or an exception in the callback, stops the reply.
bool sendPiece(JNIEnv* env, jobject callback, jmethodID onToken, const std::string& piece) {
    jbyteArray chunk = env->NewByteArray(static_cast<jsize>(piece.size()));
    if (chunk == nullptr) throw std::runtime_error("Could not allocate a reply chunk.");
    env->SetByteArrayRegion(
        chunk, 0, static_cast<jsize>(piece.size()), reinterpret_cast<const jbyte*>(piece.data())
    );
    const jboolean keepGoing = env->CallBooleanMethod(callback, onToken, chunk);
    env->DeleteLocalRef(chunk);
    return !env->ExceptionCheck() && keepGoing == JNI_TRUE;
}

}  // namespace

extern "C" JNIEXPORT jlong JNICALL
Java_com_modelmistress_engine_LlamaNative_nativeLoad(
    JNIEnv* env,
    jclass,
    jstring modelPath,
    jint contextTokens,
    jint threads,
    jint pagedExperts,
    jint expertBudgetMiB,
    jboolean repackExperts
) {
    try {
        const std::string path = copyString(env, modelPath, "The GGUF path");
        std::call_once(g_backend_init, [] {
            llama_log_set(onLlamaLog, nullptr);
            llama_backend_init();
        });
        clearProblem();
        LoadingScope loadingScope;

        auto modelParams = llama_model_default_params();
        modelParams.n_gpu_layers = 0;
        std::unique_ptr<Engine> engine(new Engine());

        // Mixture-of-experts files: llama.cpp's weight repacking copies every expert into memory, so it is off unless
        // asked for, and when the model does not fit, the experts are paged from the file.
        mmpager::ModelShape shape;
        try {
            shape = mmpager::inspect(path);
        } catch (const std::exception&) {
            // not a GGUF this can read: llama.cpp reports what is wrong with it
        }
        if (shape.moe && repackExperts != JNI_TRUE) modelParams.use_extra_bufts = false;
        const uint64_t available = availableMemory();
        const bool tooBig = available > 0 && shape.core_bytes + shape.expert_bytes + kSystemFloor > available;
        if (shape.pageable && (pagedExperts == kPagedOn || (pagedExperts == kPagedAuto && tooBig))) {
            mmpager::Options options;
            if (expertBudgetMiB > 0) {
                options.budget_bytes = static_cast<uint64_t>(expertBudgetMiB) * kMiB;
            } else {
                const uint64_t taken = shape.core_bytes + kSystemFloor;
                options.budget_bytes = std::max(kSmallestPool, available > taken ? available - taken : 0);
            }
            engine->pager = mmpager::ModelPager::attach(path, options);
        }
        if (engine->pager != nullptr) {
            modelParams.use_extra_bufts = false;   // the pager hands out unpacked weights
            __android_log_print(ANDROID_LOG_INFO, "mm-pager", "paging experts: core %llu MB, experts %llu MB, available %llu MB",
                                static_cast<unsigned long long>(shape.core_bytes / 1000000),
                                static_cast<unsigned long long>(shape.expert_bytes / 1000000),
                                static_cast<unsigned long long>(available / 1000000));
            setenv("LLAMA_NO_PREFETCH", "1", 1);
        } else {
            unsetenv("LLAMA_NO_PREFETCH");
        }
        engine->model = llama_model_load_from_file(path.c_str(), modelParams);
        unsetenv("LLAMA_NO_PREFETCH");
        if (engine->model == nullptr) {
            const std::string why = lastProblem();
            throw std::runtime_error(why.empty() ? std::string("llama.cpp could not load this GGUF file.")
                                                 : "llama.cpp could not load this GGUF file: " + why);
        }
        engine->vocab = llama_model_get_vocab(engine->model);

        int32_t wanted = contextTokens > 0 ? contextTokens : kDefaultContextTokens;
        const int32_t trained = llama_model_n_ctx_train(engine->model);
        if (trained > 0) wanted = std::min(wanted, trained);
        wanted = std::max(wanted, kMinContextTokens);

        auto contextParams = llama_context_default_params();
        contextParams.n_ctx = static_cast<uint32_t>(wanted);
        contextParams.n_batch = static_cast<uint32_t>(std::min(kBatchTokens, wanted));
        contextParams.n_ubatch = contextParams.n_batch;
        const int32_t workers = std::max(1, static_cast<int32_t>(threads));
        contextParams.n_threads = workers;
        contextParams.n_threads_batch = workers;
        engine->context = llama_init_from_model(engine->model, contextParams);
        if (engine->context == nullptr) throw std::runtime_error("llama.cpp could not allocate the context.");
        engine->context_tokens = wanted;
        return reinterpret_cast<jlong>(engine.release());
    } catch (const std::invalid_argument& error) {
        if (!env->ExceptionCheck()) throwJava(env, "java/lang/IllegalArgumentException", error.what());
    } catch (const std::exception& error) {
        if (!env->ExceptionCheck()) throwJava(env, "java/lang/IllegalStateException", error.what());
    }
    return 0;
}

extern "C" JNIEXPORT jint JNICALL
Java_com_modelmistress_engine_LlamaNative_nativeContextTokens(JNIEnv* env, jclass, jlong handle) {
    try {
        return engineFrom(handle)->context_tokens;
    } catch (const std::exception& error) {
        if (!env->ExceptionCheck()) throwJava(env, "java/lang/IllegalStateException", error.what());
    }
    return 0;
}

extern "C" JNIEXPORT void JNICALL
Java_com_modelmistress_engine_LlamaNative_nativeFree(JNIEnv*, jclass, jlong handle) {
    delete reinterpret_cast<Engine*>(handle);
}

// Returns { prompt tokens, generated tokens, finish reason } and streams each piece of text through callback.onToken.
extern "C" JNIEXPORT jintArray JNICALL
Java_com_modelmistress_engine_LlamaNative_nativeGenerate(
    JNIEnv* env,
    jclass,
    jlong handle,
    jobjectArray roles,
    jobjectArray contents,
    jint maxNewTokens,
    jfloat temperature,
    jfloat topP,
    jint topK,
    jlong seed,
    jobject callback
) {
    try {
        Engine* engine = engineFrom(handle);
        if (roles == nullptr || contents == nullptr || callback == nullptr) {
            throw std::invalid_argument("Messages and a token callback are required.");
        }
        const jsize count = env->GetArrayLength(roles);
        if (count < 1 || count > kMaxMessages || env->GetArrayLength(contents) != count) {
            throw std::invalid_argument("The chat message list is invalid.");
        }
        if (maxNewTokens < 1 || maxNewTokens > kMaxNewTokens) {
            throw std::invalid_argument("The reply token limit is invalid.");
        }

        std::vector<std::string> roleTexts;
        std::vector<std::string> contentTexts;
        roleTexts.reserve(static_cast<size_t>(count));
        contentTexts.reserve(static_cast<size_t>(count));
        for (jsize index = 0; index < count; ++index) {
            auto role = static_cast<jbyteArray>(env->GetObjectArrayElement(roles, index));
            auto content = static_cast<jbyteArray>(env->GetObjectArrayElement(contents, index));
            roleTexts.push_back(copyBytes(env, role));
            contentTexts.push_back(copyBytes(env, content));
            env->DeleteLocalRef(role);
            env->DeleteLocalRef(content);
            const std::string& roleText = roleTexts.back();
            if (roleText != "system" && roleText != "user" && roleText != "assistant") {
                throw std::invalid_argument("A chat message has an unsupported role.");
            }
        }
        std::vector<llama_chat_message> chat;
        chat.reserve(static_cast<size_t>(count));
        for (size_t index = 0; index < static_cast<size_t>(count); ++index) {
            chat.push_back({roleTexts[index].c_str(), contentTexts[index].c_str()});
        }

        const char* chatTemplate = llama_model_chat_template(engine->model, nullptr);
        if (chatTemplate == nullptr || *chatTemplate == '\0') chatTemplate = "chatml";
        const int32_t needed = llama_chat_apply_template(
            chatTemplate, chat.data(), chat.size(), true, nullptr, 0
        );
        if (needed <= 0) throw std::runtime_error("The chat template could not format the conversation.");
        std::vector<char> prompt(static_cast<size_t>(needed) + 1);
        const int32_t written = llama_chat_apply_template(
            chatTemplate, chat.data(), chat.size(), true, prompt.data(), static_cast<int32_t>(prompt.size())
        );
        if (written <= 0 || written > needed) {
            throw std::runtime_error("The chat template could not format the conversation.");
        }

        std::vector<llama_token> tokens(static_cast<size_t>(written) + 8);
        int32_t tokenCount = llama_tokenize(
            engine->vocab, prompt.data(), written, tokens.data(), static_cast<int32_t>(tokens.size()), true, true
        );
        if (tokenCount < 0) {
            tokens.resize(static_cast<size_t>(-tokenCount));
            tokenCount = llama_tokenize(
                engine->vocab, prompt.data(), written, tokens.data(), static_cast<int32_t>(tokens.size()), true, true
            );
        }
        if (tokenCount <= 0) throw std::runtime_error("The conversation could not be tokenized.");
        tokens.resize(static_cast<size_t>(tokenCount));
        if (tokenCount + maxNewTokens > engine->context_tokens) {
            throw std::invalid_argument(
                "The conversation and the reply need more than " + std::to_string(engine->context_tokens) +
                " tokens. Start a new chat or lower max_tokens."
            );
        }

        llama_memory_clear(llama_get_memory(engine->context), true);
        decodePrompt(engine->context, tokens);

        auto samplerParams = llama_sampler_chain_default_params();
        std::unique_ptr<llama_sampler, decltype(&llama_sampler_free)> sampler(
            llama_sampler_chain_init(samplerParams), llama_sampler_free
        );
        if (!sampler) throw std::runtime_error("llama.cpp could not start sampling.");
        if (temperature <= 0.0f) {
            llama_sampler_chain_add(sampler.get(), llama_sampler_init_greedy());
        } else {
            llama_sampler_chain_add(sampler.get(), llama_sampler_init_top_k(topK));
            llama_sampler_chain_add(sampler.get(), llama_sampler_init_top_p(topP, 1));
            llama_sampler_chain_add(sampler.get(), llama_sampler_init_temp(temperature));
            llama_sampler_chain_add(sampler.get(), llama_sampler_init_dist(static_cast<uint32_t>(seed)));
        }

        jclass callbackClass = env->GetObjectClass(callback);
        jmethodID onToken = callbackClass == nullptr
            ? nullptr
            : env->GetMethodID(callbackClass, "onToken", "([B)Z");
        if (callbackClass != nullptr) env->DeleteLocalRef(callbackClass);
        if (onToken == nullptr) throw std::runtime_error("The token callback has no onToken method.");

        jint generated = 0;
        jint reason = kReasonLength;
        std::vector<char> piece(256);
        std::vector<llama_token> single(1);
        while (generated < maxNewTokens) {
            const llama_token token = llama_sampler_sample(sampler.get(), engine->context, -1);
            if (llama_vocab_is_eog(engine->vocab, token)) {
                reason = kReasonStop;
                break;
            }
            llama_sampler_accept(sampler.get(), token);

            int32_t size = llama_token_to_piece(
                engine->vocab, token, piece.data(), static_cast<int32_t>(piece.size()), 0, false
            );
            if (size < 0) {
                piece.resize(static_cast<size_t>(-size));
                size = llama_token_to_piece(
                    engine->vocab, token, piece.data(), static_cast<int32_t>(piece.size()), 0, false
                );
            }
            if (size < 0) throw std::runtime_error("A generated token could not be turned into text.");
            ++generated;

            bool keepGoing = true;
            if (size > 0) {
                keepGoing = sendPiece(env, callback, onToken, std::string(piece.data(), static_cast<size_t>(size)));
            }
            if (env->ExceptionCheck()) return nullptr;
            if (!keepGoing) {
                reason = kReasonStop;
                break;
            }
            if (generated >= maxNewTokens) break;

            single[0] = token;
            llama_batch batch = llama_batch_get_one(single.data(), 1);
            if (llama_decode(engine->context, batch) != 0) {
                throw std::runtime_error("llama.cpp failed while writing the reply.");
            }
        }

        jintArray result = env->NewIntArray(3);
        if (result == nullptr) throw std::runtime_error("Could not return the reply statistics.");
        const jint values[3] = {static_cast<jint>(tokenCount), generated, reason};
        env->SetIntArrayRegion(result, 0, 3, values);
        return result;
    } catch (const std::invalid_argument& error) {
        if (!env->ExceptionCheck()) throwJava(env, "java/lang/IllegalArgumentException", error.what());
    } catch (const std::exception& error) {
        if (!env->ExceptionCheck()) throwJava(env, "java/lang/IllegalStateException", error.what());
    }
    return nullptr;
}
