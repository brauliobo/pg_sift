/*
 * col/f2/lookup/raw_cube_remap.c - Maps output cubes onto SEC_LOOKUP_RAW_CUBE cubes (canonical raw dimensions,
 * payload and dimension matching) and remaps a raw granule through the current lookup into output cells.
 */
#include "postgres.h"
#include "core/bounds.h"

#include "col/f2/lookup/cache.h"
#include "col/f2/lookup/raw_cube_int.h"
#include "col/f2/preagg/cube_dims.h"
#include "col/f2/preagg/merge.h"
#include "col/f2/preagg/stats_test.h"
#include "col/f2/preagg/v2_int.h"
#include "col/f2/preagg/v2_soa.h"
#include "core/steps.h"

bool
sift_raw_cube_same_payload(const SiftPreaggCubeDesc *a, const SiftPreaggCubeDesc *b)
{
	const uint8 storage_flags = SIFT_PCUBE_NULL_GROUPS | SIFT_PCUBE_ROLLUP_ELIDED;

	if (a->nmeasures != b->nmeasures || a->ndistinct != b->ndistinct || a->nsketches != b->nsketches ||
		(a->flags & ~storage_flags) != (b->flags & ~storage_flags) ||
		a->bin_meas != b->bin_meas || a->enum_leaf != b->enum_leaf)
		return false;
	if (a->bin_meas != 0 && (a->bin_cut[0] != b->bin_cut[0] || a->bin_cut[1] != b->bin_cut[1]))
		return false;
	for (int i = 0; i < a->nmeasures; i++)
		if (a->meas_kind[i] != b->meas_kind[i] || a->meas_leaf[i] != b->meas_leaf[i])
			return false;
	return true;
}

/* The stored cubes are the plan's, in its order and with its dimension order: a derived leaf of the plan (base_ncols + i) is stored as SIFT_DERIVED_LEAF(i) */
bool
sift_derived_list_matches_plan(const SiftDerivedListPart *src, const SiftPreaggPlan *plan, int base_ncols)
{
	const SiftPreaggPart *pp = src->preagg;

	if (pp == NULL || pp->hdr.ncubes != plan->ncubes)
		return false;
	for (int k = 0; k < plan->ncubes; k++)
	{
		const SiftPreaggCubeDesc *want = &plan->cube[k], *stored = &pp->cube[k];

		if (stored->ndims != want->ndims || sift_pag_cell_size(stored) != sift_pag_cell_size(want) ||
			!sift_raw_cube_same_payload(want, stored))
			return false;
		for (int d = 0; d < want->ndims; d++)
		{
			const int	i = want->dim_leaf[d] - base_ncols;

			if (stored->dim_kind[d] != want->dim_kind[d] ||
				stored->dim_leaf[d] != (i < 0 ? want->dim_leaf[d] : SIFT_DERIVED_LEAF(i)))
				return false;
		}
	}
	return true;
}

bool
sift_raw_cube_source_view(const SiftPreaggPlan *raw_plan, int base_ncols, int n_raw, const SiftPreaggPart *stored,
						  SiftPreaggPart *view, int8 (*dim_from)[SIFT_PREAGG_MAX_DIMS])
{
	SIFT_FIXED_WALK(cubes, raw_plan->ncubes);

	sift_phase_visit(sift_resource_id(col_lookup_raw_copy, source_view_visits, count));
	*view = *stored;
	view->hdr.ncubes = raw_plan->ncubes;
	for (int k = 0; k < raw_plan->ncubes; k++)
	{
		SiftPreaggCubeDesc want = raw_plan->cube[k];
		int			rk = 0;
		SIFT_FIXED_WALK(dims, 2 * want.ndims);
		SIFT_FIXED_WALK(stored_cubes, stored->hdr.ncubes);

		SIFT_WALK_STEP(cubes);
		for (int d = 0; d < want.ndims; d++)
		{
			SIFT_WALK_STEP(dims);
			if (want.dim_leaf[d] >= base_ncols && want.dim_leaf[d] < base_ncols + n_raw)
				want.dim_leaf[d] = SIFT_DERIVED_LEAF(want.dim_leaf[d] - base_ncols);
		}
		while (rk < stored->hdr.ncubes &&
			   !(stored->cube[rk].ndims == want.ndims && sift_raw_cube_same_payload(&want, &stored->cube[rk]) &&
				 sift_preagg_cube_dims_subset(&want, &stored->cube[rk])))
		{
			SIFT_WALK_STEP(stored_cubes);
			rk++;
		}
		if (rk == stored->hdr.ncubes)
			return false;
		view->cube[k] = stored->cube[rk];
		memcpy(view->sketches[k], stored->sketches[rk], sizeof(view->sketches[k]));
		for (int d = 0; d < want.ndims; d++)
		{
			SIFT_WALK_STEP(dims);
			dim_from[k][d] = (int8) sift_preagg_cube_find_dim(&stored->cube[rk], want.dim_leaf[d], want.dim_kind[d]);
		}
	}
	return true;
}
static void
canonicalize_raw_dims(SiftPreaggCubeDesc *raw_cd, RawCubeMap *m, uint8 n_prefix, uint8 out_ndims)
{
	uint8		perm[SIFT_PREAGG_MAX_DIMS];
	uint8		inv[SIFT_PREAGG_MAX_DIMS];
	uint16		leaf_tmp[SIFT_PREAGG_MAX_DIMS];
	uint8		kind_tmp[SIFT_PREAGG_MAX_DIMS];

	for (uint8 i = 0; i < n_prefix; i++)
		perm[i] = i;
	for (uint8 i = 1; i < n_prefix; i++)
	{
		uint8		cur = perm[i];
		uint8		j = i;

		while (j > 0 &&
			   (raw_cd->dim_leaf[perm[j - 1]] > raw_cd->dim_leaf[cur] ||
				(raw_cd->dim_leaf[perm[j - 1]] == raw_cd->dim_leaf[cur] &&
				 raw_cd->dim_kind[perm[j - 1]] > raw_cd->dim_kind[cur])))
		{
			perm[j] = perm[j - 1];
			j--;
		}
		perm[j] = cur;
	}
	for (uint8 i = 0; i < n_prefix; i++)
	{
		leaf_tmp[i] = raw_cd->dim_leaf[perm[i]];
		kind_tmp[i] = raw_cd->dim_kind[perm[i]];
		inv[perm[i]] = i;
	}
	for (uint8 i = 0; i < n_prefix; i++)
	{
		raw_cd->dim_leaf[i] = leaf_tmp[i];
		raw_cd->dim_kind[i] = kind_tmp[i];
	}
	if (m->fk_dim >= 0 && m->fk_dim < (int8) n_prefix)
		m->fk_dim = (int8) inv[m->fk_dim];
	for (uint8 d = 0; d < out_ndims; d++)
		if (m->out_to_raw[d] >= 0 && m->out_to_raw[d] < (int8) n_prefix)
			m->out_to_raw[d] = (int8) inv[m->out_to_raw[d]];
}

bool
sift_raw_cube_map_build(const SiftPreaggCubeDesc *out_cd, const SiftDerivedListHdr *h,
						int base_ncols, SiftPreaggCubeDesc *raw_cd, RawCubeMap *m)
{
	int			n_raw = h->raw_key_leaf[1] >= 0 ? 2 : 1;
	uint8		rd = 0;
	uint8		n_prefix;

	memset(m, -1, sizeof(*m));
	*raw_cd = *out_cd;
	raw_cd->ndims = 0;
	memset(raw_cd->dim_leaf, 0, sizeof(raw_cd->dim_leaf));
	memset(raw_cd->dim_kind, 0, sizeof(raw_cd->dim_kind));

	for (int d = 0; d < out_cd->ndims; d++)
	{
		uint16		leaf = out_cd->dim_leaf[d];

		if (leaf >= base_ncols && leaf < base_ncols + h->n_out)
		{
			m->out_to_raw[d] = (int8) (-1 - (int) (leaf - base_ncols));
			continue;
		}
		if (leaf >= SIFT_DERIVED_LEAF_BASE && leaf < SIFT_DERIVED_LEAF(h->n_out))
		{
			m->out_to_raw[d] = (int8) (-1 - (int) (leaf - SIFT_DERIVED_LEAF_BASE));
			continue;
		}
		if (rd >= SIFT_PREAGG_MAX_DIMS)
			return false;
		raw_cd->dim_leaf[rd] = leaf;
		raw_cd->dim_kind[rd] = out_cd->dim_kind[d];
		m->out_to_raw[d] = (int8) rd;
		if (leaf == (uint16) h->fk_leaf && out_cd->dim_kind[d] == SIFT_PDIM_INT64)
			m->fk_dim = (int8) rd;
		rd++;
	}
	if (m->fk_dim < 0)
	{
		if (rd >= SIFT_PREAGG_MAX_DIMS)
			return false;
		raw_cd->dim_leaf[rd] = (uint16) h->fk_leaf;
		raw_cd->dim_kind[rd] = SIFT_PDIM_INT64;
		m->fk_dim = (int8) rd++;
	}
	n_prefix = rd;
	canonicalize_raw_dims(raw_cd, m, n_prefix, out_cd->ndims);
	for (int i = 0; i < n_raw; i++)
	{
		if (rd >= SIFT_PREAGG_MAX_DIMS)
			return false;
		raw_cd->dim_leaf[rd] = (uint16) (base_ncols + i);
		raw_cd->dim_kind[rd] = SIFT_PDIM_DICT32;
		m->raw_dim[i] = (int8) rd++;
	}
	if (h->bypass_leaf >= 0)
	{
		if (rd >= SIFT_PREAGG_MAX_DIMS)
			return false;
		raw_cd->dim_leaf[rd] = (uint16) h->bypass_leaf;
		raw_cd->dim_kind[rd] = SIFT_PDIM_NULLFLAG;
		m->bypass_dim = (int8) rd++;
	}
	raw_cd->ndims = rd;
	return true;
}

static bool
cube_has_lookup_out_dim(const SiftPreaggCubeDesc *cd, int base_ncols, int n_out)
{
	SIFT_FIXED_WALK(dims, cd->ndims);

	for (int d = 0; d < cd->ndims; d++)
	{
		uint16		leaf = cd->dim_leaf[d];

		SIFT_WALK_STEP(dims);
		if ((leaf >= base_ncols && leaf < base_ncols + n_out) ||
			(leaf >= SIFT_DERIVED_LEAF_BASE && leaf < SIFT_DERIVED_LEAF(n_out)))
			return true;
	}
	return false;
}

static bool
merge_cell_raw(const SiftPreaggCubeDesc *cd, SiftPreaggGroupHdr *out, const SiftPreaggGroupHdr *in)
{
	if (cd->flags & SIFT_PCUBE_PER_FACT)
		return false;
	return sift_preagg_cell_merge(cd, out, in);
}

typedef struct RemapGroupKey
{
	uint16		null_mask;
	int64		keys[SIFT_PREAGG_MAX_DIMS];
} RemapGroupKey;

typedef struct RemapGroupEnt
{
	RemapGroupKey key;
	uint32		cell_idx;
} RemapGroupEnt;

static void
sort_raw_cells(char *cells, uint32 nc, uint32 csize)
{
	if (nc > 1)
		qsort(cells, nc, csize, sift_lookup_raw_cell_cmp);
}

static int
match_raw_cube(const SiftPreaggCubeDesc *out_cd, const SiftDerivedListHdr *h,
			   int base_ncols, const SiftPreaggPart *rpa, RawCubeMap *m_out)
{
	SiftPreaggCubeDesc expected;
	RawCubeMap	em;
	int			best = -1;
	int			n_raw = h->raw_key_leaf[1] >= 0 ? 2 : 1;

	if (!sift_raw_cube_map_build(out_cd, h, base_ncols, &expected, &em))
		return -1;
	for (int d = 0; d < expected.ndims; d++)
	{
		int			i = (int) expected.dim_leaf[d] - base_ncols;

		if (i >= 0 && i < n_raw)
			expected.dim_leaf[d] = SIFT_DERIVED_LEAF(i);
	}
	for (int rk = 0; rk < rpa->hdr.ncubes; rk++)
	{
		const SiftPreaggCubeDesc *rcd = &rpa->cube[rk];

		if (sift_pag_cell_size(out_cd) != sift_pag_cell_size(rcd))
			continue;
		if (!sift_raw_cube_same_payload(&expected, rcd) ||
			((out_cd->flags & SIFT_PCUBE_PER_FACT) && rcd->ndims != expected.ndims) ||
			!sift_preagg_cube_dims_subset(&expected, rcd))
			continue;
		if (best < 0 || rcd->ndims < rpa->cube[best].ndims)
			best = rk;
	}
	if (best < 0)
		return -1;
	{
		const SiftPreaggCubeDesc *rcd = &rpa->cube[best];

		memset(m_out, -1, sizeof(*m_out));
		m_out->fk_dim = (int8) sift_preagg_cube_find_dim(rcd, (uint16) h->fk_leaf, SIFT_PDIM_INT64);
		for (int i = 0; i < n_raw; i++)
			m_out->raw_dim[i] = (int8) sift_preagg_cube_find_dim(rcd, SIFT_DERIVED_LEAF(i), SIFT_PDIM_DICT32);
		if (h->bypass_leaf >= 0)
			m_out->bypass_dim = (int8) sift_preagg_cube_find_dim(rcd, (uint16) h->bypass_leaf, SIFT_PDIM_NULLFLAG);
		for (int d = 0; d < out_cd->ndims; d++)
		{
			if (em.out_to_raw[d] < 0)
				m_out->out_to_raw[d] = em.out_to_raw[d];
			else
				m_out->out_to_raw[d] = (int8) sift_preagg_cube_find_dim(rcd, out_cd->dim_leaf[d], out_cd->dim_kind[d]);
		}
	}
	return best;
}

bool
sift_lookup_raw_remap_granule(SiftPreaggBuild *out_pa,
							  SiftLookupRawCubeBuild *dst_raw,
							  const SiftDerivedListPart *src,
							  uint32 g, uint32 slot,
							  const SiftGranuleDesc *gd,
							  SiftDerivedListCache *cache,
							  SiftRawInternFn intern_fn, void *intern_arg,
							  SiftRawNoteRefFn note_ref, void *ref_arg,
							  bool *dependent_out)
{
	const SiftLookupRawCubePart *rcp;
	const SiftPreaggPart *rpa;
	int			ncubes;
	int			nrcubes;
	MemoryContext scratch;
	MemoryContext old;
	char	  **out_cells;
	uint32	   *out_ncells;
	uint8	   *out_flags;
	void	  **cached_cells;
	uint32	   *cached_ncells;
	bool	   *cached_loaded;
	bool		any_dep = false;
	bool		ok = true;

	if (out_pa == NULL || src == NULL || cache == NULL)
		return false;
	rcp = sift_derived_list_raw_cube(src);
	if (rcp == NULL)
		return false;
	rpa = rcp->preagg;
	ncubes = out_pa->plan.ncubes;
	nrcubes = rpa != NULL ? rpa->hdr.ncubes : 0;
	if (rpa == NULL || nrcubes <= 0 || g >= rpa->hdr.ngranules)
		return false;
	if (dst_raw != NULL)
		(void) sift_lookup_raw_copy_granule(dst_raw, src, g, slot, gd);

	scratch = sift_mem_allocset_create(CurrentMemoryContext, "sift raw remap scratch");
	old = MemoryContextSwitchTo(scratch);
	out_cells = palloc0_array(char *, ncubes);
	out_ncells = palloc0_array(uint32, ncubes);
	out_flags = palloc0_array(uint8, ncubes);
	cached_cells = palloc0_array(void *, nrcubes);
	cached_ncells = palloc0_array(uint32, nrcubes);
	cached_loaded = palloc0_array(bool, nrcubes);

	{
		SIFT_FIXED_WALK(cubes, ncubes);

		for (int k = 0; k < ncubes && ok; k++)
		{
			SIFT_WALK_STEP(cubes);
		const SiftPreaggCubeDesc *out_cd = &out_pa->plan.cube[k];
		const SiftPreaggCubeDesc *raw_cd;
		const uint32 csize = sift_pag_cell_size(out_cd);
		uint32		rsize;
		void	   *raw_cells = NULL;
		uint32		raw_ncells = 0;
		RawCubeMap	m;
		int			rk;
		HASHCTL		ctl = {.keysize = sizeof(RemapGroupKey), .entrysize = sizeof(RemapGroupEnt), .hcxt = scratch};
		HTAB	   *ht;
		char	   *cells;
		uint32		nc = 0;

		if (out_cd->ndistinct > 0 || out_cd->nsketches > 0)
		{
			ok = false;
			break;
		}
		if (!cube_has_lookup_out_dim(out_cd, out_pa->plan.ncols - src->hdr.n_out, src->hdr.n_out))
		{
			const SiftPreaggPart *spa = src->preagg;
			const SiftPreaggCubeDesc *scd;
			SiftPreaggGran gran = {0};

			if (spa == NULL || src->source == NULL || k >= spa->hdr.ncubes || g >= spa->hdr.ngranules)
			{
				ok = false;
				break;
			}
			scd = &spa->cube[k];
			if (scd->ndims != out_cd->ndims ||
				sift_pag_cell_size(scd) != sift_pag_cell_size(out_cd) ||
				!sift_raw_cube_same_payload(out_cd, scd))
			{
				ok = false;
				break;
			}
			{
				SIFT_FIXED_WALK(dims, out_cd->ndims);

				for (int d = 0; d < out_cd->ndims; d++)
				{
					SIFT_WALK_STEP(dims);
					if (scd->dim_kind[d] != out_cd->dim_kind[d] ||
						scd->dim_leaf[d] != out_cd->dim_leaf[d])
					{
						ok = false;
						break;
					}
				}
			}
			if (!ok)
				break;
			sift_preagg_gran_read(src->source, spa, k, g, &gran);
			out_cells[k] = gran.cells;
			out_ncells[k] = gran.ncells;
			out_flags[k] = scd->flags & SIFT_PCUBE_NULL_GROUPS;
			continue;
		}
		rk = match_raw_cube(out_cd, &src->hdr, out_pa->plan.ncols - src->hdr.n_out, rpa, &m);
		if (rk < 0)
		{
			ok = false;
			break;
		}
		raw_cd = &rpa->cube[rk];
		rsize = sift_pag_cell_size(raw_cd);
		if (!cached_loaded[rk])
		{
			SiftPartBuf rcells = {0};

			if (!sift_preagg_sec_gran_cells(rcp->pa_sec, rcp->hdr.preagg_len, rpa->wire_layout, rpa->cube, rk, g,
											&rcells, &cached_ncells[rk]))
			{
				ok = false;
				break;
			}
			cached_cells[rk] = rcells.data;
			cached_loaded[rk] = true;
		}
		raw_cells = cached_cells[rk];
		raw_ncells = cached_ncells[rk];
		if (raw_ncells == 0)
			continue;
		ht = hash_create("sift remap groups", Max(16, (int) raw_ncells), &ctl, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);
		cells = palloc((Size) raw_ncells * csize);
		if (cache->entity_idx != NULL)
		{
			int64	   *fks = palloc_array(int64, raw_ncells);
			int			nfks = 0;

			for (uint32 ci = 0; ci < raw_ncells; ci++)
			{
				const SiftPreaggGroupHdr *in_cell = (const SiftPreaggGroupHdr *) ((const char *) raw_cells + (uint64) ci * rsize);
				bool		fk_null = (in_cell->dim_null_mask & (1U << m.fk_dim)) != 0;
				bool		bypass = m.bypass_dim >= 0 && !(in_cell->dim_null_mask & (1U << m.bypass_dim)) && in_cell->keys[m.bypass_dim] != 0;

				if (!bypass && !fk_null)
					fks[nfks++] = in_cell->keys[m.fk_dim];
			}
			sift_derived_cache_prefetch_fks(cache, fks, nfks, CurrentMemoryContext);
			pfree(fks);
		}
		for (uint32 ci = 0; ci < raw_ncells; ci++)
		{
			const SiftPreaggGroupHdr *in_cell = (const SiftPreaggGroupHdr *) ((const char *) raw_cells + (uint64) ci * rsize);
			int64		fk = in_cell->keys[m.fk_dim];
			bool		fk_null = (in_cell->dim_null_mask & (1U << m.fk_dim)) != 0;
			bool		bypass = m.bypass_dim >= 0 && !(in_cell->dim_null_mask & (1U << m.bypass_dim)) && in_cell->keys[m.bypass_dim] != 0;
			const char *raw_p[2] = {NULL, NULL};
			uint32		raw_len[2] = {0, 0};
			const char *out_p[2] = {NULL, NULL};
			uint32		out_len[2] = {0, 0};
			uint32		out_hash[2] = {0, 0};
			RemapGroupKey gkey = {0};
			RemapGroupEnt *ge;
			bool		found;

			for (int i = 0; i < rcp->hdr.n_raw; i++)
			{
				int8		rd = m.raw_dim[i];

				if (rd >= 0 && !(in_cell->dim_null_mask & (1U << rd)))
				{
					uint32		code = (uint32) in_cell->keys[rd];

					if (code >= rcp->dict[i].n)
					{
						ok = false;
						break;
					}
					raw_p[i] = rcp->dict[i].bytes + rcp->dict[i].off[code];
					raw_len[i] = rcp->dict[i].off[code + 1] - rcp->dict[i].off[code];
				}
			}
			if (!ok)
				break;
			if (bypass)
			{
				for (int i = 0; i < src->hdr.n_out; i++)
				{
					out_p[i] = raw_p[i];
					out_len[i] = raw_len[i];
					if (out_p[i] != NULL)
						out_hash[i] = sift_derived_str_hash(out_p[i], out_len[i]);
				}
			}
			else
			{
				const SiftDerivedStr *attr = NULL;
				SiftDerivedLookupKey lkey = {0};
				SiftDerivedLookupEntry lscratch;
				SiftDerivedLookupEntry *entry = NULL;

				any_dep = true;
				if (!fk_null && !sift_derived_cache_entity(cache, fk, &attr))
				{
					ok = false;
					break;
				}
				if (attr != NULL)
				{
					lkey.p[0] = attr->data;
					lkey.len[0] = attr->len;
				}
				lkey.p[1] = raw_p[0];
				lkey.len[1] = raw_len[0];
				lkey.p[2] = raw_p[1];
				lkey.len[2] = raw_len[1];
				if (lkey.p[0] != NULL && lkey.p[1] != NULL && (src->hdr.lk_key_attnum[1] == 0 || lkey.p[2] != NULL))
					entry = sift_derived_cache_probe(cache, &lkey, &lscratch);
				if (entry != NULL && entry->invalid)
				{
					ok = false;
					break;
				}
				for (int i = 0; i < src->hdr.n_out; i++)
					if (entry != NULL && entry->out[i] != NULL)
					{
						out_p[i] = entry->out[i]->data;
						out_len[i] = entry->out[i]->len;
						out_hash[i] = entry->out[i]->hash;
					}
				if (note_ref != NULL && !fk_null && lkey.p[1] != NULL &&
					(src->hdr.lk_key_attnum[1] == 0 || lkey.p[2] != NULL))
					note_ref(ref_arg, slot, fk,
							 lkey.p[0], lkey.len[0], lkey.p[1], lkey.len[1], lkey.p[2], lkey.len[2],
							 out_p[0], out_len[0], out_p[1], out_len[1]);
			}
			for (int d = 0; d < out_cd->ndims; d++)
			{
				int8		src_d = m.out_to_raw[d];

				if (src_d >= 0)
				{
					if (in_cell->dim_null_mask & (1U << src_d))
						gkey.null_mask |= (uint16) (1U << d);
					else
						gkey.keys[d] = in_cell->keys[src_d];
				}
				else
				{
					int			oi = -1 - (int) src_d;

					if (out_p[oi] == NULL)
						gkey.null_mask |= (uint16) (1U << d);
					else
					{
						uint32		code = 0;

						if (!intern_fn(intern_arg, oi, out_p[oi], out_len[oi], out_hash[oi], &code))
						{
							ok = false;
							break;
						}
						gkey.keys[d] = code;
					}
				}
			}
			if (!ok)
				break;
			if (gkey.null_mask != 0)
				out_flags[k] |= SIFT_PCUBE_NULL_GROUPS;
			ge = hash_search(ht, &gkey, HASH_ENTER, &found);
			if (!found)
			{
				SiftPreaggGroupHdr *dst = (SiftPreaggGroupHdr *) (cells + (uint64) nc * csize);

				memcpy(dst, in_cell, csize);
				dst->dim_null_mask = gkey.null_mask;
				memcpy(dst->keys, gkey.keys, sizeof(gkey.keys));
				ge->cell_idx = nc++;
			}
			else
			{
				SiftPreaggGroupHdr *dst = (SiftPreaggGroupHdr *) (cells + (uint64) ge->cell_idx * csize);

				if (!merge_cell_raw(out_cd, dst, in_cell))
				{
					ok = false;
					break;
				}
			}
		}
		if (ok)
			sort_raw_cells(cells, nc, csize);
		out_cells[k] = cells;
		out_ncells[k] = nc;
		}
	}

	if (ok)
	{
		for (int k = 0; k < ncubes && ok; k++)
			ok &= sift_preagg_v2_put_granule_cells(out_pa, k, slot, out_cells[k], out_ncells[k], out_flags[k], gd);
	}
	MemoryContextSwitchTo(old);
	MemoryContextDelete(scratch);
	if (ok)
	{
		if (dependent_out != NULL)
			*dependent_out = any_dep;
		SIFT_PREAGG_STAT_ADD(intermediate_cube_remaps, 1);
	}
	return ok;
}
