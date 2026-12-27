# The Make variables and rules every standalone C harness shares (test/unit, test/fuzz, test/scaling and tools/*): the compiler, the PostgreSQL headers
# and libraries of PG_CONFIG, the code generation flags of src/areas.mk, the sanitizer modes and the rule that builds a stand-in of this directory.
# PG_CONFIG=/path/to/pg_config builds against that PostgreSQL (its bin directory comes first on PATH, where src/areas.mk looks)
# CCACHE= compiles without ccache (default: ccache when it is on PATH, in front of the compiles to an object)
# The includer may set SRC (default: the src/ of this tree) before including it.
COMMON := $(patsubst %/,%,$(dir $(lastword $(MAKEFILE_LIST))))
ROOT := $(COMMON)/../..
SRC ?= $(ROOT)/src
PG_CONFIG ?= pg_config
export PATH := $(if $(findstring /,$(PG_CONFIG)),$(dir $(PG_CONFIG)):)$(PATH)
include $(SRC)/areas.mk

# The sources that write and read a Format 2 granule, which test/unit (mk/granule.mk) and the f2granule target of test/fuzz link
GRANULE_WRITE = host_pg/col_granule.c host_pg/col_granule_ext.c host_pg/col_granule_core.c host_pg/f2_storage_leaf_pg.c host_pg/f2_storage_pg.c host_pg/f1_pg_segments.c host_pg/primitives.c \
 col/granule/enc.c col/granule/enc_alp.c col/granule/enc_frame.c col/granule/put.c col/granule/enc_str.c col/granule/promo.c col/granule/promo_prefix.c col/granule/tid.c
GRANULE_READ = host_pg/col_granule.c host_pg/col_granule_ext.c host_pg/col_granule_core.c host_pg/f2_storage_leaf_pg.c host_pg/f2_storage_pg.c col/f2/agg/f2e_pg_hooks.c \
 col/granule/granule.c col/granule/dec.c col/granule/dec_alprd.c col/granule/dec_alp.c col/granule/dec_fsst.c col/granule/dec_a.c col/granule/codes.c col/granule/point_decode.c \
 col/granule/vec.c col/f2/view.c col/granule/cfilt/str_simd.c col/granule/cfilt/simd.c col/granule/cfilt/simd_x86.c col/granule/cfilt/simd_neon.c

# Format 2 scope-cube core sources shared by test/unit (mk/f2.mk) and the f2granule target of test/fuzz
F2_CUBE_READ   = host_pg/f2_cube_pg_leaf.c host_pg/primitives.c

# Format 2 pre-aggregate SoA sources shared by test/unit (mk/f2.mk) and the f2granule target of test/fuzz
PREAGG_SOA     =

CC ?= gcc
CCACHE ?= $(shell command -v ccache)
SIFT_PREFIX_MAP := -ffile-prefix-map=$(abspath $(ROOT))=.
ifneq ($(CCACHE),)
ifeq ($(CCACHE_DIR),)
$(foreach kv,$(shell SIFT_CCACHE_ENV_SH="$(ROOT)/scripts/build/ccache-env.sh"; [ -r "$$SIFT_CCACHE_ENV_SH" ] && bash "$$SIFT_CCACHE_ENV_SH" --make-env),$(eval export $(kv)))
endif
export CCACHE_BASEDIR ?= $(abspath $(ROOT))
export CCACHE_NOHASHDIR ?= 1
export CCACHE_SLOPPINESS ?= time_macros,include_file_mtime,file_stat_matches
endif
PGINC := $(shell $(PG_CONFIG) --includedir-server)
PGCPPFLAGS := $(shell $(PG_CONFIG) --cppflags)
PGLIB := -L$(shell $(PG_CONFIG) --pkglibdir) -L$(shell $(PG_CONFIG) --libdir)
PGLIBS := $(PGLIB) -lpgport -lpgcommon $(SIFT_PGLIBS)
FLOCK = $(if $(shell command -v flock),flock /tmp/sift-perf.lock)
SIFT_TEST_INC := -I$(ROOT)
GC_CFLAGS := -ffunction-sections -fdata-sections
ifeq ($(shell uname -s),Darwin)
GC_LDFLAGS := -Wl,-dead_strip
else
GC_LDFLAGS := -Wl,--gc-sections
endif

# $(call san_uar,CC): no fake stack frames (detect_stack_use_after_return) under gcc, which lays out an ASan frame for a base 32 bytes off the 64-byte
# boundary these frames have: an aligned AVX-512 access to a local then faults (gcc PR110027, seen in 13 to 15)
san_uar = $(if $(shell $(1) -dM -E -x c /dev/null 2>/dev/null | grep -w __clang__),,--param=asan-use-after-return=0)
SAN_ASAN := -fsanitize=address,undefined -fno-sanitize-recover=undefined -fno-omit-frame-pointer $(call san_uar,$(CC))
OPT_plain = -O2
OPT_asan = -O1 $(SAN_ASAN)
OPT_tsan = -O1 -fsanitize=thread -I$(COMMON)/tsan -include $(COMMON)/tsan_atomics.h
ENV_plain =
ENV_asan = ASAN_OPTIONS=detect_leaks=1:strict_string_checks=1:detect_odr_violation=0 UBSAN_OPTIONS=print_stacktrace=1
ENV_tsan = TSAN_OPTIONS=halt_on_error=1:exitcode=66

# $(call common_obj,DIR,NAME): the rule that builds DIR/NAME.o from test/common/NAME.c with the includer's CFLAGS and CFLAGS_NAME
define common_obj
$(1)/$(2).o: $(COMMON)/$(2).c $(wildcard $(COMMON)/*.h) $(COMMON)/trapped.def
	@mkdir -p $$(@D)
	$$(CCACHE) $$(CC) $$(CFLAGS) $$(CFLAGS_$(2)) -c -o $$@ $$<
endef

.DEFAULT_GOAL := all
FORCE:
.PHONY: FORCE

# $(call sift_rs_harness,DIR[,pg|host-pg]): wire scripts/build/rust.mk with CARGO_TARGET_DIR under DIR/cargo
# and compile DIR/rs_shim.o (plus DIR/rs_shim_pg.o and rs_shim_bm25.o in host-pg mode) providing the sift_host_* callbacks for standalone C harnesses.
# Pass `pg` for MemoryContextAlloc/pfree (host-embed), or `host-pg` for the full PostgreSQL unit harness (host-pg + testing).
define sift_rs_harness
SIFT_SRCDIR := $(abspath $(ROOT))
SIFT_OUT := $(abspath $(1))
SIFT_RUST_HOST_FEATURE := $(if $(filter host-pg,$(2)),host-pg,host-embed)
SIFT_TEST_INC += $(if $(filter host-pg,$(2)),-DSIFT_RS_SHIM_HOST_PG)
include $(ROOT)/scripts/build/rust.mk
SIFT_RS_SHIM := $(1)/rs_shim.o $(if $(filter host-pg,$(2)),$(1)/rs_shim_pg.o $(1)/rs_shim_bm25.o $(1)/core_util_pg.o)
SIFT_RS_SHIM_CFLAGS := -std=gnu17 $$(or $$(OPT_$$(MODE)),-O2) -g -fPIC $$(GC_CFLAGS) -D_GNU_SOURCE $$(SIFT_PREFIX_MAP) -Wall -Werror $$(SIFT_INC) $(if $(filter host-pg,$(2)),-DSIFT_RS_SHIM_PG -DSIFT_TESTING -DSIFT_HAVE_LZ4 -DSIFT_HAVE_ZSTD $$(SIFT_TEST_INC) -I$$(PGINC) $$(SIFT_PGCPP),$(if $(filter pg,$(2)),-DSIFT_RS_SHIM_PG))
$(1)/rs_shim.o: $(COMMON)/rs_shim.c $(if $(filter host-pg,$(2)),$(COMMON)/rs_shim.h) $(SRC)/core/sift_rs_ffi.h $(if $(filter host-pg,$(2)),$(SRC)/host_pg/ffi_pg.h $(COMMON)/pgshim.h)
	@mkdir -p $$(@D)
	$$(CCACHE) $$(CC) $$(SIFT_RS_SHIM_CFLAGS) -c -o $$@ $$<
$(1)/rs_shim_pg.o: $(COMMON)/rs_shim_pg.c $(COMMON)/rs_shim.h $(SRC)/core/sift_rs_ffi.h $(SRC)/host_pg/ffi_pg.h $(COMMON)/pgshim.h
	@mkdir -p $$(@D)
	$$(CCACHE) $$(CC) $$(SIFT_RS_SHIM_CFLAGS) -c -o $$@ $$<
$(1)/rs_shim_bm25.o: $(COMMON)/rs_shim_bm25.c $(COMMON)/rs_shim.h $(SRC)/core/sift_rs_ffi.h $(COMMON)/pgshim.h
	@mkdir -p $$(@D)
	$$(CCACHE) $$(CC) $$(SIFT_RS_SHIM_CFLAGS) -c -o $$@ $$<
$(1)/core_util_pg.o: $(SRC)/host_pg/core_util_pg.c $(COMMON)/rs_shim.h $(SRC)/core/sift_rs_ffi.h $(SRC)/core/par/portable.h $(SRC)/core/spool.h $(COMMON)/pgshim.h
	@mkdir -p $$(@D)
	$$(CCACHE) $$(CC) $$(SIFT_RS_SHIM_CFLAGS) -c -o $$@ $$<
endef

# $(call sift_host_pg_archive,DIR,OBJ_PREFIX): archive the PostgreSQL host sources (excluding ffi_pg.c and core_util_pg.c) into DIR/libhost_pg.a,
# weakening defined globals so explicit LIB_* objects, test doubles, and rs_shim_pg weak shims keep priority while undefined PG symbols stay strong.
define sift_host_pg_archive
HOST_PG_DIRS := $$(addprefix $$(SRC)/,host_pg agg/pg core/pg col/f1/test)
HOST_PG_SRCS := $$(filter-out $$(SRC)/host_pg/ffi_pg.c $$(SRC)/host_pg/core_util_pg.c,\
                  $$(sort $$(shell find $$(HOST_PG_DIRS) -name '*.c')))
HOST_PG_OBJS := $$(patsubst $$(SRC)/%.c,$(2)/%.o,$$(HOST_PG_SRCS))
HOST_PG_LIB  := $(1)/libhost_pg.a

$$(filter-out $(2)/host_pg/%,$$(HOST_PG_OBJS)): private CFLAGS += -DSIFT_TESTING

$$(HOST_PG_LIB): $$(HOST_PG_OBJS)
	@mkdir -p $$(@D)/weak_host_pg
	@if command -v objcopy >/dev/null 2>&1; then \
		set --; \
		for o in $$(HOST_PG_OBJS); do \
			b=$$$$(printf %s "$$$${o#$(2)/}" | tr / @); \
			nm --defined-only -g --format=posix "$$$$o" | awk '{print $$$$1}' > "$$(@D)/weak_host_pg/$$$$b.syms"; \
			if [ -s "$$(@D)/weak_host_pg/$$$$b.syms" ]; then \
				objcopy --weaken-symbols="$$(@D)/weak_host_pg/$$$$b.syms" "$$$$o" "$$(@D)/weak_host_pg/$$$$b"; \
			else \
				cp "$$$$o" "$$(@D)/weak_host_pg/$$$$b"; \
			fi; \
			set -- "$$$$@" "$$(@D)/weak_host_pg/$$$$b"; \
		done; \
		rm -f $$@ && $$(AR) rcs $$@ "$$$$@"; \
	else \
		rm -f $$@ && $$(AR) rcs $$@ $$(HOST_PG_OBJS); \
	fi

ifeq ($$(shell uname -s),Darwin)
RS_GROUP = $$(SIFT_RS_SHIM) $$(SIFT_RS_LIB) $$(HOST_PG_LIB)
else
RS_GROUP = $$(SIFT_RS_SHIM) -Wl,--start-group $$(SIFT_RS_LIB) $$(HOST_PG_LIB) -Wl,--end-group
endif
endef
