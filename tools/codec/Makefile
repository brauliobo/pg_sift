# Standalone codec harness.  Build: nice make -j4; tests: make test; data: make data
include ../../test/common/rules.mk
CFLAGS  ?= -O2 -g
CFLAGS  += -std=gnu11 $(SIFT_PREFIX_MAP) -ffp-contract=off -Wall -Werror -Wextra -Wno-unused-function $(SIFT_INC) $(SIFT_TEST_INC) -isystem $(PGINC) $(PGCPPFLAGS)
CFLAGS_cpushim = -DSIFT_CPUSHIM_DETECT_ONLY -DSIFT_CPUSHIM_NO_SIFT_K
LIB      =
HDR      = $(SRC)/bm25/bitmap/bitmap.h $(SRC)/bm25/bitmap/kern.h
OUT     ?= /tmp/sift-codec
$(eval $(call sift_rs_harness,$(OUT)))
OBJ      = $(patsubst $(SRC)/%.c,$(OUT)/obj/%.o,$(LIB)) $(OUT)/obj/stub.o $(OUT)/obj/cpushim.o
RS_LINK  = $(SIFT_RS_LIB) $(SIFT_RS_SHIM)
CFLAGS  += $(GC_CFLAGS)
SIFT_RS_LINK_FLAGS += $(GC_LDFLAGS) $(PGLIBS)

all: $(OUT)/test $(OUT)/bench $(OUT)/corpus $(OUT)/stats

$(OUT)/obj/bm25/bridge/%.o: CFLAGS += -Wno-clobbered

$(OUT)/obj/%.o: $(SRC)/%.c $(HDR)
	@mkdir -p $(@D)
	$(CCACHE) $(CC) $(CFLAGS) -c -o $@ $<

$(eval $(call common_obj,$(OUT)/obj,cpushim))

$(OUT)/obj/stub.o: stub.c $(HDR)
	@mkdir -p $(@D)
	$(CCACHE) $(CC) $(CFLAGS) $(SIFT_INC) -c -o $@ $<

$(OUT)/test: test.c $(OBJ) $(RS_LINK) $(HDR)
	$(CC) $(CFLAGS) -o $@ test.c $(OBJ) $(RS_LINK) $(SIFT_RS_LINK_FLAGS) -lm -lpthread

# optional CRoaring amalgamation (roaring.c, roaring.h) for comparisons
ROARING ?= $(OUT)/croaring
ifneq ($(wildcard $(ROARING)/roaring.c),)
ROAR_CFLAGS = -DHAVE_ROARING -I$(ROARING)
ROAR_OBJ    = $(OUT)/obj/roaring.o
$(ROAR_OBJ): $(ROARING)/roaring.c
	@mkdir -p $(@D)
	$(CC) -O2 -g -Werror -c -o $@ $<
endif

$(OUT)/bench: bench.c data.h baselines.h $(OBJ) $(ROAR_OBJ) $(RS_LINK) $(HDR)
	$(CC) $(CFLAGS) $(ROAR_CFLAGS) -o $@ bench.c $(OBJ) $(ROAR_OBJ) $(RS_LINK) $(SIFT_RS_LINK_FLAGS) -lm -lpthread

$(OUT)/fuzz: fuzz.c $(OBJ) $(RS_LINK) $(HDR)
	$(CC) $(CFLAGS) -o $@ fuzz.c $(OBJ) $(RS_LINK) $(SIFT_RS_LINK_FLAGS) -lm -lpthread

$(OUT)/corpus: corpus.c
	$(CC) $(CFLAGS) -o $@ $<

$(OUT)/stats: stats.c data.h
	$(CC) $(CFLAGS) -o $@ $<

test: $(OUT)/test
	$(OUT)/test

# corrupted-blob fuzzer; run with CFLAGS='-O1 -g -fsanitize=address,undefined -fno-sanitize-recover=all'
fuzz: $(OUT)/fuzz
	$(OUT)/fuzz $(FUZZARGS)

# articles.tsv: synthetic ctids (five documents per page) and the text of the Simple English Wikipedia
# articles (bench/datasets/fetch.sh articles); ARTICLES=path to bench's articles.tsv
ARTICLES ?= /tmp/sift-bench/data/articles.tsv
data:
	@mkdir -p $(OUT)
	awk -F'\t' '{ printf "%d\t%d\t%s\n", int((NR - 1) / 5), (NR - 1) % 5 + 1, $$2 }' $(ARTICLES) >$(OUT)/articles.tsv
	$(OUT)/corpus $(OUT)/articles.tsv $(OUT)

clean:
	rm -rf $(OUT)/obj $(OUT)/test $(OUT)/fuzz $(OUT)/bench $(OUT)/corpus $(OUT)/stats

.PHONY: all test fuzz data clean
