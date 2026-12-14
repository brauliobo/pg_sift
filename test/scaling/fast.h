#ifndef SIFT_SCALING_FAST_H
#define SIFT_SCALING_FAST_H

#include "op_counters.h"
#include "core/steps.h"

#define FAST_CASE(id, target) \
	const ScalingCase case_##id = { \
		.name = #id, .under_test = target, .n_small = 256, .factor = 4, .run = run_##id, \
		GATES({OP_STEPS, 6.0, NULL}), \
	}

#define REQUIRE(expr) do { if (!(expr)) abort(); } while (0)

#endif
