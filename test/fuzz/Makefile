# The fuzz targets of scripts/run/fuzz.sh (colchunk, bm25, shred, f2granule; test/fuzz/README.md). No backend is linked: test/common/pgshim.c, test/common/mcxtshim.c and c/shim.c stand in for it.
# nice make -j4 -C test/fuzz OUT=/tmp/x all build the four targets
# make FZ_DRIVER=1 ... the portable coverage-guided driver (c/driver.c) instead of libFuzzer
#
# With clang (and its libFuzzer runtime) the targets are libFuzzer binaries; with gcc, or FZ_DRIVER=1, c/driver.c is main() and the
# edges come from -fsanitize-coverage=trace-pc. Both take the libFuzzer command line (-max_total_time=SEC, -runs=N, a corpus
# directory), so scripts/run/fuzz.sh does not care. Always ASan + UBSan, any report aborts (-fno-sanitize-recover=all). No -fwrapv: signed
# overflow is a finding here, where the extension itself is built -fwrapv like the server.
OUT ?= /tmp/sift-fuzz-build
SIFT_TESTING := 1
include ../common/rules.mk
$(eval $(call sift_rs_harness,$(OUT),host-pg))
RS_LINK = $(SIFT_RS_LIB) $(SIFT_RS_SHIM)
KT = ../../tools/kernels
PGLIB += -L$(shell $(PG_CONFIG) --pkglibdir)

ifndef FZ_DRIVER
FZ_CC := $(shell command -v clang 2>/dev/null)
ifneq ($(FZ_CC),)
ifeq ($(shell echo 'int LLVMFuzzerTestOneInput(const unsigned char *d, unsigned long n) { return 0; }' | $(FZ_CC) -fsanitize=fuzzer -x c - -o /dev/null 2>/dev/null && echo ok),ok)
FZ_LIBFUZZER = 1
endif
endif
endif
ifdef FZ_LIBFUZZER
CC = $(FZ_CC)
COV = -fsanitize=fuzzer-no-link
LINKFZ = -fsanitize=fuzzer
else
CC ?= gcc
COV = -fsanitize-coverage=trace-pc
endif

# SAN, DSAN (the driver's) and DEFS/COLZ can be replaced: MSan needs SAN='-fsanitize=memory -fsanitize-memory-track-origins' DEFS= COLZ= (lz4 and zstd are
# not instrumented), valgrind needs SAN='-fno-omit-frame-pointer' DSAN= COV= FZ_DRIVER=1 (docs/SAFETY.md)
FZ_UAR := $(call san_uar,$(CC))
SAN ?= -fsanitize=address,undefined,float-cast-overflow -fno-sanitize-recover=all -fno-omit-frame-pointer $(FZ_UAR)
DSAN ?= -fsanitize=address,undefined $(FZ_UAR)
# gcc before 13 miscompiles the AVX-512 kernels at -O1 under pointer-overflow: it spills a 16 bit mask with kmovw and reloads 64 bits
ifneq ($(shell printf '\043if defined(__GNUC__) && !defined(__clang__) && __GNUC__ < 13\nyes\n\043endif\n' | $(CC) -E -x c - 2>/dev/null | grep -x yes),)
SAN += -fno-sanitize=pointer-overflow
DSAN += -fno-sanitize=pointer-overflow
endif
DEFS ?= -DSIFT_HAVE_LZ4 -DSIFT_HAVE_ZSTD
COLZ ?= -lzstd -llz4
# Clang compiling against GCC-configured PostgreSQL headers rejects gnu_printf in pg_attribute_printf (expanded in our own headers too).
FZ_CLANG_WARN := $(if $(shell $(CC) -dM -E -x c /dev/null 2>/dev/null | grep -w __clang__),-Wno-ignored-attributes)
FZ_USE_LLD := $(and $(filter Linux,$(shell uname -s)),$(FZ_LIBFUZZER),$(shell command -v ld.lld 2>/dev/null),$(shell echo 'int main(void) { return 0; }' | $(CC) -fuse-ld=lld -x c - -o /dev/null 2>/dev/null && echo ok))
FZ_GC_LDFLAGS := $(GC_LDFLAGS) -Wl,--allow-multiple-definition
ifneq ($(FZ_USE_LLD),)
FZ_GC_LDFLAGS += -fuse-ld=lld -Wl,--error-limit=0
endif
SIFT_RS_SHIM_CFLAGS += $(FZ_CLANG_WARN)
CFLAGS += -std=gnu11 -O1 -g $(SAN) $(GC_CFLAGS) $(SIFT_BASE_ISA) $(SIFT_PREFIX_MAP) -ffp-contract=off -Wall -Werror -Wno-unused-function -Wno-unused-parameter \
 -Wno-sign-compare $(FZ_CLANG_WARN) $(SIFT_INC) $(SIFT_TEST_INC) -I$(KT) -I. -isystem $(PGINC) $(SIFT_PGCPP) $(DEFS) -D_GNU_SOURCE
LDLIBS = -lm -lpthread $(COLZ) $(PGLIB) -lpgport -lpgcommon $(SIFT_PGLIBS) $(SIFT_RS_LINK_FLAGS)

BRIDGE   = host_pg/bm25_pg_b
BM25BR   =
BM25OBJ  = $(addprefix $(OUT)/obj/,$(addsuffix .o,$(BM25BR)))
SHREDOBJ = $(OUT)/obj/col/shred/pg_host.o
# every source the three targets decode with, and the stand-ins (arena/spool/codec bridge live in libsift_rs.a + core_util_pg.o)
CORE =
OBJ = $(addprefix $(OUT)/obj/,$(addsuffix .o,$(CORE) $(BRIDGE))) $(OUT)/cpushim.o $(OUT)/pgshim.o $(OUT)/mcxtshim.o $(OUT)/c/shim.o
HDR = $(wildcard $(SRC)/*/*.h $(SRC)/*/*/*.h $(SRC)/*/*/*/*.h $(SRC)/*/*/*/*/*.h) $(wildcard c/*.h) $(COMMON)/pgshim.h Makefile
ifndef FZ_LIBFUZZER
DRIVER = $(OUT)/c/driver.o
endif

all: $(addprefix $(OUT)/,colchunk bm25 shred f2granule)

$(OUT)/obj/%.o: $(SRC)/%.c $(HDR)
	@mkdir -p $(@D)
	$(CCACHE) $(CC) $(CFLAGS) $(COV) -c -o $@ $<

# the cpu stand-in of test/common, instrumented; it leaves sift_k to the real one of bm25/bitmap/bitmap.c
CFLAGS_cpushim = $(COV) -DSIFT_CPUSHIM_NO_SIFT_K
$(eval $(call common_obj,$(OUT),cpushim))

# the stand-ins are not instrumented
$(eval $(call common_obj,$(OUT),pgshim))
$(eval $(call common_obj,$(OUT),mcxtshim))

$(OUT)/c/shim.o: c/shim.c $(HDR)
	@mkdir -p $(@D)
	$(CCACHE) $(CC) $(CFLAGS) -c -o $@ $<

$(OUT)/c/%.o: c/%.c $(HDR)
	@mkdir -p $(@D)
	$(CCACHE) $(CC) $(CFLAGS) $(COV) -c -o $@ $<

# the driver is not instrumented: it is the callback
$(OUT)/c/driver.o: c/driver.c
	@mkdir -p $(@D)
	$(CCACHE) $(CC) -O1 -g -Wall -Werror $(DSAN) $(SIFT_PREFIX_MAP) -c -o $@ $<

fzlink = $(CC) $(CFLAGS) $(LINKFZ) $(FZ_GC_LDFLAGS) -o $@ $^

$(OUT)/colchunk: $(OUT)/c/colchunk.o $(OBJ) $(DRIVER) $(RS_LINK)
	$(fzlink) $(LDLIBS)

$(OUT)/bm25: $(OUT)/c/bm25.o $(BM25OBJ) $(OBJ) $(DRIVER) $(RS_LINK)
	$(fzlink) $(LDLIBS)

$(OUT)/shred: $(OUT)/c/shred.o $(SHREDOBJ) $(OBJ) $(DRIVER) $(RS_LINK)
	$(fzlink) $(LDLIBS)

# the Format 2 decoders, which include the server's headers: the symbols of the server they do not reach link as stubs (test/common/autostub.sh: functions trap, variables are zeroed),
# with the granule fixture and its storage stand-ins of test/unit/col/granule
F2SRC    = col/codec/a $(basename $(GRANULE_WRITE) $(GRANULE_READ) $(F2_CUBE_READ) $(PREAGG_SOA)) col/f2/del/delvec col/f2/del/delvec_delta col/f2/del/delvec_v2 col/f2/del/delvec_write \
           col/f2/del/delvec_append core/f2/col_delta/col_delta core/f2/col_delta/batch_enc col/f2/cube/tstride \
           col/f2/part/format col/f2/part/read col/f2/part/sec_comp col/f2/preagg/v2_read col/f2/preagg/distinct_read col/skip/probe col/skip/build col/f2/aux_budget \
           col/granule/filter col/granule/filter_a col/granule/cfilt/cc \
           col/f2/pred/pred col/f2/pred/ext col/arr_img \
           col/f2/cube/build_run col/f2/cube/part_contrib core/collation \
           col/f2/preagg/v2 col/f2/preagg/pg_engine_bridge col/f2/preagg/pg_bridge col/f2/preagg/delta \
           host_pg/f2_del_uniq_pg host_pg/f2_storage_leaf_pg \
           host_pg/core_f2_pg_leaf host_pg/core_f2_pg_rt host_pg/core_rt_pg host_pg/core_rt_pg_ext \
           host_pg/col_granule_ext host_pg/f2_build_l0_pg_stage \
           host_pg/core_rt_pg host_pg/core_rt_pg_ext host_pg/core_entry_pg host_pg/primitives
F2LIVE   = $(patsubst $(SRC)/%.c,%,$(wildcard $(addsuffix .c,$(addprefix $(SRC)/,$(sort $(F2SRC))))))
F2OBJ    = $(OUT)/fx/fixture.o $(OUT)/fx/stubs.o $(OUT)/fx/crc.o $(OUT)/c/f2sec.o $(addprefix $(OUT)/obj/,$(addsuffix .o,$(F2LIVE)))

$(OUT)/fx/%.o: ../unit/col/granule/%.c $(HDR)
	@mkdir -p $(@D)
	$(CCACHE) $(CC) $(CFLAGS) -I../unit/col/granule -c -o $@ $<

$(OUT)/fx/crc.o: ../unit/lib/crc.c $(HDR)
	@mkdir -p $(@D)
	$(CCACHE) $(CC) $(CFLAGS) -c -o $@ $<

$(OUT)/obj/col/f2/preagg/pg_engine_bridge.o $(OUT)/c/f2sec.o: CFLAGS += -DSIFT_TESTING

f2link = $(fzlink)
$(OUT)/f2granule: $(OUT)/c/f2granule.o $(F2OBJ) $(OBJ) $(DRIVER) $(RS_LINK)
	LC_ALL=C $(f2link) $(LDLIBS) 2>$@.log || { $(COMMON)/autostub.sh $@.log $@.stubs.c && $(f2link) $@.stubs.c $@.stubs.vars.c $(LDLIBS); }

# Standalone sanitizer harnesses built for scripts/run/fuzz.sh, sharing libsift_rs.a and rs_shim without libFuzzer coverage hooks
TOOL_CFLAGS = -std=gnu11 -O1 -g $(SAN) $(GC_CFLAGS) $(SIFT_BASE_ISA) $(SIFT_PREFIX_MAP) -ffp-contract=off -Wall -Werror -Wno-unused-function -Wno-unused-parameter \
 -Wno-sign-compare $(FZ_CLANG_WARN) $(SIFT_INC) $(SIFT_TEST_INC) -I$(KT) -isystem $(PGINC) $(SIFT_PGCPP) $(DEFS) -D_GNU_SOURCE
TOOL_LINK = $(CC) $(TOOL_CFLAGS) $(FZ_GC_LDFLAGS) -o $@ $^ $(LDLIBS)
TOOL_SHIM = $(OUT)/pgshim.o $(OUT)/mcxtshim.o $(RS_LINK)

$(OUT)/tool/cpushim.o: $(COMMON)/cpushim.c $(wildcard $(COMMON)/*.h)
	@mkdir -p $(@D)
	$(CCACHE) $(CC) $(TOOL_CFLAGS) -DSIFT_CPUSHIM_NO_SIFT_K -c -o $@ $<

$(OUT)/tool/bm25-%.o: $(SRC)/host_pg/bm25_%.c $(HDR)
	@mkdir -p $(@D)
	$(CCACHE) $(CC) $(TOOL_CFLAGS) -c -o $@ $<

$(OUT)/tool/codec-%.o: ../../tools/codec/%.c $(HDR)
	@mkdir -p $(@D)
	$(CCACHE) $(CC) $(TOOL_CFLAGS) -c -o $@ $<

$(OUT)/tool/kernels-test.o: ../../tools/kernels/test.c $(HDR)
	@mkdir -p $(@D)
	$(CCACHE) $(CC) $(TOOL_CFLAGS) -c -o $@ $<

$(OUT)/tool/colwide-test.o: ../../tools/colwide/test.c $(HDR)
	@mkdir -p $(@D)
	$(CCACHE) $(CC) $(TOOL_CFLAGS) -c -o $@ $<

$(OUT)/tool/gquant-test.o: ../../tools/gquant/test.c $(SRC)/col/f1/gquant.h
	@mkdir -p $(@D)
	$(CCACHE) $(CC) -std=gnu11 -O1 -g $(SAN) $(GC_CFLAGS) $(SIFT_BASE_ISA) $(SIFT_PREFIX_MAP) -Wall -Werror -Wno-unused-parameter $(FZ_CLANG_WARN) -D_GNU_SOURCE -DSIFT_HOST_SQLITE -I../../sqlite/host $(SIFT_INC) -c -o $@ $<

$(OUT)/tool/analyze.o: ../../tools/analyze/harness.c $(HDR)
	@mkdir -p $(@D)
	$(CCACHE) $(CC) $(TOOL_CFLAGS) -c -o $@ $<

$(OUT)/tool/query.o: c/query.c $(HDR)
	@mkdir -p $(@D)
	$(CCACHE) $(CC) $(TOOL_CFLAGS) -fwrapv -fno-strict-aliasing -c -o $@ $<

$(OUT)/tool/bench_on-%.o: ../bench_on/%.c ../bench_on/host.h
	@mkdir -p $(@D)
	$(CCACHE) $(CC) -std=gnu17 -O1 -g $(SAN) $(GC_CFLAGS) $(SIFT_PREFIX_MAP) -Wall -Wextra -Werror -Wno-unused-parameter $(FZ_CLANG_WARN) -D_GNU_SOURCE -I../.. -I$(SRC) -isystem $(PGINC) -c -o $@ $<

$(OUT)/tools/codec-test: $(OUT)/tool/codec-test.o $(OUT)/tool/codec-stub.o $(OUT)/tool/cpushim.o $(TOOL_SHIM)
	@mkdir -p $(@D)
	$(TOOL_LINK)

$(OUT)/tools/codec-fuzz: $(OUT)/tool/codec-fuzz.o $(OUT)/tool/codec-stub.o $(OUT)/tool/cpushim.o $(TOOL_SHIM)
	@mkdir -p $(@D)
	$(TOOL_LINK)

$(OUT)/tools/kernels-test: $(OUT)/tool/kernels-test.o $(OUT)/tool/codec-stub.o $(OUT)/tool/cpushim.o $(TOOL_SHIM)
	@mkdir -p $(@D)
	$(TOOL_LINK)

$(OUT)/tools/colwide-test: $(OUT)/tool/colwide-test.o $(TOOL_SHIM)
	@mkdir -p $(@D)
	$(TOOL_LINK)

$(OUT)/tools/gquant-test: $(OUT)/tool/gquant-test.o $(TOOL_SHIM)
	@mkdir -p $(@D)
	$(TOOL_LINK)

$(OUT)/tools/analyze: $(OUT)/tool/analyze.o $(OUT)/tool/bm25-pg_b.o $(OUT)/tool/cpushim.o $(TOOL_SHIM)
	@mkdir -p $(@D)
	$(TOOL_LINK)

$(OUT)/tools/query: $(OUT)/tool/query.o $(OUT)/tool/bm25-pg_b.o $(OUT)/tool/cpushim.o $(TOOL_SHIM)
	@mkdir -p $(@D)
	$(TOOL_LINK)

$(OUT)/tools/bench_on-u64set: $(OUT)/tool/bench_on-u64set.o $(OUT)/tool/bench_on-host.o
	@mkdir -p $(@D)
	$(CC) -std=gnu17 -O1 -g $(SAN) $(FZ_GC_LDFLAGS) -o $@ $^

$(OUT)/tools/bench_on-f1_keyidx: $(OUT)/tool/bench_on-f1_keyidx.o $(OUT)/tool/bench_on-host.o
	@mkdir -p $(@D)
	$(CC) -std=gnu17 -O1 -g $(SAN) $(FZ_GC_LDFLAGS) -o $@ $^

# every file of regress/ is an input that crashed a target before its fix, named TARGET-what: replays them, fails if one comes back
# (FZ_STRICT: an error of a class other than corruption is a failure too)
regress: all
	@for f in regress/*; do t=$${f#regress/}; FZ_STRICT=1 $(OUT)/$${t%%-*} $$f >/dev/null 2>&1 || { echo "FAIL $$f"; exit 1; }; done; echo "regress: ok"

clean:
	rm -rf $(OUT)

.PHONY: all clean regress
