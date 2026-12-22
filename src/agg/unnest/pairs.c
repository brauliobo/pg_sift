/*
 * agg/unnest/pairs.c - the pairs of agg/unnest/pairs.h.
 */
/* check-memory: allow-allocs every array here follows the columns of one statement, not the rows of the table */
#include "postgres.h"

#include <stdalign.h>

#include "optimizer/optimizer.h"
#include "utils/datum.h"
#include "utils/float.h"
#include "utils/lsyscache.h"
#include "utils/memutils.h"

#include "agg/datum.h"
#include "agg/engine.h"
#include "agg/unnest/jsonb.h"
#include "agg/unnest/late.h"
#include "agg/unnest/pairs.h"
#include "agg/vexpr/str.h"
#include "agg/vexpr/vexpr.h"
#include "core/errctx.h"
#include "core/nan_fold.h"
#include "core/memtrack.h"
#include "core/popcount.h"

#define SIFT_UN_SLOTS	(SIFT_VEXPR_MAX_REGS + SIFT_UN_ELEMS_MAX)

struct SiftUnPairs
{
	SiftAggPipe *pipe;
	int			ncols;
	int			nel;
	uint32		eused;
	SiftBatchSel bs;
	uint32		pidx[SIFT_UN_BATCH];
	uint32		eidx[SIFT_UN_BATCH];
	SiftVec    *out[SIFT_UN_SLOTS];
	SiftVec		outv[SIFT_UN_SLOTS];
	uint64	   *out_valid[SIFT_UN_SLOTS];
	void	   *out_data[SIFT_UN_SLOTS];
};

SiftUnPairs *
sift_un_pairs_new(MemoryContext cx, SiftAggPipe *pipe, int ncols, int nel, uint32 eused)
{
	SiftUnPairs *p = MemoryContextAllocAligned(cx, sizeof(SiftUnPairs), alignof(SiftUnPairs), MCXT_ALLOC_ZERO);

	Assert(ncols <= SIFT_VEXPR_MAX_REGS && nel <= SIFT_UN_ELEMS_MAX);
	p->pipe = pipe;
	p->ncols = ncols;
	p->nel = nel;
	p->eused = eused;
	for (int s = 0; s < ncols + nel; s++)
	{
		p->out_data[s] = MemoryContextAllocAligned(cx, SIFT_UN_BATCH * sift_gather_width(pipe->type[s]) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0);
		p->out_valid[s] = MemoryContextAllocZero(cx, SIFT_VEC_WORDS * sizeof(uint64));
		p->out[s] = &p->outv[s];
	}
	return p;
}

uint32 *
sift_un_pairs_pidx(SiftUnPairs *p)
{
	return p->pidx;
}

uint32 *
sift_un_pairs_eidx(SiftUnPairs *p)
{
	return p->eidx;
}

static void
bs_set_all(SiftBatchSel *bs, uint32 m)
{
	memset(bs->mask, 0, sizeof(bs->mask));
	for (uint32 i = 0; i < m; i++)
		bs->mask[i >> 6] |= UINT64CONST(1) << (i & 63);
	bs->n_raw = bs->n_active = (uint16) m;
	bs->all_active = true;
	bs->has_sel = false;
}

static void
gather_dict_as_strview(SiftVec *out, uint64 *out_valid, void *out_data, const SiftVec *src, const uint32 *idx, uint32 n)
{
	const SiftGranuleDict *d = src->dict;
	const uint32 *codes = (const uint32 *) src->data;
	SiftStrView *dst = (SiftStrView *) out_data;

	memset(out_valid, 0, SIFT_VEC_WORDS * sizeof(uint64));
	for (uint32 i = 0; i < n; i++)
	{
		const uint32 r = idx[i];
		const bool	ok = r != SIFT_GATHER_NONE && (src->all_valid || ((src->valid[r >> 6] >> (r & 63)) & 1));

		if (ok)
		{
			const uint32 c = codes[r];

			dst[i] = sift_vstr_make(d->bytes + d->off[c], d->off[c + 1] - d->off[c]);
			out_valid[i >> 6] |= UINT64CONST(1) << (i & 63);
		}
		else
			dst[i] = (SiftStrView) {0};
	}
	*out = (SiftVec) {.data = out_data,.valid = out_valid,.len = (uint16) n,.all_valid = false,.dense = true,.type = SVEC_STRVIEW};
}

void
sift_un_pairs_emit(SiftUnPairs *p, const SiftVec *fact, const SiftVec *elems, uint32 m)
{
	SiftBatchSel *bs = &p->bs;

	for (int i = 0; i < p->ncols; i++)
		sift_vec_gather(p->out[i], p->out_valid[i], p->out_data[i], &fact[i], p->pidx, m);
	for (int c = 0; c < p->nel; c++)
		if ((p->eused >> c) & 1)
		{
			if (elems[c].type == SVEC_DICT32 && elems[c].dict != NULL && p->pipe->type[p->ncols + c] == SVEC_STRVIEW)
				gather_dict_as_strview(p->out[p->ncols + c], p->out_valid[p->ncols + c], p->out_data[p->ncols + c], &elems[c], p->eidx, m);
			else
				sift_vec_gather(p->out[p->ncols + c], p->out_valid[p->ncols + c], p->out_data[p->ncols + c], &elems[c], p->eidx, m);
		}
	bs_set_all(bs, m);
	sift_agg_pipe_run(p->pipe, p->out, bs);
}

static void
mark_slot(const SiftUnDeriveIns *di, bool *on, int slot)
{
	const int	k = slot - di->ncols - di->nel;

	if (k >= 0 && k < di->nderive)
		on[k] = true;
}

/* the first column of the row whose read raised (read[c]) the slot holds, or a derivation of it reads (-1: none); a column of the element reads read[ncols], the function of the row */
static int
slot_raising(const SiftUnDeriveIns *di, int slot, ErrorData *const *read)
{
	const int	k = slot - di->ncols - di->nel;
	const int	el = slot - di->ncols;
	const bool	elem = el >= 0 && el < di->nel && (di->late_elem == NULL || sift_agg_elem_late(di->late_elem, el));
	int			col = slot >= 0 && slot < di->ncols && read[slot] != NULL ? slot : elem && read[di->ncols] != NULL ? di->ncols : -1;

	for (int c = 0; col < 0 && k >= 0 && k < di->nderive && c < di->nin[k]; c++)
		col = slot_raising(di, di->in[k][c], read);
	return col;
}

/* the pair of a member whose cast raised holds the slot: no late column of the element e, nor a derivation before below that is not computed for it */
static bool
slot_holds(const SiftAggXElem *e, const SiftUnDeriveIns *di, const bool *on, int slot, int below)
{
	const int	el = slot - di->ncols,
				j = el - di->nel;

	return !(el >= 0 && el < di->nel && sift_agg_elem_late(e, el)) && !(j >= 0 && j < below && !on[j]);
}

/* the pair reached the groups or a condition of the join that reads the column col of its row, whose read raised */
static void
raise_read(const void *arg, int col)
{
	sift_error_throw(((ErrorData *const *) arg)[col]);
}

/* the Vars of e, over the columns of the pairs (SiftAggExt.rcol) */
static List *
vars_of(const void *e)
{
	return pull_var_clause((Node *) e, PVC_RECURSE_PLACEHOLDERS);
}

/* the first column of the row whose read raised that e reads, left to right (-1: none) */
static int
vars_raising(const SiftAggPipe *pipe, const SiftUnDeriveIns *di, const void *e, ErrorData *const *read)
{
	foreach_node(Var, v, vars_of(e))
	{
		const int	col = slot_raising(di, pipe->rslot[v->varattno - 1], read);

		if (col >= 0)
			return col;
	}
	return -1;
}

/* the place, from 1, of the first of the conditions that reads a column of the row whose read raised (0: none), and in *col the column it reads first */
static uint32
first_read(const SiftAggPipe *pipe, const SiftUnDeriveIns *di, List *conds, ErrorData *const *read, int *col)
{
	foreach_ptr(Expr, e, conds)
		if ((*col = vars_raising(pipe, di, e, read)) >= 0)
			return (uint32) foreach_current_index(e) + 1;
	return 0;
}

/* the keys of the dimensions, their ON clauses and the conditions of the join */
static List *
join_exprs(const SiftAggExt *x)
{
	List	   *conds = list_concat(list_copy(x->kexpr), x->resid);

	for (int d = 0; d < x->ndims; d++)
		conds = list_concat(conds, x->on[d]);
	return conds;
}

/* the first non-lazy column of the row whose read raised that jexpr reads (-1: none); lazy_out set when a lazy-raisable column raised in jexpr */
static int
jexpr_raising(const SiftAggPipe *pipe, const SiftUnDeriveIns *di, ErrorData *const *read, const bool *lazy, bool *lazy_out)
{
	foreach_node(Var, v, vars_of(pipe->spec->ext->jexpr))
	{
		const int	slot = pipe->rslot[v->varattno - 1];
		const int	col = slot_raising(di, slot, read);

		if (col < 0)
			continue;
		if (lazy == NULL || slot != col || !lazy[col])
			return col;
		if (lazy_out != NULL)
			*lazy_out = true;
	}
	return -1;
}

/*
 * the first column of the row whose read raised that a key or an aggregate of the groups, an expression of the joined rows or the row of a row Top-N reads (-1: none): PostgreSQL computes them for
 * each pair that reaches them
 */
static int
groups_raising(const SiftAggPipe *pipe, const SiftUnDeriveIns *di, ErrorData *const *read, const bool *lazy, bool *lazy_out)
{
	const SiftAggSpec *spec = pipe->spec;
	const int	fvec = sift_agg_spec_fvec(spec);
	int			col = jexpr_raising(pipe, di, read, lazy, lazy_out);

	for (int k = 0; col < 0 && k < spec->nkeys; k++)
		col = slot_raising(di, pipe->key_slot[k], read);
	for (int j = 0; col < 0 && j < fvec; j++)
		if (sift_agg_vec_fclause(spec, j) == 0 && pipe->arg_slot[j] >= 0)
			col = slot_raising(di, pipe->arg_slot[j], read);
	for (int c = 0; col < 0 && pipe->rows != NULL && c < di->ncols; c++)
		col = read[c] != NULL ? c : -1;
	return col;
}

typedef struct PairsRaiseCtx { const SiftUnDeriveIns *di; ErrorData *const *read; } PairsRaiseCtx;

static int
pairs_slot_raising(void *arg, int slot)
{
	const PairsRaiseCtx *c = arg;

	return slot_raising(c->di, slot, c->read);
}

static const int *
filter_raising(const SiftAggPipe *pipe, const SiftUnDeriveIns *di, ErrorData *const *read)
{
	PairsRaiseCtx ctx = {.di = di, .read = read};

	return sift_agg_pipe_filter_raising(pipe, pairs_slot_raising, &ctx);
}

void
sift_un_derive_clear(const SiftUnDeriveIns *di, ErrorData *const *read, bool *on)
{
	for (int k = 0; k < di->nderive; k++)
		on[k] &= slot_raising(di, di->ncols + di->nel + k, read) < 0;
}

/* on[k]: derivation k is computed for the pair, as a key or a condition of the join reads it */
static void
join_on(const SiftAggPipe *pipe, const SiftUnDeriveIns *di, bool *on)
{
	const SiftAggExt *x = pipe->spec->ext;

	memset(on, 0, Max(di->nderive, 1) * sizeof(bool));
	for (int d = 0; d < x->ndims; d++)
		for (int k = 0; k < x->dim[d].nkeys; k++)
			if (sift_agg_xdim_key_is_col(&x->dim[d], k))
				mark_slot(di, on, pipe->fslot[d][k]);
	foreach_node(Var, v, vars_of(join_exprs(x)))
		mark_slot(di, on, pipe->rslot[v->varattno - 1]);
	for (int i = 0; i < pipe->spec->nfcols; i++)
		if (pipe->arg_slot[sift_agg_spec_fvec(pipe->spec) + i] >= 0)
			mark_slot(di, on, pipe->arg_slot[sift_agg_spec_fvec(pipe->spec) + i]);
	for (int k = di->nderive - 1; k >= 0; k--)
		for (int c = 0; on[k] && c < di->nin[k]; c++)
			mark_slot(di, on, di->in[k][c]);
}

/* the first column of the row whose read raised that the keys of dimension d read (-1: none): PostgreSQL computes them for the pairs that reach the dimension */
static int
key_raising(const SiftAggPipe *pipe, const SiftUnDeriveIns *di, int d, ErrorData *const *read)
{
	const SiftAggXDim *xd = &pipe->spec->ext->dim[d];
	int			col = -1;

	for (int k = 0; col < 0 && k < xd->nkeys; k++)
		col = sift_agg_xdim_key_is_col(xd, k) ? slot_raising(di, pipe->fslot[d][k], read) : vars_raising(pipe, di, list_nth(pipe->spec->ext->kexpr, xd->kx[k] - 1), read);
	return col;
}

static void
join_reads(const SiftAggPipe *pipe, const SiftUnDeriveIns *di, ErrorData *const *read, SiftAggPipeGate *g)
{
	const SiftAggExt *x = pipe->spec->ext;
	int			col;

	if (x->series.lo > 0 && (col = vars_raising(pipe, di, list_make2(list_nth(x->kexpr, x->series.lo - 1), list_nth(x->kexpr, x->series.hi - 1)), read)) >= 0)
		sift_error_throw(read[col]);
	for (int d = 0; d < x->ndims; d++)
		g->key_col[d] = key_raising(pipe, di, d, read) + 1;
	for (int d = -1; d < x->ndims; d++)
		g->first[d + 1] = first_read(pipe, di, d < 0 ? x->resid : x->on[d], read, &g->first_col[d + 1]);
}

SiftAggPipeGate
sift_un_late_row_gate(const SiftAggPipe *pipe, const SiftUnDeriveIns *di, ErrorData *const *read, const bool *lazy, bool *on, bool *lazy_out)
{
	SiftAggPipeGate g = {.raise = raise_read,.raise_arg = read,.derive_on = on};

	join_on(pipe, di, on);
	join_reads(pipe, di, read, &g);
	sift_un_derive_clear(di, read, on);
	g.groups_col = groups_raising(pipe, di, read, lazy, lazy_out);
	g.raise_groups = g.groups_col >= 0;
	if (!g.raise_groups)
		g.filter_col = filter_raising(pipe, di, read);
	return g;
}

static SiftAggPipeGate
sift_un_late_pair_gate(const SiftAggPipe *pipe, const SiftAggXElem *e, const SiftUnDeriveIns *di, bool *on, bool *off)
{
	int			j = 0;

	for (int k = 0; k < di->nderive; k++)
	{
		on[k] = true;
		for (int c = 0; on[k] && c < di->nin[k]; c++)
			on[k] = slot_holds(e, di, on, di->in[k][c], k);
	}
	foreach_ptr(Expr, jx, pipe->spec->ext->jexpr)
	{
		off[j] = false;
		foreach_node(Var, v, vars_of(jx))
			off[j] |= !slot_holds(e, di, on, pipe->rslot[v->varattno - 1], di->nderive);
		j++;
	}
	return (SiftAggPipeGate) {.joined_off = off,.derive_on = on};
}

static uint32
first_elem_resid(const SiftAggPipe *pipe)
{
	const SiftAggExt *x = pipe->spec->ext;

	foreach_ptr(Expr, e, x->resid)
		foreach_node(Var, v, vars_of(e))
		{
			const SiftAggCol *c = &x->rcol[v->varattno - 1];

			if (sift_agg_col_is_flag(c) || (!x->elem.semi && c->src == SAGG_SRC_ELEM))
				return (uint32) foreach_current_index(e) + 1;
		}
	return 0;
}

static SiftAggPipeGate
sift_un_late_fn_gate(const SiftAggPipe *pipe, const SiftUnDeriveIns *di, ErrorData *const *read, ErrorData *err, SiftUnFnAt at, int stage, bool *on)
{
	ErrorData **all = palloc0((di->ncols + 1) * sizeof(ErrorData *));
	SiftAggPipeGate g;
	const int	eff_stage = stage >= 0 ? stage : pipe->spec->ext->td_after;

	if (read != NULL)
		memcpy(all, read, di->ncols * sizeof(ErrorData *));
	all[di->ncols] = at == SIFT_UN_FN_JOIN ? err : NULL;
	g = sift_un_late_row_gate(pipe, di, all, NULL, on, NULL);
	all[di->ncols] = err;
	if (at == SIFT_UN_FN_EXISTS &&
		(pipe->spec->ext->elem.semi ? pipe->spec->ext->nmain < pipe->spec->ext->ndims : eff_stage < pipe->spec->ext->nmain))
	{
		g.exists_err = err;
		g.exists_stage = eff_stage;
	}
	else if (at == SIFT_UN_FN_EXISTS && pipe->spec->ext->resid != NIL)
	{
		const uint32 pos = pipe->spec->ext->elem.semi ? 1 : first_elem_resid(pipe);

		if (pos > 0 && (g.first[0] == 0 || pos <= g.first[0]))
		{
			g.first[0] = pos;
			g.first_col[0] = di->ncols;
		}
	}
	if (at != SIFT_UN_FN_GROUPS)
		g.late_row = err;
	else if (!g.raise_groups)
	{
		g.groups_col = di->ncols;
		g.raise_groups = true;
	}
	return g;
}

bool
sift_un_fn_late(const SiftAggExt *x)
{
	if (x->elem.semi)
		return true;
	for (int d = 0; d < x->ndims; d++)
		if (!sift_star_preserves_dim(x->dim[d].mode))
			return true;
	return false;
}

static inline double
cell_f64(const SiftVec *v, bool f64, uint32 r)
{
	return f64 ? ((const double *) v->data)[r] : (double) ((const int64 *) v->data)[r];
}

void
sift_un_emit_arith_pairs(const SiftUnEmit *em, int k, uint32 m)
{
	const SiftAggDerive *d = &em->spec->derive[k];
	const SiftUnArith *ar = &em->arith[k];
	const int	slot = em->ncols + em->nel + k;
	double	   *out = em->out_data[slot];
	uint64	   *valid = em->out_valid[slot];
	double		kconst;

	memcpy(&kconst, &d->aux, sizeof(kconst));
	memset(valid, 0, SIFT_VEC_WORDS * sizeof(uint64));
	for (uint32 r = 0; r < m; r++)
	{
		double		st[SIFT_ARITH_MAX_STACK];
		int			sp = 0;
		bool		ok = (em->obs->mask[r >> 6] >> (r & 63)) & 1;

		for (int c = 0; c < ar->nin && ok; c++)
			ok = em->out[ar->in[c]]->all_valid || ((em->out[ar->in[c]]->valid[r >> 6] >> (r & 63)) & 1);
		if (!ok)
			continue;
		for (int t = 0;; t++)
		{
			const uint8 tok = (uint8) ((uint64) d->cval[t / 8] >> (8 * (t % 8)));

			if (tok == 0)
				break;
			if (tok >= SIFT_ARITH_COL && tok < SIFT_ARITH_CONST)
				st[sp++] = cell_f64(em->out[ar->in[tok - SIFT_ARITH_COL]], ar->f64[tok - SIFT_ARITH_COL], r);
			else if (tok == SIFT_ARITH_CONST)
				st[sp++] = kconst;
			else
			{
				const double b = st[--sp],
							a = st[--sp];

				st[sp++] = tok == SIFT_ARITH_ADD ? sift_f8_add(SIFT_NAN_PL8, a, b) : tok == SIFT_ARITH_SUB ? float8_mi(a, b) : float8_mul(a, b);
			}
		}
		out[r] = st[0];
		valid[r >> 6] |= UINT64CONST(1) << (r & 63);
	}
	em->outv[slot] = (SiftVec) {.data = out,.valid = valid,.len = (uint16) m,.all_valid = false,.dense = true,.type = SVEC_F64};
}

void
sift_un_emit_pg_pairs(const SiftUnEmit *em, int k)
{
	const SiftVec *in[SIFT_AGG_MAX_COLS];
	const int	nin = em->pg[k]->nin;

	for (int c = 0; c < nin; c++)
		in[c] = em->out[em->pgslot[k][c]];
	sift_agg_pgexpr_derive(em->pg[k], in, em->obs, &em->pgout[k]);
	em->out[em->ncols + em->nel + k] = &em->pgout[k].vec;
}

void
sift_un_emit_row_numbers(const SiftUnEmit *em, uint32 m)
{
	int64	   *rows = em->out_data[em->row_slot];

	for (uint32 i = 0; i < m; i++)
		rows[i] = em->pidx[i];
	memset(em->out_valid[em->row_slot], 0xff, SIFT_VEC_WORDS * sizeof(uint64));
	em->outv[em->row_slot] = (SiftVec) {.data = rows,.valid = em->out_valid[em->row_slot],.len = (uint16) m,.all_valid = true,.dense = true,.type = SVEC_I64};
}

void
sift_un_emit_derive_pairs(const SiftUnEmit *em, uint32 m)
{
	const SiftBatchSel pairs = *em->obs;
	const bool *on = em->pipe->gate->derive_on;

	for (int k = 0; k < em->spec->nderive; k++)
	{
		*em->obs = on == NULL || on[k] ? pairs : (SiftBatchSel) {.n_raw = pairs.n_raw};
		if (em->spec->derive[k].kind == SVD_PG_EXPR)
			sift_un_emit_pg_pairs(em, k);
		else
			sift_un_emit_arith_pairs(em, k, m);
	}
	*em->obs = pairs;
}

SiftUnDeriveIns
sift_un_emit_derive_ins(const SiftUnEmit *em)
{
	SiftUnDeriveIns di = {.ncols = em->ncols,.nel = em->nel,.nderive = em->spec->nderive};

	for (int k = 0; k < di.nderive; k++)
	{
		const bool	pg = em->spec->derive[k].kind == SVD_PG_EXPR;

		di.nin[k] = pg ? em->pg[k]->nin : em->arith[k].nin;
		di.in[k] = pg ? em->pgslot[k] : em->arith[k].in;
	}
	return di;
}

void
sift_un_emit_gather_fact(const SiftUnEmit *em, const SiftVec *fact, uint32 m)
{
	SiftBatchSel *bs = em->obs;

	bs_set_all(bs, m);
	for (int i = 0; i < em->ncols; i++)
	{
		sift_vec_gather(em->out[i], em->out_valid[i], em->out_data[i], &fact[i], em->pidx, m);
		sift_vec_gather_nan(em->out[i], em->out_nan[i], &fact[i], em->pidx, m);
		if (em->nan_refused[i])
			sift_agg_refuse_nan(em->out[i], bs);
	}
}

void
sift_un_emit_pairs(const SiftUnEmit *em, const SiftVec *fact, const SiftVec *elems, uint32 m)
{
	const int	flag_base = em->ncols + em->nel + em->spec->nderive;

	sift_un_emit_gather_fact(em, fact, m);
	for (int c = 0; c < em->nel; c++)
		if (em->eused[c])
			sift_vec_gather(em->out[em->ncols + c], em->out_valid[em->ncols + c], em->out_data[em->ncols + c], &elems[c], em->eidx, m);
	for (int k = 0; k < em->ntests; k++)
		if (em->flag_used[k])
			sift_vec_gather(em->out[flag_base + k], em->out_valid[flag_base + k], em->out_data[flag_base + k], &em->flagv[k], em->pidx, m);
	sift_un_emit_derive_pairs(em, m);
	if (em->row_slot >= 0)
		sift_un_emit_row_numbers(em, m);
	if (em->tid_slot >= 0)
		sift_vec_gather(em->out[em->tid_slot], em->out_valid[em->tid_slot], em->out_data[em->tid_slot], em->tidv, em->pidx, m);
	if (em->obs->n_active > 0)
		sift_agg_pipe_run(em->pipe, em->out, em->obs);
}

static void
emit_cells_common(const SiftUnEmit *em, const SiftVec *ev, const uint64 *keep, const AggAcc *acc, int dist_agg, SiftVec *dist_arg, uint32 m)
{
	SiftBatchSel *bs = em->obs;

	for (uint32 i = 0; i < m; i++)
		em->eidx[i] = i;
	for (int c = 0; c < em->nel; c++)
		if (em->eused[c])
			sift_vec_gather(em->out[em->ncols + c], em->out_valid[em->ncols + c], em->out_data[em->ncols + c], &ev[c], em->eidx, m);
	*bs = (SiftBatchSel) {.n_raw = (uint16) m};
	for (uint32 w = 0; w < (m + 63) / 64; w++)
		bs->n_active += (uint16) sift_pc64(bs->mask[w] = keep[w]);
	bs->all_active = bs->n_active == m;
	sift_un_emit_derive_pairs(em, m);
	if (bs->n_active == 0)
		return;
	if (dist_arg != NULL)
		sift_agg_pipe_dist_cells(em->pipe, dist_agg, em->out, bs, dist_arg);
	else
		sift_agg_pipe_cells(em->pipe, em->out, bs, acc);
}

void
sift_un_emit_cells(const SiftUnEmit *em, const SiftVec *ev, const uint64 *keep, const AggAcc *acc, uint32 m)
{
	emit_cells_common(em, ev, keep, acc, 0, NULL, m);
}

typedef struct GatedPair
{
	const SiftUnEmit *em;
	const SiftVec *fact;
	const SiftVec *ev;
} GatedPair;

static void
gated_pair(void *arg)
{
	const GatedPair *gp = arg;

	sift_un_emit_pairs(gp->em, gp->fact, gp->ev, 1);
}

static void
emit_gated(const SiftUnEmit *em, const SiftVec *fact, const SiftVec *ev, const SiftAggPipeGate *g)
{
	GatedPair	gp = {em, fact, ev};

	sift_agg_pipe_gated(em->pipe, g, gated_pair, &gp);
}

void
sift_un_emit_late_row_stage(const SiftUnEmit *em, const SiftVec *fact, const SiftVec *ev, uint32 row, ErrorData *const *read, ErrorData *err, SiftUnFnAt at, int stage)
{
	const SiftUnDeriveIns di = sift_un_emit_derive_ins(em);
	bool		on[SIFT_AGG_MAX_DERIVE];
	const SiftAggPipeGate g = sift_un_late_fn_gate(em->pipe, &di, read, err, at, stage, on);

	em->pidx[0] = row;
	em->eidx[0] = SIFT_GATHER_NONE;
	emit_gated(em, fact, ev, &g);
}

void
sift_un_emit_late_row(const SiftUnEmit *em, const SiftVec *fact, const SiftVec *ev, uint32 row, ErrorData *const *read, ErrorData *err, SiftUnFnAt at)
{
	sift_un_emit_late_row_stage(em, fact, ev, row, read, err, at, -1);
}

typedef struct LatePair
{
	const SiftUnEmit *em;
	uint32		member;
	ErrorData  *err;
} LatePair;

static void
reach_late(void *arg, const SiftBatchSel *bs, SiftVec *const *keyvec, SiftVec *const *argvec)
{
	const LatePair *lp = arg;

	if (bs->n_active == 0)
		return;
	sift_agg_late_probe_check(lp->em->probe, lp->em->econtext, lp->member, lp->err);
	if (lp->em->pipe->sink != NULL)
		lp->em->pipe->sink(lp->em->pipe->sink_arg, bs, keyvec, argvec);
	else
		sift_agg_group_update(lp->em->pipe->group, bs, keyvec, argvec);
}

static void
emit_late_pair(const SiftUnEmit *em, const SiftVec *fact, const SiftVec *ev, uint32 row, uint32 k, ErrorData *err)
{
	const SiftAggPipeGate *outer = em->pipe->gate;
	SiftUnDeriveIns di = sift_un_emit_derive_ins(em);
	LatePair	lp = {em, k, err};
	ErrorData  *read[SIFT_AGG_MAX_COLS + 1] = {0};
	bool		on[SIFT_AGG_MAX_DERIVE];
	bool	   *off = palloc(Max(em->pipe->njoined, 1) * sizeof(bool));
	SiftAggPipeGate g = sift_un_late_pair_gate(em->pipe, &em->x->elem, &di, on, off);

	for (int j = 0; outer->derive_on != NULL && j < di.nderive; j++)
		on[j] &= outer->derive_on[j];
	if (outer->raise != NULL)
	{
		Assert(outer->raise == raise_read);
		memcpy(read, outer->raise_arg, di.ncols * sizeof(ErrorData *));
		g = *outer;
		g.derive_on = on;
	}
	else
	{
		g.reach = reach_late;
		g.reach_arg = &lp;
	}
	if (em->x->late_joined)
	{
		read[di.ncols] = err;
		di.late_elem = &em->x->elem;
		g.raise = raise_read;
		g.raise_arg = read;
		join_reads(em->pipe, &di, read, &g);
	}
	em->pidx[0] = row;
	em->eidx[0] = k;
	emit_gated(em, fact, ev, &g);
	pfree(off);
}

uint32
sift_un_emit_chunk(const SiftUnEmit *em, const SiftVec *fact, const SiftVec *ev, const uint64 *keep, uint32 nel, uint32 row, ErrorData *const *late)
{
	uint32		m = 0;

	for (uint32 k = 0; k < nel; k++)
		if (late != NULL && late[k] != NULL)
		{
			if (m > 0)
				sift_un_emit_pairs(em, fact, ev, m);
			m = 0;
			emit_late_pair(em, fact, ev, row, k, late[k]);
		}
		else if (keep == NULL || ((keep[k >> 6] >> (k & 63)) & 1))
		{
			em->pidx[m] = row;
			em->eidx[m++] = k;
			if (m == SIFT_UN_BATCH)
			{
				sift_un_emit_pairs(em, fact, ev, m);
				m = 0;
			}
		}
	if (m > 0)
		sift_un_emit_pairs(em, fact, ev, m);
	return sift_unnest_count_bits(keep, 0, nel);
}

static void
pair_buf_init(SiftUnPairBuf *buf, const SiftUnEmit *em)
{
	MemoryContext old;

	buf->cx = sift_mem_allocset_create(GetMemoryChunkContext(em->pipe), "sift unnest pair buf");
	buf->str_cx = sift_mem_allocset_create(buf->cx, "sift unnest pair buf strings");
	buf->nel = em->nel;
	buf->n = 0;
	old = MemoryContextSwitchTo(buf->cx);
	for (int c = 0; c < em->nel; c++)
	{
		const SiftVecType t = em->pipe->type[em->ncols + c];
		const size_t w = sift_gather_width(t);

		buf->data[c] = MemoryContextAllocAligned(buf->cx, SIFT_UN_BATCH * w + SIFT_VEC_PAD, SIFT_VEC_ALIGN, MCXT_ALLOC_ZERO);
		buf->valid[c] = MemoryContextAllocZero(buf->cx, SIFT_VEC_WORDS * sizeof(uint64));
		buf->typid[c] = em->spec->ext->elem.col_type[c];
		if (t == SVEC_DATUM)
			get_typlenbyval(buf->typid[c], &buf->typlen[c], &buf->typbyval[c]);
		buf->ev[c] = (SiftVec) {.data = buf->data[c],.valid = buf->valid[c],.all_valid = false,.dense = true,.type = t,
			.typid = t == SVEC_DATUM ? buf->typid[c] : InvalidOid,.typlen = buf->typlen[c],.typbyval = buf->typbyval[c]};
	}
	MemoryContextSwitchTo(old);
	buf->init = true;
}

void
sift_un_pair_buf_free(SiftUnPairBuf *buf)
{
	if (!buf->init)
		return;
	MemoryContextDelete(buf->cx);
	*buf = (SiftUnPairBuf) {0};
}

void
sift_un_pair_buf_flush(SiftUnPairBuf *buf, const SiftUnEmit *em, const SiftVec *fact)
{
	if (!buf->init || buf->n == 0)
		return;
	memcpy(em->pidx, buf->pidx, buf->n * sizeof(uint32));
	memcpy(em->eidx, buf->eidx, buf->n * sizeof(uint32));
	for (int c = 0; c < buf->nel; c++)
		buf->ev[c].len = (uint16) buf->n;
	sift_un_emit_pairs(em, fact, buf->ev, buf->n);
	buf->n = 0;
	for (int c = 0; c < buf->nel; c++)
		memset(buf->valid[c], 0, SIFT_VEC_WORDS * sizeof(uint64));
	MemoryContextReset(buf->str_cx);
}

void
sift_un_pair_buf_push(SiftUnPairBuf *buf, const SiftUnEmit *em, const SiftVec *fact, const SiftVec *ev, uint32 row, uint32 k)
{
	uint32		dst;

	if (!buf->init)
		pair_buf_init(buf, em);
	if (buf->n == SIFT_UN_BATCH)
		sift_un_pair_buf_flush(buf, em, fact);
	dst = buf->n++;
	buf->pidx[dst] = row;
	if (k == SIFT_GATHER_NONE)
	{
		buf->eidx[dst] = SIFT_GATHER_NONE;
		return;
	}
	buf->eidx[dst] = dst;
	for (int c = 0; c < buf->nel; c++)
	{
		const SiftVec *src = &ev[c];
		const bool	ok = src->all_valid || (src->valid != NULL && ((src->valid[k >> 6] >> (k & 63)) & 1));
		const SiftVecType t = buf->ev[c].type;

		if (!ok)
			continue;
		buf->valid[c][dst >> 6] |= UINT64CONST(1) << (dst & 63);
		if (t == SVEC_STRVIEW)
		{
			SiftStrView sv = ((const SiftStrView *) src->data)[k];

			if (sv.len > 12)
			{
				char	   *copy = MemoryContextAlloc(buf->str_cx, sv.len);

				memcpy(copy, sift_vstr_bytes(&sv), sv.len);
				sv = sift_vstr_make(copy, sv.len);
			}
			((SiftStrView *) buf->data[c])[dst] = sv;
		}
		else if (t == SVEC_DATUM && !buf->typbyval[c])
		{
			MemoryContext old = MemoryContextSwitchTo(buf->str_cx);

			((Datum *) buf->data[c])[dst] = datumCopy(((const Datum *) src->data)[k], false, buf->typlen[c]);
			MemoryContextSwitchTo(old);
		}
		else
		{
			const size_t w = sift_gather_width(t);

			memcpy((char *) buf->data[c] + (size_t) dst * w, (const char *) src->data + (size_t) k * w, w);
		}
	}
}

uint32
sift_un_emit_chunk_batched(SiftUnPairBuf *buf, const SiftUnEmit *em, const SiftVec *fact, const SiftVec *ev, const uint64 *keep, uint32 nel, uint32 row, ErrorData *const *late)
{
	for (uint32 k = 0; k < nel; k++)
		if (late != NULL && late[k] != NULL)
		{
			sift_un_pair_buf_flush(buf, em, fact);
			emit_late_pair(em, fact, ev, row, k, late[k]);
		}
		else if (keep == NULL || ((keep[k >> 6] >> (k & 63)) & 1))
			sift_un_pair_buf_push(buf, em, fact, ev, row, k);
	return sift_unnest_count_bits(keep, 0, nel);
}
