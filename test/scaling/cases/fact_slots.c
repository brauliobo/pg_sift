/*
 * test/scaling/cases/fact_slots.c - col/f2/preagg/{v2,delta}.c: per-fact slot
 * lookup in row_fact_for() and sub_fact_for() must stay O(1) per element as
 * group count grows 32x at fixed element count (256x32 vs 8x1,024 = 8,192).
 */
#include "postgres.h"

#include <stdlib.h>
#include <string.h>

#include "col/granule/granule.h"
#include "col/f2/preagg/delta.h"
#include "col/f2/preagg/stats_test.h"
#include "col/f2/preagg/v2.h"
#include "col/f2/preagg/v2_soa.h"
#include "core/cachebudget.h"
#include "port/pg_crc32c.h"
#include "op_counters.h"

#ifdef SIFT_TESTING
SiftPreaggRefreshStats sift_preagg_refresh_stats;
#endif

#define FACT_SLOTS_ELEMS	8192U		/* the values a chunk of a granule holds */

extern void pg_shim_ops_reset(void);

static pg_crc32c
fact_crc32c(pg_crc32c crc, const void *data, size_t len)
{
	const uint8 *p = data;

	for (size_t i = 0; i < len; i++)
	{
		crc ^= p[i];
		for (int b = 0; b < 8; b++)
			crc = (crc >> 1) ^ (0x82F63B78U & -(crc & 1));
	}
	return crc;
}

pg_crc32c (*pg_comp_crc32c) (pg_crc32c crc, const void *data, size_t len) = fact_crc32c;

MemoryContext
AllocSetContextCreateInternal(MemoryContext parent, const char *name, Size minContextSize, Size initBlockSize, Size maxBlockSize)
{
	return parent;
}

void
MemoryContextReset(MemoryContext context)
{
}

void
MemoryContextDelete(MemoryContext context)
{
}

Size
MemoryContextMemAllocated(MemoryContext context, bool recurse)
{
	return 0;
}

/* The three columns through the writer and back: the view a delete delta reads its rows from */
static SiftGranuleView
fact_granule(const SiftColIn *cols, int nrows, StringInfo rec)
{
	uint64	   *tid = palloc((Size) nrows * sizeof(uint64));
	SiftGranuleIn in = {.nrows = nrows, .ncols = 3, .tid = tid, .cols = cols, .tier = SIFT_TIER_HOT_L0};
	SiftGranuleDesc desc;

	for (int r = 0; r < nrows; r++)
		tid[r] = (uint64) r + 1;
	initStringInfo(rec);
	desc = sift_granule_encode(rec, &in);
	pfree(tid);
	return sift_granule_open(NULL, rec->data, desc.data_len, &desc);
}

static void
require_ok(bool cond)
{
	if (!cond)
		abort();
}

static void
run_fact_slots(uint32_t ngroups)
{
	const int	nrows = (int) (FACT_SLOTS_ELEMS / ngroups);
	const int	nelems = nrows * (int) ngroups;
	uint32	   *eoff = malloc(((size_t) nrows + 1) * sizeof(uint32));
	int64	   *dim_vals = malloc((size_t) nelems * sizeof(int64));
	int64	   *meas_vals = malloc((size_t) nelems * sizeof(int64));
	int64	   *lens = malloc((size_t) nrows * sizeof(int64));
	uint16	   *del_rows = malloc((size_t) nrows * sizeof(uint16));
	SiftColIn	cols[3] = {
		{.kind = SIFT_CELL_INT, .hint = SIFT_CHINT_LIST, .i = lens, .eoff = eoff},
		{.kind = SIFT_CELL_INT, .hint = SIFT_CHINT_AUTO, .group1 = 1, .i = dim_vals},
		{.kind = SIFT_CELL_INT, .hint = SIFT_CHINT_AUTO, .group1 = 1, .i = meas_vals},
	};
	const SiftDictEnc *dicts[3] = {NULL, NULL, NULL};
	SiftPreaggPlan plan = {.ncubes = 1, .ncols = 3, .exempt = 1};
	SiftPreaggCubeDesc *cd = &plan.cube[0];
	SiftPreaggBuild *b;
	uint64		seclen = 0;
	char	   *sec;

	require_ok(eoff != NULL && lens != NULL && dim_vals != NULL && meas_vals != NULL && del_rows != NULL);
	require_ok(nelems == (int) FACT_SLOTS_ELEMS);
	*cd = (SiftPreaggCubeDesc) {
		.ndims = 1,
		.nmeasures = 1,
		.flags = SIFT_PCUBE_ELEMENTS | SIFT_PCUBE_LIST | SIFT_PCUBE_PER_FACT,
		.dim_leaf = {1},
		.dim_kind = {SIFT_PDIM_INT64},
		.meas_leaf = {2},
		.meas_kind = {SIFT_PMEAS_INT64},
		.max_groups_per_gran = 4096,
		.bin_meas = 1,
		.bin_cut = {2.0, 5.0},
	};
	for (int r = 0; r <= nrows; r++)
		eoff[r] = (uint32) (r * (int) ngroups);
	for (int r = 0; r < nrows; r++)
	{
		del_rows[r] = (uint16) r;
		lens[r] = ngroups;
		for (int g = 0; g < (int) ngroups; g++)
		{
			dim_vals[r * (int) ngroups + g] = g;
			meas_vals[r * (int) ngroups + g] = (r + g) % 7;
		}
	}

	b = sift_preagg_v2_begin(&plan, 1, NULL);
	OP_BEGIN();
	require_ok(sift_preagg_v2_add_granule(b, 0, cols, nrows, dicts, UINT64CONST(64) << 20));
	OP_END();
	sec = sift_preagg_v2_finish(b, &seclen);

	{
		const SiftPreaggSecHdr *hdr = (const SiftPreaggSecHdr *) sec;
		const SiftPreaggCubeDesc *scd = (const SiftPreaggCubeDesc *) (sec + hdr->cubes_off);
		const uint32 *pf = (const uint32 *) (sec + scd->gran_dir_off);
		SiftPreaggGran gran = {0};
		StringInfoData rec;
		SiftGranuleView view = fact_granule(cols, nrows, &rec);
		SiftPreaggReads reads = {.meas = 1, .minmax = 0, .float_sum = 1, .dist = 0, .per_fact = true};
		const SiftPreaggGroupHdr *g0;

		if (sift_preagg_version_is_soa(hdr->version))
			require_ok(sift_preagg_soa_gran_unpack_projected(scd, sec + scd->cells_off + pf[0], pf[1] - pf[0],
															 NULL, &gran.cells, NULL, &gran.ncells, NULL));
		else
			require_ok(sift_preagg_gran_unpack(scd, sec + scd->cells_off + pf[0], pf[1] - pf[0], &gran.cells, &gran.ncells));
		require_ok(gran.ncells == ngroups);
		g0 = sift_pag_group(scd, gran.cells, 0);
		require_ok(*sift_pag_fact_count(scd, g0) == (uint64) nrows);
		require_ok(sift_pag_fact_meas(scd, g0, 0)->count_nonnull == (uint64) nrows);

		OP_BEGIN();
		require_ok(sift_preagg_v2_subtract(scd, &gran, &view, del_rows, (uint16) nrows, &reads));
		OP_END();

		for (uint32 g = 0; g < ngroups; g++)
		{
			const SiftPreaggGroupHdr *cg = sift_pag_group(scd, gran.cells, g);

			require_ok(cg->row_count == 0);
			require_ok(*sift_pag_fact_count(scd, cg) == 0);
			require_ok(sift_pag_fact_meas(scd, cg, 0)->count_nonnull == 0);
		}
		pfree(gran.cells);
	}

	pfree(sec);
	pg_shim_ops_reset();
	free(del_rows);
	free(lens);
	free(meas_vals);
	free(dim_vals);
	free(eoff);
}

const ScalingCase case_fact_slots = {
	.name = "fact_slots",
	.under_test = "col/f2/preagg/{v2,delta}.c row_fact_for/sub_fact_for (256x32 vs 8x1024)",
	.n_small = 32,
	.factor = 32,
	.run = run_fact_slots,
	GATES({OP_STEPS, 1.5, NULL}, {OP_CMPS, 1.5, NULL}),
};
