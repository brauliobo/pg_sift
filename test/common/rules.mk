# The Make variables and rules every standalone C harness shares (test/unit, test/fuzz, test/scaling and tools/*): the compiler, the PostgreSQL headers
# and libraries of PG_CONFIG, the code generation flags of src/areas.mk, the sanitizer modes and the rule that builds a stand-in of this directory.
#   PG_CONFIG=/path/to/pg_config   builds against that PostgreSQL (its bin directory comes first on PATH, where src/areas.mk looks)
#   CCACHE=                        compiles without ccache (default: ccache when it is on PATH, in front of the compiles to an object)
# The includer may set SRC (default: the src/ of this tree) before including it.
COMMON         := $(patsubst %/,%,$(dir $(lastword $(MAKEFILE_LIST))))
ROOT           := $(COMMON)/../..
SRC            ?= $(ROOT)/src
PG_CONFIG      ?= pg_config
export PATH    := $(if $(findstring /,$(PG_CONFIG)),$(dir $(PG_CONFIG)):)$(PATH)
include $(SRC)/areas.mk

# The sources that write and read a Format 2 granule, which test/unit (mk/granule.mk) and the f2granule target of test/fuzz link
GRANULE_WRITE  = col/granule/enc.c col/granule/enc_alp.c col/granule/enc_frame.c col/granule/put.c col/granule/enc_str.c col/granule/promo.c col/granule/promo_prefix.c col/granule/tid.c
GRANULE_READ   = col/granule/granule.c col/granule/dec.c col/granule/dec_alprd.c col/granule/dec_alp.c col/granule/dec_fsst.c col/granule/dec_a.c col/granule/codes.c col/granule/point_decode.c \
                 col/granule/vec.c col/f2/view.c col/granule/cfilt/str_simd.c col/granule/cfilt/simd.c col/granule/cfilt/simd_x86.c col/granule/cfilt/simd_neon.c col/like/simd.c col/like/x86.c col/like/neon.c

# Format 2 scope-cube core sources shared by test/unit (mk/f2.mk) and the f2granule target of test/fuzz
F2_CUBE_READ   = col/f2/cube/cubewire.c col/f2/cube/cube.c col/f2/cube/dim.c col/f2/cube/opt_stream.c col/f2/cube/opt_stream_v2.c col/f2/cube/native_v3.c col/f2/cube/native_v3_read.c \
                 col/f2/cube/pair_ckpt.c col/f2/cube/mpost_read.c col/f2/rdep.c col/f2/cube/object.c col/f2/cube/object_excl.c col/f2/cube/object_fit.c col/f2/cube/list_meas.c col/f2/cube/list_cube.c \
                 col/f2/cube/route.c col/f2/cube/ring_io.c col/f2/cube/map_meas.c col/f2/cube/dayblock.c col/f2/cube/dayblock_sparse.c \
                 col/f2/cube/dayblock_widen.c col/f2/cube/ent_month.c col/f2/cube/ent_month_day.c col/f2/cube/ent_month_part.c col/f2/cube/ent_month_read.c col/f2/cube/pool.c \
                 col/f2/cube/emit_stream.c col/f2/cube/emit.c

# Format 2 pre-aggregate SoA sources shared by test/unit (mk/f2.mk) and the f2granule target of test/fuzz
PREAGG_SOA     = col/f2/preagg/v2_soa.c col/f2/preagg/v2_soa_pack.c col/f2/preagg/v2_soa_codec.c col/f2/preagg/v2_soa_float.c col/f2/preagg/v2_soa_prune.c \
                 col/f2/preagg/v2_soa_fact.c col/f2/preagg/rollup_elide.c col/f2/preagg/cube_dims.c

CC             ?= gcc
CCACHE         ?= $(shell command -v ccache)
SIFT_PREFIX_MAP := -ffile-prefix-map=$(abspath $(ROOT))=.
ifneq ($(CCACHE),)
ifeq ($(CCACHE_DIR),)
$(foreach kv,$(shell SIFT_CCACHE_ENV_SH="$(ROOT)/scripts/build/ccache-env.sh"; [ -r "$$SIFT_CCACHE_ENV_SH" ] && bash "$$SIFT_CCACHE_ENV_SH" --make-env),$(eval export $(kv)))
endif
export CCACHE_BASEDIR ?= $(abspath $(ROOT))
export CCACHE_NOHASHDIR ?= 1
export CCACHE_SLOPPINESS ?= time_macros,include_file_mtime,file_stat_matches
endif
PGINC          := $(shell $(PG_CONFIG) --includedir-server)
PGCPPFLAGS     := $(shell $(PG_CONFIG) --cppflags)
PGLIB          := -L$(shell $(PG_CONFIG) --pkglibdir) -L$(shell $(PG_CONFIG) --libdir)
PGLIBS         := $(PGLIB) -lpgport -lpgcommon $(SIFT_PGLIBS)
FLOCK           = $(if $(shell command -v flock),flock /tmp/sift-perf.lock)
SIFT_TEST_INC  := -I$(ROOT)
GC_CFLAGS      := -ffunction-sections -fdata-sections
ifeq ($(shell uname -s),Darwin)
GC_LDFLAGS     := -Wl,-dead_strip
else
GC_LDFLAGS     := -Wl,--gc-sections
endif

# $(call san_uar,CC): no fake stack frames (detect_stack_use_after_return) under gcc, which lays out an ASan frame for a base 32 bytes off the 64-byte
# boundary these frames have: an aligned AVX-512 access to a local then faults (gcc PR110027, seen in 13 to 15)
san_uar         = $(if $(shell $(1) -dM -E -x c /dev/null 2>/dev/null | grep -w __clang__),,--param=asan-use-after-return=0)
SAN_ASAN       := -fsanitize=address,undefined -fno-sanitize-recover=undefined -fno-omit-frame-pointer $(call san_uar,$(CC))
OPT_plain       = -O2
OPT_asan        = -O1 $(SAN_ASAN)
OPT_tsan        = -O1 -fsanitize=thread -I$(COMMON)/tsan -include $(COMMON)/tsan_atomics.h
ENV_plain       =
ENV_asan        = ASAN_OPTIONS=detect_leaks=1:strict_string_checks=1 UBSAN_OPTIONS=print_stacktrace=1
ENV_tsan        = TSAN_OPTIONS=halt_on_error=1:exitcode=66

# $(call common_obj,DIR,NAME): the rule that builds DIR/NAME.o from test/common/NAME.c with the includer's CFLAGS and CFLAGS_NAME
define common_obj
$(1)/$(2).o: $(COMMON)/$(2).c $(wildcard $(COMMON)/*.h) $(COMMON)/trapped.def
	@mkdir -p $$(@D)
	$$(CCACHE) $$(CC) $$(CFLAGS) $$(CFLAGS_$(2)) -c -o $$@ $$<
endef
