/*
 * agg/par/winrun.c - the driver of agg/par/winrun.h: the leader makes the items, the threads run agg/par/winpart.h over them, the leader gives the rows of each item to the node in order.
 */
/* check-memory: allow-allocs the arrays of an item follow its rows, and the items in flight are bounded by their share of work_mem */
#include "postgres.h"

#include "miscadmin.h"
#include "utils/float.h"

#include "agg/par/winpart.h"
#include "agg/par/winrun.h"
#include "agg/par/winspill.h"
#include "agg/win/frame.h"
#include "agg/batch.h"
#include "core/memtrack.h"
#include "core/par/morsel.h"
#include "core/par/pool.h"

#define ITEM_ROWS_MAX	16384
#define ITEM_ROWS_MIN	128

typedef struct WinSlot
{
	uint32		cap;			/* the rows of the input arrays */
	uint32		pcap;
	uint32		ocap;			/* the rows of the output arrays */
	uint32		n;
	uint32		nparts;
	uint64	   *tag;
	int64	   **ord;
	uint8	   **ord_null;
	int64	   **arg;
	uint8	   **arg_null;
	uint32	   *pstart;
	uint32	   *perm;
	uint32	   *tmp;
	uint8	   *peer;
	uint64	   *otag;
	SiftWinVal *res;
	bool	   *res_nulls;
	SiftParWinSpill *spill;		/* the last partition of the item is more than max_part_bytes: its rows are here, and the leader runs them when the item is released */
	SiftParWinItem item;
} WinSlot;

struct SiftAggParWinRun
{
	MemoryContext cx;
	SiftParWinSpec ws;
	SiftAggSource *src;
	SiftWinCarry *carry;
	SiftAggParWinEmit emit;
	void	   *emit_arg;
	int			n_part;
	int			*part_slot;
	int			*ord_slot;
	int			*arg_slot;
	WinSlot    *slot;
	uint32		nslots;
	int			nthreads;
	SiftParArenas *arenas;
	uint32		ready;
	uint32		out_slot;
	uint32		out_row;
	bool		spill_started;
	SiftAggBatch cur;
	uint32		cpos;
	bool		cur_live;
	bool		src_done;
	bool		have_prev;
	int64		*prev;
	uint8		*prev_null;
	int64	   *spill_ord, *spill_arg;
	uint8	   *spill_ord_null, *spill_arg_null;
	uint64		part_bytes;
	uint64		serial_row_bytes;	/* what agg/win/partsort.c counts for a row whose every column holds a value */
	uint64		max_part_bytes;
	uint64		row_bytes;		/* what an item takes for a row */
	uint32		target;			/* the rows an item reaches before it ends at the next partition */
	uint64		budget;
	uint64		inflight_bytes;
	bool		has_spill;			/* one spill at a time, at the end of the wave */
	SiftWinStats stats;
};

typedef SiftAggParWinRun ParWin;

static size_t
elem_size(SiftVecType t)
{
	switch (t)
	{
		case SVEC_I32:
			return 4;
		case SVEC_I64:
		case SVEC_F64:
		case SVEC_NUM64:
			return 8;
		default:
			return 16;
	}
}

bool
sift_agg_par_win_wanted(const SiftAggWindowSpec *spec, const SiftAggInput *in)
{
	const SiftWindowSpec *win = &spec->win;

	if (spec->winx != NULL || !spec->partsort || win->mode != SWIN_MODE_WINDOW || win->topk.active ||
		sift_win_needs_frame_buf(win) || win->n_part == 0 || sift_par_pool_threads() < 2)
		return false;
	for (int k = 0; k < win->n_part; k++)
		if (in->col[spec->part_slot[k]].type != SVEC_I32 && in->col[spec->part_slot[k]].type != SVEC_I64)
			return false;
	for (int k = 0; k < win->n_ord; k++)
	{
		const SiftVecType t = in->col[spec->ord_slot[k]].type;

		if (t != SVEC_I32 && t != SVEC_I64 && t != SVEC_F64)
			return false;
	}
	for (int f = 0; f < win->n_funcs; f++)
		if (!sift_par_win_func_ok(&win->funcs[f]) || (win->funcs[f].range_frame && win->n_ord == 0))
			return false;
	return true;
}

/* ---- the items ---- */

static void *
grow_array(ParWin *w, void *p, uint32 oldcap, uint32 cap, size_t esz)
{
	return oldcap == 0 ? MemoryContextAlloc(w->cx, esz * (Size) cap) : repalloc(p, esz * (Size) cap);
}

/* The capacity an array of cap items grows to for need of them: twice cap at least, and never past what a uint32 counts */
static uint32
grow_cap(uint32 cap, uint64 need, uint32 first)
{
	const uint64 to = Max(Max(need, (uint64) cap * 2), first);

	if (to > PG_UINT32_MAX)
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("a window partition of the parallel aggregate has over %u rows", PG_UINT32_MAX),
						errhint("Run the window function in PostgreSQL.")));
	return (uint32) to;
}

static void
in_grow(ParWin *w, WinSlot *s, uint32 need)
{
	const uint32 cap = grow_cap(s->cap, need, ITEM_ROWS_MIN);

	s->tag = grow_array(w, s->tag, s->cap, cap, sizeof(uint64));
	for (int k = 0; k < w->ws.n_ord; k++)
	{
		s->ord[k] = grow_array(w, s->ord[k], s->cap, cap, sizeof(int64));
		s->ord_null[k] = grow_array(w, s->ord_null[k], s->cap, cap, sizeof(uint8));
	}
	for (int f = 0; f < w->ws.nfuncs; f++)
		if (w->arg_slot[f] >= 0)
		{
			s->arg[f] = grow_array(w, s->arg[f], s->cap, cap, sizeof(int64));
			s->arg_null[f] = grow_array(w, s->arg_null[f], s->cap, cap, sizeof(uint8));
		}
	s->cap = cap;
}

static void
out_free(WinSlot *s)
{
	if (s->ocap == 0)
		return;
	pfree(s->perm);
	pfree(s->tmp);
	pfree(s->peer);
	pfree(s->otag);
	pfree(s->res);
	pfree(s->res_nulls);
	s->perm = s->tmp = NULL;
	s->peer = NULL;
	s->otag = NULL;
	s->res = NULL;
	s->res_nulls = NULL;
	s->ocap = 0;
}

static void
out_reserve(ParWin *w, WinSlot *s, uint32 n)
{
	if (s->ocap >= n)
		return;
	out_free(s);
	s->perm = MemoryContextAlloc(w->cx, sizeof(uint32) * n);
	s->tmp = MemoryContextAlloc(w->cx, sizeof(uint32) * n);
	s->peer = MemoryContextAlloc(w->cx, n);
	s->otag = MemoryContextAlloc(w->cx, sizeof(uint64) * n);
	s->res = MemoryContextAllocAligned(w->cx, sizeof(SiftWinVal) * w->ws.nfuncs * n, _Alignof(SiftWinVal), 0);
	s->res_nulls = MemoryContextAlloc(w->cx, sizeof(bool) * w->ws.nfuncs * n);
	s->ocap = n;
}

static void
slot_free(const ParWin *w, WinSlot *s)
{
	if (s->cap > 0)
	{
		pfree(s->tag);
		s->tag = NULL;
		for (int k = 0; k < w->ws.n_ord; k++)
			if (s->ord[k] != NULL)
			{
				pfree(s->ord[k]);
				pfree(s->ord_null[k]);
				s->ord[k] = NULL;
			}
		for (int f = 0; f < w->ws.nfuncs; f++)
			if (s->arg[f] != NULL)
			{
				pfree(s->arg[f]);
				pfree(s->arg_null[f]);
				s->arg[f] = NULL;
			}
		s->cap = 0;
	}
	if (s->pcap > 0)
		pfree(s->pstart);
	s->pstart = NULL;
	s->pcap = 0;
	out_free(s);
}

static inline int64
win_cell(const SiftVec *v, uint32 r, uint8 *null)
{
	*null = !sift_vec_valid_at(v, r);
	if (*null)
		return 0;
	return v->type == SVEC_I32 ? (int64) ((const int32 *) v->data)[r] : ((const int64 *) v->data)[r];
}

static inline bool
batch_row_active(const SiftAggBatch *b, uint32 r)
{
	return b->mask == NULL || ((b->mask[r >> 6] >> (r & 63)) & 1);
}

static bool
starts_partition(const ParWin *w, uint32 r)
{
	if (!w->have_prev)
		return true;
	for (int k = 0; k < w->n_part; k++)
	{
		uint8		null;
		const int64 x = win_cell(&w->cur.col[w->part_slot[k]], r, &null);

		if (null != w->prev_null[k] || x != w->prev[k])
			return true;
	}
	return false;
}

static void
open_partition(ParWin *w, WinSlot *s, uint32 r)
{
	if ((uint64) s->nparts + 2 > s->pcap)
	{
		const uint32 pcap = grow_cap(s->pcap, (uint64) s->nparts + 2, 256);

		s->pstart = s->pcap == 0 ? MemoryContextAlloc(w->cx, sizeof(uint32) * pcap) : repalloc(s->pstart, sizeof(uint32) * pcap);
		s->pcap = pcap;
	}
	s->pstart[s->nparts++] = s->n;
	for (int k = 0; k < w->n_part; k++)
		w->prev[k] = win_cell(&w->cur.col[w->part_slot[k]], r, &w->prev_null[k]);
	w->have_prev = true;
	w->part_bytes = 0;
}

static void
spill_put_item_row(const ParWin *w, WinSlot *s, uint32 i)
{
	int64	   *ord = w->spill_ord, *arg = w->spill_arg;
	uint8	   *ord_null = w->spill_ord_null, *arg_null = w->spill_arg_null;

	for (int k = 0; k < w->ws.n_ord; k++)
	{
		ord[k] = s->ord[k][i];
		ord_null[k] = s->ord_null[k][i];
	}
	for (int f = 0; f < w->ws.nfuncs; f++)
		if (w->arg_slot[f] >= 0)
		{
			arg[f] = s->arg[f][i];
			arg_null[f] = s->arg_null[f][i];
		}
	sift_par_win_spill_put(s->spill, s->tag[i], ord, ord_null, arg, arg_null);
}

static void
spill_put_batch_row(const ParWin *w, WinSlot *s, uint32 r)
{
	int64	   *ord = w->spill_ord, *arg = w->spill_arg;
	uint8	   *ord_null = w->spill_ord_null, *arg_null = w->spill_arg_null;

	for (int k = 0; k < w->ws.n_ord; k++)
		ord[k] = win_cell(&w->cur.col[w->ord_slot[k]], r, &ord_null[k]);
	for (int f = 0; f < w->ws.nfuncs; f++)
		if (w->arg_slot[f] >= 0)
			arg[f] = win_cell(&w->cur.col[w->arg_slot[f]], r, &arg_null[f]);
	sift_par_win_spill_put(s->spill, w->cur.tag[r], ord, ord_null, arg, arg_null);
}

/* the partition being read is more than max_part_bytes: its rows leave the item for a sort, and the rest of it goes there as it is read */
static void
open_spill(ParWin *w, WinSlot *s)
{
	const uint32 from = s->pstart[s->nparts - 1];

	s->spill = sift_par_win_spill_open(w->cx, &w->ws, w->ord_slot, w->arg_slot, w->max_part_bytes);
	w->has_spill = true;
	for (uint32 i = from; i < s->n; i++)
		spill_put_item_row(w, s, i);
	s->n = from;
	s->nparts--;
}

static void
add_row(ParWin *w, WinSlot *s, uint32 r)
{
	const uint32 i = s->n;

	if (i == s->cap)
		in_grow(w, s, i + 1);
	s->tag[i] = w->cur.tag[r];
	for (int k = 0; k < w->ws.n_ord; k++)
		s->ord[k][i] = win_cell(&w->cur.col[w->ord_slot[k]], r, &s->ord_null[k][i]);
	for (int f = 0; f < w->ws.nfuncs; f++)
		if (w->arg_slot[f] >= 0)
			s->arg[f][i] = win_cell(&w->cur.col[w->arg_slot[f]], r, &s->arg_null[f][i]);
	s->n++;
	w->stats.rows_in++;
	w->part_bytes += Max(w->row_bytes, w->serial_row_bytes);
	if (w->part_bytes > w->max_part_bytes)
		open_spill(w, s);
}

static bool
next_batch(ParWin *w)
{
	if (w->src_done)
		return false;
	CHECK_FOR_INTERRUPTS();
	if (!w->src->next(w->src, &w->cur))
	{
		w->src_done = true;
		return false;
	}
	SIFT_INVARIANT(w->cur.tag != NULL, "the rows of a window have no tag");
	if (w->carry != NULL)
		sift_win_carry_put(w->carry, &w->cur);
	w->cur_live = true;
	w->cpos = 0;
	return true;
}

/* true: the item has reached its rows (or ends with the partition it sorts) and the next row starts a partition */
static bool
take_rows(ParWin *w, WinSlot *s)
{
	for (; w->cpos < w->cur.n; w->cpos++)
	{
		const uint32 r = w->cpos;
		bool		start;

		if (!batch_row_active(&w->cur, r))
			continue;
		start = starts_partition(w, r);
		if (start && s->n >= w->target)
			return true;
		if (start)
			open_partition(w, s, r);
		add_row(w, s, r);
		if (s->spill != NULL)
		{
			w->cpos++;
			return true;
		}
	}
	w->cur_live = false;
	return false;
}

static void
seal(ParWin *w, WinSlot *s)
{
	s->pstart[s->nparts] = s->n;
	out_reserve(w, s, s->n);
	s->item = (SiftParWinItem) {.n = s->n,.nparts = s->nparts,.pstart = s->pstart,.tag = s->tag,.perm = s->perm,.tmp = s->tmp,.peer = s->peer,.otag = s->otag,.res = s->res,
		.res_nulls = s->res_nulls,.ord = (const int64 *const *) s->ord,.ord_null = (const uint8 *const *) s->ord_null,
		.arg = (const int64 *const *) s->arg,.arg_null = (const uint8 *const *) s->arg_null};
	w->inflight_bytes += (uint64) s->n * w->row_bytes;
}

/* ---- the operator ---- */

static bool
win_feed(void *ctx, uint32 item)
{
	ParWin	   *w = ctx;
	WinSlot    *s;

	if (item == w->nslots || w->has_spill || (item > 0 && w->inflight_bytes >= w->budget))
		return false;
	s = &w->slot[item];
	s->n = 0;
	s->nparts = 0;
	for (;;)
	{
		if (!w->cur_live && !next_batch(w))
			break;
		if (take_rows(w, s))
		{
			seal(w, s);
			return true;
		}
	}
	if (s->n == 0 && s->spill == NULL)
		return false;
	seal(w, s);
	return true;
}

static bool
win_phase1(void *ctx, int worker, uint32 lo, uint32 hi, SiftArena *scratch, uint32 *done, SiftErr *err)
{
	ParWin	   *w = ctx;
	const WinSlot *s = &w->slot[lo % w->nslots];

	if (s->item.n > 0 && !sift_par_win_run(&w->ws, &s->item, err))
		return false;
	*done = 1;
	return true;
}

static void
spill_emit(void *arg, const SiftWinRow *row)
{
	const ParWin *w = arg;

	w->emit(w->emit_arg, row->tag, row->res, sift_win_row_flags(row, w->ws.nfuncs));
}

static void
win_release(void *ctx, uint32 item)
{
	ParWin	   *w = ctx;

	w->ready = item + 1;
}

/* Input stays at the first unread row of the spilled partition until the preceding output is consumed. */
static void
finish_spill(ParWin *w, WinSlot *s)
{
	while (w->cur_live || next_batch(w))
	{
		for (; w->cpos < w->cur.n; w->cpos++)
		{
			const uint32 r = w->cpos;

			if (!batch_row_active(&w->cur, r))
				continue;
			if (starts_partition(w, r))
				return;
			spill_put_batch_row(w, s, r);
			w->stats.rows_in++;
		}
		w->cur_live = false;
	}
}

static void
win_fallback(void *ctx, uint32 item)
{
	float_overflow_error();
}

static const SiftParOps win_ops = {.feed_slot = win_feed,.release_slot = win_release,.fallback_item = win_fallback,.phase1 = win_phase1};

static void
win_open(ParWin *w, const SiftAggWindowSpec *spec, const SiftAggInput *in)
{
	const SiftWindowSpec *win = &spec->win;
	int			nargs = 0;

	w->ws.n_ord = win->n_ord;
	w->ws.nfuncs = win->n_funcs;
	w->ws.func = win->funcs;
	w->ws.ord = MemoryContextAlloc(w->cx, win->n_ord * sizeof(SiftParWinKey));
	w->n_part = win->n_part;
	w->part_slot = spec->part_slot;
	w->ord_slot = spec->ord_slot;
	w->arg_slot = spec->arg_slot;
	w->prev = MemoryContextAlloc(w->cx, win->n_part * sizeof(int64));
	w->prev_null = MemoryContextAlloc(w->cx, win->n_part * sizeof(uint8));
	w->spill_ord = MemoryContextAlloc(w->cx, win->n_ord * sizeof(int64));
	w->spill_arg = MemoryContextAlloc(w->cx, win->n_funcs * sizeof(int64));
	w->spill_ord_null = MemoryContextAlloc(w->cx, win->n_ord * sizeof(uint8));
	w->spill_arg_null = MemoryContextAlloc(w->cx, win->n_funcs * sizeof(uint8));
	for (uint32 i = 0; i < w->nslots; i++)
	{
		WinSlot *s = &w->slot[i];

		s->ord = MemoryContextAllocZero(w->cx, win->n_ord * sizeof(int64 *));
		s->ord_null = MemoryContextAllocZero(w->cx, win->n_ord * sizeof(uint8 *));
		s->arg = MemoryContextAllocZero(w->cx, win->n_funcs * sizeof(int64 *));
		s->arg_null = MemoryContextAllocZero(w->cx, win->n_funcs * sizeof(uint8 *));
	}
	for (int k = 0; k < win->n_ord; k++)
		w->ws.ord[k] = (SiftParWinKey) {.desc = spec->ps.ord[k].desc,.nulls_first = spec->ps.ord[k].nulls_first,.f64 = in->col[spec->ord_slot[k]].type == SVEC_F64};
	for (int f = 0; f < win->n_funcs; f++)
		nargs += spec->arg_slot[f] >= 0;
	for (int c = 0; c < in->ncols; c++)
		w->serial_row_bytes += elem_size(in->col[c].type) + 1;
	w->serial_row_bytes += sizeof(uint64) + sizeof(uint32) + sizeof(int64) * win->n_ord;
	w->max_part_bytes = Min((uint64) work_mem * 1024 / 4, MaxAllocSize / 2);
	w->row_bytes = sizeof(uint64) * 2 + 9 * (uint64) (win->n_ord + nargs) + 2 * sizeof(uint32) + 1 + (sizeof(bool) + sizeof(SiftWinVal)) * win->n_funcs;
	w->budget = (uint64) work_mem * 1024 / 2;
	w->target = (uint32) Min(ITEM_ROWS_MAX, Max(ITEM_ROWS_MIN, w->budget / (w->nslots * w->row_bytes)));
}

SiftAggParWinRun *
sift_agg_par_win_open(MemoryContext cx, const SiftAggWindowSpec *spec, const SiftAggInput *in, SiftAggSource *src, SiftWinCarry *carry, SiftAggParWinEmit emit, void *emit_arg)
{
	const int	nthreads = sift_par_pool_threads();
	MemoryContext pcx = sift_mem_allocset_create(cx, "sift agg window threads");
	ParWin	   *w = MemoryContextAllocAligned(pcx, sizeof(ParWin), _Alignof(ParWin), MCXT_ALLOC_ZERO);

	w->cx = pcx;
	w->src = src;
	w->carry = carry;
	w->emit = emit;
	w->emit_arg = emit_arg;
	w->nthreads = nthreads;
	w->nslots = 2 * nthreads;
	w->slot = MemoryContextAllocZero(pcx, sizeof(WinSlot) * w->nslots);
	w->arenas = sift_par_arenas_create(pcx, nthreads, SIFT_ARENA_ALIGN, SIFT_ARENA_ALIGN, SIFT_ARENA_ALIGN);
	win_open(w, spec, in);
	return w;
}

static bool
next_wave(ParWin *w)
{
	if (w->src_done)
		return false;
	w->ready = w->out_slot = 0;
	w->inflight_bytes = 0;
	w->has_spill = false;
	sift_par_run(&(SiftParCfg) {.mode = SIFT_PAR_RING,.nthreads = w->nthreads,.ring_slots = w->nslots}, &win_ops, w, w->arenas, NULL);
	return w->ready > 0;
}

bool
sift_agg_par_win_step(ParWin *w)
{
	while (w->out_slot < w->ready || next_wave(w))
	{
		WinSlot    *s = &w->slot[w->out_slot];

		if (w->out_row < s->n)
		{
			const uint32 o = w->out_row++;

			w->emit(w->emit_arg, s->otag[o], s->res + (size_t) o * w->ws.nfuncs, s->res_nulls + (size_t) o * w->ws.nfuncs);
			w->stats.rows_out++;
			return true;
		}
		if (s->spill != NULL)
		{
			if (!w->spill_started)
			{
				finish_spill(w, s);
				sift_par_win_spill_start(s->spill, w->max_part_bytes, spill_emit, w);
				w->spill_started = true;
			}
			if (sift_par_win_spill_step(s->spill))
			{
				w->stats.rows_out++;
				return true;
			}
			sift_par_win_spill_close(s->spill);
			s->spill = NULL;
			w->spill_started = false;
		}
		if (s->cap > 2 * w->target)
			slot_free(w, s);
		w->out_slot++;
		w->out_row = 0;
	}
	return false;
}

const SiftWinStats *
sift_agg_par_win_stats(const ParWin *w)
{
	return &w->stats;
}

int
sift_agg_par_win_threads(const ParWin *w)
{
	return w->nthreads;
}

void
sift_agg_par_win_close(ParWin *w)
{
	for (uint32 i = 0; i < w->nslots; i++)
		if (w->slot[i].spill)
			sift_par_win_spill_close(w->slot[i].spill);
	MemoryContextDelete(w->cx);
}
