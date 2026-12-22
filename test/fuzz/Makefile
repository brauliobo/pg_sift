# The fuzz targets of scripts/run/fuzz.sh (colchunk, bm25, shred, f2granule; test/fuzz/README.md). No backend is linked: test/common/pgshim.c, test/common/mcxtshim.c and c/shim.c stand in for it.
#   nice make -j4 -C test/fuzz OUT=/tmp/x all         build the four targets
#   make FZ_DRIVER=1 ...                              the portable coverage-guided driver (c/driver.c) instead of libFuzzer
#
# With clang (and its libFuzzer runtime) the targets are libFuzzer binaries; with gcc, or FZ_DRIVER=1, c/driver.c is main() and the
# edges come from -fsanitize-coverage=trace-pc. Both take the libFuzzer command line (-max_total_time=SEC, -runs=N, a corpus
# directory), so scripts/run/fuzz.sh does not care. Always ASan + UBSan, any report aborts (-fno-sanitize-recover=all). No -fwrapv: signed
# overflow is a finding here, where the extension itself is built -fwrapv like the server.
OUT     ?= /tmp/sift-fuzz-build
include ../common/rules.mk
KT       = ../../tools/kernels
PGLIB   += -L$(shell $(PG_CONFIG) --pkglibdir)

ifndef FZ_DRIVER
FZ_CC   := $(shell command -v clang 2>/dev/null)
ifneq ($(FZ_CC),)
ifeq ($(shell echo 'int LLVMFuzzerTestOneInput(const unsigned char *d, unsigned long n) { return 0; }' | $(FZ_CC) -fsanitize=fuzzer -x c - -o /dev/null 2>/dev/null && echo ok),ok)
FZ_LIBFUZZER = 1
endif
endif
endif
ifdef FZ_LIBFUZZER
CC       = $(FZ_CC)
COV      = -fsanitize=fuzzer-no-link
LINKFZ   = -fsanitize=fuzzer
else
CC      ?= gcc
COV      = -fsanitize-coverage=trace-pc
endif

# SAN, DSAN (the driver's) and DEFS/COLZ can be replaced: MSan needs SAN='-fsanitize=memory -fsanitize-memory-track-origins' DEFS= COLZ= (lz4 and zstd are
# not instrumented), valgrind needs SAN='-fno-omit-frame-pointer' DSAN= COV= FZ_DRIVER=1 (docs/SAFETY.md)
FZ_UAR  := $(call san_uar,$(CC))
SAN     ?= -fsanitize=address,undefined,float-cast-overflow -fno-sanitize-recover=all -fno-omit-frame-pointer $(FZ_UAR)
DSAN    ?= -fsanitize=address,undefined $(FZ_UAR)
# gcc before 13 miscompiles the AVX-512 kernels at -O1 under pointer-overflow: it spills a 16 bit mask with kmovw and reloads 64 bits
ifneq ($(shell printf '\043if defined(__GNUC__) && !defined(__clang__) && __GNUC__ < 13\nyes\n\043endif\n' | $(CC) -E -x c - 2>/dev/null | grep -x yes),)
SAN     += -fno-sanitize=pointer-overflow
DSAN    += -fno-sanitize=pointer-overflow
endif
DEFS    ?= -DSIFT_HAVE_LZ4 -DSIFT_HAVE_ZSTD
COLZ    ?= -lzstd -llz4
# Clang compiling against GCC-configured PostgreSQL headers rejects gnu_printf in pg_attribute_printf (expanded in our own headers too).
FZ_CLANG_WARN := $(if $(shell $(CC) -dM -E -x c /dev/null 2>/dev/null | grep -w __clang__),-Wno-ignored-attributes)
FZ_USE_LLD := $(and $(filter Linux,$(shell uname -s)),$(FZ_LIBFUZZER),$(shell command -v ld.lld 2>/dev/null),$(shell echo 'int main(void) { return 0; }' | $(CC) -fuse-ld=lld -x c - -o /dev/null 2>/dev/null && echo ok))
FZ_GC_LDFLAGS := $(GC_LDFLAGS)
ifneq ($(FZ_USE_LLD),)
FZ_GC_LDFLAGS += -fuse-ld=lld -Wl,--error-limit=0
endif
CFLAGS  += -std=gnu11 -O1 -g $(SAN) $(GC_CFLAGS) $(SIFT_BASE_ISA) $(SIFT_PREFIX_MAP) -ffp-contract=off -Wall -Werror -Wno-unused-function -Wno-unused-parameter \
           -Wno-sign-compare $(FZ_CLANG_WARN) $(SIFT_INC) $(SIFT_TEST_INC) -I$(KT) -I. -isystem $(PGINC) $(SIFT_PGCPP) $(DEFS) -D_GNU_SOURCE
LDLIBS   = -lm $(COLZ) $(PGLIB) -lpgport -lpgcommon $(SIFT_PGLIBS)

# every source the three targets decode with (the portable core, SRC/portable-col.list and portable.list members), and the stand-ins
CORE     = col/codec/codec col/codec/filter col/codec/get col/codec/policy col/codec/write col/codec/parse col/codec/blob col/codec/cold col/codec/kern col/codec/avx2 col/codec/avx512 col/codec/neon col/compress core/par/arena col/f1/kern/kern col/f1/kern/avx2 \
           col/f1/kern/avx512 col/f1/kern/neon col/f1/enc/enc col/schema col/f1/dict/dict col/f1/dict/order col/f1/dict/parse col/f1/dict/serialize col/f1/batch/batch col/f1/batch/unit col/f1/chunk col/f1/ctest col/f1/unit col/f1/unit_find col/shred/shred col/shred/dec col/shred/spec col/shred/kern col/shred/avx2 col/shred/avx512 col/shred/neon \
           bm25/kernels/kernels bm25/kernels/avx2 bm25/kernels/avx512 bm25/kernels/neon bm25/analyze/analyze bm25/analyze/config bm25/analyze/stem bm25/posting/posting bm25/posting/bmw128 bm25/posting/keys bm25/postw/postw bm25/postw/spool bm25/posblk bm25/pos bm25/bitmap/bitmap bm25/blob bm25/bitmap/scalar \
           bm25/bitmap/avx2 bm25/bitmap/avx512 bm25/bitmap/neon core/cpu core/span core/par/arena core/spool
OBJ      = $(addprefix $(OUT)/obj/,$(addsuffix .o,$(CORE))) $(OUT)/cpushim.o $(OUT)/pgshim.o $(OUT)/mcxtshim.o $(OUT)/c/shim.o
HDR      = $(wildcard $(SRC)/*/*.h $(SRC)/*/*/*.h $(SRC)/*/*/*/*.h $(SRC)/*/*/*/*/*.h) $(wildcard c/*.h) $(COMMON)/pgshim.h Makefile
ifndef FZ_LIBFUZZER
DRIVER   = $(OUT)/c/driver.o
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

$(OUT)/colchunk: $(OUT)/c/colchunk.o $(OBJ) $(DRIVER)
	$(CC) $(CFLAGS) $(LINKFZ) -o $@ $^ $(LDLIBS)

$(OUT)/bm25: $(OUT)/c/bm25.o $(OBJ) $(DRIVER)
	$(CC) $(CFLAGS) $(LINKFZ) -o $@ $^ $(LDLIBS)

$(OUT)/shred: $(OUT)/c/shred.o $(OBJ) $(DRIVER)
	$(CC) $(CFLAGS) $(LINKFZ) -o $@ $^ $(LDLIBS)

# the Format 2 decoders, which include the server's headers: the symbols of the server they do not reach link as stubs (test/common/autostub.sh: functions trap, variables are zeroed),
# with the granule fixture and its storage stand-ins of test/unit/col/granule
F2SRC    = col/fsst col/codec/a $(basename $(GRANULE_WRITE) $(GRANULE_READ) $(F2_CUBE_READ) $(PREAGG_SOA)) col/f2/del/delvec col/f2/del/delvec_delta col/f2/del/delvec_v2 col/f2/del/delvec_write \
           col/f2/del/delvec_append core/f2/col_delta/col_delta core/f2/col_delta/batch_enc col/f2/cube/tstride \
           col/f2/part/format col/f2/part/read col/f2/part/sec_comp col/f2/preagg/v2_read col/f2/preagg/distinct_read col/skip/probe col/skip/build core/sbbf col/f2/aux_budget \
           col/granule/filter col/granule/filter_a col/granule/cfilt/cc col/granule/cfilt/kern col/granule/cfilt/simd_x86 col/granule/cfilt/simd_neon \
           col/f2/pred/pred col/f2/pred/ext col/arr_img core/f2/bitscatter \
           col/f2/cube/build_run col/f2/cube/part_contrib core/collation
F2OBJ    = $(addprefix $(OUT)/obj/,$(addsuffix .o,$(F2SRC))) $(OUT)/fx/fixture.o $(OUT)/fx/stubs.o $(OUT)/fx/crc.o $(OUT)/c/f2sec.o

$(OUT)/fx/%.o: ../unit/col/granule/%.c $(HDR)
	@mkdir -p $(@D)
	$(CCACHE) $(CC) $(CFLAGS) -I../unit/col/granule -c -o $@ $<

$(OUT)/fx/crc.o: ../unit/lib/crc.c $(HDR)
	@mkdir -p $(@D)
	$(CCACHE) $(CC) $(CFLAGS) -c -o $@ $<

f2link   = $(CC) $(CFLAGS) $(LINKFZ) $(FZ_GC_LDFLAGS) -o $@ $^
$(OUT)/f2granule: $(OUT)/c/f2granule.o $(F2OBJ) $(OBJ) $(DRIVER)
	LC_ALL=C $(f2link) $(LDLIBS) 2>$@.log || { $(COMMON)/autostub.sh $@.log $@.stubs.c && $(f2link) $@.stubs.c $@.stubs.vars.c $(LDLIBS); }

# every file of regress/ is an input that crashed a target before its fix, named TARGET-what: replays them, fails if one comes back
# (FZ_STRICT: an error of a class other than corruption is a failure too)
regress: all
	@for f in regress/*; do t=$${f#regress/}; FZ_STRICT=1 $(OUT)/$${t%%-*} $$f >/dev/null 2>&1 || { echo "FAIL $$f"; exit 1; }; done; echo "regress: ok"

clean:
	rm -rf $(OUT)

.PHONY: all clean regress
