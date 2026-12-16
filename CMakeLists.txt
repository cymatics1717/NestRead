# NestRead monorepo — unified build for both implementations:
#   qt/    C++/Qt 6 implementation (CMake, built via add_subdirectory)
#   rust/  Rust/Slint implementation (driven through Cargo)
#
# Independent builds (recommended for single-implementation work):
#   cmake -S qt   -B build/qt   ...   # Qt only
#   cargo build --manifest-path rust/Cargo.toml   # Rust only
#
# Unified build:
#   cmake -S . -B build -DNESTREAD_BUILD_QT=ON -DNESTREAD_BUILD_RUST=ON \
#         -DCMAKE_PREFIX_PATH=/path/to/Qt/6.12.1/gcc_64
#   cmake --build build -j
# Either side can be switched off:
#   -DNESTREAD_BUILD_QT=OFF    (no Qt installation required)
#   -DNESTREAD_BUILD_RUST=OFF  (no cargo required)

cmake_minimum_required(VERSION 3.16)
project(NestReadMonorepo LANGUAGES NONE)

option(NESTREAD_BUILD_QT "Build the C++/Qt implementation (qt/)" ON)
option(NESTREAD_BUILD_RUST "Build the Rust implementation (rust/) via Cargo" ON)

if(NESTREAD_BUILD_QT)
    add_subdirectory(qt)
endif()

if(NESTREAD_BUILD_RUST)
    find_program(NESTREAD_CARGO_EXE cargo)
    if(NOT NESTREAD_CARGO_EXE)
        message(FATAL_ERROR
            "NESTREAD_BUILD_RUST=ON but `cargo` was not found in PATH. "
            "Install Rust via https://rustup.rs or pass -DNESTREAD_BUILD_RUST=OFF.")
    endif()
    # Cargo is incremental itself, so an ALWAYS custom target is cheap on
    # no-change rebuilds. Debug/Release follows the CMake configuration.
    add_custom_target(nestread_rust ALL
        COMMAND ${NESTREAD_CARGO_EXE} build
                --manifest-path ${CMAKE_CURRENT_SOURCE_DIR}/rust/Cargo.toml
                $<$<CONFIG:Release>:--release>
        WORKING_DIRECTORY ${CMAKE_CURRENT_SOURCE_DIR}/rust
        COMMENT "Building Rust implementation (cargo)"
        VERBATIM)
endif()
