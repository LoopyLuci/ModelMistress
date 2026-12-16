cmake_minimum_required(VERSION 3.22.1)
project(modelmistress_llama LANGUAGES C CXX)

# android/engine/src/main/cpp -> ModelMistress root -> engines/llama.cpp (the vendored llama.cpp this app builds).
set(LLAMA_SOURCE_DIR "${CMAKE_CURRENT_LIST_DIR}/../../../../../engines/llama.cpp")
if(NOT EXISTS "${LLAMA_SOURCE_DIR}/CMakeLists.txt")
    message(FATAL_ERROR "llama.cpp was not found at ${LLAMA_SOURCE_DIR}. Check out engines/llama.cpp first.")
endif()

# Debug builds (AGP's default) compile llama.cpp at -O0, which runs 5 to 10 times slower on a phone. The inference code is
# always built optimised; the Kotlin side can still be debugged.
set(CMAKE_BUILD_TYPE Release CACHE STRING "Build type" FORCE)

set(LLAMA_BUILD_IS_DEV OFF CACHE BOOL "" FORCE)
set(BUILD_SHARED_LIBS OFF CACHE BOOL "" FORCE)
# ModelMistress patch: read the Qwen4 pre-tokenizer name "qwen4" as the Qwen3.5 splitting rule (as Rigel does).
# Applied once; skipped when the tree already has it.
set(MM_QWEN4_PATCH "${CMAKE_CURRENT_LIST_DIR}/../../../../../engines/patches/mm-qwen4-pretok.patch")
execute_process(COMMAND git apply --check --reverse "${MM_QWEN4_PATCH}" WORKING_DIRECTORY "${LLAMA_SOURCE_DIR}" RESULT_VARIABLE MM_QWEN4_APPLIED OUTPUT_QUIET ERROR_QUIET)
if(NOT MM_QWEN4_APPLIED EQUAL 0)
    execute_process(COMMAND git apply --ignore-whitespace "${MM_QWEN4_PATCH}" WORKING_DIRECTORY "${LLAMA_SOURCE_DIR}" RESULT_VARIABLE MM_QWEN4_RC)
    if(NOT MM_QWEN4_RC EQUAL 0)
        message(WARNING "could not apply mm-qwen4-pretok.patch; qwen4 models will not load")
    endif()
endif()
# ModelMistress patch: lets engines/moe-pager supply mixture-of-experts weights. The pager needs it, so a failure is fatal.
set(MM_PAGER_PATCH "${CMAKE_CURRENT_LIST_DIR}/../../../../../engines/patches/mm-moe-pager.patch")
execute_process(COMMAND git apply --ignore-whitespace --check --reverse "${MM_PAGER_PATCH}" WORKING_DIRECTORY "${LLAMA_SOURCE_DIR}" RESULT_VARIABLE MM_PAGER_APPLIED OUTPUT_QUIET ERROR_QUIET)
if(NOT MM_PAGER_APPLIED EQUAL 0)
    execute_process(COMMAND git apply --ignore-whitespace "${MM_PAGER_PATCH}" WORKING_DIRECTORY "${LLAMA_SOURCE_DIR}" RESULT_VARIABLE MM_PAGER_RC)
    if(NOT MM_PAGER_RC EQUAL 0)
        message(FATAL_ERROR "could not apply mm-moe-pager.patch to llama.cpp")
    endif()
endif()
add_subdirectory("${LLAMA_SOURCE_DIR}" "${CMAKE_CURRENT_BINARY_DIR}/llama.cpp")
add_subdirectory("${CMAKE_CURRENT_LIST_DIR}/../../../../../engines/moe-pager" "${CMAKE_CURRENT_BINARY_DIR}/moe-pager")

add_library(modelmistress_llama SHARED llama_jni.cpp)
target_compile_features(modelmistress_llama PRIVATE cxx_std_17)
target_include_directories(modelmistress_llama PRIVATE "${LLAMA_SOURCE_DIR}/include")
target_link_libraries(modelmistress_llama PRIVATE moe_pager_ggml llama android log)
