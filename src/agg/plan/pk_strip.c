/*
 * agg/plan/pk_strip.c - 1:1 FK-verified PK entity-table stripping (agg/plan/pk_strip.h).
 */
#include "postgres.h"

#include "access/genam.h"
#include "access/htup_details.h"
#include "access/skey.h"
#include "access/stratnum.h"
#include "access/table.h"
#include "catalog/indexing.h"
#include "catalog/pg_am_d.h"
#include "catalog/pg_class_d.h"
#include "catalog/pg_constraint.h"
#include "catalog/pg_index.h"
#include "catalog/pg_inherits.h"
#include "catalog/pg_type_d.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"
#include "parser/parsetree.h"
#include "rewrite/rewriteManip.h"
#include "utils/array.h"
#include "utils/builtins.h"
#include "utils/fmgroids.h"
#include "utils/lsyscache.h"
#include "utils/rls.h"
#include "utils/syscache.h"

#include "agg/agg.h"
#include "agg/plan/pk_strip.h"
#include "agg/safety.h"
#include "agg/unique_key.h"
#include "core/compat.h"
#include "core/host.h"

typedef struct InnerCluster
{
	Bitmapset  *rtis;
	List	   *quals;
} InnerCluster;

/* Collects maximal inner-join clusters in q->jointree; never enters nullable sides of outer/semi/anti joins. */
static void
collect_clusters(Node *jt, InnerCluster *cur, List **clusters)
{
	if (jt == NULL)
		return;
	if (IsA(jt, RangeTblRef))
	{
		cur->rtis = bms_add_member(cur->rtis, ((RangeTblRef *) jt)->rtindex);
		return;
	}
	if (IsA(jt, FromExpr))
	{
		FromExpr   *f = (FromExpr *) jt;

		foreach_ptr(Node, child, f->fromlist)
			collect_clusters(child, cur, clusters);
		if (f->quals != NULL)
			cur->quals = list_concat(cur->quals, make_ands_implicit((Expr *) f->quals));
		return;
	}
	if (IsA(jt, JoinExpr))
	{
		JoinExpr   *j = (JoinExpr *) jt;

		if (j->jointype == JOIN_INNER)
		{
			collect_clusters(j->larg, cur, clusters);
			collect_clusters(j->rarg, cur, clusters);
			if (j->quals != NULL)
				cur->quals = list_concat(cur->quals, make_ands_implicit((Expr *) j->quals));
		}
		else if (j->jointype == JOIN_LEFT)
		{
			InnerCluster *sub = palloc0(sizeof(InnerCluster));

			collect_clusters(j->larg, sub, clusters);
			if (!bms_is_empty(sub->rtis))
				*clusters = lappend(*clusters, sub);
		}
	}
}

typedef struct ColUseWalk
{
	List	   *qstack;
	Index		rti;
	int			depth;
	AttrNumber	attno;
	bool		ok;
} ColUseWalk;

static bool
col_use_walker(Node *n, ColUseWalk *w)
{
	bool		r;

	if (n == NULL || !w->ok)
		return false;
	SIFT_SKIP_CONST_LIST(n, false);
	if (IsA(n, Var))
	{
		const Var  *v = (const Var *) n;
		const Query *target_q = v->varlevelsup < list_length(w->qstack) ? list_nth(w->qstack, v->varlevelsup) : NULL;

		if (v->varlevelsup == w->depth && v->varno == (int) w->rti)
		{
			if (v->varattno <= 0 || !bms_is_empty(v->varnullingrels) || (w->attno != InvalidAttrNumber && v->varattno != w->attno))
			{
				w->ok = false;
				return true;
			}
			w->attno = v->varattno;
		}
		else if (target_q != NULL && v->varno >= 1 && v->varno <= list_length(target_q->rtable))
		{
			const RangeTblEntry *jrte = rt_fetch(v->varno, target_q->rtable);

			if (jrte->rtekind == RTE_JOIN)
			{
				int			saved_depth = w->depth;
				List	   *saved_qstack = w->qstack;
				List	   *sliced = v->varlevelsup > 0 ? list_copy_tail(saved_qstack, v->varlevelsup) : saved_qstack;
				Node	   *alias_expr;

				if (v->varattno <= 0 || v->varattno > list_length(jrte->joinaliasvars))
				{
					if (sliced != saved_qstack)
						list_free(sliced);
					w->ok = false;
					return true;
				}
				alias_expr = list_nth(jrte->joinaliasvars, v->varattno - 1);
				w->depth -= v->varlevelsup;
				w->qstack = sliced;
				r = col_use_walker(alias_expr, w);
				w->qstack = saved_qstack;
				w->depth = saved_depth;
				if (sliced != saved_qstack)
					list_free(sliced);
				return r;
			}
		}
		return false;
	}
	if (!IsA(n, Query))
		return expression_tree_walker(n, col_use_walker, w);
	w->depth++;
	w->qstack = lcons(n, w->qstack);
	r = query_tree_walker((Query *) n, col_use_walker, w, QTW_IGNORE_JOINALIASES);
	w->qstack = list_delete_first(w->qstack);
	w->depth--;
	return r;
}

/* Verifies that rti is referenced solely via a single non-system column across q (including PG 18 RTE_GROUP and RTE_JOIN). */
static bool
single_col_only(Query *q, Index rti, AttrNumber *att_out)
{
	ColUseWalk	w = {.qstack = list_make1(q), .rti = rti, .depth = 0, .attno = InvalidAttrNumber, .ok = true};

#if PG_VERSION_NUM >= 180000
	foreach_node(RangeTblEntry, rte, q->rtable)
		if (rte->rtekind == RTE_GROUP && rte->groupexprs != NIL && col_use_walker((Node *) rte->groupexprs, &w))
			return false;
#endif
	query_tree_walker(q, col_use_walker, &w, QTW_IGNORE_JOINALIASES);
	*att_out = w.attno;
	return w.ok && w.attno != InvalidAttrNumber;
}

static bool
rte_is_plain_entity(const RangeTblEntry *rte)
{
	return rte->rtekind == RTE_RELATION && rte->relkind == RELKIND_RELATION &&
		!(rte->inh && has_subclass(rte->relid)) && rte->tablesample == NULL &&
		rte->securityQuals == NIL && !rte->lateral &&
		check_enable_rls(rte->relid, InvalidOid, true) == RLS_NONE;
}

static bool
rte_is_anchor_rel(const RangeTblEntry *rte)
{
	return rte->rtekind == RTE_RELATION &&
		(rte->relkind == RELKIND_RELATION || rte->relkind == RELKIND_PARTITIONED_TABLE) &&
		!(rte->relkind == RELKIND_RELATION && rte->inh && has_subclass(rte->relid)) &&
		rte->tablesample == NULL && rte->securityQuals == NIL && !rte->lateral;
}

static bool
extract_single_int16(Datum d, AttrNumber *out)
{
	ArrayType  *arr = DatumGetArrayTypeP(d);
	int16	   *vals;

	if (ARR_NDIM(arr) != 1 || ARR_HASNULL(arr) || ARR_DIMS(arr)[0] != 1)
		return false;
	vals = (int16 *) ARR_DATA_PTR(arr);
	*out = vals[0];
	return true;
}

static bool
extract_single_oid(Datum d, Oid *out)
{
	ArrayType  *arr = DatumGetArrayTypeP(d);
	Oid		   *vals;

	if (ARR_NDIM(arr) != 1 || ARR_HASNULL(arr) || ARR_DIMS(arr)[0] != 1)
		return false;
	vals = (Oid *) ARR_DATA_PTR(arr);
	*out = vals[0];
	return true;
}

/* Verifies that E(e_att) has a validated, non-deferrable, immediate single-column PK or non-null UNIQUE constraint. */
static bool
pk_constraint_valid(Oid e_relid, AttrNumber e_att, Oid *pk_opfamily, Oid *pk_coll)
{
	Relation	conrel;
	SysScanDesc scan;
	ScanKeyData key;
	HeapTuple	tup;
	bool		found = false;

	if (!sift_agg_att_not_null(e_relid, e_att))
		return false;
	conrel = table_open(ConstraintRelationId, AccessShareLock);
	ScanKeyInit(&key, Anum_pg_constraint_conrelid, BTEqualStrategyNumber, F_OIDEQ, ObjectIdGetDatum(e_relid));
	scan = systable_beginscan(conrel, ConstraintRelidTypidNameIndexId, true, NULL, 1, &key);
	while (HeapTupleIsValid(tup = systable_getnext(scan)))
	{
		Form_pg_constraint con = (Form_pg_constraint) GETSTRUCT(tup);
		Datum		d;
		bool		isnull;
		AttrNumber	conatt;
		HeapTuple	ixtup;
		Form_pg_index ix;
		oidvector  *indclass;
		oidvector  *indcoll;

		if (!con->convalidated || con->condeferrable ||
			(con->contype != CONSTRAINT_PRIMARY && con->contype != CONSTRAINT_UNIQUE) ||
			!OidIsValid(con->conindid))
			continue;
		d = heap_getattr(tup, Anum_pg_constraint_conkey, RelationGetDescr(conrel), &isnull);
		if (isnull || !extract_single_int16(d, &conatt) || conatt != e_att)
			continue;
		ixtup = SearchSysCache1(INDEXRELID, ObjectIdGetDatum(con->conindid));
		if (!HeapTupleIsValid(ixtup))
			continue;
		ix = (Form_pg_index) GETSTRUCT(ixtup);
		if (ix->indisunique && ix->indimmediate && ix->indisvalid && ix->indislive &&
			ix->indnkeyatts == 1 && ix->indkey.values[0] == e_att &&
			heap_attisnull(ixtup, Anum_pg_index_indpred, NULL) &&
			heap_attisnull(ixtup, Anum_pg_index_indexprs, NULL))
		{
			d = SysCacheGetAttrNotNull(INDEXRELID, ixtup, Anum_pg_index_indclass);
			indclass = (oidvector *) DatumGetPointer(d);
			d = SysCacheGetAttrNotNull(INDEXRELID, ixtup, Anum_pg_index_indcollation);
			indcoll = (oidvector *) DatumGetPointer(d);
			*pk_opfamily = get_opclass_family(indclass->values[0]);
			*pk_coll = indcoll->values[0];
			found = OidIsValid(*pk_opfamily);
		}
		ReleaseSysCache(ixtup);
		if (found)
			break;
	}
	systable_endscan(scan);
	table_close(conrel, AccessShareLock);
	return found;
}

/* Verifies that A(a_att) has a validated, non-deferrable single-column FK to E(e_att) matching eq_opno/collation/opclass, whose equal keys are alike (agg_type_equal_image). */
static bool
fk_constraint_valid(Oid a_relid, AttrNumber a_att, Oid e_relid, AttrNumber e_att, Oid eq_opno, Oid eq_coll, Oid pk_opfamily, Oid pk_coll)
{
	Relation	conrel;
	SysScanDesc scan;
	ScanKeyData key;
	HeapTuple	tup;
	bool		found = false;
	Oid			a_type = get_atttype(a_relid, a_att);

	if (get_op_opfamily_strategy(eq_opno, pk_opfamily) != BTEqualStrategyNumber || !agg_type_equal_image(a_type, pk_coll))
		return false;
	if (type_is_collatable(a_type))
	{
		Oid			at,
					et,
					a_coll,
					e_coll;
		int32		atm,
					etm;

		get_atttypetypmodcoll(a_relid, a_att, &at, &atm, &a_coll);
		get_atttypetypmodcoll(e_relid, e_att, &et, &etm, &e_coll);
		if (a_coll != e_coll || e_coll != pk_coll || !get_collation_isdeterministic(e_coll))
			return false;
		if (OidIsValid(eq_coll) && eq_coll != e_coll)
			return false;
	}
	conrel = table_open(ConstraintRelationId, AccessShareLock);
	ScanKeyInit(&key, Anum_pg_constraint_conrelid, BTEqualStrategyNumber, F_OIDEQ, ObjectIdGetDatum(a_relid));
	scan = systable_beginscan(conrel, ConstraintRelidTypidNameIndexId, true, NULL, 1, &key);
	while (HeapTupleIsValid(tup = systable_getnext(scan)))
	{
		Form_pg_constraint con = (Form_pg_constraint) GETSTRUCT(tup);
		Datum		d;
		bool		isnull;
		AttrNumber	fkatt,
					pkatt;
		Oid			pfeqop;

		if (con->contype != CONSTRAINT_FOREIGN || !con->convalidated || con->condeferrable ||
			con->confrelid != e_relid)
			continue;
		d = heap_getattr(tup, Anum_pg_constraint_conkey, RelationGetDescr(conrel), &isnull);
		if (isnull || !extract_single_int16(d, &fkatt) || fkatt != a_att)
			continue;
		d = heap_getattr(tup, Anum_pg_constraint_confkey, RelationGetDescr(conrel), &isnull);
		if (isnull || !extract_single_int16(d, &pkatt) || pkatt != e_att)
			continue;
		d = heap_getattr(tup, Anum_pg_constraint_conpfeqop, RelationGetDescr(conrel), &isnull);
		if (isnull || !extract_single_oid(d, &pfeqop))
			continue;
		if (eq_opno == pfeqop || equality_ops_are_compatible(eq_opno, pfeqop))
		{
			found = true;
			break;
		}
	}
	systable_endscan(scan);
	table_close(conrel, AccessShareLock);
	return found;
}

/* Parses an equijoin clause `other.col = e.pk` (or `e.pk = other.col`) of exact matching types/typmods/collations. */
static bool
match_bridge_eq(const Node *c, Index e_rti, AttrNumber e_att, const Bitmapset *cluster_rtis, Var **other_out, Oid *opno_out, Oid *coll_out)
{
	const OpExpr *op = (const OpExpr *) c;
	const Var  *l,
			   *r,
			   *evar,
			   *ovar;

	if (!IsA(c, OpExpr) || list_length(op->args) != 2 || !op_strict(op->opno))
		return false;
	l = (const Var *) linitial(op->args);
	r = (const Var *) lsecond(op->args);
	if (!IsA(l, Var) || !IsA(r, Var) || l->varlevelsup != 0 || r->varlevelsup != 0 ||
		!bms_is_empty(l->varnullingrels) || !bms_is_empty(r->varnullingrels))
		return false;
	if (l->varno == (int) e_rti && l->varattno == e_att)
	{
		evar = l;
		ovar = r;
	}
	else if (r->varno == (int) e_rti && r->varattno == e_att)
	{
		evar = r;
		ovar = l;
	}
	else
		return false;
	if (ovar->varno == (int) e_rti || ovar->varattno <= 0 || !bms_is_member(ovar->varno, cluster_rtis))
		return false;
	if (ovar->vartype != evar->vartype || ovar->vartypmod != evar->vartypmod || ovar->varcollid != evar->varcollid)
		return false;
	*other_out = (Var *) ovar;
	*opno_out = op->opno;
	*coll_out = op->inputcollid;
	return true;
}

typedef struct ReplaceVarCtx
{
	Query	   *top_q;
	Index		e_rti;
	AttrNumber	e_att;
	Index		collapsed_jrti;
	Var		   *replacement;
	int			depth;
} ReplaceVarCtx;

static Node *
replace_var_mutator(Node *n, ReplaceVarCtx *ctx)
{
	if (n == NULL)
		return NULL;
	SIFT_SKIP_CONST_LIST(n, n);
	if (IsA(n, Var))
	{
		Var		   *v = (Var *) n;

		if (v->varlevelsup == ctx->depth && v->varno == (int) ctx->e_rti && v->varattno == ctx->e_att)
		{
			Var		   *rep = copyObject(ctx->replacement);

			rep->varlevelsup = ctx->depth;
			rep->location = v->location;
			return (Node *) rep;
		}
		if (v->varlevelsup == ctx->depth && ctx->collapsed_jrti != 0 && v->varno == (int) ctx->collapsed_jrti && v->varattno > 0)
		{
			const RangeTblEntry *jrte = rt_fetch(ctx->collapsed_jrti, ctx->top_q->rtable);
			Node	   *rep = copyObject(list_nth(jrte->joinaliasvars, v->varattno - 1));

			IncrementVarSublevelsUp(rep, ctx->depth, 0);
			return replace_var_mutator(rep, ctx);
		}
		return (Node *) copyObject(v);
	}
	if (!IsA(n, Query))
		return expression_tree_mutator(n, replace_var_mutator, ctx);
	ctx->depth++;
	n = (Node *) query_tree_mutator((Query *) n, replace_var_mutator, ctx, 0);
	ctx->depth--;
	return n;
}

/* Removes RangeTblRef(e_rti) and join_eq from q->jointree, lifting remaining quals from any collapsed JOIN_INNER. */
static Node *
remove_from_jointree(Node *jt, Index e_rti, const Node *join_eq, List **lifted, bool *removed, Index *collapsed_jrti)
{
	if (jt == NULL)
		return NULL;
	if (IsA(jt, RangeTblRef))
	{
		if (((RangeTblRef *) jt)->rtindex == e_rti)
		{
			*removed = true;
			return NULL;
		}
		return jt;
	}
	if (IsA(jt, FromExpr))
	{
		FromExpr   *f = (FromExpr *) jt;
		List	   *newlist = NIL;
		List	   *newquals = NIL;

		foreach_ptr(Node, child, f->fromlist)
		{
			Node	   *kept = remove_from_jointree(child, e_rti, join_eq, &newquals, removed, collapsed_jrti);

			if (kept != NULL)
				newlist = lappend(newlist, kept);
		}
		foreach_ptr(Node, c, make_ands_implicit((Expr *) f->quals))
			if (c != join_eq)
				newquals = lappend(newquals, c);
		if (lifted != NULL && *lifted != NIL)
			newquals = list_concat(newquals, *lifted);
		f->fromlist = newlist;
		f->quals = newquals != NIL ? (Node *) make_ands_explicit(newquals) : NULL;
		return jt;
	}
	if (IsA(jt, JoinExpr))
	{
		JoinExpr   *j = (JoinExpr *) jt;
		List	   *child_lifted = NIL;
		bool		child_removed = false;

		if (j->jointype == JOIN_INNER)
		{
			j->larg = remove_from_jointree(j->larg, e_rti, join_eq, &child_lifted, &child_removed, collapsed_jrti);
			j->rarg = remove_from_jointree(j->rarg, e_rti, join_eq, &child_lifted, &child_removed, collapsed_jrti);
		}
		else if (j->jointype == JOIN_LEFT)
		{
			j->larg = remove_from_jointree(j->larg, e_rti, join_eq, lifted, removed, collapsed_jrti);
			return jt;
		}
		if (child_removed)
		{
			List	   *rem = NIL;

			*removed = true;
			foreach_ptr(Node, c, make_ands_implicit((Expr *) j->quals))
				if (c != join_eq)
					rem = lappend(rem, c);
			rem = list_concat(rem, child_lifted);
			if (j->larg == NULL || j->rarg == NULL)
			{
				if (j->rtindex != 0)
					*collapsed_jrti = j->rtindex;
				*lifted = list_concat(*lifted, rem);
				return j->larg != NULL ? j->larg : j->rarg;
			}
			j->quals = rem != NIL ? (Node *) make_ands_explicit(rem) : NULL;
		}
		return jt;
	}
	return jt;
}

static bool
strip_one_in_query(Query *q, bool apply)
{
	InnerCluster *top = palloc0(sizeof(InnerCluster));
	List	   *clusters = NIL;

	collect_clusters((Node *) q->jointree, top, &clusters);
	if (!bms_is_empty(top->rtis))
		clusters = lcons(top, clusters);
	foreach_ptr(InnerCluster, cl, clusters)
	{
		int			r = -1;

		if (bms_num_members(cl->rtis) < 2)
			continue;
		while ((r = bms_next_member(cl->rtis, r)) >= 0)
		{
			const RangeTblEntry *e_rte = rt_fetch(r, q->rtable);
			AttrNumber	e_att = InvalidAttrNumber;
			List	   *eq_quals = NIL;
			List	   *eq_anchors = NIL;
			List	   *eq_ops = NIL;
			List	   *eq_colls = NIL;
			Oid			pk_opfamily = InvalidOid;
			Oid			pk_coll = InvalidOid;

			if (!rte_is_plain_entity(e_rte) || !single_col_only(q, (Index) r, &e_att))
				continue;
			foreach_ptr(Node, c, cl->quals)
			{
				Var		   *ovar;
				Oid			opno,
							coll;

				if (match_bridge_eq(c, (Index) r, e_att, cl->rtis, &ovar, &opno, &coll))
				{
					eq_quals = lappend(eq_quals, c);
					eq_anchors = lappend(eq_anchors, ovar);
					eq_ops = lappend_oid(eq_ops, opno);
					eq_colls = lappend_oid(eq_colls, coll);
				}
			}
			if (eq_quals == NIL || !pk_constraint_valid(e_rte->relid, e_att, &pk_opfamily, &pk_coll))
				continue;
			for (int i = 0; i < list_length(eq_quals); i++)
			{
				Var		   *avar = list_nth(eq_anchors, i);
				const RangeTblEntry *a_rte = rt_fetch(avar->varno, q->rtable);
				Oid			opno = list_nth_oid(eq_ops, i);
				Oid			coll = list_nth_oid(eq_colls, i);
				Node	   *join_eq = list_nth(eq_quals, i);
				bool		need_notnull;
				bool		removed = false;
				Index		collapsed_jrti = 0;
				ReplaceVarCtx rctx;

				if (!rte_is_anchor_rel(a_rte) ||
					!fk_constraint_valid(a_rte->relid, avar->varattno, e_rte->relid, e_att, opno, coll, pk_opfamily, pk_coll))
					continue;
				need_notnull = list_length(eq_quals) == 1 && !sift_agg_att_not_null(a_rte->relid, avar->varattno);
				if (!apply)
					return true;
				q->jointree = (FromExpr *) remove_from_jointree((Node *) q->jointree, (Index) r, join_eq, NULL, &removed, &collapsed_jrti);
				Assert(removed);
				rctx = (ReplaceVarCtx) {.top_q = q, .e_rti = (Index) r, .e_att = e_att, .collapsed_jrti = collapsed_jrti, .replacement = avar, .depth = 0};
				query_tree_mutator(q, replace_var_mutator, &rctx, QTW_DONT_COPY_QUERY | QTW_IGNORE_JOINALIASES);
				foreach_node(RangeTblEntry, rte, q->rtable)
				{
					if (rte->rtekind == RTE_JOIN && rte->joinaliasvars != NIL)
						rte->joinaliasvars = (List *) replace_var_mutator((Node *) rte->joinaliasvars, &rctx);
#if PG_VERSION_NUM >= 180000
					if (rte->rtekind == RTE_GROUP && rte->groupexprs != NIL)
						rte->groupexprs = (List *) replace_var_mutator((Node *) rte->groupexprs, &rctx);
#endif
				}
				if (need_notnull)
				{
					NullTest   *nt = makeNode(NullTest);

					nt->arg = (Expr *) copyObject(avar);
					nt->nulltesttype = IS_NOT_NULL;
					nt->argisrow = false;
					nt->location = -1;
					q->jointree->quals = (Node *) make_ands_explicit(lappend(make_ands_implicit((Expr *) q->jointree->quals), nt));
				}
				return true;
			}
		}
	}
	return false;
}

typedef struct CteReadWalk
{
	const char *name;
	List	   *qstack;			/* the queries from the one at hand up to the owner of the WITH */
	Bitmapset  *read;			/* the output columns of the CTE some reader names */
	bool		all;			/* a reader names its whole row */
} CteReadWalk;

static bool
cte_read_walker(Node *n, CteReadWalk *w)
{
	bool		r;

	if (n == NULL || w->all)
		return false;
	if (IsA(n, Var))
	{
		const Var  *v = (const Var *) n;
		const int	level = list_length(w->qstack) - 1 - (int) v->varlevelsup;
		const Query *vq = (int) v->varlevelsup < list_length(w->qstack) ? list_nth(w->qstack, v->varlevelsup) : NULL;
		const RangeTblEntry *rte = vq != NULL && v->varno >= 1 && v->varno <= list_length(vq->rtable) ? rt_fetch(v->varno, vq->rtable) : NULL;

		if (rte == NULL)
			return false;
		if (rte->rtekind == RTE_JOIN)
		{
			w->all |= v->varattno <= 0 || v->varlevelsup > 0;
			return !w->all && cte_read_walker(list_nth(rte->joinaliasvars, v->varattno - 1), w);
		}
		if (rte->rtekind == RTE_CTE && (int) rte->ctelevelsup == level && strcmp(rte->ctename, w->name) == 0)
		{
			w->all |= v->varattno <= 0;
			w->read = bms_add_member(w->read, Max(v->varattno, 0));
		}
		return false;
	}
	if (!IsA(n, Query))
		return expression_tree_walker(n, cte_read_walker, w);
	w->qstack = lcons(n, w->qstack);
	r = query_tree_walker((Query *) n, cte_read_walker, w, QTW_IGNORE_JOINALIASES);
	w->qstack = list_delete_first(w->qstack);
	return r;
}

/* contain_dml of PostgreSQL's subselect.c: a query below that writes or locks rows */
static bool
dml_walker(Node *n, void *cx)
{
	if (n == NULL)
		return false;
	if (!IsA(n, Query))
		return expression_tree_walker(n, dml_walker, cx);
	return ((Query *) n)->commandType != CMD_SELECT || ((Query *) n)->rowMarks != NIL || query_tree_walker((Query *) n, dml_walker, cx, 0);
}

typedef struct SelfrefWalk
{
	List	   *qstack;			/* the queries above the CTE, its owner first */
	int			base;			/* the index in qstack of the owner of the CTE the walk is in */
	Index		depth;
} SelfrefWalk;

static const CommonTableExpr *
owned_cte(const Query *owner, const char *name)
{
	const CommonTableExpr *found = NULL;

	foreach_node(CommonTableExpr, cte, owner->cteList)
		if (strcmp(cte->ctename, name) == 0)
			found = cte;
	SIFT_INVARIANT(found != NULL, "could not find CTE \"%s\"", name);
	return found;
}

static bool outer_selfref_walker(Node *n, SelfrefWalk *w);

static bool
outer_selfref(const CommonTableExpr *cte, List *qstack, int base)
{
	SelfrefWalk w = {.qstack = qstack, .base = base};

	return outer_selfref_walker(cte->ctequery, &w);
}

/* whether SS_process_ctes inlines the CTE of qstack[base] rather than plan it as a CTE Scan, which evaluates every output */
static bool
pg_inlines(const CommonTableExpr *cte, List *qstack, int base)
{
	return (cte->ctematerialized == CTEMaterializeNever || (cte->ctematerialized == CTEMaterializeDefault && cte->cterefcount == 1)) &&
		!cte->cterecursive && castNode(Query, cte->ctequery)->commandType == CMD_SELECT && !dml_walker(cte->ctequery, NULL) &&
		(cte->cterefcount <= 1 || !outer_selfref(cte, qstack, base)) && !contain_volatile_functions(cte->ctequery);
}

/*
 * contain_outer_selfref of PostgreSQL's subselect.c, a recursive self-reference to a CTE above the query the walk starts at, as it reads the CTE once SS_process_ctes has
 * inlined the CTEs read before it: one at or above the owner that PostgreSQL inlines brings its own outer self-references in
 */
static bool
outer_selfref_walker(Node *n, SelfrefWalk *w)
{
	bool		r;

	if (n == NULL)
		return false;
	if (IsA(n, RangeTblEntry))
	{
		const RangeTblEntry *rte = (const RangeTblEntry *) n;
		const int	owner = w->base + (int) rte->ctelevelsup - (int) w->depth;
		const CommonTableExpr *read;

		if (rte->rtekind != RTE_CTE || rte->ctelevelsup < w->depth)
			return false;
		if (rte->self_reference)
			return true;
		read = owned_cte(list_nth(w->qstack, owner), rte->ctename);
		return read->cterefcount <= 1 && pg_inlines(read, w->qstack, owner) && outer_selfref(read, w->qstack, owner);
	}
	if (!IsA(n, Query))
		return expression_tree_walker(n, outer_selfref_walker, w);
	w->depth++;
	r = query_tree_walker((Query *) n, outer_selfref_walker, w, QTW_EXAMINE_RTES_BEFORE);
	w->depth--;
	return r;
}

/*
 * The outputs of a CTE that PostgreSQL inlines and no reader names are NULL, as remove_unused_subquery_outputs makes them once it is a sub-select: `SELECT parent.*` of its body then
 * names no column of the parent, which may be stripped. An output that groups, sorts, returns a set, calls a volatile function or reads an outer self-reference stays: a CTE
 * that reads it is a CTE Scan
 */
static void
null_unread_outputs(List *qstack, CommonTableExpr *cte)
{
	Query	   *owner = linitial(qstack);
	Query	   *body = castNode(Query, cte->ctequery);
	CteReadWalk w = {.name = cte->ctename};
	SelfrefWalk sr = {.qstack = qstack, .base = 0, .depth = 1};

	if (!pg_inlines(cte, qstack, 0) || body->setOperations != NULL)
		return;
	cte_read_walker((Node *) owner, &w);
	if (w.all)
		return;
	foreach_node(TargetEntry, te, body->targetList)
		if (!te->resjunk && te->ressortgroupref == 0 && !bms_is_member(te->resno, w.read) && !IsA(te->expr, Const) &&
			!contain_volatile_functions((Node *) te->expr) && !expression_returns_set((Node *) te->expr) && !outer_selfref_walker((Node *) te->expr, &sr))
			te->expr = (Expr *) makeNullConst(exprType((Node *) te->expr), exprTypmod((Node *) te->expr), exprCollation((Node *) te->expr));
}

typedef struct StripWalk
{
	bool		apply;
	bool		found;
	List	   *qstack;			/* the queries above, the innermost first */
} StripWalk;

static bool strip_walker(Node *n, StripWalk *w);

static bool
strip_query(Query *q, StripWalk *w)
{
	if (q->commandType != CMD_SELECT || q->rowMarks != NIL)
		return false;
	if (q->setOperations == NULL && q->jointree != NULL)
	{
		while (strip_one_in_query(q, w->apply))
		{
			w->found = true;
			if (!w->apply)
				return true;
		}
	}
	foreach_node(CommonTableExpr, cte, q->cteList)
	{
		if (w->apply)
			null_unread_outputs(w->qstack, cte);
		if (strip_walker(cte->ctequery, w) && !w->apply)
			return true;
	}
	foreach_node(RangeTblEntry, rte, q->rtable)
		if (rte->rtekind == RTE_SUBQUERY && !rte->security_barrier && strip_walker((Node *) rte->subquery, w) && !w->apply)
			return true;
	if (q->hasSubLinks)
		return query_tree_walker(q, strip_walker, w, QTW_IGNORE_RANGE_TABLE | QTW_IGNORE_CTE_SUBQUERIES);
	return false;
}

static bool
strip_walker(Node *n, StripWalk *w)
{
	bool		r;

	if (n == NULL)
		return false;
	SIFT_SKIP_CONST_LIST(n, false);
	if (!IsA(n, Query))
		return expression_tree_walker(n, strip_walker, w);
	w->qstack = lcons(n, w->qstack);
	r = strip_query((Query *) n, w);
	w->qstack = list_delete_first(w->qstack);
	return r;
}

bool
sift_agg_pk_strip(Query *q, bool apply)
{
	StripWalk	w = {.apply = apply};

	if (q == NULL || q->commandType != CMD_SELECT)
		return false;
	strip_walker((Node *) q, &w);
	return w.found;
}
