/* Scan an index using its predicate, key and zone filters. The heap checks visibility and rechecks undecidable matches. */
#include "postgres.h"
#include "col/f2/pred/prior.h"
#include "access/relscan.h"
#include "access/transam.h"
#include "catalog/pg_operator_d.h"
#include "access/skey.h"
#include "access/stratnum.h"
#include "catalog/pg_type_d.h"
#include "miscadmin.h"
#include "pgstat.h"
#include "portability/instr_time.h"
#include "utils/memutils.h"
#include "utils/snapmgr.h"

#include "agg/kern/kern.h"
#include "col/f2/scan/bridge_core.h"
#include "col/f2/scan/ord_int.h"
#include "col/f2/cache.h"
#include "col/f2/col_delta/idx.h"
#include "col/f2/key_sig.h"
#include "col/f2/part/pin_scan.h"
#include "col/f2/pin_win.h"
#include "col/f2/point_dir.h"
#include "col/f2/pull_prune.h"
#include "col/f2/scope/route.h"
#include "col/f2/uniq/unique.h"
#include "col/f2/view.h"
#include "col/granule/cfilt/str_simd.h"
#include "col/skip/skip.h"
#include "core/memtrack.h"
#include "core/scan_types.h"
#include "core/popcount.h"
#include "core/errctx.h"
#include "core/meta_peek.h"
#include "col/f2/vacuum/run.h"
#include "core/quarantine/quarantine.h"
#include "col/f2/l0/stage.h"
#include "col/f2/scan/stream.h"
#include "col/f2/part/vis.h"

#ifdef SIFT_TESTING
SiftF2ScanStats sift_f2_scan_stats;
#endif

static void
sink_flush(F2TbmSink *k)
{
	tbm_add_tuples(k->tbm, k->exact, k->ne, false);
	tbm_add_tuples(k->tbm, k->maybe, k->nm, true);
	k->ne = k->nm = 0;
}
static void
sink_add(F2TbmSink *k, uint64 tid, bool maybe)
{
	sift_f2_tid_set(maybe ? &k->maybe[k->nm++] : &k->exact[k->ne++], tid);
	if (k->ne == F2_TID_BATCH || k->nm == F2_TID_BATCH)
		sink_flush(k);
}
void
sift_f2_scan_emit(F2Scan *s, const SiftColSchema *schema, uint64 tid, Verdict v, const ColView *views, int r)
{
	bool		maybe = v == V_MAYBE || s->recheck_all;

	if (maybe)
		F2_STAT(recheck);
	else
		F2_STAT(exact);
	if (s->tbm != NULL)
		sink_add(s->tbm, tid, maybe);
	else
		sift_f2_scan_sort_put(s, schema, tid, maybe, views, r);
	s->ntids++;
}
#define emit sift_f2_scan_emit

static int
tid_cmp(const void *a, const void *b)
{
	uint64		x = *(const uint64 *) a,
				y = *(const uint64 *) b;

	return x < y ? -1 : x > y;
}

/* The zones of the leaf of every predicate from granule g0 of the part; NULL for a leaf when the part holds none */
static const SiftZone **
pred_zones(Relation rel, const F2Scan *s, SiftF2PartPin *pin, uint32 g0)
{
	const SiftZone **z = palloc0(Max(s->npreds, 1) * sizeof(SiftZone *));

	for (int k = 0; k < s->npreds; k++)
	{
		const SiftZone *all = sift_f2_pin_zones(rel, pin, s->preds[k].col);

		z[k] = all != NULL ? all + g0 : NULL;
	}
	return z;
}

bool
sift_f2_bound_excludes(const SiftF2Bound *b, const SiftZone *z, bool exceptions)
{
	int64		lo,
				hi;

	if (!b->active || exceptions || !sift_f2_zone_ordered_range(z, &lo, &hi) || (b->nulls_first && z->nnull > 0))
		return false;
	if (b->worst_null)
		return b->nulls_first;
	if (b->ties)
		return b->desc ? hi < b->value : lo > b->value;
	return b->desc ? hi <= b->value : lo >= b->value;
}

/* A column whose few values are listed in its chunk is not decoded for IS NOT NULL: the rows it lists are the ones to look at (at most 1/16 of the granule); -1: no predicate is of that kind */
int
sift_f2_scan_sparse_rows(Relation rel, const F2Scan *s, const SiftColSchema *schema, const SiftPart *part, const SiftGranuleDesc *gd, bool exceptions[], bool *decided, uint16 *rows)
{
	uint16		cap = gd != NULL ? gd->nrows / SIFT_NULL_SPARSE_MAX_DIV : 0;

	for (int k = 0; gd != NULL && k < s->npreds; k++)
	{
		const SiftColDef *d = &schema->cols[s->preds[k].col];
		uint16		n;

		if (decided[k] || s->preds[k].op != SIFT_COLOP_NOTNULL || d->parent >= 0 || d->lane > 0 || sift_col_def_is_wide(d) || exceptions[k])
			continue;
		n = sift_part_read_nonnull_rows(rel, part, gd, s->preds[k].col, rows, cap);
		if (n <= cap)
		{
			decided[k] = true;
			return n;
		}
	}
	return -1;
}

void
compile_preds(F2Scan *s, const SiftColSchema *schema)
{
	SiftConjunctInit *init;
	MemoryContext old = MemoryContextSwitchTo(s->cx);

	s->cf = MemoryContextAllocZero(s->cx, Max(s->npreds, 1) * sizeof(SiftCfiltPred));
	s->cf_ok = MemoryContextAllocZero(s->cx, Max(s->npreds, 1));
	s->psets = sift_f2_pred_sets_new(s->cx, s->npreds);
	init = palloc(Max(s->npreds, 1) * sizeof(*init));
	for (int k = 0; k < s->npreds; k++)
	{
		const SiftColDef *d = &schema->cols[s->preds[k].col];

		s->cf_ok[k] = sift_cfilt_compile(&s->cf[k], d, &s->preds[k]);
		init[k] = (SiftConjunctInit) {.col = s->preds[k].col};
		sift_colop_prior(s->preds[k].op, d->store == SIFT_COLS_STR ? 1.5 : 0.8, 0.5, &init[k].pass_prior, &init[k].cpu_ns_row);
	}
	sift_lf_init(&s->lf, &sift_f2_granule_filter_ops, NULL, init, s->npreds, false);
	pfree(init);
	s->compiled = true;
	MemoryContextSwitchTo(old);
}

bool
sift_f2_part_cfilt(Relation rel, const SiftPart *part, const SiftColSchema *schema, const SiftVariantExcSummary *exc, int nexc, const SiftColPred *preds, int npreds, const bool *cf_ok,
				   SiftCfiltPred *cf)
{
	bool	   *col_has_exc = NULL;
	bool		meets = true;

	if (npreds == 0)
		return true;
	if (nexc > 0)
	{
		col_has_exc = palloc0(schema->ncols);
		for (int i = 0; i < nexc; i++)
			col_has_exc[exc[i].col] = true;
	}
	for (int k = 0; k < npreds; k++)
	{
		const SiftColPred *p = &preds[k];
		const bool	str = (SIFT_COLOP_IS_EXT(p->op) || (cf_ok[k] && cf[k].str)) && !sift_f2_undecided(&schema->cols[p->col], p);
		const SiftPartDict *dict = str ? sift_part_dict_load(rel, part, p->col, SIFT_DICT_KIND_STR) : NULL;

		if (dict != NULL)
		{
			SiftDictPredCache *dc = sift_dict_pred_prepare(p, dict->n, dict->off, dict->bytes);

			cf[k].part = dc;
			if (dc->n_matches + dc->n_maybe == 0 &&
				!(col_has_exc != NULL && col_has_exc[p->col] && sift_f2_exc_blocks_part_pred(rel, part, &schema->cols[p->col], p, exc, nexc, p->col)))
			{
				meets = false;
				break;
			}
		}
		else if (cf_ok[k] && cf[k].str && (p->op == SIFT_COLOP_EQ || p->op == SIFT_COLOP_IN || p->op == SIFT_COLOP_PREFIX))
		{
			const SiftPartDict *fd = sift_part_dict_load(rel, part, p->col, SIFT_DICT_KIND_FSST);

			if (fd != NULL)
				cf[k].fsst_part = sift_fsst_pred_prepare(fd->fsst, p);
		}
	}
	if (col_has_exc != NULL)
		pfree(col_has_exc);
	return meets;
}

/* False when a predicate that no string of the dictionary of the part passes, on a leaf that no row of the part holds an exception of, rules out every row of the part */
bool
sift_f2_scan_part_preds(Relation rel, const F2Scan *s, const SiftColSchema *schema, const SiftPart *part, const SiftVariantExcSummary *exc, int nexc, PartPreds *pp)
{
	pp->skip = NULL;
	pp->sq = NULL;
	pp->cf = NULL;
	if (s->npreds == 0)
		return true;
	pp->sq = palloc0(s->npreds * sizeof(SiftSkipQuery *));
	pp->cf = palloc(s->npreds * sizeof(SiftCfiltPred));
	memcpy(pp->cf, s->cf, s->npreds * sizeof(SiftCfiltPred));
	if (!sift_f2_part_cfilt(rel, part, schema, exc, nexc, s->preds, s->npreds, s->cf_ok, pp->cf))
		return false;
	pp->skip = sift_skip_open(rel, part);
	if (pp->skip != NULL)
		for (int k = 0; k < s->npreds; k++)
			pp->sq[k] = sift_skip_query(pp->skip, &schema->cols[s->preds[k].col], &s->preds[k], pp->cf[k].part, &s->psets[k]);
	return true;
}

/* What the skipping indexes say of the predicates the zones left, for granule g: false when a predicate rules the granule out */
static bool
probe_skips(Relation rel, const F2Scan *s, const SiftPart *part, const PartPreds *pp, const SiftZone *const *zones, uint32 g0, uint32 g, const bool *exceptions, bool *decided)
{
	for (int k = 0; k < s->npreds; k++)
	{
		SiftSkipVerdict v;
		SiftSkipKind kind = 0;

		if (pp->sq[k] == NULL || decided[k] || exceptions[k])
			continue;
		F2_STAT(skip_probed);
		v = sift_skip_probe_kind(rel, part, pp->skip, pp->sq[k], g, zones[k] != NULL && zones[k][g - g0].nnull == 0, &kind);
		if (v == SIFT_SKIP_PRUNE)
		{
			F2_STAT(skip_pruned);
			if (sift_skip_kind_is_bloom(kind)) F2_GRANS(s, pruned_bloom); else F2_GRANS(s, pruned_skip);
			return false;
		}
		if (v == SIFT_SKIP_ALL_MATCH)
			decided[k] = true;
	}
	return true;
}

void
load_pred_chunks(Relation rel, const F2Scan *s, const SiftColSchema *schema, SiftLazyGranule *lg, const bool *decided)
{
	int		   *chunks = palloc(Max(s->npreds * SIFT_COL_MAX_LANES, 1) * sizeof(int));
	int			nc = 0;

	for (int k = 0; k < s->npreds; k++)
		for (int c = s->preds[k].col; !decided[k] && c < s->preds[k].col + sift_f2_pred_nleaves(schema->cols, &s->preds[k]); c++)
			if (!lg->loaded[c + 1])
				chunks[nc++] = c + 1;
	if (nc > 0)
	{
		uint64 bytes = sift_lazy_granule_load(rel, lg, chunks, nc);
		if (s->grans != NULL) s->grans->bytes_compressed += bytes;
	}
	pfree(chunks);
}

void
load_payload_chunks(Relation rel, const F2Scan *s, SiftLazyGranule *lg, bool need_tids)
{
	int		   *chunks = palloc((s->nret + s->nsink_leaves + 1) * sizeof(int));
	int			nc = 0;

	if (need_tids && !lg->loaded[SIFT_COL_TID_IDX])
		chunks[nc++] = SIFT_COL_TID_IDX;
	for (int j = 0; s->sink == NULL && j < s->nret; j++)
		if (!lg->loaded[s->ret_leaf[j] + 1])
			chunks[nc++] = s->ret_leaf[j] + 1;
	for (int j = 0; j < s->nsink_leaves; j++)
		if (!lg->loaded[s->sink_leaves[j] + 1])
			chunks[nc++] = s->sink_leaves[j] + 1;
	if (nc > 0)
	{
		uint64 bytes = sift_lazy_granule_load(rel, lg, chunks, nc);
		if (s->grans != NULL) s->grans->bytes_compressed += bytes;
	}
	pfree(chunks);
}

void
load_rest(Relation rel, const F2Scan *s, const SiftColSchema *schema, SiftLazyGranule *lg, const bool *decided, bool need_tids)
{
	load_pred_chunks(rel, s, schema, lg, decided);
	load_payload_chunks(rel, s, lg, need_tids);
}

/* Whether granule g is ruled out before it is read: by the tid bridge, by the scope router, by the zones of the predicates or by the skipping indexes; decided says which predicates they found true of every row of it */
static bool
granule_ruled_out(Relation rel, F2Scan *s, const SiftColSchema *schema, SiftF2PartPin *pin, const PartPreds *pp, const SiftGranuleDesc *dir, const SiftZone *const *zones, uint32 g0, uint32 g,
				  const SiftVariantExcSummary *exc, int nexc, const SiftTidIndexEntry *tix, bool *decided, bool *exceptions)
{
	const SiftPart *part = pin->part;
	const bool	bridge_miss = sift_f2_scan_bridge_granule_miss(s, pp->cd_map, g, tix);
	const bool	router_miss = !bridge_miss && s->router != NULL && !sift_scope_router_wants(s->router, part->hdr.part_gen, g);
	bool		zone_skip = false;

	if (bridge_miss || router_miss)
	{
		if (router_miss)
			F2_GRANS(s, pruned_router);
		if (s->bridge_seen)
			(*s->bridge_seen)++;
		return true;
	}
	if (pp->npatch > 0 || pp->nexc > 0)
		for (int k = 0; k < s->npreds; k++)
			exceptions[k] = (pp->npatch > 0 && sift_f2_exc_has(pp->patch, pp->npatch, g, s->preds[k].col)) ||
				(pp->nexc > 0 && s->preds[k].op != SIFT_COLOP_KEY_EXISTS &&
				 sift_f2_exc_blocks_pred(rel, pin, part, &schema->cols[s->preds[k].col], &s->preds[k], pp->exc, pp->nexc, g, s->preds[k].col));
	for (int k = 0; k < s->npreds && !zone_skip; k++)
	{
		ZoneVerdict zv;

		if (zones[k] == NULL)
			continue;
		zv = sift_f2_zone_verdict(&schema->cols[s->preds[k].col], &s->preds[k], &zones[k][g - g0], dir != NULL ? dir[g].nrows : 0, exceptions[k], &s->psets[k]);
		zone_skip = zv == Z_NONE;
		decided[k] = zv == Z_ALL;
	}
	zone_skip = zone_skip || (s->nzones > 0 && sift_f2_zones_exclude(rel, s, schema, pin, g, dir != NULL ? dir[g].nrows : 0, exc, nexc));
	if (s->bridge_seen)
		(*s->bridge_seen)++;
	if (zone_skip)
	{
		F2_STAT(zone_skipped);
		F2_GRANS(s, pruned_zone);
		return true;
	}
	if (sift_f2_scan_tid_granule_miss(s, pp->cd_map, g, tix))
	{
		F2_GRANS(s, pruned_tid);
		return true;
	}
	return !probe_skips(rel, s, part, pp, zones, g0, g, exceptions, decided);
}

static void
prune_window(Relation rel, F2Scan *s, const SiftColSchema *schema, SiftF2PartPin *pin, const PartPreds *pp, const SiftGranuleDesc *dir, const SiftZone *const *zones,
			 uint32 g0, uint32 wb, uint32 g1, const SiftVariantExcSummary *exc, int nexc, const SiftTidIndexEntry *tix, GranuleWindow *w)
{
	size_t		np = Max(s->npreds, 1);
	uint32		wn = Min(wb == g0 ? SIFT_PF_FIRST_GRANULES : SIFT_PF_WINDOW_GRANULES, g1 - wb);

	w->base = wb;
	w->end = wb + wn;
	memset(w->decided, 0, SIFT_PF_WINDOW_GRANULES * np);
	memset(w->exceptions, 0, SIFT_PF_WINDOW_GRANULES * np);
	for (uint32 i = 0; i < wn; i++)
		w->skipped[i] = granule_ruled_out(rel, s, schema, pin, pp, dir, zones, g0, wb + i, exc, nexc, tix, w->decided + i * np, w->exceptions + i * np);
}

int
sift_f2_scan_active_rows(const uint64 *active, uint32 live, int n, uint16 *rows)
{
	int			m = 0;

	if (live == 0 || live * 4 >= (uint32) n || live > SIFT_POINT_ROWS_MAX)
		return 0;
	for (int from = 0; from < n; from += SIFT_VEC_LEN)
	{
		uint16		k = sift_aggk->mask_to_sel16(rows + m, active + from / 64, (uint16) Min(SIFT_VEC_LEN, n - from));

		if (from > 0)
			for (uint16 i = 0; i < k; i++)
				rows[m + i] += (uint16) from;
		m += k;
	}
	return m;
}

/* Whether the rows the filter chunks left are the answer as they stand: a sink that reads no column and no address (count(*)), and every predicate decided */
bool
sift_f2_scan_bitmap_answers(const F2Scan *s, const bool *decided, bool pend_hit, bool few)
{
	if (s->sink == NULL || s->nsink_leaves > 0 || s->bridge != NULL || !s->tids_unneeded || pend_hit || few)
		return false;
	for (int k = 0; k < s->npreds; k++)
		if (!decided[k])
			return false;
	return true;
}

void
sift_f2_scan_sink_bitmap(F2Scan *s, const SiftColSchema *schema, const SiftDvGran *dg, Snapshot snap, const uint64 *active, int n)
{
	uint64		dead[SIFT_DV_MASK_WORDS],
				live[SIFT_CFILT_WORDS + 2] = {0},
				maybe[SIFT_CFILT_WORDS + 2] = {0};
	const int	words = (n + 63) / 64;

	if (dg != NULL && sift_dv_mask64(dg, snap, dead) > 0)
	{
		f2_note_dirty_granule(s, (uint32) n);
		for (int w = 0; w < words; w++)
			live[w] = active[w] & ~dead[w];
	}
	else
		memcpy(live, active, words * sizeof(uint64));
	sift_f2_call_sink(s, &(SiftF2Batch) {.views = palloc0(schema->ncols * sizeof(ColView)),.live = live,.maybe = maybe,.scores = s->bscores,.part = s->part,.n = n});
}

static void
scan_granules(Relation rel, F2Scan *s, const SiftColSchema *schema, SiftF2PartPin *pin, const PartPreds *pp, uint32 g0, uint32 g1, const SiftPendDelIndex *px, Snapshot snap)
{
	const SiftPart *part = pin->part;
	const SiftGranuleDesc *dir = pin->gdir;
	const SiftTidIndexEntry *tix = sift_f2_bridge_needs_tix(px != NULL, s->bridge, s->tid_range) ? sift_f2_pin_tidx(rel, pin) : NULL;
	const SiftVariantExcSummary *exc = pp->exc;
	int			nexc = pp->nexc;
	const SiftZone **zones = pred_zones(rel, s, pin, g0);
	const SiftZone *bound_zones = s->bound != NULL ? sift_f2_pin_zones(rel, pin, s->sink_leaves[s->bound_sink_leaf]) : NULL;
	MemoryContext gcx = sift_mem_allocset_create(s->cx, "sift f2 granule");
	size_t		np = Max(s->npreds, 1);
	GranuleWindow win = {.base = g0,.end = g0,.decided = palloc0((Size) SIFT_PF_WINDOW_GRANULES * np),.exceptions = palloc0((Size) SIFT_PF_WINDOW_GRANULES * np)};
	uint16		cand[SIFT_GRANULE_ROWS / SIFT_NULL_SPARSE_MAX_DIV + 1];
	const SiftZone **offer_zones = palloc0(np * sizeof(SiftZone *));
	bool	   *offer_exc = palloc0(np);

	for (uint32 g = g0; g < g1; g++)
	{
		MemoryContext old;
		bool	   *decided,
				   *exceptions;
		SiftLazyGranule lg;
		const SiftDvGran *dg;
		bool		pend_hit = sift_f2_pending_granule(pp->cd_map, g, px, tix ? &tix[g] : NULL);
		int			ncand;
		const uint64 *mask = s->row_mask != NULL ? s->row_mask->rows(s->row_mask->arg, s->part->part_gen, g) : NULL;

		CHECK_FOR_INTERRUPTS();
		if (g == win.end && s->preloaded == NULL)
		{
			old = MemoryContextSwitchTo(gcx);
			prune_window(rel, s, schema, pin, pp, dir, zones, g0, g, g1, exc, nexc, tix, &win);
			MemoryContextSwitchTo(old);
			MemoryContextReset(gcx);
			sift_f2_prefetch_window(rel, s, pin, pp, schema, dir, zones, bound_zones, g0, &win, tix, snap, offer_zones, offer_exc, px);
		}
		uint32		wi = s->preloaded == NULL ? g - win.base : 0;
		if (win.skipped[wi]) continue;
		if (s->preloaded != NULL && bound_zones != NULL && sift_f2_bound_excludes(s->bound, &bound_zones[g], sift_f2_exc_has(exc, nexc, g, s->sink_leaves[s->bound_sink_leaf])))
			{ F2_GRANS(s, pruned_zone); continue; }
		if (s->survey) { s->survey_granules++; continue; }
		if (mask != NULL && sift_scan_mask_empty(mask, dir[g].nrows))
			{ F2_GRANS(s, pruned_tid); continue; }
		dg = sift_f2_pin_dv_granule(rel, pin, g);
		if (mask == NULL && s->pinwin != NULL && sift_pin_win_take(s->pinwin, rel, s, schema, pin, pp, g, win.decided + (Size) wi * np, px, snap))
		{
			if (dg != NULL && dg->ndead > 0)
				f2_note_dirty_granule(s, dir[g].nrows);
			F2_GRANS(s, scanned);
			continue;
		}
		old = MemoryContextSwitchTo(gcx);
		sift_cfstr_memo_open(gcx);
		decided = memcpy(palloc((Size) np), s->preloaded != NULL && s->preloaded->decided != NULL ? s->preloaded->decided : win.decided + (Size) wi * np, np);
		if (s->preloaded == NULL)
			exceptions = win.exceptions + (Size) wi * np;
		else
		{
			exceptions = palloc0(np);
			if (pp->npatch > 0 || pp->nexc > 0)
				for (int k = 0; k < s->npreds; k++)
					exceptions[k] = (pp->npatch > 0 && sift_f2_exc_has(pp->patch, pp->npatch, g, s->preds[k].col)) ||
						(pp->nexc > 0 && s->preds[k].op != SIFT_COLOP_KEY_EXISTS &&
						 sift_f2_exc_blocks_pred(rel, pin, part, &schema->cols[s->preds[k].col], &s->preds[k], pp->exc, pp->nexc, g, s->preds[k].col));
		}
		F2_STAT(read);
		ncand = s->preloaded != NULL ? -1 : s->cands != NULL ? sift_point_cands_rows(s->cands, g, cand, lengthof(cand)) : sift_f2_scan_sparse_rows(rel, s, schema, part, dir != NULL ? &dir[g] : NULL, exceptions, decided, cand);
		if (ncand >= 0)
			F2_STAT(sparse);
		if (s->preloaded != NULL)
			lg = *s->preloaded->granule;
		else
		{
			sift_lazy_granule_open_desc(rel, part, g, &dir[g], &lg);
			if (s->grans != NULL)
				s->grans->bytes_compressed += lg.prefix_len;
		}
		sift_f2_scan_run_granule(rel, s, schema, part, pp, dg, px, snap, gcx, g, &lg, decided, exceptions, mask, ncand, cand, pend_hit, NULL, old);
		MemoryContextSwitchTo(old);
		MemoryContextReset(gcx);
	}
	MemoryContextDelete(gcx);
	pfree(zones);
	pfree(win.decided);
	pfree(win.exceptions);
	pfree(offer_zones);
	pfree(offer_exc);
}

/* The granules [lo, hi) of a pinned part: those the point directory names for a predicate when it names some, else all */
void
scan_span(Relation rel, F2Scan *s, const SiftColSchema *schema, SiftF2PartPin *pin, const PartPreds *pp, uint32 lo, uint32 hi, const SiftPendDelIndex *px, Snapshot snap)
{
	const SiftPointCands *pc = s->cands;

	if (pc == NULL)
		scan_granules(rel, s, schema, pin, pp, lo, hi, px, snap);
	for (uint32 g = pc != NULL ? sift_point_cands_next(pc, lo) : hi; g < hi;)
	{
		uint32		end = g + 1;

		while (end < hi && sift_point_cands_next(pc, end) == end)
			end++;
		scan_granules(rel, s, schema, pin, pp, g, end, px, snap);
		g = sift_point_cands_next(pc, end);
	}
}

#define SIFT_DICT_TEST_NS	0.25	/* a code looked up in the bits of the strings of the dictionary that pass */

/* What an equality on an integer passes of the rows of the part at most: one of the values its zones span */
static double
eq_pass(Relation rel, SiftF2PartPin *pin, int col)
{
	const SiftZone *z = sift_f2_pin_zones(rel, pin, col);
	int64		lo = PG_INT64_MAX,
				hi = PG_INT64_MIN;

	if (z == NULL || pin->part->hdr.ngranules == 0)
		return 1.0;
	for (uint32 g = 0; g < pin->part->hdr.ngranules; g++)
	{
		if (z[g].flags & SIFT_ZONE_NONE)
			return 1.0;
		lo = Min(lo, z[g].min);
		hi = Max(hi, z[g].max);
	}
	return Max(1e-5, 1.0 / ((double) ((uint64) hi - (uint64) lo) + 1.0));
}

/* The order of the first granules, before any was measured: a predicate on a dictionary of the part costs a bit test and passes the share of its strings that match, an equality on an integer passes the
 * share its value takes of the range the zones span */
static void
price_filter(Relation rel, const F2Scan *s, SiftF2PartPin *pin, const PartPreds *pp, const SiftColSchema *schema, SiftAdaptiveFilter *af)
{
	SiftConjunctInit *init;

	if (af->granules_seen > 0 || s->npreds == 0)
		return;
	init = palloc(s->npreds * sizeof(*init));
	for (int k = 0; k < s->npreds; k++)
	{
		const SiftConjunctState *st = &af->st[k];
		const SiftDictPredCache *dc = pp->cf[k].part;

		init[k] = (SiftConjunctInit) {.col = st->col,.barrier_group = st->barrier_group,.pass_prior = st->pass,.cpu_ns_row = st->cpu,.io_bytes_row = st->io};
		if (dc != NULL)
		{
			init[k].cpu_ns_row = SIFT_DICT_TEST_NS;
			init[k].pass_prior = (double) (dc->n_matches + dc->n_maybe) / Max(dc->dict_n, 1);
		}
		else if (s->preds[k].op == SIFT_COLOP_EQ && schema->cols[s->preds[k].col].store == SIFT_COLS_INT)
			init[k].pass_prior = Min(st->pass, eq_pass(rel, pin, s->preds[k].col));
	}
	sift_afilt_reset(af, init, af->io_cold);
	pfree(init);
}

bool
part_open_slot(Relation rel, F2Scan *s, SiftCdiMapSlot *slot, const SiftColSchema *schema, const SiftPartitionEntry *e, const SiftPartTailView *tv, uint64 snap_manifest_ver, SiftF2PartPin *pin, Snapshot snap, uint32 only_g, PartCx *cx)
{
	const bool	patched = tv != NULL ? tv->has_col_delta : false;

	cx->pin = pin;
	cx->pp.exc = sift_cdi_pin_exceptions(s, slot, rel, schema, e, tv, snap_manifest_ver, pin, snap, only_g, &cx->pp.nexc, &cx->pp.cd_map);
	cx->pp.patch = sift_cdi_part_patches(s, cx->pp.cd_map, schema, &cx->pp.npatch);
	if (!sift_f2_scan_part_preds(rel, s, schema, pin->part, cx->pp.exc, cx->pp.nexc, &cx->pp))
	{
		F2_STAT(part_pruned);
		return false;
	}
	sift_f2_scan_stride_begin(rel, s, pin, &cx->pp);
	if (s->lf.af.granules_seen == 0)
		sift_f2_seed_filter(rel, pin->part, &pin->desc, s->preds, s->npreds, &s->lf.af);
	price_filter(rel, s, pin, &cx->pp, schema, &s->lf.af);
	if (s->npreds > 0 && s->part_sink != NULL)
		sift_f2_call_part_sink(s, s->part, false, &s->tids_unneeded);
	s->tids_unneeded &= !patched;
	s->cands = sift_f2_scan_point(rel, s, schema, pin, patched, &cx->pc);
	return true;
}

bool
part_open(Relation rel, F2Scan *s, const SiftColSchema *schema, const SiftPartitionEntry *e, const SiftPartTailView *tv, uint64 snap_manifest_ver, SiftF2PartPin *pin, Snapshot snap, uint32 only_g, PartCx *cx)
{
	return part_open_slot(rel, s, NULL, schema, e, tv, snap_manifest_ver, pin, snap, only_g, cx);
}

static void
scan_pinned(Relation rel, F2Scan *s, const SiftF2Rel *f, const SiftColSchema *schema, const SiftPartitionEntry *e, const SiftPartTailView *tv, uint64 snap_manifest_ver, SiftF2PartPin *pin, const SiftPendDelIndex *px, Snapshot snap)
{
	SiftF2Spans spans;
	int			nspans;
	uint32		only_g = PG_UINT32_MAX;
	PartCx		cx;
	const bool	has_cd = tv != NULL && tv->has_col_delta;

	if (sift_f2_part_dicts_answer(rel, s, e, has_cd, pin, px))
		return;
	nspans = sift_f2_granule_spans(rel, pin->part, f, &s->keys, &s->keyplan, &spans, CurrentMemoryContext);
	if (s->router != NULL)
		nspans = sift_scope_router_filter_spans(s->router, pin->desc.part_gen, spans.items, nspans);
	F2_STAT(parts_read);
	if (has_cd && nspans == 1 && spans.items[0][1] == spans.items[0][0] + 1)
		only_g = spans.items[0][0];
	if (nspans > 0)
	{
		if (part_open(rel, s, schema, e, tv, snap_manifest_ver, pin, snap, only_g, &cx))
		{
			if (nspans > 1 && s->router != NULL && !s->survey && s->gran_sink == NULL)
				(void) sift_f2_prefetch_spans(rel, pin->part, pin->gdir, (const uint32 (*)[2]) spans.items, Min(nspans, 32));
			if (sift_f2_frontier_ready(s) && s->preloaded == NULL)
				sift_f2_scan_pinned_frontier(rel, s, schema, pin, &cx.pp, &spans, nspans, px, snap);
			else
				for (int i = 0; i < nspans; i++)
					scan_span(rel, s, schema, pin, &cx.pp, spans.items[i][0], spans.items[i][1], px, snap);
		}
		else if (s->grans != NULL)
			for (int i = 0; i < nspans; i++)
				s->grans->pruned_dict += spans.items[i][1] - spans.items[i][0];
	}
	sift_f2_spans_release(&spans);
	s->cands = NULL;
}

static void
scan_part(Relation rel, F2Scan *s, const SiftF2Rel *f, const SiftColSchema *schema, const SiftPartitionEntry *e, const SiftPartTailView *tv, uint64 snap_manifest_ver, const SiftPartDesc *d, const SiftPendDelIndex *px, Snapshot snap)
{
	const bool	has_cd = tv != NULL && tv->has_col_delta;

	if (sift_f2_sparse_part_scan(rel, s, f, schema, e, tv, snap_manifest_ver, d, px, snap))
		return;
	SiftF2PartPin *pin = sift_f2_pin_hold(sift_f2_scan_pin(rel, d, (uint32) e->part_id));
	MemoryContext old = CurrentMemoryContext;

	/* pin_win keeps PartPreds pointers across parts until drain/replay */
	if (s->pinwin == NULL)
	{
		MemoryContextSwitchTo(s->part_cx != NULL ? s->part_cx : (s->part_cx = sift_mem_allocset_create(s->cx, "sift f2 scan part")));
		MemoryContextReset(s->part_cx);
	}
	PG_TRY();
	{
		if (!sift_f2_zones_answer(rel, s, pin, e, has_cd, d, px))
			scan_pinned(rel, s, f, schema, e, tv, snap_manifest_ver, pin, px, snap);
	}
	PG_FINALLY();
	{
		MemoryContextSwitchTo(old);
		if (s->pinwin == NULL)
			MemoryContextReset(s->part_cx);
	}
	PG_END_TRY();
	sift_f2_pin_unhold(pin);
}

static bool
part_offered(Relation rel, F2Scan *s, const SiftPartitionEntry *e, const SiftPartDesc *d, const SiftPendDelIndex *px, const SiftPartTailView *tv)
{
	bool		patched = tv != NULL ? tv->has_col_delta : false;
	bool		answered;

	s->part = d;
	s->tids_unneeded = false;
	answered = s->part_sink != NULL && s->npreds == 0 &&
		sift_f2_call_part_sink(s, d, sift_f2_scan_whole_parts(s) && px == NULL && d->dv_blk == InvalidBlockNumber && !patched, &s->tids_unneeded);
	s->tids_unneeded &= !patched;
	return answered;
}

void
scan_slab(Relation rel, F2Scan *s, const SiftF2Rel *f, const SiftColSchema *schema, const SiftPartitionEntry *e, BlockNumber l0_head, const SiftPendDelIndex *px, Snapshot snap)
{
	MemoryContext slab_cx = sift_mem_allocset_create(CurrentMemoryContext, "sift f2 scan slab");
	MemoryContext old = MemoryContextSwitchTo(slab_cx);
/* check-memory: allow bounded to one micro-slab: SIFT_L0_SLAB_MAX_PAGES pages */
	SiftRowBuf *rb = sift_rowbuf_new(&f->spec);
	ColView    *views = MemoryContextAllocZero(slab_cx, schema->ncols * sizeof(ColView));
	bool	   *decided = MemoryContextAllocZero(slab_cx, Max(s->npreds, 1));
	uint64	   *live,
			   *maybe,
			   *bmask;

	{
		bool	   *used = MemoryContextAllocZero(slab_cx, Max(schema->ncols, 1));
		bool		all_used = false;

		sift_f2_scan_used_cols(s, schema, used, &all_used);
		if (l0_head == InvalidBlockNumber)
			l0_head = sift_part_l0_head(rel, e);
		sift_l0_slab_read_cols(rel, e->part_id, l0_head, rb, &f->spec, snap, all_used ? NULL : used);
		MemoryContextSwitchTo(old);
		for (int c = 0; c < f->ncols; c++)
			if (all_used || used[c])
				views[c] = sift_f2_rowbuf_view(rb, c);
	}
	for (int k = 0; k < s->npreds; k++)
		if (s->preds[k].op == SIFT_COLOP_KEY_EXISTS && views[s->preds[k].col].keyp == NULL)
		{
			ColView    *cv = &views[s->preds[k].col];
			bool	   *kp = MemoryContextAlloc(slab_cx, Max(rb->n, 1));

			for (int r = 0; r < rb->n; r++)
				kp[r] = sift_key_row_present(cv->isnull[r], cv->tag != NULL ? cv->tag[r] : 0);
			cv->keyp = kp;
		}
	bmask = sift_f2_scan_slab_bridge(s, rb->tid, rb->n);
	live = s->sink != NULL ? MemoryContextAllocZero(slab_cx, 2 * ((rb->n + 63) / 64 * sizeof(uint64) + sizeof(uint64))) : NULL;
	maybe = live != NULL ? live + (rb->n + 63) / 64 + 1 : NULL;
	for (int r = 0; r < rb->n; r++)
	{
		Verdict		verdict;

		if ((px != NULL && sift_pdel_idx_has(px, rb->tid[r])) || (bmask != NULL && !((bmask[r >> 6] >> (r & 63)) & 1)))
			continue;
		verdict = sift_f2_row_verdict(schema, s, views, decided, r);
		if (s->sink != NULL)
			sift_f2_sink_verdict(s, verdict, live, maybe, r);
		else if (verdict != V_NO)
			emit(s, schema, rb->tid[r], verdict, views, r);
	}
	if (s->sink != NULL && rb->n > 0)
	{
		F2_GRANS(s, l0_slabs_read);
		sift_f2_call_sink(s, &(SiftF2Batch) {.views = views,.tid = rb->tid,.live = live,.maybe = maybe,.scores = s->bscores,.n = rb->n});
	}
	MemoryContextDelete(slab_cx);
}

static bool
part_skipped(const F2Scan *s, uint64 gen)
{
	return s->nskip_gens > 0 && bsearch(&gen, s->skip_gens, s->nskip_gens, sizeof(uint64), tid_cmp) != NULL;
}

int
sift_f2_first_reaching(const SiftPlanSnapshot *plan, const uint8 *lo)
{
	int			a = 0,
				b = plan->npartitions;

	while (a < b)
	{
		int			mid = a + ((b - a) >> 1);

		if (sift_manifest_overlaps(plan->partitions[mid].key_lo, plan->partitions[mid].key_hi, lo, NULL))
			b = mid;
		else
			a = mid + 1;
	}
	return a;
}

int
sift_f2_last_overlapping(const SiftPlanSnapshot *plan, int from, const uint8 *hi)
{
	int			a = from,
				b = plan->npartitions;

	while (a < b)
	{
		int			mid = a + ((b - a) >> 1);

		if (sift_manifest_overlaps(plan->partitions[mid].key_lo, plan->partitions[mid].key_hi, NULL, hi))
			a = mid + 1;
		else
			b = mid;
	}
	return a - 1;
}

bool
sift_f2_part_wanted(F2Scan *s, const SiftPartTailView *tv, const SiftPartDesc *d)
{
	return (s->router == NULL || sift_scope_router_wants_part(s->router, d->part_gen)) &&
		sift_f2_part_overlaps(d, &s->keys) && !part_skipped(s, d->part_gen) &&
		!sift_f2_scan_bridge_part_skip(s, tv->has_col_delta, d) && !sift_f2_scan_tid_part_skip(s, tv->has_col_delta, d);
}

bool
sift_f2_select_entry(const SiftPartitionEntry *e, const SiftPartTailView *tv, const SiftF2KeySet *keys,
					 const SiftF2TimeWin *time, SiftF2TimeWin *win)
{
	*win = sift_f2_time_window_clean_flags(tv->has_col_delta ? tv->col_delta.flags : 0, time);
	return sift_f2_entry_meets_keys(e, keys);
}

void
walk_units(Relation rel, F2Scan *s, const SiftPlanSnapshot *plan, Snapshot snap, const uint64 *staged, int nstaged, bool want_px, F2UnitFn fn, void *arg)
{
	if (want_px && sift_f2_frontier_ready(s)) { sift_f2_walk_units_frontier(rel, s, plan, snap, staged, nstaged, fn, arg); return; }
	const uint8 *lo = s->keys.hull.has_lo ? s->keys.hull.lo : NULL,
			   *hi = s->keys.hull.has_hi ? s->keys.hull.hi : NULL;
	const SiftPendDelIndex *staged_px = want_px ? sift_f2_staged_index(staged, nstaged) : NULL;
	const SiftPartTailView *tails = plan->tails != NULL ? plan->tails : sift_plan_hydrate_tails(rel, &plan, s->cx);

	for (int i = sift_f2_first_reaching(plan, lo); i < plan->npartitions; i++)
	{
		const SiftPartitionEntry *e = &plan->partitions[i];
		const SiftPlanPartList *list = &plan->partlists[i];
		const SiftPartTailView *tv = &tails[i];
		SiftPendDelIndex *px = NULL;
		SiftF2TimeWin win;
		bool		in_window;
		bool        loaded = false;

		CHECK_FOR_INTERRUPTS();
		if (!sift_manifest_overlaps(e->key_lo, e->key_hi, NULL, hi))
			break;
		if (!sift_f2_select_entry(e, tv, &s->keys, &s->time, &win))
			continue;
		in_window = sift_f2_entry_meets_time(e, &win);
		sift_f2_maint_note_parts(rel, e, 1, false);
		const bool	slab_ok = !s->survey && sift_f2_l0_bounds_wanted(tv, &s->keys, &s->time, sift_f2_spec_key_sig(&sift_f2_rel(rel)->spec));

		if (!in_window && !slab_ok)
		{
			F2_STAT(partitions_time_skipped);
			F2_STAT_ADD(parts_time_skipped, list->nparts);
			continue;
		}
		for (int p = 0; p <= list->nparts; p++)
		{
			const SiftPartDesc *d = p < list->nparts ? &list->parts[p] : NULL;

			if (d == NULL)
			{
				if (!slab_ok || !sift_f2_slab_wanted(rel, s, e, tv))
					continue;
			}
			else if (!sift_f2_part_wanted(s, tv, d))
				continue;
			else if (!in_window || !sift_f2_part_meets_time(d, &win))
			{
				F2_STAT(parts_time_skipped);
				continue;
			}
			if (want_px && !loaded)
			{
				px = sift_f2_pending_index_head(rel, e->part_id, tv->pd_head, snap, staged_px);
				loaded = true;
			}
			fn(s, rel, &(F2Unit) {e, d, px, tv, plan->manifest_version}, arg);
		}
		if (px != NULL)
			sift_pdel_idx_release(px, staged_px);
	}
}

typedef struct Collect
{
	const SiftF2Rel *f;
	const SiftColSchema *schema;
	Snapshot	snap;
} Collect;

static void
collect_unit(F2Scan *s, Relation rel, const F2Unit *u, void *arg)
{
	const Collect *c = arg;

	if (u->d == NULL)
		scan_slab(rel, s, c->f, c->schema, u->e, u->tv != NULL ? u->tv->l0_head : InvalidBlockNumber, u->px, c->snap);
	else if (!part_offered(rel, s, u->e, u->d, u->px, u->tv))
		scan_part(rel, s, c->f, c->schema, u->e, u->tv, u->manifest_ver, u->d, u->px, c->snap);
}

/* What the scan reads of the rows the stage of this transaction holds: the check of one key of a unique index finds them in the registry, any other scan reads them from the partitions, to which they are flushed */
static void
stage_for_scan(IndexScanDesc scan, F2Scan *s, const SiftColSchema *schema)
{
	SiftUniqLookup lookup;

	if (sift_f2_unique_lookup(scan, s->cx, &lookup))
	{
		s->pinned_plan = lookup.plan;
		for (int i = 0; i < lookup.hits.n; i++)
			emit(s, schema, sift_f2_tid(&lookup.hits.hit[i].tid), V_MAYBE, NULL, 0);
	}
	else if (sift_stage_has_pending(scan->indexRelation))
		sift_stage_flush(scan->indexRelation);
}

void
sift_f2_scan_count(IndexScanDesc scan)
{
	pgstat_count_index_scan(scan->indexRelation);
	sift_count_search(scan);
}

static bool
f2_scan_part_match(const SiftPartitionEntry *e, void *arg)
{
	return sift_f2_entry_meets_keys(e, &((const F2Scan *) arg)->keys);
}

const SiftPlanSnapshot *
sift_f2_scan_plan_get(Relation rel, const F2Scan *s)
{
	return sift_plan_hydrated_get_matching(rel, s->cx, f2_scan_part_match, (void *) s);
}

void
sift_f2_scan_collect(IndexScanDesc scan, F2Scan *s)
{
	Relation	rel = scan->indexRelation;
	Collect		c = {.f = sift_f2_rel(rel),.schema = sift_col_rel(rel)->schema,.snap = scan->xs_snapshot != NULL ? scan->xs_snapshot : GetActiveSnapshot()};
	int			nstaged;
	uint64	   *staged;
	MemoryContext old = CurrentMemoryContext;
	SiftScanCacheStats *prev_cache = NULL;

	s->collected = true;
	if (!s->possible)
		return;
	s->caller_cx = old;
	if (s->grans != NULL)
		prev_cache = sift_cache_stats_push(&s->grans->cache);
	MemoryContextSwitchTo(s->cx);
	PG_TRY();
	{
		if (s->pinned_plan == NULL && !RecoveryInProgress())
			stage_for_scan(scan, s, c.schema);
		staged = sift_stage_dead(rel, c.snap, &nstaged);
		if (!s->compiled)
			compile_preds(s, c.schema);
		const SiftPlanSnapshot *plan = s->pinned_plan != NULL ? s->pinned_plan : sift_f2_scan_plan_get(rel, s);

		if (s->pinned_plan == NULL && scan->xs_snapshot != NULL && IsMVCCSnapshot(scan->xs_snapshot))
		{
			s->last_snap = scan->xs_snapshot;
			s->last_curcid = scan->xs_snapshot->curcid;
			s->last_cmdid = GetCurrentCommandId(false);
			s->last_manifest_ver = plan->manifest_version;
			s->has_rescan_snap = true;
		}
		walk_units(rel, s, plan, c.snap, staged, nstaged, true, collect_unit, &c);
		if (s->tbm != NULL)
			sink_flush(s->tbm);
		else if (s->stream != NULL)
			sift_f2_stream_finish(s);
		else if (s->sort != NULL)
			tuplesort_performsort(s->sort);
	}
	PG_FINALLY();
	{
		if (s->grans != NULL)
			sift_cache_stats_pop(prev_cache);
		s->caller_cx = NULL;
		MemoryContextSwitchTo(old);
	}
	PG_END_TRY();
}

IndexScanDesc
sift_f2_ambeginscan(Relation index, int nkeys, int norderbys)
{
	IndexScanDesc scan = RelationGetIndexScan(index, nkeys, norderbys);
	F2Scan	   *s = palloc0(sizeof(F2Scan));
	bool		ordered,
				ordpair;

	sift_quarantine_net(index, sift_meta_peek_format(index).flags);
	SIFT_COL_OPEN_GATE();
	s->hdr.ops = &sift_col_v2_ops;
	s->cx = sift_mem_allocset_exact_create(CurrentMemoryContext, "sift f2 scan");
	scan->opaque = s;
	scan->xs_hitupdesc = s->itupdesc = RelationGetDescr(index);
	s->project = sift_col_ioss_take(index, &ordered, &ordpair, &s->want);
	return scan;
}

void
sift_f2_amrescan(IndexScanDesc scan, ScanKey scankey, int nscankeys, ScanKey orderbys, int norderbys)
{
	F2Scan	   *s = scan->opaque;

	if (sift_f2_rescan_replay(scan, s, scankey, nscankeys, norderbys))
		return;
	if (nscankeys > 0)
		memcpy(scan->keyData, scankey, nscankeys * sizeof(ScanKeyData));
	sift_f2_scan_sort_end(s);
	MemoryContextReset(s->cx);
	*s = (F2Scan) {.hdr = s->hdr,.cx = s->cx,.itupdesc = s->itupdesc,.want = s->want,.project = s->project,
				   .ord_off = s->ord_off,.rescans = s->rescans + 1,.rescan = s->rescan};
}
