/*
 * col/f2/agg/unnest/where.c - the quals of the table an unnest reads (SiftAggExt.where) as predicates of the leaves of the index, and the equalities of the elements every row it keeps has
 * (sift_agg_ext_required_elems) as predicates of the element leaves, which the pull of the unnest prunes its granules by.
 */
/* check-memory: allow-allocs the keys and predicates follow the quals of one statement */
#include "postgres.h"

#include "catalog/pg_am_d.h"
#include "commands/defrem.h"
#include "executor/executor.h"
#include "executor/nodeSubplan.h"
#include "miscadmin.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"
#include "utils/array.h"
#include "utils/lsyscache.h"

#include "agg/ht/ht.h"
#include "agg/pg_exec.h"
#include "agg/qual/qual.h"
#include "agg/unnest/jsonb.h"
#include "agg/unnest/test.h"
#include "col/am/preds.h"
#include "col/f2/agg/scan_int.h"
#include "col/f2/point_dir.h"
#include "col/f2/store/store.h"
#include "col/f2/agg/unnest/int.h"
#include "core/limits.h"
#include "core/steps.h"

static const Node *
strip_relabel(const Node *n)
{
	while (n != NULL && IsA(n, RelabelType))
		n = (const Node *) ((const RelabelType *) n)->arg;
	return n;
}

static bool
eval_where_rhs(EState *estate, const Node *rhs, Oid *typid_out, Datum *val_out, bool *isnull_out)
{
	rhs = strip_relabel(rhs);
	if (rhs == NULL)
		return false;
	if (IsA(rhs, Const))
	{
		const Const *c = (const Const *) rhs;

		*typid_out = c->consttype;
		*val_out = c->constvalue;
		*isnull_out = c->constisnull;
		return true;
	}
	if (IsA(rhs, Param) && estate != NULL)
	{
		const Param *p = (const Param *) rhs;

		if (p->paramkind == PARAM_EXTERN && estate->es_param_list_info != NULL)
		{
			ExprState  *es = ExecInitExpr((Expr *) rhs, NULL);

			*typid_out = p->paramtype;
			*val_out = ExecEvalExpr(es, GetPerTupleExprContext(estate), isnull_out);
			return true;
		}
		if (p->paramkind == PARAM_EXEC && estate->es_param_exec_vals != NULL &&
			estate->es_plannedstmt != NULL &&
			p->paramid >= 0 && p->paramid < list_length(estate->es_plannedstmt->paramExecTypes))
		{
			ParamExecData *prm = &estate->es_param_exec_vals[p->paramid];

			if (prm->execPlan != NULL)
				ExecSetParamPlan(prm->execPlan, GetPerTupleExprContext(estate));
			*typid_out = p->paramtype;
			*val_out = prm->value;
			*isnull_out = prm->isnull;
			return true;
		}
	}
	return false;
}

static AttrNumber
where_var_attno(Relation host, const SiftF2Store *store, const Node *arg, bool bq_vars)
{
	const Var  *v;
	const int	natts = store != NULL ? RelationGetNumberOfAttributes(host) : IndexRelationGetNumberOfKeyAttributes(host);

	if (arg == NULL || !IsA(arg, Var))
		return 0;
	v = (const Var *) arg;
	if (store != NULL)
	{
		if (bq_vars && (v->varno != SIFT_AGG_BQ_RELID || v->varlevelsup != 0))
			return 0;
		return (v->varattno >= 1 && v->varattno <= natts &&
				!TupleDescAttr(RelationGetDescr(host), v->varattno - 1)->attisdropped) ? v->varattno : 0;
	}
	if (!bq_vars)
		return (v->varattno >= 1 && v->varattno <= natts) ? v->varattno : 0;
	if (v->varno != SIFT_AGG_BQ_RELID || v->varlevelsup != 0 || v->varattno < 1)
		return 0;
	for (int i = 0; i < natts; i++)
		if (host->rd_index->indkey.values[i] == v->varattno)
			return i + 1;
	return 0;
}

static bool
vqual_array_bounded(Datum arr_datum)
{
	ArrayType  *arr = DatumGetArrayTypeP(arr_datum);
	const int	nitems = ArrayGetNItems(ARR_NDIM(arr), ARR_DIMS(arr));
	const Size	wm_cap = ((Size) work_mem * 1024 / 4) / sizeof(SiftColValue);
	const int	limit = (int) Min((Size) sift_limit(point_values, SIFT_POINT_MAX_VALUES), wm_cap);

	return nitems == 0 || nitems <= limit;
}

/* a qual of the table on a column of the index or sift_table (a comparison, an IN list or a null test with constants or params) as the key a scan has of it; false for a virtual column and an OR */
static bool
where_key(Relation host, const SiftF2Store *store, EState *estate, const Node *q, bool bq_vars, ScanKeyData *k)
{
	const Node *arg;
	const Node *rhs;
	AttrNumber	att;
	Oid			opno;
	Oid			opfamily;
	Oid			rhstype;
	Datum		rhsval;
	bool		rhsisnull;
	int			strategy;
	Oid			lefttype,
				righttype;

	if (!IsA(q, NullTest) && !IsA(q, OpExpr) && !IsA(q, ScalarArrayOpExpr))
		return false;
	if (IsA(q, NullTest))
	{
		const NullTest *nt = (const NullTest *) q;

		if (nt->argisrow)
			return false;
		att = where_var_attno(host, store, strip_relabel((const Node *) nt->arg), bq_vars);
		if (att == 0)
			return false;
		*k = (ScanKeyData) {.sk_attno = att,
			.sk_flags = SK_ISNULL | (nt->nulltesttype == IS_NULL ? SK_SEARCHNULL : SK_SEARCHNOTNULL)};
		return true;
	}
	if (IsA(q, ScalarArrayOpExpr))
	{
		const ScalarArrayOpExpr *sa = (const ScalarArrayOpExpr *) q;

		if (!sa->useOr || list_length(sa->args) != 2)
			return false;
		opno = sa->opno;
		arg = strip_relabel((const Node *) linitial(sa->args));
		rhs = (const Node *) lsecond(sa->args);
	}
	else
	{
		const OpExpr *op = (const OpExpr *) q;

		if (list_length(op->args) != 2)
			return false;
		opno = op->opno;
		arg = strip_relabel((const Node *) linitial(op->args));
		rhs = (const Node *) lsecond(op->args);
		if (where_var_attno(host, store, arg, bq_vars) == 0 && where_var_attno(host, store, strip_relabel(rhs), bq_vars) != 0)
		{
			opno = get_commutator(opno);
			if (!OidIsValid(opno))
				return false;
			rhs = (const Node *) linitial(op->args);
			arg = strip_relabel((const Node *) lsecond(op->args));
		}
	}
	att = where_var_attno(host, store, arg, bq_vars);
	if (att == 0)
		return false;
	opfamily = store != NULL ? store->opfamily[att] : host->rd_opfamily[att - 1];
	if (!OidIsValid(opfamily))
		return false;
	if (!eval_where_rhs(estate, rhs, &rhstype, &rhsval, &rhsisnull))
		return false;
	*k = (ScanKeyData) {.sk_attno = att};
	if (get_op_opfamily_strategy(opno, opfamily) == 0)
		strategy = sift_agg_qual_private_strategy(opno, opfamily);
	else
		get_op_opfamily_properties(opno, opfamily, false, &strategy, &lefttype, &righttype);
	k->sk_strategy = (StrategyNumber) strategy;
	k->sk_subtype = rhstype;
	k->sk_collation = exprInputCollation((const Node *) q);
	k->sk_argument = rhsval;
	k->sk_flags = (IsA(q, ScalarArrayOpExpr) ? SK_SEARCHARRAY : 0) | (rhsisnull ? SK_ISNULL : 0);
	if (bq_vars && (k->sk_flags & SK_SEARCHARRAY) && !(k->sk_flags & SK_ISNULL) && !vqual_array_bounded(rhsval))
		return false;
	return strategy != 0;
}

static bool
where_jtext_key(const UnLeaves *r, EState *estate, const Node *q, SiftColPred *p)
{
	const OpExpr *op;
	const Var  *v;
	Oid			rhstype;
	Datum		rhsval;
	bool		rhsisnull;
	const SiftColDef *d;
	int			leaf;
	Oid			family;
	SiftColValue *val;

	if (!IsA(q, OpExpr))
		return false;
	op = (const OpExpr *) q;
	if (list_length(op->args) != 2 || !IsA(linitial(op->args), Var) ||
		!eval_where_rhs(estate, (const Node *) lsecond(op->args), &rhstype, &rhsval, &rhsisnull))
		return false;
	v = (const Var *) linitial(op->args);
	if (v->varattno < SIFT_AGG_JTEXT_VATT || v->varattno >= SIFT_AGG_JTEXT_VATT + r->schema->ncols ||
		v->vartype != TEXTOID || rhsisnull || rhstype != TEXTOID)
		return false;
	leaf = v->varattno - SIFT_AGG_JTEXT_VATT;
	d = &r->schema->cols[leaf];
	if (d->parent >= 0 || d->lane != 0 || sift_col_def_is_wide(d) || d->kind != SIFT_COLK_SCALAR ||
		d->store != SIFT_COLS_STR || d->type != SIFT_COLT_TEXT)
		return false;
	family = get_opclass_family(GetDefaultOpClass(TEXTOID, BTREE_AM_OID));
	if (get_op_opfamily_strategy(op->opno, family) != BTEqualStrategyNumber || !sift_text_bytes_equal(op->inputcollid))
		return false;
	val = palloc0(sizeof(SiftColValue));
	key_value(TEXTOID, -1, rhsval, val);
	*p = (SiftColPred) {.col = leaf,.op = SIFT_COLOP_EQ,.nvals = 1,.vals = val,.collid = op->inputcollid};
	return true;
}

typedef struct OrAttr
{
	Oid			elemtype;
	Oid			collid;
	Datum	   *vals;
	int			nvals;
	int			cap;
	bool		active;
	bool		allow_null;
} OrAttr;

static bool
flatten_bool_args(const Node *n, BoolExprType op, List **out, int limit)
{
	check_stack_depth();
	n = strip_relabel(n);
	if (n != NULL && IsA(n, BoolExpr) && ((const BoolExpr *) n)->boolop == op)
	{
		const BoolExpr *be = (const BoolExpr *) n;

		SIFT_LINEAR_WALK(arg_w, list_length(be->args));
		foreach_ptr(Node, arg, be->args)
		{
			SIFT_WALK_STEP(arg_w);
			if (!flatten_bool_args(arg, op, out, limit))
				return false;
		}
		return true;
	}
	*out = lappend(*out, (void *) n);
	return list_length(*out) <= limit;
}

static bool
or_cand_append(OrAttr *c, const Datum *vals, int nvals, int limit)
{
	if (c->nvals + nvals > limit)
		return false;
	if (c->nvals + nvals > c->cap)
	{
		int			ncap = Max(c->cap * 2, c->nvals + nvals);

		c->vals = c->vals == NULL ? palloc(ncap * sizeof(Datum)) : repalloc(c->vals, ncap * sizeof(Datum));
		c->cap = ncap;
	}
	memcpy(c->vals + c->nvals, vals, nvals * sizeof(Datum));
	c->nvals += nvals;
	return true;
}

/* Collect bounded equality/IN restrictions proven by one OR arm; marks empty if a conjunct is provably false. */
static void
or_arm_collect(Relation host, const SiftF2Store *store, EState *estate, const Node *arm, bool bq_vars, int limit,
			   OrAttr *att, bool *empty_out, bool *safe_out, bool *exact_out)
{
	List	   *terms = NIL;
	bool		empty = false;
	bool		safe = true;
	bool		exact;

	if (!flatten_bool_args(arm, AND_EXPR, &terms, limit))
	{
		*empty_out = false;
		*safe_out = false;
		*exact_out = false;
		return;
	}
	exact = list_length(terms) == 1;
	SIFT_LINEAR_WALK(term_w, list_length(terms));
	foreach_ptr(Node, t, terms)
	{
		ScanKeyData k;
		OrAttr	   *slot;
		const Node *tn = strip_relabel(t);

		SIFT_WALK_STEP(term_w);
		if (tn == NULL)
		{
			safe = false;
			exact = false;
			continue;
		}
		if (IsA(tn, Const))
		{
			const Const *c = (const Const *) tn;

			if (c->consttype == BOOLOID && (c->constisnull || !DatumGetBool(c->constvalue)))
				empty = true;
			else
				exact = false;
			continue;
		}
		if (!where_key(host, store, estate, tn, bq_vars, &k))
		{
			safe = false;
			exact = false;
			continue;
		}
		slot = &att[k.sk_attno - 1];
		if (k.sk_flags & SK_SEARCHNULL)
		{
			if (slot->active && !slot->allow_null)
				empty = true;
			else if (!slot->active)
				*slot = (OrAttr) {.active = true,.allow_null = true};
			continue;
		}
		if (k.sk_flags & SK_SEARCHNOTNULL)
		{
			if (slot->active && slot->allow_null)
				empty = true;
			exact = false;
			continue;
		}
		if (k.sk_flags & SK_ISNULL)
		{
			empty = true;
			continue;
		}
		if (k.sk_strategy != BTEqualStrategyNumber)
		{
			if (slot->active && slot->allow_null)
				empty = true;
			exact = false;
			continue;
		}
		if (k.sk_flags & SK_SEARCHARRAY)
		{
			ArrayType  *arr = DatumGetArrayTypeP(k.sk_argument);
			Oid			etype = ARR_ELEMTYPE(arr);
			int16		len;
			bool		byval;
			char		align;
			Datum	   *el;
			bool	   *nl;
			int			n,
						m = 0;

			get_typlenbyvalalign(etype, &len, &byval, &align);
			deconstruct_array(arr, etype, len, byval, align, &el, &nl, &n);
			{
				SIFT_DISJOINT_WALK(el_w, n);
				for (int j = 0; j < n; j++)
				{
					SIFT_WALK_STEP(el_w);
					if (!nl[j])
						el[m++] = el[j];
				}
			}
			if (m == 0 || (slot->active && slot->allow_null))
				empty = true;
			else if (m <= limit && (!slot->active || m < slot->nvals))
				*slot = (OrAttr) {.elemtype = etype,.collid = k.sk_collation,.vals = el,.nvals = m,.cap = n,.active = true};
		}
		else if (slot->active && slot->allow_null)
			empty = true;
		else if (!slot->active || 1 < slot->nvals)
		{
			Datum	   *el = palloc_object(Datum);

			*el = k.sk_argument;
			*slot = (OrAttr) {.elemtype = k.sk_subtype,.collid = k.sk_collation,.vals = el,.nvals = 1,.cap = 1,.active = true};
		}
	}
	*empty_out = empty;
	*safe_out = safe;
	*exact_out = exact;
}

/* Bounded necessary per-key equality/IN/IS NULL restrictions implied by every satisfiable arm of an OR expression. */
static int
where_or_keys(Relation host, const SiftF2Store *store, EState *estate, const BoolExpr *or_expr, bool bq_vars,
			  ScanKeyData *out, bool *allow_null_out, bool *empty_out, bool *exact_out)
{
	const int	natts = store != NULL ? RelationGetNumberOfAttributes(host) : IndexRelationGetNumberOfKeyAttributes(host);
	const int	limit = sift_limit(point_values, SIFT_POINT_MAX_VALUES);
	List	   *arms = NIL;
	OrAttr		cands[INDEX_MAX_KEYS];
	bool		have_arm = false;
	bool		all_empty_safe = true;
	bool		all_exact = true;
	int			nout = 0;

	*empty_out = false;
	if (exact_out != NULL)
		*exact_out = false;
	if (natts <= 0 || natts > INDEX_MAX_KEYS || or_expr->args == NIL || contain_volatile_functions((Node *) or_expr))
		return 0;
	if (!flatten_bool_args((const Node *) or_expr, OR_EXPR, &arms, limit))
		return 0;
	memset(cands, 0, sizeof(cands));
	SIFT_LINEAR_WALK(arm_w, list_length(arms));
	foreach_ptr(Node, arm, arms)
	{
		OrAttr		arm_att[INDEX_MAX_KEYS];
		bool		arm_empty = false;
		bool		arm_safe = true;
		bool		arm_exact = false;

		SIFT_WALK_STEP(arm_w);
		memset(arm_att, 0, sizeof(arm_att));
		or_arm_collect(host, store, estate, arm, bq_vars, limit, arm_att, &arm_empty, &arm_safe, &arm_exact);
		if (arm_empty)
		{
			all_empty_safe &= arm_safe;
			all_exact &= arm_safe;
			continue;
		}
		all_empty_safe = false;
		all_exact &= arm_exact;
		if (!have_arm)
		{
			SIFT_FIXED_WALK(att_w, INDEX_MAX_KEYS);
			for (int i = 0; i < natts; i++)
			{
				SIFT_WALK_STEP(att_w);
				if (arm_att[i].active)
				{
					cands[i] = (OrAttr) {.elemtype = arm_att[i].elemtype,.collid = arm_att[i].collid,.active = true,.allow_null = arm_att[i].allow_null};
					if (arm_att[i].nvals > 0)
						cands[i].active = or_cand_append(&cands[i], arm_att[i].vals, arm_att[i].nvals, limit);
				}
			}
			have_arm = true;
		}
		else
		{
			bool		any_active = false;

			SIFT_FIXED_WALK(att_w, INDEX_MAX_KEYS);
			for (int i = 0; i < natts; i++)
			{
				SIFT_WALK_STEP(att_w);
				if (!cands[i].active)
					continue;
				if (!arm_att[i].active)
				{
					cands[i].active = false;
					continue;
				}
				cands[i].allow_null |= arm_att[i].allow_null;
				if (arm_att[i].nvals > 0)
				{
					if (cands[i].nvals == 0)
					{
						cands[i].elemtype = arm_att[i].elemtype;
						cands[i].collid = arm_att[i].collid;
					}
					else if (arm_att[i].elemtype != cands[i].elemtype || arm_att[i].collid != cands[i].collid)
					{
						cands[i].active = false;
						continue;
					}
					if (!or_cand_append(&cands[i], arm_att[i].vals, arm_att[i].nvals, limit))
					{
						cands[i].active = false;
						continue;
					}
				}
				any_active = true;
			}
			if (!any_active)
				return 0;
		}
	}
	if (!have_arm)
	{
		*empty_out = all_empty_safe;
		return 0;
	}
	for (int i = 0; i < natts; i++)
	{
		if (!cands[i].active)
			continue;
		if (cands[i].nvals == 0)
		{
			if (!cands[i].allow_null)
				continue;
			if (allow_null_out != NULL)
				allow_null_out[nout] = false;
			out[nout++] = (ScanKeyData) {.sk_attno = i + 1,.sk_flags = SK_ISNULL | SK_SEARCHNULL};
			continue;
		}
		if (cands[i].allow_null && allow_null_out == NULL)
			continue;
		if (cands[i].nvals == 1)
		{
			if (allow_null_out != NULL)
				allow_null_out[nout] = cands[i].allow_null;
			out[nout++] = (ScanKeyData) {.sk_attno = i + 1,.sk_strategy = BTEqualStrategyNumber,
				.sk_subtype = cands[i].elemtype,.sk_collation = cands[i].collid,.sk_argument = cands[i].vals[0]};
		}
		else
		{
			Oid			arrtype = get_array_type(cands[i].elemtype);
			int16		typlen;
			bool		typbyval;
			char		typalign;
			ArrayType  *arr;

			if (!OidIsValid(arrtype))
				continue;
			get_typlenbyvalalign(cands[i].elemtype, &typlen, &typbyval, &typalign);
			arr = construct_array(cands[i].vals, cands[i].nvals, cands[i].elemtype, typlen, typbyval, typalign);
			if (allow_null_out != NULL)
				allow_null_out[nout] = cands[i].allow_null;
			out[nout++] = (ScanKeyData) {.sk_attno = i + 1,.sk_strategy = BTEqualStrategyNumber,
				.sk_subtype = arrtype,.sk_collation = cands[i].collid,.sk_argument = PointerGetDatum(arr),.sk_flags = SK_SEARCHARRAY};
		}
	}
	if (exact_out != NULL)
		*exact_out = all_exact && nout == 1;
	return nout;
}

static bool
or_empty_zone(const SiftColSchema *schema, SiftColPrune *out)
{
	SIFT_LINEAR_WALK(col_w, schema->ncols);
	for (int i = 0; i < schema->ncols; i++)
	{
		const SiftColDef *d = &schema->cols[i];

		SIFT_WALK_STEP(col_w);
		if (d->parent < 0 && d->lane == 0 && d->store == SIFT_COLS_INT && !sift_col_def_is_wide(d))
		{
			SiftColPred *p = palloc_object(SiftColPred);

			*p = (SiftColPred) {.col = i,.op = SIFT_COLOP_IN,.nvals = 0};
			*out = (SiftColPrune) {.preds = p,.npreds = 1};
			return true;
		}
	}
	return false;
}

/* Bounded necessary per-key zone predicates implied by every satisfiable arm of an OR qual in scalar zone selection. */
bool
sift_f2_agg_or_zone_test(Relation host, const SiftF2Store *store, const SiftColSchema *schema,
						 const int *first, EState *estate, const BoolExpr *or_expr, SiftColPrune *out)
{
	ScanKeyData keys[INDEX_MAX_KEYS];
	bool		or_empty = false;
	const int	n = where_or_keys(host, store, estate, or_expr, true, keys, NULL, &or_empty, NULL);
	ColKeys		ck = {
		.defs = schema->cols,
		.ndefs = schema->ncols,
		.first = first,
		.idesc = RelationGetDescr(host),
		.whole_jsonb = store != NULL,
		.bare_bytea = store != NULL && store->headerless
	};
	SiftColPred *preds;
	int			kept;

	if (or_empty)
		return or_empty_zone(schema, out);
	if (n == 0)
		return false;
	preds = palloc(n * sizeof(SiftColPred));
	if (!sift_col_key_preds(keys, n, &ck, preds))
		return or_empty_zone(schema, out);
	kept = sift_col_preds_keep(preds, n);
	if (kept == 0)
		return false;
	*out = (SiftColPrune) {.preds = preds,.npreds = kept};
	return true;
}

static SiftUnnestQualsState
parse_quals_ctx(Relation host, UnRun *u, EState *estate, const UnLeaves *r, const List *where, const List *vqual, int vqual_prune_n, ScanKey star, int nstar,
				const SiftColPred **preds_out, int *npred_out, List **vqual_exact_out)
{
	ColKeys		ck = {.defs = r->schema->cols,.ndefs = r->schema->ncols,.first = r->first,.idesc = RelationGetDescr(host)};
	const int	natts = Max(IndexRelationGetNumberOfKeyAttributes(host), 1);
	const int	vq_lim = Min(list_length(vqual), Max(vqual_prune_n, 0));
	const int	cap = Max(nstar + (list_length(where) + vq_lim) * natts, 1);
	ScanKeyData *keys = palloc(cap * sizeof(ScanKeyData));
	SiftColPred *preds;
	SiftColPred *jpreds = palloc(Max(list_length(where), 1) * sizeof(SiftColPred));
	List	   *vq_cands = NIL;
	bool		all_exact = true;
	int			n = 0,
				nj = 0,
				kept = 0,
				vq_i = 0,
				pv_group = 0;

	if (vqual_exact_out != NULL)
		*vqual_exact_out = NIL;

	for (; n < nstar; n++)
		keys[n] = star[n];
	{
		SIFT_LINEAR_WALK(where_w, list_length(where));
		foreach_ptr(Node, q, where)
		{
			SIFT_WALK_STEP(where_w);
			if (where_key(host, NULL, estate, q, false, &keys[n]))
				n++;
			else if (where_jtext_key(r, estate, q, &jpreds[nj]))
				nj++;
			else if (IsA(q, BoolExpr) && ((const BoolExpr *) q)->boolop == OR_EXPR)
			{
				bool		or_empty = false;
				bool		or_exact = false;
				const int	nor = where_or_keys(host, NULL, estate, (const BoolExpr *) q, false, &keys[n], NULL, &or_empty, &or_exact);

				if (or_empty)
				{
					*npred_out = 0;
					*preds_out = NULL;
					return SIFT_UNNEST_QUALS_EMPTY;
				}
				if (!or_exact)
					all_exact = false;
				n += nor;
			}
			else
				all_exact = false;
		}
	}
	{
		SIFT_LINEAR_WALK(vqual_w, list_length(vqual));
		foreach_ptr(Node, q, vqual)
		{
			SIFT_WALK_STEP(vqual_w);
			if (vq_i++ >= vq_lim)
				break;
			if (where_key(host, NULL, estate, q, true, &keys[n]))
			{
				if (u != NULL && ((keys[n].sk_flags & SK_SEARCHNULL) ||
								  (!(keys[n].sk_flags & (SK_ISNULL | SK_SEARCHNOTNULL)) && keys[n].sk_strategy == BTEqualStrategyNumber)))
					sift_f2_unnest_pre_vet_add(u, r, &keys[n], false, &pv_group);
				if (IsA(q, ScalarArrayOpExpr) && keys[n].sk_strategy == BTEqualStrategyNumber)
					vq_cands = lappend(vq_cands, (void *) q);
				else
					all_exact = false;
				n++;
			}
			else if (IsA(q, BoolExpr) && ((const BoolExpr *) q)->boolop == OR_EXPR)
			{
				bool		or_empty = false;
				bool		or_exact = false;
				ScanKeyData or_keys[INDEX_MAX_KEYS];
				bool		or_null[INDEX_MAX_KEYS];
				const int	nor = where_or_keys(host, NULL, estate, (const BoolExpr *) q, true, or_keys, or_null, &or_empty, &or_exact);

				if (or_empty)
				{
					*npred_out = 0;
					*preds_out = NULL;
					return SIFT_UNNEST_QUALS_EMPTY;
				}
				SIFT_FIXED_WALK(or_k_w, INDEX_MAX_KEYS);
				for (int k = 0; k < nor; k++)
				{
					SIFT_WALK_STEP(or_k_w);
					if (u != NULL)
						sift_f2_unnest_pre_vet_add(u, r, &or_keys[k], or_null[k], &pv_group);
					if (!or_null[k] && n < cap)
					{
						if (!or_exact)
							all_exact = false;
						keys[n++] = or_keys[k];
					}
				}
			}
		}
	}
	preds = palloc(Max(n + nj, 1) * sizeof(SiftColPred));
	if (n > 0 && !sift_col_key_preds(keys, n, &ck, preds))
	{
		*npred_out = 0;
		*preds_out = NULL;
		return SIFT_UNNEST_QUALS_EMPTY;
	}
	kept = n > 0 ? sift_col_preds_keep(preds, n) : 0;
	for (int i = 0; i < nj; i++)
		preds[kept + i] = jpreds[i];
	*npred_out = kept + nj;
	*preds_out = preds;
	if (!ck.recheck && kept == n)
	{
		if (vqual_exact_out != NULL)
			*vqual_exact_out = vq_cands;
		if (all_exact)
			return SIFT_UNNEST_QUALS_EXACT;
	}
	return SIFT_UNNEST_QUALS_PARTIAL;
}

SiftUnnestQualsState
sift_f2_unnest_parse_quals(Relation host, const UnLeaves *r, const List *where, ScanKey star, int nstar,
						   const SiftColPred **preds_out, int *npred_out)
{
	return parse_quals_ctx(host, NULL, NULL, r, where, NIL, 0, star, nstar, preds_out, npred_out, NULL);
}

bool
sift_f2_unnest_in_dim_keys(const SiftColPred *in, const SiftStarDim *dim)
{
	const SiftStarPush push = sift_star_push(dim, 0);

	if (push.kind != SSP_EXACT || push.nkeys == 0 || in->nvals == 0)
		return false;
	for (int i = 0; i < in->nvals; i++)
		if (!sift_set_meets_i64(push.keys, push.nkeys, in->vals[i].v.i, in->vals[i].v.i))
			return false;
	return true;
}

SiftUnnestQualsState
sift_f2_unnest_where_preds(UnRun *u, const UnLeaves *r, ScanKey star, int nstar, SiftF2PullSpec *ps)
{
	EState	   *estate = u->econtext != NULL ? u->econtext->ecxt_estate :
		(u->spec->exec != NULL && u->spec->exec->ps != NULL ? u->spec->exec->ps->state : NULL);

	return parse_quals_ctx(u->host, u, estate, r, u->x->where, u->spec->vqual, u->spec->vqual_prune_n, star, nstar, &ps->pred, &ps->npred, &u->vqual_exact);
}

void
sift_f2_unnest_star_zones(UnRun *u, const UnLeaves *r, SiftF2PullSpec *ps)
{
	SiftColPrune *zones;
	int			nzones = 0;

	if (u->star == NULL)
		return;
	zones = palloc((SIFT_STAR_MAX_DIMS * SIFT_STAR_MAX_KEYS) * sizeof(SiftColPrune));
	sift_f2_agg_star_zone_tests(u->star, r->schema, r->first, u->table, zones, &nzones);
	if (nzones > 0)
	{
		ps->zones = zones;
		ps->nzones = nzones;
	}
	else
		pfree(zones);
}

/* value i of what the keys of column k of the table prove, as a constant of the leaf of the element */
static SiftColValue
push_value(const SiftStarDim *d, int k, const SiftStarPush *p, uint32 i)
{
	if (d->shape.kcls[k] == SSC_INT)
		return (SiftColValue) {.v.i = p->keys != NULL ? p->keys[i] : (int64) d->col[k][p->rows[i]]};
	return (SiftColValue) {.v.s = d->arena + d->col[k][p->rows[i]],.len = d->len[k][p->rows[i]]};
}

/* the leaf holds values of the class of the keys: integers, or the strings of a text */
static bool
leaf_takes(const SiftColDef *def, SiftStarCls cls)
{
	if (cls == SSC_INT)
		return def->type == SIFT_COLT_INT2 || def->type == SIFT_COLT_INT4 || def->type == SIFT_COLT_INT8;
	return cls == SSC_STR && def->type == SIFT_COLT_TEXT;
}

/*
 * The required equalities of the first element stream and the keys of the inner and semi joins on a column of the element as predicates of its leaf (SiftF2PullSpec.elem_pred): a granule in which no element can hold one of them is not read. Not
 * when a row with no element is kept (LEFT JOIN LATERAL), whose rows a granule of no matching element still gives.
 */
void
sift_f2_unnest_elem_preds(UnRun *u, const UnLeaves *r, SiftAggStarRun *star, SiftF2PullSpec *ps)
{
	int			elem[SIFT_STAR_MAX_DIMS * SIFT_STAR_MAX_KEYS],
				key[SIFT_STAR_MAX_DIMS * SIFT_STAR_MAX_KEYS],
				n,
				m = 0;
	const SiftStarDim *dim[SIFT_STAR_MAX_DIMS * SIFT_STAR_MAX_KEYS];
	SiftStarPush push[SIFT_STAR_MAX_DIMS * SIFT_STAR_MAX_KEYS];
	bool		calls;
	const List *eqs = u->table ? NIL : sift_agg_ext_required_elems(u->x, 0, &calls);
	SiftColPred *preds;
	SiftColValue *eqvals;
	Bitmapset  *leaves = NULL;

	n = star != NULL && !u->x->elem.left ? sift_agg_star_elem_pushes(star, elem, dim, key, push) : 0;
	preds = palloc(Max(list_length(eqs) + 2 * n, 1) * sizeof(SiftColPred));
	eqvals = palloc0(list_length(eqs) * sizeof(SiftColValue));
	foreach_node(OpExpr, o, eqs)
		m += sift_agg_elem_leaf_pred(u->st[0].el, o, &preds[m], &eqvals[m]);
	for (int i = 0; i < n; i++)
	{
		const int	leaf = u->x->elem.col_leaf[elem[i]];
		const SiftStarCls cls = dim[i]->shape.kcls[key[i]];
		const bool	in = push[i].kind == SSP_EXACT && (cls != SSC_INT || push[i].nkeys <= (uint32) sift_limit(point_values, SIFT_POINT_MAX_VALUES));
		SiftColValue *vals = palloc(Max(push[i].nkeys, 2) * sizeof(SiftColValue));

		if (leaf < 0 || u->x->elem.col_kind[elem[i]] || push[i].empty || !leaf_takes(&r->schema->cols[leaf], cls))
			continue;
		for (uint32 v = 0; v < push[i].nkeys && in; v++)
			vals[v] = push_value(dim[i], key[i], &push[i], v);
		if (in)
			preds[m++] = (SiftColPred) {.col = leaf,.op = SIFT_COLOP_IN,.nvals = (int) push[i].nkeys,.vals = vals};
		else
		{
			vals[0] = (SiftColValue) {.v.i = push[i].lo};
			vals[1] = (SiftColValue) {.v.i = push[i].hi};
			preds[m++] = (SiftColPred) {.col = leaf,.op = SIFT_COLOP_GE,.nvals = 1,.vals = &vals[0]};
			preds[m++] = (SiftColPred) {.col = leaf,.op = SIFT_COLOP_LE,.nvals = 1,.vals = &vals[1]};
		}
		leaves = bms_add_member(leaves, leaf);
	}
	ps->nelem_pred = m;
	ps->elem_pred = preds;
	if (leaves != NULL)
		sift_agg_star_add_key_filters(star, (uint32) bms_num_members(leaves));
}

bool
sift_f2_unnest_nn_elem(const Node *q, int ecol)
{
	const NullTest *nt;
	const Node *arg;
	const Var  *v;

	while (q != NULL && IsA(q, RelabelType))
		q = (const Node *) ((const RelabelType *) q)->arg;
	if (q == NULL || !IsA(q, NullTest))
		return false;
	nt = (const NullTest *) q;
	if (nt->argisrow || nt->nulltesttype != IS_NOT_NULL)
		return false;
	arg = (const Node *) nt->arg;
	while (arg != NULL && IsA(arg, RelabelType))
		arg = (const Node *) ((const RelabelType *) arg)->arg;
	if (arg == NULL || !IsA(arg, Var))
		return false;
	v = (const Var *) arg;
	return v->varno == INDEX_VAR && v->varattno == SIFT_AGG_ELEM_VATT + ecol;
}

bool
sift_f2_unnest_bin_mask(const double cut[2], const SiftTwoBinPred *bp, uint8 keep, uint8 *mask_out)
{
	uint8		acc = bp->is_or ? 0 : 63;

	for (int k = 0; k < bp->nclauses; k++)
	{
		uint8		m = 0;

		if (bp->op[k] == STWO_BOP_IS_NULL)
			m = 32;
		else if (bp->op[k] == STWO_BOP_NOT_NULL)
			m = 31;
		else
		{
			const int	ci = bp->val[k] == cut[0] ? 0 : bp->val[k] == cut[1] ? 1 : -1;

			if (ci < 0)
				return false;
			switch (bp->op[k])
			{
				case STWO_BOP_LT:
					m = ci == 0 ? 0x01 : 0x07;
					break;
				case STWO_BOP_LE:
					m = ci == 0 ? 0x03 : 0x0F;
					break;
				case STWO_BOP_EQ:
					m = ci == 0 ? 0x02 : 0x08;
					break;
				case STWO_BOP_GE:
					m = ci == 0 ? 0x1E : 0x18;
					break;
				case STWO_BOP_GT:
					m = ci == 0 ? 0x1C : 0x10;
					break;
				case STWO_BOP_NE:
					m = ci == 0 ? 0x1D : 0x17;
					break;
				default:
					return false;
			}
		}
		acc = bp->is_or ? (acc | m) : (acc & m);
	}
	*mask_out = acc & keep;
	return true;
}
