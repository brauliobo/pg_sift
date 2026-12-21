#include "postgres.h"
#include "core/bounds.h"
#include "core/store/fold.h"

#include "utils/memutils.h"

#include "col/f2/agg/preagg_live_int.h"
#include "col/f2/col_delta/idx.h"
#include "col/f2/preagg/measure.h"
#include "col/f2/store/schema.h"
#include "table/f2/col_delta/col_delta.h"

typedef struct ElemPatchLeaf
{
	uint32		cnt;
	uint32		cap;
	bool		present;
	SiftCellKind kind;
	bool	   *isnull;
	int64	   *i;
	double	   *f;
	const char **s;
	uint32	   *slen;
} ElemPatchLeaf;

typedef struct ElemPatchRowCtx
{
	const SiftPreaggCubeDesc *cd;
	const SiftColSchema *schema;
	int			parent;
	ElemPatchLeaf *leaves;
	int			ncols;
	uint32		elem_count;
	bool		has_elem;
} ElemPatchRowCtx;

typedef struct ElemPatchGroupMatchCtx
{
	const SiftColSchema *schema;
	int			parent;
	bool		matched;
} ElemPatchGroupMatchCtx;

static int
elem_cube_parent(const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd)
{
	int			parent = -1;

	if (o->schema == NULL)
		return -1;
	for (int d = 0; d < cd->ndims; d++)
	{
		const int	leaf = cd->dim_leaf[d];

		if (leaf < o->schema->ncols && o->schema->cols[leaf].parent >= 0)
		{
			Assert(parent < 0 || parent == o->schema->cols[leaf].parent);
			parent = o->schema->cols[leaf].parent;
		}
	}
	for (int m = 0; m < cd->nmeasures; m++)
	{
		const int	leaf = cd->meas_leaf[m];

		if (leaf < o->schema->ncols && o->schema->cols[leaf].parent >= 0)
		{
			Assert(parent < 0 || parent == o->schema->cols[leaf].parent);
			parent = o->schema->cols[leaf].parent;
		}
	}
	return parent;
}

static void
elem_patch_group_match_cb(uint16 leaf_idx, SiftCellKind kind, bool is_elem,
						  uint32 elem_idx, uint32 elem_count, const SiftCell *cell, void *ctx)
{
	ElemPatchGroupMatchCtx *mc = ctx;

	(void) kind;
	(void) elem_idx;
	(void) elem_count;
	(void) cell;
	if (!is_elem || mc->matched)
		return;
	if (leaf_idx < mc->schema->ncols && mc->schema->cols[leaf_idx].parent == mc->parent)
		mc->matched = true;
}

bool
sift_preagg_elem_patch_matches_group(const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd,
									 const SiftColDeltaPatch *p)
{
	ElemPatchGroupMatchCtx mc = {.schema = o->schema,.parent = elem_cube_parent(o, cd)};

	if (mc.parent < 0 || p == NULL || (p->flags & SIFT_CDCOL_GROUP_REPLACE) == 0)
		return false;
	sift_cdi_walk_group(p, elem_patch_group_match_cb, &mc);
	return mc.matched;
}

static void
elem_patch_leaf_ensure(ElemPatchLeaf *lf, SiftCellKind kind, uint32 need)
{
	if (lf->cap >= need)
		return;
	lf->cap = need;
	lf->kind = kind;
	lf->isnull = lf->isnull ? repalloc_array(lf->isnull, bool, lf->cap) : palloc0_array(bool, lf->cap);
	if (kind == SIFT_CELL_INT)
		lf->i = lf->i ? repalloc_array(lf->i, int64, lf->cap) : palloc0_array(int64, lf->cap);
	else if (kind == SIFT_CELL_F8)
		lf->f = lf->f ? repalloc_array(lf->f, double, lf->cap) : palloc0_array(double, lf->cap);
	else
	{
		lf->s = lf->s ? repalloc_array(lf->s, const char *, lf->cap) : palloc0_array(const char *, lf->cap);
		lf->slen = lf->slen ? repalloc_array(lf->slen, uint32, lf->cap) : palloc0_array(uint32, lf->cap);
	}
}

static void
elem_patch_group_cb(uint16 leaf_idx, SiftCellKind kind, bool is_elem,
					uint32 elem_idx, uint32 elem_count, const SiftCell *cell, void *ctx)
{
	ElemPatchRowCtx *pc = ctx;
	ElemPatchLeaf *lf;
	uint32		slot;

	if (leaf_idx >= pc->ncols)
		return;
	lf = &pc->leaves[leaf_idx];
	if (is_elem)
	{
		if (pc->schema == NULL || leaf_idx >= pc->schema->ncols ||
			pc->schema->cols[leaf_idx].parent != pc->parent)
			return;
		pc->has_elem = true;
		pc->elem_count = elem_count;
		elem_patch_leaf_ensure(lf, kind, elem_count);
		if (elem_idx >= elem_count)
			return;
		lf->cnt = elem_count;
		slot = elem_idx;
	}
	else
	{
		elem_patch_leaf_ensure(lf, kind, 1);
		lf->cnt = 1;
		slot = 0;
	}
	lf->present = true;
	lf->isnull[slot] = cell->isnull;
	if (!cell->isnull)
	{
		if (kind == SIFT_CELL_INT)
			lf->i[slot] = cell->i;
		else if (kind == SIFT_CELL_F8)
			lf->f[slot] = cell->f;
		else
		{
			lf->s[slot] = cell->s;
			lf->slen[slot] = cell->slen;
		}
	}
}

static bool
elem_patch_dict_code(const SiftKeyDict *kd, const char *bytes, uint32 len, int64 *code)
{
	if (kd == NULL || kd->d.off == NULL || kd->d.bytes == NULL)
		return false;
	for (uint32 c = 0; c < kd->d.n; c++)
	{
		const uint32 off = kd->d.off[c];

		if (kd->d.off[c + 1] - off == len && (len == 0 || memcmp(kd->d.bytes + off, bytes, len) == 0))
		{
			*code = (int64) c;
			return true;
		}
	}
	return false;
}

static SiftPreaggGroupHdr *
elem_patch_find_or_add_group(const SiftPreaggCubeDesc *cd, SiftPreaggGran *gran, uint32 *cap,
							 uint16 nullmask, const int64 *key)
{
	const uint32 csize = sift_pag_cell_size(cd);
	SiftPreaggGroupHdr *grp;

	for (uint32 c = 0; c < gran->ncells; c++)
	{
		grp = (SiftPreaggGroupHdr *) sift_pag_group(cd, gran->cells, c);
		if (grp->dim_null_mask == nullmask &&
			(cd->ndims == 0 || memcmp(grp->keys, key, (size_t) cd->ndims * sizeof(int64)) == 0))
			return grp;
	}
	if (gran->ncells >= *cap)
	{
		*cap = Max(gran->ncells + 1, *cap ? *cap * 2 : 16);
		gran->cells = repalloc(gran->cells, (Size) (*cap) * csize);
	}
	grp = (SiftPreaggGroupHdr *) sift_pag_group(cd, gran->cells, gran->ncells++);
	memset(grp, 0, csize);
	grp->dim_null_mask = nullmask;
	for (int d = 0; d < cd->ndims; d++)
		grp->keys[d] = key[d];
	return grp;
}

typedef struct ElemPatchFactAcc
{
	uint32		cell_idx;
	SiftPagFacts f;
} ElemPatchFactAcc;

bool
sift_preagg_elem_live_replay_row(const SiftF2GranOffer *o, const SiftGranuleView *v, const SiftPreaggCubeDesc *cd,
								 const SiftKeyDict *dicts, SiftPreaggGran *gran, uint32 *cell_cap, uint16 row)
{
	const int	ncols = o->part->hdr.ncols;
	const bool	per_fact = (cd->flags & SIFT_PCUBE_PER_FACT) != 0;
	ElemPatchLeaf *leaves = palloc0_array(ElemPatchLeaf, ncols);
	const int	target_parent = elem_cube_parent(o, cd);
	ElemPatchRowCtx pctx = {.cd = cd,.schema = o->schema,.parent = target_parent,.leaves = leaves,.ncols = ncols};
	SiftColDeltaPatchIter it;
	ElemPatchFactAcc *rfa = NULL;
	int			nrfa = 0,
				rfa_cap = 0;
	uint32		nelem;

	sift_col_delta_patches_all(&it, o->patch);
	for (const SiftColDeltaPatch *p; (p = sift_col_delta_patch_next(&it)) != NULL;)
	{
		if (p->row_ordinal != row || !sift_preagg_elem_patch_matches_group(o, cd, p))
			continue;
		sift_cdi_walk_group(p, elem_patch_group_cb, &pctx);
	}
	if (!pctx.has_elem)
		return true;
	nelem = pctx.elem_count;
	for (uint32 e = 0; e < nelem; e++)
	{
		int64		key[SIFT_PREAGG_MAX_DIMS] = {0};
		uint16		nullmask = 0;
		SiftPreaggGroupHdr *grp;
		uint32		cell_idx;
		ElemPatchFactAcc *fa = NULL;

		for (int d = 0; d < cd->ndims; d++)
		{
			const int	leaf = cd->dim_leaf[d];
			const ElemPatchLeaf *lf = &leaves[leaf];
			const SiftPreaggDimKind dk = cd->dim_kind[d];
			bool		isnull = false;
			int64		val = 0;

			if (lf->present)
			{
				const bool	is_elem_leaf = o->schema != NULL && leaf < o->schema->ncols &&
										   o->schema->cols[leaf].parent == target_parent;
				const uint32 idx = is_elem_leaf ? e : 0;

				Assert(is_elem_leaf ? lf->cnt == nelem : lf->cnt == 1);
				isnull = lf->isnull[idx];
				if (!isnull)
				{
					if (dk == SIFT_PDIM_DICT32)
					{
						if (lf->kind != SIFT_CELL_STR ||
							!elem_patch_dict_code(dicts ? &dicts[d] : NULL, lf->s[idx], lf->slen[idx], &val))
							return false;
					}
					else if (lf->kind == SIFT_CELL_INT)
						val = lf->i[idx];
					else
						return false;
				}
			}
			else if (dk == SIFT_PDIM_DICT32)
			{
				SiftStrCell sc;

				sift_granule_point_strs(v, leaf, &row, 1, &sc);
				isnull = sc.isnull;
				if (!isnull && !elem_patch_dict_code(dicts ? &dicts[d] : NULL, sc.p, sc.len, &val))
					return false;
			}
			else if (dk == SIFT_PDIM_INT64 || dk == SIFT_PDIM_NULLFLAG || dk == SIFT_PDIM_MONTH ||
					 sift_preagg_trunc_stride(dk) != 0)
			{
				sift_granule_point_ints(v, leaf, &row, 1, &val, &isnull);
			}
			else
				return false;

			if (!sift_preagg_live_dim_transform(dk, &val, &isnull))
				return false;

			if (isnull)
				nullmask |= (uint16) (1U << d);
			else
				key[d] = val;
		}

		grp = elem_patch_find_or_add_group(cd, gran, cell_cap, nullmask, key);
		cell_idx = (uint32) (((const char *) grp - (const char *) gran->cells) / sift_pag_cell_size(cd));
		grp->row_count++;
		{
			int		eslot = -1;

			if (cd->flags & SIFT_PCUBE_ELEM_ENUM)
			{
				const int	leaf = cd->enum_leaf;
				const ElemPatchLeaf *lf = &leaves[leaf];
				SiftPreaggElemEnum *ee = (SiftPreaggElemEnum *) sift_pag_fact_enum(cd, grp);
				uint64		h = 0;
				bool		have = false;

				if (lf->present)
				{
					const bool	is_elem_leaf = o->schema != NULL && leaf < o->schema->ncols &&
											   o->schema->cols[leaf].parent == target_parent;
					const uint32 idx = is_elem_leaf ? e : 0;

					Assert(is_elem_leaf ? lf->cnt == nelem : lf->cnt == 1);
					if (!lf->isnull[idx])
					{
						if (lf->kind != SIFT_CELL_STR)
							return false;
						h = sift_pag_enum_hash(lf->s[idx], lf->slen[idx]);
						have = true;
					}
				}
				else
				{
					SiftStrCell sc;

					sift_granule_point_strs(v, leaf, &row, 1, &sc);
					if (!sc.isnull)
					{
						h = sift_pag_enum_hash(sc.p, sc.len);
						have = true;
					}
				}
				if (have)
				{
					int		s;

					for (s = 0; s < SIFT_PAG_ENUM_SLOTS; s++)
						if (ee->hash[s] == h || ee->hash[s] == 0)
						{
							ee->hash[s] = h;
							ee->cnt[s]++;
							eslot = s;
							break;
						}
					if (s == SIFT_PAG_ENUM_SLOTS)
						return false;
				}
			}
			if (per_fact)
		{
			for (int k = 0; k < nrfa; k++)
				if (rfa[k].cell_idx == cell_idx)
				{
					fa = &rfa[k];
					break;
				}
			if (fa == NULL)
			{
				if (nrfa == rfa_cap)
				{
					rfa_cap = rfa_cap == 0 ? 4 : rfa_cap * 2;
					rfa = rfa ? repalloc_array(rfa, ElemPatchFactAcc, rfa_cap) : palloc_array(ElemPatchFactAcc, rfa_cap);
				}
				rfa[nrfa] = (ElemPatchFactAcc) {.cell_idx = cell_idx};
				fa = &rfa[nrfa++];
			}
		}

		for (int m = 0; m < cd->nmeasures; m++)
		{
			const int	leaf = cd->meas_leaf[m];
			const ElemPatchLeaf *lf = &leaves[leaf];
			const SiftPreaggMeasKind mk = cd->meas_kind[m];
			SiftPreaggMeasure *pm = (SiftPreaggMeasure *) sift_pag_measure(cd, grp, m);

			if (!lf->present)
				return false;
			if (mk == SIFT_PMEAS_F4 || mk == SIFT_PMEAS_F8)
			{
				double		fv;

				Assert(lf->cnt == nelem);
				if (lf->kind != SIFT_CELL_F8)
					return false;
				if (lf->isnull[e])
					continue;
				fv = lf->f[e];
				sift_preagg_add_f8(pm, fv, true, mk == SIFT_PMEAS_F4);
				if (cd->bin_meas == m + 1)
				{
					((SiftPreaggBins *) sift_pag_bins(cd, grp))->n[sift_pag_bin_f8(cd->bin_cut, fv)]++;
					if (eslot >= 0 && (cd->flags & SIFT_PCUBE_ELEM_ENUM_NN))
						((uint32 *) sift_pag_fact_enum_nn(cd, grp))[eslot]++;
				}
				if (fa != NULL)
					sift_pag_fact_add_f8(&fa->f.fsum[m], &fa->f.fcomp[m], &fa->f.flags[m], ++fa->f.cnt[m], fv,
										 sift_nan_op(true, mk == SIFT_PMEAS_F4));
			}
			else if (mk == SIFT_PMEAS_INT64 || mk == SIFT_PMEAS_NUM64)
			{
				int64		iv;

				Assert(lf->cnt == nelem);
				if (lf->kind != SIFT_CELL_INT)
					return false;
				if (lf->isnull[e])
					continue;
				iv = lf->i[e];
				sift_preagg_add_i64(pm, iv);
				if (mk == SIFT_PMEAS_NUM64)
				{
					pm->flags |= SIFT_PM_IS_NUM64;
					pm->scale = o->schema->cols[leaf].scale;
				}
				if (cd->bin_meas == m + 1)
				{
					((SiftPreaggBins *) sift_pag_bins(cd, grp))->n[sift_pag_bin_i64(cd->bin_cut, iv)]++;
					if (eslot >= 0 && (cd->flags & SIFT_PCUBE_ELEM_ENUM_NN))
						((uint32 *) sift_pag_fact_enum_nn(cd, grp))[eslot]++;
				}
				if (fa != NULL)
				{
					int128		s = sift_i128_from_parts(fa->f.isum_hi[m], fa->f.isum_lo[m]) + (int128) iv;

					fa->f.isum_hi[m] = (int64) (s >> 64);
					fa->f.isum_lo[m] = (uint64) s;
					fa->f.cnt[m]++;
				}
			}
			else
				return false;
		}
		}
	}

	if (per_fact)
	{
		for (int k = 0; k < nrfa; k++)
		{
			SiftPreaggGroupHdr *grp = (SiftPreaggGroupHdr *) sift_pag_group(cd, gran->cells, rfa[k].cell_idx);
			uint64	   *fc = (uint64 *) sift_pag_fact_count(cd, grp);

			(*fc)++;
			for (int m = 0; m < cd->nmeasures; m++)
			{
				double		favg;

				if (rfa[k].f.cnt[m] == 0)
					continue;
				favg = sift_pag_facts_mean(&rfa[k].f, m, cd->meas_kind[m] >= SIFT_PMEAS_F4);
				sift_preagg_add_f8((SiftPreaggMeasure *) sift_pag_fact_meas(cd, grp, m), favg, true,
								   cd->meas_kind[m] == SIFT_PMEAS_F4);
				if (cd->bin_meas == m + 1)
					((SiftPreaggBins *) sift_pag_fact_bins(cd, grp))->n[sift_pag_bin_f8(cd->bin_cut, favg)]++;
			}
		}
	}
	return true;
}
