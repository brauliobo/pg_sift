/*
 * col/f2/store/quals.c - the quals of the scan of a sift_table as the keys of an index scan and as predicates on its leaves (col/f2/store/scan.h), through the one conversion a sift_col index scan
 * uses (sift_col_key_preds). The clauses are those a plan keeps for the scan of an index: a comparison, an IN list or a null test on an INDEX_VAR attribute, which for a table is the attribute of the table.
 * The operand of a comparison is a constant, a parameter or a stable expression: the last two take their value when the scan starts (sift_f2_store_bind_quals), as the runtime keys of an index scan do.
 * The JSON type and key tests (SiftAggSpec.jsonqual) follow as the keys an index scan makes of them, over the leaves of the table's declared paths.
 */
#include "postgres.h"

#include "access/stratnum.h"
#include "executor/executor.h"
#include "nodes/nodeFuncs.h"
#include "utils/datum.h"
#include "utils/lsyscache.h"
#include "utils/memutils.h"
#include "utils/rel.h"

#include "agg/qual/qual.h"
#include "col/am/preds.h"
#include "col/f2/pred/pred.h"
#include "col/am.h"
#include "col/pg.h"
#include "col/f2/store/scan.h"

static ScanKeyData
key_of_null_test(const NullTest *nt)
{
	ScanKeyData k = {.sk_attno = ((const Var *) nt->arg)->varattno};

	k.sk_flags = SK_ISNULL | (nt->nulltesttype == IS_NULL ? SK_SEARCHNULL : SK_SEARCHNOTNULL);
	return k;
}

/* The key of an operator on a column and an operand: a constant gives its value now, a parameter or a stable expression leaves it to the bind */
static ScanKeyData
key_of_operator(const SiftF2Store *store, Oid opno, Oid collid, int flags, const Var *v, const Node *operand)
{
	int			strategy;
	Oid			lefttype,
				righttype;
	ScanKeyData k = {.sk_flags = flags,.sk_attno = v->varattno,.sk_collation = collid};

		if (IsA(operand, Const))
	{
		k.sk_argument = ((const Const *) operand)->constvalue;
		if (((const Const *) operand)->constisnull)
			k.sk_flags |= SK_ISNULL;
	}
	if (get_op_opfamily_strategy(opno, store->opfamily[v->varattno]) == 0)
	{
		strategy = sift_agg_qual_private_strategy(opno, store->opfamily[v->varattno]);
		righttype = exprType(operand);
	}
	else
		get_op_opfamily_properties(opno, store->opfamily[v->varattno], false, &strategy, &lefttype, &righttype);
	k.sk_strategy = (StrategyNumber) strategy;
	k.sk_subtype = righttype;
	return k;
}

static ScanKeyData
key_of(const SiftF2Store *store, const Node *clause)
{
	if (IsA(clause, NullTest))
		return key_of_null_test((const NullTest *) clause);
	if (IsA(clause, ScalarArrayOpExpr))
	{
		const ScalarArrayOpExpr *sa = (const ScalarArrayOpExpr *) clause;

		return key_of_operator(store, sa->opno, sa->inputcollid, SK_SEARCHARRAY, linitial(sa->args), lsecond(sa->args));
	}
	return key_of_operator(store, ((const OpExpr *) clause)->opno, ((const OpExpr *) clause)->inputcollid, 0, linitial(((const OpExpr *) clause)->args),
						   lsecond(((const OpExpr *) clause)->args));
}

static const Expr *
qual_operand(const Node *clause)
{
	if (IsA(clause, OpExpr))
		return lsecond(((const OpExpr *) clause)->args);
	if (IsA(clause, ScalarArrayOpExpr))
		return lsecond(((const ScalarArrayOpExpr *) clause)->args);
	return NULL;
}

static void
fill_preds(Relation rel, const SiftF2Store *store, SiftStoreQuals *q)
{
	ColKeys		ck = {.defs = store->schema->cols,.ndefs = store->schema->ncols,.first = store->att_first,.idesc = RelationGetDescr(rel),.whole_jsonb = true,.bare_bytea = store->headerless};

	/* check-memory: allow the scan keys of one statement, which the planner passed, and the lanes of their network tests */
	q->preds = palloc(Max(q->nkeys * (1 + SIFT_COL_SHAPE_PREDS), 1) * sizeof(SiftColPred));
	q->possible = sift_col_key_preds(q->keys, q->nkeys, &ck, q->preds);
	q->recheck = ck.recheck;
	q->npreds = q->possible ? sift_f2_net_lane_preds(ck.defs, q->preds, sift_col_preds_keep(q->preds, q->nkeys)) : 0;
}

void
sift_f2_store_key_preds(Relation rel, const SiftF2Store *store, const ScanKeyData *keys, int nkeys, MemoryContext cx, SiftStoreQuals *out)
{
	MemoryContext old = MemoryContextSwitchTo(cx);

	*out = (SiftStoreQuals) {.keys = (ScanKeyData *) keys,.nkeys = nkeys,.cx = cx};
	fill_preds(rel, store, out);
	MemoryContextSwitchTo(old);
}

void
sift_f2_store_compile_quals(Relation rel, const SiftF2Store *store, const List *quals, List *jsonqual, MemoryContext cx, SiftStoreQuals *out)
{
	ScanKeyData *keys = MemoryContextAlloc(cx, Max(list_length(quals) + list_length(jsonqual), 1) * sizeof(ScanKeyData));
	List	   *runtime = NIL;
	int			nkeys = list_length(quals);

	for (int i = 0; i < list_length(quals); i++)
	{
		keys[i] = key_of(store, list_nth(quals, i));
		const Expr *operand = qual_operand(list_nth(quals, i));

		if (operand != NULL && !IsA(operand, Const))
			runtime = lappend_int(runtime, i);
	}
	sift_agg_json_append_scankeys(jsonqual, RelationGetRelid(rel), true, keys, &nkeys);
	if (runtime == NIL)
	{
		sift_f2_store_key_preds(rel, store, keys, nkeys, cx, out);
		return;
	}
	*out = (SiftStoreQuals) {.keys = keys,.nkeys = nkeys,.cx = AllocSetContextCreate(cx, "sift store quals", ALLOCSET_SMALL_SIZES),
	.nrt = list_length(runtime),.rt = MemoryContextAlloc(cx, list_length(runtime) * sizeof(SiftStoreRuntimeKey))};
	for (int i = 0; i < out->nrt; i++)
	{
		const int	k = list_nth_int(runtime, i);
		Expr	   *operand = (Expr *) qual_operand(list_nth(quals, k));

		out->rt[i] = (SiftStoreRuntimeKey) {.key = k,.expr = ExecInitExpr(operand, NULL),.type = exprType((Node *) operand)};
	}
}

void
sift_f2_store_bind_quals(Relation rel, const SiftF2Store *store, SiftStoreQuals *q, ExprContext *econtext)
{
	MemoryContext old;

	if (q->nrt == 0)
		return;
	MemoryContextReset(q->cx);
	ResetExprContext(econtext);
	old = MemoryContextSwitchTo(q->cx);
	for (int i = 0; i < q->nrt; i++)
	{
		ScanKeyData *k = &q->keys[q->rt[i].key];
		int16		len;
		bool		byval,
					isnull;
		Datum		d = ExecEvalExprSwitchContext(q->rt[i].expr, econtext, &isnull);

		get_typlenbyval(q->rt[i].type, &len, &byval);
		k->sk_argument = isnull ? (Datum) 0 : datumCopy(d, byval, len);
		k->sk_flags = isnull ? k->sk_flags | SK_ISNULL : k->sk_flags & ~SK_ISNULL;
	}
	fill_preds(rel, store, q);
	MemoryContextSwitchTo(old);
}
