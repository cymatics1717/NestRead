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
    # Enable the languages at the top level too when Qt is built: IDEs
    # (Qt Creator) treat the root project as a C/C++ project then, which gives
    # proper code-model and run-target handling. Rust-only configurations keep
    # LANGUAGES NONE so no C++ toolchain is needed.
    enable_language(C CXX)
    add_subdirectory(qt)
endif()

if(NESTREAD_BUILD_RUST)
    # GUI launchers (Qt Creator, desktop icons) often do not inherit the shell
    # PATH, so also look in rustup's default install location.
    find_program(NESTREAD_CARGO_EXE cargo
        HINTS "$ENV{HOME}/.cargo/bin" "$ENV{USERPROFILE}/.cargo/bin")
    if(NOT NESTREAD_CARGO_EXE)
        # Warn instead of failing configuration: with a hard error the whole
        # unified project (including the Qt target) becomes unbuildable in the
        # IDE, which is worse than building only Qt.
        message(WARNING
            "NESTREAD_BUILD_RUST=ON but `cargo` was not found in PATH. "
            "Install Rust via https://rustup.rs or pass -DNESTREAD_BUILD_RUST=OFF. "
            "Skipping the Rust target for this configuration.")
    else()
        # Cargo is incremental itself, so an ALWAYS custom target is cheap on
        # no-change rebuilds. The profile follows the CMake configuration
        # (Debug -> cargo's `dev`, anything else -> `release`).
        #
        # The profile flag must be a single, always non-empty argument: an
        # empty `$<$<CONFIG:Release>:--release>` is passed on as an empty
        # argument by CMake, and cargo rejects it with
        # `error: unexpected argument '' found`.
        add_custom_target(nestread_rust ALL
            COMMAND ${NESTREAD_CARGO_EXE} build
                    --manifest-path ${CMAKE_CURRENT_SOURCE_DIR}/rust/Cargo.toml
                    --profile=$<$<CONFIG:Debug>:dev>$<$<NOT:$<CONFIG:Debug>>:release>
            WORKING_DIRECTORY ${CMAKE_CURRENT_SOURCE_DIR}/rust
            COMMENT "Building Rust implementation (cargo)"
            VERBATIM)
    endif()
endif()
