# scripts/build/rust.mk - shared Cargo build rules for PG, SQLite, and MariaDB hosts.
# The build switches: empty is off, and any value is on.
SIFT_SWITCHES := SANITIZE SIFT_HARDEN SIFT_LTO SIFT_TESTING SIFT_TEST_HELPERS
$(foreach s,$(SIFT_SWITCHES),$(if $(filter 0 no off false,$($(s))),$(error $(s)=$($(s)) does not switch it off: set it to nothing ($(s)=))))
CARGO ?= cargo
SIFT_RUST_ROOT := $(or $(SIFT_SRCDIR),.)
SIFT_RUST_DIR ?= $(SIFT_RUST_ROOT)/rust

# Profile selection mirrors C build flavors (all profiles use panic = "unwind").
ifeq ($(SIFT_LTO),1)
  SIFT_CARGO_PROFILE := release
else ifeq ($(SIFT_HARDEN),1)
  SIFT_CARGO_PROFILE := sift-harden
else ifdef SIFT_TESTING
  SIFT_CARGO_PROFILE := sift-opt
else
  SIFT_CARGO_PROFILE := sift-bench
endif

# The crate that becomes the static library: the MariaDB plugin brings its own, which contains sift-ffi.
SIFT_RUST_CRATE ?= sift-ffi
SIFT_RUST_ARCHIVE ?= libsift_rs.a

# Feature flags mirror C preprocessor flags.
SIFT_CARGO_FEATURES := $(SIFT_RUST_HOST_FEATURE)
# The declarations of the PostgreSQL headers the library is built for (rust/crates/sift-pg-sys/bindings): one library for each major.
SIFT_PG_MAJOR ?= $(or $(PG_MAJOR),18)
ifeq ($(SIFT_RUST_HOST_FEATURE),host-pg)
  SIFT_CARGO_FEATURES += pg$(SIFT_PG_MAJOR) $(if $(VULKAN)$(SIFT_VULKAN),vulkan)
endif
ifdef SIFT_TESTING
  SIFT_CARGO_FEATURES += testing
endif
ifeq ($(SIFT_SB_SHIFT),3)
  SIFT_CARGO_FEATURES += sb-shift-3
endif
ifeq ($(SIMD),none)
  SIFT_CARGO_FEATURES += simd-none
endif

# Share one persistent CARGO_TARGET_DIR (CARGO_TARGET_DIR if set, else rust/target)
# across flavors, test/unit, test/fuzz, and tools so Cargo reuses compiled crates
# and incremental state instead of recompiling all 58 crates per temp OUT dir.
# SIFT_RS_PREBUILT: a libsift_rs.a of this flavor built elsewhere, linked as it is: cargo does not run.
SIFT_CARGO_TARGET := $(or $(CARGO_TARGET_DIR),$(SIFT_RUST_DIR)/target)

# SIFT_RUST_TSAN=1: the crates and the standard library with ThreadSanitizer, which otherwise sees none of the atomics, mutexes and condition variables of the Rust worker pool
ifeq ($(SIFT_RUST_TSAN),1)
  SIFT_RUST_TRIPLE := $(shell uname -m)-unknown-linux-gnu
  SIFT_RUST_SAN_FLAGS := -Zsanitizer=thread
  SIFT_RUST_SAN_ENV := RUSTC_BOOTSTRAP=1 CARGO_NET_OFFLINE=false
  SIFT_RUST_SAN_ARGS := -Zbuild-std=std,panic_unwind --target $(SIFT_RUST_TRIPLE)
else ifneq ($(SIFT_RUST_SAN_FLAGS),)
  SIFT_RUST_TRIPLE := $(shell uname -m)-unknown-linux-gnu
  SIFT_RUST_SAN_ARGS := --target $(SIFT_RUST_TRIPLE)
endif
SIFT_CARGO_OUT := $(SIFT_CARGO_TARGET)/$(if $(SIFT_RUST_TRIPLE),$(SIFT_RUST_TRIPLE)/)$(SIFT_CARGO_PROFILE)
SIFT_RS_LIB := $(or $(SIFT_RS_PREBUILT),$(SIFT_CARGO_OUT)/$(SIFT_RUST_ARCHIVE))
SIFT_RS_FLAGS_STAMP := $(SIFT_CARGO_TARGET)/.rs-flags-$(SIFT_CARGO_PROFILE)$(if $(SIFT_RUST_TRIPLE),-tsan)

# Lazy (=) so `make build-inputs` does not invoke $(CC) via SIFT_TARGET.
# The library of the tests names no checkout in its flags: cargo then reuses the crates another worktree compiled (scripts/build/seed.sh). Its debug info keeps the absolute path.
SIFT_RUSTFLAGS = $(if $(and $(SIFT_TESTING),$(filter sift-opt,$(SIFT_CARGO_PROFILE))),,--remap-path-prefix=$(abspath $(SIFT_RUST_ROOT))=. )$(if $(filter 1,$(SIFT_LTO)),--remap-path-prefix=crates=c --remap-path-prefix=$(abspath $(SIFT_RUST_ROOT))/rust/crates=c )-D warnings -C relocation-model=pic -C symbol-mangling-version=v0 -C llvm-args=-fp-contract=off$(if $(findstring x86_64,$(SIFT_TARGET)), -C target-cpu=x86-64,$(if $(SIFT_LINUX_ARM64), -C target-cpu=generic))$(if $(filter 0,$(SIFT_FAST_DEBUG)), -C debuginfo=2)$(if $(SIFT_RUST_SAN_FLAGS), $(SIFT_RUST_SAN_FLAGS))

# Link-time flags on Linux keep libsift_rs.a and libgcc_eh.a hidden and avoid DT_NEEDED: libgcc_s.so.
ifeq ($(shell uname -s),Linux)
  SIFT_RUSTFLAGS += $(if $(and $(filter host-pg,$(SIFT_RUST_HOST_FEATURE)),$(findstring x86_64,$(SIFT_TARGET))),-C llvm-args=-enable-tlsdesc)
  SIFT_RS_RUNTIME_FLAGS := -static-libgcc -Wl,--exclude-libs,libgcc.a -Wl,--exclude-libs,libgcc_eh.a
  SIFT_RS_LINK_FLAGS := $(SIFT_RS_RUNTIME_FLAGS) -Wl,--exclude-libs,$(notdir $(SIFT_RS_LIB))
else
  SIFT_RS_RUNTIME_FLAGS :=
  SIFT_RS_LINK_FLAGS :=
endif

ifeq ($(SIFT_RS_PREBUILT),)
SIFT_RS_SRCS := $(SIFT_RUST_DIR)/Cargo.toml $(SIFT_RUST_DIR)/Cargo.lock $(wildcard $(SIFT_RUST_ROOT)/postgres/pg_sys_layout.inc) \
                $(shell find $(SIFT_RUST_DIR)/crates -name '*.rs' -o -name Cargo.toml)

$(SIFT_RS_FLAGS_STAMP): FORCE
	@mkdir -p $(@D)
	@printf '%s\n%s\n%s\n%s\n' '$(strip $(SIFT_CARGO_FEATURES))' '$(SIFT_RUSTFLAGS) $(RUSTFLAGS)' '$(RUSTC_WORKSPACE_WRAPPER)' '$(RUSTC_SANCOV)' > $@.new
	@cmp -s $@.new $@ || mv $@.new $@
	@rm -f $@.new

$(SIFT_RS_LIB): $(SIFT_RS_SRCS) $(SIFT_RS_FLAGS_STAMP)
	@mkdir -p $(SIFT_CARGO_TARGET)
	CARGO_NET_OFFLINE=true \
	CARGO_TARGET_DIR=$(SIFT_CARGO_TARGET) \
	RUSTFLAGS="$(SIFT_RUSTFLAGS) $(RUSTFLAGS)" \
	SIFT_OUT=$(SIFT_OUT) \
	$(SIFT_RUST_SAN_ENV) \
	bash $(SIFT_RUST_ROOT)/scripts/build/rust.sh $(SIFT_RUST_ROOT) $@ \
	$(CARGO) build --manifest-path $(SIFT_RUST_DIR)/Cargo.toml \
		-p $(SIFT_RUST_CRATE) --lib --locked \
		--profile $(SIFT_CARGO_PROFILE) \
		--no-default-features \
		--features "$(strip $(SIFT_CARGO_FEATURES))" $(SIFT_RUST_SAN_ARGS)
endif
