/* check-memory: allow-allocs correction application buffers are bounded by preagg section size */
/*
 * col/f2/preagg/corr_apply.c - apply Format 2.4 folded delete/update row-delta
 * correction contributions directly to pre-aggregate sections without base rescans.
 */
#include "postgres.h"
#include "core/bounds.h"

#include "col/f2/compact/corr_row.h"
#include "col/f2/part/format.h"
#include "col/f2/preagg/am.h"
#include "col/f2/preagg/distinct.h"
#include "col/f2/preagg/measure.h"
#include "col/f2/preagg/v2.h"
#include "core/memtrack.h"

typedef struct CorrCellBuf
{
	char	   *cells;
	uint32		ncells;
	uint32		cap;
	uint32		csize;
	bool		appended;
	Relation	index;
	const SiftPreaggGran *gran;
	SiftPartBuf	dist;
} CorrCellBuf;

static const SiftCorrVal *
find_corr_val(const SiftCorrVal *vals, uint16 nvals, uint16 leaf)
{
	for (uint16 i = 0; i < nvals; i++)
		if (vals[i].leaf == leaf && (vals[i].isnull & (SIFT_CORR_VAL_GROUP | SIFT_CORR_VAL_CHILD)) == 0)
			return &vals[i];
	return NULL;
}

static bool
find_corr_group(const SiftCorrVal *vals, uint16 nvals, int group_leaf, uint32 *nelem_out)
{
	if (group_leaf < 0)
		return false;
	for (uint16 i = 0; i < nvals; i++)
	{
		if ((vals[i].isnull & SIFT_CORR_VAL_GROUP) && vals[i].leaf == (uint16) group_leaf)
		{
			if (vals[i].val < 0 || vals[i].val > PG_INT32_MAX)
				return false;
			*nelem_out = (uint32) vals[i].val;
			return true;
		}
	}
	return false;
}

static const SiftCorrVal *
find_corr_val_at(const SiftCorrVal *vals, uint16 nvals, uint16 leaf, uint32 elem_idx)
{
	uint32		seen = 0;

	for (uint16 i = 0; i < nvals; i++)
	{
		if (vals[i].leaf != leaf)
			continue;
		if ((vals[i].isnull & (SIFT_CORR_VAL_GROUP | SIFT_CORR_VAL_CHILD)) == 0)
			return &vals[i];
		if ((vals[i].isnull & SIFT_CORR_VAL_CHILD) != 0)
		{
			if (seen == elem_idx)
				return &vals[i];
			seen++;
		}
	}
	return NULL;
}

static bool
dict_enc_find(const SiftDictEnc *de, const char *s, uint32 len, uint32 *code_out)
{
	if (de == NULL)
		return false;
	for (uint32 c = 0; c < de->n; c++)
		if (de->len[c] == len && (len == 0 || memcmp(de->p[c], s, len) == 0))
		{
			*code_out = c;
			return true;
		}
	return false;
}

static bool
corr_decode_dim(const SiftPreaggCubeDesc *cd, int d,
				const SiftDictEnc *const *dicts, int ncols,
				const SiftCorrVal *v, const char *strs, uint32 str_bytes,
				uint16 *null_mask, int64 *key_out)
{
	if (v == NULL)
		return false;
	if (v->isnull & SIFT_CORR_VAL_NULL)
	{
		*null_mask |= UINT16_C(1) << d;
		*key_out = 0;
		return true;
	}
	const SiftPreaggDimKind dk = cd->dim_kind[d];

	if (dk == SIFT_PDIM_INT64)
	{
		*key_out = v->val;
		return true;
	}
	if (dk == SIFT_PDIM_MONTH)
	{
		if (v->val < SIFT_PAG_MONTH_DAY_MIN || v->val > SIFT_PAG_MONTH_DAY_MAX)
			return false;
		*key_out = sift_pag_date_month((int32) v->val);
		return true;
	}
	if (sift_preagg_trunc_stride(dk) != 0)
		return sift_preagg_trunc_value(dk, v->val, key_out);
	if (dk == SIFT_PDIM_DICT32)
	{
		uint32		code = 0;
		uint16		leaf = cd->dim_leaf[d];

		if (leaf >= ncols || dicts == NULL || dicts[leaf] == NULL ||
			v->val < 0 || (uint64) v->val + v->str_len > str_bytes)
			return false;
		if (!dict_enc_find(dicts[leaf], strs + v->val, v->str_len, &code))
			return false;
		*key_out = (int64) code;
		return true;
	}
	return false;
}

static bool
subtract_measure_i64(SiftPreaggMeasure *pm, int64 v)
{
	if (pm->count_nonnull == 0)
		return false;
	if (pm->count_nonnull == 1)
	{
		if (pm->u.i.min_i != v || pm->u.i.max_i != v)
			return false;
		memset(pm, 0, sizeof(*pm));
		return true;
	}
	if (v == pm->u.i.min_i)
	{
		uint32		mc = sift_preagg_extreme_count(pm, SIFT_PM_COUNT_SHIFT_MIN);

		if (mc <= 1 || mc >= SIFT_PM_COUNT_MASK)
			return false;
		sift_preagg_set_extreme_count(pm, SIFT_PM_COUNT_SHIFT_MIN, mc - 1);
	}
	if (v == pm->u.i.max_i)
	{
		uint32		mc = sift_preagg_extreme_count(pm, SIFT_PM_COUNT_SHIFT_MAX);

		if (mc <= 1 || mc >= SIFT_PM_COUNT_MASK)
			return false;
		sift_preagg_set_extreme_count(pm, SIFT_PM_COUNT_SHIFT_MAX, mc - 1);
	}
	sift_preagg_sum_i64(pm, v, -1);
	return true;
}

static bool
corr_val_to_f8(const SiftCorrVal *v, double *out)
{
	if (v->kind == SIFT_CELL_F8)
	{
		memcpy(out, &v->val, sizeof(double));
		return true;
	}
	if (v->kind == SIFT_CELL_INT)
	{
		*out = (double) v->val;
		return true;
	}
	return false;
}

static bool
corr_apply_measure(const SiftPreaggCubeDesc *cd, SiftPreaggGroupHdr *grp, int m,
				   const SiftCorrVal *v, bool is_add, int *bin_out)
{
	const SiftPreaggMeasKind mk = cd->meas_kind[m];
	SiftPreaggMeasure *pm = (SiftPreaggMeasure *) sift_pag_measure(cd, grp, m);

	int			bin = -1;

	if (v->isnull & SIFT_CORR_VAL_NULL)
		return true;
	if (mk == SIFT_PMEAS_INT64)
	{
		if (is_add)
			sift_preagg_add_i64(pm, v->val);
		else if (!subtract_measure_i64(pm, v->val))
			return false;
		if (cd->bin_meas == m + 1)
			bin = sift_pag_bin_i64(cd->bin_cut, v->val);
	}
	else if (mk == SIFT_PMEAS_F4 || mk == SIFT_PMEAS_F8)
	{
		double		f = 0;

		if (!corr_val_to_f8(v, &f))
			return false;
		if (is_add)
			sift_preagg_add_f8(pm, f, true, mk == SIFT_PMEAS_F4);
		else if (!sift_preagg_sub_f8(pm, f, true, mk == SIFT_PMEAS_F4))
			return false;
		if (cd->bin_meas == m + 1)
			bin = sift_pag_bin_f8(cd->bin_cut, f);
	}
	else
		return false;
	if (bin >= 0)
	{
		SiftPreaggBins *bins = (SiftPreaggBins *) sift_pag_bins(cd, grp);

		*bin_out = bin;
		if (is_add)
			bins->n[bin]++;
		else if (bins->n[bin] == 0)
			return false;
		else
			bins->n[bin]--;
	}
	return true;
}

static int
cmp_group_keys(const SiftPreaggCubeDesc *cd, const SiftPreaggGroupHdr *a, const SiftPreaggGroupHdr *b)
{
	for (int d = 0; d < cd->ndims; d++)
	{
		const bool	an = (a->dim_null_mask & (UINT16_C(1) << d)) != 0;
		const bool	bn = (b->dim_null_mask & (UINT16_C(1) << d)) != 0;

		if (an != bn)
			return an ? 1 : -1;
		if (!an && a->keys[d] != b->keys[d])
			return a->keys[d] < b->keys[d] ? -1 : 1;
	}
	return 0;
}

static SiftPreaggGroupHdr *
find_or_add_cell(const SiftPreaggCubeDesc *cd, CorrCellBuf *cb,
				 uint16 null_mask, const int64 *keys, bool create)
{
	SiftPreaggGroupHdr probe = {.dim_null_mask = null_mask};

	for (int d = 0; d < cd->ndims; d++)
		probe.keys[d] = keys[d];
	for (uint32 i = 0; i < cb->ncells; i++)
	{
		SiftPreaggGroupHdr *g = (SiftPreaggGroupHdr *) (cb->cells + (Size) i * cb->csize);

		if (cmp_group_keys(cd, g, &probe) == 0)
			return g;
	}
	if (!create)
		return NULL;
	if (cb->ncells == cb->cap)
	{
		uint32		ncap = cb->cap > 0 ? cb->cap * 2 : 16;

		cb->cells = cb->cells != NULL
			? repalloc(cb->cells, (Size) ncap * cb->csize)
			: palloc((Size) ncap * cb->csize);
		cb->cap = ncap;
	}
	{
		SiftPreaggGroupHdr *g = (SiftPreaggGroupHdr *) (cb->cells + (Size) cb->ncells * cb->csize);

		memset(g, 0, cb->csize);
		g->dim_null_mask = null_mask;
		for (int d = 0; d < cd->ndims; d++)
			g->keys[d] = keys[d];
		cb->ncells++;
		cb->appended = true;
		return g;
	}
}

static bool
corr_dist_read_bytes(CorrCellBuf *cb, const SiftPreaggDistRef *ref, const uint8 **out, bool *need_free)
{
	const uint8 mode = ref->mode & SIFT_PDIST_MODE_MASK;

	*need_free = false;
	if (sift_pag_dist_inline(mode) || mode == SIFT_PDIST_EMPTY || ref->len == 0)
	{
		*out = NULL;
		return true;
	}
	if ((ref->mode & SIFT_PDIST_PATCHED) != 0)
	{
		if ((uint64) ref->off + ref->len > cb->dist.len)
			return false;
		*out = (const uint8 *) (cb->dist.data + ref->off);
		return true;
	}
	*out = sift_preagg_gran_dist_read(cb->index, cb->gran, ref);
	if (*out == NULL)
		return false;
	*need_free = true;
	return true;
}

static bool
corr_dist_add_one(SiftPartBuf *out, const SiftPreaggDistRef *ref, const uint8 *bytes, int64 val,
				  SiftPreaggDistRef *kept)
{
	const uint8 mode = ref->mode & SIFT_PDIST_MODE_MASK;
	SiftPreaggSetWriter w;

	if (mode == SIFT_PDIST_OVERFLOW)
		return false;
	sift_preagg_set_begin(&w, out);
	do
	{
		SiftPreaggDistIter it;
		int64		iv = 0;
		uint32		mult = 0;
		bool		placed = false;

		if (mode == SIFT_PDIST_EMPTY)
		{
			sift_preagg_set_put(&w, val, 1);
			continue;
		}
		if (!sift_preagg_dist_iter_init(&it, ref, bytes))
			return false;
		while (sift_preagg_dist_iter_next(&it, &iv, &mult))
		{
			if (!placed && val < iv)
			{
				sift_preagg_set_put(&w, val, 1);
				placed = true;
			}
			else if (!placed && val == iv)
			{
				if (mult == SIFT_PDIST_MULT_SAT)
					return false;
				sift_preagg_set_put(&w, iv, mult + 1);
				placed = true;
				continue;
			}
			sift_preagg_set_put(&w, iv, mult);
		}
		if (it.bad)
			return false;
		if (!placed)
			sift_preagg_set_put(&w, val, 1);
	} while (sift_preagg_set_next_pass(&w));
	*kept = w.ref;
	return true;
}

static bool
corr_dist_apply(CorrCellBuf *cb, SiftPreaggDistRef *ref, int64 val, bool is_add)
{
	const uint8 mode = ref->mode & SIFT_PDIST_MODE_MASK;
	const uint8 *bytes = NULL;
	bool		need_free = false;
	bool		ok = false;
	SiftPreaggDistRef kept = {0};

	if (mode == SIFT_PDIST_OVERFLOW)
		return false;
	if (!corr_dist_read_bytes(cb, ref, &bytes, &need_free))
		return false;
	if (!need_free && bytes != NULL)
	{
		uint8	   *copy = palloc(ref->len);

		memcpy(copy, bytes, ref->len);
		bytes = copy;
		need_free = true;
	}
	if (is_add)
		ok = corr_dist_add_one(&cb->dist, ref, bytes, val, &kept);
	else
	{
		bool		sat = false;

		ok = sift_preagg_distinct_retract(&cb->dist, ref, bytes, &val, 1, &kept, &sat) && !sat;
	}
	if (need_free)
		pfree((void *) bytes);
	if (!ok)
		return false;
	kept.mode |= SIFT_PDIST_PATCHED;
	*ref = kept;
	return true;
}

typedef struct CorrFactAcc
{
	uint32		cell_idx;
	SiftPagFacts f;
} CorrFactAcc;

static bool
corr_apply_elem_enum(const SiftPreaggCubeDesc *cd, SiftPreaggGroupHdr *grp,
					 const SiftCorrVal *v, const char *strs, uint32 str_bytes,
					 bool is_add, int *eslot_out)
{
	SiftPreaggElemEnum *ee = (SiftPreaggElemEnum *) sift_pag_fact_enum(cd, grp);
	uint64		h;
	int			s;

	*eslot_out = -1;
	if (v == NULL)
		return false;
	if (v->isnull & SIFT_CORR_VAL_NULL)
		return true;
	if (v->val < 0 || (uint64) v->val + v->str_len > str_bytes)
		return false;
	h = sift_pag_enum_hash(strs + v->val, v->str_len);
	for (s = 0; s < SIFT_PAG_ENUM_SLOTS; s++)
	{
		if (ee->hash[s] == h || (is_add && ee->hash[s] == 0))
		{
			if (is_add)
			{
				ee->hash[s] = h;
				ee->cnt[s]++;
			}
			else if (ee->cnt[s] == 0)
				return false;
			else if (--ee->cnt[s] == 0)
				ee->hash[s] = 0;
			*eslot_out = s;
			return true;
		}
	}
	return false;
}

static bool
apply_one_row_cell(const SiftPreaggCubeDesc *cd, const SiftDictEnc *const *dicts, int ncols,
				   CorrCellBuf *cb, const SiftCorrVal *vals, uint16 nvals,
				   const char *strs, uint32 str_bytes, bool is_add, uint32 elem_idx, bool use_elem,
				   CorrFactAcc **rfa, int *nrfa, int *rfa_cap)
{
	uint16		null_mask = 0;
	int64		keys[SIFT_PREAGG_MAX_DIMS] = {0};
	SiftPreaggGroupHdr *grp;
	int			bin = SIFT_PAG_NBINS;
	int			eslot = -1;
	CorrFactAcc *fa = NULL;

	for (int d = 0; d < cd->ndims; d++)
	{
		const SiftCorrVal *v = use_elem
			? find_corr_val_at(vals, nvals, cd->dim_leaf[d], elem_idx)
			: find_corr_val(vals, nvals, cd->dim_leaf[d]);

		if (!corr_decode_dim(cd, d, dicts, ncols, v, strs, str_bytes, &null_mask, &keys[d]))
			return false;
	}

	grp = find_or_add_cell(cd, cb, null_mask, keys, is_add);
	if (grp == NULL)
		return false;
	if (!is_add)
	{
		if (grp->row_count == 0)
			return false;
		grp->row_count--;
	}
	else
		grp->row_count++;

	if (cd->flags & SIFT_PCUBE_ELEM_ENUM)
	{
		const SiftCorrVal *v = use_elem
			? find_corr_val_at(vals, nvals, cd->enum_leaf, elem_idx)
			: find_corr_val(vals, nvals, cd->enum_leaf);

		if (!corr_apply_elem_enum(cd, grp, v, strs, str_bytes, is_add, &eslot))
			return false;
	}
	if (rfa != NULL)
	{
		const uint32 cell_idx = (uint32) (((const char *) grp - (const char *) cb->cells) / cb->csize);

		for (int k = 0; k < *nrfa; k++)
			if ((*rfa)[k].cell_idx == cell_idx)
			{
				fa = &(*rfa)[k];
				break;
			}
		if (fa == NULL)
		{
			if (*nrfa == *rfa_cap)
			{
				*rfa_cap = *rfa_cap == 0 ? 4 : *rfa_cap * 2;
				*rfa = *rfa ? repalloc_array(*rfa, CorrFactAcc, *rfa_cap) : palloc_array(CorrFactAcc, *rfa_cap);
			}
			(*rfa)[*nrfa] = (CorrFactAcc) {.cell_idx = cell_idx};
			fa = &(*rfa)[(*nrfa)++];
		}
	}

	for (int m = 0; m < cd->nmeasures; m++)
	{
		const SiftCorrVal *v = use_elem
			? find_corr_val_at(vals, nvals, cd->meas_leaf[m], elem_idx)
			: find_corr_val(vals, nvals, cd->meas_leaf[m]);

		if (v == NULL)
			return false;
		if (!corr_apply_measure(cd, grp, m, v, is_add, &bin))
			return false;
		if (!(v->isnull & SIFT_CORR_VAL_NULL))
		{
			if (eslot >= 0 && cd->bin_meas == m + 1 && (cd->flags & SIFT_PCUBE_ELEM_ENUM_NN))
			{
				uint32	   *nn = (uint32 *) sift_pag_fact_enum_nn(cd, grp);

				if (is_add)
					nn[eslot]++;
				else if (nn[eslot] == 0)
					return false;
				else
					nn[eslot]--;
			}
			if (fa != NULL)
			{
				const SiftPreaggMeasKind mk = cd->meas_kind[m];

				if (mk == SIFT_PMEAS_F4 || mk == SIFT_PMEAS_F8)
				{
					double		f = 0;

					if (!corr_val_to_f8(v, &f))
						return false;
					sift_pag_fact_add_f8(&fa->f.fsum[m], &fa->f.fcomp[m], &fa->f.flags[m],
										 ++fa->f.cnt[m], f, sift_nan_op(true, mk == SIFT_PMEAS_F4));
				}
				else if (mk == SIFT_PMEAS_INT64)
				{
					int128		s = sift_i128_from_parts(fa->f.isum_hi[m], fa->f.isum_lo[m]) + (int128) v->val;

					fa->f.isum_hi[m] = (int64) (s >> 64);
					fa->f.isum_lo[m] = (uint64) s;
					fa->f.cnt[m]++;
				}
				else
					return false;
			}
		}
	}
	for (int d = 0; d < cd->ndistinct; d++)
	{
		const SiftCorrVal *v = use_elem
			? find_corr_val_at(vals, nvals, cd->dist_leaf[d], elem_idx)
			: find_corr_val(vals, nvals, cd->dist_leaf[d]);
		const int	slot = cd->bin_meas ? d * (SIFT_PAG_NBINS + 1) + bin : d;
		SiftPreaggDistRef *ref = (SiftPreaggDistRef *) sift_pag_dist(cd, grp, slot);

		if (v == NULL)
			return false;
		if (v->isnull & SIFT_CORR_VAL_NULL)
			continue;
		if (!corr_dist_apply(cb, ref, v->val, is_add))
			return false;
	}
	return true;
}

static bool
apply_one_row(const SiftPreaggCubeDesc *cd, int group_leaf, const SiftDictEnc *const *dicts, int ncols,
			  CorrCellBuf *cb, const SiftTransformCorrection *c,
			  const uint8 *payload, uint32 payload_bytes)
{
	SiftCorrRowHdr hdr;
	const SiftCorrVal *vals;
	const char *strs;
	const bool	is_add = (c->kind == SIFT_XFORM_CORR_PREAGG_ADD);
	const bool	per_fact = (cd->flags & SIFT_PCUBE_PER_FACT) != 0;
	CorrFactAcc *rfa = NULL;
	int			nrfa = 0,
				rfa_cap = 0;
	bool		ok;

	if (c->payload_len < sizeof(hdr) || (uint64) c->payload_off + c->payload_len > payload_bytes)
		return false;
	memcpy(&hdr, payload + c->payload_off, sizeof(hdr));
	if (sizeof(hdr) + (uint64) hdr.nvals * sizeof(SiftCorrVal) + hdr.str_bytes != c->payload_len)
		return false;
	vals = (const SiftCorrVal *) (payload + c->payload_off + sizeof(hdr));
	strs = (const char *) (payload + c->payload_off + sizeof(hdr) + (uint64) hdr.nvals * sizeof(SiftCorrVal));

	if (cd->flags & SIFT_PCUBE_ELEMENTS)
	{
		uint32		nelem = 0;

		if (!find_corr_group(vals, hdr.nvals, group_leaf, &nelem))
			return false;
		for (uint32 e = 0; e < nelem; e++)
			if (!apply_one_row_cell(cd, dicts, ncols, cb, vals, hdr.nvals, strs, hdr.str_bytes, is_add, e, true,
									per_fact ? &rfa : NULL, &nrfa, &rfa_cap))
				return false;
		ok = true;
	}
	else
		ok = apply_one_row_cell(cd, dicts, ncols, cb, vals, hdr.nvals, strs, hdr.str_bytes, is_add, 0, false,
								per_fact ? &rfa : NULL, &nrfa, &rfa_cap);
	if (!ok || !per_fact)
		return ok;
	for (int k = 0; k < nrfa; k++)
	{
		SiftPreaggGroupHdr *grp = (SiftPreaggGroupHdr *) (cb->cells + (Size) rfa[k].cell_idx * cb->csize);
		uint64	   *fc = (uint64 *) sift_pag_fact_count(cd, grp);

		if (is_add)
			(*fc)++;
		else if (*fc == 0)
			return false;
		else
			(*fc)--;
		for (int m = 0; m < cd->nmeasures; m++)
		{
			SiftPreaggMeasure *fm;
			double		favg;

			if (rfa[k].f.cnt[m] == 0)
				continue;
			fm = (SiftPreaggMeasure *) sift_pag_fact_meas(cd, grp, m);
			favg = sift_pag_facts_mean(&rfa[k].f, m, cd->meas_kind[m] >= SIFT_PMEAS_F4);
			if (is_add)
				sift_preagg_add_f8(fm, favg, true, cd->meas_kind[m] == SIFT_PMEAS_F4);
			else if (!sift_preagg_sub_f8(fm, favg, true, cd->meas_kind[m] == SIFT_PMEAS_F4))
				return false;
			if (cd->bin_meas == m + 1)
			{
				SiftPreaggBins *bins = (SiftPreaggBins *) sift_pag_fact_bins(cd, grp);
				const int	bin = sift_pag_bin_f8(cd->bin_cut, favg);

				if (is_add)
					bins->n[bin]++;
				else if (bins->n[bin] == 0)
					return false;
				else
					bins->n[bin]--;
			}
		}
	}
	return true;
}

static const SiftPreaggCubeDesc *sort_cd_ctx;

static int
sort_cell_cmp(const void *a, const void *b)
{
	return cmp_group_keys(sort_cd_ctx, (const SiftPreaggGroupHdr *) a, (const SiftPreaggGroupHdr *) b);
}

static bool
corr_matches_filter(const SiftTransformCorrection *c, const SiftPreaggCorrFilter *f,
					uint32 g, bool by_granule)
{
	if (c->source_gen != f->src_gen)
		return false;
	if ((c->flags & SIFT_XFORM_CORR_F_DV) && !f->apply_dv)
		return false;
	if ((c->flags & SIFT_XFORM_CORR_F_CD) && !f->apply_cd)
		return false;
	if (by_granule)
	{
		if (c->src_granule < f->gran_lo || c->src_granule >= f->gran_hi)
			return false;
		return f->out_base + (c->src_granule - f->gran_lo) == g;
	}
	return true;
}

static int
corr_match_any_filter(const SiftTransformCorrection *c, const SiftPreaggCorrFilter *filters,
					  int nfilters, uint32 g, bool by_granule)
{
	for (int fi = 0; fi < nfilters; fi++)
		if (corr_matches_filter(c, &filters[fi], g, by_granule))
			return (filters[fi].reject_dv && (c->flags & SIFT_XFORM_CORR_F_DV) != 0) ? -1 : 1;
	return 0;
}

static bool
emit_corr_granule(SiftPreaggCubeDesc *cd, CorrCellBuf *cb, SiftPartBuf *out_cells, SiftPartBuf *out_dist,
				  uint32 *nlive_out)
{
	const uint32 nd = sift_pag_cell_ndist(cd);
	uint32		nlive = 0;

	if (cb->appended && cb->ncells > 1)
	{
		sort_cd_ctx = cd;
		qsort(cb->cells, cb->ncells, cb->csize, sort_cell_cmp);
	}
	for (uint32 i = 0; i < cb->ncells; i++)
	{
		const SiftPreaggGroupHdr *grp = (const SiftPreaggGroupHdr *) (cb->cells + (Size) i * cb->csize);
		SiftPreaggGroupHdr *dst_grp;

		if (grp->row_count == 0)
			continue;
		if (grp->dim_null_mask != 0)
			cd->flags |= SIFT_PCUBE_NULL_GROUPS;
		sift_part_buf_append(out_cells, grp, cb->csize);
		dst_grp = (SiftPreaggGroupHdr *) (out_cells->data + out_cells->len - cb->csize);
		dst_grp->flags &= ~SIFT_PGRP_DIST_OVERFLOW;
		for (uint32 d = 0; d < nd; d++)
		{
			SiftPreaggDistRef *ref = (SiftPreaggDistRef *) sift_pag_dist(cd, dst_grp, (int) d);
			const uint8 mode = ref->mode & SIFT_PDIST_MODE_MASK;

			if ((ref->mode & SIFT_PDIST_SAT_TOUCHED) != 0)
				return false;
			if (sift_pag_dist_inline(mode))
				ref->mode = mode;
			else if (mode == SIFT_PDIST_EMPTY || mode == SIFT_PDIST_OVERFLOW || ref->len == 0)
			{
				ref->off = (uint32) out_dist->len;
				ref->len = 0;
				ref->mode = mode;
				if (mode == SIFT_PDIST_OVERFLOW)
					dst_grp->flags |= SIFT_PGRP_DIST_OVERFLOW;
			}
			else
			{
				const uint8 *dbytes = NULL;
				bool		need_free = false;
				uint32		off;

				if (!corr_dist_read_bytes(cb, ref, &dbytes, &need_free))
					return false;
				off = (uint32) out_dist->len;
				sift_part_buf_append(out_dist, dbytes, ref->len);
				if (need_free)
					pfree((void *) dbytes);
				ref->off = off;
				ref->mode = mode;
			}
		}
		nlive++;
	}
	*nlive_out = nlive;
	return true;
}

static bool
apply_corr_granule(Relation index, const SiftPreaggPart *pp, int k, uint32 g,
				   SiftPreaggCubeDesc *cd, int group_leaf, const SiftDictEnc *const *dicts, int ncols,
				   bool by_granule, const SiftTransformPreaggCorrs *corrs,
				   const SiftPreaggCorrFilter *filters, int nfilters,
				   SiftPartBuf *out_cells, SiftPartBuf *out_dist, uint32 *nlive_out)
{
	const uint32 csize = sift_pag_cell_size(cd);
	SiftPreaggGran gran;
	CorrCellBuf cb = {.csize = csize, .index = index, .gran = &gran};
	bool		ok = true;

	sift_preagg_gran_read(index, pp, k, g, &gran);
	if (gran.ncells > 0)
	{
		cb.cap = gran.ncells;
		cb.ncells = gran.ncells;
		cb.cells = palloc((Size) gran.ncells * csize);
		memcpy(cb.cells, gran.cells, (Size) gran.ncells * csize);
	}
	/* Apply adds before retractions so an updated extreme (new >= old max or new <= old min) keeps a known bound. */
	for (int pass = 0; pass < 2 && ok; pass++)
	{
		const uint8 want = (pass == 0) ? SIFT_XFORM_CORR_PREAGG_ADD : SIFT_XFORM_CORR_PREAGG_SUB;

		for (uint32 ci = 0; ci < corrs->ncorrs; ci++)
		{
			const SiftTransformCorrection *c = &corrs->corrs[ci];

			if (c->kind != want)
				continue;
			int			m = corr_match_any_filter(c, filters, nfilters, g, by_granule);

			if (m == 0)
				continue;
			if (m < 0 || !apply_one_row(cd, group_leaf, dicts, ncols, &cb, c, corrs->payload, corrs->payload_bytes))
			{
				ok = false;
				break;
			}
		}
	}
	if (ok)
		ok = emit_corr_granule(cd, &cb, out_cells, out_dist, nlive_out);
	if (cb.cells != NULL)
		pfree(cb.cells);
	sift_part_buf_free(&cb.dist);
	return ok;
}

static bool
apply_corr_cube(Relation index, const SiftPreaggPart *pp, int k, uint32 ngranules,
				SiftPreaggCubeDesc *cd, int group_leaf, const SiftDictEnc *const *dicts, int ncols,
				bool by_granule, const SiftTransformPreaggCorrs *corrs,
				const SiftPreaggCorrFilter *filters, int nfilters,
				uint32 *first_ptr, SiftPartBuf *out_cells, SiftPartBuf *out_dist, uint32 *cube_max_out)
{
	uint32		total_cells = 0;
	uint32		cube_max = 0;

	cd->flags &= ~SIFT_PCUBE_NULL_GROUPS;
	for (uint32 g = 0; g < ngranules; g++)
	{
		uint32		nlive = 0;

		if (!apply_corr_granule(index, pp, k, g, cd, group_leaf, dicts, ncols, by_granule,
								corrs, filters, nfilters, out_cells, out_dist, &nlive))
			return false;
		total_cells += nlive;
		first_ptr[g + 1] = total_cells;
		if (nlive > cube_max)
			cube_max = nlive;
	}
	cd->max_groups_per_gran = cube_max;
	*cube_max_out = cube_max;
	return true;
}

bool
sift_preagg_apply_corrections(Relation index, const SiftPreaggIndexSpec *spec,
							  const void *pa_data, uint64 pa_len,
							  const SiftDictEnc *const *dicts, int ncols,
							  uint32 ngranules, bool by_granule,
							  const SiftTransformPreaggCorrs *corrs,
							  const SiftPreaggCorrFilter *filters, int nfilters,
							  void **out_data, uint64 *out_len)
{
	MemoryContext outer = CurrentMemoryContext;
	MemoryContext work_cx;
	SiftSecInput in_sec = {.tag = SEC_PREAGG, .data = (void *) pa_data, .len = pa_len};
	SiftPartIn	pin = {.part_id = SIFT_DERIVED_PART_ID, .level = 1, .ncols = ncols,
		.nrows = 1, .ngranules = ngranules, .sections = &in_sec, .nsections = 1, .inline_extent_cap = -1};
	SiftPartDesc tmp_desc = {0};
	const SiftPart *mp;
	SiftPreaggPart *pp;
	SiftPreaggCubeDesc *cd;
	SiftPartBuf *cells_buf;
	SiftPartBuf dist_buf = {0};
	uint32	   *first_data;
	uint32	  **first_ptrs;
	uint32		max_live = 0;
	int			ncubes;
	bool		ok = false;

	if (spec == NULL || spec->predicate != NIL ||
		pa_data == NULL || pa_len == 0 || corrs == NULL || !corrs->complete)
		return false;
	work_cx = sift_mem_allocset_create(outer, "sift preagg corr apply");
	MemoryContextSwitchTo(work_cx);

	mp = sift_part_in_memory(index, &pin, &tmp_desc);
	pp = sift_preagg_part_open(index, mp);
	if (pp == NULL || pp->hdr.ncubes < 1 || pp->hdr.ncubes > SIFT_PREAGG_MAX_CUBES ||
		pp->hdr.ngranules != ngranules)
		goto cleanup;
	ncubes = pp->hdr.ncubes;
	cd = palloc_array(SiftPreaggCubeDesc, ncubes);
	cells_buf = palloc0_array(SiftPartBuf, ncubes);
	first_data = palloc0_array(uint32, (Size) ncubes * (ngranules + 1));
	first_ptrs = palloc_array(uint32 *, ncubes);

	for (int k = 0; k < ncubes; k++)
	{
		cd[k] = pp->cube[k];
		first_ptrs[k] = first_data + (Size) k * (ngranules + 1);
		if (cd[k].nsketches != 0)
			goto cleanup;
		for (int d = 0; d < cd[k].ndims; d++)
			if (cd[k].dim_kind[d] != SIFT_PDIM_INT64 &&
				cd[k].dim_kind[d] != SIFT_PDIM_DICT32 &&
				cd[k].dim_kind[d] != SIFT_PDIM_MONTH &&
				sift_preagg_trunc_stride(cd[k].dim_kind[d]) == 0)
				goto cleanup;
		for (int m = 0; m < cd[k].nmeasures; m++)
			if (cd[k].meas_kind[m] != SIFT_PMEAS_INT64 &&
				cd[k].meas_kind[m] != SIFT_PMEAS_F4 &&
				cd[k].meas_kind[m] != SIFT_PMEAS_F8)
				goto cleanup;
	}

	for (int k = 0; k < ncubes; k++)
	{
		uint32		cube_max = 0;

		if (!apply_corr_cube(index, pp, k, ngranules, &cd[k], spec->group_leaf, dicts, ncols, by_granule,
							 corrs, filters, nfilters, first_ptrs[k], &cells_buf[k], &dist_buf, &cube_max))
			goto cleanup;
		if (cube_max > max_live)
			max_live = cube_max;
	}
	if (!sift_preagg_v2_cells_fit(ncubes, cd, ngranules, cells_buf, &dist_buf, max_live))
		goto cleanup;
	MemoryContextSwitchTo(outer);
	*out_data = sift_preagg_v2_assemble(ncubes, cd, NULL, ngranules, pp->hdr.flags,
										first_ptrs, cells_buf, &dist_buf, out_len);
	ok = (*out_data != NULL);

cleanup:
	MemoryContextSwitchTo(outer);
	MemoryContextDelete(work_cx);
	return ok;
}
