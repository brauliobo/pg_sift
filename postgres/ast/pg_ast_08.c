#include "postgres.h"
#include "nodes/pathnodes.h"
#include <sys/mman.h>
#include "access/detoast.h"
#include "access/relation.h"
#include "catalog/pg_aggregate_d.h"
#include "catalog/pg_statistic.h"
#include "executor/nodeSubplan.h"
#include "optimizer/optimizer.h"
#include "parser/parsetree.h"
#include "storage/latch.h"
#include "tcop/pquery.h"
#include "tcop/tcopprot.h"
#include "utils/datum.h"
#include "utils/fmgroids.h"
#include "utils/formatting.h"
#include "utils/ruleutils.h"
#include "utils/timestamp.h"
#include "utils/varlena.h"
#include "agg/ffi.h"
#include "agg/par/ffi.h"
#include "agg/ext.h"
#include "agg/accumulator.h"
#include "agg/expr/pg.h"
#include "agg/two/ffi.h"
#include "core/cachebudget.h"
#include "core/ffi.h"
#include "core/runtime.h"
#include "postgres/ffi.h"

void sift_fields_from_expr(const FromExpr *node, uint64 *out) {
	out[0] = (uint64) (uintptr_t) (node->fromlist);
	out[1] = (uint64) (uintptr_t) (node->quals);
}

void sift_fields_join_expr(const JoinExpr *node, uint64 *out) {
	out[0] = (uint64) node->jointype;
	out[1] = (uint64) (uintptr_t) (node->larg);
	out[2] = (uint64) (uintptr_t) (node->rarg);
	out[3] = (uint64) (uintptr_t) (node->quals);
}

void sift_fields_array_expr(const ArrayExpr *node, uint64 *out) { out[0] = node->multidims; }

void sift_fields_subscript(const SubscriptingRef *node, uint64 *out) {
	out[0] = (uint64) (uintptr_t) (node->refassgnexpr);
	out[1] = node->refcontainertype;
}

void sift_fields_json_predicate(const JsonIsPredicate *node, uint64 *out) { out[0] = (uint64) (uintptr_t) (node->expr); }

void sift_fields_current_date(const SQLValueFunction *node, uint64 *out) { out[0] = (node->op == SVFOP_CURRENT_DATE); }

void sift_fields_set_columns(const SetOperationStmt *node, uint64 *out) {
	out[0] = (uint64) (uintptr_t) (node->colTypes);
	out[1] = (uint64) (uintptr_t) (node->groupClauses);
	out[2] = (uint64) (uintptr_t) (node->larg);
	out[3] = (uint64) (uintptr_t) (node->rarg);
}

void sift_fields_window_clause(const WindowClause *node, uint64 *out) {
	out[0] = (uint64) (uint32) node->frameOptions;
	out[1] = (uint64) (uintptr_t) (node->startOffset);
	out[2] = (uint64) (uintptr_t) (node->endOffset);
	out[3] = (uint64) (uintptr_t) (node->partitionClause);
	out[4] = (uint64) (uintptr_t) (node->orderClause);
}

void sift_fields_sort_group(const SortGroupClause *node, uint64 *out) {
	out[0] = node->sortop;
	out[1] = node->eqop;
}

void sift_fields_aggregate(const Aggref *node, uint64 *out) {
	out[0] = (uint64) (uintptr_t) (node->aggdirectargs);
	out[1] = (uint64) (uintptr_t) (node->aggorder);
	out[2] = (uint64) (uintptr_t) (node->aggdistinct);
	out[3] = (uint64) (uintptr_t) (node->args);
}

void sift_fields_window_func(const WindowFunc *node, uint64 *out) {
	out[0] = node->winfnoid;
	out[1] = node->winstar;
	out[2] = (uint64) (uintptr_t) (node->args);
}

void sift_fields_row_compare(const RowCompareExpr *node, uint64 *out) {
	out[0] = (uint64) (uintptr_t) (node->opnos);
	out[1] = (uint64) (uintptr_t) (node->opfamilies);
	out[2] = (uint64) (uintptr_t) (node->inputcollids);
	out[3] = (uint64) (uintptr_t) (node->largs);
	out[4] = (uint64) (uintptr_t) (node->rargs);
}

void sift_fields_min_max(const MinMaxExpr *node, uint64 *out) {
	out[0] = node->minmaxtype;
	out[1] = node->inputcollid;
	out[2] = (uint64) (uintptr_t) (node->args);
}

void sift_fields_subplan(const SubPlan *node, uint64 *out) {
	out[0] = (uint64) (uint32) node->plan_id;
	out[1] = (uint64) node->subLinkType;
	out[2] = node->firstColType;
	out[3] = node->useHashTable;
	out[4] = (uint64) (uintptr_t) (node->testexpr);
	out[5] = (uint64) (uintptr_t) (node->parParam);
	out[6] = (uint64) (uintptr_t) (node->args);
	out[7] = (uint64) (uintptr_t) (node->setParam);
}

void sift_fields_cte(const CommonTableExpr *node, uint64 *out) {
	out[0] = (uint64) (uintptr_t) (node->ctename);
	out[1] = node->cterecursive;
	out[2] = (uint64) (uintptr_t) (node->ctequery);
}

void sift_fields_range_function(const RangeTblFunction *node, uint64 *out) { out[0] = (uint64) (uintptr_t) (node->funcexpr); }

void sift_fields_rte(const RangeTblEntry *node, uint64 *out) {
	out[0] = node->rtekind;
	out[1] = node->relid;
	out[2] = (uint64) node->security_barrier |
			 ((uint64) node->self_reference << 1) |
			 ((uint64) node->inh << 2) |
			 ((uint64) (node->securityQuals != NIL) << 3) |
			 ((uint64) (node->tablesample != NULL) << 4) |
			 ((uint64) (uint8) node->relkind << 8) |
			 ((uint64) node->funcordinality << 16);
	out[3] = node->perminfoindex;
	out[4] = (uint64) (uintptr_t) (node->functions);
	out[5] = (uint64) (uintptr_t) (node->values_lists);
	out[6] = (uint64) (uintptr_t) (node->ctename);
	out[7] = node->ctelevelsup;
}

void sift_query_fields(const Query *node, uint64 *out) {
	out[0] = (uint64) (uintptr_t) (node->cteList);
	out[1] = (uint64) (uintptr_t) (node->rtable);
	out[2] = (uint64) (uintptr_t) (node->rteperminfos);
	out[3] = (uint64) (uintptr_t) (node->jointree);
	out[4] = (uint64) (uintptr_t) (node->setOperations);
	out[5] = (uint64) (uintptr_t) (node->havingQual);
	out[6] = (uint64) (uintptr_t) (node->limitOffset);
	out[7] = (uint64) node->hasRowSecurity |
			 ((uint64) node->hasModifyingCTE << 1) |
			 ((uint64) (node->utilityStmt != NULL) << 2) |
			 ((uint64) (node->rowMarks != NIL) << 3) |
			 ((uint64) (node->commandType == CMD_SELECT) << 4);
}

void sift_fields_planner(const PlannerInfo *node, uint64 *out) {
	out[0] = (uint64) (uintptr_t) (node->parent_root);
	out[1] = (uint64) (uintptr_t) (node->parse);
	out[2] = (uint64) (uintptr_t) (node->glob);
	out[3] = (uint64) (uintptr_t) (node->init_plans);
	out[4] = (uint64) (uintptr_t) (node->append_rel_list);
	out[5] = node->qual_security_level;
	out[6] = (uint64) (uintptr_t) (node->simple_rel_array);
	out[7] = (uint64) node->simple_rel_array_size;
}

void sift_fields_global(const PlannerGlobal *node, uint64 *out) { out[0] = (uint64) (uintptr_t) (node->subroots); }

void sift_fields_append_rel(const AppendRelInfo *node, uint64 *out) {
	out[0] = node->parent_relid;
	out[1] = node->child_relid;
}

void sift_fields_index(const IndexOptInfo *node, uint64 *out) {
	out[0] = node->hypothetical;
	out[1] = (uint64) (uintptr_t) (node->indpred);
	out[2] = node->predOK;
	out[3] = (uint64) node->ncolumns;
	out[4] = (uint64) (uintptr_t) (node->indexkeys);
}

void sift_fields_relation(RelOptInfo *node, uint64 *out) {
	out[0] = node->reloptkind;
	out[1] = IS_DUMMY_REL(node);
	out[2] = (uint64) (uintptr_t) (node->subroot);
	out[3] = node->rtekind;
	out[4] = (uint64) (uintptr_t) (node->baserestrictinfo);
	out[5] = (uint64) (uintptr_t) (node->joininfo);
}

void sift_fields_restriction(const RestrictInfo *node, uint64 *out) {
	out[0] = node->security_level;
	out[1] = (uint64) (uintptr_t) (node->orclause);
	out[2] = (uint64) (uintptr_t) (node->clause);
}

void sift_fields_set_operation(const SetOperationStmt *node, uint64 *out) {
	out[0] = (uint64) node->op;
	out[1] = node->all;
	out[2] = (uint64) (uintptr_t) (node->larg);
}

static int jcol_read_c(const AggPlan *p, const SiftAggCol *c) {
	return sift_agg_json_check_safe(p, c) ? -1
		   : c->jmember > 0
			   ? SIFT_AGG_JVIRT_SPAN + sift_agg_col_input_attno(c) - SIFT_AGG_JMEMBER_VATT
			   : (c->jleaf > 0 && !c->jtype && (c->jint || c->jsonb_cast || c->typid == FLOAT8OID) ? c->jleaf : -1);
}
static int jvatt_read_c(const AggPlan *p, int att) {
	return sift_agg_vatt_is_member(att)
			   ? (sift_agg_json_check_vatt_safe(p, att) ? -1 : SIFT_AGG_JVIRT_SPAN + att - SIFT_AGG_JMEMBER_VATT)
		   : sift_agg_vatt_raises(att) ? (sift_agg_json_check_vatt_safe(p, att) ? -1 : sift_agg_vatt_leaf(att))
									   : -1;
}

uint64 sift_json_order_spec(const AggPlan *p) { return SIFT_U64_PTR(&p->spec); }

uint64 sift_json_order_seed(const AggPlan *p) { return SIFT_U64_PTR(p->xseed); }

uint64 sift_json_order_restrictions(const AggPlan *p) { return SIFT_U64_PTR(p->rel->baserestrictinfo); }

uint64 sift_json_order_flags(const AggPlan *p) {
	const SiftJsonbOps *j = p->ops ? p->ops->jsonb : NULL;

	return (p->text ? 1 : 0) |
	    (j ? 2 : 0) |
	    (j && j->raise_after_quals ? 4 : 0) |
	    (j && j->raise_after_filter ? 8 : 0) |
	    (j && j->raise_in_groups ? 16 : 0) |
	    (j && j->tests_raise_in_groups ? 32 : 0) |
	    (j && j->unnest_raise_rows ? 64 : 0);
}

SiftStatus sift_json_order_safe(const AggPlan *p, const SiftAggCol *col, bool *out, SiftErrBuf *err) { SIFT_LEAF_TRY(*out = sift_agg_json_check_safe(p, col)); }

SiftStatus
sift_json_order_reads(const AggPlan *p, int att, uint64 *out, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		const SiftAggDerive *d = &p->spec.derive[att - 1];
		List	   *l = NIL;
		if (d->kind != SVD_PG_EXPR) {
			l = lappend_int(l, jcol_read_c(p, &d->src));
			for (int i = 0; i < d->ncond; i++)
				l = lappend_int(l, jcol_read_c(p, &d->cond[i]));
		} else {
			SiftAggPgItem it;
			sift_agg_pgexpr_item(&p->spec, d, &it);
			for (int i = 0; i < it.nin; i++) {
				int			rd = jvatt_read_c(p, it.col[i].attno);
				l = lappend_int(l, rd >= 0 ? rd : jcol_read_c(p, &it.col[i]));
			}
		}
		*out = SIFT_U64_PTR(l);
	); }

bool sift_json_order_group(const AggPlan *p, int att) { return p->leaves.schema && att <= p->leaves.schema->ncols && p->leaves.schema->cols[att - 1].kind == SIFT_COLK_GROUP; }

SiftStatus sift_json_order_vatt(const AggPlan *p, int att, int *out, SiftErrBuf *err) { SIFT_LEAF_TRY(*out = jvatt_read_c(p, att)); }

int sift_json_order_member(const AggPlan *p, int att) {
	SiftAggCol col = sift_agg_member_col(&p->spec, att);

	return SIFT_AGG_JVIRT_SPAN + (col.jsonb_cast ? (int) col.typid : 0);
}

bool sift_json_order_true(const Node *node) { return node && IsA(node, Const) && DatumGetBool(((const Const *) node)->constvalue); }

uint64 sift_json_order_coalesce(const CoalesceExpr *node) { return node->args ? SIFT_U64_PTR(linitial(node->args)) : 0; }

void sift_json_order_row(const RowCompareExpr *node, uint64 *left, uint64 *right) {
	*left = node->largs ? SIFT_U64_PTR(linitial(node->largs)) : 0;
	*right = node->rargs ? SIFT_U64_PTR(linitial(node->rargs)) : 0;
}

uint64 sift_json_order_formatted(const JsonExpr *node) { return SIFT_U64_PTR(node->formatted_expr); }

SiftStatus sift_json_order_leaked(Node *node, bool *out, SiftErrBuf *err) { SIFT_LEAF_TRY(*out = contain_leaked_vars(node)); }

SiftStatus sift_json_order_has_jsonb(Node *node, bool *out, SiftErrBuf *err) { SIFT_LEAF_TRY(*out = sift_agg_expr_has_jsonb(node)); }

SiftStatus sift_json_order_cost(const AggPlan *p, const RestrictInfo *ri, double *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		QualCost qc;

		cost_qual_eval_node(&qc, (Node *) ri->clause, p->root);
		*out = qc.startup + qc.per_tuple;
	); }

SiftStatus sift_json_order_qual(const AggPlan *p, const RestrictInfo *ri, bool *pseudo, uint64 *clause, uint64 *guarded, bool *batch, bool *unnest, SiftErrBuf *err) { SIFT_LEAF_TRY(
		*pseudo = ri->pseudoconstant;
		*clause = SIFT_U64_PTR(ri->clause);
		*guarded = SIFT_U64_PTR(sift_agg_guarded_qual(p->root, p->rel, ri));
		*batch = list_member_ptr(p->batch_quals, ri);
		*unnest = sift_agg_unnest_test_ri(p, ri);
	); }

SiftStatus sift_json_order_vars(AggPlan *mp, const Expr *node, uint64 *out, SiftErrBuf *err) { SIFT_LEAF_TRY(*out = SIFT_U64_PTR(sift_agg_plan_json_vars(mp, node, true))); }

SiftStatus sift_json_order_rows(AggPlan *mp, bool casts, bool *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		const Query *q = mp->root->parse;
		bool		ok = true;
		foreach_node(SortGroupClause, sgc, list_copy_head(q->sortClause, mp->spec.ntopk))
			if (agg_planned_expr_may_raise(mp->root, sift_agg_strip_safe_json_casts(mp, (Node *) sift_agg_plan_json_vars(mp, (Expr *) get_sortgroupclause_expr(sgc, q->targetList), true))))
				ok = false;
		foreach_node(TargetEntry, te, q->targetList)
			if (ok && contain_window_function((Node *) te->expr) && agg_planned_expr_may_raise(mp->root, sift_agg_strip_safe_json_casts(mp, (Node *) sift_agg_plan_json_vars(mp, te->expr, true))))
				ok = false;
		if (ok && !casts && mp->spec.vqual && agg_planned_qual_may_raise(mp->root, sift_agg_strip_safe_json_casts(mp, (Node *) mp->spec.vqual)))
			ok = false;
		*out = ok;
	); }
