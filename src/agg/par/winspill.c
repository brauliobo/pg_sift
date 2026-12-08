/*
 * agg/par/winspill.c - the sorted stream of a partition of agg/par/winspill.h.
 */
/* check-memory: allow-allocs the buffers of a batch are of fixed size, and the rows are held by the sort, which spills past work_mem */
#include "postgres.h"

#include "miscadmin.h"

#include "agg/par/winspill.h"
#include "agg/batch.h"
#include "agg/win/spill.h"
#include "core/memtrack.h"

struct SiftParWinSpill
{
	MemoryContext cx;
	MemoryContext bcx;
	SiftWinSpill *sp;
	SiftWindowExec *engine;
	SiftWindowSpec win;
	int			ncols;
	int		   *arg_col, *ord_col;
	SiftVecType type[SIFT_AGG_MAX_COLS];
	SiftWinSpillOut out;
	uint8	   *state[SIFT_AGG_MAX_COLS];
	int64		(*peer)[SIFT_VEC_LEN];
	char	   *buf[SIFT_AGG_MAX_COLS];
	uint64		valid[SIFT_AGG_MAX_COLS][SIFT_VEC_WORDS];
	uint64		nan[SIFT_AGG_MAX_COLS][SIFT_VEC_WORDS];
	int64		zero[SIFT_VEC_LEN];
	uint64		tag[SIFT_VEC_LEN];
	SiftVec		part;
	SiftVec		*ord;
	SiftVec		vec[SIFT_AGG_MAX_COLS];
};

static SiftVecType
column_type(SiftVecType t)
{
	return t == SVEC_I32 || t == SVEC_F64 ? t : SVEC_I64;
}

static int
spill_col(SiftParWinSpill *s, int *cols, int slot, SiftVecType type)
{
	if (cols[slot] < 0)
	{
		SIFT_INVARIANT(s->ncols < SIFT_AGG_MAX_COLS, "window: too many columns to spill");
		cols[slot] = s->ncols;
		s->type[s->ncols++] = type;
	}
	return cols[slot];
}

SiftParWinSpill *
sift_par_win_spill_open(MemoryContext cx, const SiftParWinSpec *ws, const int *ord_slot, const int *arg_slot, uint64 max_bytes)
{
	SiftParWinSpill *s = MemoryContextAllocAligned(cx, sizeof(SiftParWinSpill), _Alignof(SiftParWinSpill), MCXT_ALLOC_ZERO);
	SiftWinPsSpec ps = {.n_ord = ws->n_ord,.max_bytes = max_bytes};
	int			cols[SIFT_AGG_MAX_COLS];

	s->cx = sift_mem_allocset_create(cx, "sift agg window spill");
	s->bcx = sift_mem_allocset_create(s->cx, "sift agg window spill batch");
	s->win = (SiftWindowSpec) {.mode = SWIN_MODE_WINDOW,.n_part = 1,.n_ord = ws->n_ord,.n_funcs = ws->nfuncs,
		.funcs = ws->func,.limit = SIFT_WIN_NO_LIMIT};
	s->arg_col = MemoryContextAlloc(s->cx, ws->nfuncs * sizeof(int));
	s->ord_col = MemoryContextAlloc(s->cx, ws->n_ord * sizeof(int));
	s->ord = MemoryContextAlloc(s->cx, ws->n_ord * sizeof(SiftVec));
	s->peer = MemoryContextAlloc(s->cx, ws->n_ord * sizeof(*s->peer));
	ps.ord = MemoryContextAlloc(s->cx, ws->n_ord * sizeof(SiftWinPsKey));
	for (int c = 0; c < lengthof(cols); c++)
		cols[c] = -1;
	for (int f = 0; f < ws->nfuncs; f++)
	{
		const int slot = arg_slot[f];

		s->arg_col[f] = slot < 0 ? -1 : spill_col(s, cols, slot, column_type(ws->func[f].arg_type));
	}
	for (int k = 0; k < ws->n_ord; k++)
	{
		const int col = spill_col(s, cols, ord_slot[k], ws->ord[k].f64 ? SVEC_F64 : SVEC_I64);

		s->ord_col[k] = col;
		ps.ord[k] = (SiftWinPsKey) {.slot = col,.desc = ws->ord[k].desc,.nulls_first = ws->ord[k].nulls_first};
	}
	ps.ncols = s->ncols;
	memcpy(ps.type, s->type, sizeof(ps.type));
	for (int c = 0; c < s->ncols; c++)
	{
		s->buf[c] = MemoryContextAllocAligned(s->cx, sift_win_ps_elem_size(s->type[c]) * SIFT_VEC_LEN + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0);
		s->state[c] = MemoryContextAllocZero(s->cx, SIFT_VEC_LEN);
	}
	s->out = (SiftWinSpillOut) {.cx = s->bcx,.tag = s->tag,.peer = MemoryContextAlloc(s->cx, ws->n_ord * sizeof(int64 *))};
	for (int c = 0; c < s->ncols; c++)
	{
		s->out.col[c] = s->buf[c];
		s->out.state[c] = s->state[c];
	}
	for (int k = 0; k < ws->n_ord; k++)
		s->out.peer[k] = s->peer[k];
	s->sp = sift_win_spill_begin(s->cx, &ps, max_bytes);
	return s;
}

/* the cell of a column from the integer the item holds: an int32 sign-extended, an int64, the bits of a float8 (a NaN is a value of it) */
static uint8
cell_of(SiftVecType type, int64 v, bool null, int64 *cell)
{
	const int32 narrow = (int32) v;

	*cell = 0;
	if (null)
		return SIFT_CELL_STATE_NULL;
	if (type == SVEC_I32)
		memcpy(cell, &narrow, sizeof(narrow));
	else
		*cell = v;
	return SIFT_CELL_STATE_VALUE;
}

void
sift_par_win_spill_put(SiftParWinSpill *s, uint64 tag, const int64 *ord, const uint8 *ord_null, const int64 *arg, const uint8 *arg_null)
{
	uint8		state[SIFT_AGG_MAX_COLS];
	int64		cell[SIFT_AGG_MAX_COLS];
	const char *cp[SIFT_AGG_MAX_COLS];

	for (int k = 0; k < s->win.n_ord; k++)
	{
		const int c = s->ord_col[k];

		state[c] = cell_of(s->type[c], ord[k], ord_null[k], &cell[c]);
	}
	for (int f = 0; f < s->win.n_funcs; f++)
		if (s->arg_col[f] >= 0)
			state[s->arg_col[f]] = cell_of(s->type[s->arg_col[f]], arg[f], arg_null[f], &cell[s->arg_col[f]]);
	for (int c = 0; c < s->ncols; c++)
		cp[c] = (const char *) &cell[c];
	sift_win_spill_put(s->sp, tag, state, cp);
}

static void
seal_column(SiftParWinSpill *s, int c, uint16 m)
{
	bool		has_nan = false;

	memset(s->valid[c], 0, sizeof(s->valid[c]));
	memset(s->nan[c], 0, sizeof(s->nan[c]));
	for (uint16 i = 0; i < m; i++)
	{
		sift_vec_state_put(s->valid[c], s->nan[c], i, s->state[c][i]);
		has_nan |= s->state[c][i] == SIFT_CELL_STATE_NAN;
	}
	s->vec[c] = (SiftVec) {.data = s->buf[c],.valid = s->valid[c],.nan = has_nan ? s->nan[c] : NULL,.len = m,.all_valid = false,.dense = true,.type = s->type[c]};
}

static bool
spill_next(void *p, SiftWinBatch *out)
{
	SiftParWinSpill *s = p;
	uint16		m;

	CHECK_FOR_INTERRUPTS();
	MemoryContextReset(s->bcx);
	m = sift_win_spill_read(s->sp, SIFT_VEC_LEN, &s->out);
	if (m == 0)
		return false;
	out->n = m;
	out->tag = s->tag;
	s->part = (SiftVec) {.data = s->zero,.len = m,.all_valid = true,.dense = true,.type = SVEC_I64};
	out->part[0] = &s->part;
	for (int k = 0; k < s->win.n_ord; k++)
	{
		s->ord[k] = (SiftVec) {.data = s->peer[k],.len = m,.all_valid = true,.dense = true,.type = SVEC_I64};
		out->ord[k] = &s->ord[k];
	}
	for (int f = 0; f < s->win.n_funcs; f++)
		if (s->arg_col[f] >= 0)
		{
			seal_column(s, s->arg_col[f], m);
			out->arg[f] = &s->vec[s->arg_col[f]];
		}
	return true;
}

void
sift_par_win_spill_start(SiftParWinSpill *s, uint64 max_bytes, SiftWinEmit emit, void *emit_arg)
{
	sift_win_spill_sort(s->sp);
	s->engine = sift_window_create(s->cx, &s->win, max_bytes, spill_next, NULL, s, emit, emit_arg);
}

bool
sift_par_win_spill_step(SiftParWinSpill *s)
{
	return sift_window_step(s->engine);
}

void
sift_par_win_spill_close(SiftParWinSpill *s)
{
	if (s->engine)
		sift_window_free(s->engine);
	sift_win_spill_end(s->sp);
	MemoryContextDelete(s->cx);
	pfree(s);
}
