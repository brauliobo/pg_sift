# Standalone harness of the kernels of libsift_rs (no backend linked).
#   nice make -j4          build test + bench into $(OUT)
#   make test [N=2]        N million random iterations per kernel family + exhaustive grid
#   make bench             throughput per level (under flock /tmp/sift-perf.lock)
#   make SANITIZE=1 test   ASan + UBSan build (into $(OUT)-san)
OUT     ?= /tmp/sift-kernels-tools
N       ?= 2

LIB =
HDR      = $(INC)/bm25/query/query.h harness.h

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

$(OUT)/bench: $(OUT)/bench.o $(OUT)/alt.o $(OBJ) $(RS_LINK)
	$(CC) $(CFLAGS) -o $@ $^ $(LDLIBS)

