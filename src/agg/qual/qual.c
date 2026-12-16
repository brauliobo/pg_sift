/*
 * agg/qual/qual.c - the <> and NOT LIKE quals of the aggregate scan (agg/qual/qual.h).
 */
#include "postgres.h"

#include "access/genam.h"
#include "access/stratnum.h"
#include "catalog/pg_type_d.h"
#include "executor/executor.h"
#include "executor/nodeIndexscan.h"
#include "mb/pg_wchar.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "utils/lsyscache.h"

#include "agg/datum.h"
#include "agg/engine.h"
#include "agg/ext.h"
#include "agg/filter/pg.h"
#include "agg/ht/ht.h"
#include "agg/qual/bqual.h"
#include "agg/qual/qual.h"
#include "agg/vexpr.h"
#include "col/am/preds.h"
#include "col/like/simd.h"
#include "core/steps.h"

int
sift_agg_qual_private_strategy(Oid opno, Oid opfamily)
{
	const Oid	neg = get_negator(opno);
	int			strat;

	if (!OidIsValid(neg))
		return 0;
	strat = get_op_opfamily_strategy(neg, opfamily);
	return strat == BTEqualStrategyNumber ? COL_STRAT_NE : strat == COL_STRAT_LIKE ? COL_STRAT_NOT_LIKE : 0;
}

bool
sift_agg_qual_like_exact(const Const *pattern)
{
	const text *t;
	uint8	   *lit;
	uint32		litlen;
	bool		exact;

	if (pattern->constisnull || (GetDatabaseEncoding() != PG_UTF8 && pg_database_encoding_max_length() > 1))
		return false;
	t = DatumGetTextPP(pattern->constvalue);
	lit = palloc(VARSIZE_ANY_EXHDR(t) + 1);
	exact = sift_like_parse((const uint8 *) VARDATA_ANY(t), VARSIZE_ANY_EXHDR(t), lit, &litlen) == SIFT_LIKE_CONTAINS && litlen >= SIFT_LIKE_INFIX_MIN;
	pfree(lit);
	return exact;
}

static bool
is_private(const Node *qual, Relation index)
{
	const OpExpr *op;

	if (!IsA(qual, OpExpr))
		return false;
	op = (const OpExpr *) qual;
	return get_op_opfamily_strategy(op->opno, index->rd_opfamily[((const Var *) linitial(op->args))->varattno - 1]) == 0;
}

void
sift_agg_qual_scankeys(PlanState *ps, List *jsonqual, Relation index, List *quals, int extra, ScanKey *keys, int *nkeys, IndexRuntimeKeyInfo **rtkeys, int *nrt)
{
	List	   *standard = NIL,
			   *own = NIL;
	ScanKey		std_keys;
	IndexRuntimeKeyInfo *std_rt;
	int			nstd = 0,
				nstd_rt = 0,
				at;

	foreach_ptr(Node, qual, quals)
		if (is_private(qual, index))
			own = lappend(own, qual);
		else
			standard = lappend(standard, qual);
	ExecIndexBuildScanKeys(ps, index, standard, false, &std_keys, &nstd, &std_rt, &nstd_rt, NULL, NULL);
	*keys = palloc(Max(nstd + list_length(own) + list_length(jsonqual) + extra, 1) * sizeof(ScanKeyData));
	*rtkeys = palloc(Max(nstd_rt + list_length(own), 1) * sizeof(IndexRuntimeKeyInfo));
	*nrt = nstd_rt;
	memcpy(*keys, std_keys, nstd * sizeof(ScanKeyData));
	for (int i = 0; i < nstd_rt; i++)
	{
		(*rtkeys)[i] = std_rt[i];
		(*rtkeys)[i].scan_key = *keys + (std_rt[i].scan_key - std_keys);
	}
	at = nstd;
	foreach_node(OpExpr, op, own)
	{
		const Var  *v = linitial(op->args);
		Expr	   *arg = lsecond(op->args);
		ScanKey		k = *keys + at++;

		/* Private strategies (<>, NOT LIKE) never invoke sk_func; avoid ScanKeyEntryInitialize(..., InvalidOid) which asserts SK_SEARCHNULL|SK_SEARCHNOTNULL. */
		*k = (ScanKeyData) {
			.sk_attno = v->varattno,
			.sk_strategy = sift_agg_qual_private_strategy(op->opno, index->rd_opfamily[v->varattno - 1]),
			.sk_subtype = exprType((Node *) arg),
			.sk_collation = op->inputcollid
		};
		/* a parameter: ExecIndexEvalRuntimeKeys sets the argument (and SK_ISNULL) before each start of the scan, as for the keys of the operator class */
		if (IsA(arg, Const))
			k->sk_argument = castNode(Const, arg)->constvalue;
		else
			(*rtkeys)[(*nrt)++] = (IndexRuntimeKeyInfo) {.scan_key = k,.key_expr = ExecInitExpr(arg, ps),.key_toastable = TypeIsToastable(exprType((Node *) arg))};
	}
	*nkeys = at;
	sift_agg_json_append_scankeys(jsonqual, RelationGetRelid(index), false, *keys, nkeys);
}

static const Node *
strip_relabel_node(const Node *n)
{
	while (n != NULL && IsA(n, RelabelType))
		n = (const Node *) ((const RelabelType *) n)->arg;
	return n;
}

static const Node *
null_test_arg(const Node *n, NullTestType *testtype)
{
	const NullTest *nt;

	if (n == NULL || !IsA(n, NullTest))
		return NULL;
	nt = (const NullTest *) n;
	if (nt->argisrow)
		return NULL;
	if (testtype != NULL)
		*testtype = nt->nulltesttype;
	return strip_relabel_node((const Node *) nt->arg);
}

bool
sift_agg_qual_eval_null_test(const NullTest *guard, ParamListInfo params, bool *result)
{
	NullTestType testtype;
	const Node *arg = null_test_arg((const Node *) guard, &testtype);

	if (arg == NULL)
		return false;
	if (IsA(arg, Const))
	{
		*result = (testtype == IS_NULL) == ((const Const *) arg)->constisnull;
		return true;
	}
	if (IsA(arg, Param) && ((const Param *) arg)->paramkind == PARAM_EXTERN)
	{
		Datum		value;
		bool		isnull;

		if (!sift_agg_param_value(params, (const Param *) arg, &value, &isnull))
			return false;
		*result = (testtype == IS_NULL) == isnull;
		return true;
	}
	return false;
}

static bool
const_null_test(const Node *n, bool *result)
{
	const Node *arg = null_test_arg(n, NULL);

	return arg != NULL && IsA(arg, Const) && sift_agg_qual_eval_null_test((const NullTest *) n, NULL, result);
}

static bool
param_null_test(const Node *n)
{
	const Node *arg = null_test_arg(n, NULL);

	return arg != NULL && IsA(arg, Param) && ((const Param *) arg)->paramkind == PARAM_EXTERN;
}

Expr *
sift_agg_qual_optional_param(const Expr *clause, NullTest **guard_out)
{
	const List *args;
	const Node *a,
			   *b;

	if (!IsA(clause, BoolExpr) || ((const BoolExpr *) clause)->boolop != OR_EXPR ||
		list_length(((const BoolExpr *) clause)->args) != 2)
		return NULL;
	args = ((const BoolExpr *) clause)->args;
	a = (const Node *) linitial(args);
	b = (const Node *) lsecond(args);
	if (param_null_test(a))
	{
		if (guard_out != NULL)
			*guard_out = unconstify(NullTest *, (const NullTest *) a);
		return (Expr *) b;
	}
	if (param_null_test(b))
	{
		if (guard_out != NULL)
			*guard_out = unconstify(NullTest *, (const NullTest *) b);
		return (Expr *) a;
	}
	return NULL;
}

static bool
rhs_const_or_param(const Node *n, bool allow_param)
{
	if (n == NULL)
		return false;
	if (IsA(n, Const))
		return true;
	return allow_param && IsA(n, Param) && ((const Param *) n)->paramkind == PARAM_EXTERN;
}

static AttrNumber
index_key_att(Relation index, AttrNumber heap_att)
{
	const int	nkeys = IndexRelationGetNumberOfKeyAttributes(index);

	for (int a = 0; a < nkeys; a++)
		if (index->rd_index->indkey.values[a] == heap_att)
			return (AttrNumber) (a + 1);
	return 0;
}

static bool
bq_index_var(Relation index, const Node *l, const Node *r, bool allow_param,
			 const Var **var_out, AttrNumber *att_out, Oid *coltype_out)
{
	const Var  *v;
	AttrNumber	att;

	if (l == NULL || !IsA(l, Var) || !rhs_const_or_param(r, allow_param))
		return false;
	v = (const Var *) l;
	if (v->varno != SIFT_AGG_BQ_RELID || v->varattno <= 0)
		return false;
	att = index_key_att(index, v->varattno);
	if (att == 0)
		return false;
	*var_out = v;
	*att_out = att;
	*coltype_out = getBaseType(TupleDescAttr(RelationGetDescr(index), att - 1)->atttypid);
	return true;
}

static List *
make_index_args(const Var *v, AttrNumber att, const Node *r)
{
	return list_make2(makeVar(INDEX_VAR, att, getBaseType(v->vartype), v->vartypmod, v->varcollid, 0),
					  copyObject((Node *) r));
}

static Expr *
promote_bq_to_indexqual(Relation index, Expr *other, bool allow_param)
{
	if (index == NULL || other == NULL)
		return NULL;
	if (IsA(other, OpExpr))
	{
		OpExpr	   *op = (OpExpr *) other;
		const Node *l;
		const Node *r;
		const Var  *v;
		Oid			opno;
		AttrNumber	att;
		Oid			coltype;
		int			strat;
		OpExpr	   *q;

		if (list_length(op->args) != 2)
			return NULL;
		l = strip_relabel_node((const Node *) linitial(op->args));
		r = strip_relabel_node((const Node *) lsecond(op->args));
		opno = op->opno;
		if (rhs_const_or_param(l, allow_param) && r != NULL && IsA(r, Var))
		{
			const Node *t = l;

			opno = get_commutator(opno);
			if (!OidIsValid(opno))
				return NULL;
			l = r;
			r = t;
		}
		if (!bq_index_var(index, l, r, allow_param, &v, &att, &coltype))
			return NULL;
		strat = get_op_opfamily_strategy(opno, index->rd_opfamily[att - 1]);
		if (strat < BTLessStrategyNumber || strat > BTGreaterStrategyNumber || coltype == NUMERICOID)
			return NULL;
		if (sift_agg_class(coltype) == SAGG_C_TEXT && (strat != BTEqualStrategyNumber || !sift_text_bytes_equal(op->inputcollid)))
			return NULL;
		q = copyObject(op);
		q->opno = opno;
		q->opfuncid = get_opcode(opno);
		q->args = make_index_args(v, att, r);
		return (Expr *) q;
	}
	if (IsA(other, ScalarArrayOpExpr))
	{
		ScalarArrayOpExpr *sa = (ScalarArrayOpExpr *) other;
		const Node *l;
		const Node *r;
		const Var  *v;
		AttrNumber	att;
		Oid			coltype;
		Oid			elemtype;
		ScalarArrayOpExpr *q;

		if (!sa->useOr || !index->rd_indam->amsearcharray || list_length(sa->args) != 2)
			return NULL;
		l = strip_relabel_node((const Node *) linitial(sa->args));
		r = strip_relabel_node((const Node *) lsecond(sa->args));
		if (!bq_index_var(index, l, r, allow_param, &v, &att, &coltype))
			return NULL;
		elemtype = getBaseType(get_element_type(getBaseType(exprType(r))));
		if (!OidIsValid(elemtype) || sift_agg_class(coltype) == SAGG_C_F64 || coltype == NUMERICOID || xtime_pair(coltype, elemtype))
			return NULL;
		if (get_op_opfamily_strategy(sa->opno, index->rd_opfamily[att - 1]) != BTEqualStrategyNumber)
			return NULL;
		if (sift_agg_class(coltype) == SAGG_C_TEXT && !sift_text_bytes_equal(sa->inputcollid))
			return NULL;
		q = copyObject(sa);
		q->args = make_index_args(v, att, r);
		return (Expr *) q;
	}
	return NULL;
}

static Expr *
optional_or_other(const Expr *clause, bool param_mode, bool *guard_out)
{
	const List *args;
	const Node *a,
			   *b;

	if (param_mode)
		return sift_agg_qual_optional_param(clause, NULL);
	if (!IsA(clause, BoolExpr) || ((const BoolExpr *) clause)->boolop != OR_EXPR ||
		list_length(((const BoolExpr *) clause)->args) != 2)
		return NULL;
	args = ((const BoolExpr *) clause)->args;
	a = (const Node *) linitial(args);
	b = (const Node *) lsecond(args);
	if (const_null_test(a, guard_out))
		return (Expr *) b;
	if (const_null_test(b, guard_out))
		return (Expr *) a;
	return NULL;
}

bool
sift_agg_qual_plan_optional(const SiftAggSpec *spec, Relation index, List **indexqual_out, List **vqual_out, int *prune_n_out)
{
	List	   *extra_iq = NIL;
	List	   *out_vqual = NIL;
	int			new_prune_n = 0;
	bool		changed = false;

	if (index == NULL || spec->vqual == NIL || spec->vqual_prune_n <= 0)
		return false;
	SIFT_LINEAR_WALK(vqual_w, list_length(spec->vqual));
	foreach_ptr(Expr, clause, spec->vqual)
	{
		const int	idx = foreach_current_index(clause);
		Expr	   *other = idx < spec->vqual_prune_n ? optional_or_other(clause, true, NULL) : NULL;

		SIFT_WALK_STEP(vqual_w);

		if (other != NULL)
		{
			Expr	   *iq = promote_bq_to_indexqual(index, other, true);

			if (iq != NULL)
			{
				extra_iq = lappend(extra_iq, iq);
				changed = true;
				continue;
			}
		}
		out_vqual = lappend(out_vqual, clause);
		if (idx < spec->vqual_prune_n)
			new_prune_n++;
	}
	if (!changed)
		return false;
	*indexqual_out = list_concat(list_copy(spec->indexqual), extra_iq);
	*vqual_out = out_vqual;
	*prune_n_out = new_prune_n;
	return true;
}

bool
sift_agg_qual_specialize_optional(SiftAggSpec *spec, Relation index, bool allow_ext_where)
{
	List	   *out_vqual = NIL;
	int			new_prune_n = 0;
	bool		changed = false;

	if (spec->vqual == NIL || spec->vqual_prune_n <= 0)
		return false;
	SIFT_LINEAR_WALK(vqual_w, list_length(spec->vqual));
	foreach_ptr(Expr, clause, spec->vqual)
	{
		const int	idx = foreach_current_index(clause);
		bool		guard = false;
		Expr	   *other = idx < spec->vqual_prune_n ? optional_or_other(clause, false, &guard) : NULL;

		SIFT_WALK_STEP(vqual_w);

		if (other != NULL)
		{
			changed = true;
			if (guard)
				continue;
			{
				Expr	   *iq = promote_bq_to_indexqual(index, other, false);

				if (iq != NULL)
				{
					if (spec->ext != NULL && spec->ext->unnest)
					{
						SiftClause	cl;

						if (allow_ext_where && sift_agg_clause_make(CurrentMemoryContext, list_make1(iq), spec, &cl, NULL))
						{
							spec->ext->where = lappend(list_copy(spec->ext->where), iq);
							continue;
						}
					}
					else
					{
						spec->indexqual = lappend(list_copy(spec->indexqual), iq);
						continue;
					}
				}
			}
			out_vqual = lappend(out_vqual, other);
			new_prune_n++;
			continue;
		}
		out_vqual = lappend(out_vqual, clause);
		if (idx < spec->vqual_prune_n)
			new_prune_n++;
	}
	if (changed)
	{
		spec->vqual = out_vqual;
		spec->vqual_prune_n = new_prune_n;
	}
	return changed;
}
