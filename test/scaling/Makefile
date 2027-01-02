# The deterministic scaling gate of the data structures (runner.c). The code under test, the Rust crates and the C sources of HOSTSRC, is compiled with the coverage
# instrumentation that op_counters.h reads; SAN=1 adds AddressSanitizer and UBSan. `make -C test/scaling run`, `run SAN=1`, `negative`.
include ../common/rules.mk
OUT     ?= /tmp/sift-scaling-c$(if $(SAN),-san)
SIFT_TESTING := 1
CARGO_TARGET_DIR := $(OUT)/cargo
SIFT_RS_PREBUILT :=
$(eval $(call sift_rs_harness,$(OUT),host-pg))
$(eval $(call sift_host_pg_archive,$(OUT),$(OUT)/pg))
# a build of one use, inside the scratch of a CI job: no incremental state
export CARGO_PROFILE_SIFT_OPT_INCREMENTAL := false
unexport RUSTC_WRAPPER
export RUSTC_WORKSPACE_WRAPPER := $(abspath rustc-sancov.sh)
export RUSTC_SANCOV := -Cpasses=sancov-module -Cllvm-args=-sanitizer-coverage-level=3 -Cllvm-args=-sanitizer-coverage-trace-pc -Cllvm-args=-sanitizer-coverage-trace-compares
SHELL    = bash
COV      = -fsanitize-coverage=trace-pc,trace-cmp
SANFLAGS = $(if $(SAN),$(SAN_ASAN))
CFLAGS   = -std=gnu11 -fno-pie -O2 -g $(GC_CFLAGS) $(SIFT_PREFIX_MAP) -U_FORTIFY_SOURCE -D_FORTIFY_SOURCE=0 -fno-builtin-memcpy -fno-builtin-memmove -Wall -Werror -MMD -MP -Wno-unused-parameter -Wno-sign-compare -I. $(SIFT_INC) $(SIFT_TEST_INC) -I$(PGINC) -D_GNU_SOURCE $(SANFLAGS)
LDFLAGS  = $(SANFLAGS) -no-pie -Wl,--gc-sections -Wl,--allow-multiple-definition -Wl,--wrap=memcpy,--wrap=memmove -Wl,--unresolved-symbols=ignore-all
HOST_CFLAGS = -std=gnu17 -g -O2 $(GC_CFLAGS) $(SIFT_PREFIX_MAP) -Wall -Werror -pthread -I$(OUT) $(SIFT_INC) $(SIFT_TEST_INC) -I$(PGINC) $(SIFT_PGCPP) \
           -DSIFT_HAVE_LZ4 -DSIFT_HAVE_ZSTD -DSIFT_TESTING $(SANFLAGS)
LDLIBS   = $(PGLIBS) -lzstd -llz4 -lm -lpthread $(SIFT_RS_LINK_FLAGS)

include cases.mk

HARNESS  = $(OUT)/runner.o $(OUT)/op_counters.o $(OUT)/pg_shim_ops.o
INSTR    = $(patsubst %.c,$(OUT)/%.o,$(CASES)) $(patsubst $(ROOT)/sqlite/host/%.c,$(OUT)/host/%.o,$(HOSTSRC))

all: $(OUT)/check_scaling_c
$(OUT)/cases/cache_eviction.o: CFLAGS += -DSIFT_TESTING
$(SIFT_RS_SHIM): SIFT_RS_SHIM_CFLAGS += $(SANFLAGS)

# the link leaves the symbols of the server unresolved (a case never reaches them), so a coverage hook that op_counters.c lacks would be called at address 0: it is checked here
$(OUT)/check_scaling_c: $(HARNESS) $(INSTR) $(SIFT_RS_LIB) $(SIFT_RS_SHIM) $(HOST_PG_LIB)
	@missing=$$(comm -23 <(nm -u $(INSTR) $(SIFT_RS_LIB) 2>/dev/null | awk '/__sanitizer_cov/ {print $$2}' | sort -u) <(nm --defined-only $(OUT)/op_counters.o | awk '{print $$3}' | sort -u)); \
	  [ -z "$$missing" ] || { echo "op_counters.c does not define: $$missing"; exit 1; }
	@$(CC) -o $@ $(HARNESS) $(INSTR) $(RS_GROUP) $(LDFLAGS) $(LDLIBS)
	@missing=$$(comm -23 <(nm -u $(INSTR) 2>/dev/null | awk '/ sift_/ {print $$2}' | sort -u) <(nm --defined-only $@ 2>/dev/null | awk '{print $$3}' | sort -u)); \
	  [ -z "$$missing" ] || { rm -f $@; echo "check_scaling_c does not define: $$missing"; exit 1; }

$(HARNESS): $(OUT)/%.o: %.c op_counters.h cases.h
	@mkdir -p $(@D)
	@echo CC $<
	@$(CCACHE) $(CC) $(CFLAGS) -c -o $@ $<

$(patsubst %.c,$(OUT)/%.o,$(CASES)): $(OUT)/%.o: %.c op_counters.h
	@mkdir -p $(@D)
	@echo CC $< '(instrumented)'
	@$(CCACHE) $(CC) $(CFLAGS) $(COV) -c -o $@ $<

# the server leaves the crates call, as the unit harness builds them: not counted
$(OUT)/pg/postgres/rt/guard.o: HOST_CFLAGS += -fexceptions
$(HOST_PG_OBJS): $(OUT)/pg/%.o: $(ROOT)/%.c | $(OUT)/core/code_id.h
	@mkdir -p $(@D)
	@echo CC $<
	@$(CCACHE) $(CC) $(HOST_CFLAGS) -c -o $@ $<

$(OUT)/core/code_id.h:
	@mkdir -p $(@D)
	@printf '#define SIFT_CODE_ID "scaling"\n' > $@
	@printf '#define SIFT_BUILD_ID "scaling"\n' > $(@D)/build_id.h

$(OUT)/host/%.o: $(ROOT)/sqlite/host/%.c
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

$(OUT)/contracts $(OUT)/contracts-release: $(ROOT)/rust/crates/sift-host/src/bin/scaling_contracts.rs
	@mkdir -p $(@D)
	env -u RUSTC_WORKSPACE_WRAPPER cargo build --manifest-path $(ROOT)/rust/Cargo.toml -p sift-host --bin scaling_contracts --target-dir $(OUT)/contracts-cargo $(if $(filter %-release,$@),--release)
	cp $(OUT)/contracts-cargo/$(if $(filter %-release,$@),release,debug)/scaling_contracts $@

contracts: $(OUT)/contracts $(OUT)/contracts-release
	@$(OUT)/contracts
	@python3 -I contracts.py $(OUT)/contracts

.PHONY: contracts
