/*
 * agg/star/int.h - internal helpers shared by agg/star/exec.c, agg/star/probe.c, and agg/star/row.c.
 */
#ifndef SIFT_AGG_STAR_INT_H
#define SIFT_AGG_STAR_INT_H

#include "core/host.h"
#include "core/scan_types.h"

#include "datatype/timestamp.h"
#include "utils/date.h"

#include "agg/star/dense.h"

static inline int64
sift_star_date_to_ts_key(int32 d)
{
	if (d == DATEVAL_NOBEGIN)
		return DT_NOBEGIN;
	if (d == DATEVAL_NOEND)
		return DT_NOEND;
	if (d < DATETIME_MIN_JULIAN - POSTGRES_EPOCH_JDATE || d >= TIMESTAMP_END_JULIAN - POSTGRES_EPOCH_JDATE)
		return END_TIMESTAMP;
	return (int64) d * USECS_PER_DAY;
}

static inline uint64
sift_star_mix64(uint64 x)
{
	x += UINT64CONST(0x9e3779b97f4a7c15);
	x = (x ^ (x >> 30)) * UINT64CONST(0xbf58476d1ce4e5b9);
	x = (x ^ (x >> 27)) * UINT64CONST(0x94d049bb133111eb);
	return x ^ (x >> 31);
}

static inline uint64
sift_star_hash_bytes64(const char *p, uint32 n)
{
	uint64		h = UINT64CONST(1469598103934665603);

	for (uint32 i = 0; i < n; i++)
		h = (h ^ (uint8) p[i]) * UINT64CONST(1099511628211);
	return sift_star_mix64(h);
}

#endif							/* SIFT_AGG_STAR_INT_H */
