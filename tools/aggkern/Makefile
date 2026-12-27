# Standalone harness of the 2048-row operators (src/agg/kern/*.c, no backend linked).
#   nice make -j2 test [N=20]   N thousand random cases per level plus the length grid
#   make SANITIZE=1 test        ASan + UBSan build (into $(OUT)-san)
OUT     ?= /tmp/sift-aggkern-tools
N       ?= 20

LIB      =
HDR      = $(INC)/agg/vec.h $(wildcard bench.h cases_*.h test_*.h)

include ../../test/common/rules.mk
CFLAGS   = -std=gnu11 -O2 -g $(SIFT_BASE_ISA) $(SIFT_PREFIX_MAP) -ffp-contract=off -Wall -Werror -Wextra \
           -Wno-unused-parameter -Wno-sign-compare $(SIFT_FMV_CPPFLAGS) $(SIFT_INC) $(SIFT_TEST_INC) -I$(PGINC) $(SIFT_PGCPP)
LDLIBS   = -lm -pthread
ifdef SANITIZE
CFLAGS  += $(SAN_ASAN)
OUT     := $(OUT)-san
endif
$(eval $(call sift_rs_harness,$(OUT)))
LDLIBS  += $(SIFT_RS_LINK_FLAGS)
OBJ      =

$(OUT)/test.o: test.c $(HDR)
	@mkdir -p $(@D)
	$(CCACHE) $(CC) $(CFLAGS) -c -o $@ $<

$(OUT)/test: $(OUT)/test.o $(OBJ) $(SIFT_RS_LIB) $(SIFT_RS_SHIM)
	$(CC) $(CFLAGS) -o $@ $^ $(LDLIBS)

test: $(OUT)/test
	$(OUT)/test $(N)

clean:
	rm -rf $(OUT) $(OUT)-san

.PHONY: test clean
