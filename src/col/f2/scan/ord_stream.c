/*
 * col/f2/scan/ord_stream.c - the ordered scan of an index of format major 2 (col/f2/scan/ord_stream.h): the partitions tile the key space in order; within one the parts overlap, each sorted by key and
 * address (the L0 slab too, once sorted). A cursor (ord_cursor.c) reads a part a window of a granule at a time and a heap merges the cursor heads. A cursor sits between two
 * rows; a mark is those positions, and a turn takes back the last row its cursor advanced over.
 */
#include "postgres.h"
#include "core/bounds.h"

#include "access/genam.h"
#include "access/htup_details.h"
#include "access/itup.h"
#include "miscadmin.h"
#include "utils/memutils.h"
#include "utils/snapmgr.h"

#include "catalog/pg_index.h"

#include "col/f2/cache.h"
#include "col/f2/part/pin_scan.h"
#include "col/f2/pull_prune.h"
#include "col/f2/key/plan.h"
#include "col/f2/l0/stage.h"
#include "col/f2/scan/ord_int.h"
#include "col/f2/scan/ord_stream.h"
#include "col/f2/scan/rescan_cache.h"
#include "col/f2/view.h"
#include "core/cmp.h"
#include "core/errctx.h"
#include "core/memtrack.h"

/* ---- the merge ---- */

static inline bool
heap_before(const SiftOrdStream *os, const int *a, const int *b)
{
	const OrdCursor *x = &os->cur[*a],
			   *y = &os->cur[*b];
	int			c = ord_row_cmp(os, ord_row_at(os, x, x->head), ord_row_at(os, y, y->head));

	c = os->fwd ? c : -c;
	return c < 0 || (c == 0 && *a < *b);
}

SIFT_DEFINE_HEAP(ord_heap, int, const SiftOrdStream *, heap_before)

/* The heads of the cursors in the direction of the scan, and the heap of them */
static void
heap_prime(SiftOrdStream *os)
{
	os->nheap = 0;
	for (int i = 0; i < os->ncur; i++)
	{
		os->cur[i].head = ord_cur_head(os, &os->cur[i], os->fwd);
		if (os->cur[i].head >= 0)
			os->heap[os->nheap++] = i;
	}
	ord_heap_heapify(os->heap, (size_t) os->nheap, os);
}

static void
ord_end_slabs(SiftOrdStream *os)
{
	for (int i = 0; i < os->ncur; i++)
		if (os->cur[i].slab_sort != NULL)
		{
			tuplesort_end(os->cur[i].slab_sort);
			ExecDropSingleTupleTableSlot(os->cur[i].slab_put);
			ExecDropSingleTupleTableSlot(os->cur[i].slab_get);
			os->cur[i].slab_sort = NULL;
		}
}

void
sift_f2_ord_end(F2Scan *s)
{
	if (s->ord != NULL)
		ord_end_slabs(s->ord);
}

static void
ord_release(void *arg)
{
	SiftOrdStream *os = arg;

	os->mat_valid = false;
	for (int i = 0; i < os->ncur; i++)
	{
		SiftF2PartPin *pin = os->cur[i].pin;

		if (pin != NULL)
		{
			sift_f2_pin_slot_detach(&os->cur[i].pin_slot);
			pin->ext_holds--;
			sift_f2_pin_release(pin);
		}
	}
	os->ncur = 0;
}

/* The cursors of partition idx: its L0 slab and the parts the key range and the time window leave, the granules of each that the key plan reaches */
static void
part_cursors(SiftOrdStream *os, int idx, int first, int end)
{
	F2Scan	   *s = os->s;
	const SiftPartitionEntry *e = &os->plan->partitions[idx];
	const SiftPlanPartList *list = &os->plan->partlists[idx];
	const SiftPartTailView *tv = &os->plan->tails[idx];
	const SiftF2TimeWin win = sift_f2_time_window_clean_flags(tv->has_col_delta ? tv->col_delta.flags : 0, &s->time);
	const bool	in_window = sift_f2_entry_meets_time(e, &win);
	MemoryContext old;
	MemoryContextCallback *cb;
	const SiftPendDelIndex *px;

	ord_end_slabs(os);
	os->mat_valid = false;
	if (os->mat_cx != NULL)
		MemoryContextReset(os->mat_cx);
	MemoryContextReset(os->pcx);
	os->ncur = os->nheap = 0;
	os->last = -1;
	if (!sift_f2_entry_overlaps(e, &s->keys))
		return;
	old = MemoryContextSwitchTo(os->pcx);
	cb = MemoryContextAlloc(os->pcx, sizeof(*cb));
	*cb = (MemoryContextCallback) {ord_release, os};
	MemoryContextRegisterResetCallback(os->pcx, cb);
	os->cur = MemoryContextAllocZero(os->pcx, (end - first + 1) * sizeof(OrdCursor));
	os->heap = MemoryContextAlloc(os->pcx, (end - first + 1) * sizeof(int));
	BlockNumber l0_head = tv->l0_head;
	const bool	want_slab = first == 0 && !s->survey && sift_f2_slab_wanted(os->rel, s, e, tv);

	if (!in_window && !want_slab)
	{
		MemoryContextSwitchTo(old);
		return;
	}
	px = sift_f2_pending_index_head(os->rel, e->part_id, tv->pd_head, os->snap, os->staged_px);
	if (want_slab)
	{
		ord_cur_init(os, &os->cur[os->ncur], e, NULL, px);
		os->cur[os->ncur].tv = tv;
		os->cur[os->ncur].manifest_ver = os->plan->manifest_version;
		os->cur[os->ncur++].l0_head = l0_head;
	}
	for (int p = first; p < end; p++)
	{
		const SiftPartDesc *d = &list->parts[p];
		OrdCursor  *c = &os->cur[os->ncur];

		if (!in_window || !sift_f2_part_overlaps(d, &s->keys) || !sift_f2_part_meets_time(d, &win))
			continue;
		ord_cur_init(os, c, e, d, px);
		c->tv = tv;
		c->manifest_ver = os->plan->manifest_version;
		os->ncur++;
		sift_f2_pin_slot_attach(sift_f2_scan_pin(os->rel, d, (uint32) e->part_id), &c->pin_slot, &c->pin);
		c->pin->ext_holds++;
		s->part = d;
		c->ngran = 0;
		c->nspans = sift_f2_granule_spans(os->rel, c->pin->part, os->f, &s->keys, &s->keyplan, &c->spans, os->pcx);
		c->cached = c->nspans > 0 && os->window_rows >= d->nrows && os->rc != NULL && sift_rescan_part_ok(os->rel, e, tv, os->plan->manifest_version, c->pin);
		if (c->nspans > 0 && (c->cached || part_open_slot(os->rel, s, &c->cd_map, os->schema, e, tv, os->plan->manifest_version, c->pin, os->snap, PG_UINT32_MAX, &c->pcx)))
		{
			c->cands = s->cands;
			s->cands = NULL;
			if (c->nspans > SIFT_F2_MAX_RANGES)
				c->span_ends = MemoryContextAlloc(os->pcx, c->nspans * sizeof(uint32));
			for (int i = 0; i < c->nspans; i++)
			{
				c->ngran += c->spans.items[i][1] - c->spans.items[i][0];
				if (c->span_ends != NULL)
					c->span_ends[i] = c->ngran;
			}
		}
		if (c->ngran == 0)
		{
			SiftF2PartPin *pin = c->pin;

			sift_f2_pin_slot_detach(&c->pin_slot);
			pin->ext_holds--;
			sift_f2_pin_release(pin);
			os->ncur--;
		}
	}
	MemoryContextSwitchTo(old);
}

/* Moves through the partitions in the direction until one has a row to give; false past the last */
static bool
ord_fill(SiftOrdStream *os)
{
	while (os->nheap == 0)
	{
		CHECK_FOR_INTERRUPTS();
		os->part += os->fwd ? 1 : -1;
		if (os->part < os->plo || os->part > os->phi)
		{
			os->ended = true;
			return false;
		}
		part_cursors(os, os->part, 0, os->plan->partlists[os->part].nparts);
		heap_prime(os);
	}
	return true;
}

/* Materialize pass-by-reference returned columns for a single emitted winner row from its granule. */
static void
ord_materialize_byref(SiftOrdStream *os, OrdCursor *c, const OrdRow *o, Datum *vals, bool *nulls)
{
	const F2Scan *s = os->s;
	const uint32 g = ord_cur_granule(c, c->win.gi);
	const uint16 r = (uint16) o->row_idx;
	MemoryContext old;
	ColView    *views;

	if (!os->mat_valid || os->mat_part_gen != c->pin->part->hdr.part_gen || os->mat_g != g)
	{
		int			chunks[INDEX_MAX_KEYS];

		MemoryContextReset(os->mat_cx);
		old = MemoryContextSwitchTo(os->mat_cx);
		sift_lazy_granule_open_desc(os->rel, c->pin->part, g, &c->pin->gdir[g], &os->mat_lg);
		for (int k = 0; k < os->nbyref_leaves; k++)
			chunks[k] = os->byref_leaves[k] + 1;
		sift_lazy_granule_load(os->rel, &os->mat_lg, chunks, os->nbyref_leaves);
		os->mat_v = sift_granule_open_part(os->rel, c->pin->part, os->mat_lg.rec, os->mat_lg.gd.data_len, &os->mat_lg.gd);
		os->mat_part_gen = c->pin->part->hdr.part_gen;
		os->mat_g = g;
		os->mat_valid = true;
		MemoryContextSwitchTo(old);
	}
	old = MemoryContextSwitchTo(os->rowcx);
	views = MemoryContextAllocZero(os->rowcx, os->schema->ncols * sizeof(ColView));
	for (int k = 0; k < os->nbyref_leaves; k++)
	{
		const int	leaf = os->byref_leaves[k];

		views[leaf] = sift_f2_decode_view(&os->schema->cols[leaf], &os->mat_v, leaf, os->mat_lg.gd.nrows, false, &r, 1);
		if (os->schema->cols[leaf].path[0] != '\0' && views[leaf].xpay == NULL)
			sift_f2_decode_payloads(&os->mat_v, leaf, &views[leaf]);
	}
	if (c->cd_map.map != NULL)
	{
		const SiftColDeltaPartMap *prev = sift_cdi_scan_swap_map(os->s, c->cd_map.map);

		sift_cdi_scan_patch(os->s, os->schema, g, views, NULL, os->mat_lg.gd.nrows, os->rowcx);
		sift_cdi_scan_swap_map(os->s, prev);
	}
	for (int j = 0; j < s->nret; j++)
	{
		const int	leaf = s->ret_leaf[j];

		if (os->ret_slot[j] >= 0)
			continue;
		nulls[s->ret_att[j] - 1] = !sift_f2_view_datum(&os->schema->cols[leaf], &views[leaf], r,
													   &vals[s->ret_att[j] - 1], TupleDescAttr(s->itupdesc, s->ret_att[j] - 1));
	}
	MemoryContextSwitchTo(old);
}

static void
ord_tuple(IndexScanDesc scan, SiftOrdStream *os, OrdCursor *c, const OrdRow *o)
{
	F2Scan	   *s = os->s;
	Datum		vals[INDEX_MAX_KEYS] = {0};
	bool		nulls[INDEX_MAX_KEYS];
	MemoryContext old = MemoryContextSwitchTo(s->cx);

	memset(nulls, true, scan->xs_hitupdesc->natts);
	if (c->slab_sort != NULL)
	{
		for (int j = 0; j < s->nret; j++)
		{
			vals[s->ret_att[j] - 1] = c->slab_get->tts_values[j + 1];
			nulls[s->ret_att[j] - 1] = c->slab_get->tts_isnull[j + 1];
		}
	}
	else
	{
		for (int j = 0; j < s->nret; j++)
			if (os->ret_slot[j] >= 0)
			{
				vals[s->ret_att[j] - 1] = o->ret[os->ret_slot[j]];
				nulls[s->ret_att[j] - 1] = (o->retnull >> j) & 1;
			}
		if (!os->itup_ok)
			ord_materialize_byref(os, c, o, vals, nulls);
	}
	if (os->itup_ok)
	{
		if (os->itup != NULL)
			pfree(os->itup);
		scan->xs_itup = os->itup = index_form_tuple(scan->xs_itupdesc, vals, nulls);
		os->itup->t_tid = scan->xs_heaptid;
	}
	else
	{
		if (s->htup != NULL)
			heap_freetuple(s->htup);
		scan->xs_hitup = s->htup = heap_form_tuple(scan->xs_hitupdesc, vals, nulls);
		if (c->slab_sort == NULL)
			MemoryContextReset(os->rowcx);
	}
	MemoryContextSwitchTo(old);
}

static bool
ord_next(IndexScanDesc scan, SiftOrdStream *os)
{
	OrdCursor  *c;

	if (os->ended || !ord_fill(os))
		return false;
	c = &os->cur[os->heap[0]];
	sift_f2_tid_set(&scan->xs_heaptid, ord_row_at(os, c, c->head)->tid);
	scan->xs_recheck = ord_row_at(os, c, c->head)->maybe;
	if (scan->xs_want_itup)
		ord_tuple(scan, os, c, ord_row_at(os, c, c->head));
	os->last = os->heap[0];
	if (c->slab_sort != NULL)
		c->slab_pos += os->fwd == c->slab_fwd ? 1 : -1;
	else
		c->pos += os->fwd ? 1 : -1;
	c->head = ord_cur_head(os, c, os->fwd);
	if (c->head < 0)
		os->heap[0] = os->heap[--os->nheap];
	if (os->nheap > 0)
		ord_heap_sift_down(os->heap, 0, (size_t) os->nheap, os);
	return true;
}

/* A scroll that turns round: the row the last cursor gave is not the next one back, the rows between the cursors are */
static void
ord_flip(SiftOrdStream *os, bool fwd)
{
	if (os->ended)
		os->nheap = 0;
	else
	{
		if (os->last >= 0)
			ord_cur_unstep(os, &os->cur[os->last], os->fwd);
		os->fwd = fwd;
		heap_prime(os);
	}
	os->ended = false;
	os->fwd = fwd;
	os->last = -1;
}

static void
leaf_add(int *leaves, int *nleaves, int leaf)
{
	for (int i = 0; i < *nleaves; i++)
		if (leaves[i] == leaf)
			return;
	leaves[(*nleaves)++] = leaf;
}

static void
order_inputs(SiftOrdStream *os)
{
	sift_phase_visit(sift_resource_id(col_scan_ordered, order_inputs_visits, count));
	const Size	budget = (Size) work_mem * 1024 / 2;
	const Size	metadata = sizeof(OrdCursor) + sizeof(int);
	const Size	per_input = metadata + 64 * os->stride;
	const int	fan_in = Max(1, (int) Min(1024, budget / per_input));
	int			inputs = 1;

	for (int i = os->plo; i <= os->phi; i++)
	{
		const SiftPartTailView *tail = &os->plan->tails[i];

		inputs = Max(inputs, os->plan->partlists[i].nparts + (tail->l0_head != InvalidBlockNumber));
	}
	if (inputs <= fan_in && budget / inputs > metadata)
	{
		os->window_rows = (int) Min(PG_UINT16_MAX, (budget / inputs - metadata) / os->stride);
		if (os->window_rows >= 1)
			return;
	}
	os->sort_forward = os->fwd;
	os->window_rows = PG_UINT16_MAX;
	if (!os->itup_ok)
	{
		os->s->sink_leaves = os->all_leaves;
		os->s->nsink_leaves = os->nall_leaves;
	}
	sift_f2_sort_begin(os->s, os);
	for (int i = os->plo; i <= os->phi; i++)
	{
		const int	n = os->plan->partlists[i].nparts;

		for (int p = 0; p < Max(n, 1); p++)
		{
			CHECK_FOR_INTERRUPTS();
			part_cursors(os, i, p, Min(p + 1, n));
			for (int k = 0; k < os->ncur; k++)
				ord_cur_sort(os, &os->cur[k]);
		}
	}
	ord_end_slabs(os);
	os->mat_valid = false;
	if (os->mat_cx != NULL)
		MemoryContextReset(os->mat_cx);
	MemoryContextReset(os->pcx);
	tuplesort_performsort(os->s->sort);
}

static SiftOrdStream *
ord_begin(IndexScanDesc scan, bool fwd)
{
	F2Scan	   *s = scan->opaque;
	Relation	rel = scan->indexRelation;
	SiftOrdStream *os = MemoryContextAllocZero(s->cx, sizeof(SiftOrdStream));
	MemoryContext old = MemoryContextSwitchTo(s->cx);
	int			nstaged;
	uint64	   *staged;

	sift_f2_scan_count(scan);
	if (!s->prepared)
		sift_f2_scan_prepare(scan, s);
	os->s = s;
	os->rel = rel;
	os->snap = scan->xs_snapshot != NULL ? scan->xs_snapshot : GetActiveSnapshot();
	os->f = sift_f2_rel(rel);
	os->schema = sift_col_rel(rel)->schema;
	os->fwd = fwd;
	os->last = -1;
	os->nkey = os->f->nkey;
	os->pcx = sift_mem_allocset_create(s->cx, "sift f2 ordered partition");
	os->rowcx = AllocSetContextCreate(s->cx, "sift f2 ordered row", ALLOCSET_SMALL_SIZES);
	for (int k = 0; k < os->nkey; k++)
	{
		os->key_leaf[k] = os->f->key_cols[k];
		os->desc[k] = (os->f->spec.sort_flags[k] & SIFT_KEY_DESC) != 0;
		os->nulls_first[k] = (os->f->spec.sort_flags[k] & SIFT_KEY_NULLS_FIRST) != 0;
		leaf_add(os->leaves, &os->nleaves, os->key_leaf[k]);
		leaf_add(os->all_leaves, &os->nall_leaves, os->key_leaf[k]);
	}
	os->itup_ok = true;
	for (int j = 0; j < s->nret; j++)
	{
		const bool	byval = TupleDescAttr(s->itupdesc, s->ret_att[j] - 1)->attbyval;

		leaf_add(os->all_leaves, &os->nall_leaves, s->ret_leaf[j]);
		if (byval)
		{
			os->ret_slot[j] = os->nret_byval++;
			leaf_add(os->leaves, &os->nleaves, s->ret_leaf[j]);
		}
		else
		{
			os->ret_slot[j] = -1;
			os->itup_ok = false;
			leaf_add(os->byref_leaves, &os->nbyref_leaves, s->ret_leaf[j]);
		}
	}
	if (!os->itup_ok)
		os->mat_cx = sift_mem_allocset_create(s->cx, "sift f2 ordered mat");
	scan->xs_itupdesc = s->itupdesc;
	os->stride = offsetof(OrdRow, ret) + (Size) os->nret_byval * sizeof(Datum);
	s->sink = ord_sink;
	s->sink_leaves = os->leaves;
	s->nsink_leaves = os->nleaves;
	s->sink_maybe = true;
	if (!s->possible)
	{
		os->ended = true;
		MemoryContextSwitchTo(old);
		return os;
	}
	if (!RecoveryInProgress() && sift_stage_has_pending(rel))
		sift_stage_flush(rel);
	staged = sift_stage_dead(rel, os->snap, &nstaged);
	os->staged_px = sift_f2_staged_index(staged, nstaged);
	if (!s->compiled)
		compile_preds(s, os->schema);
	os->rc = sift_rescan_begin(s, os->f, os->schema);
	os->plan = sift_f2_scan_plan_get(rel, s);
	os->plo = sift_f2_first_reaching(os->plan, s->keys.hull.has_lo ? s->keys.hull.lo : NULL);
	os->phi = sift_f2_last_overlapping(os->plan, os->plo, s->keys.hull.has_hi ? s->keys.hull.hi : NULL);
	os->part = fwd ? os->plo - 1 : os->phi + 1;
	order_inputs(os);
	MemoryContextSwitchTo(old);
	return os;
}

bool
sift_f2_ord_gettuple(IndexScanDesc scan, ScanDirection dir)
{
	F2Scan	   *s = scan->opaque;
	SiftOrdStream *os;
	SiftErrCtx	ctx;
	bool		found;

	if (s->ord == NULL && !s->ord_off)
		s->ord_off = !sift_f2_native_order_matches(scan->indexRelation);
	if (s->ord_off || ScanDirectionIsNoMovement(dir))
		return sift_f2_amgettuple(scan, dir);
	sift_errctx_push(&ctx, RelationGetRelid(scan->indexRelation));
	if (s->ord == NULL)
		s->ord = ord_begin(scan, ScanDirectionIsForward(dir));
	os = s->ord;
	if (s->sort)
	{
		found = tuplesort_gettupleslot(s->sort, ScanDirectionIsForward(dir) == os->sort_forward, false, s->get, NULL);
		if (found)
		{
			slot_getallattrs(s->get);
			const uint64 t = (uint64) DatumGetInt64(s->get->tts_values[0]);

			sift_f2_tid_set(&scan->xs_heaptid, t >> 1);
			scan->xs_recheck = (t & 1) != 0;
			if (scan->xs_want_itup)
				scan->xs_hitup = sift_f2_returned_tuple(scan, s);
		}
	}
	else
	{
		if (ScanDirectionIsForward(dir) != os->fwd)
			ord_flip(os, !os->fwd);
		found = ord_next(scan, os);
	}
	sift_errctx_pop(&ctx);
	return found;
}

/* ---- mark and restore ---- */

void
sift_f2_ord_markpos(IndexScanDesc scan)
{
	SiftOrdStream *os = ((F2Scan *) scan->opaque)->ord;

	if (os == NULL)
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("a sift_col index of format major 2 marks the position of an ordered scan only"),
						errhint("Read the rows in the order of the index key, or through a bitmap scan.")));
	if (os->s->sort)
		return tuplesort_markpos(os->s->sort);
	os->mark.pos = os->mark.pos == NULL ? MemoryContextAlloc(os->s->cx, Max(os->ncur, 1) * sizeof(OrdPos)) : repalloc(os->mark.pos, Max(os->ncur, 1) * sizeof(OrdPos));
	os->mark = (OrdMark) {true, os->fwd, os->ended, os->part, os->last, os->ncur, os->mark.pos};
	for (int i = 0; i < os->ncur; i++)
	{
		OrdCursor  *c = &os->cur[i];
		const bool	marked = c->slab_sort != NULL;

		if (marked && c->slab_cursor >= 0)
			tuplesort_markpos(c->slab_sort);
		os->mark.pos[i] = (OrdPos) {c->loaded, c->win, c->pos, c->slab_pos, c->slab_cursor, marked};
	}
}

void
sift_f2_ord_restrpos(IndexScanDesc scan)
{
	SiftOrdStream *os = ((F2Scan *) scan->opaque)->ord;
	SiftErrCtx	ctx;
	bool		same_part;

	if (os && os->s->sort)
		return tuplesort_restorepos(os->s->sort);
	SIFT_INVARIANT(os != NULL && os->mark.valid, "an ordered scan restores a position it marked");
	os->fwd = os->mark.fwd;
	os->ended = os->mark.ended;
	if (os->mark.part < os->plo || os->mark.part > os->phi)
	{
		os->part = os->mark.part;
		os->nheap = 0;
		os->last = -1;
		return;
	}
	sift_errctx_push(&ctx, RelationGetRelid(scan->indexRelation));
	same_part = os->part == os->mark.part && os->ncur > 0;
	if (!same_part)
		part_cursors(os, os->mark.part, 0, os->plan->partlists[os->mark.part].nparts);
	os->part = os->mark.part;
	SIFT_INVARIANT(os->ncur == os->mark.ncur, "the partition of a mark has the cursors it had");
	for (int i = 0; i < os->ncur; i++)
		ord_cur_restore(os, &os->cur[i], &os->mark.pos[i], same_part);
	os->last = os->mark.last;
	heap_prime(os);
	sift_errctx_pop(&ctx);
}
