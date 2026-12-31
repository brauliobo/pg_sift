EXTENSION = pg_sift
MODULE_big = pg_sift
SIFT_MK := $(lastword $(MAKEFILE_LIST))
PG = postgres
SIFT_ROOT := .
include $(dir $(SIFT_MK))scripts/build/flags.mk
# Build inputs outside sql/ (single source for subset build contexts: scripts/run/replication.sh, .dockerignore, test/t/lib/upgrade.bash).
SIFT_BUILD_SCRIPTS := scripts/build/ccache-env.sh scripts/build/ccache.mk scripts/build/code-id.sh scripts/build/dev-targets.mk scripts/build/exports.sh scripts/build/flags.mk scripts/build/harden.mk scripts/build/id.sh scripts/build/magic.sh scripts/build/rust.sh scripts/build/rust-queue.sh scripts/build/rust.mk scripts/build/sha256.sh scripts/build/sql-parts.sh
SIFT_BUILD_INPUTS := Makefile pg_sift.control BUILD_ID META.json include postgres shaders rust sql/pg_sift--*.sql sql/[0-9]*/*.sql scripts/compat/upgrade-head.sql scripts/compat/upgrade-tail.sql $(SIFT_BUILD_SCRIPTS)
# SIFT_BUILD_DIR=DIR keeps the objects, their .d files and the generated headers (DIR/gen) of one build flavor under DIR, so that another flavor (SIFT_TESTING, SANITIZE,
# SIFT_HARDEN, the PostgreSQL major...) built in the same checkout never rebuilds or overwrites them; unset, everything stays beside the sources. make clean removes DIR/postgres and DIR/gen alone.
SIFT_OUT := $(if $(SIFT_BUILD_DIR),$(abspath $(SIFT_BUILD_DIR)))
SIFT_OBJ := $(if $(SIFT_OUT),$(SIFT_OUT)/)
OBJS = $(patsubst %.c,$(SIFT_OBJ)%.o,$(wildcard $(PG)/*.c $(PG)/*/*.c $(PG)/*/*/*.c))
# The update script of the release in progress is built from sql/<version>/NN-<context>.sql (scripts/build/sql-parts.sh): edit a part, never the generated file.
SIFT_UPDATE_SQL := $(sort $(shell $(dir $(SIFT_MK))scripts/build/sql-parts.sh targets))
DATA = $(sort $(wildcard sql/pg_sift--*.sql) $(SIFT_UPDATE_SQL))
PGFILEDESC = "pg_sift - Fast analytics for PostgreSQL: keep your queries, just add an index. Plus BM25 full-text search"

# New SQL tests are registered automatically; the test-only patterns below apply to them too.
REGRESS = $(patsubst test/sql/%.sql,%,$(sort $(wildcard test/sql/*.sql test/sql/*/*.sql test/sql/*/*/*.sql test/sql/*/*/*/*.sql)))
REGRESS_OPTS = --inputdir=test --outputdir=test
REGRESS_PREP = regress-results-dirs
.DEFAULT_GOAL := all
.PHONY: regress-results-dirs
regress-results-dirs: ; @mkdir -p $(sort $(addprefix test/results/,$(dir $(REGRESS))))

# Portable baseline: SIMD kernels opt in per function with target attributes.
# -ffp-contract=off keeps scalar and SIMD scores bit-identical.
# -MMD -MP records header dependencies (a .d beside each object) so a header edit rebuilds its users and a removed header does not stop the build.
# An object of SIFT_BUILD_DIR names itself in its .d with -MQ $@: ccache, on a miss, writes the path its CCACHE_BASEDIR makes relative, which is not the target make reads.
# SIFT_FAST_DEBUG=1 (default) builds with -g1 (line tables, enough for backtraces) instead of -g: smaller objects, a faster link; SIFT_FAST_DEBUG=0 restores -g.
SIFT_SRCDIR = $(patsubst %/,%,$(or $(srcdir),.))
PG_CPPFLAGS = $(addprefix -I$(SIFT_SRCDIR)/,$(SIFT_INCDIRS)) -I$(SIFT_SRCDIR) $(SIFT_FMV_CPPFLAGS)
SIFT_FAST_DEBUG ?= 1
include $(dir $(SIFT_MK))scripts/build/ccache.mk
SIFT_TLS_CFLAGS := $(if $(and $(filter Linux,$(shell uname -s)),$(filter x86_64,$(shell uname -m))),$(if $(shell printf 'extern _Thread_local void *x; void *f(void){return x;}\n' | $(CC) -x c -fPIC -mtls-dialect=gnu2 -c -o /dev/null - 2>/dev/null && echo ok),-mtls-dialect=gnu2))
PG_CFLAGS = -O2 $(if $(filter-out 0,$(SIFT_FAST_DEBUG)),-g1,-g) $(SIFT_PREFIX_MAP) -ffp-contract=off -MMD -MP -Wno-declaration-after-statement -Werror -pthread $(SIFT_BASE_ISA) $(SIFT_TLS_CFLAGS) $(if $(shell $(CC) -dM -E -x c /dev/null 2>/dev/null | grep -w __clang__),,-Wjump-misses-init)
SHLIB_LINK += -pthread
# PGXS inherits -flto=auto from some distributions' pg_config. Off by default; SIFT_LTO=1 enables it with SIFT_LTO_JOBS (default auto on GCC, thin on Clang; set SIFT_LTO_JOBS=4 on memory-constrained runners). Switching it needs `make clean`.
SIFT_LTO_JOBS ?= auto
ifndef SIFT_LTO
PG_CFLAGS += -fno-lto
SHLIB_LINK += -fno-lto
endif
# VULKAN=1 (or SIFT_VULKAN=1) compiles the opt-in Vulkan compute backend (docs/GPU.md): libvulkan is opened with dlopen at first use, so there is no
# link-time dependency beyond -ldl, and the Vulkan declarations and the SPIR-V are checked in (no SDK, no shader compiler). Off by default.
# Switching it needs `make clean`.
ifneq ($(or $(VULKAN),$(SIFT_VULKAN)),)
PG_CPPFLAGS += -DSIFT_VULKAN
SHLIB_LINK += -ldl
endif
EXTRA_CLEAN = $(if $(SIFT_OUT),$(SIFT_OUT)/$(PG) $(SIFT_OUT)/gen $(SIFT_OUT)/cargo .build-dir,$(SIFT_UPDATE_SQL) .sql-parts.stamp postgres/*.d postgres/*/*.d postgres/*/*/*.d postgres/rust-exports.rsp postgres/rust-exports.rsp.symbols .build-flavor test/results test/regression.diffs test/regression.out rust/target)
ifdef SANITIZE
# no fake stack frames (detect_stack_use_after_return) under gcc, which lays out an ASan frame for a base 32 bytes off the 64-byte boundary these frames
# have: an aligned AVX-512 access to a local then faults (gcc PR110027, seen in 13 to 15; test/common/rules.mk does the same for the harnesses)
PG_CFLAGS += -fsanitize=address,undefined -fno-omit-frame-pointer $(if $(shell $(CC) -dM -E -x c /dev/null 2>/dev/null | grep -w __clang__),,--param=asan-use-after-return=0)
SHLIB_LINK += -fsanitize=address,undefined
endif

# SIFT_TESTING=1 compiles the sift._test_* functions and installs the
# test-only pg_sift_test extension; regress tests using it are skipped otherwise.
# Switching it needs `make clean`.
-include $(dir $(SIFT_MK))scripts/build/testing-regress.mk
ifdef SIFT_SB_SHIFT
ifndef SIFT_TESTING
$(error SIFT_SB_SHIFT changes the on-disk geometry: for SIFT_TESTING=1 test flavours only)
endif
PG_CPPFLAGS += -DSIFT_SB_SHIFT=$(SIFT_SB_SHIFT)
endif
ifdef SIFT_TESTING
EXTENSION += pg_sift_test
DATA += sql/pg_sift_test--1.0.sql sql/pg_sift_test--1.0--1.1.sql
PG_CPPFLAGS += -DSIFT_TESTING
else
REGRESS := $(filter-out $(TESTING_REGRESS),$(REGRESS))
endif
# The SQL helpers of the regression tests (sql/pg_sift_helpers--1.0.sql, SQL only): the test build installs them, and so does scripts/release/library.sh, which runs the
# same tests on the release library (SIFT_TEST_HELPERS=1). A normal make install does not.
ifneq ($(or $(SIFT_TESTING),$(SIFT_TEST_HELPERS)),)
EXTENSION += pg_sift_helpers
DATA += sql/pg_sift_helpers--1.0.sql
endif

# No LLVM bitcode: avoids a clang dependency and -march=native bitcode.
override with_llvm := no

PG_CONFIG ?= pg_config
ifeq ($(filter build-inputs,$(MAKECMDGOALS)),)
PGXS := $(shell $(PG_CONFIG) --pgxs 2>/dev/null)
PG_MAJOR := $(shell $(PG_CONFIG) --version 2>/dev/null | sed -n 's/^PostgreSQL \([0-9][0-9]*\).*/\1/p')
ifeq ($(PG_MAJOR),)
$(error cannot run '$(PG_CONFIG)': install the PostgreSQL server development files or set PG_CONFIG=/path/to/pg_config)
endif
PG_MIN_MAJOR = 17
ifeq ($(shell test $(PG_MAJOR) -ge $(PG_MIN_MAJOR) && echo ok),)
$(error pg_sift needs PostgreSQL $(PG_MIN_MAJOR) or newer, but '$(PG_CONFIG)' is PostgreSQL $(PG_MAJOR))
endif
endif

# SIFT_HARDEN=pkg|init|1: opt-in compiler hardening (scripts/build/harden.mk, docs/SAFETY.md)
include $(dir $(SIFT_MK))scripts/build/harden.mk
SIFT_RUST_HOST_FEATURE := host-pg
# SIFT_RS_LIB=FILE in the environment links that archive instead of running cargo; only this host reads it: the harnesses build other feature sets.
SIFT_RS_PREBUILT := $(SIFT_RS_LIB)
include $(dir $(SIFT_MK))scripts/build/rust.mk

# make check only runs scripts/ci.sh, which builds and installs on its own; PGXS would
# claim "check" is unsupported, so it is not included for these goals (SIFT_DEV_GOALS). pg-assert and pg-valgrind build the PostgreSQL of the `assert`
# and `valgrind` CI lanes once into a cache outside the repo (scripts/build/pg-assert.sh; PG_ASSERT_MAJOR=17 for the 17 branch).
SIFT_DEV_GOALS := build-inputs check lint dev-check check-scaling-ops f2-perf-gate pg-assert pg-valgrind analyze memsafe-gate
ifeq ($(filter $(SIFT_DEV_GOALS),$(MAKECMDGOALS)),)
include $(PGXS)
# The entry points PostgreSQL looks up by name are kept and exported, every other Rust symbol is hidden (scripts/build/exports.sh)
SIFT_RS_EXPORTS := $(SIFT_OBJ)$(PG)/rust-exports.rsp
$(SIFT_RS_EXPORTS): $(SIFT_RS_LIB) $(dir $(SIFT_MK))scripts/build/exports.sh
	@mkdir -p $(@D)
	$(dir $(SIFT_MK))scripts/build/exports.sh $(SIFT_RS_LIB) $@ $(SIFT_PG_MAJOR)
$(shlib): $(SIFT_RS_LIB) $(SIFT_RS_EXPORTS)
SHLIB_LINK += $(SIFT_RS_LIB) $(SIFT_RS_RUNTIME_FLAGS) @$(SIFT_RS_EXPORTS)
# Treat PostgreSQL's own headers as system headers so strict warnings on our code (-Wundef in SIFT_HARDEN, Clang's -Wignored-attributes on gnu_printf) do not fail on PG's c.h/port.h.
override CPPFLAGS := $(patsubst -I$(includedir_server),-isystem $(includedir_server),$(patsubst -I$(includedir_internal),-isystem $(includedir_internal),$(CPPFLAGS)))
# SIFT_LLD=auto (default): link with mold or ld.lld on Linux when the compiler can use it (including Clang ThinLTO, excluding GCC LTO); SIFT_LLD=0 keeps the system linker.
SIFT_LLD ?= auto
# SIFT_LTO=1 on Linux: prefer clang + ld.lld when CC was not explicitly overridden so
# release LTO builds get both C ThinLTO and --icf=safe folding across libsift_rs.a.
ifdef SIFT_LTO
ifeq ($(filter Linux,$(shell uname -s)),Linux)
ifneq ($(filter-out 0,$(SIFT_LLD)),)
ifeq ($(filter command line environment,$(origin CC)),)
ifneq ($(and $(shell command -v clang 2>/dev/null),$(shell command -v ld.lld 2>/dev/null),$(shell echo 'int f(void) { return 0; }' | clang -shared -fPIC -flto=thin -fuse-ld=lld -Wl,--icf=safe -Wl,--gc-sections -x c - -o /dev/null 2>/dev/null && echo ok)),)
CC := clang
endif
endif
endif
endif
endif
SIFT_CC_IS_CLANG := $(shell $(CC) -dM -E -x c /dev/null 2>/dev/null | grep -w __clang__)
ifneq ($(SIFT_CC_IS_CLANG),)
override CFLAGS := $(filter-out -Wcast-function-type -Wshadow=compatible-local -Wno-stringop-truncation -Wno-format-truncation -Wjump-misses-init -fexcess-precision=standard -flto=% -ffat-lto-objects,$(CFLAGS))
override CFLAGS := $(patsubst -Wimplicit-fallthrough=%,-Wimplicit-fallthrough,$(CFLAGS))
override LDFLAGS := $(filter-out -flto=%,$(LDFLAGS))
override CFLAGS += -Wno-ignored-attributes
endif

# The general-purpose layers of the column codec (src/col/compress.c): LZ4 and zstd, each linked; a header or library that is not found stops the build. They are probed with the compiler
# PGXS names (CC is not known before it is included), and their flag goes to CPPFLAGS, which PGXS has built from PG_CPPFLAGS by now.
# SIFT_NO_LZ4=1 / SIFT_NO_ZSTD=1 build without one: chunks never use it, and one written elsewhere that does fails to open with a clear error.
# pg_config's flags carry the include and library directories of a package manager (Homebrew keeps lz4 and zstd out of the compiler's default paths)
colz_flags := $(shell $(PG_CONFIG) --cppflags --ldflags)
define colz_probe
$(if $(SIFT_NO_$(1)),,$(if $(shell echo 'int main(void) { return 0; }' | $(CC) $(colz_flags) -include $(2).h -x c - -l$(2) -o /dev/null 2>/dev/null && echo ok),$(eval override CPPFLAGS += -DSIFT_HAVE_$(1))$(eval SHLIB_LINK += -l$(2)),$(error pg_sift: $(2) not found (install lib$(2) headers, or build with SIFT_NO_$(1)=1))))
endef
$(call colz_probe,LZ4,lz4)
$(call colz_probe,ZSTD,zstd)

SIFT_FAST_LD_OK := $(and $(filter Linux,$(shell uname -s)),$(filter-out 0,$(SIFT_LLD)),$(or $(if $(SIFT_LTO),,x),$(SIFT_CC_IS_CLANG)))
SIFT_LD_PROBE := $(if $(and $(SIFT_LTO),$(SIFT_CC_IS_CLANG)),-flto=thin)
SIFT_FAST_LD := $(if $(SIFT_FAST_LD_OK),$(if $(and $(shell command -v mold 2>/dev/null || command -v ld.mold 2>/dev/null),$(shell echo 'int main(void) { return 0; }' | $(CC) $(SIFT_LD_PROBE) -fuse-ld=mold -x c - -o /dev/null 2>/dev/null && echo ok)),mold,$(if $(and $(shell command -v ld.lld 2>/dev/null),$(shell echo 'int main(void) { return 0; }' | $(CC) $(SIFT_LD_PROBE) -fuse-ld=lld -x c - -o /dev/null 2>/dev/null && echo ok)),lld)))
SIFT_LD_SHRINK :=
ifneq ($(SIFT_FAST_LD),)
ifneq ($(shell echo 'int f(void) { return 0; }' | $(CC) -shared -fPIC $(SIFT_LD_PROBE) -fuse-ld=$(SIFT_FAST_LD) -Wl,--icf=safe -Wl,--gc-sections -x c - -o /dev/null 2>/dev/null && echo ok),)
SIFT_LD_SHRINK := -Wl,--icf=safe -Wl,--gc-sections
endif
else ifeq ($(shell uname -s),Linux)
ifneq ($(shell echo 'int f(void) { return 0; }' | $(CC) -shared -fPIC -Wl,--gc-sections -x c - -o /dev/null 2>/dev/null && echo ok),)
SIFT_LD_SHRINK := -Wl,--gc-sections
endif
endif
SHLIB_LINK += $(if $(SIFT_FAST_LD),-fuse-ld=$(SIFT_FAST_LD)) $(SIFT_LD_SHRINK)
# LTO flags (CC is known here): GCC uses -flto=$(SIFT_LTO_JOBS) with GNU ld's plugin; Clang defaults to ThinLTO (-flto=thin).
ifdef SIFT_LTO
ifeq ($(SIFT_CC_IS_CLANG),)
override CFLAGS += -flto=$(SIFT_LTO_JOBS)
SHLIB_LINK += -flto=$(SIFT_LTO_JOBS)
# GCC LTO needs GNU ld's LTO plugin; an inherited -fuse-ld=lld/mold (e.g. from PG_LDFLAGS/LDFLAGS) silently links a broken library.
override LDFLAGS := $(filter-out -fuse-ld=lld -fuse-ld=lld.% -fuse-ld=mold,$(LDFLAGS))
override SHLIB_LINK := $(filter-out -fuse-ld=lld -fuse-ld=lld.% -fuse-ld=mold,$(SHLIB_LINK))
else
SIFT_CLANG_LTO := $(if $(filter full,$(SIFT_LTO_JOBS)),-flto=full,-flto=thin)
override CFLAGS += $(SIFT_CLANG_LTO)
SHLIB_LINK += $(SIFT_CLANG_LTO)
ifeq ($(SIFT_CLANG_LTO),-flto=thin)
ifeq ($(SIFT_FAST_LD),lld)
ifeq ($(filter auto thin,$(SIFT_LTO_JOBS)),)
SHLIB_LINK += -Wl,--thinlto-jobs=$(SIFT_LTO_JOBS)
endif
endif
endif
endif
endif
override CC := $(SIFT_CCACHE_CC)$(CC)

ifneq ($(SIFT_OUT),)
$(OBJS): $(SIFT_OUT)/%.o: %.c
	@mkdir -p $(@D)
	$(COMPILE.c) -MQ $@ $(OUTPUT_OPTION) $<
# pg_sift$(DLSUFFIX) stays beside the sources, where PGXS links and installs it: it is relinked (from the objects of SIFT_BUILD_DIR, nothing is compiled) whenever another build directory linked it last
.build-dir: FORCE
	@[ "$$(cat $@ 2>/dev/null)" = '$(SIFT_OUT)' ] || echo '$(SIFT_OUT)' >$@
$(shlib): .build-dir
endif
endif

.PHONY: update-sql
# one recipe builds every generated script: a rule with several targets would run it once for each of them under make -jN (a grouped target needs GNU make 4.3)
# the parts directories are prerequisites too: a part removed changes only the mtime of its directory
.sql-parts.stamp: $(wildcard sql/[0-9]*/ sql/[0-9]*/*.sql) scripts/build/sql-parts.sh
	scripts/build/sql-parts.sh build
	@touch $@
$(SIFT_UPDATE_SQL): .sql-parts.stamp
update-sql: $(SIFT_UPDATE_SQL)
all: update-sql
# a linker that cannot read the objects still exits 0: the build fails here, not the server's LOAD with "missing magic block"
.PHONY: magic
magic: $(shlib)
	@$(dir $(SIFT_MK))scripts/build/magic.sh $(shlib)
all: magic

-include $(wildcard $(OBJS:.o=.d))

# The module version the library reports (scripts/build/id.sh); build_id.h is rewritten only when the id changes, so that handler.o is rebuilt then and no other file.
SIFT_BUILD_ID ?= $(shell $(SIFT_SRCDIR)/scripts/build/id.sh $(SIFT_SRCDIR))
SIFT_GEN := $(if $(SIFT_OUT),$(SIFT_OUT)/gen,include)
$(SIFT_GEN)/core/build_id.h: FORCE
	@mkdir -p $(@D); echo '#define SIFT_BUILD_ID "$(SIFT_BUILD_ID)"' >$@.new; cmp -s $@.new $@ || mv $@.new $@; rm -f $@.new
$(SIFT_OBJ)$(PG)/rt/hooks.o: $(SIFT_GEN)/core/build_id.h $(SIFT_GEN)/core/code_id.h
$(SIFT_OBJ)$(PG)/%.o: override CFLAGS += -Wno-missing-prototypes
# The identity of the sources and of the options that change them (scripts/build/code-id.sh): the shared tables of a server are told apart by it (postgres/rt/hooks.c); rewritten only when it changes, so that only rt/hooks.o is rebuilt then.
SIFT_CODE_ID = $(shell $(SIFT_SRCDIR)/scripts/build/code-id.sh $(SIFT_SRCDIR) '$(filter -DSIFT_%,$(CPPFLAGS))')
$(SIFT_GEN)/core/code_id.h: FORCE
	@mkdir -p $(@D); echo '#define SIFT_CODE_ID "$(SIFT_CODE_ID)"' >$@.new; cmp -s $@.new $@ || mv $@.new $@; rm -f $@.new
$(SIFT_OBJ)$(PG)/rt/guard.o: override CFLAGS += -fexceptions
# the file that includes them looks in the build directory first: a header another build left in include/core is never read
ifneq ($(SIFT_OUT),)
$(SIFT_OBJ)$(PG)/rt/hooks.o: override CPPFLAGS := -I$(SIFT_GEN) $(CPPFLAGS)
endif
.PHONY: FORCE
FORCE:

.PHONY: build-inputs
build-inputs:
	@printf '%s\n' $(foreach f,$(SIFT_BUILD_INPUTS),'$(f)')

# the suites beyond installcheck and the other developer targets (scripts/build/dev-targets.mk)
include $(dir $(SIFT_MK))scripts/build/dev-targets.mk
