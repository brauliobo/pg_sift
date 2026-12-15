/*
 * agg/window.c - the streaming window executor of agg/window.h. A batch is compacted to its taken rows and its columns to int64 (a float8 as its bits) with a
 * validity bitmap; the partition and peer boundaries of the whole batch are two bitmaps from stream_run_ne_i64. A row is then one step: close the
 * partition or the peer group if it starts a new one, run the functions that know their value now (ranks, LAG, the ROWS frames), and put the row in the
 * ring of rows not yet emitted; a row leaves the ring when the rows it looks ahead to (LEAD) have arrived and its peer group (RANGE frames) has ended,
 * or when its partition ends, and takes its LEAD and RANGE results as it leaves.
 */
#include "postgres.h"

#include <stdalign.h>

#include "miscadmin.h"
#include "storage/buffile.h"
#include "utils/float.h"

#include "agg/kern/int.h"
#include "agg/window.h"
#include "agg/win/datebin.h"
#include "agg/win/frame.h"
#include "core/limits.h"
#include "agg/win/rolling.h"

typedef struct FuncState
{
	uint64		count;			/* rows (COUNT(*)) or non-NULL values in the frame */
	SiftI128	sum_i;
	double		sum_f;
	SiftWinVal	mm;
	bool		has_first;
	bool		first_null;
	SiftWinVal	first;
	int64		rank;
	int64		dense;
	SiftWinVal *hist;			/* LAG: the arguments of the last offset rows, row r at r % offset */
	uint8	   *hist_null;
	RollingState roll;			/* bounded/custom ROWS BETWEEN sliding window */
} FuncState;

struct SiftWindowExec
{
	SiftWindowSpec spec;
	MemoryContext cxt;
	uint64		max_bytes;
	uint64		fixed_bytes;	/* the column buffers and the LAG histories: what the ring shares max_bytes with */
	SiftWinNext next;
	SiftWinSkip skip;
	void	   *src;
	SiftWinEmit emit;
	void	   *emit_arg;

	bool		has_cur;
	int64		*cur_part;
	int64		*cur_ord;
	bool	   *cur_pnull;
	bool	   *cur_onull;
	uint64		n_recv;			/* rows of the partition taken so far = the index of the next one */
	uint64		pend_first;		/* the index of the first row in the ring */
	uint64		group_first;	/* the index of the first row of the open peer group */
	BufFile    *spill;			/* the rows of the open peer group that left the ring, in order: they are the rows before pend_first */
	uint64		n_spilled;
	bool		spill_rewound;
	SiftWinVal	*range_val;
	bool	   *range_nulls;
	bool		skipping;
	uint32		max_lead;
	bool		has_range;
	bool		has_rows_frame;
	bool		part_finalized;
	char	   *ring;
	SiftWinRow *replay;
	Size		row_size;
	uint32		cap;
	FuncState	*fs;
	SiftWinRow *distinct_row;	/* the row DISTINCT ON emits; SWIN_MODE_DISTINCT_LAST: the last row of the partition so far */
	SiftWinFrameBuf *fb;		/* partition buffer for general frames / whole-partition / navigation funcs */
	SiftWinRow *frame_row;
	bool		frame_draining;
	bool		has_cand;
	uint64		yield_at;
	uint64		seen;			/* rows that reached the offset and limit gate */
	bool		done;
	SiftWinStats st;

	/* the batch in the form the loop wants: part keys, order keys, then arguments, SIFT_VEC_LEN int64 each */
	int64	   *col;
	uint64	   *colv;
	uint16	   *sel;
	uint64		pchg[SIFT_VEC_WORDS];
	uint64		ochg[SIFT_VEC_WORDS];
	uint64		tmp[SIFT_VEC_WORDS];
	uint16		cn;
	SiftWinBatch batch;
	uint16		pos;
	bool		eof;
};

#define COL(w, c)	((w)->col + (size_t) (c) * SIFT_VEC_LEN)
#define COLV(w, c)	((w)->colv + (size_t) (c) * SIFT_VEC_WORDS)
#define PCOL(k)		(k)
#define OCOL(w, k)	((w)->spec.n_part + (k))
#define ACOL(w, f)	((w)->spec.n_part + (w)->spec.n_ord + (f))
#define BIT(m, i)	(((m)[(i) >> 6] >> ((i) & 63)) & 1)

static bool
is_range_func(const SiftWinFuncSpec *f)
{
	return f->kind >= SWIN_COUNT_STAR && f->range_frame;
}

static void *
alloc_i128(MemoryContext cxt, Size size)
{
	return MemoryContextAllocAligned(cxt, size, alignof(SiftI128), MCXT_ALLOC_ZERO);
}

/* the bytes a window holds whatever its input: the columns of a batch, the selection, the history of each LAG and the first ring */
static uint64
fixed_bytes(const SiftWindowSpec *spec)
{
	const int	ncols = spec->n_part + spec->n_ord + spec->n_funcs;
	uint64		b = (uint64) ncols * (SIFT_VEC_LEN * sizeof(int64) + SIFT_VEC_WORDS * sizeof(uint64)) + (SIFT_VEC_LEN + SIFT_SEL_SLACK) * sizeof(uint16);

	for (int f = 0; f < spec->n_funcs; f++)
	{
		if (spec->funcs[f].kind == SWIN_LAG)
			b += (uint64) spec->funcs[f].offset * (sizeof(SiftWinVal) + 1);
		if (spec->funcs[f].rows_frame)
			b += rolling_bytes(&spec->funcs[f]);
	}
	return b;
}

SiftWindowExec *
sift_window_create(MemoryContext cxt, const SiftWindowSpec *spec, uint64 max_bytes, SiftWinNext next, SiftWinSkip skip, void *src, SiftWinEmit emit,
				   void *emit_arg)
{
	SiftWindowExec *w = alloc_i128(cxt, sizeof(SiftWindowExec));
	const int	ncols = spec->n_part + spec->n_ord + spec->n_funcs;

	w->spec = *spec;
	w->cur_part = MemoryContextAlloc(cxt, spec->n_part * sizeof(int64));
	w->cur_ord = MemoryContextAllocZero(cxt, spec->n_ord * sizeof(int64));
	w->cur_pnull = MemoryContextAlloc(cxt, spec->n_part * sizeof(bool));
	w->cur_onull = MemoryContextAllocZero(cxt, spec->n_ord * sizeof(bool));
	w->range_val = alloc_i128(cxt, spec->n_funcs * sizeof(SiftWinVal));
	w->range_nulls = MemoryContextAlloc(cxt, spec->n_funcs * sizeof(bool));
	w->fs = alloc_i128(cxt, spec->n_funcs * sizeof(FuncState));
	w->batch.part = MemoryContextAlloc(cxt, spec->n_part * sizeof(SiftVec *));
	w->batch.ord = MemoryContextAlloc(cxt, spec->n_ord * sizeof(SiftVec *));
	w->batch.arg = MemoryContextAllocZero(cxt, spec->n_funcs * sizeof(SiftVec *));
	w->batch.arg2 = MemoryContextAllocZero(cxt, spec->n_funcs * sizeof(SiftVec *));
	w->fixed_bytes = fixed_bytes(spec);
	w->done = spec->limit == 0;
	w->cxt = cxt;
	w->next = next;
	w->skip = skip;
	w->src = src;
	w->emit = emit;
	w->emit_arg = emit_arg;
	w->col = MemoryContextAllocAligned(cxt, (Size) ncols * SIFT_VEC_LEN * sizeof(int64) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, MCXT_ALLOC_ZERO);
	w->colv = MemoryContextAllocAligned(cxt, (Size) ncols * SIFT_VEC_WORDS * sizeof(uint64) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, MCXT_ALLOC_ZERO);
	w->sel = MemoryContextAllocAligned(cxt, (SIFT_VEC_LEN + SIFT_SEL_SLACK) * sizeof(uint16), SIFT_VEC_ALIGN, MCXT_ALLOC_ZERO);
	w->row_size = sift_win_row_size(spec->n_funcs);
	if (sift_win_needs_frame_buf(spec))
	{
		if (spec->topk.active)
			ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("a top-K of each partition cannot go with a general frame or ranking value function"),
							errhint("Run the window function in PostgreSQL.")));
		w->max_bytes = Max(max_bytes, w->fixed_bytes + (uint64) 128 * w->row_size);
		w->fb = sift_win_frame_create(cxt, spec, w->max_bytes);
		w->frame_row = alloc_i128(cxt, w->row_size);
		return w;
	}
	for (int f = 0; f < spec->n_funcs; f++)
	{
		const SiftWinFuncSpec *fn = &spec->funcs[f];

		const uint32 max_off = (uint32) sift_limit(win_offset, SIFT_WIN_MAX_OFFSET);

		if (fn->kind == SWIN_LEAD)
			w->max_lead = Max(w->max_lead, fn->offset);
		if (fn->rows_frame)
		{
			w->has_rows_frame = true;
			if (fn->frame_end > 0)
				w->max_lead = Max(w->max_lead, (uint32) fn->frame_end);
			rolling_init(&w->fs[f].roll, cxt, fn);
		}
		w->has_range |= is_range_func(fn);
		if ((fn->kind == SWIN_LAG || fn->kind == SWIN_LEAD) && fn->offset > max_off)
			ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("window offset %u is above the limit %d", fn->offset, (int) max_off),
							errhint("Use an offset of at most %d.", (int) max_off)));
		if (fn->kind == SWIN_LAG && fn->offset > 0)
		{
			w->fs[f].hist = alloc_i128(cxt, (Size) fn->offset * sizeof(SiftWinVal));
			w->fs[f].hist_null = MemoryContextAllocZero(cxt, fn->offset);
		}
	}
	if (spec->topk.active && spec->mode != SWIN_MODE_WINDOW)
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("a top-K of each partition is of a window, not of DISTINCT ON"),
						errhint("Run the DISTINCT ON without a top-K.")));
	if (spec->topk.active && (w->max_lead > 0 || w->has_range))
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("a top-K of each partition cannot go with a LEAD or a RANGE frame"),
						errhint("Use ROWS frames and no LEAD, or take the rows after the window.")));
	w->cap = 64;
	while (w->cap < w->max_lead + 2)
		w->cap *= 2;
	w->max_bytes = Max(max_bytes, w->fixed_bytes + (uint64) w->cap * w->row_size);
	w->ring = alloc_i128(cxt, (Size) w->cap * w->row_size);
	if (spec->mode != SWIN_MODE_WINDOW)
		w->distinct_row = alloc_i128(cxt, w->row_size);
	return w;
}

void
sift_window_free(SiftWindowExec *w)
{
	for (int f = 0; f < w->spec.n_funcs; f++)
	{
		if (w->fs[f].hist)
			pfree(w->fs[f].hist);
		if (w->fs[f].hist_null)
			pfree(w->fs[f].hist_null);
		rolling_free(&w->fs[f].roll);
	}
	if (w->fb)
		sift_win_frame_free(w->fb);
	if (w->frame_row)
		pfree(w->frame_row);
	if (w->spill)
		BufFileClose(w->spill);
	if (w->replay)
		pfree(w->replay);
	if (w->distinct_row)
		pfree(w->distinct_row);
	if (w->ring)
		pfree(w->ring);
	pfree(w->cur_part);
	pfree(w->cur_ord);
	pfree(w->cur_pnull);
	pfree(w->cur_onull);
	pfree(w->range_val);
	pfree(w->range_nulls);
	pfree(w->fs);
	pfree(w->batch.part);
	pfree(w->batch.ord);
	pfree(w->batch.arg);
	pfree(w->batch.arg2);
	pfree(w->col);
	pfree(w->colv);
	pfree(w->sel);
	pfree(w);
}

const SiftWinStats *
sift_window_stats(const SiftWindowExec *w)
{
	return &w->st;
}

/* ---- output ---- */

static void
emit_row(SiftWindowExec *w, const SiftWinRow *row)
{
	if (w->seen++ < w->spec.offset)
		return;
	w->emit(w->emit_arg, row);
	w->st.rows_out++;
	if (w->spec.limit != SIFT_WIN_NO_LIMIT && w->seen - w->spec.offset >= w->spec.limit)
		w->done = true;
}

static SiftWinRow *
slot_of(SiftWindowExec *w, uint64 idx)
{
	return (SiftWinRow *) (w->ring + (idx & (w->cap - 1)) * w->row_size);
}

static void
set_res(const SiftWindowExec *w, SiftWinRow *r, int f, SiftWinVal v, bool null)
{
	r->res[f] = v;
	sift_win_row_flags(r, w->spec.n_funcs)[f] = null;
}

static void
default_of(const SiftWindowExec *w, const SiftWinFuncSpec *fn, SiftWinRow *r, int f)
{
	SiftWinVal	z;

	memset(&z, 0, sizeof(z));
	set_res(w, r, f, fn->has_default ? fn->default_val : z, !fn->has_default);
}

/* The result cell of a LEAD holds its argument until the row is emitted. Its target is still pending. */
static void
resolve_lead(SiftWindowExec *w, SiftWinRow *r, uint64 idx)
{
	for (int f = 0; f < w->spec.n_funcs; f++)
	{
		const SiftWinFuncSpec *fn = &w->spec.funcs[f];
		const uint64 target = idx + fn->offset;

		if (fn->kind != SWIN_LEAD)
			continue;
		if (target < w->n_recv)
			set_res(w, r, f, slot_of(w, target)->res[f], sift_win_row_flags(slot_of(w, target), w->spec.n_funcs)[f]);
		else
			default_of(w, fn, r, f);
	}
}

/* the rows of the open peer group that no LEAD waits for leave the ring for the file, with their LEAD values: the last max_lead rows stay, and the rows before pend_first are the file's */
static void
spill_ring(SiftWindowExec *w)
{
	const uint64 upto = w->n_recv - w->max_lead;

	if (!w->spill)
	{
		MemoryContext old = MemoryContextSwitchTo(w->cxt);

		w->spill = BufFileCreateTemp(false);
		MemoryContextSwitchTo(old);
		if (!w->replay)
			w->replay = alloc_i128(w->cxt, w->row_size);
	}
	for (uint64 i = w->pend_first; i < upto; i++)
	{
		SiftWinRow *r = slot_of(w, i);

		resolve_lead(w, r, i);
		BufFileWrite(w->spill, r, w->row_size);
		if ((i & 1023) == 0)
			CHECK_FOR_INTERRUPTS();
	}
	w->n_spilled += upto - w->pend_first;
	w->pend_first = upto;
}

static void
grow_ring(SiftWindowExec *w)
{
	const uint64 ncap = (uint64) w->cap * 2;
	char	   *nr;

	if (w->fixed_bytes + ncap * w->row_size > w->max_bytes || ncap * w->row_size > MaxAllocSize)
	{
		spill_ring(w);
		return;
	}
	nr = alloc_i128(w->cxt, (Size) ncap * w->row_size);
	for (uint64 i = w->pend_first; i < w->n_recv; i++)
		memcpy(nr + (i & (ncap - 1)) * w->row_size, slot_of(w, i), w->row_size);
	pfree(w->ring);
	w->ring = nr;
	w->cap = ncap;
}

bool
sift_win_avg_integer(SiftI128 sum, uint64 count, SiftWinNum *out)
{
	SiftNumAvg	a;
	unsigned __int128 coef;

	if (!sift_numavg_exact(sum, count, 0, &a) || a.mag >> 95 != 0)
		return false;
	coef = a.neg ? -a.mag : a.mag;
	*out = (SiftWinNum) {.coef_lo = (uint64) coef,.coef_hi = (int32) (coef >> 64),.scale = a.scale};
	return true;
}

/* the value of a function over its frame so far; false when it is NULL */
static bool
snapshot(const SiftWindowExec *w, int f, SiftWinVal *v)
{
	const SiftWinFuncSpec *fn = &w->spec.funcs[f];
	const FuncState *s = &w->fs[f];
	const bool	flt = fn->arg_type == SVEC_F64;

	memset(v, 0, sizeof(*v));
	switch (fn->kind)
	{
		case SWIN_COUNT_STAR:
		case SWIN_COUNT:
			v->i = (int64) s->count;
			return true;
		case SWIN_SUM:
			if (!s->count)
				return false;
			if (flt)
				v->f = s->sum_f;
			else
				v->w = s->sum_i;
			return true;
		case SWIN_AVG:
			if (!s->count)
				return false;
			if (flt)
				v->f = s->sum_f / (double) s->count;
			else
				SIFT_INVARIANT(sift_win_avg_integer(s->sum_i, s->count, &v->num), "window: the average of integers does not fit");
			return true;
		default:
			if (!s->count)
				return false;
			*v = s->mm;
			return true;
	}
}

static void
accumulate(SiftWindowExec *w, int f, SiftWinVal arg, bool null)
{
	const SiftWinFuncSpec *fn = &w->spec.funcs[f];
	FuncState  *s = &w->fs[f];
	const bool	flt = fn->arg_type == SVEC_F64;

	if (fn->kind == SWIN_COUNT_STAR)
	{
		s->count++;
		return;
	}
	if (null)
		return;
	if (fn->kind == SWIN_SUM || fn->kind == SWIN_AVG)
	{
		if (flt)
			s->sum_f = s->count ? sift_f8_add(sift_win_nan_op(fn), s->sum_f, arg.f) : arg.f;
		else
			s->sum_i = ak_i128_of(ak_u128_of(s->sum_i) + (ak_u128) (__int128) arg.i);
	}
	else if (fn->kind == SWIN_MIN || fn->kind == SWIN_MAX)
	{
		const bool	mn = fn->kind == SWIN_MIN;

		if (!s->count)
			s->mm = arg;
		else if (flt)
		{
			const int	c = sift_f8_cmp(s->mm.f, arg.f);

			if (mn ? !(c < 0) : !(c > 0))
				s->mm = arg;
		}
		else if (mn ? arg.i < s->mm.i : arg.i > s->mm.i)
			s->mm = arg;
	}
	s->count++;
}

static bool
wants_row(const SiftWindowExec *w)
{
	return !w->done && w->st.rows_out < w->yield_at;
}

static void
replay_spill(SiftWindowExec *w)
{
	SiftWinRow *r = w->replay;

	while (w->n_spilled && wants_row(w))
	{
		CHECK_FOR_INTERRUPTS();
		BufFileReadExact(w->spill, r, w->row_size);
		for (int f = 0; f < w->spec.n_funcs; f++)
			if (is_range_func(&w->spec.funcs[f]))
				set_res(w, r, f, w->range_val[f], w->range_nulls[f]);
		w->n_spilled--;
		emit_row(w, r);
	}
	if (w->n_spilled == 0)
	{
		BufFileClose(w->spill);
		w->spill = NULL;
		w->spill_rewound = false;
	}
}

static void
finish_peer(SiftWindowExec *w)
{
	if (w->group_first == w->n_recv)
		return;
	for (int f = 0; f < w->spec.n_funcs; f++)
		if (is_range_func(&w->spec.funcs[f]))
		{
			const bool	null = !snapshot(w, f, &w->range_val[f]);

			w->range_nulls[f] = null;
			for (uint64 i = Max(w->group_first, w->pend_first); i < w->n_recv; i++)
				set_res(w, slot_of(w, i), f, w->range_val[f], null);
		}
	w->group_first = w->n_recv;
	if (w->spill)
	{
		SIFT_INVARIANT(BufFileSeek(w->spill, 0, 0, SEEK_SET) == 0, "window: could not rewind the spill of a peer group");
		w->spill_rewound = true;
		replay_spill(w);
	}
}

/* LEAD gets its value from the row ahead, or its default at the end of the partition. */
static void
drain(SiftWindowExec *w, bool closing)
{
	uint64		upto = w->n_recv;

	if (w->fb != NULL)
	{
		if (!closing)
			return;
		sift_win_frame_finish(w->fb);
		while (wants_row(w) && sift_win_frame_next(w->fb, w->frame_row))
		{
			emit_row(w, w->frame_row);
			if ((w->pend_first++ & 1023) == 0)
				CHECK_FOR_INTERRUPTS();
		}
		return;
	}
	if (!closing)
	{
		upto = w->n_recv > w->max_lead ? w->n_recv - w->max_lead : 0;
		if (w->has_range)
			upto = Min(upto, w->group_first);
	}
	for (; w->pend_first < upto && wants_row(w); w->pend_first++)
	{
		SiftWinRow *r = slot_of(w, w->pend_first);

		resolve_lead(w, r, w->pend_first);
		emit_row(w, r);
		if ((w->pend_first & 1023) == 0)
			CHECK_FOR_INTERRUPTS();
	}
}

static void
close_partition(SiftWindowExec *w)
{
	if (!w->has_cur)
		return;
	if (w->spec.mode == SWIN_MODE_DISTINCT_LAST && w->has_cand)
	{
		w->has_cand = false;
		emit_row(w, w->distinct_row);
	}
	if (w->spec.mode == SWIN_MODE_WINDOW)
	{
		if (w->fb != NULL)
		{
			w->frame_draining = true;
			drain(w, true);
			if (sift_win_frame_draining(w->fb))
				return;
			sift_win_frame_reset(w->fb);
			w->frame_draining = false;
			w->has_cur = false;
			w->n_recv = w->pend_first = w->group_first = 0;
			return;
		}
		if (!w->part_finalized)
		{
			if (w->has_rows_frame)
				for (int f = 0; f < w->spec.n_funcs; f++)
				{
					const SiftWinFuncSpec *fn = &w->spec.funcs[f];

					if (fn->rows_frame && fn->frame_end > 0)
					{
						const uint64 from = w->n_recv > (uint64) fn->frame_end ? w->n_recv - (uint64) fn->frame_end : 0;

						for (uint64 t = from; t < w->n_recv; t++)
						{
							SiftWinVal	v;
							const bool	ok = rolling_eval(fn, &w->fs[f].roll, t, w->n_recv, &v);

							set_res(w, slot_of(w, t), f, v, !ok);
						}
					}
				}
			if (w->has_range)
				finish_peer(w);
			w->part_finalized = true;
		}
		drain(w, true);
		if (w->pend_first < w->n_recv)
			return;
	}
	w->has_cur = false;
	w->part_finalized = false;
	w->n_recv = w->pend_first = w->group_first = 0;
}

/* ---- the batch ---- */

static void
norm_col(SiftWindowExec *w, int c, const SiftVec *v)
{
	int64	   *d = COL(w, c);
	uint64	   *dv = COLV(w, c);

	memset(dv, 0, SIFT_VEC_WORDS * sizeof(uint64));
	for (uint16 j = 0; j < w->cn; j++)
	{
		const uint32 r = w->batch.mask ? w->sel[j] : j;
		const bool	valid = v->all_valid || BIT(v->valid, r);
		int64		x = 0;

		if (valid)
		{
			if (v->type == SVEC_I32)
				x = ((const int32 *) v->data)[r];
			else
				memcpy(&x, (const int64 *) v->data + r, 8);
		}
		d[j] = x;
		dv[j >> 6] |= (uint64) valid << (j & 63);
	}
}

static SiftWinVal
val_at(const SiftWindowExec *w, int f, uint16 i, bool *null)
{
	const SiftWinFuncSpec *fn = &w->spec.funcs[f];
	SiftWinVal	v;

	memset(&v, 0, sizeof(v));
	*null = !BIT(COLV(w, ACOL(w, f)), i);
	if (!*null)
	{
		if (fn->arg_type == SVEC_F64)
			memcpy(&v.f, COL(w, ACOL(w, f)) + i, 8);
		else
			v.i = COL(w, ACOL(w, f))[i];
	}
	return v;
}

static bool
key_differs(const SiftWindowExec *w, int c0, int n, uint16 i, const int64 *cur, const bool *cur_nulls)
{
	for (int k = 0; k < n; k++)
	{
		const bool	isnull = !BIT(COLV(w, c0 + k), i);

		if (isnull != cur_nulls[k] || (!isnull && COL(w, c0 + k)[i] != cur[k]))
			return true;
	}
	return false;
}

static uint16
next_set(const uint64 *m, uint16 from, uint16 n)
{
	for (uint16 w = from >> 6; w < AK_NW(n); w++)
	{
		const uint64 x = m[w] & (w == (from >> 6) ? ~UINT64CONST(0) << (from & 63) : ~UINT64CONST(0));

		if (x)
			return Min(n, (uint16) (w * 64 + __builtin_ctzll(x)));
	}
	return n;
}

static void
skip_partition(SiftWindowExec *w)
{
	w->skipping = true;
	w->st.skips++;
	if (w->skip)
		w->skip(w->src, w->cur_part, w->cur_pnull);
}

static void
fill_row(const SiftWindowExec *w, uint16 i, SiftWinRow *row)
{
	row->tag = w->batch.tag ? w->batch.tag[w->batch.mask ? w->sel[i] : i] : 0;
	row->part_idx = w->n_recv;
	memset(sift_win_row_flags(row, w->spec.n_funcs), 0, 2 * w->spec.n_funcs * sizeof(bool));
}

/* the rank-like value the top-K of a partition tests for the row that is about to be taken */
static int64
topk_value(const SiftWindowExec *w, bool peer_start)
{
	const FuncState *s = &w->fs[w->spec.topk.func];

	switch (w->spec.funcs[w->spec.topk.func].kind)
	{
		case SWIN_ROW_NUMBER:
			return (int64) w->n_recv + 1;
		case SWIN_RANK:
			return peer_start ? (int64) w->n_recv + 1 : s->rank;
		default:
			return peer_start ? s->dense + 1 : s->dense;
	}
}

/* runs the functions on the row i of the batch and puts it in the ring */
static void
take_row(SiftWindowExec *w, uint16 i, bool peer_start)
{
	SiftWinRow *r;

	if (w->fb != NULL)
	{
		const uint32 orig_r = w->batch.mask ? w->sel[i] : i;
		const uint64 tag = w->batch.tag ? w->batch.tag[orig_r] : 0;

		sift_win_frame_push(w->fb, &w->batch, orig_r, tag, peer_start);
		w->n_recv++;
		w->st.max_pending = Max(w->st.max_pending, w->n_recv);
		return;
	}
	if (w->n_recv - w->pend_first >= w->cap)
		grow_ring(w);
	r = slot_of(w, w->n_recv);
	memset(r, 0, w->row_size);
	fill_row(w, i, r);
	for (int f = 0; f < w->spec.n_funcs; f++)
	{
		const SiftWinFuncSpec *fn = &w->spec.funcs[f];
		FuncState  *s = &w->fs[f];
		bool		null = true;
		const SiftWinVal arg = w->batch.arg[f] ? val_at(w, f, i, &null) : (SiftWinVal) {0};
		SiftWinVal	v;

		if (fn->rows_frame)
		{
			const uint32 lead = Max(fn->frame_end, 0);

			rolling_push_input(&s->roll, w->n_recv, arg, null);
			if (w->n_recv >= lead)
			{
				const uint64 target = w->n_recv - lead;
				const bool ok = rolling_eval(fn, &s->roll, target, w->n_recv + 1, &v);

				set_res(w, slot_of(w, target), f, v, !ok);
			}
			continue;
		}
		memset(&v, 0, sizeof(v));
		switch (fn->kind)
		{
			case SWIN_ROW_NUMBER:
				v.i = (int64) w->n_recv + 1;
				set_res(w, r, f, v, false);
				break;
			case SWIN_RANK:
				if (peer_start)
					s->rank = (int64) w->n_recv + 1;
				v.i = s->rank;
				set_res(w, r, f, v, false);
				break;
			case SWIN_DENSE_RANK:
				s->dense += peer_start;
				v.i = s->dense;
				set_res(w, r, f, v, false);
				break;
			case SWIN_LAG:
				if (fn->offset == 0)
					set_res(w, r, f, arg, null);
				else
				{
					const uint32 at = (uint32) (w->n_recv % fn->offset);

					if (w->n_recv >= fn->offset)
						set_res(w, r, f, s->hist[at], s->hist_null[at]);
					else
						default_of(w, fn, r, f);
					s->hist[at] = arg;
					s->hist_null[at] = null;
				}
				break;
			case SWIN_LEAD:
				set_res(w, r, f, arg, null);
				break;
			case SWIN_FIRST_VALUE:
				if (!w->n_recv)
				{
					s->first = arg;
					s->first_null = null;
				}
				set_res(w, r, f, s->first, s->first_null);
				break;
			default:
				accumulate(w, f, arg, null);
				if (!fn->range_frame)
				{
					const bool ok = snapshot(w, f, &v);

					set_res(w, r, f, v, !ok);
				}

		}
	}
	w->n_recv++;
	w->st.max_pending = Max(w->st.max_pending, w->n_recv - w->pend_first);
}

static void
reset_partition(SiftWindowExec *w, uint16 i)
{
	for (int k = 0; k < w->spec.n_part; k++)
		w->cur_part[k] = COL(w, PCOL(k))[i];

	for (int k = 0; k < w->spec.n_part; k++)
		w->cur_pnull[k] = !BIT(COLV(w, PCOL(k)), i);
	w->has_cur = true;
	w->part_finalized = false;
	w->skipping = false;
	for (int f = 0; f < w->spec.n_funcs; f++)
	{
		FuncState  *s = &w->fs[f];

		s->count = 0;
		memset(&s->sum_i, 0, sizeof(s->sum_i));
		s->sum_f = 0;
		memset(&s->mm, 0, sizeof(s->mm));
		s->rank = 0;
		s->dense = 0;
		if (w->spec.funcs[f].rows_frame)
			rolling_reset(&s->roll);
	}
}

static bool
row_step(SiftWindowExec *w, uint16 i, bool pstart, bool ostart)
{
	const bool	peer_start = pstart || ostart;

	if (pstart)
	{
		close_partition(w);
		if (!wants_row(w))
			return false;
		reset_partition(w, i);
	}
	else if (ostart && w->has_range)
	{
		finish_peer(w);
		drain(w, false);
		if (!wants_row(w))
			return false;
	}
	if (peer_start)
	{

		for (int k = 0; k < w->spec.n_ord; k++)
		{
			w->cur_ord[k] = COL(w, OCOL(w, k))[i];
			w->cur_onull[k] = !BIT(COLV(w, OCOL(w, k)), i);
		}
	}
	w->st.rows_looked++;
	if (w->spec.mode != SWIN_MODE_WINDOW)
	{
		fill_row(w, i, w->distinct_row);
		memset(sift_win_row_flags(w->distinct_row, w->spec.n_funcs), true, w->spec.n_funcs * sizeof(bool));
		if (w->spec.mode == SWIN_MODE_DISTINCT_FIRST)
		{
			emit_row(w, w->distinct_row);
			skip_partition(w);
		}
		else
		{
			w->has_cand = true;
			w->n_recv++;
		}
	}
	else if (w->spec.topk.active && topk_value(w, peer_start) > w->spec.topk.k)
		skip_partition(w);
	else
	{
		take_row(w, i, peer_start);
		if (w->spec.topk.active && w->spec.funcs[w->spec.topk.func].kind == SWIN_ROW_NUMBER && (int64) w->n_recv >= w->spec.topk.k)
			skip_partition(w);
	}
	return true;
}

static void
prepare_batch(SiftWindowExec *w)
{
	const SiftWinBatch *b = &w->batch;
	const int	nk = w->spec.n_part,
				no = w->spec.n_ord;

	w->cn = b->mask ? sift_aggk->mask_to_sel16(w->sel, b->mask, b->n) : b->n;
	w->st.rows_in += w->cn;
	if (!w->cn)
		return;
	for (int k = 0; k < nk; k++)
		norm_col(w, PCOL(k), b->part[k]);
	for (int k = 0; k < no; k++)
		norm_col(w, OCOL(w, k), b->ord[k]);
	for (int f = 0; w->fb == NULL && f < w->spec.n_funcs; f++)
		if (b->arg[f])
			norm_col(w, ACOL(w, f), b->arg[f]);
	memset(w->pchg, 0, sizeof(w->pchg));
	memset(w->ochg, 0, sizeof(w->ochg));
	for (int k = 0; k < nk + no; k++)
	{
		uint64	   *dst = k < nk ? w->pchg : w->ochg;

		sift_aggk->stream_run_ne_i64(w->tmp, COL(w, k), COLV(w, k), w->cn);
		for (int x = 0; x < AK_NW(w->cn); x++)
			dst[x] |= w->tmp[x];
	}
}

static void
consume_row(SiftWindowExec *w)
{
	const uint16 i = w->pos;
	const int	nk = w->spec.n_part;
	const bool	pstart = i == 0 ? (!w->has_cur || key_differs(w, 0, nk, 0, w->cur_part, w->cur_pnull)) : BIT(w->pchg, i);
	const bool	ostart = i == 0 ? key_differs(w, nk, w->spec.n_ord, 0, w->cur_ord, w->cur_onull) : (bool) BIT(w->ochg, i);

	if (w->skipping && !pstart)
		w->pos = next_set(w->pchg, i + 1, w->cn);
	else if (row_step(w, i, pstart, ostart))
		w->pos++;
}

bool
sift_window_step(SiftWindowExec *w)
{
	w->yield_at = w->st.rows_out + 1;
	while (wants_row(w))
	{
		if (w->frame_draining)
		{
			drain(w, true);
			if (!sift_win_frame_draining(w->fb))
			{
				sift_win_frame_reset(w->fb);
				w->frame_draining = false;
				w->has_cur = false;
				w->n_recv = w->pend_first = w->group_first = 0;
			}
			if (!wants_row(w))
				break;
		}
		if (w->spill_rewound)
			replay_spill(w);
		if (w->spec.mode == SWIN_MODE_WINDOW)
			drain(w, false);
		if (!wants_row(w))
			break;
		if (w->pos < w->cn)
			consume_row(w);
		else if (w->eof)
		{
			close_partition(w);
			break;
		}
		else
		{
			CHECK_FOR_INTERRUPTS();
			w->batch.n = 0;
			w->pos = 0;
			w->eof = !w->next(w->src, &w->batch);
			prepare_batch(w);
		}
	}
	if (w->fb != NULL)
		sift_win_frame_dict_stats(w->fb, &w->st.dict_hits, &w->st.dict_entries);
	return w->st.rows_out == w->yield_at;
}

void
sift_window_run(SiftWindowExec *w)
{
	while (sift_window_step(w))
		;
}
