#ifndef SIFT_BOUNDS_H
#define SIFT_BOUNDS_H

#include <stdbool.h>
#include <stdint.h>
#include "core/bounds_gen.h"

typedef enum SiftPhaseId
{
#define X(key, ...) SIFT_PHASE_##key,
	SIFT_OPERATIONS(X)
#undef X
	SIFT_PHASE_COUNT
} SiftPhaseId;

typedef enum SiftResourceId
{
#define X(key, ...) SIFT_RESOURCE_##key,
	SIFT_RESOURCES(X)
#undef X
	SIFT_RESOURCE_COUNT
} SiftResourceId;

#define X(key, phase, unit, ...) SIFT_TYPED_##key##_##unit = SIFT_RESOURCE_##key,
enum
{
	SIFT_RESOURCES(X)
};
#undef X

#define sift_resource_id(phase, resource, unit) ((SiftResourceId) SIFT_TYPED_##phase##_##resource##_##unit)

#ifdef SIFT_TESTING
extern uint64_t sift_backend_visits[SIFT_RESOURCE_COUNT];
#define sift_phase_visit(id) ((void) ++sift_backend_visits[id])
#else
#define sift_phase_visit(id) ((void) 0)
#endif

typedef struct SiftBoundValue
{
	uint64_t	value;
	bool		known;
} SiftBoundValue;

typedef struct SiftPhaseInputs
{
#define X(name) SiftBoundValue name;
	SIFT_BOUND_INPUTS(X)
#undef X
#define X(name) SiftBoundValue lim_##name;
	SIFT_BOUND_LIMITS(X)
#undef X
} SiftPhaseInputs;

static inline SiftBoundValue
sift_bound_value(uint64_t value)
{
	return (SiftBoundValue) {value, true};
}

static inline SiftBoundValue
sift_bound_unknown(void)
{
	return (SiftBoundValue) {0, false};
}

#define SIFT_BOUND_BINARY(op, valid, result) \
static inline SiftBoundValue \
sift_bound_##op(SiftBoundValue left, SiftBoundValue right) \
{ \
	const uint64_t a = left.value, b = right.value; \
	return left.known && right.known && (valid) ? sift_bound_value(result) : sift_bound_unknown(); \
}

SIFT_BOUND_BINARY(add, b <= UINT64_MAX - a, a + b)
SIFT_BOUND_BINARY(sub, a >= b, a - b)
SIFT_BOUND_BINARY(mul, b == 0 || a <= UINT64_MAX / b, a * b)
SIFT_BOUND_BINARY(min, true, a < b ? a : b)
SIFT_BOUND_BINARY(max, true, a > b ? a : b)
SIFT_BOUND_BINARY(floor_div, b != 0, a / b)
SIFT_BOUND_BINARY(ceil_div, b != 0, a / b + (a % b != 0))
#undef SIFT_BOUND_BINARY

static inline SiftBoundValue
sift_bound_if_positive(SiftBoundValue input, SiftBoundValue result)
{
	return input.known && input.value ? result : input;
}

static inline SiftBoundValue
sift_bound_align(SiftBoundValue input, SiftBoundValue alignment)
{
	return sift_bound_mul(sift_bound_ceil_div(input, alignment), alignment);
}

static inline SiftBoundValue
sift_bound_ceil_log(SiftBoundValue input, SiftBoundValue base)
{
	uint64_t	depth = 0;

	if (!input.known || !base.known || base.value < 2)
		return sift_bound_unknown();
	while (input.value > 1)
	{
		input = sift_bound_ceil_div(input, base);
		depth++;
	}
	return sift_bound_value(depth);
}

extern SiftPhaseInputs sift_phase_inputs(void);
extern SiftBoundValue sift_resource_bound(SiftResourceId id, const SiftPhaseInputs *in);

#endif
