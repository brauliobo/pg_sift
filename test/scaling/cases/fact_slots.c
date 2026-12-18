/*
 * test/scaling/cases/fact_slots.c - col/f2/preagg/{v2,delta}.c: per-fact slot
 * lookup in row_fact_for() and sub_fact_for() must stay O(1) per element as
 * group count grows 32x at fixed element count (256x128 vs 8x4,096 = 32,768).
 */
#include "postgres.h"

#include <stdlib.h>
#include <string.h>

#include "col/f2/preagg/delta.h"
#include "col/f2/preagg/v2.h"
#include "col/f2/preagg/v2_soa.h"
#include "core/cachebudget.h"
#include "port/pg_crc32c.h"
#include "op_counters.h"

#define FACT_SLOTS_ELEMS	32768U

typedef struct FactNode
{
	struct FactNode *prev;
	struct FactNode *next;
	_Alignas(max_align_t) char data[];
} FactNode;

static FactNode *fact_live;

static void *
fact_alloc_track(Size size, bool zero)
{
	FactNode   *n = zero ? palloc0(sizeof(FactNode) + size) : palloc(sizeof(FactNode) + size);

	n->prev = NULL;
	n->next = fact_live;
	if (fact_live != NULL)
		fact_live->prev = n;
	fact_live = n;
	return n->data;
}

void	   *fact_palloc(Size size);
void	   *fact_palloc0(Size size);
void	   *fact_palloc_mul(Size a, Size b);
void	   *fact_palloc0_mul(Size a, Size b);
void	   *fact_repalloc(void *ptr, Size size);
void		fact_pfree(void *ptr);
void	   *fact_mcxt_alloc(MemoryContext cxt, Size size);
void	   *fact_mcxt_alloc0(MemoryContext cxt, Size size);

void *
fact_palloc(Size size)
{
	return fact_alloc_track(size, false);
}

void *
fact_palloc0(Size size)
{
	return fact_alloc_track(size, true);
}

void *
fact_palloc_mul(Size a, Size b)
{
	return fact_alloc_track(a * b, false);
}

void *
fact_palloc0_mul(Size a, Size b)
{
	return fact_alloc_track(a * b, true);
}

void *
fact_mcxt_alloc(MemoryContext cxt, Size size)
{
	return fact_alloc_track(size, false);
}

void *
fact_mcxt_alloc0(MemoryContext cxt, Size size)
{
	return fact_alloc_track(size, true);
}

void *
fact_repalloc(void *ptr, Size size)
{
	FactNode   *old = (FactNode *) ((char *) ptr - offsetof(FactNode, data));
	FactNode   *prev = old->prev;
	FactNode   *next = old->next;
	FactNode   *n = repalloc(old, sizeof(FactNode) + size);

	n->prev = prev;
	n->next = next;
	if (prev != NULL)
		prev->next = n;
	else
		fact_live = n;
	if (next != NULL)
		next->prev = n;
	return n->data;
}

void
fact_pfree(void *ptr)
{
	FactNode   *n;

	if (ptr == NULL)
		return;
	n = (FactNode *) ((char *) ptr - offsetof(FactNode, data));
	if (n->prev != NULL)
		n->prev->next = n->next;
	else
		fact_live = n->next;
	if (n->next != NULL)
		n->next->prev = n->prev;
	pfree(n);
}

static void
fact_arena_reset(void)
{
	while (fact_live != NULL)
	{
		FactNode   *next = fact_live->next;

		pfree(fact_live);
		fact_live = next;
	}
}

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
sift_mem_allocset_create(MemoryContext parent, const char *name)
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

void *
MemoryContextAllocHuge(MemoryContext context, Size size)
{
	return fact_palloc(size);
}

void *
repalloc_huge(void *pointer, Size size)
{
	return fact_repalloc(pointer, size);
}

void *
repalloc0(void *pointer, Size oldsize, Size size)
{
	char	   *p = fact_repalloc(pointer, size);

	if (size > oldsize)
		memset(p + oldsize, 0, size - oldsize);
	return p;
}

void *
repalloc_mul(void *pointer, Size a, Size b)
{
	return fact_repalloc(pointer, a * b);
}

typedef struct MockFactGranule
{
	uint32	   *offsets;
	int64	   *dim_vals;
	int64	   *meas_vals;
	int			nelems;
} MockFactGranule;

static MockFactGranule mock_fact_gran;

bool
sift_granule_array_layout(const SiftGranuleView *v, int col, SiftArrayLayout *out)
{
	memset(out, 0, sizeof(*out));
	out->offsets = mock_fact_gran.offsets;
	return true;
}

int
sift_granule_chunk_len(const SiftGranuleView *v, int col)
{
	return mock_fact_gran.nelems;
}

void
sift_granule_point_ints(const SiftGranuleView *v, int col, const uint16 *rows, uint16 nrows, int64 *out, bool *isnull)
{
	const int64 *src = col == 1 ? mock_fact_gran.dim_vals : mock_fact_gran.meas_vals;

	for (uint16 i = 0; i < nrows; i++)
	{
		out[i] = src[rows[i]];
		isnull[i] = false;
	}
}

void
sift_granule_ints(const SiftGranuleView *v, int col, int64 *out, bool *isnull)
{
	const int64 *src = col == 1 ? mock_fact_gran.dim_vals : mock_fact_gran.meas_vals;

	memcpy(out, src, (size_t) mock_fact_gran.nelems * sizeof(int64));
	memset(isnull, 0, (size_t) mock_fact_gran.nelems);
}

const SiftPartDict *
sift_granule_part_dict(const SiftGranuleView *v, int col, SiftDictKind kind)
{
	return NULL;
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
	uint16	   *del_rows = malloc((size_t) nrows * sizeof(uint16));
	SiftColIn	cols[3] = {
		{.kind = SIFT_CELL_INT, .hint = SIFT_CHINT_LIST, .eoff = eoff},
		{.kind = SIFT_CELL_INT, .hint = SIFT_CHINT_AUTO, .group1 = 1, .i = dim_vals},
		{.kind = SIFT_CELL_INT, .hint = SIFT_CHINT_AUTO, .group1 = 1, .i = meas_vals},
	};
	const SiftDictEnc *dicts[3] = {NULL, NULL, NULL};
	SiftPreaggPlan plan = {.ncubes = 1, .ncols = 3, .exempt = 1};
	SiftPreaggCubeDesc *cd = &plan.cube[0];
	SiftPreaggBuild *b;
	uint64		seclen = 0;
	char	   *sec;

	require_ok(eoff != NULL && dim_vals != NULL && meas_vals != NULL && del_rows != NULL);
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
		char		hdr_buf[sizeof(SiftGranuleHeader) + 4 * sizeof(SiftChunkRef)] = {0};
		SiftGranuleHeader *gh = (SiftGranuleHeader *) hdr_buf;
		SiftGranuleView view = {.hdr = gh};
		SiftPreaggReads reads = {.meas = 1, .minmax = 0, .float_sum = 1, .dist = 0, .per_fact = true};
		const SiftPreaggGroupHdr *g0;

		if (sift_preagg_version_is_soa(hdr->version))
			require_ok(sift_preagg_soa_gran_unpack_projected(scd, sec + scd->cells_off + pf[0], pf[1] - pf[0],
															 NULL, &gran.cells, NULL, &gran.ncells, NULL));
		else
			require_ok(sift_preagg_gran_unpack(scd, sec + scd->cells_off + pf[0], pf[1] - pf[0], &gran.cells, &gran.ncells));
		require_ok(gran.ncells == ngroups);
		gh->nchunks = 4;
		gh->chunks[2].flags = SIFT_CHUNK_ELEMS | (0 << SIFT_CHUNK_GROUP_SHIFT);
		gh->chunks[3].flags = SIFT_CHUNK_ELEMS | (0 << SIFT_CHUNK_GROUP_SHIFT);
		mock_fact_gran = (MockFactGranule) {.offsets = eoff, .dim_vals = dim_vals, .meas_vals = meas_vals, .nelems = nelems};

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
		fact_pfree(gran.cells);
	}

	fact_pfree(sec);
	fact_arena_reset();
	free(del_rows);
	free(meas_vals);
	free(dim_vals);
	free(eoff);
}

const ScalingCase case_fact_slots = {
	.name = "fact_slots",
	.under_test = "col/f2/preagg/{v2,delta}.c row_fact_for/sub_fact_for (256x128 vs 8x4096)",
	.n_small = 128,
	.factor = 32,
	.run = run_fact_slots,
	GATES({OP_STEPS, 1.5, NULL}, {OP_CMPS, 1.5, NULL}),
};
