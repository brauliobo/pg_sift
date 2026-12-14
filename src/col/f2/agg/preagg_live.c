#include "postgres.h"
#include "core/bounds.h"
#include "core/store/fold.h"

#include "access/sysattr.h"
#include "executor/executor.h"
#include "miscadmin.h"
#include "port/pg_bitutils.h"
#include "utils/memutils.h"

#include "col/f2/agg/preagg_internal.h"
#include "col/f2/col_delta/idx.h"
#include "col/f2/preagg/measure.h"
#include "col/f2/store/schema.h"
#include "table/f2/col_delta/col_delta.h"

static bool
live_value(const SiftF2GranOffer *o, const SiftGranuleView *v, int leaf, uint16 row, int64 *value, bool *null)
{
	const SiftColDeltaPatch *p = sift_col_delta_find_row(o->patch, leaf + 1, row);

	if (p == NULL)
		sift_granule_point_ints(v, leaf, &row, 1, value, null);
	else
	{
		*null = (p->flags & SIFT_CDCOL_IS_NULL) != 0;
		if (!*null && SIFT_CDCOL_KIND(p->flags) != SIFT_CELL_INT)
			return false;
		*value = *null ? 0 : p->val.i;
	}
	return true;
}

static bool
predicate_rows(const SiftAggPreagg *pa, const SiftF2GranOffer *o, const SiftGranuleView *v, const uint16 *rows,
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
				SiftCell cell = {0};

				if (base->store->kinds[leaf] != SIFT_CELL_INT ||
					sift_f2_store_attr_leaves(base->store, base->store->leaf_attno[leaf]) != 1)
				{
					unknown = true;
					break;
				}
				if (!after)
					sift_granule_point_ints(v, leaf, &row, 1, &cell.i, &cell.isnull);
				else if (!live_value(o, v, leaf, row, &cell.i, &cell.isnull))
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
append_row(const SiftF2GranOffer *o, const SiftGranuleView *v, const SiftPreaggCubeDesc *cd,
		   const SiftPreaggReads *reads, SiftPreaggGran *gran, uint16 row)
{
	SiftPreaggGroupHdr *grp = (SiftPreaggGroupHdr *) sift_pag_group(cd, gran->cells, gran->ncells++);
	int bin = SIFT_PAG_NBINS;
	int64 x;
	bool null;

	sift_phase_visit(sift_resource_id(col_preagg_overlay, append_row_visits, count));
	memset(grp, 0, sift_pag_cell_size(cd));
	grp->row_count = 1;
	for (int d = 0; d < cd->ndims; d++)
	{
		if (cd->dim_kind[d] != SIFT_PDIM_INT64 || !live_value(o, v, cd->dim_leaf[d], row, &x, &null))
			return false;
		if (null)
			grp->dim_null_mask |= 1 << d;
		else
			grp->keys[d] = x;
	}
	for (int m = 0; m < cd->nmeasures; m++)
	{
		SiftPreaggMeasure *pm = (SiftPreaggMeasure *) sift_pag_measure(cd, grp, m);

		if (!((reads->meas >> m) & 1) && cd->bin_meas != m + 1)
			continue;
		if (cd->meas_kind[m] != SIFT_PMEAS_INT64 || !live_value(o, v, cd->meas_leaf[m], row, &x, &null))
			return false;
		if (null)
			continue;
		sift_preagg_add_i64(pm, x);
		if (cd->bin_meas == m + 1)
		{
			bin = sift_pag_bin_i64(cd->bin_cut, x);
			((SiftPreaggBins *) sift_pag_bins(cd, grp))->n[bin]++;
		}
	}
	for (int d = 0; d < cd->ndistinct; d++)
	{
		const int slot = cd->bin_meas ? d * (SIFT_PAG_NBINS + 1) + bin : d;
		SiftPreaggDistRef *ref = (SiftPreaggDistRef *) sift_pag_dist(cd, grp, slot);
		const uint8 one = 1;

		if (!((reads->dist >> d) & 1))
			continue;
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
	const SiftF2GranOffer *offer;
	const SiftGranuleView *view;
	const SiftPreaggCubeDesc *cube;
	SiftPreaggReads *reads;
	uint32		base;
	int			remove, insert;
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
	else
		for (int i = 0; i < f->insert; i++)
			if (!append_row(f->offer, f->view, f->cube, f->reads, gran, rows[i]))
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

const char *
sift_agg_preagg_live(SiftAggPreagg *pa, const SiftF2GranOffer *o, const SiftDvGran *baseline,
					 SiftPreaggGran *gran, uint32 base_cells, SiftDeltaStats *cost)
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
	Size bytes, reserve, peak = 0;
	SiftPreaggReads reads = pb->reads;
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
	for (int w = 0; w < (o->gd->nrows + 63) / 64; w++)
	{
		uint64 mask = (dead[w] | changed[w]) & ~prior[w];

		if (prior[w] & ~dead[w])
			return "baseline_dv_unavailable";
		cost->ignored += pg_popcount64(ignored[w] & ~changed[w]);
		while (mask)
		{
			const int b = pg_rightmost_one_pos64(mask);

			if (n == SIFT_PREAGG_DEAD_MAX)
				return SIFT_DELTA_ROW_LIMIT_SLUG;
			rows[n++] = w * 64 + b;
			add += !((dead[w] >> b) & 1);
			mask &= mask - 1;
		}
	}
	if (n == 0)
		return NULL;
	if (!sift_preagg_delta_ok(o->gd->nrows, n) || cost->updates + cost->deletes + n > SIFT_PREAGG_DEAD_MAX)
		return SIFT_DELTA_ROW_LIMIT_SLUG;
	if (!pa->stored.live || o->phys != NULL || cd->flags & (SIFT_PCUBE_ELEMENTS | SIFT_PCUBE_PER_FACT) ||
		cd->nsketches || pb->reads.float_sum)
		return "unsupported_cube";
	for (int d = 0; d < cd->ndims; d++)
		if (sift_preagg_dict_dim(cd->dim_kind[d]))
			return "unsupported_dimension";
	for (int j = 0; j < pa->spec->naggs; j++)
		if (pb->agg[j].src == ASRC_DIST && sift_preagg_dict_dim(pb->agg[j].dist_kind))
			return "unsupported_distinct";
	bytes = (Size) (gran->ncells + add) * sift_pag_cell_size(cd);
	reserve = masks + MemoryContextMemAllocated(pa->gcx, true) + o->gd->data_len + 2 * bytes + gran->dist.cap +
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
		if (!predicate_rows(pa, o, &view, rows, n, dead, remove, &nr, insert, &ni))
			return "unsupported_predicate";
	}
	else
	{
		nr = n;
		for (int i = 0; i < n; i++)
			if (!((dead[rows[i] >> 6] >> (rows[i] & 63)) & 1))
				insert[ni++] = rows[i];
	}
	reads.peak_bytes = &peak;
	work.cells = palloc(bytes);
	memcpy(work.cells, gran->cells, (Size) gran->ncells * sift_pag_cell_size(cd));
	work.dist = (SiftPartBuf) {0};
	sift_part_buf_append(&work.dist, gran->dist.data, gran->dist.len);
	reason = sift_delta_fold(&ops, gran, &work, nr ? remove : NULL, ni ? insert : NULL,
							 &(LiveFold) {o, &view, cd, &reads, base_cells, nr, ni, limit, masks, pa->gcx});
	cost->peak = Max(cost->peak, masks + peak);
	if (reason)
		return reason;
	cost->updates += add;
	cost->deletes += n - add;
	cost->granules++;
	return NULL;
}
