#ifndef SIFT_CORE_STEPS_H
#define SIFT_CORE_STEPS_H

#ifdef SIFT_TESTING
#include <stdint.h>
#include <stdlib.h>

#define SIFT_STEPS(X) \
	X(DICT_VICTIM_INSPECT) \
	X(GCACHE_VICTIM_INSPECT) \
	X(TRACKED_CONTEXT_LOOKUP) \
	X(TRACKED_CALLBACK_VISIT) \
	X(SCOPE_MAP_COMPARE) \
	X(LOCATE_RETRY) \
	X(UNIQUE_WARM_FP_PART) \
	X(UNIQUE_BUCKET_UNLINK)

typedef enum SiftStep
{
#define X(name) SIFT_STEP_##name,
	SIFT_STEPS(X)
#undef X
	SIFT_STEP_COUNT
} SiftStep;

extern uint64_t sift_steps[SIFT_STEP_COUNT];

#define SIFT_STEP(counter) ((void) ++sift_steps[SIFT_STEP_##counter])
#define SIFT_ASSERT_STEPS_LE(counter, bound) \
	((void) (sift_steps[SIFT_STEP_##counter] <= (uint64_t) (bound) ? 0 : (abort(), 0)))
#define SIFT_LINEAR_WALK(iter, max_expected) uint64_t iter = (max_expected)
#define SIFT_WALK_STEP(iter) ((void) ((iter)-- ? 0 : (abort(), 0)))
#else
#define SIFT_STEP(counter) ((void) 0)
#define SIFT_ASSERT_STEPS_LE(counter, bound) ((void) 0)
#define SIFT_LINEAR_WALK(iter, max_expected) ((void) 0)
#define SIFT_WALK_STEP(iter) ((void) 0)
#endif

#define SIFT_FIXED_WALK(iter, bound) SIFT_LINEAR_WALK(iter, bound)
#define SIFT_DISJOINT_WALK(iter, total) SIFT_LINEAR_WALK(iter, total)

#endif
