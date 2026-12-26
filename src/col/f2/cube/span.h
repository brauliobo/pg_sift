/*
 * col/f2/cube/span.h - the time spans of scope reads (SiftScopeSpan, col/f2/cube/meta.h) as month ranges and zone tests
 */
#ifndef SIFT_COL_SCOPE_SPAN_H
#define SIFT_COL_SCOPE_SPAN_H

#include "col/f2/cube/meta.h"

/* Every time before end is before hi: an end of PG_INT64_MAX, that of the month or the year of +infinity, holds +infinity too, which no bound below it holds */
static inline bool
sift_scope_ends_by(int64 end, int64 hi)
{
	return end < PG_INT64_MAX && end <= hi;
}

#endif							/* SIFT_COL_SCOPE_SPAN_H */
