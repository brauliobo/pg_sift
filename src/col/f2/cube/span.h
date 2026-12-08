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

/* The span of the months first..last: the month of +infinity ends open */
static inline SiftScopeSpan
sift_scope_span_months(int32 first, int32 last)
{
	return (SiftScopeSpan) {.lo = sift_scope_month_first(first),.hi = sift_scope_month_end(last),.hi_open = last >= sift_scope_month_of(PG_INT64_MAX)};
}

/* A row of time (NULL when time_null) is in the span */
static inline bool
sift_scope_span_has(const SiftScopeSpan *s, int64 time, bool time_null)
{
	return s->all || (!time_null && time >= s->lo && (s->hi_open || time < s->hi));
}

/* A zone of times [min, max] may hold a row of the span */
static inline bool
sift_scope_span_meets(const SiftScopeSpan *s, int64 min, int64 max)
{
	return s->all || (max >= s->lo && (s->hi_open || min < s->hi));
}

/* The month of the last time a bounded span holds */
static inline int32
sift_scope_span_last_month(const SiftScopeSpan *s)
{
	return sift_scope_month_of(s->hi_open ? PG_INT64_MAX : s->hi - 1);
}

/* The span holds every time of the months first..last */
static inline bool
sift_scope_span_holds_months(const SiftScopeSpan *s, int32 first, int32 last)
{
	return s->all || (s->lo <= sift_scope_month_first(first) && (s->hi_open || sift_scope_ends_by(sift_scope_month_end(last), s->hi)));
}

#endif							/* SIFT_COL_SCOPE_SPAN_H */
