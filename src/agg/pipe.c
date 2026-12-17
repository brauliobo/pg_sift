/*
 * agg/pipe.c - the batches of the fact side through the dimensions of a star join to the groups (agg/pipe.h).
 */
/* check-memory: allow-allocs every array here follows the slots of one statement, not the rows of the table */
#include "postgres.h"
#include <stdalign.h>
#include "catalog/pg_type_d.h"
#include "miscadmin.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"
#include "utils/lsyscache.h"

#include "agg/datum.h"
#include "agg/filter/pg.h"
#include "agg/gather.h"
#include "agg/group/int.h"
#include "agg/expr/pg.h"
#include "agg/join/found.h"
#include "agg/join/series.h"
#include "agg/pg_exec.h"
#include "agg/pipe.h"
#include "agg/topn/rows.h"
#include "core/errctx.h"
#include "core/popcount.h"

/* A key the probing side computes: the expression over the columns rcol[col[0 ..]], whose vector comes out of PostgreSQL's evaluator before the dimension is probed */
struct SiftAggKeyExpr
{
	SiftAggPgExpr *x;
	int			nin;
	int			col[SIFT_AGG_MAX_COLS];
	SiftVxOut	out;
};

struct SiftAggPipeBatch
{
	SiftVec    *vec;			/* [nslots] */
	uint64	   *valid;			/* [nslots * SIFT_VEC_WORDS] */
	uint64	   *nan;			/* [nslots * SIFT_VEC_WORDS] the NaN rows of the numeric slots that have any */
	char	  **data;			/* [nslots] the values of the slots this batch owns */
	uint16		root_idx[SIFT_VEC_LEN]; /* row of lvl[0] each row came from, when pre_mask != 0 */
	SiftBatchSel own;
	SiftBatchSel *bs;
};

static const SiftAggPipeGate no_gate = {0};

/* the virtual attribute of a Var of the expression is the 1-based place of its column in x->rcol: the inputs of the evaluator are those the expression reads */
SiftAggKeyExpr *
sift_agg_key_expr_new(MemoryContext cx, PlanState *ps, const SiftAggExt *x, Expr *e)
{
	SiftAggKeyExpr *ke = MemoryContextAllocZero(cx, sizeof(SiftAggKeyExpr));
	SiftAggPgIn	pin[SIFT_AGG_MAX_COLS];
	List	   *vars;

	SIFT_INVARIANT(sift_agg_pgexpr_vars(e, SIFT_AGG_PGX_RELID, 0, &vars), "a key of the join is an expression of at most %d columns", SIFT_AGG_MAX_COLS);
	ke->nin = list_length(vars);
	for (int j = 0; j < ke->nin; j++)
	{
		const SiftAggCol *c = &x->rcol[((const Var *) list_nth(vars, j))->varattno - 1];

		ke->col[j] = (int) (c - x->rcol);
		pin[j] = (SiftAggPgIn) {.typid = c->typid,.scale = c->scale};
	}
	ke->x = sift_agg_pgexpr_open(cx, ps, sift_agg_pgexpr_renumber(e, SIFT_AGG_PGX_RELID, 0, vars), ke->nin, pin);
	ke->x->restype = getBaseType(exprType((Node *) e));
	sift_vx_out_init(&ke->out, cx);
	return ke;
}

void sift_agg_key_expr_reset(SiftAggKeyExpr *ke) { if (ke != NULL) sift_agg_pgexpr_reset_cache(ke->x); }

/* expression j of the joined rows: the one the node opened when it runs a sub-plan (agg/pg_exec.h), else one of the pipe */
static SiftAggKeyExpr *
joined_expr(SiftAggPipe *p, int j)
{
	const SiftAggExec *e = p->spec->exec;

	if (e != NULL && e->joined != NULL && e->joined[j] != NULL)
		return e->joined[j];
	return sift_agg_key_expr_new(p->cx, NULL, p->spec->ext, list_nth(p->spec->ext->jexpr, j));
}

/* 1 + the last dimension condition e of the join reads (0: none); one that reads the element after them all, as PostgreSQL joins the lateral relation as late as it can (cond_level) */
static int
cond_dims(const SiftAggExt *x, const Expr *e)
{
	int			n = 0;

	foreach_node(Var, v, pull_var_clause((Node *) e, PVC_RECURSE_PLACEHOLDERS))
	{
		const SiftAggCol *c = &x->rcol[v->varattno - 1];

		n = Max(n, c->src == SAGG_SRC_ELEM ? x->ndims : c->src == SAGG_SRC_DIM ? c->dim + 1 : 0);
	}
	return n;
}

/* main dimensions traversed by stage()/finish(): test_dims (>= nmain) are probed per element in unnest/test.c, not by the pipe */
static inline int pipe_stop_dim(const SiftAggPipe *p) { return p->spec->ext != NULL && !p->spec->ext->elem.semi ? p->spec->ext->nmain : p->ndims; }

/* SiftAggPipe.resid_below: the conditions of the join run in the order of the joins PostgreSQL tests them at (sift_agg_join_seed_resid) */
static void
resid_levels(SiftAggPipe *p, const SiftAggExt *x)
{
	const int	nd = pipe_stop_dim(p);

	for (int d = 0; d < nd; d++)
		if (sift_star_preserves_dim(x->dim[d].mode))
			return;
	for (int d = 0; d < nd; d++)
		foreach_ptr(Expr, e, x->resid)
		{
			if (cond_dims(x, e) > d)
				break;
			p->resid_below[d]++;
		}
}

SiftAggPipe *
sift_agg_pipe_new(MemoryContext cx, const SiftAggSpec *spec, SiftAggGroup *group, SiftAggRows *rows, int nfact, const SiftVecType *ftype)
{
	SiftAggPipe *p = MemoryContextAllocZero(cx, sizeof(SiftAggPipe));
	const SiftAggExt *x = spec->ext;
	int			at = nfact;

	p->cx = cx;
	p->spec = spec;
	p->group = group;
	p->rows = rows;
	p->nfact = nfact;
	p->ndims = x != NULL ? x->ndims : 0;
	p->pay_slot[SIFT_AGG_SERIES_DIM] = at;
	at += x != NULL && x->series.lo > 0;
	for (int d = 0; d < p->ndims; d++)
	{
		p->pay_slot[d] = at;
		at += x->dim[d].npay;
		p->nparts[d] = 1;
	}
	p->pay_slot[SIFT_AGG_JOINED_DIM] = at;
	p->njoined = x != NULL ? list_length(x->jexpr) : 0;
	p->row_jexpr = x != NULL && x->jexpr_row;
	p->nslots = at + p->njoined;
	p->type = MemoryContextAlloc(cx, p->nslots * sizeof(SiftVecType));
	p->typlen = MemoryContextAllocZero(cx, p->nslots * sizeof(int16));
	p->typbyval = MemoryContextAllocZero(cx, p->nslots * sizeof(bool));
	for (int i = 0; i < nfact; i++)
		p->type[i] = ftype[i];
	if (x != NULL && x->series.lo > 0)
	{
		p->type[p->pay_slot[SIFT_AGG_SERIES_DIM]] = SVEC_I64;
		p->series_lo = sift_agg_key_expr_new(cx, NULL, x, list_nth(x->kexpr, x->series.lo - 1));
		p->series_hi = sift_agg_key_expr_new(cx, NULL, x, list_nth(x->kexpr, x->series.hi - 1));
		p->series_row = MemoryContextAlloc(cx, SIFT_VEC_LEN * sizeof(uint32));
	}
	for (int d = 0; d < p->ndims; d++)
		for (int c = 0; c < x->dim[d].npay; c++)
		{
			const Oid	typid = x->dim[d].ptype[c];
			const SiftAggClass cls = sift_agg_class(typid);

			const int	s = p->pay_slot[d] + c;

			p->type[s] = !sift_agg_type_native(typid) ? SVEC_DATUM : cls == SAGG_C_F64 ? SVEC_F64 : cls == SAGG_C_TEXT ? SVEC_STRVIEW : SVEC_I64;
			if (p->type[s] == SVEC_DATUM)
				get_typlenbyval(typid, &p->typlen[s], &p->typbyval[s]);
		}
	p->joined = MemoryContextAlloc(cx, Max(p->njoined, 1) * sizeof(SiftAggKeyExpr *));
	if (p->row_jexpr && p->njoined > 0)
		p->joined_valid = MemoryContextAlloc(cx, p->njoined * sizeof(bool));
	for (int j = 0; j < p->njoined; j++)
	{
		const int	s = p->pay_slot[SIFT_AGG_JOINED_DIM] + j;

		p->joined[j] = joined_expr(p, j);
		const Oid	restype = p->joined[j]->x->restype;

		p->type[s] = sift_agg_type_native(restype) ? sift_agg_result_vec_type(restype) : SVEC_DATUM;
		if (p->type[s] == SVEC_DATUM)
			get_typlenbyval(restype, &p->typlen[s], &p->typbyval[s]);
	}
	p->key_slot = MemoryContextAlloc(cx, Max(spec->nkeys, 1) * sizeof(int));
	p->arg_slot = MemoryContextAlloc(cx, Max(sift_agg_spec_nvec(spec), 1) * sizeof(int));
	p->keyvec = MemoryContextAlloc(cx, Max(spec->nkeys, 1) * sizeof(SiftVec *));
	p->argvec = MemoryContextAlloc(cx, Max(sift_agg_spec_nvec(spec), 1) * sizeof(SiftVec *));
	p->resid = sift_agg_resid_new(cx, x);
	resid_levels(p, x);
	const int	stop_dim = pipe_stop_dim(p);

	for (int d = 0; d < stop_dim; d++)
		for (int k = 0; k < x->dim[d].nkeys; k++)
			if (x->dim[d].kx[k] > 0)
				p->kexpr[d][k] = sift_agg_key_expr_new(cx, NULL, x, list_nth(x->kexpr, x->dim[d].kx[k] - 1));
	p->semi_slot = -1;
	p->pass_dim = stop_dim;
	p->gate = &no_gate;
	p->match = MemoryContextAlloc(cx, SIFT_VEC_LEN * sizeof(uint32));
	p->fact_idx = MemoryContextAlloc(cx, SIFT_VEC_LEN * sizeof(uint16));
	p->dim_row = MemoryContextAlloc(cx, SIFT_VEC_LEN * sizeof(uint32));
	return p;
}

/* the column the vector v of a batch is: argvec[j] is the argument of aggregate j, argvec[naggs + j] its second, then the columns of the COUNT(DISTINCT ..) rows and those of the FILTER clauses */
const SiftAggCol *
sift_agg_vec_col(const SiftAggSpec *spec, int v)
{
	if (v < spec->naggs)
		return sift_agg_kind_reads_column(spec->agg[v].kind) && (!group_is_gen(&spec->agg[v]) || OidIsValid(spec->agg[v].arg.typid)) ? &spec->agg[v].arg : NULL;
	if (v < 2 * spec->naggs)
		return spec->agg[v - spec->naggs].kind == SAGG_ARG_MAX || spec->agg[v - spec->naggs].kind == SAGG_ARG_MIN || (group_is_gen(&spec->agg[v - spec->naggs]) && OidIsValid(spec->agg[v - spec->naggs].arg2.typid)) ? &spec->agg[v - spec->naggs].arg2 : NULL;
	if (v >= sift_agg_spec_fvec(spec))
		return &spec->fcol[v - sift_agg_spec_fvec(spec)];
	for (int j = 0; j < spec->naggs; j++)
		if (v >= sift_agg_agg_xvec(spec, j) && v < sift_agg_agg_xvec(spec, j) + spec->agg[j].nxcols)
			return &spec->agg[j].xcol[v - sift_agg_agg_xvec(spec, j)];
	return NULL;
}

bool sift_agg_key_takes_nan(const SiftAggSpec *spec, int i) { return spec->rows || getBaseType(spec->key[i].typid) == NUMERICOID; }

int
sift_agg_vec_fclause(const SiftAggSpec *spec, int v)
{
	if (v >= sift_agg_spec_fvec(spec))
		return 0;
	if (v < 2 * spec->naggs)
		return spec->agg[v % spec->naggs].fclause;
	for (int j = 0; j < spec->naggs; j++)
		if (v >= sift_agg_agg_xvec(spec, j) && v < sift_agg_agg_xvec(spec, j) + spec->agg[j].nxcols)
			return spec->agg[j].fclause;
	return 0;
}

int sift_agg_pipe_dim_slot(const SiftAggPipe *p, int dim, int pay) { return p->pay_slot[dim] + pay; }

static void *
vec_buffer(MemoryContext cx, SiftVecType t)
{
	return MemoryContextAllocAligned(cx, SIFT_VEC_LEN * sift_gather_width(t) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0);
}

/* a batch that owns the slots from own_from on */
static SiftAggPipeBatch *
batch_new(SiftAggPipe *p, int own_from)
{
	SiftAggPipeBatch *b = MemoryContextAllocAligned(p->cx, sizeof(SiftAggPipeBatch), alignof(SiftAggPipeBatch), MCXT_ALLOC_ZERO);

	b->vec = MemoryContextAllocZero(p->cx, p->nslots * sizeof(SiftVec));
	b->valid = MemoryContextAllocZero(p->cx, (size_t) p->nslots * SIFT_VEC_WORDS * sizeof(uint64));
	b->nan = MemoryContextAllocZero(p->cx, (size_t) p->nslots * SIFT_VEC_WORDS * sizeof(uint64));
	b->data = MemoryContextAllocZero(p->cx, p->nslots * sizeof(char *));
	for (int s = own_from; s < p->nslots; s++)
		b->data[s] = vec_buffer(p->cx, p->type[s]);
	b->bs = &b->own;
	return b;
}

/* the batch of level l: level 0 borrows the fact vectors, the others own every slot they can hold */
static SiftAggPipeBatch *
level_of(SiftAggPipe *p, int l)
{
	if (p->lvl[l] == NULL)
		p->lvl[l] = batch_new(p, l == 0 ? p->nfact : 0);
	return p->lvl[l];
}

void
sift_agg_pipe_take_emit(SiftAggPipe *p, SiftAggBatchFn *emit, void **emit_arg)
{
	p->sink = *emit;
	p->sink_arg = *emit_arg;
	*emit = NULL;
}

SiftAggPipe *
sift_agg_pipe_clone(MemoryContext cx, const SiftAggPipe *p, SiftAggBatchFn sink, void *sink_arg)
{
	SiftAggPipe *c = sift_agg_pipe_new(cx, p->spec, NULL, NULL, p->nfact, p->type);

	c->sink = sink;
	c->sink_arg = sink_arg;
	memcpy(c->dim, p->dim, sizeof(c->dim));
	memcpy(c->found, p->found, sizeof(c->found));
	memcpy(c->found_slot, p->found_slot, sizeof(c->found_slot));
	memcpy(c->nparts, p->nparts, sizeof(c->nparts));
	memcpy(c->part, p->part, sizeof(c->part));
	memcpy(c->fslot, p->fslot, sizeof(c->fslot));
	memcpy(c->key_slot, p->key_slot, Max(p->spec->nkeys, 1) * sizeof(int));
	memcpy(c->arg_slot, p->arg_slot, Max(sift_agg_spec_nvec(p->spec), 1) * sizeof(int));
	for (int l = 0; l <= c->ndims; l++)
		level_of(c, l);
	return c;
}

static void
count_active(SiftBatchSel *bs)
{
	uint32		n = 0;

	for (uint32 w = 0; w < (uint32) ((bs->n_raw + 63) / 64); w++)
		n += (uint32) sift_pc64(bs->mask[w]);
	bs->n_active = (uint16) n;
	bs->all_active = n == bs->n_raw;
	bs->has_sel = false;
}

static void
update_groups(SiftAggPipe *p, SiftAggPipeBatch *b, SiftBatchSel *bs)
{
	const SiftAggSpec *spec = p->spec;

	for (int i = 0; i < spec->nkeys; i++)
		p->keyvec[i] = &b->vec[p->key_slot[i]];
	for (int j = 0; j < sift_agg_spec_nvec(spec); j++)
		p->argvec[j] = p->arg_slot[j] < 0 ? NULL : &b->vec[p->arg_slot[j]];
	if (p->gate->reach != NULL)
		p->gate->reach(p->gate->reach_arg, bs, p->keyvec, p->argvec);
	else if (p->sink != NULL)
		p->sink(p->sink_arg, bs, p->keyvec, p->argvec);
	else
	{
		if (p->rows != NULL)
			sift_agg_rows_update(p->rows, bs, p->keyvec, (const uint64 *) b->vec[p->nfact - 1].data);
		if (p->group != NULL)
			sift_agg_group_update(p->group, bs, p->keyvec, p->argvec);
	}
	p->rows_out += bs->n_active;
}

void
sift_agg_pipe_semi(SiftAggPipe *p, int slot)
{
	const int	nmain = p->spec->ext != NULL ? p->spec->ext->nmain : p->ndims;

	p->semi_slot = slot;
	p->semi_seen = MemoryContextAllocZero(p->cx, SIFT_VEC_WORDS * sizeof(uint64));
	if (nmain > 0 && sift_star_preserves_dim(p->spec->ext->dim[nmain - 1].mode))
		p->pass_dim = nmain - 1;
}

void sift_agg_pipe_semi_reset(SiftAggPipe *p) { memset(p->semi_seen, 0, SIFT_VEC_WORDS * sizeof(uint64)); }

/* of the pairs of a fact row, only the first that went through everything goes on: the row counts once */
static void
semi_once(SiftAggPipe *p, SiftAggPipeBatch *b)
{
	SiftBatchSel *bs = b->bs;
	const int64 *row = (const int64 *) b->vec[p->semi_slot].data;

	for (uint32 w = 0; w < (uint32) ((bs->n_raw + 63) / 64); w++)
		for (uint64 bits = bs->mask[w]; bits != 0; bits &= bits - 1)
		{
			const uint32 r = w * 64 + (uint32) __builtin_ctzll(bits);
			uint64	   *seen = &p->semi_seen[row[r] >> 6];
			const uint64 bit = UINT64CONST(1) << (row[r] & 63);

			if (*seen & bit)
				bs->mask[w] &= ~(UINT64CONST(1) << (r & 63));
			*seen |= bit;
		}
	count_active(bs);
}

/* the payload columns of dimension d for the rows b holds, from the rows of its table dim that dim_row names (0: none, a NULL) */
static void
gather_payload(SiftAggPipe *p, int d, const SiftStarDim *dim, SiftAggPipeBatch *b, const uint32 *dim_row, uint32 n)
{
	for (int c = 0; c < p->spec->ext->dim[d].npay; c++)
	{
		const int	s = p->pay_slot[d] + c;
		uint64	   *valid = b->valid + (size_t) s * SIFT_VEC_WORDS;

		SiftVec		vec = {.data = b->data[s],.valid = valid,.len = (uint16) n,.all_valid = false,.dense = true,.type = p->type[s]};

		if (p->type[s] == SVEC_STRVIEW)
			sift_star_gather_str(dim, c, dim_row, (uint16) n, (SiftStrView *) b->data[s], valid);
		else if (p->type[s] == SVEC_DATUM && dim->shape.pcls[c] == SSC_STR)
			sift_star_gather_datum(dim, c, dim_row, (uint16) n, (uint64 *) b->data[s], valid);
		else
			sift_star_gather_bits(dim, c, dim_row, (uint16) n, (uint64 *) b->data[s], valid);
		if (p->type[s] == SVEC_DATUM)
		{
			vec.typid = p->spec->ext->dim[d].ptype[c];
			vec.typlen = p->typlen[s];
			vec.typbyval = p->typbyval[s];
		}
		b->vec[s] = vec;
	}
}

static void
restrict_part(SiftAggPipe *p, int d, SiftAggPipeBatch *b, const SiftStarProbe *pr)
{
	SiftBatchSel *bs = b->bs;

	for (uint32 r = 0; r < bs->n_raw; r++)
		if (((bs->mask[r >> 6] >> (r & 63)) & 1) && sift_star_probe_part(&p->dim[d]->shape, pr, r, p->nparts[d]) != p->part[d])
			bs->mask[r >> 6] &= ~(UINT64CONST(1) << (r & 63));
	count_active(bs);
}

static void stage(SiftAggPipe *p, int d, SiftAggPipeBatch *b);

/* the vector of the key for the rows of the batch, from the columns the batch holds before the dimension */
static const SiftVec *
key_expr_vec_bs(SiftAggPipe *p, SiftAggKeyExpr *ke, SiftAggPipeBatch *b, const SiftBatchSel *bs)
{
	const SiftVec *in[SIFT_AGG_MAX_COLS];

	for (int j = 0; j < ke->nin; j++)
		in[j] = &b->vec[p->rslot[ke->col[j]]];
	sift_agg_pgexpr_derive(ke->x, in, bs, &ke->out);
	return &ke->out.vec;
}

static const SiftVec *key_expr_vec(SiftAggPipe *p, SiftAggKeyExpr *ke, SiftAggPipeBatch *b) { return key_expr_vec_bs(p, ke, b, b->bs); }

/* nb holds the m pairs of the rows idx[i] of b: the slots before own follow their row, the mask has them all */
static void
pairs_of(const SiftAggPipe *p, SiftAggPipeBatch *nb, const SiftAggPipeBatch *b, int own, const uint32 *idx, uint32 m)
{
	for (int s = 0; s < own; s++)
		if (b->vec[s].data != NULL)
		{
			sift_vec_gather(&nb->vec[s], nb->valid + (size_t) s * SIFT_VEC_WORDS, nb->data[s], &b->vec[s], idx, m);
			sift_vec_gather_nan(&nb->vec[s], nb->nan + (size_t) s * SIFT_VEC_WORDS, &b->vec[s], idx, m);
		}
	memset(nb->own.mask, 0, sizeof(nb->own.mask));
	for (uint32 i = 0; i < m; i++)
	{
		nb->own.mask[i >> 6] |= UINT64CONST(1) << (i & 63);
		if (p->pre_mask != 0)
			nb->root_idx[i] = b == p->lvl[0] ? (uint16) idx[i] : b->root_idx[idx[i]];
	}
	nb->own.n_raw = nb->own.n_active = (uint16) m;
	nb->own.all_active = true;
	nb->own.has_sel = false;
}

/* the batch of the m pairs (idx[i], dim_row[i]) of dimension d: the columns of the fact side and the earlier dimensions follow their row of b, the payload of d is that of its row (0: NULL) */
static SiftAggPipeBatch *
pairs_batch(SiftAggPipe *p, int d, const SiftAggPipeBatch *b, const uint32 *idx, const uint32 *dim_row, uint32 m)
{
	SiftAggPipeBatch *nb = level_of(p, d + 1);

	pairs_of(p, nb, b, p->pay_slot[d], idx, m);
	gather_payload(p, d, p->dim[d], nb, dim_row, m);
	return nb;
}

/* a dimension with a key more than once: the pairs of (row, dimension row), a batch of them at a time, go on to the next dimension and then to the groups */
static void
expand(SiftAggPipe *p, int d, SiftAggPipeBatch *b, const SiftStarProbe *pr)
{
	SiftStarCursor cur;
	uint32		idx[SIFT_VEC_LEN];

	sift_star_cursor_init(p->dim[d], &cur);
	while (!sift_star_cursor_done(&cur, pr->n))
	{
		const uint32 m = sift_star_expand(p->dim[d], pr, NULL, &cur, p->fact_idx, p->dim_row, SIFT_VEC_LEN);

		if (m == 0)
			break;
		if (p->dim[d]->matched != NULL)
			sift_agg_lookup_mark(p->dim[d], p->dim_row, m);
		if (sift_star_only_marks(p->dim[d]->shape.mode))
			continue;
		for (uint32 i = 0; i < m; i++)
			idx[i] = p->fact_idx[i];
		stage(p, d + 1, pairs_batch(p, d, b, idx, p->dim_row, m));
	}
	sift_star_cursor_free(&cur);
}

/* the dimension rows of the pairs a condition kept, which a RIGHT or FULL join counts as matched; the others are not */
static void
mark_kept(SiftAggPipe *p, int d, const SiftAggPipeBatch *nb, const uint32 *dim_row, uint32 m)
{
	for (uint32 i = 0; i < m; i++)
		p->match[i] = (nb->own.mask[i >> 6] >> (i & 63)) & 1 ? dim_row[i] : 0;
	sift_agg_lookup_mark(p->dim[d], p->match, m);
}

/*
 * the pairs of b reach the conditions d (SIFT_AGG_RESID_JOIN: of the join) that read a value the row being run raised: PostgreSQL evaluates them in order on the pairs, so the row raises the
 * error of the value the first of them reads when a pair passes those before, which read none
 */
static void
reach_raising(SiftAggPipe *p, int d, SiftAggPipeBatch *b, const SiftVec *const *rv)
{
	SiftBatchSel *bs = b->bs;
	SiftBatchSel reach;

	if (p->gate->raise == NULL || bs->n_active == 0 || p->gate->first[d + 1] == 0)
		return;
	memcpy(reach.mask, bs->mask, sizeof(reach.mask));
	reach.n_raw = bs->n_raw;
	sift_agg_resid_filter_head(p->resid, d, (int) p->gate->first[d + 1] - 1, rv, &reach);
	count_active(&reach);
	if (reach.n_active > 0)
		p->gate->raise(p->gate->raise_arg, p->gate->first_col[d + 1]);
}

/* the rows of b no pair of a condition kept, for a LEFT or FULL join: each is one pair with no dimension row */
static void
keep_unmatched(SiftAggPipe *p, int d, SiftAggPipeBatch *b, const SiftStarProbe *pr, const uint8 *hit)
{
	uint32	   *idx = palloc(SIFT_VEC_LEN * sizeof(uint32));
	uint32	   *none = palloc0(SIFT_VEC_LEN * sizeof(uint32));
	uint32		m = 0;

	for (uint32 r = 0; r < pr->n; r++)
		if (((pr->active[r >> 6] >> (r & 63)) & 1) && !hit[r])
			idx[m++] = r;
	if (m > 0)
		stage(p, d + 1, pairs_batch(p, d, b, idx, none, m));
	pfree(idx);
	pfree(none);
}

/* a dimension with a condition on its pairs (the ON clause of an outer join that no key says): the pairs the condition keeps are the matches; a fact row of a LEFT or FULL join with none stays, with no dimension row */
static void
expand_on(SiftAggPipe *p, int d, SiftAggPipeBatch *b, const SiftStarProbe *pr)
{
	const SiftAggJoinMode mode = p->dim[d]->shape.mode;
	const bool	filters = sift_star_filters(mode);
	SiftStarCursor cur;
	uint32	   *idx = palloc(SIFT_VEC_LEN * sizeof(uint32));
	uint8	   *hit = palloc0(pr->n);

	sift_star_cursor_init(p->dim[d], &cur);
	while (!sift_star_cursor_done(&cur, pr->n))
	{
		const uint32 m = sift_star_expand(p->dim[d], pr, NULL, &cur, p->fact_idx, p->dim_row, SIFT_VEC_LEN);
		const SiftVec *rv[SIFT_AGG_RESID_COLS];
		SiftAggPipeBatch *nb;

		if (m == 0)
			break;
		for (uint32 i = 0; i < m; i++)
			idx[i] = p->fact_idx[i];
		nb = pairs_batch(p, d, b, idx, p->dim_row, m);
		for (int i = 0; i < p->spec->ext->nrcol; i++)
			rv[i] = &nb->vec[p->rslot[i]];
		reach_raising(p, d, nb, rv);
		sift_agg_resid_filter(p->resid, d, rv, &nb->own);
		count_active(&nb->own);
		for (uint32 i = 0; i < m; i++)
			hit[idx[i]] |= (nb->own.mask[i >> 6] >> (i & 63)) & 1;
		if (p->dim[d]->matched != NULL)
			mark_kept(p, d, nb, p->dim_row, m);
		if (!filters && !sift_star_only_marks(mode))
			stage(p, d + 1, nb);
	}
	sift_star_cursor_free(&cur);
	if (filters)
	{
		const bool	want = mode == SAGG_J_SEMI_EQUI;

		for (uint32 r = 0; r < pr->n; r++)
			if (((b->bs->mask[r >> 6] >> (r & 63)) & 1) && (hit[r] != 0) != want)
				b->bs->mask[r >> 6] &= ~(UINT64CONST(1) << (r & 63));
		count_active(b->bs);
		pfree(idx);
		pfree(hit);
		stage(p, d + 1, b);
		return;
	}
	if (sift_star_keeps_fact(mode))
		keep_unmatched(p, d, b, pr, hit);
	pfree(idx);
	pfree(hit);
}

/*
 * the conditions of the join no key says, and of the pairs of a row of an EXISTS the first that passed them (not of a raising row, whose pairs run again): false when no pair is left. A pair
 * that passed them all raises the error of the function of its row (late_row)
 */
static bool
pairs_pass(SiftAggPipe *p, SiftAggPipeBatch *b)
{
	SiftBatchSel *bs = b->bs;

	if (sift_agg_resid_has(p->resid, SIFT_AGG_RESID_JOIN))
	{
		const SiftVec *rv[SIFT_AGG_RESID_COLS];

		for (int i = 0; i < p->spec->ext->nrcol; i++)
			rv[i] = &b->vec[p->rslot[i]];
		reach_raising(p, SIFT_AGG_RESID_JOIN, b, rv);
		sift_agg_resid_filter(p->resid, SIFT_AGG_RESID_JOIN, rv, bs);
		count_active(bs);
	}
	if (p->gate->late_row != NULL && bs->n_active > 0)
		sift_error_throw(p->gate->late_row);
	if (p->semi_seen != NULL && bs->n_active > 0 && (p->gate->raise == NULL || p->gate->reach != NULL))
		semi_once(p, b);
	return bs->n_active > 0;
}

/*
 * the pairs reach dimension d once they passed the conditions PostgreSQL tests below its join: before the keys it computes, which may raise, and of a row whose values raised, which those
 * conditions raise as they read them. false when none is left
 */
static bool
pairs_reach(SiftAggPipe *p, int d, SiftAggPipeBatch *b)
{
	const int	n = p->resid_below[d];
	const SiftVec *rv[SIFT_AGG_RESID_COLS];
	SiftBatchSel *bs = b->bs;

	if (n == 0)
		return true;
	for (int i = 0; i < p->spec->ext->nrcol; i++)
		rv[i] = &b->vec[p->rslot[i]];
	if ((int) p->gate->first[0] <= n)
		reach_raising(p, SIFT_AGG_RESID_JOIN, b, rv);
	sift_agg_resid_filter_head(p->resid, SIFT_AGG_RESID_JOIN, n, rv, bs);
	count_active(bs);
	return bs->n_active > 0;
}

static bool
keys_computed(const SiftAggPipe *p, int d)
{
	bool		any = false;

	for (int k = 0; k < p->spec->ext->dim[d].nkeys; k++)
		any |= p->kexpr[d][k] != NULL;
	return any;
}

/* gather pre-probed matches of dimension d from lvl[0] into p->match for an expanded batch b */
static const uint32 *
gather_pre_match(SiftAggPipe *p, int d, const SiftAggPipeBatch *b)
{
	if (b == p->lvl[0])
		return p->pre_match[d];
	for (uint32 i = 0; i < b->bs->n_raw; i++)
		p->match[i] = ((b->bs->mask[i >> 6] >> (i & 63)) & 1) ? p->pre_match[d][b->root_idx[i]] : 0;
	return p->match;
}

/* the rows of dimension d for the rows of b, or NULL when the dimension sent its pairs on itself (or kept no row) */
static const uint32 *
probe_dim(SiftAggPipe *p, int d, SiftAggPipeBatch *b)
{
	const SiftStarDim *dim = p->dim[d];
	SiftStarProbe pr = {.n = b->bs->n_raw,.active = b->bs->mask};

	if ((p->pre_mask >> d) & 1)
		return gather_pre_match(p, d, b);
	for (int k = 0; k < dim->shape.nkeys; k++)
		pr.key[k] = p->kexpr[d][k] != NULL ? key_expr_vec(p, p->kexpr[d][k], b) : &b->vec[p->fslot[d][k]];
	if (p->nparts[d] > 1)
	{
		restrict_part(p, d, b, &pr);
		if (b->bs->n_active == 0)
			return NULL;
	}
	if (sift_agg_resid_has(p->resid, d))
	{
		expand_on(p, d, b, &pr);
		return NULL;
	}
	if (!dim->unique_keys && !sift_star_filters(dim->shape.mode))
	{
		expand(p, d, b, &pr);
		return NULL;
	}
	p->dim_probes += b->bs->n_active;
	sift_star_probe(dim, &pr, p->match);
	return p->match;
}

static void
reach_groups_bs(SiftAggPipe *p, SiftAggPipeBatch *b, SiftBatchSel *bs)
{
	for (int j = 0; j < p->njoined; j++)
	{
		const int	s = p->pay_slot[SIFT_AGG_JOINED_DIM] + j;

		if (p->gate->joined_off != NULL && p->gate->joined_off[j])
		{
			memset(b->valid + (size_t) s * SIFT_VEC_WORDS, 0, SIFT_VEC_WORDS * sizeof(uint64));
			b->vec[s] = (SiftVec) {.data = b->data[s],.valid = b->valid + (size_t) s * SIFT_VEC_WORDS,.len = bs->n_raw,.dense = true,.type = p->type[s],
				.typid = p->joined[j]->x->restype,.typlen = p->typlen[s],.typbyval = p->typbyval[s]};
		}
		else
			b->vec[s] = *key_expr_vec_bs(p, p->joined[j], b, bs);
	}
	update_groups(p, b, bs);
}

static void
reach_groups_rowwise(SiftAggPipe *p, SiftAggPipeBatch *b, SiftBatchSel *bs)
{
	const SiftVec *in[SIFT_AGG_MAX_COLS];

	for (int j = 0; j < p->njoined; j++)
	{
		const int	s = p->pay_slot[SIFT_AGG_JOINED_DIM] + j;

		if (p->gate->joined_off != NULL && p->gate->joined_off[j])
		{
			memset(b->valid + (size_t) s * SIFT_VEC_WORDS, 0, SIFT_VEC_WORDS * sizeof(uint64));
			b->vec[s] = (SiftVec) {.data = b->data[s],.valid = b->valid + (size_t) s * SIFT_VEC_WORDS,.len = bs->n_raw,.dense = true,.type = p->type[s],
				.typid = p->joined[j]->x->restype,.typlen = p->typlen[s],.typbyval = p->typbyval[s]};
			p->joined_valid[j] = false;
		}
		else
		{
			sift_agg_pgexpr_derive_begin(p->joined[j]->x, &p->joined[j]->out);
			p->joined_valid[j] = bs->all_active;
		}
	}
	for (uint32 w = 0; w < (uint32) ((bs->n_raw + 63) / 64); w++)
		for (uint64 bits = bs->mask[w]; bits != 0; bits &= bits - 1)
		{
			const uint16 r = (uint16) (w * 64 + __builtin_ctzll(bits));

			for (int j = 0; j < p->njoined; j++)
			{
				SiftAggKeyExpr *ke;

				if (p->gate->joined_off != NULL && p->gate->joined_off[j])
					continue;
				ke = p->joined[j];
				for (int i = 0; i < ke->nin; i++)
					in[i] = &b->vec[p->rslot[ke->col[i]]];
				sift_agg_pgexpr_derive_row(ke->x, in, r, &ke->out, &p->joined_valid[j]);
			}
		}
	for (int j = 0; j < p->njoined; j++)
		if (p->gate->joined_off == NULL || !p->gate->joined_off[j])
		{
			const int	s = p->pay_slot[SIFT_AGG_JOINED_DIM] + j;

			sift_agg_pgexpr_derive_end(p->joined[j]->x, bs, p->joined_valid[j], &p->joined[j]->out);
			b->vec[s] = p->joined[j]->out.vec;
		}
	update_groups(p, b, bs);
}

static const SiftClause *
pipe_filter_clauses(SiftAggPipe *p)
{
	const SiftAggSpec *spec = p->spec;

	if (p->group != NULL)
		return p->group->clause;
	if (p->fclause == NULL && spec->nfilters > 0)
	{
		p->fclause = MemoryContextAlloc(p->cx, sizeof(SiftClause) * spec->nfilters);
		for (int f = 0; f < spec->nfilters; f++)
			if (!sift_agg_clause_bind(p->cx, list_nth(spec->filter, f), spec, &p->fclause[f]))
				SIFT_INVARIANT(false, "the FILTER clause %d of the aggregate pipe of relation %u is not compiled", f, spec->relid);
	}
	return p->fclause;
}

static bool
mask_any_active(const uint64 *bits, const SiftBatchSel *bs)
{
	const int	nw = (bs->n_raw + 63) / 64;

	for (int w = 0; w < nw; w++)
		if ((bits[w] & bs->mask[w]) != 0)
			return true;
	return false;
}

/*
 * A raising row whose only group-stage reads are inside FILTER clauses or filtered aggregate arguments: evaluate each FILTER prefix in PostgreSQL's conjunct order on the joined pairs of the row,
 * raising as soon as any active pair reaches a raising read.
 */
static void
check_filter_raises(SiftAggPipe *p, SiftAggPipeBatch *b)
{
	const SiftAggSpec *spec = p->spec;
	const SiftClause *clauses = pipe_filter_clauses(p);
	const int	fvec = sift_agg_spec_fvec(spec);
	SiftVec    *fvecs[SIFT_AGG_MAX_FCOLS];
	uint64		bits[SIFT_VEC_WORDS];

	if (clauses == NULL || spec->nfilters == 0)
		return;
	for (int j = 0; j < p->njoined; j++)
		if (p->gate->joined_off == NULL || !p->gate->joined_off[j])
			b->vec[p->pay_slot[SIFT_AGG_JOINED_DIM] + j] = *key_expr_vec_bs(p, p->joined[j], b, b->bs);
	for (int i = 0; i < spec->nfcols; i++)
		fvecs[i] = p->arg_slot[fvec + i] >= 0 ? &b->vec[p->arg_slot[fvec + i]] : NULL;
	for (int f = 0; f < spec->nfilters; f++)
	{
		const SiftClause *cl = &clauses[f];

		for (int idx = 0; idx < cl->npred; idx++)
		{
			const int	vec = cl->pred[idx].vec;
			const int	col = vec >= 0 && vec < spec->nfcols ? p->gate->filter_col[fvec + vec] : -1;
			int			prefix_n = idx;

			if (col < 0)
				continue;
			if (cl->pred[idx].group != 0)
				while (prefix_n > 0 && cl->pred[prefix_n - 1].group == cl->pred[idx].group)
					prefix_n--;
			if (prefix_n == 0)
				p->gate->raise(p->gate->raise_arg, col);
			else
			{
				SiftClause	prefix = *cl;

				prefix.npred = prefix_n;
				memset(bits, 0, sizeof(bits));
				sift_clause_eval(&prefix, fvecs, b->bs->n_raw, b->bs->mask, bits);
				if (mask_any_active(bits, b->bs))
					p->gate->raise(p->gate->raise_arg, col);
			}
		}
		for (int v = 0; v < fvec; v++)
			if (sift_agg_vec_fclause(spec, v) == f + 1 && p->gate->filter_col[v] >= 0)
			{
				memset(bits, 0, sizeof(bits));
				sift_clause_eval(cl, fvecs, b->bs->n_raw, b->bs->mask, bits);
				if (mask_any_active(bits, b->bs))
					p->gate->raise(p->gate->raise_arg, p->gate->filter_col[v]);
			}
	}
}

/* the expressions of the joined rows, NULL those the gate turns off; a raising row computes none, and raises when the groups read its value */
static void
reach_groups(SiftAggPipe *p, SiftAggPipeBatch *b)
{
	if (p->gate->raise_groups)
		p->gate->raise(p->gate->raise_arg, p->gate->groups_col);
	if (p->gate->filter_col != NULL)
		check_filter_raises(p, b);
	if (p->gate->raise != NULL && p->gate->reach == NULL)
		return;
	if (p->row_jexpr && b->bs->n_active > 1)
	{
		reach_groups_rowwise(p, b, b->bs);
		return;
	}
	reach_groups_bs(p, b, b->bs);
}

static void
stage(SiftAggPipe *p, int d, SiftAggPipeBatch *b)
{
	SiftBatchSel *bs = b->bs;
	const SiftStarDim *dim;
	const uint32 *match;
	const int	stop_dim = pipe_stop_dim(p);

	if (bs->n_active == 0)
		return;
	if (d == p->pass_dim && !pairs_pass(p, b))
		return;
	if (d == stop_dim)
	{
		reach_groups(p, b);
		return;
	}
	if ((p->gate->raise != NULL || keys_computed(p, d)) && !pairs_reach(p, d, b))
		return;
	if (p->gate->late_row != NULL && d == stop_dim - 1 && sift_star_preserves_dim(p->spec->ext->dim[d].mode) &&
		(p->dim[d] == NULL || p->dim[d]->nrows > 0 || p->dim[d]->nnull > 0 || p->nparts[d] > 1))
		sift_error_throw(p->gate->late_row);
	if (p->gate->exists_err != NULL && d == (p->spec->ext->elem.semi ? p->spec->ext->nmain : p->gate->exists_stage))
		sift_error_throw(p->gate->exists_err);
	if (p->found[d] == NULL && p->dim[d] != NULL && p->dim[d]->lazy == NULL &&
		p->dim[d]->nrows == 0 && p->nparts[d] == 1 &&
		!sift_agg_probe_reads_empty(p->spec->ext->probe_empty, p->dim[d]->nnull))
	{
		dim = p->dim[d];
		if (sift_star_keeps_fact(dim->shape.mode) || sift_star_anti(dim->shape.mode) || dim->shape.mode == SAGG_J_FULL_EQUI)
		{
			memset(p->dim_row, 0, bs->n_raw * sizeof(uint32));
			gather_payload(p, d, dim, b, p->dim_row, bs->n_raw);
			stage(p, d + 1, b);
		}
		return;
	}
	if (p->gate->key_col[d] > 0)
		p->gate->raise(p->gate->raise_arg, p->gate->key_col[d] - 1);
	if (p->found[d] != NULL)
	{
		sift_agg_found_apply(p->found[d], &b->vec[p->found_slot[d]], &b->vec[p->fslot[d][0]], bs);
		for (int c = 0; c < p->spec->ext->dim[d].npay; c++)
			b->vec[p->pay_slot[d] + c] = b->vec[p->fslot[d][0]];
		count_active(bs);
		stage(p, d + 1, b);
		return;
	}
	if (p->dim[d] != NULL && p->dim[d]->shape.nkeys == 0 && !sift_agg_resid_has(p->resid, d) &&
		sift_star_filters(p->dim[d]->shape.mode))
	{
		if ((p->dim[d]->nrows > 0) != sift_star_anti(p->dim[d]->shape.mode))
			stage(p, d + 1, b);
		return;
	}
	if ((match = probe_dim(p, d, b)) == NULL)
		return;
	dim = p->dim[d];
	sift_star_apply(dim, match, NULL, bs->n_raw, bs->mask);
	if (dim->matched != NULL)
		sift_agg_lookup_mark(dim, match, bs->n_raw);
	count_active(bs);
	if (bs->n_active == 0 || sift_star_only_marks(dim->shape.mode))
		return;
	gather_payload(p, d, dim, b, match, bs->n_raw);
	stage(p, d + 1, b);
}

/* the pairs of each fact row of b and the values of its series, a batch of them at a time, go on to the dimensions */
static void
series_stage(SiftAggPipe *p, SiftAggPipeBatch *b)
{
	const SiftAggXSeries *xs = &p->spec->ext->series;
	const int	s = p->pay_slot[SIFT_AGG_SERIES_DIM];
	SiftSeriesIn in = sift_series_in(xs->type, xs->step, xs->left);
	SiftSeriesCursor cur = {0};
	SiftAggPipeBatch *nb;
	uint32		m;

	if (b->bs->n_active == 0)
		return;
	if (p->series_b == NULL)
		p->series_b = batch_new(p, 0);
	nb = p->series_b;
	in.lo = key_expr_vec(p, p->series_lo, b);
	in.hi = key_expr_vec(p, p->series_hi, b);
	in.active = b->bs->mask;
	in.n = b->bs->n_raw;
	while ((m = sift_series_expand(&in, &cur, p->series_row, (int64 *) nb->data[s], nb->valid + (size_t) s * SIFT_VEC_WORDS, SIFT_VEC_LEN)) > 0)
	{
		CHECK_FOR_INTERRUPTS();
		pairs_of(p, nb, b, p->nfact, p->series_row, m);
		nb->vec[s] = (SiftVec) {.data = nb->data[s],.valid = nb->valid + (size_t) s * SIFT_VEC_WORDS,.len = (uint16) m,.dense = true,.type = SVEC_I64};
		stage(p, 0, nb);
	}
}

void
sift_agg_pipe_run(SiftAggPipe *p, SiftVec *const *fact, SiftBatchSel *bs)
{
	SiftAggPipeBatch *b = level_of(p, 0);

	for (int i = 0; i < p->nfact; i++)
		b->vec[i] = *fact[i];
	b->bs = bs;
	if (p->series_lo != NULL)
		series_stage(p, b);
	else
		stage(p, 0, b);
}

bool
sift_agg_gate_reads(const SiftAggPipeGate *g)
{
	bool		reads = g->raise_groups || g->filter_col != NULL || g->exists_err != NULL;

	for (int i = 0; i <= SIFT_STAR_MAX_DIMS; i++)
		reads |= g->first[i] != 0;
	for (int d = 0; d < SIFT_STAR_MAX_DIMS; d++)
		reads |= g->key_col[d] != 0;
	return reads;
}

void
sift_agg_pipe_gated(SiftAggPipe *p, const SiftAggPipeGate *g, void (*run) (void *), void *arg)
{
	const SiftAggPipeGate *volatile outer = p->gate;

	p->gate = g;
	PG_TRY();
	{
		run(arg);
	}
	PG_FINALLY();
	{
		p->gate = outer;
	}
	PG_END_TRY();
}

typedef struct PipeRun
{
	SiftAggPipe *p;
	SiftVec    *const *fact;
	SiftBatchSel *bs;
} PipeRun;

static void
pipe_run(void *arg)
{
	const PipeRun *r = arg;

	sift_agg_pipe_run(r->p, r->fact, r->bs);
}

void
sift_agg_pipe_run_gated(SiftAggPipe *p, SiftVec *const *fact, SiftBatchSel *bs, const SiftAggPipeGate *g)
{
	PipeRun		r = {p, fact, bs};

	sift_agg_pipe_gated(p, g, pipe_run, &r);
}

void
sift_agg_pipe_run_matched(SiftAggPipe *p, SiftVec *const *fact, SiftBatchSel *bs, uint32 pre_mask, const uint32 *const *pre_match)
{
	p->pre_mask = pre_mask;
	memcpy(p->pre_match, pre_match, p->ndims * sizeof(*pre_match));
	sift_agg_pipe_run(p, fact, bs);
	p->pre_mask = 0;
}

void
sift_agg_pipe_cells(SiftAggPipe *p, SiftVec *const *fact, const SiftBatchSel *bs, const AggAcc *acc)
{
	const SiftAggSpec *spec = p->spec;

	SIFT_INVARIANT(p->njoined == 0 && p->sink == NULL && p->rows == NULL, "the cells of relation %u reached a pipe whose rows go elsewhere than to its groups", spec->relid);
	for (int i = 0; i < spec->nkeys; i++)
		p->keyvec[i] = fact[p->key_slot[i]];
	for (int j = 0; j < sift_agg_spec_nvec(spec); j++)
		p->argvec[j] = p->arg_slot[j] < 0 ? NULL : fact[p->arg_slot[j]];
	sift_agg_group_update_cells(p->group, bs, p->keyvec, p->argvec, acc);
}

void
sift_agg_pipe_dist_cells(SiftAggPipe *p, int agg, SiftVec *const *fact, const SiftBatchSel *bs, SiftVec *dist_arg)
{
	const SiftAggSpec *spec = p->spec;

	SIFT_INVARIANT(p->njoined == 0 && p->sink == NULL && p->rows == NULL, "the distinct cells of relation %u reached a pipe whose rows go elsewhere than to its groups", spec->relid);
	for (int i = 0; i < spec->nkeys; i++)
		p->keyvec[i] = fact[p->key_slot[i]];
	for (int j = 0; j < sift_agg_spec_nvec(spec); j++)
		p->argvec[j] = p->arg_slot[j] < 0 ? NULL : fact[p->arg_slot[j]];
	p->argvec[agg] = dist_arg;
	sift_agg_group_update_dist_cells(p->group, agg, bs, p->keyvec, p->argvec, true);
}

void
sift_agg_pipe_unmatched(SiftAggPipe *p, int d, const SiftStarDim *dim)
{
	uint32		next = 0,
				m;

	while ((m = sift_agg_lookup_unmatched(dim, &next, p->dim_row, SIFT_VEC_LEN)) > 0)
	{
		SiftAggPipeBatch *nb = level_of(p, d + 1);

		for (int s = 0; s < p->pay_slot[d]; s++)
		{
			uint64	   *valid = nb->valid + (size_t) s * SIFT_VEC_WORDS;

			memset(valid, 0, SIFT_VEC_WORDS * sizeof(uint64));
			memset(nb->data[s], 0, SIFT_VEC_LEN * sift_gather_width(p->type[s]));
			nb->vec[s] = (SiftVec) {.data = nb->data[s],.valid = valid,.len = (uint16) m,.all_valid = false,.dense = true,.type = p->type[s]};
		}
		gather_payload(p, d, dim, nb, p->dim_row, m);
		memset(nb->own.mask, 0, sizeof(nb->own.mask));
		for (uint32 i = 0; i < m; i++)
			nb->own.mask[i >> 6] |= UINT64CONST(1) << (i & 63);
		nb->own.n_raw = nb->own.n_active = (uint16) m;
		nb->own.all_active = true;
		nb->own.has_sel = false;
		stage(p, d + 1, nb);
	}
}

void
sift_agg_pipe_finish(SiftAggPipe *p)
{
	const int	stop_dim = pipe_stop_dim(p);

	for (int d = 0; d < stop_dim; d++)
		if (p->dim[d]->matched != NULL && !((p->held >> d) & 1))
			sift_agg_pipe_unmatched(p, d, p->dim[d]);
	sift_agg_resid_free(p->resid);
	p->resid = NULL;
}
