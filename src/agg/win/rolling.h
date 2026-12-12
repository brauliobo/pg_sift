/*
 * agg/win/rolling.h - O(1) amortized sliding-window evaluator for bounded/custom
 * ROWS BETWEEN frames in agg/window.c.
 */
#ifndef SIFT_AGG_WIN_ROLLING_H
#define SIFT_AGG_WIN_ROLLING_H

#include <stdalign.h>
#include "utils/float.h"
#include "agg/kern/int.h"
#include "agg/win/frame.h"

typedef struct RollingState
{
	SiftWinVal *rb_val;
	uint8	   *rb_null;
	uint64	   *dq_idx;
	uint32		rb_cap;
	uint32		dq_head;
	uint32		dq_tail;
	uint64		win_lo;
	uint64		win_hi;
	uint64		count;
	SiftI128	sum_i;
	double		sum_f;
} RollingState;

static inline uint32
rolling_needed_cap(const SiftWinFuncSpec *fn)
{
	uint32		need;
	uint32		cap = 8;

	if (fn->frame_start == SIFT_WIN_FRAME_UNBOUNDED)
		need = (fn->frame_end < 0 ? (uint32) (-fn->frame_end) : 0u) + 4u;
	else
		need = (uint32) Max(Max(0, fn->frame_end) - fn->frame_start, 0) + 4u;
	while (cap < need)
		cap *= 2;
	return cap;
}

static inline uint64
rolling_bytes(const SiftWinFuncSpec *fn)
{
	const uint32 cap = rolling_needed_cap(fn);
	uint64		b = (uint64) cap * (sizeof(SiftWinVal) + 1);

	if (fn->kind == SWIN_MIN || fn->kind == SWIN_MAX)
		b += (uint64) cap * sizeof(uint64);
	return b;
}

static inline void
rolling_init(RollingState *rs, MemoryContext cxt, const SiftWinFuncSpec *fn)
{
	rs->rb_cap = rolling_needed_cap(fn);
	rs->rb_val = MemoryContextAllocAligned(cxt, (Size) rs->rb_cap * sizeof(SiftWinVal), alignof(SiftI128), MCXT_ALLOC_ZERO);
	rs->rb_null = MemoryContextAllocZero(cxt, rs->rb_cap);
	if (fn->kind == SWIN_MIN || fn->kind == SWIN_MAX)
		rs->dq_idx = MemoryContextAllocZero(cxt, (Size) rs->rb_cap * sizeof(uint64));
}

static inline void
rolling_free(RollingState *rs)
{
	if (rs->rb_val != NULL)
		pfree(rs->rb_val);
	if (rs->rb_null != NULL)
		pfree(rs->rb_null);
	if (rs->dq_idx != NULL)
		pfree(rs->dq_idx);
}

static inline void
rolling_reset(RollingState *rs)
{
	rs->dq_head = rs->dq_tail = 0;
	rs->win_lo = rs->win_hi = 0;
	rs->count = 0;
	memset(&rs->sum_i, 0, sizeof(rs->sum_i));
	rs->sum_f = 0.0;
}

static inline void
rolling_push_input(RollingState *rs, uint64 idx, SiftWinVal arg, bool null)
{
	const uint32 sl = (uint32) (idx & (rs->rb_cap - 1));

	rs->rb_val[sl] = arg;
	rs->rb_null[sl] = null ? 1 : 0;
}

static inline bool
rolling_beats(const SiftWinFuncSpec *fn, SiftWinVal prev, SiftWinVal cur)
{
	const bool	mn = fn->kind == SWIN_MIN;

	if (fn->arg_type == SVEC_F64)
	{
		const int	c = sift_f8_cmp(prev.f, cur.f);

		return mn ? c >= 0 : c <= 0;
	}
	return mn ? cur.i <= prev.i : cur.i >= prev.i;
}

static inline bool
rolling_eval(const SiftWinFuncSpec *fn, RollingState *rs, uint64 target, uint64 n_recv, SiftWinVal *out)
{
	const bool	flt = fn->arg_type == SVEC_F64;
	const uint32 mask = rs->rb_cap - 1;
	int64		s_lo = fn->frame_start == SIFT_WIN_FRAME_UNBOUNDED ? 0 : (int64) target + fn->frame_start;
	int64		s_hi = (int64) target + fn->frame_end;
	uint64		lo,
				hi;

	memset(out, 0, sizeof(*out));
	if (s_lo < 0)
		s_lo = 0;
	if (s_hi >= (int64) n_recv)
		s_hi = (int64) n_recv - 1;
	if (s_lo > s_hi)
	{
		if (fn->kind == SWIN_COUNT_STAR || fn->kind == SWIN_COUNT)
		{
			out->i = 0;
			return true;
		}
		return false;
	}
	lo = (uint64) s_lo;
	hi = (uint64) s_hi;
	if (fn->kind == SWIN_COUNT_STAR)
	{
		out->i = (int64) (hi - lo + 1);
		return true;
	}
	if (fn->kind == SWIN_FIRST_VALUE)
	{
		const uint32 sl = (uint32) (lo & mask);

		if (rs->rb_null[sl])
			return false;
		*out = rs->rb_val[sl];
		return true;
	}
	/* Bounded float SUM/AVG: left to right by the server's addition (sift_win_nan_op) gives PostgreSQL's bits */
	if (flt && (fn->kind == SWIN_SUM || fn->kind == SWIN_AVG) && fn->frame_start != SIFT_WIN_FRAME_UNBOUNDED)
	{
		double		sum = 0.0;
		uint64		cnt = 0;

		for (uint64 step = 0, span = hi - lo + 1; step < span; step++)
		{
			const uint32 sl = (uint32) ((lo + step) & mask);

			if (!rs->rb_null[sl])
			{
				sum = cnt ? sift_f8_add(sift_win_nan_op(fn), sum, rs->rb_val[sl].f) : rs->rb_val[sl].f;
				cnt++;
			}
		}
		if (cnt == 0)
			return false;
		out->f = fn->kind == SWIN_AVG ? sum / (double) cnt : sum;
		return true;
	}
	if (rs->win_hi < lo)
	{
		rolling_reset(rs);
		rs->win_lo = rs->win_hi = lo;
	}
	while (rs->win_hi <= hi)
	{
		const uint64 k = rs->win_hi++;
		const uint32 sl = (uint32) (k & mask);

		if (rs->rb_null[sl])
			continue;
		if (fn->kind == SWIN_SUM || fn->kind == SWIN_AVG)
		{
			if (flt)
				rs->sum_f = rs->count ? sift_f8_add(sift_win_nan_op(fn), rs->sum_f, rs->rb_val[sl].f) : rs->rb_val[sl].f;
			else
				rs->sum_i = ak_i128_of(ak_u128_of(rs->sum_i) + (ak_u128) (__int128) rs->rb_val[sl].i);
		}
		else if (fn->kind == SWIN_MIN || fn->kind == SWIN_MAX)
		{
			const SiftWinVal cur = rs->rb_val[sl];

			while (rs->dq_tail > rs->dq_head)
			{
				const uint64 bidx = rs->dq_idx[(rs->dq_tail - 1) & mask];

				if (rolling_beats(fn, rs->rb_val[bidx & mask], cur))
					rs->dq_tail--;
				else
					break;
			}
			rs->dq_idx[rs->dq_tail++ & mask] = k;
		}
		rs->count++;
	}
	while (rs->win_lo < lo)
	{
		const uint64 k = rs->win_lo++;
		const uint32 sl = (uint32) (k & mask);

		if (rs->rb_null[sl])
			continue;
		if (fn->kind == SWIN_SUM || fn->kind == SWIN_AVG)
			rs->sum_i = ak_i128_of(ak_u128_of(rs->sum_i) - (ak_u128) (__int128) rs->rb_val[sl].i);
		else if (fn->kind == SWIN_MIN || fn->kind == SWIN_MAX)
		{
			if (rs->dq_head < rs->dq_tail && rs->dq_idx[rs->dq_head & mask] == k)
				rs->dq_head++;
		}
		rs->count--;
	}
	if (fn->kind == SWIN_COUNT)
	{
		out->i = (int64) rs->count;
		return true;
	}
	if (rs->count == 0)
		return false;
	if (fn->kind == SWIN_SUM)
	{
		if (flt)
			out->f = rs->sum_f;
		else
			out->w = rs->sum_i;
		return true;
	}
	if (fn->kind == SWIN_AVG)
	{
		if (flt)
			out->f = rs->sum_f / (double) rs->count;
		else
			SIFT_INVARIANT(sift_win_avg_integer(rs->sum_i, rs->count, &out->num), "window: the average of integers does not fit");
		return true;
	}
	*out = rs->rb_val[rs->dq_idx[rs->dq_head & mask] & mask];
	return true;
}

#endif							/* SIFT_AGG_WIN_ROLLING_H */
