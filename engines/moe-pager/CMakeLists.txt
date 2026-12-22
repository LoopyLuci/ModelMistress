cmake_minimum_required(VERSION 3.22)
project(moe_pager C CXX)

# The core: no ggml dependency.
add_library(moe_pager STATIC src/moe_pager.cpp)
target_include_directories(moe_pager PUBLIC include)
target_compile_features(moe_pager PUBLIC cxx_std_17)
set_target_properties(moe_pager PROPERTIES POSITION_INDEPENDENT_CODE ON)
find_package(Threads REQUIRED)
target_link_libraries(moe_pager PUBLIC Threads::Threads)

# The ggml glue, when built next to a llama.cpp that has engines/patches/mm-moe-pager.patch applied.
if(TARGET ggml)
    add_library(moe_pager_ggml STATIC ggml/moe_pager_ggml.cpp)
    target_include_directories(moe_pager_ggml PUBLIC ggml)
    target_link_libraries(moe_pager_ggml PUBLIC moe_pager ggml)
endif()

if(PROJECT_IS_TOP_LEVEL)
    enable_testing()
    add_executable(test_moe_pager tests/test_moe_pager.cpp)
    target_link_libraries(test_moe_pager PRIVATE moe_pager)
    add_test(NAME moe_pager COMMAND test_moe_pager)

    # -DMM_PAGER_LLAMA_DIR=... also builds the end-to-end check: paged output must equal plain mmap output bit for bit.
    if(MM_PAGER_LLAMA_DIR)
        set(BUILD_SHARED_LIBS OFF CACHE BOOL "" FORCE)
        foreach(part TESTS EXAMPLES TOOLS SERVER APP)
            set(LLAMA_BUILD_${part} OFF CACHE BOOL "" FORCE)
        endforeach()
        add_subdirectory("${MM_PAGER_LLAMA_DIR}" llama.cpp)
        add_library(moe_pager_ggml STATIC ggml/moe_pager_ggml.cpp)
        target_include_directories(moe_pager_ggml PUBLIC ggml)
        target_link_libraries(moe_pager_ggml PUBLIC moe_pager ggml)
        add_executable(equivalence tests/equivalence.cpp)
        target_link_libraries(equivalence PRIVATE moe_pager_ggml llama)
    endif()
endif()
