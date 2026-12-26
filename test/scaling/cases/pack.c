/*
 * test/scaling/cases/pack.c - f2/manifest/journal_pack.rs: first fit decreasing of the small parts of a partition into the pages that hold them.
 */
#include "postgres.h"

#include <stdlib.h>

#include "op_counters.h"

extern int32 sift_rs_pack_assign_bins(const uint16 *lens, int32 n, int32 *out_bins);

static int
len_desc(const void *a, const void *b)
{
	return (int) *(const uint16 *) b - (int) *(const uint16 *) a;
}

static void
run_pack(uint32_t n)
{
	uint16	   *lens = calloc(n, sizeof(uint16));
	int32	   *bins = calloc(n, sizeof(int32));
	int			nbins;

	for (uint32_t i = 0; i < n; i++)
		lens[i] = (uint16) (300 + (uint64_t) i * 2654435761u % 3000);
	qsort(lens, n, sizeof(uint16), len_desc);
	OP_BEGIN();
	nbins = sift_rs_pack_assign_bins(lens, (int32) n, bins);
	OP_END();
	if (nbins == 0)
		abort();
	free(lens);
	free(bins);
}

const ScalingCase case_pack = {
	.name = "pack_ffd", .under_test = "f2/manifest/journal_pack.rs sift_rs_pack_assign_bins, candidates x8", .n_small = 512, .factor = 8, .run = run_pack,
	GATES({OP_STEPS, 11.5, NULL}),
};
