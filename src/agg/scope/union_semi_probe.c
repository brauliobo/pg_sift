/*
 * agg/scope/union_semi_probe.c - narrow-driven semi-probe for JOIN_SEMI /
 * JOIN_INNER against a 2-leg SETOP_UNION subquery matching a sift_scope's
 * pairs definition.
 *
 * PostgreSQL cannot push outer join keys through SetOperationStmt(SETOP_UNION),
 * so `outer.id IN (leg1 UNION leg2)` materializes the entire UNION even when
 * the outer side has only a handful of surviving rows. When the UNION matches a
 * registered 2-leg sift_scope with a constant key filter, offer a CustomPath
 * that streams the outer child and probes membership only for its surviving
 * keys.
 */
#include "postgres.h"

#include "access/genam.h"
#include "access/htup_details.h"
#include "access/relation.h"
#include "access/table.h"
#include "access/tableam.h"
#include "catalog/pg_am.h"
#include "catalog/pg_class.h"
#include "catalog/pg_index.h"
#include "executor/executor.h"
#include "executor/nodeCustom.h"
#include "nodes/extensible.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/cost.h"
#include "optimizer/optimizer.h"
#include "optimizer/pathnode.h"
#include "optimizer/paths.h"
#include "optimizer/plancat.h"
#include "parser/parsetree.h"
#include "utils/builtins.h"
#include "utils/fmgroids.h"
#include "utils/lsyscache.h"
#include "utils/rel.h"
#include "utils/syscache.h"

#include "agg/settings.h"
#include "agg/scope/scope.h"
#include "col/scope/scope.h"
#include "core/catalog.h"
#include "core/compat.h"

typedef struct UnionSemiProbePath
{
	CustomPath	cpath;
	Oid			scope_ix;
	int32		scope_ord;
	int64		target_key;
	Oid			key_type;
	Expr	   *outer_expr;
	SiftScopeLeg legs[2];
} UnionSemiProbePath;

typedef struct UnionSemiProbeState
{
	CustomScanState css;
	PlanState  *outer_ps;
	ExprState  *outer_expr_state;
	int64		target_key;
	Oid			key_type;
	Oid			scope_ix;
	int32		scope_ord;
	SiftScopeLeg legs[2];
	Relation	leg0_rel;
	Relation	leg0_idx;
	Relation	leg1_rel;
	Relation	leg1_idx;
	Relation	via_rel;
	Relation	via_idx;
	ExprState  *via_pred_state;
	bool		leg0_ok;
	bool		leg1_ok;
} UnionSemiProbeState;

static Plan *plan_union_semi_probe(PlannerInfo *root, RelOptInfo *rel,
								   CustomPath *best_path, List *tlist,
								   List *clauses, List *custom_plans);
static Node *create_union_semi_probe_state(CustomScan *cscan);
static void begin_union_semi_probe(CustomScanState *node, EState *estate, int eflags);
static TupleTableSlot *exec_union_semi_probe(CustomScanState *node);
static void end_union_semi_probe(CustomScanState *node);
static void rescan_union_semi_probe(CustomScanState *node);

static const CustomPathMethods union_semi_probe_path_methods = {
	.CustomName = "Sift Scope Union Semi-Probe",
	.PlanCustomPath = plan_union_semi_probe,
};

const CustomScanMethods sift_agg_scope_union_semi_probe_methods = {
	.CustomName = "Sift Scope Union Semi-Probe",
	.CreateCustomScanState = create_union_semi_probe_state,
};

static const CustomExecMethods union_semi_probe_exec_methods = {
	.CustomName = "Sift Scope Union Semi-Probe",
	.BeginCustomScan = begin_union_semi_probe,
	.ExecCustomScan = exec_union_semi_probe,
	.EndCustomScan = end_union_semi_probe,
	.ReScanCustomScan = rescan_union_semi_probe,
};

static bool
datum_to_i64(Datum val, Oid typid, int64 *out)
{
	switch (typid)
	{
		case INT2OID:
			*out = (int64) DatumGetInt16(val);
			return true;
		case INT4OID:
			*out = (int64) DatumGetInt32(val);
			return true;
		case INT8OID:
			*out = DatumGetInt64(val);
			return true;
		default:
			return false;
	}
}

static Oid
i64_eq_func(Oid typid)
{
	switch (typid)
	{
		case INT2OID:
			return F_INT2EQ;
		case INT4OID:
			return F_INT4EQ;
		case INT8OID:
			return F_INT8EQ;
		default:
			return InvalidOid;
	}
}

static Datum
i64_to_datum(int64 v, Oid typid)
{
	switch (typid)
	{
		case INT2OID:
			return Int16GetDatum((int16) v);
		case INT4OID:
			return Int32GetDatum((int32) v);
		case INT8OID:
			return Int64GetDatum(v);
		default:
			return (Datum) 0;
	}
}

static AttrNumber
index_col_attno(Relation idx, AttrNumber heap_attno)
{
	if (idx == NULL || idx->rd_index == NULL)
		return InvalidAttrNumber;
	for (int i = 0; i < idx->rd_index->indnkeyatts; i++)
		if (idx->rd_index->indkey.values[i] == heap_attno)
			return (AttrNumber) (i + 1);
	return InvalidAttrNumber;
}

static int
scankey_attno_cmp(const void *a, const void *b)
{
	const ScanKeyData *ka = (const ScanKeyData *) a;
	const ScanKeyData *kb = (const ScanKeyData *) b;

	return (ka->sk_attno > kb->sk_attno) - (ka->sk_attno < kb->sk_attno);
}

static bool
probe_pair_index(Relation heap, Relation idx, AttrNumber a1, int64 v1, Oid t1,
				 AttrNumber a2, int64 v2, Oid t2, Snapshot snap)
{
	AttrNumber	ia1 = index_col_attno(idx, a1);
	AttrNumber	ia2 = index_col_attno(idx, a2);
	ScanKeyData skey[2];
	IndexScanDesc scandesc;
	TupleTableSlot *slot;
	bool		found = false;

	if (ia1 == InvalidAttrNumber || ia2 == InvalidAttrNumber)
		return false;
	if (!OidIsValid(i64_eq_func(t1)) || !OidIsValid(i64_eq_func(t2)))
		return false;
	ScanKeyInit(&skey[0], ia1, BTEqualStrategyNumber, i64_eq_func(t1),
				i64_to_datum(v1, t1));
	ScanKeyInit(&skey[1], ia2, BTEqualStrategyNumber, i64_eq_func(t2),
				i64_to_datum(v2, t2));
	qsort(skey, 2, sizeof(ScanKeyData), scankey_attno_cmp);
	scandesc = sift_index_beginscan(heap, idx, snap, 2);
	index_rescan(scandesc, skey, 2, NULL, 0);
	slot = table_slot_create(heap, NULL);
	if (index_getnext_slot(scandesc, ForwardScanDirection, slot))
		found = true;
	ExecDropSingleTupleTableSlot(slot);
	index_endscan(scandesc);
	return found;
}

static bool
probe_twohop(UnionSemiProbeState *st, int64 member, Snapshot snap)
{
	const SiftScopeLeg *leg = &st->legs[1];
	AttrNumber	imem = index_col_attno(st->via_idx, leg->via_member);
	Oid			mtype = get_atttype(leg->via_rel, leg->via_member);
	Oid			vtype = get_atttype(leg->via_rel, leg->via_join);
	Oid			l1_ktype = get_atttype(leg->rel, leg->key);
	Oid			l1_vtype = get_atttype(leg->rel, leg->member);
	ScanKeyData skey[1];
	IndexScanDesc scandesc;
	TupleTableSlot *slot;
	bool		found = false;

	if (imem != 1 || !OidIsValid(i64_eq_func(mtype)))
		return false;
	ScanKeyInit(&skey[0], imem, BTEqualStrategyNumber, i64_eq_func(mtype),
				i64_to_datum(member, mtype));
	scandesc = sift_index_beginscan(st->via_rel, st->via_idx, snap, 1);
	index_rescan(scandesc, skey, 1, NULL, 0);
	slot = table_slot_create(st->via_rel, NULL);
	while (index_getnext_slot(scandesc, ForwardScanDirection, slot))
	{
		bool		isnull;
		Datum		d;
		int64		via_val;

		if (st->via_pred_state != NULL)
		{
			ExprContext *econtext = st->css.ss.ps.ps_ExprContext;
			TupleTableSlot *saved = econtext->ecxt_scantuple;
			bool		ok;

			econtext->ecxt_scantuple = slot;
			ok = ExecQual(st->via_pred_state, econtext);
			econtext->ecxt_scantuple = saved;
			if (!ok)
				continue;
		}
		d = slot_getattr(slot, leg->via_join, &isnull);
		if (isnull || !datum_to_i64(d, vtype, &via_val))
			continue;
		if (probe_pair_index(st->leg1_rel, st->leg1_idx, leg->member, via_val,
							 l1_vtype, leg->key, st->target_key, l1_ktype, snap))
		{
			found = true;
			break;
		}
	}
	ExecDropSingleTupleTableSlot(slot);
	index_endscan(scandesc);
	return found;
}

static Oid
find_reverse_index(Oid relid, AttrNumber lead_attno, List *via_pred)
{
	Relation	rel = relation_open(relid, AccessShareLock);
	List	   *idxlist = RelationGetIndexList(rel);
	Oid			best = InvalidOid;

	foreach_oid(ixoid, idxlist)
	{
		Relation	ix = index_open(ixoid, AccessShareLock);

		if (ix->rd_rel->relam == BTREE_AM_OID &&
			ix->rd_indam->amgettuple != NULL &&
			ix->rd_index->indisvalid && ix->rd_index->indislive &&
			ix->rd_index->indnkeyatts >= 1 &&
			ix->rd_index->indkey.values[0] == lead_attno)
		{
			List	   *pred = RelationGetIndexPredicate(ix);

			if (pred != NIL && via_pred != NIL && equal(pred, via_pred))
			{
				best = ixoid;
				index_close(ix, AccessShareLock);
				break;
			}
			if (pred == NIL && !OidIsValid(best))
				best = ixoid;
		}
		index_close(ix, AccessShareLock);
	}
	list_free(idxlist);
	relation_close(rel, AccessShareLock);
	return best;
}

static bool
extract_union_key_const(const Query *matched, const SiftScopeLeg *leg,
						int64 *key_out, Oid *type_out)
{
	List	   *quals = sift_agg_scope_quals(matched->jointree->quals);
	Expr	   *kexpr = NULL;
	bool		found = false;

	foreach_ptr(Node, c, quals)
	{
		Expr	   *k;

		if (!sift_agg_scope_key_clause(c, 1, leg->key, &k))
			continue;
		if (found)
			return false;
		kexpr = k;
		found = true;
	}
	if (!found || kexpr == NULL || !IsA(kexpr, Const))
		return false;
	if (((Const *) kexpr)->constisnull)
		return false;
	*type_out = ((Const *) kexpr)->consttype;
	return datum_to_i64(((Const *) kexpr)->constvalue, *type_out, key_out);
}

static bool
find_matching_scope(const Query *subq, Oid *scope_ix_out, int32 *scope_ord_out,
					SiftScopeLeg legs_out[2], int64 *key_out, Oid *key_type_out)
{
	Oid			scope_am = sift_catalog()->scope_am;
	Relation	pg_class_rel;
	SysScanDesc scan;
	HeapTuple	tup;
	bool		matched_ok = false;

	if (!OidIsValid(scope_am))
		return false;
	pg_class_rel = table_open(RelationRelationId, AccessShareLock);
	scan = systable_beginscan(pg_class_rel, InvalidOid, false, NULL, 0, NULL);
	while (HeapTupleIsValid(tup = systable_getnext(scan)))
	{
		Form_pg_class cls = (Form_pg_class) GETSTRUCT(tup);
		Relation	ix;
		const SiftScopeSpecs *specs;

		if (cls->relkind != RELKIND_INDEX || cls->relam != scope_am)
			continue;
		ix = index_open(cls->oid, AccessShareLock);
		if (!ix->rd_index->indisvalid || !ix->rd_index->indislive)
		{
			index_close(ix, AccessShareLock);
			continue;
		}
		specs = sift_scope_specs(ix);
		for (int ord = 0; specs != NULL && ord < specs->n; ord++)
		{
			SiftScopeLeg legs[2];
			int			nlegs = sift_scope_legs(ix, ord, legs);
			const char *why = NULL;
			Query	   *matched;

			if (nlegs != 2)
				continue;
			matched = sift_agg_scope_match_two_paths(subq, legs, true, &why);
			if (matched == NULL)
				continue;
			if (!extract_union_key_const(matched, &legs[0], key_out, key_type_out))
				continue;
			if (!OidIsValid(legs[0].btree) || !OidIsValid(legs[1].btree) ||
				!OidIsValid(legs[1].via_rel))
				continue;
			if (!OidIsValid(find_reverse_index(legs[1].via_rel, legs[1].via_member,
											   legs[1].via_pred)))
				continue;
			*scope_ix_out = cls->oid;
			*scope_ord_out = ord;
			legs_out[0] = legs[0];
			legs_out[1] = legs[1];
			matched_ok = true;
			break;
		}
		index_close(ix, AccessShareLock);
		if (matched_ok)
			break;
	}
	systable_endscan(scan);
	table_close(pg_class_rel, AccessShareLock);
	return matched_ok;
}

static bool
find_join_eq_outer(RelOptInfo *outerrel, RelOptInfo *innerrel,
				   List *restrictlist, Expr **outer_expr_out)
{
	foreach_node(RestrictInfo, rinfo, restrictlist)
	{
		OpExpr	   *op;
		Node	   *l,
				   *r;
		Var		   *iv;
		Expr	   *oe;

		if (!IsA(rinfo->clause, OpExpr))
			continue;
		op = (OpExpr *) rinfo->clause;
		if (list_length(op->args) != 2)
			continue;
		l = linitial(op->args);
		r = lsecond(op->args);
		if (IsA(l, Var) && ((Var *) l)->varno == innerrel->relid &&
			((Var *) l)->varattno == 1 &&
			bms_is_subset(rinfo->right_relids, outerrel->relids))
		{
			iv = (Var *) l;
			oe = (Expr *) r;
		}
		else if (IsA(r, Var) && ((Var *) r)->varno == innerrel->relid &&
				 ((Var *) r)->varattno == 1 &&
				 bms_is_subset(rinfo->left_relids, outerrel->relids))
		{
			iv = (Var *) r;
			oe = (Expr *) l;
		}
		else
			continue;
		if (!OidIsValid(i64_eq_func(iv->vartype)))
			continue;
		if (exprType((Node *) oe) != iv->vartype)
			continue;
		*outer_expr_out = oe;
		return true;
	}
	return false;
}

void
sift_agg_union_semi_probe_paths(PlannerInfo *root, RelOptInfo *joinrel,
								RelOptInfo *outerrel, RelOptInfo *innerrel,
								JoinType jointype, JoinPathExtraData *extra)
{
	RelOptInfo *probe_outer = outerrel;
	RelOptInfo *probe_inner = innerrel;
	Query	   *subq;
	SetOperationStmt *so;
	Expr	   *outer_expr = NULL;
	Oid			scope_ix = InvalidOid;
	int32		scope_ord = 0;
	int64		target_key = 0;
	Oid			key_type = InvalidOid;
	SiftScopeLeg legs[2];
	UnionSemiProbePath *path;
	Path	   *opath;
	double		probe_cost;

	if (!sift_enable_agg || root->parse->commandType != CMD_SELECT ||
		root->rowMarks != NIL)
		return;
	if (jointype == JOIN_INNER)
	{
		if (innerrel->reloptkind == RELOPT_BASEREL && innerrel->rtekind == RTE_SUBQUERY &&
			innerrel->subroot != NULL && innerrel->subroot->parse->setOperations != NULL)
		{
			probe_outer = outerrel;
			probe_inner = innerrel;
		}
		else if (outerrel->reloptkind == RELOPT_BASEREL && outerrel->rtekind == RTE_SUBQUERY &&
				 outerrel->subroot != NULL && outerrel->subroot->parse->setOperations != NULL)
		{
			probe_outer = innerrel;
			probe_inner = outerrel;
		}
		else
			return;
	}
	else if (jointype != JOIN_SEMI)
		return;

	if (probe_inner->reloptkind != RELOPT_BASEREL || probe_inner->rtekind != RTE_SUBQUERY ||
		probe_inner->subroot == NULL)
		return;
	if (probe_outer->cheapest_total_path == NULL ||
		probe_outer->cheapest_total_path->param_info != NULL)
		return;
	if (probe_inner->cheapest_total_path == NULL)
		return;
	subq = probe_inner->subroot->parse;
	if (subq == NULL || subq->setOperations == NULL || !IsA(subq->setOperations, SetOperationStmt))
		return;
	so = (SetOperationStmt *) subq->setOperations;
	if (so->op != SETOP_UNION || so->all || list_length(subq->targetList) != 1)
		return;
	if (list_length(extra->restrictlist) != 1)
		return;
	if (!find_join_eq_outer(probe_outer, probe_inner, extra->restrictlist, &outer_expr))
		return;
	if (jointype == JOIN_INNER &&
		bms_is_member(probe_inner->relid,
					  pull_varnos(root, (Node *) joinrel->reltarget->exprs)))
		return;

	opath = probe_outer->cheapest_total_path;
	/* One direct btree lookup plus at most one two-hop lookup per outer row. */
	probe_cost = opath->rows * 2.0 * (cpu_index_tuple_cost + cpu_operator_cost);
	if (probe_cost >= probe_inner->cheapest_total_path->total_cost)
		return;
	if (!find_matching_scope(subq, &scope_ix, &scope_ord, legs, &target_key, &key_type))
		return;

	path = (UnionSemiProbePath *) palloc0(sizeof(*path));
	path->cpath.path.type = T_CustomPath;
	path->cpath.path.pathtype = T_CustomScan;
	path->cpath.path.parent = joinrel;
	path->cpath.path.pathtarget = joinrel->reltarget;
	path->cpath.path.param_info = NULL;
	path->cpath.path.parallel_aware = false;
	path->cpath.path.parallel_safe = false;
	path->cpath.path.parallel_workers = 0;
	path->cpath.path.rows = clamp_row_est(joinrel->rows);
	path->cpath.path.startup_cost = opath->startup_cost;
	path->cpath.path.total_cost = opath->total_cost + probe_cost;
	path->cpath.path.pathkeys = NIL;
	path->cpath.flags = 0;
	path->cpath.custom_paths = list_make1(opath);
	path->cpath.methods = &union_semi_probe_path_methods;
	path->scope_ix = scope_ix;
	path->scope_ord = scope_ord;
	path->target_key = target_key;
	path->key_type = key_type;
	path->outer_expr = copyObject(outer_expr);
	path->legs[0] = legs[0];
	path->legs[1] = legs[1];
	add_path(joinrel, &path->cpath.path);
}

static Plan *
plan_union_semi_probe(PlannerInfo *root, RelOptInfo *rel,
					  CustomPath *best_path, List *tlist,
					  List *clauses, List *custom_plans)
{
	UnionSemiProbePath *p = (UnionSemiProbePath *) best_path;
	CustomScan *cscan = makeNode(CustomScan);
	Plan	   *outer_plan = (Plan *) linitial(custom_plans);
	List	   *priv = NIL;

	cscan->scan.plan.targetlist = tlist;
	cscan->scan.plan.qual = NIL;
	cscan->scan.plan.lefttree = outer_plan;
	cscan->scan.scanrelid = 0;
	cscan->flags = best_path->flags;
	cscan->custom_plans = NIL;
	cscan->custom_scan_tlist = copyObject(outer_plan->targetlist);
	cscan->custom_exprs = list_make1(copyObject(p->outer_expr));
	cscan->methods = &sift_agg_scope_union_semi_probe_methods;
	priv = lappend(priv, makeConst(OIDOID, -1, InvalidOid, sizeof(Oid),
								   ObjectIdGetDatum(p->scope_ix), false, true));
	priv = lappend(priv, makeConst(INT4OID, -1, InvalidOid, sizeof(int32),
								   Int32GetDatum(p->scope_ord), false, true));
	priv = lappend(priv, makeConst(INT8OID, -1, InvalidOid, sizeof(int64),
								   Int64GetDatum(p->target_key), false, true));
	priv = lappend(priv, makeConst(OIDOID, -1, InvalidOid, sizeof(Oid),
								   ObjectIdGetDatum(p->key_type), false, true));
	cscan->custom_private = priv;
	return &cscan->scan.plan;
}

static Node *
create_union_semi_probe_state(CustomScan *cscan)
{
	UnionSemiProbeState *st = (UnionSemiProbeState *) palloc0(sizeof(*st));

	NodeSetTag(st, T_CustomScanState);
	st->css.flags = cscan->flags;
	st->css.methods = &union_semi_probe_exec_methods;
	return (Node *) st;
}

static void
begin_union_semi_probe(CustomScanState *node, EState *estate, int eflags)
{
	UnionSemiProbeState *st = (UnionSemiProbeState *) node;
	CustomScan *cscan = (CustomScan *) node->ss.ps.plan;
	List	   *priv = cscan->custom_private;
	Relation	ix;
	Oid			via_idx_oid;

	st->scope_ix = DatumGetObjectId(((Const *) list_nth(priv, 0))->constvalue);
	st->scope_ord = DatumGetInt32(((Const *) list_nth(priv, 1))->constvalue);
	st->target_key = DatumGetInt64(((Const *) list_nth(priv, 2))->constvalue);
	st->key_type = DatumGetObjectId(((Const *) list_nth(priv, 3))->constvalue);
	st->outer_ps = ExecInitNode(outerPlan(cscan), estate, eflags);
	outerPlanState(node) = st->outer_ps;
	st->outer_expr_state = ExecInitExpr((Expr *) linitial(cscan->custom_exprs), &node->ss.ps);

	ix = index_open(st->scope_ix, AccessShareLock);
	sift_scope_legs(ix, st->scope_ord, st->legs);
	index_close(ix, AccessShareLock);

	st->leg0_rel = table_open(st->legs[0].rel, AccessShareLock);
	st->leg0_idx = index_open(st->legs[0].btree, AccessShareLock);
	st->leg1_rel = table_open(st->legs[1].rel, AccessShareLock);
	st->leg1_idx = index_open(st->legs[1].btree, AccessShareLock);
	st->via_rel = table_open(st->legs[1].via_rel, AccessShareLock);
	via_idx_oid = find_reverse_index(st->legs[1].via_rel, st->legs[1].via_member,
									 st->legs[1].via_pred);
	st->via_idx = OidIsValid(via_idx_oid) ? index_open(via_idx_oid, AccessShareLock) : NULL;
	st->via_pred_state = (st->legs[1].via_pred != NIL)
		? ExecInitQual(st->legs[1].via_pred, NULL)
		: NULL;
	st->leg0_ok = (st->leg0_idx != NULL);
	st->leg1_ok = (st->leg1_idx != NULL && st->via_idx != NULL);
}

static TupleTableSlot *
exec_union_semi_probe(CustomScanState *node)
{
	UnionSemiProbeState *st = (UnionSemiProbeState *) node;
	Snapshot	snap = node->ss.ps.state->es_snapshot;
	ExprContext *econtext = node->ss.ps.ps_ExprContext;
	TupleTableSlot *scan_slot = node->ss.ss_ScanTupleSlot;

	for (;;)
	{
		TupleTableSlot *slot = ExecProcNode(st->outer_ps);
		Datum		d;
		bool		isnull;
		int64		member;
		Oid			mtype;
		bool		hit = false;

		if (TupIsNull(slot))
			return NULL;
		/*
		 * ExecInitCustomScan fixes scanops (and resultops when ps_ProjInfo == NULL)
		 * to TTSOpsVirtual because custom_scan_tlist is set; copy the outer child's
		 * slot into ss_ScanTupleSlot so all attributes are deformed and callers see
		 * the virtual slot they were compiled against.
		 */
		ExecCopySlot(scan_slot, slot);
		econtext->ecxt_scantuple = scan_slot;
		econtext->ecxt_outertuple = slot;
		d = ExecEvalExprSwitchContext(st->outer_expr_state, econtext, &isnull);
		if (isnull)
			continue;
		mtype = exprType((Node *) st->outer_expr_state->expr);
		if (!datum_to_i64(d, mtype, &member))
			continue;
		if (st->leg0_ok)
			hit = probe_pair_index(st->leg0_rel, st->leg0_idx,
								   st->legs[0].member, member, mtype,
								   st->legs[0].key, st->target_key, st->key_type,
								   snap);
		if (!hit && st->leg1_ok)
			hit = probe_twohop(st, member, snap);
		if (!hit)
			continue;
		if (node->ss.ps.ps_ProjInfo != NULL)
			return ExecProject(node->ss.ps.ps_ProjInfo);
		return scan_slot;
	}
}

static void
end_union_semi_probe(CustomScanState *node)
{
	UnionSemiProbeState *st = (UnionSemiProbeState *) node;

	if (st->outer_ps != NULL)
		ExecEndNode(st->outer_ps);
	if (st->via_idx != NULL)
		index_close(st->via_idx, AccessShareLock);
	if (st->via_rel != NULL)
		table_close(st->via_rel, AccessShareLock);
	if (st->leg1_idx != NULL)
		index_close(st->leg1_idx, AccessShareLock);
	if (st->leg1_rel != NULL)
		table_close(st->leg1_rel, AccessShareLock);
	if (st->leg0_idx != NULL)
		index_close(st->leg0_idx, AccessShareLock);
	if (st->leg0_rel != NULL)
		table_close(st->leg0_rel, AccessShareLock);
}

static void
rescan_union_semi_probe(CustomScanState *node)
{
	UnionSemiProbeState *st = (UnionSemiProbeState *) node;

	if (st->outer_ps != NULL)
		ExecReScan(st->outer_ps);
}
