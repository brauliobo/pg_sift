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

/* the slot holds the column col of the row, or a derivation that reads it */
static bool
slot_reads(const SiftUnDeriveIns *di, int slot, int col)
{
	const int	k = slot - di->ncols - di->nel;

	for (int c = 0; slot != col && k >= 0 && k < di->nderive && c < di->nin[k]; c++)
		if (slot_reads(di, di->in[k][c], col))
			return true;
	return slot == col;
}

/* the pair of a member whose cast raised holds the slot: no late column of the element e, nor a derivation before below that is not computed for it */
static bool
slot_holds(const SiftAggXElem *e, const SiftUnDeriveIns *di, const bool *on, int slot, int below)
{
	const int	el = slot - di->ncols,
				j = el - di->nel;

	return !(el >= 0 && el < di->nel && sift_agg_elem_late(e, el)) && !(j >= 0 && j < below && !on[j]);
}

/* the pair reached the groups or a condition of the join that reads the value its row's read raised */
static void
raise_row(void *arg, const SiftBatchSel *bs, SiftVec *const *keyvec, SiftVec *const *argvec)
{
	if (bs->n_active > 0)
		ThrowErrorData(arg);
}

/* the Vars of e, over the columns of the pairs (SiftAggExt.rcol) */
static List *
vars_of(const void *e)
{
	return pull_var_clause((Node *) e, PVC_RECURSE_PLACEHOLDERS);
}

static bool
vars_read(const SiftAggPipe *pipe, const SiftUnDeriveIns *di, const void *e, int col)
{
	bool		reads = false;

	foreach_node(Var, v, vars_of(e))
		reads |= slot_reads(di, pipe->rslot[v->varattno - 1], col);
	return reads;
}

/* the place, from 1, of the first of the conditions that reads the column col of the row (0: none) */
static uint8
first_read(const SiftAggPipe *pipe, const SiftUnDeriveIns *di, List *conds, int col)
{
	foreach_ptr(Expr, e, conds)
		if (vars_read(pipe, di, e, col))
			return (uint8) (foreach_current_index(e) + 1);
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

/* a key or an aggregate of the groups, an expression of the joined rows or the row of a row Top-N reads the column col of the row: PostgreSQL computes it for each pair that reaches them */
static bool
groups_read(const SiftAggPipe *pipe, const SiftUnDeriveIns *di, int col)
{
	const SiftAggSpec *spec = pipe->spec;
	bool		reads = pipe->rows != NULL || vars_read(pipe, di, spec->ext->jexpr, col);

	for (int k = 0; !reads && k < spec->nkeys; k++)
		reads = slot_reads(di, pipe->key_slot[k], col);
	for (int j = 0; !reads && j < sift_agg_spec_nvec(spec); j++)
		reads = pipe->arg_slot[j] >= 0 && slot_reads(di, pipe->arg_slot[j], col);
	return reads;
}

void
sift_un_derive_clear(const SiftUnDeriveIns *di, int col, bool *on)
{
	for (int k = 0; k < di->nderive; k++)
		on[k] &= !slot_reads(di, di->ncols + di->nel + k, col);
}

SiftAggPipeGate
sift_un_late_row_gate(const SiftAggPipe *pipe, const SiftUnDeriveIns *di, ErrorData *err, int col, bool *on)
{
	const SiftAggExt *x = pipe->spec->ext;
	SiftAggPipeGate g = {.late_row = err,.derive_on = on};

	memset(on, 0, Max(di->nderive, 1) * sizeof(bool));
	for (int d = 0; d < x->ndims; d++)
		for (int k = 0; k < x->dim[d].nkeys; k++)
			if (sift_agg_xdim_key_is_col(&x->dim[d], k))
			{
				if (col >= 0 && slot_reads(di, pipe->fslot[d][k], col))
					ThrowErrorData(err);
				mark_slot(di, on, pipe->fslot[d][k]);
			}
	foreach_node(Var, v, vars_of(join_exprs(x)))
		mark_slot(di, on, pipe->rslot[v->varattno - 1]);
	for (int k = di->nderive - 1; k >= 0; k--)
		for (int c = 0; on[k] && c < di->nin[k]; c++)
			mark_slot(di, on, di->in[k][c]);
	if (col < 0)
		return g;
	if (vars_read(pipe, di, x->kexpr, col))
		ThrowErrorData(err);
	sift_un_derive_clear(di, col, on);
	g = (SiftAggPipeGate) {.reach = raise_row,.reach_arg = err,.raising = true,.derive_on = on,.raise_groups = groups_read(pipe, di, col)};
	for (int d = -1; d < x->ndims; d++)
		g.first[d + 1] = first_read(pipe, di, d < 0 ? x->resid : x->on[d], col);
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
