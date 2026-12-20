/*
 * col/f2/preagg/v2_stage.c - staging finished granules of SEC_PREAGG v2
 * compressed, checking cube byte budgets, and ranking/packing granules at finish.
 */
#include "core/host.h"

#include "col/codec/codec.h"
#include "col/compress.h"
#include "col/f2/part/format.h"
#include "col/f2/preagg/v2_int.h"
#include "col/f2/preagg/v2_soa.h"
#include "core/limits.h"

void
sift_preagg_v2_stage_granules(SiftPreaggBuild *b)
{
	b->stage_alg = sift_colz_available(SIFT_CC_ALG_ZSTD) ? SIFT_CC_ALG_ZSTD :
		sift_colz_available(SIFT_CC_ALG_LZ4) ? SIFT_CC_ALG_LZ4 : SIFT_CC_ALG_NONE;
}

/* the cells of cube k from cell i on, which is not sealed */
static char *
tail_cells(const SiftPreaggBuild *b, int k, uint32 i)
{
	return b->cells[k].data + (uint64) (i - b->first[k][b->sealed]) * sift_pag_cell_size(&b->plan.cube[k]);
}

void
sift_preagg_build_stage_run(int alg, SiftPartBuf *staged, SiftPartBuf *scratch, const char *cells, uint64 bytes)
{
	const Size	bound = sift_colz_bound(alg, bytes);
	Size		len;

	scratch->len = 0;
	sift_part_buf_reserve(scratch, bound);
	len = sift_colz_compress(alg, 1, cells, bytes, scratch->data, bound);
	SIFT_INVARIANT(len > 0, "staged preaggregate cells compress within their bound");
	sift_part_buf_append(staged, scratch->data, len);
}

/* stage the cells of the granules before ng, which are all those built: the next granule builds its cells in a buffer of its own size */
void
sift_preagg_build_seal(SiftPreaggBuild *b, uint32 ng)
{
	SiftPartBuf scratch = {0};
	MemoryContext old;

	if (b->stage_alg == SIFT_CC_ALG_NONE || ng <= b->sealed)
		return;
	old = MemoryContextSwitchTo(b->cx);
	for (int k = 0; k < b->plan.ncubes; k++)
	{
		const uint32 csize = sift_pag_cell_size(&b->plan.cube[k]);
		const uint64 done = (uint64) (b->first[k][ng] - b->first[k][b->sealed]) * csize;

		SIFT_INVARIANT(done == b->cells[k].len, "the sealed granules hold the cells built so far");
		if (b->staged_at[k] == NULL)
			b->staged_at[k] = palloc0_array(uint64, (Size) b->ng + 1);
		for (uint32 g = b->sealed; g < ng; g++)
		{
			const uint64 bytes = (uint64) (b->first[k][g + 1] - b->first[k][g]) * csize;

			if (bytes > 0)
				sift_preagg_build_stage_run(b->stage_alg, &b->staged[k], &scratch, tail_cells(b, k, b->first[k][g]), bytes);
			b->staged_at[k][g + 1] = b->staged[k].len;
		}
		sift_part_buf_free(&b->cells[k]);
	}
	b->sealed = ng;
	sift_part_buf_free(&scratch);
	MemoryContextSwitchTo(old);
}

/* the cells of granule g of cube k: those of a sealed granule decompressed into scratch, the others where they are built */
char *
sift_preagg_build_granule_cells(const SiftPreaggBuild *b, int k, uint32 g, SiftPartBuf *scratch)
{
	const uint64 bytes = (uint64) (b->first[k][g + 1] - b->first[k][g]) * sift_pag_cell_size(&b->plan.cube[k]);
	const uint64 *at = b->staged_at[k];

	if (g >= b->sealed)
		return tail_cells(b, k, b->first[k][g]);
	scratch->len = 0;
	sift_part_buf_reserve(scratch, bytes);
	SIFT_INVARIANT(sift_colz_decompress(b->stage_alg, b->staged[k].data + at[g], at[g + 1] - at[g], scratch->data, bytes),
				   "the staged cells of a preaggregate granule decompress to their size");
	scratch->len = bytes;
	return scratch->data;
}

/*
 * The cells of the first part are kept as they are; those of the parts after it are kept while the cubes of the joined part stay within the budget of a part (SiftPreaggBudget) over the bytes of
 * its granules so far, as if it had been written whole: a granule a cube leaves out is marked in dir (SIFT_GDESC_PREAGG_SKIP)
 */
bool
sift_preagg_v2_bytes_fit(int ncubes, const SiftPreaggCubeDesc *cube, uint32 ng, const uint64 *cell_bytes, uint64 dist_len, uint64 ncells)
{
	const uint64 off_max = (uint64) sift_limit(preagg_off_max, SIFT_PREAGG_MAX_OFF);
	const uint64 dir_bytes = MAXALIGN(((uint64) ng + 1) * sizeof(uint32));
	uint64		dir_off = sizeof(SiftPreaggSecHdr) + (uint64) ncubes * sizeof(SiftPreaggCubeDesc);
	uint64		total;

	for (int j = 0; j < ncubes - 1; j++)
		dir_off += dir_bytes + cube[j].nsketches * sizeof(SiftPreaggSketchSpec) + cell_bytes[j];
	total = dir_off + (ncubes > 0 ? dir_bytes + cube[ncubes - 1].nsketches * sizeof(SiftPreaggSketchSpec) + cell_bytes[ncubes - 1] : 0) + dist_len;
	return ncells <= PG_UINT32_MAX && dist_len <= off_max && dir_off <= off_max &&
		total <= PG_UINT32_MAX && total <= SIFT_PAG_AGG_CAP;
}

bool
sift_preagg_v2_cells_fit(int ncubes, const SiftPreaggCubeDesc *cube, uint32 ng, const SiftPartBuf *cells, const SiftPartBuf *dist, uint64 ncells)
{
	uint64		bytes[SIFT_PREAGG_MAX_CUBES];

	for (int j = 0; j < ncubes; j++)
		bytes[j] = cells[j].len;
	return sift_preagg_v2_bytes_fit(ncubes, cube, ng, bytes, dist->len, ncells);
}

bool
sift_preagg_build_fits(const SiftPreaggBuild *b, uint32 ng, const SiftPartBuf *dist, int grown, uint64 extra, uint64 ncells)
{
	uint64		bytes[SIFT_PREAGG_MAX_CUBES];

	for (int k = 0; k < b->plan.ncubes; k++)
		bytes[k] = sift_preagg_build_cube_bytes(b, k) + (k == grown ? extra : 0);
	return sift_preagg_v2_bytes_fit(b->plan.ncubes, b->plan.cube, ng, bytes, dist->len, ncells);
}

static int
rank_cell_cmp(const void *a, const void *b)
{
	const SiftPreaggGroupHdr *x = a,
			   *y = b;

	if (x->dim_null_mask != y->dim_null_mask)
		return x->dim_null_mask < y->dim_null_mask ? -1 : 1;
	for (int d = 0; d < SIFT_PREAGG_MAX_DIMS; d++)
		if (x->keys[d] != y->keys[d])
			return x->keys[d] < y->keys[d] ? -1 : 1;
	return 0;
}

void
sift_preagg_v2_rank_leaves(SiftPreaggBuild *b, int base, int n, uint32 *const *rank, const uint32 *nrank)
{
	b->rank = rank;
	b->rank_base = base;
	for (int i = 0; i < n; i++)
		b->rank_n[i] = nrank[i];
	for (int k = 0; k < b->plan.ncubes; k++)
	{
		SiftPreaggCubeDesc *cd = &b->plan.cube[k];

		for (int d = 0; d < cd->ndims; d++)
		{
			const int	i = (int) cd->dim_leaf[d] - base;

			b->rank_dim[k][d] = i >= 0 && i < n ? (int8) i : -1;
			if (b->rank_dim[k][d] >= 0)
				cd->dim_leaf[d] = SIFT_DERIVED_LEAF(i);
		}
	}
}

static void
rank_granule(const SiftPreaggBuild *b, int k, char *cells, uint32 n)
{
	const SiftPreaggCubeDesc *cd = &b->plan.cube[k];
	const uint32 csize = sift_pag_cell_size(cd);

	for (uint32 c = 0; c < n; c++)
	{
		SiftPreaggGroupHdr *gh = (SiftPreaggGroupHdr *) (cells + (uint64) c * csize);

		for (int d = 0; d < cd->ndims; d++)
		{
			const int	i = b->rank_dim[k][d];

			if (i < 0 || (gh->dim_null_mask & (1U << d)))
				continue;
			SIFT_INVARIANT((uint64) gh->keys[d] < b->rank_n[i], "a ranked cell code was interned in its dictionary");
			gh->keys[d] = b->rank[i][gh->keys[d]];
		}
	}
	if (n > 1)
		qsort(cells, n, csize, rank_cell_cmp);
}

#ifdef SIFT_TESTING
static void
reverse_granule(const SiftPreaggCubeDesc *cd, char *cells, uint32 n)
{
	const uint32 csize = sift_pag_cell_size(cd);
	const int	nd = cd->ndims;

	for (uint32 c = 0; c < n; c++)
	{
		SiftPreaggGroupHdr *gh = (SiftPreaggGroupHdr *) (cells + (uint64) c * csize);
		uint16		mask = 0;

		for (int d = 0; d < nd / 2; d++)
		{
			const int64 key = gh->keys[d];

			gh->keys[d] = gh->keys[nd - 1 - d];
			gh->keys[nd - 1 - d] = key;
		}
		for (int d = 0; d < nd; d++)
			mask |= ((gh->dim_null_mask >> d) & 1) << (nd - 1 - d);
		gh->dim_null_mask = mask;
	}
	if (n > 1)
		qsort(cells, n, csize, rank_cell_cmp);
}

static void
reverse_cube_desc(SiftPreaggCubeDesc *cd)
{
	const int	nd = cd->ndims;

	for (int d = 0; d < nd / 2; d++)
	{
		const uint16 leaf = cd->dim_leaf[d];
		const uint8 kind = cd->dim_kind[d];

		cd->dim_leaf[d] = cd->dim_leaf[nd - 1 - d];
		cd->dim_kind[d] = cd->dim_kind[nd - 1 - d];
		cd->dim_leaf[nd - 1 - d] = leaf;
		cd->dim_kind[nd - 1 - d] = kind;
	}
}
#endif

/* packs the cells of cube k granule by granule, the sealed ones decompressed one at a time */
static void
pack_cube(SiftPreaggBuild *b, int k, uint32 ng, const SiftPreaggCubeDesc *cd, SiftPagGranPackFn pack,
		  uint32 *wdir, SiftPartBuf *packed, SiftPreaggGranNulls *nulls)
{
	SiftPartBuf scratch = {0};

	sift_phase_visit(sift_resource_id(col_preagg_null_patterns, cube_nulls_visits, count));
	wdir[0] = 0;
	for (uint32 g = 0; g < ng; g++)
	{
		const uint32 n = b->first[k][g + 1] - b->first[k][g];

		if (n > 0)
		{
			char	   *cells = sift_preagg_build_granule_cells(b, k, g, &scratch);

			if (b->rank != NULL)
				rank_granule(b, k, cells, n);
#ifdef SIFT_TESTING
			if (b->reverse_dims)
				reverse_granule(cd, cells, n);
#endif
			for (uint32 c = 0; c < n; c++)
			{
				const SiftPreaggGroupHdr *grp = sift_pag_group(cd, cells, c);

				if (grp->row_count != 0)
					sift_preagg_gran_nulls_add(&nulls[g], grp->dim_null_mask);
			}
			pack(cd, cells, n, packed);
		}
		SIFT_INVARIANT(packed->len <= PG_UINT32_MAX, "packed preagg cube fits 32 bits");
		wdir[g + 1] = (uint32) packed->len;
	}
	sift_part_buf_free(&scratch);
}

void *
sift_preagg_v2_finish_ng(SiftPreaggBuild *b, uint32 ng, uint64 *len)
{
	SiftPreaggCubeDesc cube[SIFT_PREAGG_MAX_CUBES];
	SiftPartBuf packed[SIFT_PREAGG_MAX_CUBES] = {{0}};
	uint32	   *wdir[SIFT_PREAGG_MAX_CUBES];
	SiftPreaggGranNulls *nulls = palloc0_array(SiftPreaggGranNulls, (Size) b->plan.ncubes * ng);
	bool		use_soa;
	void	   *sec;

	sift_preagg_v2_grow(b, ng);
	use_soa = sift_preagg_soa_should_use(b->plan.ncubes, ng, b->first);
	for (int k = 0; k < b->plan.ncubes; k++)
	{
		cube[k] = b->plan.cube[k];
		cube[k].flags |= b->cube_flags[k];
#ifdef SIFT_TESTING
		if (b->reverse_dims)
			reverse_cube_desc(&cube[k]);
#endif
		wdir[k] = palloc_array(uint32, (Size) ng + 1);
		pack_cube(b, k, ng, &cube[k], use_soa ? sift_preagg_soa_gran_pack : sift_preagg_gran_pack,
				  wdir[k], &packed[k], nulls + (uint64) k * ng);
	}
	sec = sift_preagg_v2_assemble_packed(b->plan.ncubes, cube, b->plan.sketches, ng, b->flags, use_soa, wdir, packed, nulls, &b->dist, len);
	/* Release multi-MB staging buffers before part write; small ones stay for bulk scratch teardown without mid-heap holes */
	for (int k = 0; k < b->plan.ncubes; k++)
	{
		if (b->cells[k].cap > (UINT64CONST(1) << 20))
			sift_part_buf_free(&b->cells[k]);
		sift_part_buf_free(&b->staged[k]);
		if (b->first[k] != NULL && ((Size) b->ng + 1) * sizeof(uint32) > (1u << 20))
			pfree(b->first[k]);
	}
	if (b->dist.cap > (UINT64CONST(1) << 20))
		sift_part_buf_free(&b->dist);
	MemoryContextDelete(b->gcx);
	return sec;
}
