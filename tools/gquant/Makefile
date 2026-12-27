# The quantized keys of a compact chunk (src/col/f1/portable.h, in libsift_rs): the standalone test, against the portable host header (no backend, no SQLite library).
#   make test [N=1]       round trips, bucket bounds, every SIMD level against the scalar decoder on sound and damaged blobs
#   make SANITIZE=1 test  ASan + UBSan build
include ../../test/common/rules.mk
OUT     ?= /tmp/sift-gquant
N       ?= 1
CFLAGS  ?= -O2 -g
CFLAGS  += -std=gnu11 $(SIFT_BASE_ISA) $(SIFT_PREFIX_MAP) -Wall -Werror -Wextra -Wno-unused-parameter -D_GNU_SOURCE -DSIFT_HOST_SQLITE -I../../sqlite/host $(SIFT_INC) $(SIFT_TEST_INC)
ifdef SANITIZE
CFLAGS  += $(SAN_ASAN)
OUT     := $(OUT)-san
endif

$(eval $(call sift_rs_harness,$(OUT)))
RS_LINK  = $(SIFT_RS_LIB) $(SIFT_RS_SHIM)
CFLAGS  += $(GC_CFLAGS)
SIFT_RS_LINK_FLAGS += $(GC_LDFLAGS)

$(OUT)/test: test.c $(RS_LINK) $(INC)/col/f1/portable.h
	@mkdir -p $(OUT)
	$(CC) $(CFLAGS) -o $@ test.c $(RS_LINK) $(SIFT_RS_LINK_FLAGS) -lm -lpthread

test: $(OUT)/test
	$(OUT)/test $(N)
