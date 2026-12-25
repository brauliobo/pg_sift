/*
 * host_pg/bm25_pg_b_plan_a.c - Thin PG-only AST/RelOptInfo/IndexOptInfo/selectivity
 * leaf primitives for BM25 planner Rust orchestration.
 */
#include "host_pg/bm25_pg_b_int.h"
#include "access/nbtree.h"
#include "catalog/pg_aggregate.h"
#include "catalog/pg_am_d.h"
#include "catalog/pg_statistic.h"
#include "catalog/pg_type.h"
#include "commands/defrem.h"
#include "miscadmin.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "nodes/tidbitmap.h"
#include "optimizer/clauses.h"
#include "optimizer/cost.h"
#include "optimizer/optimizer.h"
#include "optimizer/paths.h"
#include "optimizer/restrictinfo.h"
#include "parser/parsetree.h"
#include "utils/array.h"
#include "utils/fmgroids.h"
#include "utils/lsyscache.h"
#include "utils/selfuncs.h"
#include "utils/syscache.h"
#include "agg/hybrid/int.h"
#include "bm25/doc.h"
#include "bm25/planner/int.h"
#include "bm25/score_fallback.h"
#include "core/catalog.h"
#include "core/limits.h"
#include "core/restrict.h"

static bool
semi_bad_walker(Node *node, void *ctx)
{
	if (node == NULL)
		return false;
	if (IsA(node, SubLink) || IsA(node, SubPlan) || IsA(node, Param))
		return true;
	return expression_tree_walker(node, semi_bad_walker, ctx);
}


static Bm25PgCall
plan_node_info(Node *n)
{
	switch (nodeTag(n))
	{
		case T_Var:
			return (Bm25PgCall) {.p = {n, ((Var *) n)->varnullingrels}, .i = {0, 1, ((Var *) n)->varno, ((Var *) n)->varattno, ((Var *) n)->varlevelsup}, .u = {((Var *) n)->vartype}};
		case T_Const:
			return (Bm25PgCall) {.p = {n}, .i = {0, 2}, .u = {((Const *) n)->consttype, (uint64) ((Const *) n)->constvalue, ((Const *) n)->constcollid}, .b = {((Const *) n)->constisnull}};
		case T_Param:
			return (Bm25PgCall) {.p = {n}, .i = {0, 3, ((Param *) n)->paramkind}, .u = {((Param *) n)->paramtype}};
		case T_OpExpr:
			return (Bm25PgCall) {.p = {n, ((OpExpr *) n)->args}, .i = {0, 4}, .u = {((OpExpr *) n)->opno}};
		case T_FuncExpr:
			return (Bm25PgCall) {.p = {n, ((FuncExpr *) n)->args}, .i = {0, 5}, .u = {((FuncExpr *) n)->funcid}, .b = {((FuncExpr *) n)->funcid == F_FLOAT8_FLOAT4}};
		case T_BoolExpr:
			return (Bm25PgCall) {.p = {n, ((BoolExpr *) n)->args}, .i = {0, 6, ((BoolExpr *) n)->boolop}};
		case T_NullTest:
			return (Bm25PgCall) {.p = {n, ((NullTest *) n)->arg}, .i = {0, 7, ((NullTest *) n)->nulltesttype}, .b = {((NullTest *) n)->argisrow}};
		case T_ScalarArrayOpExpr:
			return (Bm25PgCall) {.p = {n, ((ScalarArrayOpExpr *) n)->args}, .i = {0, 8}, .u = {((ScalarArrayOpExpr *) n)->opno}, .b = {((ScalarArrayOpExpr *) n)->useOr}};
		case T_RelabelType:
			return (Bm25PgCall) {.p = {n, ((RelabelType *) n)->arg}, .i = {0, 9}};
		case T_RestrictInfo:
			return (Bm25PgCall) {.p = {n, ((RestrictInfo *) n)->clause, ((RestrictInfo *) n)->mergeopfamilies}, .i = {0, 10}, .u = {((RestrictInfo *) n)->security_level}};
		case T_ArrayExpr:
			return (Bm25PgCall) {.p = {n, ((ArrayExpr *) n)->elements}, .i = {0, 11}};
		case T_Aggref:
			{
				Aggref	   *a = (Aggref *) n;

				return (Bm25PgCall) {.p = {n, a->args}, .i = {0, 12}, .b = {a->aggdistinct == NIL && a->aggorder == NIL && a->aggfilter == NULL && a->aggkind == AGGKIND_NORMAL && a->agglevelsup == 0 && a->aggsplit == AGGSPLIT_SIMPLE, a->aggfnoid == F_COUNT_, a->aggfnoid == F_COUNT_ANY}};
			}
		case T_TargetEntry:
			return (Bm25PgCall) {.p = {n, ((TargetEntry *) n)->expr, ((TargetEntry *) n)->resname}, .i = {0, 13, ((TargetEntry *) n)->resno}, .b = {((TargetEntry *) n)->resjunk}};
		case T_Limit:
			return (Bm25PgCall) {.p = {n, ((Limit *) n)->plan.lefttree, ((Limit *) n)->plan.qual, ((Limit *) n)->limitCount, ((Limit *) n)->limitOffset, ((Limit *) n)->plan.righttree}, .i = {0, 14, ((Limit *) n)->limitOption}};
		case T_CustomScan:
			{
				CustomScan *cs = (CustomScan *) n;

				return (Bm25PgCall) {.p = {n, cs->scan.plan.lefttree, cs->scan.plan.qual, cs->custom_private, cs->custom_plans, cs->scan.plan.righttree}, .i = {0, 15, cs->methods == &sift_scan_plan_methods ? 1 : (cs->methods == &sift_count_plan_methods ? 2 : (cs->methods == &sift_hybrid_plan_methods ? 3 : 0))}};
			}
		case T_CustomPath:
			{
				CustomPath *cp = (CustomPath *) n;

				return (Bm25PgCall) {.p = {n, cp->path.pathkeys, cp->custom_private}, .i = {0, 16, cp->methods == &sift_scan_path_methods ? 1 : (cp->methods == &sift_count_path_methods ? 2 : (cp->methods == &sift_fallback_path_methods ? 4 : 0)), cp->path.parallel_workers}, .u = {cp->flags}, .f = {cp->path.rows, cp->path.startup_cost, cp->path.total_cost}, .b = {cp->path.parallel_safe, cp->path.parallel_aware}};
			}
		case T_ProjectionPath:
			return (Bm25PgCall) {.p = {n, ((ProjectionPath *) n)->subpath}, .i = {0, 17}};
		case T_AppendPath:
			return (Bm25PgCall) {.p = {n, ((AppendPath *) n)->subpaths}, .i = {0, 18}};
		case T_MergeAppendPath:
			return (Bm25PgCall) {.p = {n, ((MergeAppendPath *) n)->subpaths}, .i = {0, 19}};
		case T_SortPath:
			return (Bm25PgCall) {.p = {n, ((SortPath *) n)->subpath}, .i = {0, 20}};
		case T_GatherPath:
			return (Bm25PgCall) {.p = {n, ((GatherPath *) n)->subpath}, .i = {0, 21}};
		case T_BitmapHeapPath:
			return (Bm25PgCall) {.p = {n, ((BitmapHeapPath *) n)->bitmapqual, ((BitmapHeapPath *) n)->path.param_info}, .i = {0, 22}, .f = {0, ((BitmapHeapPath *) n)->path.total_cost}, .b = {((BitmapHeapPath *) n)->path.parallel_safe}};
		case T_BitmapAndPath:
			return (Bm25PgCall) {.p = {n, ((BitmapAndPath *) n)->bitmapquals}, .i = {0, 23}};
		case T_BitmapOrPath:
			return (Bm25PgCall) {.p = {n, ((BitmapOrPath *) n)->bitmapquals}, .i = {0, 24}};
		case T_IndexPath:
			return (Bm25PgCall) {.p = {n, ((IndexPath *) n)->indexinfo, ((IndexPath *) n)->indexclauses}, .i = {0, 25}, .f = {((IndexPath *) n)->indextotalcost}};
		case T_Result:
			return (Bm25PgCall) {.p = {n, ((Plan *) n)->lefttree, ((Plan *) n)->qual, 0, 0, ((Plan *) n)->righttree}, .i = {0, 26}, .b = {((Result *) n)->resconstantqual != NULL}};
		case T_Gather:
			return (Bm25PgCall) {.p = {n, ((Plan *) n)->lefttree, ((Plan *) n)->qual, 0, 0, ((Plan *) n)->righttree}, .i = {0, 27}};
		case T_GatherMerge:
			return (Bm25PgCall) {.p = {n, ((Plan *) n)->lefttree, ((Plan *) n)->qual, 0, 0, ((Plan *) n)->righttree}, .i = {0, 28}};
		case T_IncrementalSort:
			return (Bm25PgCall) {.p = {n, ((Plan *) n)->lefttree, ((Plan *) n)->qual, 0, 0, ((Plan *) n)->righttree}, .i = {0, 29}};
		case T_MergeAppend:
			return (Bm25PgCall) {.p = {n, ((Plan *) n)->lefttree, ((Plan *) n)->qual, ((MergeAppend *) n)->mergeplans, 0, ((Plan *) n)->righttree}, .i = {0, 30}};
		case T_Append:
			return (Bm25PgCall) {.p = {n, ((Plan *) n)->lefttree, ((Plan *) n)->qual, ((Append *) n)->appendplans, 0, ((Plan *) n)->righttree}, .i = {0, 31}};
		case T_SubqueryScan:
			return (Bm25PgCall) {.p = {n, ((Plan *) n)->lefttree, ((Plan *) n)->qual, ((SubqueryScan *) n)->subplan, 0, ((Plan *) n)->righttree}, .i = {0, 32}};
		case T_ModifyTable:
			return (Bm25PgCall) {.p = {n, ((Plan *) n)->lefttree, ((Plan *) n)->qual, 0, ((ModifyTable *) n)->returningLists, ((Plan *) n)->righttree}, .i = {0, 33}};
		case T_BitmapHeapScan:
			return (Bm25PgCall) {.p = {n, ((Plan *) n)->lefttree, ((Plan *) n)->qual, 0, 0, ((Plan *) n)->righttree}, .i = {0, 34}};
		case T_BitmapIndexScan:
			return (Bm25PgCall) {.p = {n, ((BitmapIndexScan *) n)->indexqualorig, ((Plan *) n)->qual, 0, 0, ((Plan *) n)->righttree}, .i = {0, 35}, .u = {((BitmapIndexScan *) n)->indexid}};
		case T_BitmapAnd:
			return (Bm25PgCall) {.p = {n, ((BitmapAnd *) n)->bitmapplans, ((Plan *) n)->qual, 0, 0, ((Plan *) n)->righttree}, .i = {0, 36}};
		case T_BitmapOr:
			return (Bm25PgCall) {.p = {n, ((BitmapOr *) n)->bitmapplans, ((Plan *) n)->qual, 0, 0, ((Plan *) n)->righttree}, .i = {0, 37}};
		default:
			return (Bm25PgCall) {.p = {n}};
	}
}

void
bm25_pg_b_exec_plan_a(int32 op, Bm25PgCall *c)
{
	int			sub = (int) c->i[0], k = (int) c->i[1];

	if (op == 20)
	{
		if (sub == 0)
			*c = plan_node_info((Node *) c->p[0]);
		else if (sub == 1)
		{
			if (k == 0)
				c->i[2] = list_length((List *) c->p[0]);
			else if (k == 1)
				c->p[1] = list_nth((List *) c->p[0], (int) c->i[2]);
			else if (k == 2)
				c->i[3] = list_nth_int((List *) c->p[0], (int) c->i[2]);
			else if (k == 3)
				c->u[0] = list_nth_oid((List *) c->p[0], (int) c->i[2]);
			else if (k == 4)
				c->p[0] = lappend((List *) c->p[0], c->p[1]);
			else if (k == 5)
				c->p[0] = lappend_oid((List *) c->p[0], (Oid) c->u[0]);
			else if (k == 6)
				c->p[0] = list_append_unique((List *) c->p[0], c->p[1]);
			else if (k == 7)
				c->p[0] = list_concat((List *) c->p[0], (List *) c->p[1]);
			else if (k == 8)
				c->p[0] = list_concat_unique((List *) c->p[0], (List *) c->p[1]);
			else if (k == 9)
				c->b[0] = list_member((List *) c->p[0], c->p[1]);
			else if (k == 10)
				c->p[0] = list_delete_ptr((List *) c->p[0], c->p[1]);
			else if (k == 11)
				c->p[0] = list_copy((List *) c->p[0]);
			else if (k == 12)
				c->p[0] = list_copy_head((List *) c->p[0], (int) c->i[2]);
			else if (k == 13)
				c->p[0] = list_truncate((List *) c->p[0], (int) c->i[2]);
			else if (k == 14)
				c->p[0] = copyObject(c->p[0]);
			else if (k == 15)
				c->b[0] = equal(c->p[0], c->p[1]);
			else if (k == 16)
				lfirst(list_nth_cell((List *) c->p[0], (int) c->i[2])) = c->p[1];
			else if (k == 17)
				lfirst_int(list_nth_cell((List *) c->p[0], (int) c->i[2])) = (int) c->i[3];
		}
		else if (sub == 2)
		{
			if (k == 0)
				c->b[0] = bms_is_member((int) c->i[2], (const Bitmapset *) c->p[0]);
			else if (k == 1)
				c->b[0] = bms_is_subset((const Bitmapset *) c->p[0], (const Bitmapset *) c->p[1]);
			else if (k == 2)
				c->b[0] = bms_overlap((const Bitmapset *) c->p[0], (const Bitmapset *) c->p[1]);
			else if (k == 3)
				c->p[0] = bms_add_member((Bitmapset *) c->p[0], (int) c->i[2]);
			else if (k == 4)
				c->i[2] = bms_membership((const Bitmapset *) c->p[0]) == BMS_SINGLETON ? 1 : 0;
			else if (k == 5)
				c->i[2] = bms_singleton_member((const Bitmapset *) c->p[0]);
			else if (k == 6)
				c->i[3] = bms_next_member((const Bitmapset *) c->p[0], (int) c->i[2]);
			else if (k == 7)
				c->b[0] = bms_is_empty((const Bitmapset *) c->p[0]);
		}
		else if (sub == 3)
		{
			if (k == 0)
				c->p[0] = makeConst(INT8OID, -1, InvalidOid, sizeof(int64), Int64GetDatum(c->i[2]), false, FLOAT8PASSBYVAL);
			else if (k == 1)
				c->p[0] = makeConst(INT4OID, -1, InvalidOid, sizeof(int32), Int32GetDatum((int32) c->i[2]), false, true);
			else if (k == 2)
				c->p[0] = makeConst(OIDOID, -1, InvalidOid, sizeof(Oid), ObjectIdGetDatum((Oid) c->u[0]), false, true);
			else if (k == 3)
				c->p[0] = makeConst(BOOLOID, -1, InvalidOid, sizeof(bool), BoolGetDatum(c->b[0]), false, true);
			else if (k == 4)
				c->p[0] = makeConst(FLOAT8OID, -1, InvalidOid, sizeof(float8), Float8GetDatum(c->f[0]), false, FLOAT8PASSBYVAL);
			else if (k == 5)
			{
				int			n = (int) c->i[2];

				if (n == 0)
					c->p[0] = makeConst(BYTEAOID, -1, InvalidOid, -1, (Datum) 0, true, false);
				else
				{
					bytea	   *b = palloc(VARHDRSZ + (Size) n * sizeof(int64));

					SET_VARSIZE(b, VARHDRSZ + (Size) n * sizeof(int64));
					memcpy(VARDATA(b), c->p[0], (Size) n * sizeof(int64));
					c->p[0] = makeConst(BYTEAOID, -1, InvalidOid, -1, PointerGetDatum(b), false, false);
				}
			}
			else if (k == 6)
				c->p[0] = sift_strip_relabel((Node *) c->p[0]);
			else if (k == 7)
				c->p[0] = strip_implicit_coercions((Node *) c->p[0]);
		}
		else if (sub == 4)
		{
			if (k == 0)
			{
				const SiftCatalog *cat = sift_catalog();

				*c = (Bm25PgCall) {.u = {cat->am, cat->match_op, cat->match_func, cat->match_idx_func, cat->score_func, cat->max_score_func}};
			}
			else if (k == 1)
				*c = (Bm25PgCall) {.i = {0, 0, sift_filter_pushdown, work_mem, max_parallel_workers_per_gather}, .f = {cpu_operator_cost, cpu_tuple_cost, random_page_cost, seq_page_cost}, .b = {sift_enable_scan, sift_parallel_scan, sift_rls_scores, enable_bitmapscan}};
			else if (k == 2)
				c->f[0] = parallel_setup_cost;
			else if (k == 3)
			{
				Oid			oc = GetDefaultOpClass((Oid) c->u[1], BTREE_AM_OID);

				c->b[0] = OidIsValid(oc);
				if (c->b[0])
				{
					Oid			fam = get_opclass_family(oc), neg;
					int			st = get_op_opfamily_strategy((Oid) c->u[0], fam);

					neg = st == 0 ? get_negator((Oid) c->u[0]) : InvalidOid;
					c->i[2] = st;
					c->b[1] = OidIsValid(neg) && get_op_opfamily_strategy(neg, fam) == BTEqualStrategyNumber;
				}
			}
			else if (k == 4)
				c->u[1] = get_element_type((Oid) c->u[0]);
			else if (k == 5)
				c->i[2] = sift_attr_datum((Oid) c->u[0], (Datum) c->u[1]);
			else if (k == 6)
			{
				int64	   *set = NULL;
				bool		any_null = false;

				c->i[2] = sift_attr_array_set((Datum) c->u[0], SIFT_SEMI_MAX_SET, &set, &any_null);
				c->p[0] = set;
				c->b[0] = any_null;
			}
			else if (k == 7)
				c->b[0] = contain_volatile_functions((Node *) c->p[0]);
			else if (k == 8)
				c->b[0] = contain_volatile_functions((Node *) c->p[0]) || semi_bad_walker((Node *) c->p[0], NULL);
			else if (k == 9)
				c->u[3] = get_opfamily_member((Oid) c->u[0], (Oid) c->u[1], (Oid) c->u[2], (int16) c->i[2]);
			else if (k == 10)
				c->u[1] = get_commutator((Oid) c->u[0]);
			else if (k == 11)
				c->u[2] = get_opclass_family(GetDefaultOpClass((Oid) c->u[0], (Oid) c->u[1]));
			else if (k == 12)
				c->i[2] = get_op_opfamily_strategy((Oid) c->u[0], (Oid) c->u[1]);
		}
	}
	else if (op == 21)
	{
		if (sub == 0)
		{
			RelOptInfo *r = (RelOptInfo *) c->p[0];

			if (k == 0)
				*c = (Bm25PgCall) {.p = {r, r->baserestrictinfo, r->indexlist, r->joininfo, r->eclass_indexes, r->top_parent_relids, r->lateral_relids, r->relids}, .i = {0, 0, r->reloptkind}, .u = {r->relid}};
			else if (k == 1)
				*c = (Bm25PgCall) {.p = {r}, .i = {0, 0, r->reloptkind, r->rel_parallel_workers}, .u = {r->pages}, .f = {r->tuples, r->allvisfrac, r->rows}, .b = {r->consider_parallel}};
			else if (k == 2)
				*c = (Bm25PgCall) {.p = {r, r->pathlist, r->partial_pathlist}};
		}
		else if (sub == 1)
		{
			if (k == 0)
			{
				PlannerInfo *rt = (PlannerInfo *) c->p[0];

				*c = (Bm25PgCall) {.p = {rt, rt->all_baserels, rt->join_info_list, rt->eq_classes, rt->processed_tlist, rt->parse->havingQual, rt->query_pathkeys}, .u = {rt->qual_security_level}, .f = {rt->limit_tuples, rt->tuple_fraction}};
			}
			else if (k == 2)
			{
				IndexOptInfo *ii = (IndexOptInfo *) c->p[0];

				*c = (Bm25PgCall) {.p = {ii, ii->indexkeys, ii->indexprs, ii->rel, ii->indpred}, .i = {0, 0, ii->nkeycolumns, ii->ncolumns, ii->tree_height}, .u = {ii->indexoid, ii->rel->relid, ii->relam, ii->pages, ii->reltablespace}, .f = {ii->tuples}, .b = {ii->hypothetical, ii->amhasgetbitmap, ii->predOK}};
			}
			else if (k == 3)
			{
				PlannerInfo *rt = (PlannerInfo *) c->p[0];
				Index		x = (Index) c->u[0];
				RelOptInfo *d = rt->simple_rel_array[x];
				RangeTblEntry *rte = planner_rt_fetch(x, rt);

				*c = (Bm25PgCall) {.p = {rt, d, d ? d->baserestrictinfo : NIL}, .i = {0, 0, d ? d->reloptkind : 0, rte->rtekind, rte->relkind, sift_limit(semi_set, SIFT_SEMI_MAX_SET)}, .u = {x, rte->relid, d ? d->pages : 0}, .f = {d ? d->tuples : 0, d ? d->rows : 0}, .b = {rte->inh}};
			}
			else if (k == 4)
			{
				SpecialJoinInfo *sj = (SpecialJoinInfo *) c->p[0];

				*c = (Bm25PgCall) {.p = {sj, sj->min_lefthand, sj->syn_lefthand, sj->min_righthand, sj->syn_righthand}, .i = {0, 0, sj->jointype}};
			}
			else if (k == 5)
			{
				EquivalenceClass *ec = (EquivalenceClass *) c->p[0];

				*c = (Bm25PgCall) {.p = {ec, ec->ec_members, ec->ec_opfamilies}, .b = {ec->ec_has_const, ec->ec_broken}};
			}
			else if (k == 6)
			{
				EquivalenceMember *em = (EquivalenceMember *) c->p[0];

				*c = (Bm25PgCall) {.p = {em, em->em_expr}, .u = {em->em_datatype}, .b = {em->em_is_child}};
			}
			else if (k == 7)
				*c = (Bm25PgCall) {.p = {c->p[0], ((IndexClause *) c->p[0])->indexquals}, .i = {0, 0, ((IndexClause *) c->p[0])->indexcol}};
		}
		else if (sub == 2)
		{
			if (k == 0)
				c->f[0] = clauselist_selectivity((PlannerInfo *) c->p[0], (List *) c->p[1], (int) c->u[0], JOIN_INNER, NULL);
			else if (k == 1)
			{
				RelOptInfo *rel = (RelOptInfo *) c->p[1];
				List	   *paths = rel->pathlist, *partial = rel->partial_pathlist, *idxlist = rel->indexlist, *jinfo = rel->joininfo;
				bool		ej = rel->has_eclass_joins;
				uint64		saved = sift_plain_index_scans_off(rel);
				List	   *volatile out = NIL;

				rel->pathlist = rel->partial_pathlist = rel->joininfo = NIL;
				rel->indexlist = (List *) c->p[2];
				rel->has_eclass_joins = false;
				PG_TRY();
				{
					create_index_paths((PlannerInfo *) c->p[0], rel);
					out = rel->pathlist;
				}
				PG_FINALLY();
				{
					sift_plain_index_scans_restore(rel, saved);
					rel->pathlist = paths;
					rel->partial_pathlist = partial;
					rel->indexlist = idxlist;
					rel->joininfo = jinfo;
					rel->has_eclass_joins = ej;
				}
				PG_END_TRY();
				c->p[3] = out;
			}
			else if (k == 2)
			{
				IndexOptInfo *ii = (IndexOptInfo *) c->p[2];
				double		corr = 0;

				if (ii->relam == BTREE_AM_OID && ii->indexkeys[0] != 0)
				{
					HeapTuple	tup = SearchSysCache3(STATRELATTINH, ObjectIdGetDatum(planner_rt_fetch(((RelOptInfo *) c->p[1])->relid, (PlannerInfo *) c->p[0])->relid), Int16GetDatum(ii->indexkeys[0]), BoolGetDatum(false));

					if (HeapTupleIsValid(tup))
					{
						AttStatsSlot slot;

						if (get_attstatsslot(&slot, tup, STATISTIC_KIND_CORRELATION, InvalidOid, ATTSTATSSLOT_NUMBERS))
						{
							corr = slot.numbers[0];
							free_attstatsslot(&slot);
						}
						ReleaseSysCache(tup);
					}
				}
				c->f[0] = corr;
			}
			else if (k == 3)
			{
				IndexOptInfo *ii = (IndexOptInfo *) c->p[0];
				Expr	   *qual = (Expr *) c->p[1];
				Node	   *arg;
				Oid			opno;
				int			strat;

				c->b[0] = false;
				if (IsA(qual, OpExpr) && list_length(((OpExpr *) qual)->args) == 2)
					opno = ((OpExpr *) qual)->opno;
				else if (IsA(qual, ScalarArrayOpExpr) && ((ScalarArrayOpExpr *) qual)->useOr)
					opno = ((ScalarArrayOpExpr *) qual)->opno;
				else
					return;
				arg = sift_strip_relabel(lsecond(IsA(qual, OpExpr) ? ((OpExpr *) qual)->args : ((ScalarArrayOpExpr *) qual)->args));
				if (!IsA(arg, Const) || ((Const *) arg)->constisnull || (strat = get_op_opfamily_strategy(opno, ii->opfamily[0])) == 0)
					return;
				c->i[2] = strat;
				if (IsA(qual, ScalarArrayOpExpr))
				{
					ArrayType  *arr = DatumGetArrayTypeP(((Const *) arg)->constvalue);
					Oid			et = ARR_ELEMTYPE(arr), cmp = get_opfamily_proc(ii->opfamily[0], et, et, BTORDER_PROC);
					Datum	   *el, mn = 0, mx = 0;
					bool	   *nl, any = false, bv;
					int			n;
					int16		tl;
					char		al;
					FmgrInfo	fl;

					if (strat != BTEqualStrategyNumber || !OidIsValid(cmp))
						return;
					get_typlenbyvalalign(et, &tl, &bv, &al);
					deconstruct_array(arr, et, tl, bv, al, &el, &nl, &n);
					fmgr_info(cmp, &fl);
					for (int i = 0; i < n; i++)
					{
						if (nl[i])
							continue;
						if (!any || DatumGetInt32(FunctionCall2Coll(&fl, ii->indexcollations[0], el[i], mn)) < 0)
							mn = el[i];
						if (!any || DatumGetInt32(FunctionCall2Coll(&fl, ii->indexcollations[0], el[i], mx)) > 0)
							mx = el[i];
						any = true;
					}
					*c = (Bm25PgCall) {.i = {0, 0, strat}, .u = {et, (uint64) mn, (uint64) mx}, .b = {any}};
					return;
				}
				*c = (Bm25PgCall) {.i = {0, 0, strat}, .u = {((Const *) arg)->consttype, (uint64) ((Const *) arg)->constvalue, (uint64) ((Const *) arg)->constvalue}, .b = {true}};
			}
			else if (k == 4)
			{
				PlannerInfo *rt = (PlannerInfo *) c->p[0];
				RelOptInfo *rel = (RelOptInfo *) c->p[1];
				IndexOptInfo *ii = (IndexOptInfo *) c->p[2];
				Oid			typid, coll, opno;
				int32		typmod;
				int16		tl;
				bool		bv;
				OpExpr	   *cl;

				get_atttypetypmodcoll(planner_rt_fetch(rel->relid, rt)->relid, ii->indexkeys[0], &typid, &typmod, &coll);
				opno = get_opfamily_member(ii->opfamily[0], typid, (Oid) c->u[0], (int16) c->i[2]);
				if (!OidIsValid(opno))
				{
					c->f[0] = 0;
					return;
				}
				get_typlenbyval((Oid) c->u[0], &tl, &bv);
				cl = (OpExpr *) make_opclause(opno, BOOLOID, false, (Expr *) makeVar(rel->relid, ii->indexkeys[0], typid, typmod, coll, 0), (Expr *) makeConst((Oid) c->u[0], -1, coll, tl, (Datum) c->u[1], false, bv), InvalidOid, coll);
				set_opfuncid(cl);
				c->f[0] = clause_selectivity(rt, (Node *) cl, rel->relid, JOIN_INNER, NULL);
			}
			else if (k == 5)
				c->f[0] = estimate_array_length((PlannerInfo *) c->p[0], (Node *) c->p[1]);
			else if (k == 6)
			{
				IndexPath  *ip = (IndexPath *) c->p[1];
				Cost		st, tot;
				Selectivity sel;
				double		cor, pg;

				ip->indexinfo->amcostestimate((PlannerInfo *) c->p[0], ip, 1.0, &st, &tot, &sel, &cor, &pg);
				*c = (Bm25PgCall) {.f = {tot, pg}};
			}
			else if (k == 7)
			{
				BitmapHeapPath *bp = (BitmapHeapPath *) c->p[2];
				RelOptInfo *rel = (RelOptInfo *) c->p[1];
				double		tups = 0, pg;
				Cost		ic = 0;
				Selectivity bsel = 0;

				pg = compute_bitmap_pages((PlannerInfo *) c->p[0], rel, bp->bitmapqual, 1.0, &ic, &tups);
				cost_bitmap_tree_node(bp->bitmapqual, &ic, &bsel);
				*c = (Bm25PgCall) {.p = {0, 0, 0, bp->bitmapqual}, .u = {(uint64) rel->tuples, rel->pages, (uint64) tbm_calculate_entries((Size) work_mem * 1024)}, .f = {pg, ic, bsel, clamp_row_est(bsel * rel->tuples)}};
			}
			else if (k == 8)
				((PlannerInfo *) c->p[0])->glob->relationOids = lappend_oid(((PlannerInfo *) c->p[0])->glob->relationOids, (Oid) c->u[0]);
		}
	}
}

