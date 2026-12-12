/*
 * agg/win/frame.c - partition-buffered window evaluation (agg/win/frame.h).
 */
/* check-memory: allow-allocs partition rows up to max_bytes, spilling to BufFile above budget */
#include "postgres.h"

#include <math.h>
#include <stdalign.h>

#include "catalog/pg_type_d.h"
#include "miscadmin.h"
#include "storage/buffile.h"
#include "utils/builtins.h"
#include "utils/datum.h"
#include "utils/float.h"
#include "utils/lsyscache.h"
#include "utils/memutils.h"

#include "agg/batch.h"
#include "agg/datum.h"
#include "agg/kern/int.h"
#include "agg/scalar.h"
#include "agg/win/frame.h"
#include "core/f8pl.h"
#include "core/memtrack.h"

typedef struct FrameCell
{
	SiftWinVal arg;
	int64		nth;
	bool		null, nan, nth_null;
} FrameCell;

typedef struct FrameRow
{
	uint64		tag, peer_grp;
	FrameCell	cell[FLEXIBLE_ARRAY_MEMBER];
} FrameRow;

typedef struct FrameFunc
{
	int16		typlen;
	bool		typbyval, is_varlena, ntile_null, full_null;
	int64		ntile_n;
	uint64		ntile_start;
	SiftWinVal full_val;
} FrameFunc;

typedef struct PeerSpan
{
	uint64		start;
	uint64		end;
} PeerSpan;

typedef struct VarLoc
{
	int64		off;
	uint32		len;
} VarLoc;

struct SiftWinFrameBuf
{
	SiftWindowSpec spec;
	MemoryContext cxt;
	MemoryContext part_cx;
	MemoryContext emit_cx;
	uint64		max_bytes;

	FrameFunc  *func;
	Size		row_size;
	char	   *rows;
	FrameRow   *cur, *scratch;
	uint64		nrows;
	uint64		cap;
	PeerSpan   *peers;
	uint64		npeers;
	uint64		peer_cap;

	BufFile    *row_spill;
	BufFile    *var_spill;
	int64		var_off;
	uint64		mem_bytes;
	bool		spilled;

	bool		finished;
	uint64		emit_pos;
};

bool
sift_win_needs_frame_buf(const SiftWindowSpec *spec)
{
	if (spec->mode != SWIN_MODE_WINDOW)
		return false;
	if (spec->has_frame)
		return true;
	for (int f = 0; f < spec->n_funcs; f++)
	{
		const SiftWinFuncSpec *fn = &spec->funcs[f];

		if (fn->kind == SWIN_LAST_VALUE || fn->kind == SWIN_NTH_VALUE ||
			fn->kind == SWIN_NTILE || fn->kind == SWIN_PERCENT_RANK || fn->kind == SWIN_CUME_DIST)
			return true;
		if (fn->kind != SWIN_ROW_NUMBER && fn->kind != SWIN_RANK && fn->kind != SWIN_DENSE_RANK &&
			fn->kind != SWIN_COUNT_STAR &&
			fn->arg_type != SVEC_I32 && fn->arg_type != SVEC_I64 && fn->arg_type != SVEC_F64)
			return true;
	}
	return false;
}

SiftWinFrameBuf *
sift_win_frame_create(MemoryContext cxt, const SiftWindowSpec *spec, uint64 max_bytes)
{
	SiftWinFrameBuf *fb = MemoryContextAllocAligned(cxt, sizeof(SiftWinFrameBuf), alignof(SiftWinFrameBuf), MCXT_ALLOC_ZERO);

	fb->spec = *spec;
	fb->cxt = cxt;
	fb->part_cx = sift_mem_allocset_create(cxt, "sift window frame");
	fb->emit_cx = AllocSetContextCreate(cxt, "sift window frame emit", ALLOCSET_SMALL_SIZES);
	fb->row_size = offsetof(FrameRow, cell) + spec->n_funcs * sizeof(FrameCell);
	fb->max_bytes = Max(max_bytes, (uint64) 64 * fb->row_size);
	fb->func = MemoryContextAllocAligned(cxt, spec->n_funcs * sizeof(FrameFunc), _Alignof(FrameFunc), MCXT_ALLOC_ZERO);
	fb->cur = MemoryContextAllocAligned(cxt, fb->row_size, _Alignof(FrameRow), 0);
	fb->scratch = MemoryContextAllocAligned(cxt, fb->row_size, _Alignof(FrameRow), 0);
	for (int f = 0; f < spec->n_funcs; f++)
	{
		const SiftWinFuncSpec *fn = &spec->funcs[f];

		if (fn->arg_type == SVEC_DATUM && OidIsValid(fn->arg_typid))
			get_typlenbyval(fn->arg_typid, &fb->func[f].typlen, &fb->func[f].typbyval);
		fb->func[f].is_varlena = fn->arg_type == SVEC_STRVIEW || (fn->arg_type == SVEC_DATUM && !fb->func[f].typbyval);
	}
	return fb;
}

void
sift_win_frame_reset(SiftWinFrameBuf *fb)
{
	if (fb->row_spill != NULL)
		BufFileClose(fb->row_spill);
	if (fb->var_spill != NULL)
		BufFileClose(fb->var_spill);
	fb->row_spill = NULL;
	fb->var_spill = NULL;
	fb->var_off = 0;
	fb->mem_bytes = 0;
	fb->spilled = false;
	if (fb->peers != NULL)
		pfree(fb->peers);
	fb->rows = NULL;
	fb->peers = NULL;
	fb->nrows = fb->cap = fb->npeers = fb->peer_cap = 0;
	fb->finished = false;
	fb->emit_pos = 0;
	MemoryContextReset(fb->emit_cx);
	MemoryContextReset(fb->part_cx);
}

void
sift_win_frame_free(SiftWinFrameBuf *fb)
{
	if (fb == NULL)
		return;
	sift_win_frame_reset(fb);
	MemoryContextDelete(fb->emit_cx);
	MemoryContextDelete(fb->part_cx);
	pfree(fb->func);
	pfree(fb->cur);
	pfree(fb->scratch);
	pfree(fb);
}

bool
sift_win_frame_draining(const SiftWinFrameBuf *fb)
{
	return fb != NULL && fb->finished && fb->emit_pos < fb->nrows;
}

static inline int64
vec_int_at(const SiftVec *v, uint32 r)
{
	if (v->type == SVEC_I32)
		return ((const int32 *) v->data)[r];
	if (v->type == SVEC_BOOL)
		return ((const uint8 *) v->data)[r];
	return ((const int64 *) v->data)[r];
}

static void
spill_start(SiftWinFrameBuf *fb)
{
	MemoryContext old = MemoryContextSwitchTo(fb->cxt);

	fb->row_spill = BufFileCreateTemp(false);
	for (uint64 i = 0; i < fb->nrows; i++)
	{
		FrameRow   *r = (FrameRow *) (fb->rows + i * fb->row_size);

		for (int f = 0; f < fb->spec.n_funcs; f++)
		{
			if (!fb->func[f].is_varlena || (r->cell[f].null || r->cell[f].nan))
				continue;
			if (fb->var_spill == NULL)
				fb->var_spill = BufFileCreateTemp(false);
			{
				const Datum d = (Datum) r->cell[f].arg.i;
				Size		sz;
				char	   *buf;
				char	   *at;
				VarLoc		loc;

				if (fb->spec.funcs[f].arg_type == SVEC_STRVIEW)
				{
					const text *t = (const text *) DatumGetPointer(d);

					sz = VARSIZE_ANY(t);
					buf = (char *) t;
				}
				else
				{
					sz = datumEstimateSpace(d, false, fb->func[f].typbyval, fb->func[f].typlen);
					buf = palloc(sz);
					at = buf;
					datumSerialize(d, false, fb->func[f].typbyval, fb->func[f].typlen, &at);
					sz = (Size) (at - buf);
				}
				loc = (VarLoc) {.off = fb->var_off,.len = (uint32) sz};
				BufFileWrite(fb->var_spill, buf, sz);
				if (fb->spec.funcs[f].arg_type != SVEC_STRVIEW)
					pfree(buf);
				fb->var_off += (int64) sz;
				memcpy(&r->cell[f].arg, &loc, sizeof(VarLoc));
			}
		}
		BufFileWrite(fb->row_spill, r, fb->row_size);
	}
	MemoryContextSwitchTo(old);
	if (fb->rows != NULL)
		pfree(fb->rows);
	fb->rows = NULL;
	fb->cap = 0;
	fb->mem_bytes = 0;
	fb->spilled = true;
	MemoryContextReset(fb->part_cx);
}

static void
append_var_spilled(SiftWinFrameBuf *fb, int f, const SiftWinVal *in_val, SiftWinVal *out_val)
{
	VarLoc		loc;
	Size		sz;
	char	   *buf;

	if (fb->var_spill == NULL)
	{
		MemoryContext old = MemoryContextSwitchTo(fb->cxt);

		fb->var_spill = BufFileCreateTemp(false);
		MemoryContextSwitchTo(old);
	}
	if (fb->spec.funcs[f].arg_type == SVEC_STRVIEW)
	{
		const text *t = (const text *) DatumGetPointer((Datum) in_val->i);

		sz = VARSIZE_ANY(t);
		buf = (char *) t;
	}
	else
	{
		const Datum d = (Datum) in_val->i;
		char	   *at;

		sz = datumEstimateSpace(d, false, fb->func[f].typbyval, fb->func[f].typlen);
		buf = palloc(sz);
		at = buf;
		datumSerialize(d, false, fb->func[f].typbyval, fb->func[f].typlen, &at);
		sz = (Size) (at - buf);
	}
	BufFileSeek(fb->var_spill, 0, fb->var_off, SEEK_SET);
	BufFileWrite(fb->var_spill, buf, sz);
	if (fb->spec.funcs[f].arg_type != SVEC_STRVIEW)
		pfree(buf);
	loc = (VarLoc) {.off = fb->var_off,.len = (uint32) sz};
	fb->var_off += (int64) sz;
	memset(out_val, 0, sizeof(*out_val));
	memcpy(out_val, &loc, sizeof(VarLoc));
}

static void
read_arg_cell(SiftWinFrameBuf *fb, int f, const SiftWinBatch *b, uint32 r, FrameRow *fr)
{
	const SiftVec *v = b->arg[f];
	MemoryContext old;

	if (v == NULL)
		return;
	if (sift_vec_nan_at(v, r))
	{
		if (v->type == SVEC_F64)
			fr->cell[f].arg.f = NAN;
		else
			fr->cell[f].nan = true;
		return;
	}
	if (!sift_vec_valid_at(v, r))
	{
		fr->cell[f].null = true;
		return;
	}
	switch (v->type)
	{
		case SVEC_I32:
		case SVEC_I64:
		case SVEC_BOOL:
		case SVEC_NUM64:
			fr->cell[f].arg.i = vec_int_at(v, r);
			break;
		case SVEC_F64:
			fr->cell[f].arg.f = ((const double *) v->data)[r];
			break;
		case SVEC_NUM128:
			fr->cell[f].arg.w = ((const SiftI128 *) v->data)[r];
			break;
		case SVEC_STRVIEW:
			{
				const SiftStrView *sv = &((const SiftStrView *) v->data)[r];
				const uint8 *p = sv->len > 12 ? (const uint8 *) sv->u.ptr : sv->prefix;

				old = MemoryContextSwitchTo(fb->spilled ? fb->emit_cx : fb->part_cx);
				fr->cell[f].arg.i = (int64) PointerGetDatum(cstring_to_text_with_len((const char *) p, sv->len));
				MemoryContextSwitchTo(old);
				if (!fb->spilled)
					fb->mem_bytes += VARHDRSZ + sv->len;
			}
			break;
		case SVEC_DATUM:
			{
				const Datum d = ((const Datum *) v->data)[r];

				old = MemoryContextSwitchTo(fb->spilled ? fb->emit_cx : fb->part_cx);
				fr->cell[f].arg.i = (int64) datumCopy(d, fb->func[f].typbyval, fb->func[f].typlen);
				MemoryContextSwitchTo(old);
				if (!fb->spilled && !fb->func[f].typbyval)
					fb->mem_bytes += datumGetSize(d, fb->func[f].typbyval, fb->func[f].typlen);
			}
			break;
		default:
			break;
	}
}

static uint64
arg_cell_bytes(const SiftWinFrameBuf *fb, int f, const SiftWinBatch *b, uint32 r)
{
	const SiftVec *v = b->arg[f];

	if (v == NULL || sift_vec_nan_at(v, r) || !sift_vec_valid_at(v, r))
		return 0;
	if (v->type == SVEC_STRVIEW)
		return VARHDRSZ + ((const SiftStrView *) v->data)[r].len;
	if (v->type == SVEC_DATUM && !fb->func[f].typbyval)
		return datumGetSize(((const Datum *) v->data)[r], fb->func[f].typbyval, fb->func[f].typlen);
	return 0;
}

void
sift_win_frame_push(SiftWinFrameBuf *fb, const SiftWinBatch *b, uint32 orig_r, uint64 tag, bool peer_start)
{
	FrameRow   *fr = fb->cur;

	memset(fr, 0, fb->row_size);
	fr->tag = tag;

	if (fb->npeers == 0 || peer_start)
	{
		if (fb->npeers == fb->peer_cap)
		{
			MemoryContext old = MemoryContextSwitchTo(fb->cxt);
			uint32		cap = Max(fb->peer_cap * 2, 64);

			SIFT_REGROW(fb->peers, (Size) cap * sizeof(PeerSpan));
			fb->peer_cap = cap;
			MemoryContextSwitchTo(old);
		}
		fb->peers[fb->npeers++] = (PeerSpan) {.start = fb->nrows,.end = fb->nrows};
	}
	else
		fb->peers[fb->npeers - 1].end = fb->nrows;
	fr->peer_grp = fb->npeers - 1;

	if (!fb->spilled)
	{
		uint64		row_bytes = 0;

		for (int f = 0; f < fb->spec.n_funcs; f++)
			row_bytes += arg_cell_bytes(fb, f, b, orig_r);
		{
			const uint64 next_mem = fb->mem_bytes + row_bytes;
			const uint64 next_bytes = next_mem + (fb->nrows + 1) * fb->row_size + fb->npeers * sizeof(PeerSpan);

			if (next_mem + fb->nrows * fb->row_size + fb->npeers * sizeof(PeerSpan) > fb->max_bytes ||
				fb->nrows == fb->cap)
			{
				const uint64 new_cap = fb->nrows < fb->cap ? fb->cap : Max(fb->cap * 2, 128);

				if (new_cap * fb->row_size > fb->max_bytes || next_bytes > fb->max_bytes || new_cap * fb->row_size > MaxAllocSize)
					spill_start(fb);
				else if (fb->nrows == fb->cap)
				{
					MemoryContext old = MemoryContextSwitchTo(fb->part_cx);

					fb->cap = new_cap;
					fb->rows = fb->rows ? repalloc(fb->rows, (Size) fb->cap * fb->row_size) :
						MemoryContextAllocAligned(fb->part_cx, fb->cap * fb->row_size, _Alignof(FrameRow), 0);
					MemoryContextSwitchTo(old);
				}
			}
		}
	}

	for (int f = 0; f < fb->spec.n_funcs; f++)
	{
		const SiftWinFuncSpec *fn = &fb->spec.funcs[f];

		if (b->arg[f] != NULL)
			read_arg_cell(fb, f, b, orig_r, fr);
		if (fn->kind == SWIN_NTH_VALUE && !fn->nth_const)
		{
			const SiftVec *v2 = b->arg2[f];

			if (v2 == NULL || !sift_vec_valid_at(v2, orig_r))
				fr->cell[f].nth_null = true;
			else
				fr->cell[f].nth = vec_int_at(v2, orig_r);
		}
	}
	if (fb->spilled)
	{
		MemoryContext tmp = MemoryContextSwitchTo(fb->emit_cx);

		for (int f = 0; f < fb->spec.n_funcs; f++)
			if (fb->func[f].is_varlena && !(fr->cell[f].null || fr->cell[f].nan))
			{
				SiftWinVal	tmp_v = fr->cell[f].arg;

				append_var_spilled(fb, f, &tmp_v, &fr->cell[f].arg);
			}
		BufFileWrite(fb->row_spill, fr, fb->row_size);
		MemoryContextSwitchTo(tmp);
		MemoryContextReset(fb->emit_cx);
	}
	else
		memcpy(fb->rows + fb->nrows * fb->row_size, fr, fb->row_size);
	fb->nrows++;
	if ((fb->nrows & 1023) == 0)
		CHECK_FOR_INTERRUPTS();
}

static void
load_row_meta(SiftWinFrameBuf *fb, uint64 idx, FrameRow *out)
{
	if (!fb->spilled)
		return (void) memcpy(out, fb->rows + idx * fb->row_size, fb->row_size);
	SIFT_INVARIANT(BufFileSeek(fb->row_spill, 0, (int64) idx * (int64) fb->row_size, SEEK_SET) == 0,
				   "window: could not seek frame spill");
	BufFileReadExact(fb->row_spill, out, fb->row_size);
}

static void
load_row(SiftWinFrameBuf *fb, uint64 idx, FrameRow *out, MemoryContext tmp_cx)
{
	load_row_meta(fb, idx, out);
	if (!fb->spilled)
		return;
	for (int f = 0; f < fb->spec.n_funcs; f++)
	{
		VarLoc		loc;
		char	   *buf;
		MemoryContext old;

		if (!fb->func[f].is_varlena || (out->cell[f].null || out->cell[f].nan))
			continue;
		memcpy(&loc, &out->cell[f].arg, sizeof(VarLoc));
		SIFT_INVARIANT(BufFileSeek(fb->var_spill, 0, loc.off, SEEK_SET) == 0,
					   "window: could not seek frame varlena spill");
		old = MemoryContextSwitchTo(tmp_cx);
		buf = palloc(loc.len);
		BufFileReadExact(fb->var_spill, buf, loc.len);
		if (fb->spec.funcs[f].arg_type == SVEC_STRVIEW)
			out->cell[f].arg.i = (int64) PointerGetDatum(buf);
		else
		{
			bool		isnull = false;
			char	   *p = buf;

			out->cell[f].arg.i = (int64) datumRestore(&p, &isnull);
			pfree(buf);
		}
		MemoryContextSwitchTo(old);
	}
}

static SiftWinFrame
effective_frame(const SiftWindowSpec *spec, const SiftWinFuncSpec *fn)
{
	if (spec->has_frame)
		return spec->frame;
	if (fn->rows_frame)
		return (SiftWinFrame) {
			.mode = SWIN_FRAME_ROWS,
			.start_kind = fn->frame_start < 0 ? SWIN_BND_OFFSET_PRECEDING : SWIN_BND_OFFSET_FOLLOWING,
			.end_kind = fn->frame_end < 0 ? SWIN_BND_OFFSET_PRECEDING : SWIN_BND_OFFSET_FOLLOWING,
			.start_off = abs(fn->frame_start),
			.end_off = abs(fn->frame_end),
		};
	return (SiftWinFrame) {
		.mode = fn->range_frame ? SWIN_FRAME_RANGE : SWIN_FRAME_ROWS,
		.start_kind = SWIN_BND_UNBOUNDED_PRECEDING,
		.end_kind = SWIN_BND_CURRENT_ROW,
		.exclude = SWIN_EXCL_NONE
	};
}

static void
frame_bounds(const SiftWinFrameBuf *fb, const SiftWinFrame *fr, uint64 r, uint64 g, int64 *lo, int64 *hi)
{
	const __int128 P = (__int128) fb->nrows;
	const __int128 G = (__int128) fb->npeers;
	__int128	s = 0;
	__int128	e = P - 1;

	switch (fr->start_kind)
	{
		case SWIN_BND_UNBOUNDED_PRECEDING:
			s = 0;
			break;
		case SWIN_BND_CURRENT_ROW:
			s = fr->mode == SWIN_FRAME_ROWS ? (__int128) r : (__int128) fb->peers[g].start;
			break;
		case SWIN_BND_OFFSET_PRECEDING:
			if (fr->mode == SWIN_FRAME_ROWS)
				s = (__int128) r - (__int128) fr->start_off;
			else
			{
				const __int128 tg = (__int128) g - (__int128) fr->start_off;

				s = tg <= 0 ? 0 : (__int128) fb->peers[(uint64) tg].start;
			}
			break;
		case SWIN_BND_OFFSET_FOLLOWING:
			if (fr->mode == SWIN_FRAME_ROWS)
				s = (__int128) r + (__int128) fr->start_off;
			else
			{
				const __int128 tg = (__int128) g + (__int128) fr->start_off;

				s = tg >= G ? P : (__int128) fb->peers[(uint64) tg].start;
			}
			break;
		case SWIN_BND_UNBOUNDED_FOLLOWING:
			s = P;
			break;
	}
	switch (fr->end_kind)
	{
		case SWIN_BND_UNBOUNDED_PRECEDING:
			e = -1;
			break;
		case SWIN_BND_CURRENT_ROW:
			e = fr->mode == SWIN_FRAME_ROWS ? (__int128) r : (__int128) fb->peers[g].end;
			break;
		case SWIN_BND_OFFSET_PRECEDING:
			if (fr->mode == SWIN_FRAME_ROWS)
				e = (__int128) r - (__int128) fr->end_off;
			else
			{
				const __int128 tg = (__int128) g - (__int128) fr->end_off;

				e = tg < 0 ? -1 : (__int128) fb->peers[(uint64) tg].end;
			}
			break;
		case SWIN_BND_OFFSET_FOLLOWING:
			if (fr->mode == SWIN_FRAME_ROWS)
				e = (__int128) r + (__int128) fr->end_off;
			else
			{
				const __int128 tg = (__int128) g + (__int128) fr->end_off;

				e = tg >= G ? P - 1 : (__int128) fb->peers[(uint64) tg].end;
			}
			break;
		case SWIN_BND_UNBOUNDED_FOLLOWING:
			e = P - 1;
			break;
	}
	if (s < 0)
		s = 0;
	if (s > P)
		s = P;
	if (e < -1)
		e = -1;
	if (e >= P)
		e = P - 1;
	*lo = (int64) s;
	*hi = (int64) e;
}

static inline bool
row_excluded(const SiftWinFrameBuf *fb, SiftWinExcludeKind ex, uint64 j, uint64 r, uint64 g)
{
	switch (ex)
	{
		case SWIN_EXCL_NONE:
			return false;
		case SWIN_EXCL_CURRENT_ROW:
			return j == r;
		case SWIN_EXCL_GROUP:
			return j >= fb->peers[g].start && j <= fb->peers[g].end;
		case SWIN_EXCL_TIES:
			return j >= fb->peers[g].start && j <= fb->peers[g].end && j != r;
	}
	return false;
}

/* 0-based k-th non-excluded row index inside [s, e], or -1 if fewer than k+1 non-excluded rows */
static int64
kth_included(const SiftWinFrameBuf *fb, SiftWinExcludeKind ex, int64 s, int64 e, uint64 r, uint64 g, uint64 k)
{
	if (s > e)
		return -1;
	if (ex == SWIN_EXCL_NONE)
		return k <= (uint64) (e - s) ? s + (int64) k : -1;
	if (ex == SWIN_EXCL_CURRENT_ROW || ex == SWIN_EXCL_GROUP)
	{
		const int64 ex_lo = ex == SWIN_EXCL_CURRENT_ROW ? (int64) r : (int64) fb->peers[g].start;
		const int64 ex_hi = ex == SWIN_EXCL_CURRENT_ROW ? (int64) r : (int64) fb->peers[g].end;

		if (ex_hi < s || ex_lo > e)
			return k <= (uint64) (e - s) ? s + (int64) k : -1;
		{
			const int64 c_lo = Max(s, ex_lo);
			const int64 c_hi = Min(e, ex_hi);
			const uint64 before = (uint64) (c_lo - s);
			const uint64 after = (uint64) (e - c_hi);

			if (k < before)
				return s + (int64) k;
			if (k - before < after)
				return c_hi + 1 + (int64) (k - before);
			return -1;
		}
	}
	/* SWIN_EXCL_TIES: excluded = [ps..r-1] and [r+1..pe] */
	{
		const int64 ps = Max(s, (int64) fb->peers[g].start);
		const int64 pe = Min(e, (int64) fb->peers[g].end);
		uint64		rem = k;

		if (ps > pe || (int64) r < ps || (int64) r > pe)
		{
			if (ps <= pe)
			{
				const uint64 before = (uint64) (ps - s);
				const uint64 after = (uint64) (e - pe);

				if (rem < before)
					return s + (int64) rem;
				rem -= before;
				return rem < after ? pe + 1 + (int64) rem : -1;
			}
			return rem <= (uint64) (e - s) ? s + (int64) rem : -1;
		}
		if (ps > s)
		{
			const uint64 before = (uint64) (ps - s);

			if (rem < before)
				return s + (int64) rem;
			rem -= before;
		}
		if (rem == 0)
			return (int64) r;
		rem--;
		if (pe < e)
		{
			const uint64 after = (uint64) (e - pe);

			if (rem < after)
				return pe + 1 + (int64) rem;
		}
		return -1;
	}
}

static int64
last_included(const SiftWinFrameBuf *fb, SiftWinExcludeKind ex, int64 s, int64 e, uint64 r, uint64 g)
{
	if (s > e)
		return -1;
	if (ex == SWIN_EXCL_NONE)
		return e;
	if (ex == SWIN_EXCL_CURRENT_ROW)
		return e == (int64) r ? (e - 1 >= s ? e - 1 : -1) : e;
	if (ex == SWIN_EXCL_GROUP)
	{
		const int64 gs = (int64) fb->peers[g].start, ge = (int64) fb->peers[g].end;

		return (e >= gs && e <= ge) ? (gs - 1 >= s ? gs - 1 : -1) : e;
	}
	{
		const int64 gs = (int64) fb->peers[g].start, ge = (int64) fb->peers[g].end;

		if (e > (int64) r && e <= ge)
			return (int64) r >= s ? (int64) r : (gs - 1 >= s ? gs - 1 : -1);
		if (e < (int64) r && e >= gs)
			return gs - 1 >= s ? gs - 1 : -1;
		return e;
	}
}

static void
eval_nav(SiftWinFrameBuf *fb, int f, int64 target, FrameRow *scratch, MemoryContext rcx, SiftWinVal *out, bool *isnull, bool *isnan_out)
{
	*isnan_out = false;
	if (target < 0) { *isnull = true; return; }
	load_row(fb, (uint64) target, scratch, rcx);
	if (scratch->cell[f].null) { *isnull = true; return; }
	*isnull = false;
	if (scratch->cell[f].nan) { *isnan_out = true; return; }
	*out = scratch->cell[f].arg;
}

static void
eval_agg_range(SiftWinFrameBuf *fb, int f, const SiftWinFuncSpec *fn, SiftWinExcludeKind ex,
			   int64 s, int64 e, uint64 r, uint64 g, FrameRow *scratch, SiftWinVal *out, bool *isnull)
{
	uint64		cnt = 0;
	SiftI128	sum_i = {0, 0};
	double		sum_f = 0.0;
	SiftWinVal	mm = {0};
	const bool	flt = fn->arg_type == SVEC_F64;

	const int64 count = e >= s ? e - s + 1 : 0;

	for (int64 off = 0; off < count; off++)
	{
		const uint64 j = (uint64) (s + off);

		if (row_excluded(fb, ex, j, r, g))
			continue;
		if (fn->kind == SWIN_COUNT_STAR) { cnt++; continue; }
		load_row_meta(fb, j, scratch);
		if (scratch->cell[f].null) continue;
		if (fn->kind == SWIN_SUM || fn->kind == SWIN_AVG)
		{
			if (flt) sum_f = cnt ? sift_f8_pl(sum_f, scratch->cell[f].arg.f) : scratch->cell[f].arg.f;
			else sum_i = ak_i128_of(ak_u128_of(sum_i) + (ak_u128) (__int128) scratch->cell[f].arg.i);
		}
		else if (fn->kind == SWIN_MIN || fn->kind == SWIN_MAX)
		{
			const bool	mn = fn->kind == SWIN_MIN;

			if (!cnt) mm = scratch->cell[f].arg;
			else if (flt)
			{
				const int	c = sift_f8_cmp(mm.f, scratch->cell[f].arg.f);

				if (mn ? !(c < 0) : !(c > 0)) mm = scratch->cell[f].arg;
			}
			else if (mn ? scratch->cell[f].arg.i < mm.i : scratch->cell[f].arg.i > mm.i)
				mm = scratch->cell[f].arg;
		}
		cnt++;
	}
	if (fn->kind == SWIN_COUNT_STAR || fn->kind == SWIN_COUNT) { *isnull = false; out->i = (int64) cnt; return; }
	if (cnt == 0) { *isnull = true; return; }
	*isnull = false;
	if (fn->kind == SWIN_SUM)
	{
		if (flt) out->f = sum_f; else out->w = sum_i;
	}
	else if (fn->kind == SWIN_AVG)
	{
		if (flt) out->f = sum_f / (double) cnt;
		else SIFT_INVARIANT(sift_win_avg_integer(sum_i, cnt, &out->num), "window: the average of integers does not fit");
	}
	else
		*out = mm;
}

static bool
is_full_partition_agg(const SiftWinFrame *fr, const SiftWinFuncSpec *fn)
{
	return fn->kind >= SWIN_COUNT_STAR &&
		fr->exclude == SWIN_EXCL_NONE &&
		fr->start_kind == SWIN_BND_UNBOUNDED_PRECEDING &&
		fr->end_kind == SWIN_BND_UNBOUNDED_FOLLOWING;
}

static void
init_ntile(SiftWinFrameBuf *fb, int f, const SiftWinFuncSpec *fn, const FrameRow *row0)
{
	if (fn->nth_const)
	{
		fb->func[f].ntile_null = fn->nth_null;
		fb->func[f].ntile_n = fn->nth_val;
		fb->func[f].ntile_start = 0;
	}
	else
	{
		FrameRow   *cur = fb->scratch;
		uint64		pos = 0;

		memcpy(cur, row0, fb->row_size);
		while (pos < fb->nrows && cur->cell[f].null)
			if (++pos < fb->nrows)
				load_row_meta(fb, pos, cur);
		fb->func[f].ntile_null = pos >= fb->nrows;
		fb->func[f].ntile_start = pos;
		fb->func[f].ntile_n = fb->func[f].ntile_null ? 0 : cur->cell[f].arg.i;
	}
	if (!fb->func[f].ntile_null && fb->func[f].ntile_n <= 0)
		ereport(ERROR, (errcode(ERRCODE_INVALID_ARGUMENT_FOR_NTILE), errmsg("argument of ntile must be greater than zero")));
}

void
sift_win_frame_finish(SiftWinFrameBuf *fb)
{
	FrameRow   *row0 = fb->cur, *scratch = fb->scratch;

	if (fb->finished)
		return;
	fb->finished = true;
	if (fb->nrows == 0)
		return;
	load_row(fb, 0, row0, fb->part_cx);
	for (int f = 0; f < fb->spec.n_funcs; f++)
	{
		const SiftWinFuncSpec *fn = &fb->spec.funcs[f];
		const SiftWinFrame fr = effective_frame(&fb->spec, fn);

		if (fn->kind == SWIN_NTILE)
			init_ntile(fb, f, fn, row0);
		if (is_full_partition_agg(&fr, fn))
			eval_agg_range(fb, f, fn, SWIN_EXCL_NONE, 0, (int64) fb->nrows - 1, 0, 0, scratch, &fb->func[f].full_val, &fb->func[f].full_null);
	}
}

bool
sift_win_frame_next(SiftWinFrameBuf *fb, SiftWinRow *out_row)
{
	FrameRow   *cur = fb->cur, *scratch = fb->scratch;
	uint64		r, g;
	uint64		P = fb->nrows;
	MemoryContext rcx = fb->spilled ? fb->emit_cx : fb->part_cx;

	if (!fb->finished)
		sift_win_frame_finish(fb);
	if (fb->emit_pos >= P)
		return false;
	if (fb->spilled)
		MemoryContextReset(fb->emit_cx);
	r = fb->emit_pos++;
	load_row(fb, r, cur, rcx);
	g = cur->peer_grp;
	out_row->tag = cur->tag;
	out_row->part_idx = r;
	bool	   *flags = sift_win_row_flags(out_row, fb->spec.n_funcs);

	for (int f = 0; f < fb->spec.n_funcs; f++)
	{
		const SiftWinFuncSpec *fn = &fb->spec.funcs[f];
		SiftWinVal	val = {0};
		bool		isnull = false;
		bool		isnan_res = false;

		switch (fn->kind)
		{
			case SWIN_ROW_NUMBER:
				val.i = (int64) r + 1;
				break;
			case SWIN_RANK:
				val.i = (int64) fb->peers[g].start + 1;
				break;
			case SWIN_DENSE_RANK:
				val.i = (int64) g + 1;
				break;
			case SWIN_PERCENT_RANK:
				val.f = P <= 1 ? 0.0 : (double) fb->peers[g].start / (double) (P - 1);
				break;
			case SWIN_CUME_DIST:
				val.f = (double) (fb->peers[g].end + 1) / (double) P;
				break;
			case SWIN_NTILE:
				if (fb->func[f].ntile_null || r < fb->func[f].ntile_start)
					isnull = true;
				else
				{
					const uint64 k = r - fb->func[f].ntile_start;
					const uint64 nb = (uint64) fb->func[f].ntile_n;
					const uint64 q = P / nb;
					const uint64 rem = P % nb;
					const uint64 cutoff = q == 0 ? rem : rem * (q + 1);

					if (k < cutoff)
						val.i = (int64) (1 + k / (q + 1));
					else
						val.i = (int64) (1 + rem + (k - cutoff) / q);
				}
				break;
			case SWIN_LAG:
				if (r < fn->offset)
				{
					isnull = !fn->has_default;
					if (fn->has_default)
						val = fn->default_val;
				}
				else
					eval_nav(fb, f, (int64) (r - fn->offset), scratch, rcx, &val, &isnull, &isnan_res);
				break;
			case SWIN_LEAD:
				if (r + fn->offset >= P)
				{
					isnull = !fn->has_default;
					if (fn->has_default)
						val = fn->default_val;
				}
				else
					eval_nav(fb, f, (int64) (r + fn->offset), scratch, rcx, &val, &isnull, &isnan_res);
				break;
			case SWIN_FIRST_VALUE:
				{
					const SiftWinFrame fr = effective_frame(&fb->spec, fn);
					int64		lo, hi, target;

					frame_bounds(fb, &fr, r, g, &lo, &hi);
					target = kth_included(fb, fr.exclude, lo, hi, r, g, 0);
					eval_nav(fb, f, target, scratch, rcx, &val, &isnull, &isnan_res);
				}
				break;
			case SWIN_LAST_VALUE:
				{
					const SiftWinFrame fr = effective_frame(&fb->spec, fn);
					int64		lo, hi, target;

					frame_bounds(fb, &fr, r, g, &lo, &hi);
					target = last_included(fb, fr.exclude, lo, hi, r, g);
					eval_nav(fb, f, target, scratch, rcx, &val, &isnull, &isnan_res);
				}
				break;
			case SWIN_NTH_VALUE:
				{
					const bool	n_null = fn->nth_const ? fn->nth_null : cur->cell[f].nth_null;
					const int64 n_val = fn->nth_const ? fn->nth_val : cur->cell[f].nth;

					if (n_null)
						isnull = true;
					else if (n_val <= 0)
						ereport(ERROR, (errcode(ERRCODE_INVALID_ARGUMENT_FOR_NTH_VALUE),
										errmsg("argument of nth_value must be greater than zero")));
					else
					{
						const SiftWinFrame fr = effective_frame(&fb->spec, fn);
						int64		lo, hi, target;

						frame_bounds(fb, &fr, r, g, &lo, &hi);
						target = kth_included(fb, fr.exclude, lo, hi, r, g, (uint64) (n_val - 1));
						eval_nav(fb, f, target, scratch, rcx, &val, &isnull, &isnan_res);
					}
				}
				break;
			default:
				{
					const SiftWinFrame fr = effective_frame(&fb->spec, fn);

					if (is_full_partition_agg(&fr, fn))
					{
						val = fb->func[f].full_val;
						isnull = fb->func[f].full_null;
					}
					else
					{
						int64		lo, hi;

						frame_bounds(fb, &fr, r, g, &lo, &hi);
						eval_agg_range(fb, f, fn, fr.exclude, lo, hi, r, g, scratch, &val, &isnull);
					}
				}
				break;
		}
		out_row->res[f] = val;
		flags[f] = isnull;
		flags[fb->spec.n_funcs + f] = isnan_res;
	}
	return true;
}
