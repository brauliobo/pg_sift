# The pure-C unit harness of the engine (no backend linked), mirroring src/: a test is the file of src/ it covers, under test/unit/ (core/par/arena.c tests
# src/core/par/arena.c), built on the stand-ins of test/common with the palloc/MemoryContext/ereport calls trapped on the threads a test flags as workers
# (test/common/trapshim.h).
#   make all                           the tests and benchmarks, optimized
#   make run-plain|run-asan|run-tsan   build and run every test: plain, ASan+UBSan, ThreadSanitizer (-jN: N at a time, the output of each in one piece), then
#                                      the HEAVY ones one after another
#   make compile                       compile every test and benchmark without linking or running them (scripts/lint.sh unit-compile)
#   make check-PATH                    build and run one test (MODE=asan|tsan: under that sanitizer), aborted after SIFT_UNIT_TIMEOUT seconds (300)
#   make bench                         the benchmarks, under flock /tmp/sift-perf.lock
#   make PG_CONFIG=/path/to/pg_config  against another PostgreSQL
# A test is PATH.c, listed in TESTS, with LIB_PATH = <sources of src/ it links> and FX_PATH = <objects of this directory it links>; a benchmark the same in
# BENCHES. A test that includes the sources it covers (the Format 2 ones) lists itself in AUTOSTUB: the symbols of the server it does not run link as
# stubs that trap. The set-up thread allocates with pgshim and the workers (unit_run_workers of check.h) must not.
# The tests of a subsystem come from one mk/*.mk.
include ../common/rules.mk
.DEFAULT_GOAL := all
OUT     ?= /tmp/sift-unit
MODE    ?= plain
B        = $(OUT)/$(MODE)
SIFT_TESTING := 1
$(eval $(call sift_rs_harness,$(B),host-pg))

TESTS    =
BENCHES  =
AUTOSTUB =

CFLAGS   = -std=gnu17 -g -fno-omit-frame-pointer $(OPT_$(MODE)) $(GC_CFLAGS) $(SIFT_BASE_ISA) $(SIFT_PREFIX_MAP) -ffp-contract=off -Wall -Werror -pthread \
           -I$(B) $(SIFT_INC) $(SIFT_TEST_INC) -I$(PGINC) $(SIFT_PGCPP) -I. -DSIFT_HAVE_LZ4 -DSIFT_HAVE_ZSTD
WRAPPED  = ${shell sed -n 's/^TRAPV\?([^,]*, *\([A-Za-z0-9_]*\),.*/\1/p' $(COMMON)/trapped.def}
DEPFLAGS = -MMD -MP -MQ $@
# SIFT_LLD=auto (default): link with mold or ld.lld on Linux when the active compiler+mode accepts it; SIFT_LLD=0 keeps the system linker.
SIFT_LLD ?= auto
ifeq ($(filter-out compile clean,$(or $(MAKECMDGOALS),all)),)
SIFT_FAST_LD :=
else
SIFT_FAST_LD := $(if $(and $(filter Linux,$(shell uname -s)),$(filter-out 0,$(SIFT_LLD))), \
  $(if $(and $(shell command -v mold 2>/dev/null || command -v ld.mold 2>/dev/null), \
             $(shell echo 'int main(void) { return 0; }' | $(CC) $(OPT_$(MODE)) $(GC_LDFLAGS) -fuse-ld=mold -x c - -o /dev/null 2>/dev/null && echo ok)),mold, \
  $(if $(and $(shell command -v ld.lld 2>/dev/null), \
             $(shell echo 'int main(void) { return 0; }' | $(CC) $(OPT_$(MODE)) $(GC_LDFLAGS) -fuse-ld=lld -x c - -o /dev/null 2>/dev/null && echo ok)),lld)))
endif
ifeq ($(SIFT_FAST_LD),mold)
FAST_LDFLAGS := -fuse-ld=mold
else ifeq ($(SIFT_FAST_LD),lld)
FAST_LDFLAGS := -fuse-ld=lld -Wl,--error-limit=0
else
FAST_LDFLAGS :=
endif
LDFLAGS  = $(GC_LDFLAGS) $(FAST_LDFLAGS) -Wl,--allow-multiple-definition $(foreach f,$(WRAPPED) pthread_create,-Wl,--wrap=$(f))
LDLIBS   = $(PGLIBS) -lzstd -llz4 -lm $(SIFT_RS_LINK_FLAGS)
SHIM       = $(B)/pgshim.o $(B)/mcxtshim.o $(B)/trapshim.o $(B)/memshim.o
FX_CRC     = $(B)/fx/crc.o
FX_CONTEXT = $(B)/fx/context.o
CACHEBUDGET_LIB = core/shm/budget.c host_pg/core_entry_pg.c
TIMEOUT    = $(if $(shell command -v timeout),timeout -s ABRT $${SIFT_UNIT_TIMEOUT:-300})
objs       = $(patsubst $(SRC)/%.c,$(B)/lib/%.o,$(wildcard $(addprefix $(SRC)/,$(sort $(LIB_$(1))))))

include $(wildcard mk/*.mk)

GRANULE_FX += $(FX_CRC)

all: $(addprefix $(B)/,$(TESTS) $(BENCHES))

$(B)/core/code_id.h:
	@mkdir -p $(@D)
	@printf '#define SIFT_CODE_ID "unit"\n' > $@.new && (cmp -s $@.new $@ || mv $@.new $@) && rm -f $@.new
	@printf '#define SIFT_BUILD_ID "unit"\n' > $(@D)/build_id.h.new && (cmp -s $(@D)/build_id.h.new $(@D)/build_id.h || mv $(@D)/build_id.h.new $(@D)/build_id.h) && rm -f $(@D)/build_id.h.new

$(B)/fx/%.o: lib/%.c | $(B)/core/code_id.h
	@mkdir -p $(@D)
	$(CCACHE) $(CC) $(CFLAGS) $(DEPFLAGS) -c -o $@ $<

$(B)/lib/%.o: $(SRC)/%.c | $(B)/core/code_id.h
	@mkdir -p $(@D)
	$(CCACHE) $(CC) $(CFLAGS) $(DEPFLAGS) -c -o $@ $<

$(eval $(call common_obj,$(B),pgshim))
$(eval $(call common_obj,$(B),mcxtshim))
$(eval $(call common_obj,$(B),trapshim))
$(eval $(call common_obj,$(B),memshim))
$(eval $(call common_obj,$(B),cpushim))

$(B)/%.o: %.c | $(B)/core/code_id.h
	@mkdir -p $(@D)
	$(CCACHE) $(CC) $(CFLAGS) $(XFLAGS_$*) $(DEPFLAGS) -c -o $@ $<

AUTOSTUB_INDEX = $(B)/.autostub-index.json
AUTOSTUB_DEPS  = $(COMMON)/autostub.sh $(wildcard $(COMMON)/*.c) \
                 $(wildcard $(shell $(PG_CONFIG) --bindir 2>/dev/null)/postgres) \
                 $(wildcard $(SRC)/*/*.c $(SRC)/*/*/*.c $(SRC)/*/*/*/*.c $(SRC)/*/*/*/*/*.c \
                            $(SRC)/*/*.h $(SRC)/*/*/*.h $(SRC)/*/*/*/*.h $(SRC)/*/*/*/*/*.h \
                            lib/*.c lib/*/*.c *.c */*.c */*/*.c */*/*/*.c)

$(AUTOSTUB_INDEX): $(AUTOSTUB_DEPS)
	@mkdir -p $(@D)
	$(COMMON)/autostub.sh --build-index $@

link = $(CC) $(CFLAGS) $(XFLAGS_$*) -o $@ $< $(call objs,$*) $(SHIM) $(FX_$*) $(SIFT_RS_LIB) $(SIFT_RS_SHIM) $(LDFLAGS) $(LDLIBS)
stubs = $(COMMON)/autostub.sh --index $(AUTOSTUB_INDEX) $@.log $@.stubs.c
autolink = LC_ALL=C $(link) 2>$@.log || { $(stubs) && $(link) $@.stubs.c $@.stubs.vars.c; }

.SECONDEXPANSION:
$(B)/%: $(B)/%.o $$(call objs,$$*) $(SHIM) $$(FX_$$*) $(SIFT_RS_LIB) $(SIFT_RS_SHIM) $(COMMON)/trapped.def $$(if $$(filter $$*,$$(AUTOSTUB)),$$(AUTOSTUB_INDEX))
	$(if $(filter $*,$(AUTOSTUB)),$(autolink),$(link))

# 2 GB and more each under TSan (up to 9 GB, core/f2/fsm), measured one at a time on the 16 GB runner of ci-san.yml: four of them at once were killed for
# memory there. The others stay under 2 GB, so -j4 of them and one of these at a time both fit
HEAVY    = agg/ht/core agg/par/sink_limit agg/spill \
           agg/star/exec bm25/analyze_huge bm25/doctext_window \
           bm25/step_safety \
           col/f2/compact/adopt col/f2/compact/hybrid_dict col/f2/del/delvec_big

compile: $(addprefix $(B)/,$(addsuffix .o,$(TESTS) $(BENCHES)))

test:
	@$(MAKE) check-light; rc=$$?; $(MAKE) check-heavy && exit $$rc

check-light: $(addprefix check-,$(filter-out $(HEAVY),$(TESTS)))

check-heavy: $(addprefix $(B)/,$(HEAVY))
	@rc=0; for t in $(HEAVY); do $(MAKE) -s check-$$t || rc=1; done; exit $$rc

$(addprefix check-,$(TESTS)): check-%: $(B)/%
	@echo "== $(MODE) $*"; $(ENV_$(MODE)) $(TIMEOUT) $< || { echo "FAILED $(MODE) $*"; exit 1; }

run-%:
	$(MAKE) -k -O MODE=$* test

asan: run-asan
tsan: run-tsan

bench: $(addprefix $(B)/,$(BENCHES))
	@for b in $(BENCHES); do $(FLOCK) $(B)/$$b || exit 1; done

clean:
	rm -rf $(OUT)

-include $(shell find $(B) -name '*.d' 2>/dev/null)

.DELETE_ON_ERROR:
.SECONDARY:
.PHONY: all test check-light check-heavy $(addprefix check-,$(TESTS)) run-% asan tsan bench clean
