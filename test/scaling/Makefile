# The deterministic scaling gate of the C data structures (runner.c). The sources under test are compiled with the coverage instrumentation that
# op_counters.h reads; SAN=1 adds AddressSanitizer and UBSan. `make -C test/scaling run`, `run SAN=1`, `negative`.
include ../common/rules.mk
OUT     ?= /tmp/sift-scaling-c$(if $(SAN),-san)
SIFT_TESTING := 1
$(eval $(call sift_rs_harness,$(OUT),host-pg))
SHELL    = bash
COV      = -fsanitize-coverage=trace-pc,trace-cmp
SANFLAGS = $(if $(SAN),$(SAN_ASAN))
CFLAGS   = -std=gnu11 -fno-pie -O2 -g $(GC_CFLAGS) $(SIFT_PREFIX_MAP) -U_FORTIFY_SOURCE -D_FORTIFY_SOURCE=0 -fno-builtin-memcpy -fno-builtin-memmove -Wall -Werror -MMD -MP -Wno-unused-parameter -Wno-sign-compare -I. $(SIFT_INC) -I$(PGINC) -D_GNU_SOURCE $(SANFLAGS)
LDFLAGS  = $(SANFLAGS) -no-pie -Wl,--gc-sections -Wl,--allow-multiple-definition -Wl,--wrap=memcpy,--wrap=memmove -Wl,--unresolved-symbols=ignore-all
LDLIBS   = -lzstd -llz4 -lm -lpthread $(SIFT_RS_LINK_FLAGS)

include cases.mk

HARNESS  = $(OUT)/runner.o $(OUT)/op_counters.o $(OUT)/pg_shim_ops.o
INSTR    = $(patsubst %.c,$(OUT)/%.o,$(CASES)) $(patsubst $(SRC)/%.c,$(OUT)/src/%.o,$(TARGETS)) $(patsubst $(SRC)/../sqlite/host/%.c,$(OUT)/host/%.o,$(HOSTSRC))

all: $(OUT)/check_scaling_c
$(OUT)/src/core/cache_slot.o $(OUT)/cases/cache_eviction.o: CFLAGS += -DSIFT_TESTING

# the link leaves the symbols of the server unresolved (a case never reaches them), so a coverage hook that op_counters.c lacks would be called at address 0: it is checked here
$(OUT)/check_scaling_c: $(HARNESS) $(INSTR) $(SIFT_RS_LIB) $(SIFT_RS_SHIM)
	@missing=$$(comm -23 <(nm -u $(INSTR) | awk '/__sanitizer_cov/ {print $$2}' | sort -u) <(nm --defined-only $(OUT)/op_counters.o | awk '{print $$3}' | sort -u)); \
	  [ -z "$$missing" ] || { echo "op_counters.c does not define: $$missing"; exit 1; }
	@$(CC) -o $@ $^ $(LDFLAGS) $(LDLIBS)

$(HARNESS): $(OUT)/%.o: %.c op_counters.h cases.h
	@mkdir -p $(@D)
	@echo CC $<
	@$(CCACHE) $(CC) $(CFLAGS) -c -o $@ $<

$(patsubst %.c,$(OUT)/%.o,$(CASES)): $(OUT)/%.o: %.c op_counters.h
	@mkdir -p $(@D)
	@echo CC $< '(instrumented)'
	@$(CCACHE) $(CC) $(CFLAGS) $(COV) -c -o $@ $<

$(OUT)/src/%.o: $(SRC)/%.c
	@mkdir -p $(@D)
	@echo CC $< '(instrumented)'
	@$(CCACHE) $(CC) $(CFLAGS) $(COV) -c -o $@ $<

$(OUT)/host/%.o: $(SRC)/../sqlite/host/%.c
	@mkdir -p $(@D)
	@echo CC $< '(instrumented)'
	@$(CCACHE) $(CC) $(CFLAGS) $(COV) -c -o $@ $<

run: $(OUT)/check_scaling_c
	$(OUT)/check_scaling_c

negative: $(OUT)/check_scaling_c
	$(OUT)/check_scaling_c --negative-test

clean:
	rm -rf /tmp/sift-scaling-c /tmp/sift-scaling-c-san

.PHONY: all run negative clean
-include $(HARNESS:.o=.d) $(INSTR:.o=.d)

$(OUT)/contracts $(OUT)/contracts-release: contracts.c $(SRC)/core/steps.h
	@mkdir -p $(@D)
	@$(CCACHE) $(CC) $(CFLAGS) $(if $(filter %/contracts,$@),-DSIFT_TESTING) -no-pie -o $@ $<

contracts: $(OUT)/contracts $(OUT)/contracts-release
	@nm $(OUT)/contracts | grep -q ' sift_steps$$'
	@! nm $(OUT)/contracts-release | grep -q ' sift_steps$$'
	@$(OUT)/contracts
	@python3 -I contracts.py $(OUT)/contracts

.PHONY: contracts
