/*
 * agg/two/fold.c - the cells of a two-level aggregate into the vectors of a batch (agg/two/fold.h). A value goes into the vector of its class as a scan decodes it (int2, int4 and
 * date as int32, float4 widened to float8, a text as the view of its bytes); a type no native vector holds is a datum. The bytes a batch points to are copied into its memory,
 * which is reset when the batch is folded.
 */
/* check-memory: allow-allocs the vectors of one batch of cells and the state of one fold */
#include "postgres.h"

#include "executor/executor.h"
#include "nodes/nodeFuncs.h"
#include "utils/datum.h"
#include "utils/fmgroids.h"
#include "utils/float.h"
#include "utils/lsyscache.h"
#include "utils/memutils.h"

#include "agg/datum.h"
#include "agg/exec/int.h"
#include "agg/group/int.h"
#include "agg/safety.h"
#include "agg/two/fold.h"
#include "agg/two/hash.h"
#include "agg/unnest/cells_int.h"
#include "agg/unnest/cells_two.h"
#include "core/memtrack.h"
#include "core/float4.h"

typedef struct TwoIn
{
	ExprState  *expr;
	Oid			typid;
	SiftVecType type;
	int16		typlen;
	bool		typbyval;
	void	   *data;
	uint64		valid[SIFT_VEC_WORDS];
	bool		all_valid;
} TwoIn;

struct TwoFold
{
	SiftAggGroup *group;
	ExprContext *econtext;
	MemoryContext bcx;			/* the bytes of the values of the batch */
	int			ninputs;
	TwoIn	   *in;
	SiftVec    *vec;
	SiftVec   **keyvec;
	SiftVec   **argvec;
	SiftBatchSel *bs;
	uint16		n;
	uint64		cells;
	uint64		stream_parallel_batches;
};

static void
input_init(TwoIn *in, Expr *e, MemoryContext cx)
{
	in->typid = getBaseType(exprType((Node *) e));
	in->type = sift_agg_vec_type_of(in->typid);
	get_typlenbyval(in->typid, &in->typlen, &in->typbyval);
	in->expr = ExecInitExpr(e, NULL);
	in->data = MemoryContextAllocAligned(cx, SIFT_VEC_LEN * sift_vec_cell_size(in->type) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, MCXT_ALLOC_ZERO);
}

TwoFold *
sift_two_fold_new(const SiftAggSpec *spec, List *inputs, ExprContext *econtext, MemoryContext cx, TupleDesc desc)
{
	MemoryContext old = MemoryContextSwitchTo(cx);
	TwoFold    *f = palloc0(sizeof(TwoFold));

	f->group = sift_agg_group_new(spec, cx, desc);
	f->econtext = econtext;
	f->bcx = sift_mem_allocset_create(cx, "sift agg two cells");
	f->ninputs = list_length(inputs);
	f->in = palloc0(Max(f->ninputs, 1) * sizeof(TwoIn));
	f->vec = palloc0(Max(f->ninputs, 1) * sizeof(SiftVec));
	foreach_ptr(Expr, e, inputs)
		input_init(&f->in[foreach_current_index(e)], e, cx);
	f->keyvec = palloc0(Max(spec->nkeys, 1) * sizeof(SiftVec *));
	for (int i = 0; i < spec->nkeys; i++)
		f->keyvec[i] = &f->vec[spec->key[i].attno - 1];
	f->argvec = palloc0(Max(sift_agg_spec_nvec(spec), 1) * sizeof(SiftVec *));
	for (int j = 0; j < spec->naggs; j++)
		if (sift_agg_kind_reads_column(spec->agg[j].kind))
			f->argvec[j] = &f->vec[spec->agg[j].arg.attno - 1];
	f->bs = palloc_aligned(sizeof(SiftBatchSel), 64, MCXT_ALLOC_ZERO);
	MemoryContextSwitchTo(old);
	return f;
}

static void
put(TwoIn *in, uint16 r, Datum d)
{
	switch (in->type)
	{
		case SVEC_I32:
			((int32 *) in->data)[r] = in->typid == INT2OID ? DatumGetInt16(d) : DatumGetInt32(d);
			break;
		case SVEC_F64:
			((double *) in->data)[r] = in->typid == FLOAT4OID ? sift_f4_datum_wide(d) : DatumGetFloat8(d);
			break;
		case SVEC_BOOL:
			((uint8 *) in->data)[r] = DatumGetBool(d);
			break;
		case SVEC_STRVIEW:
			sift_agg_result_put(TEXTOID, in->data, r, datumCopy(d, false, -1));
			break;
		case SVEC_DATUM:
			((Datum *) in->data)[r] = datumCopy(d, in->typbyval, in->typlen);
			break;
		default:
			((int64 *) in->data)[r] = DatumGetInt64(d);
			break;
	}
}

typedef struct TwoDirectTest
{
	const Var *var;
	double cutoff;
	SiftTwoBinOp op;
} TwoDirectTest;

struct TwoDirectInput
{
	const Var *var;
	const Const *otherwise;
	TwoDirectTest test[SIFT_TWO_BIN_MAX_CLAUSES];
	int ntests;
	bool any;
	bool spine_expr;
};

static bool
direct_test(TwoDirectTest *t, const Node *n, int natts)
{
	const Node *value;
	SiftTwoBinOp op;
	double cutoff = 0;

	if (IsA(n, NullTest) && !((const NullTest *) n)->argisrow)
	{
		const NullTest *test = (const NullTest *) n;

		value = (const Node *) test->arg;
		op = test->nulltesttype == IS_NULL ? STWO_BOP_IS_NULL : STWO_BOP_NOT_NULL;
	}
	else if (IsA(n, OpExpr) && list_length(((const OpExpr *) n)->args) == 2)
	{
		const OpExpr *test = (const OpExpr *) n;
		const Node *left = sift_agg_cells_strip_relabel(linitial(test->args));
		const Node *right = sift_agg_cells_strip_relabel(lsecond(test->args));
		const Node *arg = IsA(left, Const) ? left : right;
		const Oid func = IsA(left, Const) ? get_opcode(get_commutator(test->opno)) : test->opfuncid;

		if (!IsA(arg, Const) || ((const Const *) arg)->consttype != FLOAT8OID || ((const Const *) arg)->constisnull)
			return false;
		value = arg == left ? right : left;
		cutoff = DatumGetFloat8(((const Const *) arg)->constvalue);
		switch (func)
		{
			case F_FLOAT8LT: op = STWO_BOP_LT; break;
			case F_FLOAT8LE: op = STWO_BOP_LE; break;
			case F_FLOAT8GT: op = STWO_BOP_GT; break;
			case F_FLOAT8GE: op = STWO_BOP_GE; break;
			case F_FLOAT8EQ: op = STWO_BOP_EQ; break;
			case F_FLOAT8NE: op = STWO_BOP_NE; break;
			default: return false;
		}
	}
	else
		return false;
	value = sift_agg_cells_strip_relabel(value);
	if (!IsA(value, Var))
		return false;
	const Var *v = (const Var *) value;

	if (v->vartype != FLOAT8OID || v->varno == OUTER_VAR || v->varno == INNER_VAR || v->varattno <= 0 || v->varattno > natts)
		return false;
	*t = (TwoDirectTest) {.var = v,.cutoff = cutoff,.op = op};
	return true;
}

static const Node *
direct_case(TwoDirectInput *in, const CaseExpr *c, int natts)
{
	if (c->arg != NULL || list_length(c->args) != 1 || !IsA(c->defresult, Const) || !((Const *) c->defresult)->constisnull)
		return NULL;
	const CaseWhen *when = linitial_node(CaseWhen, c->args);
	const Node *cond = (const Node *) when->expr;

	if (IsA(cond, BoolExpr))
	{
		const BoolExpr *b = (const BoolExpr *) cond;

		if ((b->boolop != AND_EXPR && b->boolop != OR_EXPR) || list_length(b->args) > lengthof(in->test))
			return NULL;
		in->any = b->boolop == OR_EXPR;
		foreach_ptr(Node, n, b->args)
			if (!direct_test(&in->test[in->ntests++], n, natts))
				return NULL;
	}
	else if (!direct_test(&in->test[in->ntests++], cond, natts))
		return NULL;
	return sift_agg_cells_strip_relabel((const Node *) when->result);
}

static bool
direct_compare(const TwoDirectTest *t, const Datum *values, const bool *nulls)
{
	const int k = t->var->varattno - 1;
	const bool isnull = values == NULL || nulls[k];

	if (t->op == STWO_BOP_IS_NULL)
		return isnull;
	if (t->op == STWO_BOP_NOT_NULL)
		return !isnull;
	if (isnull)
		return false;
	const int cmp = sift_f8_cmp(DatumGetFloat8(values[k]), t->cutoff);

	switch (t->op)
	{
		case STWO_BOP_LT: return cmp < 0;
		case STWO_BOP_LE: return cmp <= 0;
		case STWO_BOP_GT: return cmp > 0;
		case STWO_BOP_GE: return cmp >= 0;
		case STWO_BOP_EQ: return cmp == 0;
		default: return cmp != 0;
	}
}

static bool
direct_keeps(const TwoDirectInput *in, const Datum *values, const bool *nulls)
{
	for (int i = 0; i < in->ntests; i++)
		if (direct_compare(&in->test[i], values, nulls) == in->any)
			return in->any;
	return !in->any;
}

TwoDirectInput *
sift_two_fold_direct_inputs(List *inputs, int natts)
{
	TwoDirectInput *out = palloc0(Max(list_length(inputs), 1) * sizeof(*out));

	foreach_ptr(Node, expr, inputs)
	{
		TwoDirectInput *in = &out[foreach_current_index(expr)];
		const Node *n = sift_agg_cells_strip_relabel(expr);

		if (IsA(n, CaseExpr))
		{
			n = direct_case(in, (const CaseExpr *) n, natts);
			if (n == NULL || (!IsA(n, Const) && (!IsA(n, Var) || ((const Var *) n)->varno == OUTER_VAR)))
				return NULL;
		}
		if (IsA(n, FuncExpr))
		{
			const FuncExpr *fn = (const FuncExpr *) n;

			if ((fn->funcid != F_DATE_TIMESTAMP && fn->funcid != F_DATE_TIMESTAMPTZ) || list_length(fn->args) != 1 ||
				!IsA(linitial(fn->args), Var) || linitial_node(Var, fn->args)->varno != OUTER_VAR)
				return NULL;
			in->spine_expr = true;
			n = linitial(fn->args);
		}
		else if (IsA(n, CoerceViaIO))
		{
			const CoerceViaIO *cast = (const CoerceViaIO *) n;

			if ((cast->resulttype != DATEOID && cast->resulttype != JSONBOID) ||
				!IsA(cast->arg, Var) || ((const Var *) cast->arg)->varno != OUTER_VAR ||
				exprType((const Node *) cast->arg) != TEXTOID)
				return NULL;
			in->spine_expr = true;
			n = (const Node *) cast->arg;
		}
		if (IsA(n, CoalesceExpr))
		{
			const List *args = ((const CoalesceExpr *) n)->args;
			const Node *last = list_length(args) == 2 ? sift_agg_cells_strip_relabel(lsecond(args)) : NULL;

			if (last == NULL || !IsA(last, Const))
				return NULL;
			in->otherwise = (const Const *) last;
			n = sift_agg_cells_strip_relabel(linitial(args));
		}
		if (IsA(n, Var))
		{
			in->var = (const Var *) n;
			if (in->var->varno == INNER_VAR || in->var->varattno <= 0 || (in->var->varno != OUTER_VAR && in->var->varattno > natts))
				return NULL;
		}
		else if (IsA(n, Const) && in->otherwise == NULL)
			in->otherwise = (const Const *) n;
		else
			return NULL;
	}
	return out;
}

int
sift_two_fold_direct_attno(const TwoDirectInput *inputs, int input, bool key)
{
	const TwoDirectInput *in = &inputs[input];

	if ((in->var != NULL && (in->var->varno == OUTER_VAR || in->otherwise != NULL)) ||
		(key && (in->ntests != 0 || in->var == NULL)))
		return -1;
	return in->var == NULL ? 0 : in->var->varattno;
}

bool
sift_two_fold_direct_value(const TwoDirectInput *inputs, int input, const Datum *values, const bool *nulls, Datum *out)
{
	const TwoDirectInput *in = &inputs[input];

	if (in->var != NULL)
	{
		const int k = in->var->varattno - 1;

		if (nulls[k] || !direct_keeps(in, values, nulls))
			return false;
		*out = values[k];
		return true;
	}
	if (in->otherwise->constisnull || !direct_keeps(in, values, nulls))
		return false;
	*out = in->otherwise->constvalue;
	return true;
}

static void
input_vec(TwoFold *f, int i, uint16 n)
{
	TwoIn *in = &f->in[i];
	const bool datum = in->type == SVEC_DATUM;

	f->vec[i] = (SiftVec) {.data = in->data,.valid = in->all_valid ? NULL : in->valid,.len = n,.all_valid = in->all_valid,
		.dense = true,.type = in->type,.typid = datum ? in->typid : InvalidOid,.typlen = datum ? in->typlen : 0,
		.typbyval = datum && in->typbyval};
}

static void
flush(TwoFold *f)
{
	SiftBatchSel *bs = f->bs;
	const uint16 n = f->n;

	if (n == 0)
		return;
	memset(bs->mask, 0, sizeof(bs->mask));
	for (uint16 w = 0; w < n / 64; w++)
		bs->mask[w] = ~UINT64CONST(0);
	if (n % 64 != 0)
		bs->mask[n / 64] = (UINT64CONST(1) << (n % 64)) - 1;
	bs->n_raw = bs->n_active = n;
	bs->all_active = true;
	bs->has_sel = false;
	for (int i = 0; i < f->ninputs; i++)
		input_vec(f, i, n);
	sift_agg_group_update(f->group, bs, f->keyvec, f->argvec);
	f->n = 0;
	MemoryContextReset(f->bcx);
	ResetExprContext(f->econtext);
}

static bool
input_valid(TwoIn *in, uint16 row, bool isnull)
{
	if (row == 0)
	{
		memset(in->valid, 0, sizeof(in->valid));
		in->all_valid = true;
	}
	in->all_valid &= !isnull;
	if (isnull)
		return false;
	in->valid[row >> 6] |= UINT64CONST(1) << (row & 63);
	return true;
}

static void
put_input(TwoIn *in, uint16 row, Datum d, bool isnull)
{
	if (input_valid(in, row, isnull))
		put(in, row, d);
}

static void
put_partial_key(TwoIn *in, uint16 row, const TwoPartialKey *key)
{
	if (!input_valid(in, row, key->isnull))
		return;
	if (in->type == SVEC_STRVIEW)
		((SiftStrView *) in->data)[row] = key->text;
	else if (in->type == SVEC_DATUM)
		((Datum *) in->data)[row] = key->datum;
	else
		put(in, row, key->datum);
}

static void
advance(TwoFold *f, MemoryContext old)
{
	MemoryContextSwitchTo(old);
	f->cells++;
	if (++f->n == SIFT_VEC_LEN)
		flush(f);
}

void
sift_two_fold_partials(TwoFold *f, uint32 disjoint)
{
	Assert(f->cells == 0 && f->group->spec->nsets == 0 && f->group->spec->nkeys > 0);
	f->group->merge_cells = true;
	f->group->dist_count_pieces = disjoint;
}

bool
sift_two_fold_direct_spine(const TwoDirectInput *inputs, int input)
{
	const TwoDirectInput *in = &inputs[input];

	return in->var != NULL && in->var->varno == OUTER_VAR && in->ntests == 0;
}

const Const *
sift_two_fold_direct_const(const TwoDirectInput *inputs, int input)
{
	const TwoDirectInput *in = &inputs[input];

	return in->var == NULL && in->ntests == 0 ? in->otherwise : NULL;
}

bool
sift_two_fold_eval_spine(TwoFold *f, const TwoDirectInput *inputs, int input, TupleTableSlot *spine, Datum *out)
{
	const TwoDirectInput *in = &inputs[input];
	bool		isnull = true;
	Datum		d = 0;

	if (spine != NULL)
	{
		if (in->spine_expr)
		{
			f->econtext->ecxt_outertuple = spine;
			d = ExecEvalExpr(f->in[input].expr, f->econtext, &isnull);
			ResetExprContext(f->econtext);
		}
		else if (in->var != NULL && in->var->varno == OUTER_VAR)
			d = slot_getattr(spine, in->var->varattno, &isnull);
	}
	if (isnull && in->otherwise != NULL)
	{
		d = in->otherwise->constvalue;
		isnull = in->otherwise->constisnull;
	}
	*out = d;
	return !isnull;
}

void
sift_two_fold_merge_vecs(TwoFold *f, SiftVec *const *keyvec, const AggAcc *acc, uint16 n, int distinct,
						 SiftVec *dist_arg, uint64 cells)
{
	if (n == 0)
		return;
	flush(f);
	if (distinct >= 0)
		sift_agg_group_merge_dist(f->group, distinct, keyvec, dist_arg, n);
	else
		sift_agg_group_merge_cells(f->group, keyvec, acc, n);
	f->cells += cells;
}

void
sift_two_fold_merge(TwoFold *f, const SiftAggSpec *spec, const AggAcc *acc, uint16 n, int distinct,
					uint64 cells, TwoPartialRow read, void *arg)
{
	if (n == 0)
		return;
	flush(f);
	const int di = distinct < 0 ? -1 : spec->agg[distinct].arg.attno - 1;
	MemoryContext old = MemoryContextSwitchTo(f->bcx);

	for (uint16 r = 0; r < n; r++)
	{
		TwoPartialKey keys[SIFT_AGG_MAX_KEYS];
		Datum value;

		read(arg, r, keys, &value);
		for (int k = 0; k < spec->nkeys; k++)
			put_partial_key(&f->in[spec->key[k].attno - 1], r, &keys[k]);
		if (di >= 0)
			put_input(&f->in[di], r, value, false);
	}
	for (int k = 0; k < spec->nkeys; k++)
		input_vec(f, spec->key[k].attno - 1, n);
	if (di >= 0)
	{
		input_vec(f, di, n);
		sift_agg_group_merge_dist(f->group, distinct, f->keyvec, &f->vec[di], n);
	}
	else
		sift_agg_group_merge_cells(f->group, f->keyvec, acc, n);
	f->cells += cells;
	MemoryContextSwitchTo(old);
	MemoryContextReset(f->bcx);
}

void
sift_two_fold_values(TwoFold *f, const TwoDirectInput *inputs, const Datum *values, const bool *nulls, TupleTableSlot *spine)
{
	MemoryContext old = MemoryContextSwitchTo(f->bcx);

	f->econtext->ecxt_outertuple = spine;
	for (int i = 0; i < f->ninputs; i++)
	{
		const TwoDirectInput *in = &inputs[i];
		const Var *v = in->var;
		Datum d = 0;
		bool isnull = true;

		if (in->spine_expr && spine != NULL)
			d = ExecEvalExpr(f->in[i].expr, f->econtext, &isnull);
		else if (v != NULL && v->varno == OUTER_VAR && spine != NULL)
			d = slot_getattr(spine, v->varattno, &isnull);
		else if (v != NULL && v->varno != OUTER_VAR && values != NULL && direct_keeps(in, values, nulls))
		{
			d = values[v->varattno - 1];
			isnull = nulls[v->varattno - 1];
		}
		if (isnull && in->otherwise != NULL && (v != NULL || direct_keeps(in, values, nulls)))
		{
			d = in->otherwise->constvalue;
			isnull = in->otherwise->constisnull;
		}
		put_input(&f->in[i], f->n, d, isnull);
	}
	advance(f, old);
}

void
sift_two_fold_cell(TwoFold *f, TupleTableSlot *cell, TupleTableSlot *spine)
{
	MemoryContext old = MemoryContextSwitchTo(f->bcx);

	f->econtext->ecxt_scantuple = cell;
	f->econtext->ecxt_outertuple = spine;
	for (int i = 0; i < f->ninputs; i++)
	{
		bool isnull;
		const Datum d = ExecEvalExpr(f->in[i].expr, f->econtext, &isnull);

		put_input(&f->in[i], f->n, d, isnull);
	}
	advance(f, old);
}

SiftAggGroup *
sift_two_fold_finish(TwoFold *f)
{
	flush(f);
	sift_agg_group_finish(f->group);
	return f->group;
}

SiftAggGroup *
sift_two_fold_group(TwoFold *f)
{
	return f->group;
}

uint64
sift_two_fold_cells(const TwoFold *f)
{
	return f->cells;
}

void
sift_two_fold_set_stream_parallel_batches(TwoFold *f, uint64 batches)
{
	f->stream_parallel_batches = batches;
}

uint64
sift_two_fold_stream_parallel_batches(const TwoFold *f)
{
	return f->stream_parallel_batches;
}

SiftAggSpec *
sift_two_fold_outer_spec(const SiftAggSpec *spec, const SiftTwoExtPlan *plan, bool left_spine, MemoryContext cx)
{
	SiftAggSpec *outer_spec = MemoryContextAlloc(cx, sizeof(SiftAggSpec));
	SiftAggCall *outer_aggs = MemoryContextAlloc(cx, Max(spec->naggs, 1) * sizeof(SiftAggCall));

	*outer_spec = *spec;
	memcpy(outer_aggs, spec->agg, Max(outer_spec->naggs, 1) * sizeof(SiftAggCall));
	for (int j = 0; j < outer_spec->naggs; j++)
		if ((plan->base.rewrite_dist_id >> j) & 1)
			outer_aggs[j].kind = (plan->base.agg[j].src == STWO_AGG_FACT_COUNT && !left_spine)
				? SAGG_COUNT_STAR : SAGG_COUNT;
	outer_spec->agg = outer_aggs;
	return outer_spec;
}

bool
sift_two_fold_arm_projection_raises(PlanState *arm)
{
	if (agg_node_may_raise((Node *) arm->plan->targetlist))
		return true;
	return IsA(arm, SubqueryScanState) &&
		agg_node_may_raise((Node *) ((SubqueryScanState *) arm)->subplan->plan->targetlist);
}

void
sift_two_fold_arm(TwoFold *fold, PlanState *arm, TwoHash *hash)
{
	for (TupleTableSlot *cell = ExecProcNode(arm); !TupIsNull(cell); cell = ExecProcNode(arm))
	{
		if (hash == NULL)
			sift_two_fold_cell(fold, cell, NULL);
		else
		{
			TupleTableSlot *spine;

			sift_two_hash_probe(hash, cell);
			while ((spine = sift_two_hash_next(hash)) != NULL)
				sift_two_fold_cell(fold, cell, spine);
		}
	}
}

void
sift_two_fold_add_dist_pieces(TwoFold *f, uint64 rewrite_ids)
{
	if (f != NULL && rewrite_ids != 0)
		f->group->dist_count_pieces |= rewrite_ids;
}


void
sift_two_run_raw(SiftAggState *ist, SiftAggScanSrc *src, SiftAggGroup *group, ScanKey keys, int nkeys, Snapshot snap)
{
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift agg two raw pass");
	MemoryContext old = MemoryContextSwitchTo(cx);

	if (ist->star != NULL)
		sift_agg_star_open_raw(ist->star);
	do
	{
		src->ops->jsonb->unnest_run(src->spec, group, src->heap, src->index, keys, nkeys, snap, src->router, &ist->stats, ist->star);
		MemoryContextReset(cx);
	} while (ist->star != NULL && sift_agg_star_next_raw(ist->star));
	MemoryContextSwitchTo(old);
	MemoryContextDelete(cx);
}
