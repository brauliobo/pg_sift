/*
 * col/f2/store/scan.c - the scan of a sift_table for the aggregates and the other readers of columns (col/f2/store/scan.h), and the granules of a sift_col index or a sift_table one part at a
 * time for a reader that pulls them.
 *
 * The parts come from the manifest as of now (the slabs written out as parts), the partitions and the parts are ruled out by the time window of the predicates, by the key ranges and the marks of the
 * whole key, and by the generations a projection stands for; the rows of a granule are those the versions of the table show to the snapshot (SEC_VERS, the deletion vector, the pending deletes), with
 * the column deltas laid over the decoded columns and the columns a part lacks or wrote in another form read through its map. A sift_col index has no versions of its own: its rows are those its
 * deletion vectors and pending deletes leave, and the heap decides the rest (the reader vets them, as the sink of sift_f2_scan_sink does). The push scan of a sift_col index is the business of its own
 * driver (f2_scan.c).
 */
#include "postgres.h"

#include "core/scan_types.h"

#include "access/htup_details.h"
#include "lib/ilist.h"
#include "pgstat.h"
#include "port/pg_bitutils.h"
#include "utils/memutils.h"
#include "utils/rel.h"

#include "col/f2/f2.h"
#include "col/f2/cache.h"
#include "col/f2/gbuf/gbuf.h"
#include "col/f2/marks.h"
#include "col/f2/part/pin_scan.h"
#include "col/f2/pred/pred.h"
#include "col/f2/scan/bridge_core.h"
#include "col/f2/store/schema.h"
#include "col/f2/view.h"
#include "col/f2/store/scan.h"
#include "col/f2/store/scan_int.h"
#include "col/f2/key/plan.h"
#include "col/f2/l0/stage.h"
#include "col/f2/part/vis.h"
#include "col/f2/del/pend.h"
#include "core/errctx.h"
#include "col/f2/pin_win.h"
#include "col/f2/slab_view.h"
#include "core/memtrack.h"
#include "core/tidbridge.h"
#include "table/f2/blob.h"
#include "table/f2/col_delta/cddir_xlog.h"
#include "table/f2/col_delta/col_delta.h"
#include "table/f2/tbl.h"

/* ---- the rows of a granule: what each host shows to the snapshot ---- */

static bool
table_row(SiftStorePart *p, uint16 r)
{
	return sift_tbl_f2_vis_row(&p->s->tvis, p->r->gb, r, p->px) && !sift_pdel_idx_has(p->s->staged_px, p->r->tids[r]);
}

static void
index_granule(SiftStorePart *p)
{
	SiftF2PartPin *pin = p->r->gb->pin;
	Relation rel = p->s->o->rel;
	const SiftDvGran *dg = sift_f2_pin_dv_granule(rel, pin, p->r->gb->granule_id);
	p->r->any_dead = dg != NULL && sift_dv_mask64(dg, p->s->o->snap, p->r->dead) > 0;
	p->r->pend_hit = p->px != NULL && sift_pdel_idx_may_hit_granule(p->px, &sift_f2_pin_tidx(rel, pin)[p->r->gb->granule_id]);
}

static bool
index_row(SiftStorePart *p, uint16 r)
{
	return !(p->r->any_dead && ((p->r->dead[r >> 6] >> (r & 63)) & 1)) && !(p->r->pend_hit && sift_pdel_idx_has(p->px, p->r->tids[r]));
}

static const RowVis table_vis = {NULL, table_row};
static const RowVis index_vis = {index_granule, index_row};

static SiftPendDelIndex *table_pending(SiftStoreScan *s, uint64 part_id, BlockNumber pd_head) { return sift_tbl_f2_pending_index_head(s->o->rel, part_id, pd_head, s->o->snap); }
static SiftPendDelIndex *index_pending(SiftStoreScan *s, uint64 part_id, BlockNumber pd_head) { return sift_f2_pending_index_head(s->o->rel, part_id, pd_head, s->o->snap, s->staged_px); }

/* ---- a granule ---- */

/* the rows of the loaded granule as a batch; false when no row is left */
static bool
granule_batch(SiftStorePart *p, SiftF2Batch *b)
{
	const SiftStoreScan *s = p->s;
	SiftPartRead *r = p->r;
	const int	n = r->gb->nrows;
	uint64		candidates[SIFT_DV_MASK_WORDS],
				keep[SIFT_DV_MASK_WORDS];
	uint16		sparse_rows[SIFT_POINT_ROWS_MAX];
	bool		need_tids_early,
				pdel_checked = false,
				any_undecided = false;
	uint32		live = 0;
	int			any = 0,
				nsparse;
	float4	   *bscores = NULL;
	memset(r->live, 0, sizeof(r->live));
	memset(r->maybe, 0, sizeof(r->maybe));
	if (!sift_store_init_point_cands(p, n, candidates))
		return false;
	sift_scan_mask_intersect(r->row_mask, candidates, n);
	if (sift_scan_mask_empty(candidates, n))
		return false;

	need_tids_early = s->o->bridge != NULL || (s->vis == &table_vis && (s->tvis.serializable || s->o->snap->snapshot_type != SNAPSHOT_MVCC));
	if (s->vis == &table_vis && !need_tids_early)
	{
		uint64		vis[SIFT_DV_MASK_WORDS];
		sift_tbl_f2_vis_granule(&p->s->tvis, r->gb, NULL, vis);
		for (int w = 0; w * 64 < n; w++)
			candidates[w] &= vis[w];
	}
	else
	{
		if (s->vis->granule != NULL)
			s->vis->granule(p);
		if (s->vis != &table_vis && !need_tids_early)
		{
			for (int w = 0; r->any_dead && w * 64 < n; w++)
				candidates[w] &= ~r->dead[w];
		}
		else
		{
			sift_store_ensure_want_chunks(p, NULL, true);
			r->tids = sift_f2_gbuf_tids(r->gb);
			if (s->o->bridge != NULL && s->o->bridge->scores != NULL)
				bscores = MemoryContextAllocZero(r->gcx, SIFT_GRANULE_ROWS * sizeof(float4));
			for (int w = 0; w * 64 < n; w++)
				for (uint64 bits = candidates[w]; bits != 0; bits &= bits - 1)
				{
					const int	row = w * 64 + pg_rightmost_one_pos64(bits);
					float4		score = 0;
					if (!s->vis->row(p, (uint16) row) ||
						(s->o->bridge != NULL && sift_tidbridge_probe_tid(s->o->bridge, r->tids[row], &score) == SIFT_TIDPROBE_NO))
						candidates[w] &= ~(UINT64CONST(1) << (row & 63));
					else if (bscores != NULL)
						bscores[row] = score;
				}
			pdel_checked = true;
		}
	}
	if (sift_scan_mask_empty(candidates, n))
		return false;
	if (s->o->npreds > 0)
	{
		if ((live = sift_store_filter_chunks(p, r->gb->granule_id, candidates)) == 0)
			return false;
		for (int k = 0; k < s->o->npreds; k++)
			any_undecided |= !r->decided[k];
	}
	else
		live = sift_lf_count(candidates, (uint32) n);
	for (int w = 0; w * 64 < n; w++)
		r->live[w] = candidates[w];
	if (!pdel_checked)
		sift_store_filter_deferred_pdel(p, n, s->vis == &table_vis);
	if (any_undecided)
		sift_store_eval_undecided(p, n, live, r->live);
	for (int w = 0; w * 64 < n; w++)
		any += pg_popcount64(keep[w] = r->live[w] | r->maybe[w]);
	if (any == 0)
		return false;
	sift_store_ensure_want_chunks(p, s->out_want, !s->o->tids_unneeded);
	r->tids = s->o->tids_unneeded ? NULL : sift_f2_gbuf_tids(r->gb);
	nsparse = sift_store_extract_sparse_rows(keep, (uint32) any, n, sparse_rows);
	sift_store_scan_load_views(p, s->out_want, keep, nsparse > 0 ? sparse_rows : NULL, nsparse);
	sift_store_scan_refuse_unsure(p);
	*b = (SiftF2Batch) {.views = r->views,.tid = r->tids,.live = r->live,.scores = bscores,.maybe = r->maybe,.n = n};
	return true;
}

/* no row of the addresses [tid_min, tid_max] of a part of the partition is on a block of the ctid range of the scan; a column delta may give its rows other addresses */
static bool
tid_excludes(const SiftStoreScan *s, bool has_col_delta, uint64 tid_min, uint64 tid_max) { return s->o->tid_range && sift_f2_tid_range_excludes(s->o->tid_lo, s->o->tid_hi, has_col_delta, tid_min, tid_max); }

static bool
part_wanted(const SiftStoreScan *s, int part_idx, const SiftPartDesc *d, const bool dirty[SIFT_MANIFEST_TIME_COLS])
{
	const bool	has_cd = s->view->tails != NULL ? s->view->tails[part_idx].has_col_delta : sift_part_has_col_delta(s->o->rel, &s->view->partitions[part_idx]);
	if (sift_store_gen_skipped(s->o->skip_gens, s->o->nskip_gens, d->part_gen) || !sift_f2_part_overlaps(d, &s->ks) || tid_excludes(s, has_cd, d->tid_min, d->tid_max))
		return false;
	for (int k = 0; k < SIFT_MANIFEST_TIME_COLS; k++)
	{
		SiftStoreTimeWindow w = {.use = s->tw.use[k],.lo = s->tw.lo[k],.hi = s->tw.hi[k]};
		if (!sift_store_time_may_hold(&w, (d->flags & (k == 0 ? SIFT_PART_FLAG_HAS_TIME0 : SIFT_PART_FLAG_HAS_TIME1)) != 0, d->time_min[k], d->time_max[k], dirty[k]))
			return false;
	}
	return true;
}

const int16 *
sift_f2_store_part_phys(const SiftF2Store *store, const SiftF2ColMap *map, MemoryContext cx)
{
	int16	   *phys;
	if (map == NULL)
		return NULL;
	phys = MemoryContextAlloc(cx, sizeof(int16) * store->ncols);
	for (int leaf = 0; leaf < store->ncols; leaf++)
		phys[leaf] = sift_cmap_direct_col(map, leaf);
	return phys;
}

static void
part_read_begin(SiftStorePart *p)
{
	const SiftStoreScan *s = p->s;
	p->cx = sift_mem_allocset_create(s->cx, "sift f2 store scan part");
	p->r = MemoryContextAllocZero(p->cx, sizeof(SiftPartRead));
	p->r->gcx = sift_mem_allocset_create(p->cx, "sift f2 store scan granule");
	p->r->views = MemoryContextAllocZero(p->cx, sizeof(ColView) * s->store->ncols);
	p->r->active = MemoryContextAlloc(p->cx, sizeof(int) * Max(s->ncheck, 1));
}

typedef struct GranRank
{
	int64		rank;
	uint32		g;
} GranRank;

static int
gran_rank_cmp(const void *a, const void *b)
{
	const GranRank *x = a,
			   *y = b;

	return x->rank != y->rank ? (x->rank < y->rank ? -1 : 1) : (x->g > y->g) - (x->g < y->g);
}

/* Where granule g stands for the bound, the lower the better: the best value of its zone of the bound's leaf (its greatest for a descending order), first a granule whose zone does not say */
static int64
granule_rank(const SiftStorePart *p, const SiftZone *zones, uint32 g)
{
	const SiftF2Bound *b = p->s->o->bound;
	const SiftZone *z = zones != NULL ? &zones[g] : NULL;
	if (z == NULL || !sift_zone_has_int_range(z) || (b->nulls_first && z->nnull > 0))
		return PG_INT64_MIN;
	return b->desc ? ~z->max : z->min;
}

/* A scan with a bound reads the granules of a part best first, so that the heap is filled by the rows that rule the other granules out */
static void
part_order_granules(SiftStorePart *p)
{
	const int	bleaf = p->s->o->bound_leaf,
				leaf = p->r->phys != NULL ? p->r->phys[bleaf] : bleaf;
	const SiftZone *zones = leaf >= 0 ? sift_f2_pin_zones(p->s->o->rel, p->pin, leaf) : NULL;
	GranRank   *ranks;
	uint32		n = 0;
	for (int i = 0; i < p->r->nspans; i++)
		n += p->r->spans.items[i][1] - p->r->spans.items[i][0];
	ranks = MemoryContextAlloc(p->cx, sizeof(GranRank) * Max(n, 1));
	p->r->order = MemoryContextAlloc(p->cx, sizeof(uint32) * Max(n, 1));
	n = 0;
	for (int i = 0; i < p->r->nspans; i++)
		for (uint32 g = p->r->spans.items[i][0]; g < p->r->spans.items[i][1]; g++)
			ranks[n++] = (GranRank) {granule_rank(p, zones, g), g};
	qsort(ranks, n, sizeof(GranRank), gran_rank_cmp);
	for (uint32 i = 0; i < n; i++)
		p->r->order[i] = ranks[i].g;
	p->r->norder = n;
	p->rank = n > 0 ? ranks[0].rank : PG_INT64_MAX;
}

static void
part_open_pin(SiftStorePart *p)
{
	SiftStoreScan *s = p->s;
	part_read_begin(p);
	sift_f2_pin_slot_attach(sift_f2_pin_open(s->o->rel, s->store, p->d, (uint32) p->e->part_id), &p->pin_slot, &p->pin);
	p->pin->ext_holds++;
	if (s->o->gran_sink != NULL && p->pin->part->read_page == NULL)
		p->pin->part->read_page = MemoryContextAllocZero(p->pin->cx, sizeof(SiftPartReadPage));
	p->r->nspans = sift_f2_granule_spans(s->o->rel, p->pin->part, &s->f, &s->ks, &s->plan, &p->r->spans, p->cx);
	p->r->g = p->r->nspans > 0 ? p->r->spans.items[0][0] : 0;
	sift_store_scan_init_phys(p);
	if (!sift_store_filter_part_init(p))
		p->r->nspans = 0;
	if (s->o->bound != NULL)
		part_order_granules(p);
	p->started = true;
}

/* How the table knows the rows of the granule: the inserters of all of them are settled for an MVCC snapshot of a transaction that is not serializable, or they are asked one by one */
static SiftF2GranVis
granule_vis(const SiftStorePart *p, uint32 g)
{
	const SiftStoreScan *s = p->s;
	const bool settled = !s->tvis.serializable && s->o->snap->snapshot_type == SNAPSHOT_MVCC &&
		sift_vis_granule_inserts_settled(p->d, &p->pin->gdir[g], sift_vis_snap_xmin(s->o->snap));
	return settled ? SIFT_GVIS_SETTLED : SIFT_GVIS_PER_ROW;
}

/* The zone and the exception of granule g of the leaf of each predicate, as the part holds the leaf */
static void
offer_zones(const SiftStorePart *p, uint32 g)
{
	const SiftStoreScan *s = p->s;
	int			nexc;
	const SiftVariantExcSummary *exc = sift_f2_pin_exc(s->o->rel, p->pin, &nexc);
	for (int k = 0; k < s->o->npreds; k++)
	{
		const int	leaf = p->r->phys != NULL ? p->r->phys[s->o->preds[k].col] : s->o->preds[k].col;
		const SiftZone *zones = leaf >= 0 ? sift_f2_pin_zones(s->o->rel, p->pin, leaf) : NULL;
		s->offer_zones[k] = zones != NULL ? &zones[g] : NULL;
		s->offer_exceptions[k] = leaf < 0 || sift_f2_exc_blocks_pred(s->o->rel, p->pin, p->pin->part, &s->store->schema->cols[s->o->preds[k].col], &s->o->preds[k], exc, nexc, g, leaf);
	}
}

/* The granule of a table offered to the sink of the scan before a byte of it is read: true when the sink answered it */
bool
sift_store_granule_answered(SiftStorePart *p, uint32 g)
{
	const SiftStoreScan *s = p->s;
	SiftF2PartPin *pin = p->pin;
	const SiftStoreScanOpts *o = s->o;
	if (o->gran_sink == NULL || s->vis != &table_vis || o->bridge != NULL ||
		(s->staged_px != NULL && sift_pdel_idx_may_hit_granule(s->staged_px, &sift_f2_pin_tidx(o->rel, pin)[g])))
		return false;
	offer_zones(p, g);
	return o->gran_sink(o->gran_arg, &(SiftF2GranOffer) {.rel = o->rel,.part = pin->part,.desc = p->d,.schema = s->store->schema,.g = g,.gd = &pin->gdir[g],
						 .dead = sift_f2_pin_dv_granule(o->rel, pin, g),.snap = o->snap,.preds = o->preds,.psets = s->psets,.npreds = o->npreds,.decided = s->offer_decided,
						 .zones = s->offer_zones,.exceptions = s->offer_exceptions,.pend_hit = p->px != NULL && sift_pdel_idx_may_hit_granule(p->px, &sift_f2_pin_tidx(o->rel, pin)[g]),
						 .patch = sift_col_delta_scan_granule(s->delta, p->e, pin, g),.patch_attno = s->store->leaf_attno,.px = p->px,.vis = granule_vis(p, g),.phys = p->r->phys});
}

static void
part_give_back_pin(SiftStorePart *p)
{
	SiftF2PartPin *pin = p->pin;
	if (pin != NULL)
	{
		sift_f2_pin_slot_detach(&p->pin_slot);
		pin->ext_holds--;
		sift_f2_pin_release(pin);
	}
}

static void
part_release_pin(SiftStorePart *p)
{
	if (p->r == NULL)
		return;
	part_give_back_pin(p);
	MemoryContextDelete(p->cx);
	p->cx = NULL;
	p->r = NULL;
}

static void
part_release_granule(SiftStorePart *p)
{
	if (p->r == NULL)
		return;
	if (p->r->gb != NULL) { p->r->gb->ext_holds--; sift_f2_gbuf_unref(p->r->gb); }
	p->r->gb = NULL;
	memset(p->r->views, 0, sizeof(ColView) * p->s->store->ncols);
	MemoryContextReset(p->r->gcx);
}

static bool
part_next_granule_id(SiftStorePart *p, uint32 *g)
{
	if (p->r->order != NULL)
	{
		if (p->r->next == p->r->norder)
			return false;
		*g = p->r->order[p->r->next++];
		return true;
	}
	while (p->r->span < p->r->nspans)
	{
		if (p->r->has_cands)
		{
			uint32		cand_g = sift_point_cands_next(&p->r->cands, p->r->g);
			if (cand_g < p->r->spans.items[p->r->span][1])
			{
				p->r->g = cand_g + 1;
				*g = cand_g;
				return true;
			}
			p->r->g = p->r->spans.items[p->r->span][1];
		}
		else if (p->r->g < p->r->spans.items[p->r->span][1])
		{
			*g = p->r->g++;
			return true;
		}
		if (++p->r->span < p->r->nspans)
			p->r->g = p->r->spans.items[p->r->span][0];
	}
	return false;
}

/* the granule has a row in the ctid range of the scan and in its bridge; the hybrid scan counts the granules it misses, and reads none of them */
static bool
granule_wanted(const SiftStorePart *p, uint32 g)
{
	const SiftStoreScanOpts *o = p->s->o;
	const SiftGranuleDesc *gd = &p->pin->gdir[g];
	const SiftTidIndexEntry *t = o->bridge != NULL ? &sift_f2_pin_tidx(o->rel, p->pin)[g] : NULL;
	bool		wanted = o->bridge == NULL || sift_tidbridge_granule_may_match(o->bridge, t->tid_min, t->tid_max, t->blk_bloom);
	if (o->bridge_seen != NULL)
		(*o->bridge_seen)++;
	if (!wanted && o->bridge_skipped != NULL)
		(*o->bridge_skipped)++;
	return wanted && !tid_excludes(p->s, p->has_col_delta, gd->tid_min, gd->tid_max);
}

static void part_replay(void *arg, const void *host, SiftF2PartPin *pin, uint32 g);

/* The granule shows every row to the snapshot as the stored values do (no version, delete, patch or form of its own to look at), so a thread folds it as the sink would: the window takes it */
static bool
part_handed_over(SiftStorePart *p, uint32 g)
{
	const SiftStoreScan *s = p->s;
	const SiftTblVis *v = &s->tvis;
	bool		eligible;
	if (s->o->pinwin == NULL || s->replaying)
		return false;
	eligible = (p->px == NULL || !sift_pdel_idx_may_hit_granule(p->px, &sift_f2_pin_tidx(s->o->rel, p->pin)[g])) &&
		(s->staged_px == NULL || !sift_pdel_idx_may_hit_granule(s->staged_px, &sift_f2_pin_tidx(s->o->rel, p->pin)[g])) && s->o->bridge == NULL && !v->serializable && v->snap->snapshot_type == SNAPSHOT_MVCC &&
		!p->has_col_delta &&
		((p->pin->gdir[g].flags & SIFT_GDESC_ALL_FROZEN) != 0 || (FullTransactionIdIsValid(v->snap_xmin) && sift_vis_part_inserts_settled(&p->pin->desc, v->snap_xmin)));
	return sift_pin_win_take_table(s->o->pinwin, s->o->rel, s->store->schema, p->e, p->pin, g, eligible, part_replay, (void *) s);
}

bool
sift_f2_store_zones_exclude(Relation rel, const SiftF2Store *store, struct SiftF2PartPin *pin, const SiftColPred *preds, int npreds, uint32 g, struct SiftPredSet *psets)
{
	const SiftF2ColMap *map = pin->col_map;
	int			nexc;
	const SiftVariantExcSummary *exc = sift_f2_pin_exc(rel, pin, &nexc);
	for (int k = 0; k < npreds; k++)
	{
		const int	col = preds[k].col,
					leaf = sift_cmap_direct_col(map, col);
		const SiftZone *zones = leaf >= 0 ? sift_f2_pin_zones(rel, pin, leaf) : NULL;
		if (zones != NULL && sift_f2_zone_verdict(&store->schema->cols[col], &preds[k], &zones[g], pin->gdir[g].nrows, sift_f2_exc_blocks_pred(rel, pin, pin->part, &store->schema->cols[col], &preds[k], exc, nexc, g, leaf), psets != NULL ? &psets[k] : NULL) == Z_NONE)
			return true;
	}
	return false;
}

static bool
bound_excludes(const SiftStorePart *p, uint32 g)
{
	const SiftStoreScanOpts *o = p->s->o;
	int			leaf,
				nexc;
	const SiftZone *zones;
	const SiftVariantExcSummary *exc;
	const SiftColDeltaGranMap *patches;

	if (o->bound == NULL || !o->bound->active)
		return false;
	leaf = p->r->phys != NULL ? p->r->phys[o->bound_leaf] : o->bound_leaf;
	if (leaf < 0 || (zones = sift_f2_pin_zones(o->rel, p->pin, leaf)) == NULL)
		return false;
	exc = sift_f2_pin_exc(o->rel, p->pin, &nexc);
	if (!sift_f2_bound_excludes(o->bound, &zones[g], sift_f2_exc_has(exc, nexc, g, leaf)))
		return false;
	if (p->s->delta == NULL && p->has_col_delta)
		return false;
	patches = p->s->delta != NULL ? sift_col_delta_scan_granule(p->s->delta, p->e, p->pin, g) : NULL;
	return patches == NULL || (patches->attnum_bloom & sift_cd_att_bit(p->s->store->leaf_attno[o->bound_leaf])) == 0;
}

static bool
granule_load(SiftStorePart *p, uint32 g)
{
	const SiftStoreScan *s = p->s;
	const SiftScanRowMask *filter = s->o->row_mask;
	const uint64 *mask = filter != NULL ? filter->rows(filter->arg, p->d->part_gen, g) : NULL;
	SiftStorePrune pr;
	bool		answered = false,
				offered = sift_store_prefetch_was_offered(p->r, g, &answered);

	if (offered && answered)
		return false;
	p->r->row_mask = mask;
	if ((mask != NULL && sift_scan_mask_empty(mask, p->pin->gdir[g].nrows)) || bound_excludes(p, g))
		return false;
	pr = sift_store_granule_prune(p, g, true, p->r->decided, p->r->exceptions);
	if (pr != SIFT_STORE_PRUNE_KEEP)
		return false;
	if (s->o->npreds > 0)
		memcpy(s->offer_decided, p->r->decided, s->o->npreds);
	if (mask == NULL && !offered && sift_store_granule_answered(p, g))
		return false;
	if (s->o->grans != NULL && !s->replaying)
		s->o->grans->scanned++;
	if (mask == NULL && part_handed_over(p, g))
		return false;
	p->r->gb = sift_f2_gbuf_open_sliced(s->o->rel, s->store, p->pin, g, p->r->gcx);
	p->r->gb->ext_holds++;
	if (s->delta != NULL)
		sift_col_delta_scan_attach(s->delta, p->e, p->r->gb);
	return true;
}

static bool
part_load_granule(SiftStorePart *p)
{
	uint32		g;
	bool		loaded = false;

	if (!p->started) part_open_pin(p);
	while (p->r != NULL && part_next_granule_id(p, &g))
	{
		CHECK_FOR_INTERRUPTS();
		if (p->r->order == NULL && (p->r->pf_span < p->r->span || (p->r->pf_span == p->r->span && g >= p->r->pf_g)))
			sift_store_prefetch_window(p, g);
		if ((loaded = granule_wanted(p, g) && granule_load(p, g)))
			break;
	}
	if (p->s->o->gran_flush != NULL)
		p->s->o->gran_flush(p->s->o->gran_arg);
	if (!loaded)
		part_release_pin(p);
	return loaded;
}

bool
sift_f2_store_part_next(SiftStorePart *p, SiftF2Batch *b)
{
	part_release_granule(p);
	while (part_load_granule(p))
	{
		if (granule_batch(p, b))
			return true;
		part_release_granule(p);
	}
	return false;
}

static void
part_close(SiftStorePart *p)
{
	dlist_delete(&p->node);
	part_release_granule(p);
	part_release_pin(p);
	pfree(p);
}

static void
scan_pins_gone(void *arg)
{
	SiftStoreScan *s = arg;
	dlist_iter	it;

	dlist_foreach(it, &s->live)
		part_give_back_pin(dlist_container(SiftStorePart, node, it.cur));
}

static SiftStorePart *
part_new(SiftStoreScan *s, const SiftPartitionEntry *e, const SiftPartDesc *d, const SiftPendDelIndex *px)
{
	SiftStorePart *p = MemoryContextAllocZero(s->cx, sizeof(SiftStorePart));
	const SiftPartTailView *tv = sift_col_delta_view_tail(s->view, e);

	p->s = s;
	p->e = e;
	p->d = d;
	p->px = px;
	p->has_col_delta = tv != NULL ? tv->has_col_delta :
		(s->view == NULL && sift_partentry_is_tail_backed(e) ? (e->flags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0 : sift_part_has_col_delta(s->o->rel, e));
	dlist_push_head(&s->live, &p->node);
	return p;
}

/* A granule the window took, read and given to the sink as the scan reads it */
static void
part_replay(void *arg, const void *host, SiftF2PartPin *pin, uint32 g)
{
	SiftStoreScan *s = arg;
	SiftStorePart *p = part_new(s, host, &pin->desc, NULL);
	SiftF2Batch b;

	part_read_begin(p);
	sift_f2_pin_slot_attach(sift_f2_pin_open(s->o->rel, s->store, &pin->desc, pin->part_id), &p->pin_slot, &p->pin);
	p->pin->ext_holds++;
	sift_store_scan_init_phys(p);
	(void) sift_store_filter_part_init(p);
	p->r->nspans = 1;
	p->r->spans.items = p->r->spans.local;
	p->r->spans.items[0][0] = p->r->g = g;
	p->r->spans.items[0][1] = g + 1;
	p->started = true;
	s->replaying = true;
	while (sift_f2_store_part_next(p, &b)) s->sink(s->sink_arg, &b);
	s->replaying = false;
	part_close(p);
}

/* ---- the partitions ---- */
static void
partition_dirty(const SiftStoreScan *s, int i, const SiftPartitionEntry *e, bool dirty[SIFT_MANIFEST_TIME_COLS])
{
	const SiftPartTailView *tv = &s->view->tails[i];

	if (!tv->has_col_delta)
		return;
	dirty[0] = (tv->col_delta.flags & SIFT_CDLA_DIRTY_TIME0) != 0;
	dirty[1] = (tv->col_delta.flags & SIFT_CDLA_DIRTY_TIME1) != 0;
}

static bool
partition_in_window(const SiftStoreScan *s, int i, const SiftPartitionEntry *e, const bool dirty[SIFT_MANIFEST_TIME_COLS])
{
	BlockNumber l0_head = s->view->tails[i].l0_head;

	for (int k = 0; k < SIFT_MANIFEST_TIME_COLS; k++)
	{
		SiftStoreTimeWindow w = {.use = s->tw.use[k],.lo = s->tw.lo[k],.hi = s->tw.hi[k]};
		if (!sift_store_time_may_hold(&w, true, e->time_min[k], e->time_max[k], dirty[k]) && l0_head == InvalidBlockNumber)
			return false;
	}
	return sift_f2_entry_overlaps(e, &s->ks);
}

static void
run_add_partition(SiftStoreScan *s, int i)
{
	const SiftPartitionEntry *e = &s->view->partitions[i];
	const SiftPlanPartList *list = &s->view->partlists[i];
	bool		dirty[SIFT_MANIFEST_TIME_COLS] = {false};
	SiftPendDelIndex *px;

	partition_dirty(s, i, e, dirty);
	if (!partition_in_window(s, i, e, dirty)) return;
	px = s->vis == &table_vis ? table_pending(s, e->part_id, s->view->tails[i].pd_head) : index_pending(s, e->part_id, s->view->tails[i].pd_head);
	s->pxs = lappend(s->pxs, px);
	for (int j = 0; j < list->nparts; j++)
		if (part_wanted(s, i, &list->parts[j], dirty))
			s->run = lappend(s->run, part_new(s, e, &list->parts[j], px));
}

static bool scan_part_match(const SiftPartitionEntry *e, void *arg) { return sift_f2_entry_overlaps(e, &((const SiftStoreScan *) arg)->ks); }

static const SiftPlanSnapshot *
scan_view(SiftStoreScan *s)
{
	if (s->view == NULL)
		s->view = s->o->plan != NULL ? s->o->plan : sift_f2_view_matching(s->o->rel, s->store, scan_part_match, s, s->vis == &table_vis, s->cx);
	sift_plan_ensure_hydrated(s->o->rel, &s->view, s->cx);
	sift_col_delta_scan_set_view(s->delta, s->view);
	return s->view;
}

static void
run_reset(SiftStoreScan *s)
{
	foreach_ptr(SiftStorePart, p, s->run)
		part_close(p);
	foreach_ptr(SiftPendDelIndex, px, s->pxs)
		sift_pdel_idx_release(px, s->staged_px);
	list_free(s->run);
	list_free(s->pxs);
	s->run = s->pxs = NIL;
}

static bool
same_lower_bound(const SiftStoreScan *s, int a, int b)
{
	return memcmp(s->view->partitions[a].key_lo, s->view->partitions[b].key_lo, SIFT_BOUND_BYTES) == 0;
}

List *
sift_f2_store_scan_next_run(SiftStoreScan *s, bool ordered)
{
	MemoryContext old = MemoryContextSwitchTo(s->cx);

	run_reset(s);
	while (s->run == NIL && s->possible && s->next < scan_view(s)->npartitions)
	{
		int			first = s->next++;

		run_add_partition(s, first);
		while (ordered && s->next < s->view->npartitions && same_lower_bound(s, first, s->next))
			run_add_partition(s, s->next++);
		CHECK_FOR_INTERRUPTS();
	}
	MemoryContextSwitchTo(old);
	return s->run;
}

/* ---- the scan ---- */

static uint64
wanted_attnum_bloom(const SiftStoreScan *s)
{
	uint64		bloom = 0;

	for (int leaf = 0; leaf < s->store->ncols; leaf++)
		if (s->want[leaf])
			bloom |= sift_cd_att_bit(s->store->leaf_attno[leaf]);
	return bloom;
}

SiftStoreScan *
sift_f2_store_scan_open(const SiftStoreScanOpts *o)
{
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift f2 store scan");
	SiftStoreScan *s = MemoryContextAllocZero(cx, sizeof(SiftStoreScan));
	bool		table = o->store->host->host_kind == SIFT_F2_HOST_TABLE;
	MemoryContext old;

	s->o = o;
	s->store = o->store;
	s->cx = cx;
	dlist_init(&s->live);
	s->cb = (MemoryContextCallback) {scan_pins_gone, s, NULL};
	MemoryContextRegisterResetCallback(cx, &s->cb);
	s->vis = table ? &table_vis : &index_vis;
	s->f = sift_f2_store_rel(o->store);
	s->want = MemoryContextAllocZero(cx, sizeof(bool) * o->store->ncols);
	s->out_want = MemoryContextAllocZero(cx, sizeof(bool) * o->store->ncols);
	s->pred_want = MemoryContextAllocZero(cx, sizeof(bool) * o->store->ncols);
	s->psets = sift_f2_pred_sets_new(cx, o->npreds);
	for (int i = 0; i < o->nleaves; i++)
	{
		s->out_want[o->leaves[i]] = true;
		s->want[o->leaves[i]] = true;
	}
	for (int k = 0; k < o->npreds; k++)
	{
		const int nl = sift_f2_pred_nleaves(o->store->schema->cols, &o->preds[k]);

		memset(&s->pred_want[o->preds[k].col], true, nl);
		memset(&s->want[o->preds[k].col], true, nl);
	}
	sift_store_filter_compile(s);
	s->check_cols = MemoryContextAlloc(cx, sizeof(int) * Max(o->store->ncols, 1));
	for (int leaf = 0; leaf < o->store->ncols && table; leaf++)
		if (s->want[leaf] && !(o->nan_leaves != NULL && o->nan_leaves[leaf]) && o->store->schema->cols[leaf].parent < 0 && o->store->schema->cols[leaf].kind != SIFT_COLK_GROUP)
			s->check_cols[s->ncheck++] = leaf;
	s->offer_decided = MemoryContextAllocZero(cx, Max(o->npreds, 1));
	s->offer_zones = MemoryContextAllocZero(cx, sizeof(SiftZone *) * Max(o->npreds, 1));
	s->offer_exceptions = MemoryContextAllocZero(cx, Max(o->npreds, 1));
	old = MemoryContextSwitchTo(cx);
	s->possible = sift_f2_key_set(o->rel, &s->f, o->preds, o->npreds, &s->ks) && sift_f2_time_window(&s->f, o->preds, o->npreds, &s->tw);
	sift_f2_key_plan(&s->f, o->store->schema->cols, o->preds, o->npreds, &s->ks, &s->plan);
	MemoryContextSwitchTo(old);
	s->possible = s->possible && s->plan.state != SIFT_KEY_PLAN_EMPTY;
	if (!s->possible)
		return s;
	if (table)
	{
		sift_tbl_f2_predicate_scan(o->rel, o->snap);
		sift_tbl_f2_vis_begin(&s->tvis, o->rel, o->snap);
		s->delta = sift_col_delta_scan_begin(o->rel, &s->tvis, cx, false);
		sift_col_delta_scan_set_attnums(s->delta, wanted_attnum_bloom(s));
		if (o->pinwin != NULL)
			sift_pin_win_table_preds(o->pinwin, o->store->schema, o->preds, o->npreds);
	}
	else
	{
		int			nstaged;
		uint64	   *staged = sift_stage_dead(o->rel, o->snap, &nstaged);

		pgstat_count_index_scan(o->rel);
		s->staged_px = sift_f2_staged_index(staged, nstaged);
	}
	return s;
}

static void morsel_end(SiftStoreScan *s);

void
sift_f2_store_scan_close(SiftStoreScan *s)
{
	run_reset(s);
	if (s->morsel != NULL)
		morsel_end(s);
	MemoryContextDelete(s->cx);
}

static int
part_rank_cmp(const ListCell *a, const ListCell *b)
{
	const int64 x = ((const SiftStorePart *) lfirst(a))->rank,
				y = ((const SiftStorePart *) lfirst(b))->rank;

	return (x > y) - (x < y);
}

/* A scan with a bound reads the parts of a run best first, by the best of their granules */
static void
run_order_parts(List *run)
{
	foreach_ptr(SiftStorePart, p, run)
		part_open_pin(p);
	list_sort(run, part_rank_cmp);
}

static void
scan_table(const SiftStoreScanOpts *o, SiftF2Sink sink, void *arg)
{
	SiftStoreScan *s = sift_f2_store_scan_open(o);
	SiftF2Batch b;
	SiftErrCtx	ctx;

	sift_errctx_push(&ctx, RelationGetRelid(o->rel));
	s->sink = sink;
	s->sink_arg = arg;
	for (List *run; (run = sift_f2_store_scan_next_run(s, false)) != NIL;)
	{
		if (o->bound != NULL)
			run_order_parts(run);
		foreach_ptr(SiftStorePart, p, run)
			while (sift_f2_store_part_next(p, &b))
				sink(arg, &b);
	}
	if (o->pinwin != NULL)
		o->pinwin_done(arg);
	sift_f2_store_scan_close(s);
	sift_errctx_pop(&ctx);
}

void
sift_f2_store_scan_sink(const SiftStoreScanOpts *o, SiftF2Sink sink, void *sink_arg)
{
	if (o->store->host->host_kind == SIFT_F2_HOST_TABLE)
	{
		scan_table(o, sink, sink_arg);
		return;
	}
	if (o->bridge != NULL)
		sift_f2_scan_set_bridge(o->scan, o->bridge, o->bridge_seen, o->bridge_skipped);
	if (o->nskip_gens > 0)
		sift_f2_scan_skip_parts(o->scan, o->skip_gens, o->nskip_gens);
	if (o->emit_maybe)
		sift_f2_scan_sink_maybe(o->scan, sink, sink_arg, o->leaves, o->nleaves);
	else
		sift_f2_scan_sink(o->scan, sink, sink_arg, o->leaves, o->nleaves);
}

/* What a participant keeps between its runs: the part it has open, and the pending deletes of its partition */
typedef struct MorselPart
{
	SiftStorePart *part;
	SiftPartitionEntry e;
	SiftPartDesc d;
	SiftPendDelIndex *px;
	bool		have_px;
} MorselPart;

typedef struct UnitList
{
	SiftParPlan *out;
	uint32		cap;
} UnitList;

static void
add_part_units(SiftStoreScan *s, UnitList *u, int part_idx, const SiftPartitionEntry *e, const SiftPartDesc *d)
{
	const SiftPartTailView *tv = s->view->tails != NULL ? &s->view->tails[part_idx] : NULL;
	SiftParPartRef ref = {.desc = *d};
	SiftF2Spans spans;
	SiftF2PartPin *pin = sift_f2_pin_hold(sift_f2_pin_open(s->o->rel, s->store, d, (uint32) e->part_id));
	int			nspans = sift_f2_granule_spans(s->o->rel, pin->part, &s->f, &s->ks, &s->plan, &spans, CurrentMemoryContext);

	sift_par_part_ref_set_entry(&ref, e, tv, s->view->manifest_version);
	sift_f2_pin_unhold(pin);
	if (u->out->nrefs + nspans > u->cap)
		u->out->refs = repalloc(u->out->refs, (u->cap = Max(2 * u->cap, u->out->nrefs + nspans)) * sizeof(SiftParPartRef));
	for (int i = 0; i < nspans; i++)
	{
		ref.g_base = spans.items[i][0];
		ref.hdr.ngranules = spans.items[i][1] - spans.items[i][0];
		((SiftParPartRef *) u->out->refs)[u->out->nrefs++] = ref;
	}
	sift_f2_spans_release(&spans);
}

void
sift_f2_store_par_plan(SiftStoreScan *s, SiftParPlan *out)
{
	UnitList	u = {.out = out,.cap = 16};
	int			nstaged;

	*out = (SiftParPlan) {.ref_bytes = sizeof(SiftParPartRef),.refs = palloc(u.cap * sizeof(SiftParPartRef))};
	if (s->view == NULL)
		s->view = s->o->plan != NULL ? s->o->plan : sift_f2_parallel_view(s->o->rel, s->store, s->cx);
	sift_plan_ensure_hydrated(s->o->rel, &s->view, s->cx);
	sift_col_delta_scan_set_view(s->delta, s->view);
	for (int i = 0; s->possible && i < s->view->npartitions; i++)
	{
		const SiftPartitionEntry *e = &s->view->partitions[i];
		bool		dirty[SIFT_MANIFEST_TIME_COLS] = {false};

		partition_dirty(s, i, e, dirty);
		if (!partition_in_window(s, i, e, dirty))
			continue;
		for (int j = 0; j < s->view->partlists[i].nparts; j++)
			if (part_wanted(s, i, &s->view->partlists[i].parts[j], dirty))
				add_part_units(s, &u, i, e, &s->view->partlists[i].parts[j]);
	}
	out->staged_dead = sift_stage_dead(s->o->rel, s->o->snap, &nstaged);
	out->nstaged = (uint32) nstaged;
}

void sift_f2_store_scan_morsel_begin(SiftStoreScan *s, const uint64 *staged_dead, uint32 nstaged) { s->staged_px = sift_f2_staged_index(staged_dead, (int) nstaged); s->morsel = MemoryContextAllocZero(s->cx, sizeof(MorselPart)); }
static SiftPartitionEntry entry_of(const SiftParPartRef *ref) { return sift_par_part_entry(ref); }

/* The part of the unit, opened once for the runs of it that follow each other; the pending deletes of a partition are read once for the parts of it */
static SiftStorePart *
morsel_part(SiftStoreScan *s, const SiftParPartRef *ref)
{
	MorselPart *m = s->morsel;

	if (m->part != NULL && m->part->r != NULL && m->d.part_gen == ref->desc.part_gen && m->e.part_id == ref->part_id)
		return m->part;
	if (m->part != NULL)
		part_release_pin(m->part);
	if (!m->have_px || m->e.part_id != ref->part_id)
	{
		SiftPartTailView tv = sift_par_part_tail_view(ref);

		sift_pdel_idx_release(m->px, s->staged_px);
		m->e = entry_of(ref);
		sift_col_delta_scan_set_tail(s->delta, &m->e, &tv, ref->manifest_ver);
		m->px = s->vis == &table_vis ? table_pending(s, ref->part_id, ref->pd_head) : index_pending(s, ref->part_id, ref->pd_head);
		m->have_px = true;
	}
	m->d = ref->desc;
	if (m->part == NULL)
		m->part = part_new(s, &m->e, &m->d, m->px);
	m->part->px = m->px;
	m->part->has_col_delta = (m->e.flags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0;
	part_read_begin(m->part);
	sift_f2_pin_slot_attach(sift_f2_pin_open(s->o->rel, s->store, &m->d, (uint32) m->e.part_id), &m->part->pin_slot, &m->part->pin);
	m->part->pin->ext_holds++;
	if (s->o->gran_sink != NULL && m->part->pin->part->read_page == NULL)
		m->part->pin->part->read_page = MemoryContextAllocZero(m->part->pin->cx, sizeof(SiftPartReadPage));
	sift_store_scan_init_phys(m->part);
	if (!sift_store_filter_part_init(m->part))
	{
		m->part->r->nspans = 0;
		m->part->r->part_pruned = true;
	}
	return m->part;
}

void
sift_f2_store_scan_morsel(SiftStoreScan *s, const SiftParPartRef *ref, uint32 first, uint32 n, SiftF2Sink sink, void *arg)
{
	MemoryContext old = MemoryContextSwitchTo(s->cx);
	SiftStorePart *p = morsel_part(s, ref);
	SiftF2Batch b;

	if (p->r->part_pruned)
	{
		MemoryContextSwitchTo(old);
		return;
	}
	sift_store_prefetch_morsel(p, ref->g_base + first, ref->g_base + first + n);
	for (uint32 g = ref->g_base + first; g < ref->g_base + first + n; g++)
	{
		CHECK_FOR_INTERRUPTS();
		if (granule_load(p, g) && granule_batch(p, &b))
			sink(arg, &b);
		part_release_granule(p);
	}
	MemoryContextSwitchTo(old);
}

static void
morsel_end(SiftStoreScan *s)
{
	MorselPart *m = s->morsel;

	if (m->part != NULL) part_close(m->part);
	sift_pdel_idx_release(m->px, s->staged_px);
	*m = (MorselPart) {0};
}
