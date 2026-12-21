/*
 * agg/unique_key.c - whether a unique index of a table holds only given columns (agg/unique_key.h)
 */
#include "postgres.h"

#include "access/genam.h"
#include "access/htup_details.h"
#include "access/stratnum.h"
#include "access/table.h"
#include "catalog/pg_attribute.h"
#include "catalog/pg_index.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
#include "optimizer/restrictinfo.h"
#include "parser/parsetree.h"
#include "rewrite/rewriteManip.h"
#include "utils/array.h"
#include "utils/lsyscache.h"
#include "utils/rel.h"
#include "utils/relcache.h"
#include "utils/snapmgr.h"
#include "utils/syscache.h"
#include "utils/typcache.h"

#include "agg/jsonpath.h"
#include "agg/plan/ast.h"
#include "agg/unique_key.h"
#include "core/compat.h"

/* a column of a relation one of its conditions ties to a constant or a parameter, with the operator and the collation it compares them with */
typedef struct Pinned
{
	AttrNumber	attno;
	Oid			opno;
	Oid			collid;
} Pinned;

bool
sift_agg_att_not_null(Oid relid, int att)
{
	HeapTuple	tup = SearchSysCache2(ATTNUM, ObjectIdGetDatum(relid), Int16GetDatum(att));
	bool		notnull = HeapTupleIsValid(tup) && ((Form_pg_attribute) GETSTRUCT(tup))->attnotnull;

	if (HeapTupleIsValid(tup))
		ReleaseSysCache(tup);
	return notnull;
}

bool
sift_agg_var_nonnull(PlannerInfo *root, const RelOptInfo *rel, const Var *v)
{
	const RangeTblEntry *rte;

	if (v == NULL || v->varlevelsup != 0 || v->varattno <= 0 || !bms_is_empty(v->varnullingrels))
		return false;
	rte = planner_rt_fetch(v->varno, root);
	if (rte->rtekind == RTE_RELATION && !rte->inh &&
		(rte->relkind == RELKIND_RELATION || rte->relkind == RELKIND_MATVIEW) &&
		sift_agg_att_not_null(rte->relid, v->varattno) &&
		sift_att_notnull_validated(rte->relid, v->varattno))
		return true;
	if (rel != NULL)
		foreach_node(RestrictInfo, ri, rel->baserestrictinfo)
			if (list_member(find_nonnullable_vars((Node *) ri->clause), v))
				return true;
	return false;
}

/*
 * is the index column (attno, or the expression expr of the key's range table entry when 0, of operator family opfamily and collation coll) the key, compared by an equality
 * that is the column's or finer (SiftAggKey)
 */
static bool
key_is(const SiftAggKey *key, Index varno, AttrNumber attno, const Node *expr, Oid opfamily, Oid coll)
{
	const Node *e = sift_strip_relabel((Node *) key->expr);

	if (e == NULL || !(attno != 0 ? IsA(e, Var) && ((const Var *) e)->varno == varno && ((const Var *) e)->varattno == attno : !IsA(e, Var) && equal(e, sift_strip_relabel((Node *) expr))))
		return false;
	return OidIsValid(key->opno) && get_op_opfamily_strategy(key->opno, opfamily) == BTEqualStrategyNumber &&
		(!OidIsValid(coll) || key->collid == coll || (OidIsValid(key->collid) && get_collation_isdeterministic(key->collid)));
}

/* does the index hold only keys: each of its columns among the nkey keys or the nord NOT NULL columns after them (NULLs differ in the index) */
static bool
index_holds_keys(Relation index, Index varno, int nkey, int nord, const SiftAggKey *keys)
{
	const Form_pg_index ix = index->rd_index;
	List	   *exprs = RelationGetIndexExpressions(index);
	ListCell   *expr = list_head(exprs);

	ChangeVarNodes((Node *) exprs, 1, varno, 0);
	for (int n = 0; n < ix->indnkeyatts; n++)
	{
		const AttrNumber attno = ix->indkey.values[n];
		const Node *e = attno == 0 ? lfirst(expr) : NULL;
		int			k = 0;

		while (k < nkey + nord && !key_is(&keys[k], varno, attno, e, index->rd_opfamily[n], index->rd_indcollation[n]))
			k++;
		if (k == nkey + nord ||
			((k >= nkey || keys[k].null_safe) && (attno == 0 || (!ix->indnullsnotdistinct && !sift_agg_att_not_null(ix->indrelid, attno)))))
			return false;
		if (attno == 0)
			expr = lnext(exprs, expr);
	}
	return true;
}

/* a usable unique index of the table holds only keys, and a partial one has a predicate quals (of varno) imply */
static bool
unique_index_on(Oid relid, Index varno, int nkey, int nord, const SiftAggKey *keys, const List *quals, int max_index_keys)
{
	Relation	rel = table_open(relid, AccessShareLock);
	List	   *indexes = RelationGetIndexList(rel);
	bool		found = false;

	foreach_oid(indexoid, indexes)
	{
		Relation	index = index_open(indexoid, AccessShareLock);
		Form_pg_index ix = index->rd_index;
		List	   *pred = RelationGetIndexPredicate(index);

		ChangeVarNodes((Node *) pred, 1, varno, 0);
		/* as the planner's own use of an index (get_relation_info): one that is not valid yet or is deferrable proves nothing, a partial one only for rows of its predicate */
		found = ix->indisunique && ix->indimmediate && ix->indisvalid && ix->indislive &&
			ix->indnkeyatts > 0 && ix->indnkeyatts <= max_index_keys &&
			(pred == NIL || predicate_implied_by(pred, (List *) quals, false)) &&
			(!ix->indcheckxmin || TransactionIdPrecedes(HeapTupleHeaderGetXmin(index->rd_indextuple->t_data), TransactionXmin)) &&
			index_holds_keys(index, varno, nkey, nord, keys);
		index_close(index, AccessShareLock);
		if (found)
			break;
	}
	list_free(indexes);
	table_close(rel, AccessShareLock);
	return found;
}

bool
sift_agg_unique_key(Oid relid, Index varno, int nkey, int nord, const SiftAggKey *keys)
{
	return unique_index_on(relid, varno, nkey, nord, keys, NIL, INDEX_MAX_KEYS);
}

bool
sift_agg_unique_column(Oid relid, AttrNumber attno, Oid opno)
{
	const Var column = {.xpr = {.type = T_Var},.varno = 1,.varattno = attno};
	const SiftAggKey key = {.expr = (const Node *) &column,.opno = opno,.null_safe = true};

	return unique_index_on(relid, 1, 1, 0, &key, NIL, 1);
}

bool
sift_agg_unique_key_under(Oid relid, Index varno, int nkey, const SiftAggKey *keys, const List *quals)
{
	SiftAggKey	all[SIFT_AGG_UNIQUE_KEYS];
	int			n = Min(nkey, SIFT_AGG_UNIQUE_KEYS);

	memcpy(all, keys, n * sizeof(SiftAggKey));
	foreach_ptr(OpExpr, op, quals)
	{
		const Node *e = IsA(op, OpExpr) && list_length(op->args) == 2 ? sift_strip_relabel(linitial(op->args)) : NULL;
		const Node *c = e != NULL ? sift_strip_relabel(lsecond(op->args)) : NULL;
		Oid			opno = e != NULL ? op->opno : InvalidOid;

		if (e != NULL && IsA(e, Const))
		{
			const Node *t = e;

			e = c;
			c = t;
			opno = get_commutator(opno);
		}
		if (n < SIFT_AGG_UNIQUE_KEYS && c != NULL && IsA(c, Const) && !((const Const *) c)->constisnull && OidIsValid(opno) && !IsA(e, Const) &&
			!contain_volatile_functions((Node *) e))
			all[n++] = (SiftAggKey) {.expr = e,.opno = opno,.collid = op->inputcollid};
	}
	return unique_index_on(relid, varno, n, 0, all, quals, INDEX_MAX_KEYS);
}

static List *
pinned_cols(const RelOptInfo *rel)
{
	List	   *pinned = NIL;

	foreach_node(RestrictInfo, ri, rel->baserestrictinfo)
	{
		const OpExpr *op = (const OpExpr *) ri->clause;
		const Var  *v;
		Node	   *value;
		Oid			opno;

		if (!IsA(op, OpExpr) || list_length(op->args) != 2)
			continue;
		v = sift_agg_plain_var(linitial(op->args));
		value = lsecond(op->args);
		opno = op->opno;
		if (v == NULL)
		{
			v = sift_agg_plain_var(value);
			value = linitial(op->args);
			opno = get_commutator(opno);
		}
		if (v != NULL && (Index) v->varno == rel->relid && v->varattno > 0 && OidIsValid(opno) &&
			((IsA(value, Const) && !((Const *) value)->constisnull) || (IsA(value, Param) && ((Param *) value)->paramkind == PARAM_EXTERN)))
		{
			Pinned	   *pin = palloc(sizeof(*pin));

			*pin = (Pinned) {.attno = v->varattno,.opno = opno,.collid = op->inputcollid};
			pinned = lappend(pinned, pin);
		}
	}
	return pinned;
}

/* key column k of ix is pinned to one value as the index compares it: a btree equality of its family, under its collation or one whose equal strings are the same string */
static bool
pinned_key(const List *pinned, const IndexOptInfo *ix, int k)
{
	foreach_ptr(Pinned, pin, pinned)
		if (pin->attno == ix->indexkeys[k] && get_op_opfamily_strategy(pin->opno, ix->opfamily[k]) == BTEqualStrategyNumber &&
			(!OidIsValid(pin->collid) || pin->collid == ix->indexcollations[k] || get_collation_isdeterministic(pin->collid)))
			return true;
	return false;
}

static bool
key_among(const SiftAggKey *keys, int n, const IndexOptInfo *ix, int k, const Node *expr)
{
	for (int i = 0; i < n; i++)
		if (key_is(&keys[i], ix->rel->relid, ix->indexkeys[k], expr, ix->opfamily[k], ix->indexcollations[k]) &&
			(!keys[i].null_safe || sift_index_nulls_not_distinct(ix) ||
			 (ix->indexkeys[k] > 0 && bms_is_member(ix->indexkeys[k], ix->rel->notnullattnums))))
			return true;
	return false;
}

bool
sift_agg_rel_unique_on(const RelOptInfo *rel, int n, const SiftAggKey *keys)
{
	List	   *pinned = pinned_cols(rel);
	List	   *clauses = extract_actual_clauses(rel->baserestrictinfo, false);

	foreach_ptr(IndexOptInfo, ix, rel->indexlist)
	{
		ListCell   *expr = list_head(ix->indexprs);
		bool		all = ix->unique && ix->immediate && !ix->hypothetical && ix->nkeycolumns > 0 &&
			(ix->indpred == NIL || predicate_implied_by(ix->indpred, clauses, false));

		for (int k = 0; all && k < ix->nkeycolumns; k++)
		{
			const Node *e = ix->indexkeys[k] == 0 ? lfirst(expr) : NULL;

			all = key_among(keys, n, ix, k, e) || (e == NULL && pinned_key(pinned, ix, k));
			if (e != NULL)
				expr = lnext(ix->indexprs, expr);
		}
		if (all)
			return true;
	}
	return false;
}

bool
sift_agg_query_one_row_at_most(const Query *q)
{
	RangeTblEntry *t;
	SiftAggKey	keys[64];
	int			n = 0;

	if (q->setOperations != NULL || q->hasTargetSRFs || q->groupingSets != NIL || q->hasWindowFuncs || q->limitOffset != NULL)
		return false;
	if (list_length(q->rtable) == 1 && linitial_node(RangeTblEntry, q->rtable)->rtekind == RTE_RESULT)
		return true;
	if (q->hasAggs)
		return q->groupClause == NIL;
	if (q->groupClause != NIL || q->distinctClause != NIL || q->jointree == NULL || list_length(q->rtable) != 1 || q->jointree->quals == NULL)
		return false;
	t = linitial_node(RangeTblEntry, q->rtable);
	if (t->rtekind != RTE_RELATION || t->relkind != RELKIND_RELATION)
		return false;
	foreach_ptr(Node, cl, IsA(q->jointree->quals, List) ? (List *) q->jointree->quals : make_ands_implicit((Expr *) q->jointree->quals))
	{
		OpExpr	   *op;
		Node	   *l,
				   *r;
		TypeCacheEntry *tc;

		if (!IsA(cl, OpExpr) || list_length((op = (OpExpr *) cl)->args) != 2)
			continue;
		l = sift_strip_relabel(linitial(op->args));
		r = sift_strip_relabel(lsecond(op->args));
		if (IsA(r, Var))
		{
			Node	   *x = l;

			l = r;
			r = x;
		}
		if (!IsA(l, Var) || ((Var *) l)->varlevelsup != 0 || ((Var *) l)->varattno < 1 || !IsA(r, Const) || ((Const *) r)->constisnull ||
			(tc = lookup_type_cache(((Var *) l)->vartype, TYPECACHE_EQ_OPR))->eq_opr != op->opno || exprType(r) != ((Var *) l)->vartype || n >= lengthof(keys))
			continue;
		keys[n++] = (SiftAggKey) {.expr = l,.opno = op->opno,.collid = op->inputcollid};
	}
	return n > 0 && sift_agg_unique_key(t->relid, 1, n, 0, keys);
}

static uint32
unique_in_array_len(const Const *c)
{
	Datum		raw;
	ArrayType  *a;
	uint32		n;

	if (c->constisnull)
		return 0;
	raw = c->constvalue;
	a = DatumGetArrayTypeP(raw);
	n = (uint32) ArrayGetNItems(ARR_NDIM(a), ARR_DIMS(a));
	if ((Pointer) a != DatumGetPointer(raw))
		pfree(a);
	return n;
}

bool
sift_agg_rel_unique_in_bound(const RelOptInfo *rel, uint32 *max_rows)
{
	int			unique_state = 0;	/* 0 = unchecked, 1 = has unique, -1 = none */
	bool		found = false;
	uint32		best = UINT32_MAX;

	if (rel->baserestrictinfo == NIL || rel->indexlist == NIL)
		return false;
	for (int i = 0; i < list_length(rel->baserestrictinfo); i++)
	{
		const RestrictInfo *ri = list_nth_node(RestrictInfo, rel->baserestrictinfo, i);
		const ScalarArrayOpExpr *sa = IsA(ri->clause, ScalarArrayOpExpr) ? (const ScalarArrayOpExpr *) ri->clause : NULL;
		const Node *arr;
		SiftAggKey	key;

		if (sa == NULL || !sa->useOr || list_length(sa->args) != 2)
			continue;
		arr = lsecond(sa->args);
		if (!IsA(arr, Const))
			continue;
		if (unique_state == 0)
		{
			unique_state = -1;
			for (int j = 0; j < list_length(rel->indexlist); j++)
			{
				const IndexOptInfo *ix = list_nth_node(IndexOptInfo, rel->indexlist, j);

				if (ix->unique && ix->immediate && !ix->hypothetical && ix->nkeycolumns > 0)
				{
					unique_state = 1;
					break;
				}
			}
			if (unique_state < 0)
				return false;
		}
		key = (SiftAggKey) {.expr = linitial(sa->args),.opno = sa->opno,.collid = sa->inputcollid};
		if (!sift_agg_rel_unique_on(rel, 1, &key))
			continue;
		if (max_rows == NULL)
			return true;
		best = Min(best, unique_in_array_len((const Const *) arr));
		found = true;
	}
	if (found)
		*max_rows = best;
	return found;
}
