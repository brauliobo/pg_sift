/*
 * col/f2/scan/ord_cursor.c - the cursors of the ordered scan of an index of format major 2 (col/f2/scan/ord_int.h). A cursor reads a part a window of rows of a granule at a time through the sink of
 * f2_scan.c (predicates, zones, deletion vectors and pending deletes decide the rows as for any scan): the first window is the first ORD_WIN_FIRST rows that pass the predicates and each next one doubles up to the point directory's
 * limit, then takes the share of the partition budget available to the cursor.
 */
#include "postgres.h"
#include "core/bounds.h"

#include "col/f2/col_delta/idx.h"
#include "col/f2/scan/ord_int.h"
#include "core/cmp.h"
#include "core/memtrack.h"

#define ORD_WIN_FIRST	64
#define ORD_WIN_DOUBLED	4		/* windows of ORD_WIN_FIRST << nwin rows (the last is SIFT_POINT_ROWS_MAX), then the rest of the granule */

StaticAssertDecl((ORD_WIN_FIRST << (ORD_WIN_DOUBLED - 1)) <= SIFT_POINT_ROWS_MAX, "the windows that double are rows a granule decodes at their own values");

int
ord_row_cmp(const SiftOrdStream *os, const OrdRow *a, const OrdRow *b)
{
	for (int k = 0; k < os->nkey; k++)
	{
		const bool	na = (a->knull >> k) & 1,
					nb = (b->knull >> k) & 1;
		int			c;

		if (na || nb)
		{
			if (na != nb)
				return na == os->nulls_first[k] ? -1 : 1;
			continue;
		}
		c = a->key[k] < b->key[k] ? -1 : a->key[k] > b->key[k];
		if (c != 0)
			return os->desc[k] ? -c : c;
	}
	return a->tid < b->tid ? -1 : a->tid > b->tid;
}

static int
row_qcmp(const void *a, const void *b, void *arg)
{
	return ord_row_cmp(arg, a, b);
}

/* Whether the row satisfies the row comparisons of the scan: the first pair of values that differ decides, and a NULL among those it reaches makes the comparison NULL, which no row satisfies */
static bool
row_accepted(const SiftOrdStream *os, const OrdRow *o)
{
	for (int j = 0; j < os->s->nrowcmp; j++)
	{
		const SiftRowBound *rb = &os->s->rowcmp[j];
		int			c = 0;

		for (int k = 0; k < rb->n && c == 0; k++)
		{
			if ((o->knull >> k) & 1)
				return false;
			c = o->key[k] < rb->vals[k].i ? -1 : o->key[k] > rb->vals[k].i;
		}
		if (!(rb->op == SIFT_KOP_GT ? c > 0 : rb->op == SIFT_KOP_GE ? c >= 0 : rb->op == SIFT_KOP_LT ? c < 0 : c <= 0))
			return false;
	}
	return true;
}

static void
sort_slot_put(SiftOrdStream *os, Tuplesortstate *sort, TupleTableSlot *slot, const OrdRow *row, const SiftF2Batch *b, int r)
{
	F2Scan	   *s = os->s;
	MemoryContext old = MemoryContextSwitchTo(os->rowcx);

	ExecClearTuple(slot);
	slot->tts_values[0] = Int64GetDatum((int64) (row->tid << 1 | row->maybe));
	slot->tts_isnull[0] = false;
	for (int j = 0; j < s->nret; j++)
	{
		slot->tts_values[j + 1] = (Datum) 0;
		slot->tts_isnull[j + 1] = !sift_f2_view_datum(&os->schema->cols[s->ret_leaf[j]], &b->views[s->ret_leaf[j]], r,
													  &slot->tts_values[j + 1], TupleDescAttr(s->itupdesc, s->ret_att[j] - 1));
	}
	for (int k = 0; k < os->nkey; k++)
	{
		slot->tts_isnull[s->nret + 1 + k] = (row->knull >> k) & 1;
		slot->tts_values[s->nret + 1 + k] = Int64GetDatum(row->key[k]);
	}
	ExecStoreVirtualTuple(slot);
	tuplesort_puttupleslot(sort, slot);
	ExecClearTuple(slot);
	MemoryContextSwitchTo(old);
	MemoryContextReset(os->rowcx);
}

static void
sort_row(SiftOrdStream *os, const OrdRow *row, const SiftF2Batch *b, int r)
{
	sift_phase_visit(sift_resource_id(col_scan_ordered, sort_row_visits, count));
	sort_slot_put(os, os->s->sort, os->s->put, row, b, r);
}

static void
slab_sort_init(SiftOrdStream *os, OrdCursor *c)
{
	MemoryContext old = MemoryContextSwitchTo(os->pcx);
	AttrNumber	att[SIFT_BOUND_COMPS + 1];
	Oid			op[SIFT_BOUND_COMPS + 1],
				coll[SIFT_BOUND_COMPS + 1] = {0};
	bool		nulls_first[SIFT_BOUND_COMPS + 1] = {0};
	TupleDesc	desc = sift_f2_sort_tupdesc(os->s, os, c->slab_fwd, att, op, coll, nulls_first);

	c->slab_put = MakeSingleTupleTableSlot(desc, &TTSOpsVirtual);
	c->slab_get = MakeSingleTupleTableSlot(desc, &TTSOpsMinimalTuple);
	c->slab_sort = tuplesort_begin_heap(desc, os->nkey + 1, att, op, coll, nulls_first, Max(64, work_mem / 4), NULL, TUPLESORT_RANDOMACCESS);
	MemoryContextSwitchTo(old);
}

static void
slab_unpack(SiftOrdStream *os, OrdCursor *c)
{
	const F2Scan *s = os->s;
	OrdRow	   *o = ord_row_at(os, c, 0);
	uint64		t;

	slot_getallattrs(c->slab_get);
	t = (uint64) DatumGetInt64(c->slab_get->tts_values[0]);
	o->tid = t >> 1;
	o->maybe = (uint8) (t & 1);
	o->row_idx = 0;
	o->knull = 0;
	o->retnull = 0;
	for (int k = 0; k < os->nkey; k++)
	{
		const bool	isnull = c->slab_get->tts_isnull[s->nret + 1 + k];

		o->knull |= (uint8) isnull << k;
		o->key[k] = isnull ? 0 : DatumGetInt64(c->slab_get->tts_values[s->nret + 1 + k]);
	}
	c->slab_slot_valid = true;
}

static void
slab_seek(SiftOrdStream *os, OrdCursor *c, int64 want)
{
	if (c->slab_cursor == want && c->slab_slot_valid)
		return;
	if (c->slab_cursor == want)
	{
		if (want == 0)
		{
			tuplesort_rescan(c->slab_sort);
			c->slab_cursor = -1;
		}
		else
		{
			bool		ok = tuplesort_gettupleslot(c->slab_sort, false, false, c->slab_get, NULL);

			SIFT_INVARIANT(ok, "slab sort steps back to re-read marked row");
			c->slab_cursor--;
		}
	}
	while (c->slab_cursor < want)
	{
		bool		ok = tuplesort_gettupleslot(c->slab_sort, true, false, c->slab_get, NULL);

		SIFT_INVARIANT(ok, "slab sort steps forward within bounds");
		c->slab_cursor++;
	}
	while (c->slab_cursor > want)
	{
		bool		ok = tuplesort_gettupleslot(c->slab_sort, false, false, c->slab_get, NULL);

		SIFT_INVARIANT(ok, "slab sort steps backward within bounds");
		c->slab_cursor--;
	}
	slab_unpack(os, c);
}

void
ord_sink(void *arg, const SiftF2Batch *b)
{
	OrdCursor  *c = arg;
	SiftOrdStream *os = c->os;
	const F2Scan *s = os->s;
	const bool	to_sort = s->sort != NULL || c->slab_sorting;
	const int	nlive = to_sort ? 1 : c->nrows + sift_f2_batch_rows(b);

	if (nlive > c->cap)
	{
		c->rows = c->rows == NULL ? MemoryContextAlloc(os->pcx, (Size) nlive * os->stride) :
			repalloc(c->rows, (Size) nlive * os->stride);
		c->cap = nlive;
	}
	for (int w = 0; w < (b->n + 63) / 64; w++)
		for (uint64 bits = b->live[w] | b->maybe[w]; bits != 0; bits &= bits - 1)
		{
			const int	r = w * 64 + __builtin_ctzll(bits);
			OrdRow	   *o = ord_row_at(os, c, c->nrows++);

			o->tid = b->tid[r];
			o->maybe = (((b->maybe[w] >> (r & 63)) & 1) | s->recheck_all) != 0;
			o->row_idx = (uint32) r;
			o->knull = 0;
			o->retnull = 0;
			for (int k = 0; k < os->nkey; k++)
			{
				const ColView *cv = &b->views[os->key_leaf[k]];

				o->key[k] = cv->isnull[r] ? 0 : cv->i[r];
				o->knull |= (uint8) cv->isnull[r] << k;
			}
			if (!row_accepted(os, o))
			{
				c->nrows--;
				continue;
			}
			if (s->sort != NULL)
			{
				sort_row(os, o, b, r);
				c->nrows = 0;
				continue;
			}
			if (c->slab_sorting)
			{
				if (c->slab_sort == NULL)
					slab_sort_init(os, c);
				sort_slot_put(os, c->slab_sort, c->slab_put, o, b, r);
				c->slab_nrows++;
				c->nrows = 0;
				continue;
			}
			for (int j = 0; j < s->nret; j++)
				if (os->ret_slot[j] >= 0 &&
					!sift_f2_view_datum(&os->schema->cols[s->ret_leaf[j]], &b->views[s->ret_leaf[j]], r,
										&o->ret[os->ret_slot[j]], TupleDescAttr(s->itupdesc, s->ret_att[j] - 1)))
					o->retnull |= 1U << j;
		}
}

/* ---- the windows ---- */

/* The rows [w.lo, w.hi) of a granule to read: the first keep of those that pass the predicates (the last, reading backward); keep == 0: all */
typedef struct OrdReq
{
	OrdWin		w;
	int			keep;
} OrdReq;

/* The granule of the part the gi-th granule of the spans of the cursor is */
uint32
ord_cur_granule(const OrdCursor *c, uint32 gi)
{
	int			sp = 0;

	if (c->span_ends != NULL)
	{
		int			end = c->nspans;

		SIFT_BISECT(int, m, sp, end, c->span_ends[m] <= gi);
		return c->spans.items[sp][1] - (c->span_ends[sp] - gi);
	}
	for (; gi >= c->spans.items[sp][1] - c->spans.items[sp][0]; sp++)
		gi -= c->spans.items[sp][1] - c->spans.items[sp][0];
	return gi + c->spans.items[sp][0];
}

static OrdReq
req_all(const OrdCursor *c, uint32 gi)
{
	return (OrdReq) {{gi, 0, c->pin->gdir[ord_cur_granule(c, gi)].nrows}, 0};
}

static OrdReq
req_keep(const OrdCursor *c, OrdReq r)
{
	if (!c->cached)
		r.keep = c->nwin < ORD_WIN_DOUBLED ? Min(ORD_WIN_FIRST << c->nwin, c->os->window_rows) : c->os->window_rows;
	return r;
}

static OrdReq
win_first(const OrdCursor *c, bool fwd)
{
	return c->pin == NULL ? (OrdReq) {{0}, 0} : req_keep(c, req_all(c, fwd ? 0 : c->ngran - 1));
}

/* The rows after the window in hand in the direction; false past the last row of the cursor (the slab is one window) */
static bool
win_next(const OrdCursor *c, bool fwd, OrdReq *r)
{
	const OrdWin *p = &c->win;
	OrdReq		here;

	if (c->pin == NULL)
		return false;
	here = req_all(c, p->gi);
	if (fwd ? p->hi < here.w.hi : p->lo > 0)
		*r = fwd ? (OrdReq) {{p->gi, p->hi, here.w.hi}, 0} : (OrdReq) {{p->gi, 0, p->lo}, 0};
	else if (fwd ? p->gi + 1 < c->ngran : p->gi > 0)
		*r = req_all(c, fwd ? p->gi + 1 : p->gi - 1);
	else
		return false;
	*r = req_keep(c, *r);
	return true;
}

/* Everything the cursor read in the direction before the window in hand: the rest of its granule, else the whole granule before */
static OrdReq
win_before(const OrdCursor *c, bool fwd)
{
	const OrdWin *p = &c->win;
	const OrdReq here = req_all(c, p->gi);

	if (fwd ? p->lo > 0 : p->hi < here.w.hi)
		return fwd ? (OrdReq) {{p->gi, 0, p->lo}, 0} : (OrdReq) {{p->gi, p->hi, here.w.hi}, 0};
	return req_all(c, fwd ? p->gi - 1 : p->gi + 1);
}

/* The live rows of the request in the order of the key; the window is what the scan took of its range */
static void
cur_load(SiftOrdStream *os, OrdCursor *c, OrdReq q, bool fwd)
{
	F2Scan	   *s = os->s;
	MemoryContext old = MemoryContextSwitchTo(s->cx);
	uint32		g;

	c->nrows = 0;
	c->win = q.w;
	c->loaded = true;
	s->sink_arg = c;
	s->part = c->d;
	if (c->pin == NULL)
	{
		if (s->sort == NULL && (!os->itup_ok || (c->tv != NULL && c->tv->l0_rows > (uint64) os->window_rows)))
		{
			c->slab_sorting = true;
			c->slab_fwd = fwd;
			c->slab_nrows = 0;
			c->slab_pos = 0;
			c->slab_cursor = -1;
			c->slab_slot_valid = false;
			if (!os->itup_ok)
			{
				s->sink_leaves = os->all_leaves;
				s->nsink_leaves = os->nall_leaves;
			}
			scan_slab(os->rel, s, os->f, os->schema, c->e, c->l0_head, c->px, os->snap);
			s->sink_leaves = os->leaves;
			s->nsink_leaves = os->nleaves;
			c->slab_sorting = false;
			if (c->slab_sort != NULL)
				tuplesort_performsort(c->slab_sort);
			MemoryContextSwitchTo(old);
			return;
		}
		scan_slab(os->rel, s, os->f, os->schema, c->e, c->l0_head, c->px, os->snap);
		if (s->sort == NULL && c->nrows > 1)
			qsort_arg(c->rows, c->nrows, os->stride, row_qcmp, os);
		MemoryContextSwitchTo(old);
		return;
	}
	if (c->cached)
	{
		sift_rescan_granule(os->rel, s, os->rc, os->schema, c->pin, c->tv, c->manifest_ver, ord_cur_granule(c, q.w.gi), c->px, os->snap);
		MemoryContextSwitchTo(old);
		return;
	}
	{
		int			nexc = c->pcx.pp.nexc;
		const SiftVariantExcSummary *exc = sift_cdi_slot_exceptions(s, &c->cd_map, os->rel, os->schema, c->e, c->tv, c->manifest_ver, c->pin->part, os->snap, c->pcx.pp.exc, &nexc);

		if (exc != c->pcx.pp.exc)
			pfree((void *) exc);
	}
	g = ord_cur_granule(c, q.w.gi);
	s->cands = c->cands;
	s->rowwin = (SiftF2RowWin) {q.w.lo, q.w.hi, q.keep, fwd, fwd ? q.w.hi : q.w.lo};
	scan_span(os->rel, s, os->schema, c->pin, &c->pcx.pp, g, g + 1, c->px, os->snap);
	if (fwd)
		c->win.hi = s->rowwin.end;
	else
		c->win.lo = s->rowwin.end;
	s->rowwin = (SiftF2RowWin) {0};
	s->cands = NULL;
	MemoryContextSwitchTo(old);
}

void
ord_cur_sort(SiftOrdStream *os, OrdCursor *c)
{
	sift_phase_visit(sift_resource_id(col_scan_ordered, ord_cur_sort_visits, count));
	for (uint32 i = 0; i < c->ngran; i++)
		cur_load(os, c, c->pin ? req_all(c, i) : (OrdReq) {0}, true);
}

void
ord_cur_init(SiftOrdStream *os, OrdCursor *c, const SiftPartitionEntry *e, const SiftPartDesc *d, const SiftPendDelIndex *px)
{
	memset(c, 0, sizeof(*c));
	c->os = os;
	c->e = e;
	c->d = d;
	c->px = px;
	c->cd_map.cx = os->pcx;
	c->ngran = 1;
}

static void
cur_enter(SiftOrdStream *os, OrdCursor *c, OrdReq q, bool fwd)
{
	cur_load(os, c, q, fwd);
	c->nwin++;
	c->pos = fwd ? 0 : c->nrows;
}

int
ord_cur_head(SiftOrdStream *os, OrdCursor *c, bool fwd)
{
	OrdReq		q;

	if (!c->loaded)
	{
		if (c->ngran == 0)
			return -1;
		cur_enter(os, c, win_first(c, fwd), fwd);
	}
	if (c->slab_sort != NULL)
	{
		const int64 want = fwd == c->slab_fwd ? c->slab_pos : c->slab_pos - 1;

		if (want < 0 || want >= c->slab_nrows)
			return -1;
		slab_seek(os, c, want);
		return 0;
	}
	for (;;)
	{
		if (fwd ? c->pos < c->nrows : c->pos > 0)
			return fwd ? c->pos : c->pos - 1;
		if (!win_next(c, fwd, &q))
			return -1;
		cur_enter(os, c, q, fwd);
	}
}

void
ord_cur_unstep(SiftOrdStream *os, OrdCursor *c, bool fwd)
{
	if (c->slab_sort != NULL)
	{
		c->slab_pos += fwd == c->slab_fwd ? -1 : 1;
		return;
	}
	while (fwd ? c->pos == 0 : c->pos == c->nrows)
	{
		cur_load(os, c, req_keep(c, win_before(c, fwd)), !fwd);
		c->pos = fwd ? c->nrows : 0;
	}
	c->pos += fwd ? -1 : 1;
}

void
ord_cur_restore(SiftOrdStream *os, OrdCursor *c, const OrdPos *p, bool same_part)
{
	if (c->pin == NULL)
	{
		if (p->loaded)
		{
			if (!c->loaded)
				cur_load(os, c, (OrdReq) {0}, os->fwd);
			if (c->slab_sort != NULL)
			{
				if (same_part && p->slab_marked)
				{
					if (p->slab_cursor >= 0)
					{
						tuplesort_restorepos(c->slab_sort);
						c->slab_cursor = p->slab_cursor;
					}
					else
					{
						tuplesort_rescan(c->slab_sort);
						c->slab_cursor = -1;
					}
					c->slab_slot_valid = false;
				}
				c->slab_pos = p->slab_pos;
				c->loaded = true;
				return;
			}
		}
		c->loaded = p->loaded;
		c->pos = p->pos;
		return;
	}
	{
		const bool	same = c->loaded && c->win.gi == p->win.gi && c->win.lo == p->win.lo && c->win.hi == p->win.hi;

		if (p->loaded && !same)
			cur_load(os, c, (OrdReq) {p->win, 0}, true);
		c->loaded = p->loaded;
		c->pos = p->pos;
	}
}
