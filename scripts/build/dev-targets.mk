# The developer targets beyond the build (the goals that build nothing, the suites run against the scripts/pgtest.sh cluster, isa-check, limits, gpu-shaders); included by the Makefile.

ifneq ($(filter $(SIFT_DEV_GOALS),$(MAKECMDGOALS)),)
.PHONY: $(SIFT_DEV_GOALS)
check:
	scripts/ci.sh quick
lint:
	scripts/lint.sh
dev-check:
	scripts/lint.sh complexity memory locks capacity file-size neutral format-isolation
check-scaling-ops:
	scripts/check/scaling-ops.sh
f2-perf-gate:
	scripts/run/f2-perf-gate.sh
# the static analysis of the C sources a change touches, from ANALYZE_BASE (scripts/check/analyze.sh), and that analysis with the structural checks and the sanitized unit tests
analyze:
	scripts/check/analyze.sh --diff $(ANALYZE_BASE)
memsafe-gate:
	scripts/run/memsafe-gate.sh $(ANALYZE_BASE)
pg-assert:
	nice scripts/build/pg-assert.sh $(if $(PG_ASSERT_MAJOR),--major $(PG_ASSERT_MAJOR))
pg-valgrind:
	nice scripts/build/pg-assert.sh --valgrind $(if $(PG_ASSERT_MAJOR),--major $(PG_ASSERT_MAJOR))
endif

# Suites beyond installcheck, run against the scripts/pgtest.sh cluster
# (install and start it first). scripts/ci.sh runs all of them.
.PHONY: isolationcheck tapcheck difftest fuzz soak gpu-shaders limits
isolationcheck:
	scripts/run/isolation.sh
tapcheck:
	scripts/run/tap.sh
difftest fuzz soak:
	scripts/run/$@.sh
# the x86-64 baseline of the objects and of pg_sift.so, by symbol (scripts/build/isa.sh)
.PHONY: isa-check
isa-check: all
	scripts/build/isa.sh
# docs/LIMITS.md from the registry in src/core/limits.h (scripts/gen/limits.sh --check proves it)
limits:
	scripts/gen/limits.sh

# Rebuilds src/agg/vk/spv.h from the shaders of src/agg/vk/shaders (needs glslc) and the Vulkan declarations from /usr/include/vulkan; commit the result.
gpu-shaders:
	scripts/gen/aggvk-spv.sh
	scripts/gen/aggvk-min.py
