# Tests of the value code of the wide leaf types of libsift_rs; no backend linked.
#   nice make -j2 -C tools/colwide test [N=1]      random and boundary tests (N scales the iterations)
#   make SANITIZE=1 test                            ASan + UBSan build (into $(OUT)-san), what scripts/run/fuzz.sh colwide runs
include ../../test/common/rules.mk
CFLAGS  ?= -O2 -g
CFLAGS  += -std=gnu11 $(SIFT_BASE_ISA) $(SIFT_PREFIX_MAP) -Wall -Werror -Wextra -Wno-unused-parameter -Wno-sign-compare $(SIFT_INC) $(SIFT_TEST_INC) -I$(PGINC) $(SIFT_PGCPP) -D_GNU_SOURCE
LDLIBS   = $(PGLIBS) -L$(shell $(PG_CONFIG) --pkglibdir) -lm	# the server headers turn printf into pg_printf
OUT     ?= /tmp/sift-colwide
ifdef SANITIZE
CFLAGS  += -fsanitize=address,undefined -fno-omit-frame-pointer -fno-sanitize-recover=all
OUT     := $(OUT)-san
endif
N       ?= 1
$(eval $(call sift_rs_harness,$(OUT)))
RS_LINK  = $(SIFT_RS_LIB) $(SIFT_RS_SHIM)
CFLAGS  += $(GC_CFLAGS)
SIFT_RS_LINK_FLAGS += $(GC_LDFLAGS)

$(OUT)/test: test.c $(RS_LINK) $(SRC)/core/wide_datum.h
	@mkdir -p $(OUT)
	$(CC) $(CFLAGS) -o $@ test.c $(RS_LINK) $(SIFT_RS_LINK_FLAGS) $(LDLIBS) -lpthread

test: $(OUT)/test
	$(OUT)/test $(N)

clean:
	rm -rf $(OUT) $(OUT)-san

.PHONY: test clean
