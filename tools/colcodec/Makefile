# Column codec research harness, tests and benchmark (no backend linked).
#   nice make -j4              build test and bench into $(OUT) (the research tool is opt-in: make research)
#   make research ARGS='-s'    encoding/compressor sizes on order-shaped data (-s adds decode speeds, -k clustered order)
#   make test [N=2]            round trips, adversarial data, corruption fuzz, per-level kernel differential
#   make SANITIZE=1 test       ASan + UBSan build (into $(OUT)-san)
#   make bench                 ratios per policy and decode/filter speeds per SIMD level (under flock /tmp/sift-perf.lock)
# The cpu module stand-in is test/common/cpushim.c, the random generator tools/kernels' (harness.h); the column kernels the codec runs on are src/col/f1/kern/kern*.c.
# The chunk generators of test.c are test/unit/col/codec/gen.h, the ones of the in-backend regress test (test/sql/colcodec_*.sql) too.
include ../../test/common/rules.mk
KT       = ../kernels
CFLAGS  ?= -O2 -g
CFLAGS  += -std=gnu11 $(SIFT_BASE_ISA) $(SIFT_PREFIX_MAP) -ffp-contract=off -Wall -Werror -Wextra -Wno-unused-function -Wno-unused-parameter \
           -Wno-sign-compare $(SIFT_INC) $(SIFT_TEST_INC) -I$(KT) -I$(PGINC) $(SIFT_PGCPP) -DSIFT_HAVE_LZ4 -DSIFT_HAVE_ZSTD
LDLIBS   = -lm $(SIFT_PGLIBS) -lzstd -llz4
OUT     ?= /tmp/sift-col-compress/out
ifdef SANITIZE
CFLAGS  += $(SAN_ASAN)
OUT     := $(OUT)-san
endif
$(eval $(call sift_rs_harness,$(OUT),pg))
LDLIBS  += $(SIFT_RS_LINK_FLAGS) -lpthread
N       ?= 1

OBJ      = $(OUT)/cpushim.o $(OUT)/pgshim.o $(OUT)/mcxtshim.o $(OUT)/xactshim.o
RS_LINK  = $(SIFT_RS_LIB) $(SIFT_RS_SHIM)
HDR      = $(INC)/col/col.h

all: $(OUT)/test $(OUT)/bench

$(OUT)/research: research.c research_decode.h research_enc.h research_float.h gen.h
	@mkdir -p $(OUT)
	$(CC) $(CFLAGS) -o $@ research.c $(LDLIBS)

$(eval $(call common_obj,$(OUT),pgshim))
$(eval $(call common_obj,$(OUT),mcxtshim))
$(eval $(call common_obj,$(OUT),xactshim))
$(eval $(call common_obj,$(OUT),cpushim))

$(OUT)/%.o: %.c $(HDR)
	@mkdir -p $(@D)
	$(CCACHE) $(CC) $(CFLAGS) -c -o $@ $<

$(OUT)/test: test.c test_strs.h test_fuzz.h ../../test/unit/col/codec/gen.h $(OBJ) $(RS_LINK) $(HDR)
	$(CC) $(CFLAGS) -o $@ test.c $(OBJ) $(RS_LINK) $(PGLIB) -lpgport $(LDLIBS)

$(OUT)/bench: bench.c gen.h $(OBJ) $(RS_LINK) $(HDR)
	$(CC) $(CFLAGS) -o $@ bench.c $(OBJ) $(RS_LINK) $(PGLIB) -lpgport $(LDLIBS)

research: $(OUT)/research
	$(FLOCK) $(OUT)/research $(ARGS)

test: $(OUT)/test
	$(OUT)/test $(N)

bench: $(OUT)/bench
	$(FLOCK) $(OUT)/bench $(ARGS)

clean:
	rm -rf $(OUT) $(OUT)-san

.PHONY: all research test bench clean
