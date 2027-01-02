# SQLite loadable extension around the portable pg_sift sources.
#   nice make -j4                builds build/sift.so (load with .load build/sift); SIFT_VERSION=x.y.z overrides the version in VERSION
#   make test                    ./test.sh
#   make col-smoke              runs the Rust codec round-trip tests (sift-codec chunk_codec)
#   make isa-check               no POPCNT or vector instruction outside the AVX2/AVX-512 objects (the baseline runs on any x86-64)
#   make SIMD=none B=build-scalar   no vector code at all (the vector levels dispatch to the scalar tables): the compile-time scalar build
#   make asan | tsan | tsan-run  sanitizer builds (build-asan/, build-tsan/); tsan-run also runs tests/stress.py on the TSan build
#   make span-test               the safe Rust span/varint tests (sift-sqlite --test span); span-test-asan runs the same
#   make hybrid-test             the safe Rust hybrid chooser tests (sift-cost --test cost_engine_behavior)
#   make topk-floor-test         the safe Rust top-k floor tests (sift-bm25 --lib topk)
#   make cross-aarch64           compiles everything for aarch64 with clang (no execution)
SIFT_ROOT := ..
INC := ../include
include ../scripts/build/flags.mk
B ?= build
SIFT_SRCDIR := $(abspath ..)
SIFT_OUT := $(abspath $(B))
SIFT_RUST_HOST_FEATURE := extension
SIFT_RUST_CRATE := sift-sqlite
SIFT_RUST_ARCHIVE := libsift_sqlite.a
include ../scripts/build/rust.mk
.DEFAULT_GOAL := all
# The release version: the repository tag without the "v" (scripts/package/sqlite.sh checks that VERSION matches the tag)
SIFT_VERSION ?= $(shell cat VERSION)
CC ?= cc
include ../scripts/build/ccache.mk
OPT ?= -O2
ARCH := $(firstword $(subst -, ,$(shell $(CC) -dumpmachine)))
SIMD ?= auto
# SIFT_ISA: the portable baseline (x86-64, or armv8-a on Linux), SIMD kernels opt in per function (see src/core/cpu.h); -ffp-contract=off keeps scores
# bit-identical. On AArch64 NEON is the vector level and the x86 vector files are left out; other architectures have no vector kernels (SIMD=none): the vector
# levels dispatch to the scalar tables, and the x86 CPU probes of bm25/bitmap/bitmap.c answer "no"
ifeq ($(ARCH),x86_64)
ISA := -march=x86-64 -mtune=generic
else ifeq ($(ARCH),aarch64)
ISA := $(if $(filter Linux,$(shell uname -s)),-march=armv8-a -mtune=generic)
else
SIMD := none
CPUPROBE := '-D__builtin_cpu_init()=' '-D__builtin_cpu_supports(x)=0'
endif
ifeq ($(SIMD),none)
EXTRA += -DSQ_SIMD_NONE -DSIFT_FMV_DISABLE=1
ALIASES := -Dsift_kern_avx2=sift_kern_scalar -Dsift_kern_avx512=sift_kern_scalar -Dsift_kernels_avx2=sift_kernels_scalar \
	-Dsift_kernels_avx2_nopdep=sift_kernels_scalar -Dsift_kernels_avx512=sift_kernels_scalar $(CPUPROBE)
endif
CFLAGS += $(OPT) -g -ffp-contract=off -fwrapv -fno-strict-aliasing -fPIC -Wall -Werror -Wno-misleading-indentation \
	-Wno-unused-function -Wno-declaration-after-statement -MMD -MP -MQ $@ -D_GNU_SOURCE $(SIFT_PREFIX_MAP) '-DSQ_VERSION="$(SIFT_VERSION)"' $(ISA) $(SIFT_FMV_CPPFLAGS) $(EXTRA) -DSIFT_HOST_SQLITE -Ihost $(SIFT_PORTABLE_INC) -I.. -I.
LDLIBS := -lm -lpthread
ifeq ($(shell uname -s),Linux)
SIFT_RS_LINK_FLAGS += -Wl,--gc-sections
else ifeq ($(shell uname -s),Darwin)
SIFT_RS_LINK_FLAGS += -Wl,-dead_strip
endif

override CC := $(SIFT_CCACHE_CC)$(CC)

OWN := host/core host/container store dir stream build merge vtab content cursor write auxfn auxfn_facets pscan init
OBJS := $(addprefix $(B)/,$(addsuffix .o,$(OWN)))

all: $(B)/sift.so

$(B)/sift.so: $(OBJS) $(SIFT_RS_LIB)
	$(CC) -shared $(EXTRA) -o $@ $(OBJS) $(SIFT_RS_LIB) $(SIFT_RS_LINK_FLAGS) $(LDLIBS)

# sift_version() reports it: rebuild init.o when it changes
$(B)/gen/version: FORCE | $(B)/gen
	@echo '$(SIFT_VERSION)' | cmp -s - $@ || echo '$(SIFT_VERSION)' > $@
$(B)/init.o: $(B)/gen/version
FORCE:

$(B)/%.o: %.c | $(B)
	@mkdir -p $(@D)
	$(CC) $(CFLAGS) -c -o $@ $<

$(B) $(B)/gen:
	mkdir -p $@

check test: all
	./test.sh

# The fallback path must run on any x86-64: outside the AVX2 and AVX-512 objects there is no POPCNT or 256/512-bit instruction, and
# nothing links libgcc's __popcountdi2 (a distribution may build it with POPCNT). Release builds run this (scripts/package/sqlite.sh).
isa-check: all
	@sh ../scripts/build/port-isa.sh $(B)/sift.so $$(find $(B) -path $(B)/cargo -prune -o -name '*.o' -print)

CARGO_TEST := $(CARGO) test --manifest-path $(SIFT_RUST_DIR)/Cargo.toml --target-dir $(SIFT_CARGO_TARGET) --locked

col-smoke:
	$(CARGO_TEST) -p sift-codec --test chunk_codec

span-test span-test-asan:
	$(CARGO_TEST) -p sift-sqlite --test span

hash-test limit-test:
	$(CARGO_TEST) -p sift-sqlite --test core_checks

hybrid-test hybrid-test-asan:
	$(CARGO_TEST) -p sift-cost --test cost_engine_behavior

topk-floor-test topk-floor-test-asan:
	$(CARGO_TEST) -p sift-bm25 --lib topk

tidbridge-test:
	$(CARGO_TEST) -p sift-col-am --test core_algorithms

asan:
	$(MAKE) B=build-asan EXTRA="-fsanitize=address,undefined -fno-omit-frame-pointer -fno-sanitize-recover=undefined -fno-sanitize=nonnull-attribute" OPT=-O1 build-asan/sift.so

tsan:
	$(MAKE) B=build-tsan SIFT_RUST_TSAN=1 EXTRA="-fsanitize=thread -fno-omit-frame-pointer" OPT=-O1 build-tsan/sift.so

# the stress test on the TSan build: separate connections, one shared connection, with and without parallel scans (2 at a time)
tsan-run: tsan
	@tsan_run() { TSAN_OPTIONS="exitcode=66" LD_PRELOAD="$$($(CC) -print-file-name=libtsan.so)" SIFT_EXT="$$PWD/build-tsan/sift" python3 -I tests/stress.py -s 10 $$1; }; \
	tsan_run "-r 4" & p1=$$!; tsan_run "-c -r 4" & p2=$$!; wait $$p1 && wait $$p2 || exit 1; \
	tsan_run "-r 3 -p 3" & p1=$$!; tsan_run "-c -r 3 -p 3" & p2=$$!; wait $$p1 && wait $$p2

# Without an aarch64 sysroot the build machine's x86-64 glibc headers stand in: bits/floatn.h is skipped and bits/wordsize.h and bits/pthreadtypes-arch.h are
# replaced by LP64 ones (generated), so only the types and the code are checked, nothing is linked or run.
cross-aarch64:
	mkdir -p build-aarch64/gen/inc/bits
	printf '#define __WORDSIZE 64\n#define __WORDSIZE_TIME64_COMPAT32 1\n#define __SYSCALL_WORDSIZE 64\n' > build-aarch64/gen/inc/bits/wordsize.h
	sed 's/__attribute__ ((__regparm__ (1)))//' /usr/include/bits/pthreadtypes-arch.h > build-aarch64/gen/inc/bits/pthreadtypes-arch.h
	$(MAKE) B=build-aarch64 CC="clang --target=aarch64-linux-gnu" EXTRA="-fsyntax-only -Wno-unused-command-line-argument -D_BITS_FLOATN_H -isystem build-aarch64/gen/inc" cross-objs

cross-objs: $(OBJS)

clean:
	rm -rf build build-asan build-tsan build-scalar build-aarch64

-include $(wildcard $(B)/*.d $(B)/*/*.d $(B)/*/*/*.d $(B)/*/*/*/*.d)

.PHONY: FORCE all check test col-smoke isa-check clean asan tsan tsan-run cross-aarch64 cross-objs span-test span-test-asan hash-test hybrid-test hybrid-test-asan topk-floor-test topk-floor-test-asan limit-test tidbridge-test
