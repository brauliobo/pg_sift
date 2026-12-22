#include "postgres.h"
#include "core/bounds.h"
#include "core/store/fold.h"

#include "access/sysattr.h"
#include "executor/executor.h"
#include "miscadmin.h"
#include "port/pg_bitutils.h"
#include "utils/memutils.h"

#include "col/f2/agg/preagg_internal.h"
#include "col/f2/agg/preagg_live_int.h"
#include "col/f2/col_delta/idx.h"
#include "col/f2/derived/coverage.h"
#include "col/f2/preagg/cd_stamp.h"
#include "col/f2/preagg/measure.h"
#include "col/f2/store/schema.h"
#include "table/f2/col_delta/col_delta.h"

static const SiftColDeltaPatch *
live_patch_scalar(const SiftF2GranOffer *o, int leaf, uint16 row, SiftCellKind want, bool *null, bool *ok)
{
	const SiftColDeltaPatch *p = sift_col_delta_find_row(o->patch, leaf + 1, row);

	*ok = true;
	if (p == NULL)
		return NULL;
	*null = (p->flags & SIFT_CDCOL_IS_NULL) != 0;
	if (!*null && SIFT_CDCOL_KIND(p->flags) != want)
		*ok = false;
	return p;
}

static bool
live_value(const SiftF2GranOffer *o, const SiftGranuleView *v, int leaf, uint16 row, int64 *value, bool *null)
{
	bool		ok;
	const SiftColDeltaPatch *p = live_patch_scalar(o, leaf, row, SIFT_CELL_INT, null, &ok);

	if (!ok)
		return false;
	if (p == NULL)
		sift_granule_point_ints(v, leaf, &row, 1, value, null);
	else
		*value = *null ? 0 : p->val.i;
	return true;
}

static bool
live_cell_from(const SiftColDeltaGranMap *patch, const SiftGranuleView *v, int leaf, uint16 row,
			   SiftCellKind kind, SiftCell *cell)
{
	const SiftColDeltaPatch *p = patch != NULL ? sift_col_delta_find_row(patch, leaf + 1, row) : NULL;

	*cell = (SiftCell) {0};
	if (p == NULL)
	{
		if (kind == SIFT_CELL_INT)
			sift_granule_point_ints(v, leaf, &row, 1, &cell->i, &cell->isnull);
		else if (kind == SIFT_CELL_F8)
			sift_granule_point_f8(v, leaf, &row, 1, &cell->f, &cell->isnull);
		else if (kind == SIFT_CELL_STR)
		{
			SiftStrCell sc;

			sift_granule_point_strs(v, leaf, &row, 1, &sc);
			cell->isnull = sc.isnull;
			cell->s = sc.p;
			cell->slen = sc.len;
		}
		else
			return false;
		return true;
	}
	cell->isnull = (p->flags & SIFT_CDCOL_IS_NULL) != 0;
	if (cell->isnull)
		return true;
	if (SIFT_CDCOL_KIND(p->flags) != kind)
		return false;
	if (kind == SIFT_CELL_INT)
		cell->i = p->val.i;
	else if (kind == SIFT_CELL_F8)
		cell->f = p->val.f;
	else if (kind == SIFT_CELL_STR)
	{
		cell->s = p->val.s;
		cell->slen = p->vlen;
	}
	else
		return false;
	return true;
}

static bool
predicate_rows(const SiftAggPreagg *pa, const SiftF2GranOffer *o, const SiftColDeltaGranMap *prior_patch,
			   const SiftGranuleView *v, const uint16 *rows,
			   int n, const uint64 *dead, uint16 *remove, int *nr, uint16 *insert, int *ni)
{
	const SiftDerivedBase *base = &pa->stored.binding;
	SiftDerivedPredicate pred = sift_derived_predicate_begin(pa->vet->heap, RelationGetIndexPredicate(pa->stored.index));
	TupleTableSlot *slot = pred.slot;
	bool unknown = false;

	sift_phase_visit(sift_resource_id(col_preagg_overlay, predicate_rows_visits, count));
	for (int i = 0; i < n && !unknown; i++)
	{
		const uint16 row = rows[i];

		for (int after = 0; after <= 1; after++)
		{
			if (after && ((dead[row >> 6] >> (row & 63)) & 1))
				break;
			ExecClearTuple(slot);
			ResetExprContext(pred.context);
			for (int bit = -1; (bit = bms_next_member(pred.attrs, bit)) >= 0;)
			{
				const int att = bit + FirstLowInvalidHeapAttributeNumber;
				const int leaf = base->leaf[att];
				const SiftCellKind kind = base->store->kinds[leaf];
				SiftCell cell;

				if ((kind != SIFT_CELL_INT && kind != SIFT_CELL_F8 && kind != SIFT_CELL_STR) ||
					sift_f2_store_attr_leaves(base->store, base->store->leaf_attno[leaf]) != 1)
				{
					unknown = true;
					break;
				}
				if (!live_cell_from(after ? o->patch : prior_patch, v, leaf, row, kind, &cell))
				{
					unknown = true;
					break;
				}
				slot->tts_isnull[att - 1] = cell.isnull;
				if (!cell.isnull)
					slot->tts_values[att - 1] = sift_derived_scalar_datum(base->store,
						TupleDescAttr(slot->tts_tupleDescriptor, att - 1), leaf, cell, pred.context->ecxt_per_tuple_memory);
			}
			if (unknown)
				break;
			ExecStoreVirtualTuple(slot);
			if (ExecQual(pred.qual, pred.context))
			{
				if (after)
					insert[(*ni)++] = row;
				else
					remove[(*nr)++] = row;
			}
		}
	}
	sift_derived_predicate_end(&pred);
	return !unknown;
}

static bool
live_float(const SiftF2GranOffer *o, const SiftGranuleView *v, int leaf, uint16 row, double *value, bool *null)
{
	bool		ok;
	const SiftColDeltaPatch *p = live_patch_scalar(o, leaf, row, SIFT_CELL_F8, null, &ok);

	if (!ok)
		return false;
	if (p == NULL)
		sift_granule_point_f8(v, leaf, &row, 1, value, null);
	else
		*value = *null ? 0.0 : p->val.f;
	return true;
}

static bool
live_dict_code(const SiftF2GranOffer *o, const SiftGranuleView *v, int leaf, uint16 row,
			   const SiftKeyDict *kd, int64 *code, bool *null)
{
	const SiftColDeltaPatch *p = sift_col_delta_find_row(o->patch, leaf + 1, row);
	const char *bytes;
	uint32		len;

	if (kd == NULL || kd->d.off == NULL || kd->d.bytes == NULL)
		return false;
	if (p == NULL)
	{
		SiftStrCell sc;

		sift_granule_point_strs(v, leaf, &row, 1, &sc);
		*null = sc.isnull;
		if (*null)
			return true;
		bytes = sc.p;
		len = sc.len;
	}
	else
	{
		*null = (p->flags & SIFT_CDCOL_IS_NULL) != 0;
		if (*null)
			return true;
		if (SIFT_CDCOL_KIND(p->flags) != SIFT_CELL_STR)
			return false;
		bytes = p->val.s;
		len = p->vlen;
	}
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

bool
sift_preagg_live_dim_transform(SiftPreaggDimKind dk, int64 *x, bool *null)
{
	if (dk == SIFT_PDIM_NULLFLAG)
	{
		*x = !*null;
		*null = false;
	}
	else if (!*null && dk == SIFT_PDIM_MONTH)
	{
		if (*x < SIFT_PAG_MONTH_DAY_MIN || *x > SIFT_PAG_MONTH_DAY_MAX)
			return false;
		*x = sift_pag_date_month((int32) *x);
	}
	else if (!*null && sift_preagg_trunc_stride(dk) != 0 && !sift_preagg_trunc_value(dk, *x, x))
		return false;
	return true;
}

static bool
append_row(const SiftAggPreagg *pa, const SiftF2GranOffer *o, const SiftGranuleView *v, const SiftPreaggCubeDesc *cd,
		   const SiftPreaggReads *reads, SiftPreaggGran *gran, uint16 row)
{
	const PartBind *pb = &pa->pb;
	SiftPreaggGroupHdr *grp = (SiftPreaggGroupHdr *) sift_pag_group(cd, gran->cells, gran->ncells++);
	int bin = SIFT_PAG_NBINS;
	int64 x;
	double f;
	bool null;

	sift_phase_visit(sift_resource_id(col_preagg_overlay, append_row_visits, count));
	memset(grp, 0, sift_pag_cell_size(cd));
	grp->row_count = 1;
	for (int d = 0; d < cd->ndims; d++)
	{
		const SiftPreaggDimKind dk = cd->dim_kind[d];

		if (dk == SIFT_PDIM_DICT32)
		{
			if (!live_dict_code(o, v, cd->dim_leaf[d], row, &pb->dict[d], &x, &null))
				return false;
		}
		else if (dk == SIFT_PDIM_INT64 || dk == SIFT_PDIM_NULLFLAG || dk == SIFT_PDIM_MONTH ||
				 sift_preagg_trunc_stride(dk) != 0)
		{
			if (!live_value(o, v, cd->dim_leaf[d], row, &x, &null))
				return false;
			if (!sift_preagg_live_dim_transform(dk, &x, &null))
				return false;
		}
		else
			return false;
		if (null)
			grp->dim_null_mask |= (uint16) (1U << d);
		else
			grp->keys[d] = x;
	}
	for (int m = 0; m < cd->nmeasures; m++)
	{
		SiftPreaggMeasure *pm = (SiftPreaggMeasure *) sift_pag_measure(cd, grp, m);
		const SiftPreaggMeasKind mk = cd->meas_kind[m];

		if (!((reads->meas >> m) & 1) && cd->bin_meas != m + 1)
			continue;
		if (mk == SIFT_PMEAS_F4 || mk == SIFT_PMEAS_F8)
		{
			if (!live_float(o, v, cd->meas_leaf[m], row, &f, &null))
				return false;
			if (null)
				continue;
			sift_preagg_add_f8(pm, f, true, mk == SIFT_PMEAS_F4);
			if (cd->bin_meas == m + 1)
			{
				bin = sift_pag_bin_f8(cd->bin_cut, f);
				((SiftPreaggBins *) sift_pag_bins(cd, grp))->n[bin]++;
			}
		}
		else if (mk == SIFT_PMEAS_INT64 || mk == SIFT_PMEAS_NUM64)
		{
			if (!live_value(o, v, cd->meas_leaf[m], row, &x, &null))
				return false;
			if (null)
				continue;
			sift_preagg_add_i64(pm, x);
			if (mk == SIFT_PMEAS_NUM64)
			{
				pm->flags |= SIFT_PM_IS_NUM64;
				pm->scale = o->schema->cols[cd->meas_leaf[m]].scale;
			}
			if (cd->bin_meas == m + 1)
			{
				bin = sift_pag_bin_i64(cd->bin_cut, x);
				((SiftPreaggBins *) sift_pag_bins(cd, grp))->n[bin]++;
			}
		}
		else
			return false;
	}
	for (int d = 0; d < cd->ndistinct; d++)
	{
		const int slot = cd->bin_meas ? d * (SIFT_PAG_NBINS + 1) + bin : d;
		SiftPreaggDistRef *ref = (SiftPreaggDistRef *) sift_pag_dist(cd, grp, slot);
		const uint8 one = 1;
		int			agg_j = -1;

		if (!((reads->dist >> d) & 1))
			continue;
		for (int j = 0; j < pa->spec->naggs; j++)
			if (pb->agg[j].src == ASRC_DIST && pb->agg[j].idx == d)
			{
				agg_j = j;
				break;
			}
		if (agg_j >= 0 && sift_preagg_dict_dim(pb->agg[agg_j].dist_kind))
		{
			uint32		code32;

			if (!live_dict_code(o, v, cd->dist_leaf[d], row, &pb->dist_dict[agg_j], &x, &null))
				return false;
			if (null)
				continue;
			code32 = (uint32) x;
			*ref = (SiftPreaggDistRef) {.off = gran->dist.len,.len = sizeof(code32),
				.mode = SIFT_PDIST_U32_LIST | SIFT_PDIST_PATCHED,.count = 1};
			sift_part_buf_append(&gran->dist, &code32, sizeof(code32));
			continue;
		}
		if (!live_value(o, v, cd->dist_leaf[d], row, &x, &null))
			return false;
		if (null)
			continue;
		*ref = (SiftPreaggDistRef) {.off = gran->dist.len,.len = sizeof(x) + 1,
			.mode = SIFT_PDIST_I64_LIST | SIFT_PDIST_PATCHED,.count = 1};
		sift_part_buf_append(&gran->dist, &x, sizeof(x));
		sift_part_buf_append(&gran->dist, &one, 1);
	}
	return true;
}

static void
changed_rows(const SiftPreaggStored *stored, const SiftColDeltaGranMap *patch, uint64 *changed, uint64 *ignored)
{
	SiftColDeltaPatchIter it;
	bool relevant;

	sift_phase_visit(sift_resource_id(col_preagg_overlay, changed_rows_visits, count));
	if (patch == NULL)
		return;
	relevant = (patch->attnum_bloom & stored->att_bloom) != 0;
	sift_col_delta_patches_all(&it, patch);
	for (const SiftColDeltaPatch *p; (p = sift_col_delta_patch_next(&it)) != NULL;)
	{
		uint64 bit = UINT64_C(1) << (p->row_ordinal & 63);
		int w = p->row_ordinal >> 6;

		if (p->attnum == SIFT_CD_ATT_TID_REMAP)
			ignored[w] |= bit;
		else if (relevant && bms_is_member(p->attnum - 1, stored->inputs))
			changed[w] |= bit;
	}
}

typedef struct LiveFold
{
	const SiftAggPreagg *pa;
	const SiftF2GranOffer *offer;
	const SiftGranuleView *view;
	const SiftPreaggCubeDesc *cube;
	SiftPreaggReads *reads;
	uint32		base;
	int			remove, insert;
	uint32		cell_cap;
	Size		limit, masks;
	MemoryContext cx;
} LiveFold;

static const char *
live_apply(void *work, const void *batch, int sign, void *ctx)
{
	sift_phase_visit(sift_resource_id(col_preagg_overlay, live_apply_visits, count));
	LiveFold   *f = ctx;
	SiftPreaggGran *gran = work;
	const uint16 *rows = batch;

	if (sign < 0)
	{
		uint32		all = gran->ncells;

		gran->ncells = f->base;
		if (!sift_preagg_v2_subtract(f->cube, gran, f->view, rows, f->remove, f->reads))
			return f->reads->minmax ? SIFT_DELTA_EXTREMUM_INVALIDATED : SIFT_DELTA_UNSUBTRACTABLE_CELL;
		gran->ncells = all;
	}
	else if (f->cube->flags & SIFT_PCUBE_ELEMENTS)
	{
		uint32		cell_cap = f->cell_cap > 0 ? f->cell_cap : gran->ncells;

		for (int i = 0; i < f->insert; i++)
			if (!sift_preagg_elem_live_replay_row(f->offer, f->view, f->cube, f->pa->pb.dict, gran, &cell_cap, rows[i]))
				return SIFT_DELTA_UNSUPPORTED_PATCH;
		f->cell_cap = cell_cap;
	}
	else
		for (int i = 0; i < f->insert; i++)
			if (!append_row(f->pa, f->offer, f->view, f->cube, f->reads, gran, rows[i]))
				return SIFT_DELTA_UNSUPPORTED_PATCH;
	*f->reads->peak_bytes = Max(*f->reads->peak_bytes, MemoryContextMemAllocated(f->cx, true));
	return f->masks + *f->reads->peak_bytes > f->limit ? SIFT_DELTA_OVERLAY_MEMORY_LIMIT_SLUG : NULL;
}

static void
live_release(void *summary)
{
	SiftPreaggGran *gran = summary;

	pfree(gran->cells);
	sift_part_buf_free(&gran->dist);
}

static bool
patch_same_val(const SiftColDeltaPatch *a, const SiftColDeltaPatch *b)
{
	if (a == NULL || b == NULL)
		return a == b;
	if (((a->flags ^ b->flags) & SIFT_CDCOL_IS_NULL) != 0)
		return false;
	if (a->flags & SIFT_CDCOL_IS_NULL)
		return true;
	if (SIFT_CDCOL_KIND(a->flags) != SIFT_CDCOL_KIND(b->flags))
		return false;
	switch (SIFT_CDCOL_KIND(a->flags))
	{
		case SIFT_CELL_INT:
			return a->val.i == b->val.i;
		case SIFT_CELL_F8:
			return memcmp(&a->val.f, &b->val.f, sizeof(a->val.f)) == 0;
		case SIFT_CELL_STR:
			return a->vlen == b->vlen && (a->vlen == 0 || memcmp(a->val.s, b->val.s, a->vlen) == 0);
		default:
			return false;
	}
}

static bool
row_patch_changed(const SiftPreaggStored *stored, const SiftColDeltaGranMap *cur, const SiftColDeltaGranMap *prior, uint16 row)
{
	for (int leaf = -1; (leaf = bms_next_member(stored->inputs, leaf)) >= 0;)
	{
		const SiftColDeltaPatch *cp = cur != NULL ? sift_col_delta_find_row(cur, leaf + 1, row) : NULL;
		const SiftColDeltaPatch *pp = prior != NULL ? sift_col_delta_find_row(prior, leaf + 1, row) : NULL;

		if (!patch_same_val(cp, pp))
			return true;
	}
	return false;
}

const char *
sift_agg_preagg_live(SiftAggPreagg *pa, const SiftF2GranOffer *o, const SiftDvGran *baseline,
					 const SiftColDeltaGranMap *prior_patch, SiftPreaggGran *gran, uint32 base_cells,
					 uint32 *work_cap, SiftDeltaStats *cost)
{
	const PartBind *pb = &pa->pb;
	const SiftPreaggCubeDesc *cd = &pb->pp->cube[pb->cube];
	uint64 prior[SIFT_DV_MASK_WORDS] = {0}, dead[SIFT_DV_MASK_WORDS] = {0};
	uint64 changed[SIFT_DV_MASK_WORDS] = {0}, ignored[SIFT_DV_MASK_WORDS] = {0};
	uint16 rows[SIFT_PREAGG_DEAD_MAX];
	uint16 n = 0, add = 0;
	uint16 *remove = rows, *insert;
	int nr = 0, ni = 0;
	static const SiftDeltaFoldOps ops = {sizeof(SiftPreaggGran), live_apply, live_release};
	SiftPreaggGran work = *gran;
	const char *reason;
	const bool partial = RelationGetIndexPredicate(pa->stored.index) != NIL;
	const Size limit = (Size) work_mem * 1024;
	const Size masks = sizeof(prior) + sizeof(dead) + sizeof(changed) + sizeof(ignored) + 2 * sizeof(rows);
	const uint64 max_total = work_cap != NULL ? (uint64) SIFT_PREAGG_DEAD_MAX * 8 : SIFT_PREAGG_DEAD_MAX;
	Size bytes, reserve, peak = 0;
	SiftPreaggReads reads = pb->reads;
	SiftPartDict cdict[SIFT_PREAGG_MAX_DIMS];
	const SiftPartDict *cdict_ptrs[SIFT_PREAGG_MAX_DIMS] = {0};
	bool has_cdict = false;
	bool *want;
	SiftGranuleView view;

	sift_phase_visit(sift_resource_id(col_preagg_overlay, preagg_live_visits, count));
	if (baseline != NULL)
		sift_dv_mask64(baseline, NULL, prior);
	if (o->dead != NULL)
		sift_dv_mask64(o->dead, o->snap, dead);
	if (!sift_preagg_pending_mask(o, dead))
		return SIFT_DELTA_ROW_LIMIT_SLUG;
	changed_rows(&pa->stored, o->patch, changed, ignored);
	if (prior_patch != NULL)
	{
		uint64		prior_ignored[SIFT_DV_MASK_WORDS] = {0};

		changed_rows(&pa->stored, prior_patch, changed, prior_ignored);
	}
	for (int w = 0; w < (o->gd->nrows + 63) / 64; w++)
	{
		uint64 mask = (dead[w] | changed[w]) & ~prior[w];

		if (prior[w] & ~dead[w])
			return "baseline_dv_unavailable";
		cost->ignored += pg_popcount64(ignored[w] & ~changed[w]);
		while (mask)
		{
			const int b = pg_rightmost_one_pos64(mask);
			const uint16 r = (uint16) (w * 64 + b);
			const bool is_dead = ((dead[w] >> b) & 1) != 0;

			mask &= mask - 1;
			if (prior_patch != NULL && !is_dead && !row_patch_changed(&pa->stored, o->patch, prior_patch, r))
				continue;
			if (n == SIFT_PREAGG_DEAD_MAX)
				return SIFT_DELTA_ROW_LIMIT_SLUG;
			rows[n++] = r;
			add += !is_dead;
		}
	}
	if (n == 0)
		return NULL;
	if (!sift_preagg_delta_ok(o->gd->nrows, n) || cost->updates + cost->deletes + n > max_total)
		return SIFT_DELTA_ROW_LIMIT_SLUG;
	for (int j = 0; j < pa->spec->naggs; j++)
		if (pb->agg[j].src == ASRC_HLL)
			reads.sketches = true;
	if (!pa->stored.live || o->phys != NULL || pb->has_cond_stream ||
		(cd->nsketches && reads.sketches) ||
		((cd->flags & (SIFT_PCUBE_ELEMENTS | SIFT_PCUBE_PER_FACT)) &&
		 (cd->ndistinct > 0 || (cd->flags & SIFT_PCUBE_ELEMENTS) == 0 ||
		  (cd->flags & SIFT_PCUBE_PER_FACT) == 0)))
		return "unsupported_cube";
	for (int d = 0; d < cd->ndims; d++)
	{
		if (cd->dim_kind[d] == SIFT_PDIM_IMAGE32)
			return "unsupported_dimension";
		if (cd->dim_kind[d] == SIFT_PDIM_DICT32 && pb->dict[d].d.off != NULL)
		{
			cdict[d] = (SiftPartDict) {.n = pb->dict[d].d.n,.off = (uint32 *) pb->dict[d].d.off,
				.bytes = (char *) pb->dict[d].d.bytes};
			cdict_ptrs[d] = &cdict[d];
			has_cdict = true;
		}
	}
	if (has_cdict)
		reads.cell_dict = cdict_ptrs;
	bytes = (Size) (gran->ncells + add) * sift_pag_cell_size(cd);
	reserve = masks + MemoryContextMemAllocated(pa->gcx, true) + o->gd->data_len +
		(work_cap != NULL && *work_cap >= gran->ncells + add ? 0 : 2 * bytes) + gran->dist.cap +
		(Size) gran->ncells * (4 * sizeof(int32) + sift_pag_cell_ndist(cd) * sizeof(void *)) +
		(Size) n * (cd->ndims + cd->nmeasures + cd->ndistinct) * (sizeof(int64) + sizeof(bool));
	for (const SiftColDeltaGranMap *map = o->patch; map != NULL; map = map->under)
		reserve += sizeof(*map) + (Size) map->npatches * sizeof(SiftColDeltaPatch);
	if (reserve > limit || !AllocSizeIsValid(bytes))
		return SIFT_DELTA_OVERLAY_MEMORY_LIMIT_SLUG;
	want = palloc0_array(bool, o->part->hdr.ncols);
	sift_preagg_v2_subtract_cols(cd, &pb->reads, want);
	if (partial)
		for (int c = -1; (c = bms_next_member(pa->stored.inputs, c)) >= 0;)
			want[c] = true;
	view = sift_agg_correction_view(o, want);
	insert = palloc_array(uint16, n);
	if (partial)
	{
		remove = palloc_array(uint16, n);
		if (!predicate_rows(pa, o, prior_patch, &view, rows, n, dead, remove, &nr, insert, &ni))
			return "unsupported_predicate";
	}
	else
	{
		nr = n;
		for (int i = 0; i < n; i++)
			if (!((dead[rows[i] >> 6] >> (rows[i] & 63)) & 1))
				insert[ni++] = rows[i];
	}
	reads.prior_patch = prior_patch;
	reads.peak_bytes = &peak;
	if (work_cap != NULL)
	{
		const uint32 need = gran->ncells + (uint32) ni;
		const uint32 csize = sift_pag_cell_size(cd);

		if (*work_cap == 0)
		{
			uint32		ncap = Max(need, gran->ncells + 64);
			void	   *copy = palloc((Size) ncap * csize);
			SiftPartBuf dist = {0};

			memcpy(copy, gran->cells, (Size) gran->ncells * csize);
			sift_part_buf_append(&dist, gran->dist.data, gran->dist.len);
			gran->cells = copy;
			gran->dist = dist;
			*work_cap = ncap;
		}
		else if (need > *work_cap)
		{
			uint32		ncap = Max(need, *work_cap * 2);

			gran->cells = repalloc(gran->cells, (Size) ncap * csize);
			*work_cap = ncap;
		}
		{
			LiveFold	lf = {pa, o, &view, cd, &reads, base_cells, nr, ni, *work_cap, limit, masks, pa->gcx};

			reason = nr ? live_apply(gran, remove, -1, &lf) : NULL;
			if (reason == NULL && ni)
				reason = live_apply(gran, insert, 1, &lf);
			if (lf.cell_cap > *work_cap)
				*work_cap = lf.cell_cap;
		}
	}
	else
	{
		LiveFold	lf = {pa, o, &view, cd, &reads, base_cells, nr, ni, gran->ncells + add, limit, masks, pa->gcx};

		work.cells = palloc(bytes);
		memcpy(work.cells, gran->cells, (Size) gran->ncells * sift_pag_cell_size(cd));
		work.dist = (SiftPartBuf) {0};
		sift_part_buf_append(&work.dist, gran->dist.data, gran->dist.len);
		reason = sift_delta_fold(&ops, gran, &work, nr ? remove : NULL, ni ? insert : NULL, &lf);
	}
	cost->peak = Max(cost->peak, masks + peak);
	if (reason)
		return reason;
	cost->updates += add;
	cost->deletes += n - add;
	cost->granules++;
	return NULL;
}

static bool
filter_pred_dead_rows(const SiftPreaggStored *stored, const SiftF2GranOffer *o,
					  uint16 *rows, uint16 *np, bool *pred_ok)
{
	const SiftDerivedBase *base;
	List	   *indpred;
	SiftDerivedPredicate pred;
	bool	   *want;
	SiftGranuleView view;
	uint16		kept = 0;

	if (stored == NULL || (indpred = RelationGetIndexPredicate(stored->index)) == NIL)
	{
		*pred_ok = true;
		return true;
	}
	if (!stored->live || stored->heap == NULL || stored->binding.store == NULL)
	{
		*pred_ok = false;
		return false;
	}
	base = &stored->binding;
	pred = sift_derived_predicate_begin(stored->heap, indpred);
	want = palloc0_array(bool, o->part->hdr.ncols);
	for (int bit = -1; (bit = bms_next_member(pred.attrs, bit)) >= 0;)
	{
		const int	att = bit + FirstLowInvalidHeapAttributeNumber;
		const int	leaf = att > 0 && base->leaf != NULL ? base->leaf[att] : -1;

		if (leaf < 0 || leaf >= o->part->hdr.ncols ||
			base->store->kinds[leaf] != SIFT_CELL_INT ||
			sift_f2_store_attr_leaves(base->store, base->store->leaf_attno[leaf]) != 1)
		{
			sift_derived_predicate_end(&pred);
			*pred_ok = false;
			return false;
		}
		want[leaf] = true;
	}
	view = sift_agg_correction_view(o, want);
	for (int i = 0; i < *np; i++)
	{
		const uint16 row = rows[i];
		TupleTableSlot *slot = pred.slot;

		ExecClearTuple(slot);
		ResetExprContext(pred.context);
		for (int bit = -1; (bit = bms_next_member(pred.attrs, bit)) >= 0;)
		{
			const int	att = bit + FirstLowInvalidHeapAttributeNumber;
			const int	leaf = base->leaf[att];
			SiftCell	cell = {0};

			if (!live_value(o, &view, leaf, row, &cell.i, &cell.isnull))
			{
				sift_derived_predicate_end(&pred);
				*pred_ok = false;
				return false;
			}
			slot->tts_isnull[att - 1] = cell.isnull;
			if (!cell.isnull)
				slot->tts_values[att - 1] = sift_derived_scalar_datum(base->store,
					TupleDescAttr(slot->tts_tupleDescriptor, att - 1), leaf, cell,
					pred.context->ecxt_per_tuple_memory);
		}
		ExecStoreVirtualTuple(slot);
		if (ExecQual(pred.qual, pred.context))
		{
			if (kept != i)
				rows[kept] = row;
			kept++;
		}
	}
	sift_derived_predicate_end(&pred);
	*np = kept;
	*pred_ok = true;
	return true;
}

bool
sift_preagg_elem_live_subtract(SiftPreaggStored *stored, const SiftDerivedRecord *record,
							   const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd,
							   const SiftKeyDict *dicts, const SiftPreaggReads *reads_in,
							   uint64 rel_att_bloom, const Bitmapset *rel_inputs,
							   SiftPreaggGran *gran)
{
	uint64		prior[SIFT_DV_MASK_WORDS] = {0};
	uint64		dead[SIFT_DV_MASK_WORDS] = {0};
	uint64		patched[SIFT_DV_MASK_WORDS] = {0};
	uint16		rows[SIFT_PREAGG_DEAD_MAX];
	uint16		append_rows[SIFT_PREAGG_DEAD_MAX];
	uint16		n = 0,
				nappend = 0;
	SiftPreaggReads reads;
	SiftPartDict cdict[SIFT_PREAGG_MAX_DIMS];
	const SiftPartDict *cdict_ptrs[SIFT_PREAGG_MAX_DIMS] = {0};
	bool		has_cdict = false;
	bool		has_applied_cd = false;
	bool		has_live_patch = false;
	bool	   *want;
	SiftGranuleView view;
	uint32		cell_cap;

	if (stored != NULL)
	{
		const uint64 eff_bloom = rel_inputs != NULL ? rel_att_bloom : stored->att_bloom;
		const Bitmapset *eff_inputs = rel_inputs != NULL ? rel_inputs : stored->inputs;

		if (!sift_preagg_cd_matches_offer(stored, record, o, eff_bloom, eff_inputs, &has_applied_cd))
		{
			const bool	has_batch_cd = record != NULL && (record->link.flags & SIFT_DERIVED_BATCH_CD) != 0;
			const bool	rel_patch = o->patch != NULL && (o->patch->attnum_bloom & eff_bloom) != 0;
			SiftColDeltaPatchIter it;

			if (has_batch_cd || !rel_patch || !stored->live ||
				cd->ndistinct > 0 || cd->nsketches > 0)
				return false;
			sift_col_delta_patches_all(&it, o->patch);
			for (const SiftColDeltaPatch *p; (p = sift_col_delta_patch_next(&it)) != NULL;)
			{
				if (p->attnum == SIFT_CD_ATT_TID_REMAP)
					continue;
				if ((p->flags & SIFT_CDCOL_GROUP_REPLACE) != 0)
				{
					if (!sift_preagg_elem_patch_matches_group(o, cd, p))
						continue;
					patched[p->row_ordinal >> 6] |= UINT64_C(1) << (p->row_ordinal & 63);
					has_live_patch = true;
					continue;
				}
				if (!bms_is_member(p->attnum - 1, eff_inputs))
					continue;
				return false;
			}
			if (!has_live_patch)
				return false;
		}
		if (record != NULL && record->link.src_ndead > 0)
		{
			const SiftDvGran *bg;

			if (stored->granularity != SIFT_PREAGG_GRANULE ||
				(record->link.flags & (SIFT_DERIVED_GRANULE_PAYLOAD | SIFT_DERIVED_UNSETTLED_DV)))
				return sift_preagg_stored_granule(stored, o) != NULL;
			bg = sift_preagg_gran_baseline(stored, record, o);
			if (bg != NULL)
				sift_dv_mask64(bg, NULL, prior);
		}
	}
	if (o->dead != NULL)
		sift_dv_mask64(o->dead, o->snap, dead);
	if (!sift_preagg_pending_mask(o, dead))
		return false;
	for (int w = 0; w < (o->gd->nrows + 63) / 64; w++)
	{
		uint64		mask = (dead[w] | patched[w]) & ~prior[w];

		if (prior[w] & ~dead[w])
			return false;
		while (mask)
		{
			const int	b = pg_rightmost_one_pos64(mask);
			const uint16 r = (uint16) (w * 64 + b);

			if (n == SIFT_PREAGG_DEAD_MAX)
				return false;
			rows[n++] = r;
			if (((patched[w] & ~dead[w]) >> b) & 1)
			{
				if (nappend == SIFT_PREAGG_DEAD_MAX)
					return false;
				append_rows[nappend++] = r;
			}
			mask &= mask - 1;
		}
	}
	if (n == 0)
		return true;
	if (has_applied_cd)
		return false;
	{
		bool		derived_dim = false;
		bool		pred_ok = false;
		SiftDerivedCoverage cov;

		for (int d = 0; d < cd->ndims; d++)
			if (cd->dim_leaf[d] >= SIFT_DERIVED_LEAF_BASE)
				derived_dim = true;
		if (!filter_pred_dead_rows(stored, o, rows, &n, &pred_ok) ||
			!filter_pred_dead_rows(stored, o, append_rows, &nappend, &pred_ok))
			return false;
		if (n == 0 && nappend == 0)
			return true;
		cov = sift_derived_classify_leaf(&(SiftDerivedLeafInput) {
			.has_derived = true,
			.live_enabled = stored == NULL || (stored->live && pred_ok),
			.has_dv_delta = true,
			.baseline_valid = true,
			.delta_bounded = !derived_dim && sift_preagg_delta_ok(o->gd->nrows, Max(n, nappend)) && o->phys == NULL
		});
		if (cov != SIFT_COV_CORRECT)
			return false;
	}
	reads = *reads_in;
	for (int d = 0; dicts != NULL && d < cd->ndims; d++)
		if (cd->dim_kind[d] == SIFT_PDIM_DICT32 && dicts[d].d.off != NULL)
		{
			cdict[d] = (SiftPartDict) {.n = dicts[d].d.n,.off = (uint32 *) dicts[d].d.off,
				.bytes = (char *) dicts[d].d.bytes};
			cdict_ptrs[d] = &cdict[d];
			has_cdict = true;
		}
	if (has_cdict)
		reads.cell_dict = cdict_ptrs;
	want = palloc0_array(bool, o->part->hdr.ncols);
	sift_preagg_v2_subtract_cols(cd, &reads, want);
	view = sift_agg_correction_view(o, want);
	cell_cap = gran->ncells + nappend;
	{
		const Size	csize = sift_pag_cell_size(cd);
		void	   *cells = palloc((Size) cell_cap * csize);

		memcpy(cells, gran->cells, (Size) gran->ncells * csize);
		gran->cells = cells;
		gran->cx = CurrentMemoryContext;
	}
	gran->borrowed = false;
	gran->span = NULL;
	if (n > 0 && !sift_preagg_v2_subtract(cd, gran, &view, rows, n, &reads))
		return false;
	for (uint16 i = 0; i < nappend; i++)
		if (!sift_preagg_elem_live_replay_row(o, &view, cd, dicts, gran, &cell_cap, append_rows[i]))
			return false;
	return true;
}
