/*
 * agg/unnest/pairs.c - the pairs of agg/unnest/pairs.h.
 */
/* check-memory: allow-allocs every array here follows the columns of one statement, not the rows of the table */
#include "postgres.h"

#include <stdalign.h>

#include "optimizer/optimizer.h"

#include "agg/engine.h"
#include "agg/unnest/jsonb.h"
#include "agg/unnest/pairs.h"
#include "agg/vexpr/vexpr.h"

#define SIFT_UN_SLOTS	(SIFT_VEXPR_MAX_REGS + SIFT_UN_ELEMS_MAX)

struct SiftUnPairs
{
	SiftAggPipe *pipe;
	int			ncols;
	int			nel;
	uint32		eused;
	SiftBatchSel bs;
	uint32		pidx[SIFT_VEC_LEN];
	uint32		eidx[SIFT_VEC_LEN];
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
		p->out_data[s] = MemoryContextAllocAligned(cx, SIFT_VEC_LEN * sift_gather_width(pipe->type[s]) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0);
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

void
sift_un_pairs_emit(SiftUnPairs *p, const SiftVec *fact, const SiftVec *elems, uint32 m)
{
	SiftBatchSel *bs = &p->bs;

	for (int i = 0; i < p->ncols; i++)
		sift_vec_gather(p->out[i], p->out_valid[i], p->out_data[i], &fact[i], p->pidx, m);
	for (int c = 0; c < p->nel; c++)
		if ((p->eused >> c) & 1)
			sift_vec_gather(p->out[p->ncols + c], p->out_valid[p->ncols + c], p->out_data[p->ncols + c], &elems[c], p->eidx, m);
	memset(bs->mask, 0, sizeof(bs->mask));
	for (uint32 i = 0; i < m; i++)
		bs->mask[i >> 6] |= UINT64CONST(1) << (i & 63);
	bs->n_raw = bs->n_active = (uint16) m;
	bs->all_active = true;
	bs->has_sel = false;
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
	const bool	elem = slot >= di->ncols && slot < di->ncols + di->nel;
	int			col = elem ? (read[di->ncols] != NULL ? di->ncols : -1) : slot >= 0 && slot < di->ncols && read[slot] != NULL ? slot : -1;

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
	ThrowErrorData(((ErrorData *const *) arg)[col]);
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

/*
 * the first column of the row whose read raised that a key or an aggregate of the groups, an expression of the joined rows or the row of a row Top-N reads (-1: none): PostgreSQL computes them for
 * each pair that reaches them
 */
static int
groups_raising(const SiftAggPipe *pipe, const SiftUnDeriveIns *di, ErrorData *const *read)
{
	const SiftAggSpec *spec = pipe->spec;
	int			col = vars_raising(pipe, di, spec->ext->jexpr, read);

	for (int k = 0; col < 0 && k < spec->nkeys; k++)
		col = slot_raising(di, pipe->key_slot[k], read);
	for (int j = 0; col < 0 && j < sift_agg_spec_nvec(spec); j++)
		col = pipe->arg_slot[j] >= 0 ? slot_raising(di, pipe->arg_slot[j], read) : -1;
	for (int c = 0; col < 0 && pipe->rows != NULL && c < di->ncols; c++)
		col = read[c] != NULL ? c : -1;
	return col;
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

SiftAggPipeGate
sift_un_late_row_gate(const SiftAggPipe *pipe, const SiftUnDeriveIns *di, ErrorData *const *read, bool *on)
{
	const SiftAggExt *x = pipe->spec->ext;
	SiftAggPipeGate g = {.raise = raise_read,.raise_arg = read,.derive_on = on};
	int			col;

	join_on(pipe, di, on);
	if (x->series.lo > 0 && (col = vars_raising(pipe, di, list_make2(list_nth(x->kexpr, x->series.lo - 1), list_nth(x->kexpr, x->series.hi - 1)), read)) >= 0)
		ThrowErrorData(read[col]);
	for (int d = 0; d < x->ndims; d++)
		g.key_col[d] = key_raising(pipe, di, d, read) + 1;
	sift_un_derive_clear(di, read, on);
	g.groups_col = groups_raising(pipe, di, read);
	g.raise_groups = g.groups_col >= 0;
	for (int d = -1; d < x->ndims; d++)
		g.first[d + 1] = first_read(pipe, di, d < 0 ? x->resid : x->on[d], read, &g.first_col[d + 1]);
	return g;
}

SiftAggPipeGate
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

SiftAggPipeGate
sift_un_late_fn_gate(const SiftAggPipe *pipe, const SiftUnDeriveIns *di, ErrorData *const *read, ErrorData *err, SiftUnFnAt at, bool *on)
{
	ErrorData **all = palloc0((di->ncols + 1) * sizeof(ErrorData *));
	SiftAggPipeGate g;

	if (read != NULL)
		memcpy(all, read, di->ncols * sizeof(ErrorData *));
	all[di->ncols] = at == SIFT_UN_FN_JOIN ? err : NULL;
	g = sift_un_late_row_gate(pipe, di, all, on);
	all[di->ncols] = err;
	if (at == SIFT_UN_FN_EXISTS && pipe->spec->ext->elem.semi && pipe->spec->ext->nmain < pipe->spec->ext->ndims)
		g.exists_err = err;
	else if (at == SIFT_UN_FN_EXISTS && pipe->spec->ext->resid != NIL)
	{
		g.first[0] = 1;
		g.first_col[0] = di->ncols;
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
	bool		late = x->elem.semi || x->ndims > 0;

	for (int d = 0; d < x->ndims; d++)
		late &= x->elem.semi || !sift_star_preserves_dim(x->dim[d].mode);
	return late;
}
