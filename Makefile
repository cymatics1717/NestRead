# Convenience wrappers around the two independent builds and the unified
# CMake build. Override variables on the command line, e.g.:
#   make qt QT_PREFIX=$HOME/Qt/6.12.1/gcc_64
#   make rust CARGO_FLAGS=--release

QT_PREFIX ?= $(HOME)/Qt/6.12.1/gcc_64
CARGO_FLAGS ?=
CMAKE_BUILD_TYPE ?= Release

.PHONY: all qt rust test clean

all: qt rust

# C++/Qt implementation, standalone CMake build (qt/).
qt:
	cmake -S qt -B build/qt -DCMAKE_BUILD_TYPE=$(CMAKE_BUILD_TYPE) \
		-DCMAKE_PREFIX_PATH=$(QT_PREFIX)
	cmake --build build/qt -j

# Rust implementation, standalone Cargo build (rust/).
rust:
	cargo build --manifest-path rust/Cargo.toml $(CARGO_FLAGS)

# Rust core tests.
test:
	cargo test --manifest-path rust/Cargo.toml -p nestread-core

clean:
	rm -rf build/qt build/unified rust/target
