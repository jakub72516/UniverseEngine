cmake_minimum_required(VERSION 3.20)
project(UniverseEngine LANGUAGES CXX)

set(CMAKE_CXX_STANDARD 20)
set(CMAKE_CXX_STANDARD_REQUIRED ON)
set(CMAKE_CXX_EXTENSIONS OFF)

if(MSVC)
  add_compile_options(/W4 /permissive- /EHsc /fp:precise)
  add_compile_definitions(_CRT_SECURE_NO_WARNINGS NOMINMAX)
else()
  add_compile_options(-Wall -Wextra -Wpedantic -fno-fast-math)
endif()

add_library(ue_engine STATIC
  src/engine.cpp
  src/sha256.cpp
)
target_include_directories(ue_engine PUBLIC ${CMAKE_CURRENT_SOURCE_DIR}/include)
if(MSVC)
  target_compile_options(ue_engine PRIVATE /O2)
else()
  target_compile_options(ue_engine PRIVATE -O3)
endif()
set_target_properties(ue_engine PROPERTIES OUTPUT_NAME ue_engine)

find_package(Threads REQUIRED)
target_link_libraries(ue_engine PUBLIC Threads::Threads)

if(UE_BUILD_TESTS)
  add_executable(ue_engine_tests tests/test_engine.cpp)
  target_link_libraries(ue_engine_tests PRIVATE ue_engine)
  if(MSVC)
    target_compile_options(ue_engine_tests PRIVATE /W4)
  endif()
  add_test(NAME engine_core COMMAND ue_engine_tests)
  enable_testing()
endif()

if(UE_BUILD_BENCH)
  add_executable(ue_engine_bench bench/bench_engine.cpp)
  target_link_libraries(ue_engine_bench PRIVATE ue_engine)
endif()
