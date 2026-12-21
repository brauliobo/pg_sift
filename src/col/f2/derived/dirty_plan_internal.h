/*
 * col/f2/derived/dirty_plan_internal.h - internal helpers shared between
 * dirty_plan.c and dirty_plan_split.c.
 */
#ifndef SIFT_COL_F2_DERIVED_DIRTY_PLAN_INTERNAL_H
#define SIFT_COL_F2_DERIVED_DIRTY_PLAN_INTERNAL_H

#include "postgres.h"

#define PUSH_SPLIT(arr, n, cap, type, val) \
	do { \
		if ((n) == (cap)) { \
			(cap) = Max((cap) * 2, 16); \
			(arr) = (arr) ? repalloc_array((arr), type, (cap)) : palloc_array(type, (cap)); \
		} \
		(arr)[(n)++] = (val); \
	} while (0)

extern bool sift_derived_range_has_dirty(const uint64 *bits, uint32 start, uint32 span);
extern uint32 sift_derived_range_count_dirty(const uint64 *bits, uint32 start, uint32 span);

#endif
