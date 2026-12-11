#ifndef SIFT_F2_BUILD_SPAN_H
#define SIFT_F2_BUILD_SPAN_H

#include "col/granule/granule.h"

typedef struct SiftBuildSpan
{
	uint64 first;
	uint64 end;
} SiftBuildSpan;

static inline SiftBuildSpan
sift_build_span(uint64 total, int participant, int participants)
{
	const uint64 size = total / participants;
	const uint64 extra = total % participants;
	const uint64 first = size * participant + Min(extra, (uint64) participant);

	return (SiftBuildSpan) {first, first + size + (participant < extra)};
}

static inline uint64
sift_build_span_fill(const uint64 *loads, int participants, uint64 level)
{
	uint64 granules = 0;

	for (int p = 0; p < participants; p++)
		granules += level > loads[p] ? level - loads[p] : 0;
	return granules;
}

/* The share of who in total granules when each participant fills from the loads it already holds up to one common level */
static inline SiftBuildSpan
sift_build_span_level(uint64 total, const uint64 *loads, int who, int participants)
{
	uint64 lo = 0;
	uint64 hi = loads[0] + total;
	SiftBuildSpan span = {0, 0};

	while (lo < hi)
	{
		const uint64 mid = lo + (hi - lo) / 2;

		if (sift_build_span_fill(loads, participants, mid) >= total)
			hi = mid;
		else
			lo = mid + 1;
	}

	uint64 extra = lo == 0 ? 0 : total - sift_build_span_fill(loads, participants, lo - 1);

	for (int p = 0; p <= who; p++)
	{
		uint64 n = lo > 0 && lo - 1 > loads[p] ? lo - 1 - loads[p] : 0;

		if (extra > 0 && loads[p] < lo)
		{
			n++;
			extra--;
		}
		span = (SiftBuildSpan) {span.end, span.end + n};
	}
	return span;
}

static inline uint32
sift_build_span_end(const SiftGranuleDesc *dir, uint32 first, uint32 end, uint64 budget)
{
	uint64 bytes = dir[first].data_len;
	uint32 g = first + 1;

	while (g < end && bytes + dir[g].data_len <= budget)
		bytes += dir[g++].data_len;
	return g;
}

#endif
