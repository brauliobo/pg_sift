# Standalone harness of the kernels of libsift_rs (no backend linked).
#   nice make -j4          build test + bench into $(OUT)
#   make test [N=2]        N million random iterations per kernel family + exhaustive grid
#   make bench             throughput per level (under flock /tmp/sift-perf.lock)
#   make bench-col         the same for the column kernels
#   make bench-shred       the shredder kernels against their composition from the shared slots
#   make SANITIZE=1 test   ASan + UBSan build (into $(OUT)-san)
#   make colodd [R=20]     the column kernels at lengths 0..4097 around every vector width, on exact-size buffers (use SANITIZE=1)
OUT     ?= /tmp/sift-kernels-tools
N       ?= 2

LIB =
HDR      = $(SRC)/bm25/kernels/kernels.h $(SRC)/bm25/kernels/kernels.h $(SRC)/core/simd_kern.h ../../test/unit/col/simd_kern_int.h $(SRC)/col/shred/shred.h $(SRC)/col/codec/codec.h $(SRC)/col/codec/codec.h harness.h

include ../common.mk
$(eval $(call sift_rs_harness,$(OUT)))
RS_LINK  = $(SIFT_RS_LIB) $(SIFT_RS_SHIM)
CFLAGS  += $(GC_CFLAGS)
LDLIBS  += $(SIFT_RS_LINK_FLAGS) $(GC_LDFLAGS)

$(OUT)/bm25/bridge/%.o: CFLAGS += -Wno-clobbered
CFLAGS_cpushim = -DSIFT_CPUSHIM_NO_SIFT_K
OBJ     += $(OUT)/stub.o

$(OUT)/stub.o: ../codec/stub.c $(HDR)
	@mkdir -p $(@D)
	$(CCACHE) $(CC) $(CFLAGS) -c -o $@ $<

$(OUT)/test: $(RS_LINK)

$(OUT)/bench: $(OUT)/bench.o $(OUT)/bench_col.o $(OUT)/bench_shred.o $(OUT)/alt.o $(OBJ) $(RS_LINK)
	$(CC) $(CFLAGS) -o $@ $^ $(LDLIBS)

$(OUT)/colodd: $(OUT)/colodd.o $(OBJ) $(RS_LINK)
	$(CC) $(CFLAGS) -o $@ $^ $(LDLIBS)

colodd: $(OUT)/colodd
	$(OUT)/colodd $(R)

bench-col: $(OUT)/bench
	$(FLOCK) $(OUT)/bench col

bench-shred: $(OUT)/bench
	$(FLOCK) $(OUT)/bench shred

.PHONY: bench-col bench-shred colodd
