/* check-memory: allow-allocs generic PG host leaf primitives follow caller MemoryContext */
#include "postgres.h"
#include "agg/ffi.h"
#include "postgres/pg_exec_group.h"
#include "postgres/ffi.h"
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
#include "agg/par/ffi.h"
#include "agg/ext.h"
#include "agg/accumulator.h"
#include "agg/expr/pg.h"
#include "agg/two/ffi.h"
#include "core/cachebudget.h"
#include "core/ffi.h"
#include "core/runtime.h"

static bool ile_list_child(Node *n, List **out) { return n != NULL ? ((*out = lappend(*out, n)), false) : false; }
static uint64 ile_make_expression(uint64 arg1, uint64 arg2, uint64 arg3, uint64 arg4, uint64 arg5, uint64 arg6, uint64 arg7, uint64 arg8, uint64 *o) {
	if (arg1 <= 4)
		return arg1 == 0 ? U(XMK(CaseExpr, .casetype = (Oid)arg4, .casecollid = (Oid)arg5,
								 .args = list_make1(XMK(CaseWhen, .expr = P(Expr, arg2),
														.result = P(Expr, arg3), .location = -1)),
								 .defresult = P(Expr, arg6), .location = -1))
			   : arg1 == 1
				   ? U(XMK(NullTest, .arg = P(Expr, arg2), .nulltesttype = IS_NULL, .argisrow = false))
			   : arg1 == 2 ? U(MK(RangeTblEntry, .rtekind = RTE_SUBQUERY, .subquery = P(Query, arg2),
								  .lateral = arg3 != 0, .eref = makeAlias(P(const char, arg4), P(List, arg5)),
								  .inFromCl = true))
			   : arg1 == 3
				   ? p2(o,
						U(MK(WindowClause, .partitionClause = P(List, arg2), .orderClause = P(List, arg3),
							 .frameOptions = FRAMEOPTION_DEFAULTS, .winref = 1)),
						U(XMK(WindowFunc, .winfnoid = F_ROW_NUMBER, .wintype = INT8OID, .winref = 1,
							  .location = -1)))
				   : (expand_planner_arrays(P(PlannerInfo, arg2), 1),
					  (P(PlannerInfo, arg2)->parse->rtable =
						   lappend(P(PlannerInfo, arg2)->parse->rtable, P(RangeTblEntry, arg3))),
					  (P(PlannerInfo, arg2)
						   ->simple_rte_array[list_length(P(PlannerInfo, arg2)->parse->rtable)] =
						   P(RangeTblEntry, arg3)),
					  (uint64)list_length(P(PlannerInfo, arg2)->parse->rtable));
	if (arg1 == 5) {
		const RangeTblEntry *og = P(const RangeTblEntry, arg2);
		RangeTblEntry *cp = ile_nd(sizeof(*cp), og);
		cp->eref = copyObject(og->eref);
		if (arg3 != 0)
			*cp = (RangeTblEntry){.type = T_RangeTblEntry,
								  .rtekind = og->rtekind,
								  .eref = cp->eref,
								  .lateral = true,
								  .functions = P(List, arg4),
								  .funcordinality = og->funcordinality,
								  .inFromCl = og->inFromCl,
								  .coltypes = og->coltypes,
								  .coltypmods = og->coltypmods,
								  .colcollations = og->colcollations};
		else if (arg4 != 0)
			*cp = (RangeTblEntry){.type = T_RangeTblEntry,
								  .rtekind = RTE_RESULT,
								  .eref = makeAlias(og->eref->aliasname, NIL),
								  .inFromCl = true};
		return U(cp);
	}
	if (arg1 == 6) {
		RelOptInfo *dim = arg2 != 0 ? ile_nd(sizeof(*dim), P(const RelOptInfo, arg2)) : makeNode(RelOptInfo);
		dim->reloptkind = RELOPT_BASEREL, dim->relid = (Index)arg3,
		dim->relids = bms_make_singleton((int)arg3), dim->rtekind = (RTEKind)arg4,
		dim->reltarget = P(PathTarget, arg5), dim->subroot = P(PlannerInfo, arg6),
		dim->lateral_relids = P(Bitmapset, arg7);
		dim->lateral_vars = dim->subplan_params = dim->baserestrictinfo = dim->joininfo = dim->pathlist =
			dim->partial_pathlist = NIL;
		if (arg8 != 0)
			dim->rows = P(const RelOptInfo, arg8)->rows, dim->tuples = P(const RelOptInfo, arg8)->tuples,
			dim->cheapest_total_path = P(const RelOptInfo, arg8)->cheapest_total_path;
		return U(dim);
	}
	if (arg1 == 7) {
		RelOptInfo *dim = P(RelOptInfo, arg2);
		Path *sub = P(Path, arg3);
		SubqueryScanPath *sp =
			ile_nd(sizeof(*sp), &(SubqueryScanPath){.path.type = T_SubqueryScanPath,
													.path.pathtype = T_SubqueryScan,
													.path.parent = dim,
													.path.pathtarget = dim->reltarget,
													.path.parallel_safe = sub->parallel_safe,
													.path.rows = sub->rows,
													.path.startup_cost = sub->startup_cost,
													.path.total_cost = U64F(arg4),
													.subpath = sub});
		return (dim->rows = sub->rows), (dim->pathlist = dim->cheapest_parameterized_paths = list_make1(sp)),
			   (dim->cheapest_startup_path = dim->cheapest_total_path = (Path *)sp), U(sp);
	}
	if (arg1 == 8) {
		RestrictInfo *c = ile_nd(sizeof(*c), P(const RestrictInfo, arg2));
		return (c->clause = P(Expr, arg3)), U(c);
	}
	return arg1 == 9 ? ((P(RelOptInfo, arg2)->baserestrictinfo =
							 lappend(P(RelOptInfo, arg2)->baserestrictinfo, P(void, arg3))),
						0)
					 : ((P(RestrictInfo, arg2)->is_pushed_down = arg3 != 0),
						(P(RestrictInfo, arg2)->pseudoconstant = arg4 != 0), 0);
}

extern SiftStatus sift_ap_append(List *list, void *item, List **out, SiftErrBuf *err);
extern SiftStatus sift_ile_append(List *arg0, void *arg1, uint64 *out, SiftErrBuf *err);
SiftStatus
sift_ile_append(List *arg0, void *arg1, uint64 *out, SiftErrBuf *err)
{
	List	   *res = NIL;
	SiftStatus	st = sift_ap_append(arg0, arg1, &res, err);

	out[0] = U(res);
	return st;
}
SiftStatus sift_ile_append_int(List *arg0, uint64 arg1, uint64 *out, SiftErrBuf *err) {
	SiftStatus status;

	if (arg0 != NIL && arg0->type == T_IntList && arg0->length < arg0->max_length) {
		arg0->elements[arg0->length++].int_value = (int) arg1;
		out[0] = U(arg0);
		return SIFT_STATUS_OK;
	}
	SIFT_HOST_TRY(err, status)
	{
		out[0] = (U(lappend_int(arg0, (int)arg1)));
	}
	SIFT_HOST_CATCH();
	return status;
}
SiftStatus sift_ile_append_oid(List *arg0, uint64 arg1, uint64 *out, SiftErrBuf *err) {
	SiftStatus status;

	if (arg0 != NIL && arg0->type == T_OidList && arg0->length < arg0->max_length) {
		arg0->elements[arg0->length++].oid_value = (Oid) arg1;
		out[0] = U(arg0);
		return SIFT_STATUS_OK;
	}
	SIFT_HOST_TRY(err, status)
	{
		out[0] = (U(lappend_oid(arg0, (Oid)arg1)));
	}
	SIFT_HOST_CATCH();
	return status;
}
SiftStatus sift_ile_concat(List *arg0, const List *arg1, uint64 *out, SiftErrBuf *err) { SIFT_LEAF_TRY(out[0] = (U(list_concat(arg0, arg1)))); }
SiftStatus sift_ile_copy_list(const List *arg0, uint64 *out, SiftErrBuf *err) { SIFT_LEAF_TRY(out[0] = (U(list_copy(arg0)))); }
SiftStatus sift_ile_set_int(List *arg0, uint64 arg1, uint64 arg2, uint64 *out) {
	out[0] = (((list_nth_cell(arg0, (int)arg1)->int_value = (int)arg2), 0));
	return SIFT_STATUS_OK;
}

SiftStatus
sift_ile_int_list(const int *arg0, uint64 arg1, uint64 *out, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		List *l = NIL;
		for (int i = 0; i < (int)arg1; i++)
			l = lappend_int(l, arg0[i]);
		out[0] = (U(l));
	); }

SiftStatus sift_ile_var(uint64 arg0, uint64 arg1, uint64 arg2, uint64 arg3, uint64 arg4, uint64 arg5, uint64 *out, SiftErrBuf *err) {
	SIFT_LEAF_TRY(out[0] = (U(makeVar((Index)arg0, (AttrNumber)arg1, (Oid)arg2, (int32)arg3, (Oid)arg4, (Index)arg5))));
}
SiftStatus sift_ile_constant(uint64 arg0, uint64 arg1, uint64 arg2, uint64 arg3, uint64 arg4, uint64 arg5, uint64 arg6, uint64 *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		out[0] =
			(U(makeConst((Oid)arg0, (int32)arg1, (Oid)arg2, (int)arg3, (Datum)arg4, arg5 != 0, arg6 != 0)));
	); }

SiftStatus sift_ile_string(const char *arg0, uint64 *out, SiftErrBuf *err) { SIFT_LEAF_TRY(out[0] = (U(makeString(pstrdup(arg0))))); }
SiftStatus sift_ile_string_value(const String *arg0, uint64 *out) {
	out[0] = (U(arg0->sval));
	return SIFT_STATUS_OK;
}
SiftStatus sift_ile_var_att(Var *arg0, uint64 arg1, uint64 *out) {
	out[0] = (((arg0->varattno = arg0->varattnosyn = (AttrNumber)arg1), 0));
	return SIFT_STATUS_OK;
}
SiftStatus sift_ile_plain_var(const Node *arg0, uint64 *out) {
	out[0] = (U(sift_agg_plain_var(arg0)));
	return SIFT_STATUS_OK;
}
SiftStatus sift_ile_partition(uint64 arg0, uint64 arg1, uint64 *out) {
	out[0] = ((arg1 == 0   ? U(P(const PartitionPruneInfo, arg0)->prune_infos)
			   : arg1 == 1 ? p2(out, U(P(const PartitionedRelPruneInfo, arg0)->initial_pruning_steps),
								U(P(const PartitionedRelPruneInfo, arg0)->exec_pruning_steps))
						   : U(P(const PartitionPruneStepOp, arg0)->exprs)));
	return SIFT_STATUS_OK;
}
SiftStatus sift_ile_coercion(const CoerceViaIO *arg0, uint64 *out) {
	out[0] = (p3(out, U(arg0->arg), arg0->resulttype, arg0->resultcollid));
	return SIFT_STATUS_OK;
}
SiftStatus sift_ile_restriction(const RestrictInfo *arg0, uint64 *out) {
	out[0] = (p8(out, U(arg0->clause), U(arg0->clause_relids), U(arg0->left_relids), U(arg0->right_relids),
				 U(arg0->outer_relids), U(arg0->mergeopfamilies),
				 (uint64)arg0->pseudoconstant | ((uint64)arg0->can_join << 1) |
					 ((uint64)arg0->is_pushed_down << 2) | ((uint64)arg0->is_clone << 3),
				 0));
	return SIFT_STATUS_OK;
}
SiftStatus sift_ile_equivalence(const EquivalenceClass *arg0, uint64 *out) {
	out[0] = (p8(out, U(arg0->ec_merged), U(arg0->ec_relids), U(arg0->ec_sources), U(arg0->ec_members),
				 arg0->ec_collation,
				 (uint64)arg0->ec_has_const | ((uint64)arg0->ec_has_volatile << 1) |
					 ((uint64)sift_agg_std_ec_ops(arg0) << 2),
				 0, 0));
	return SIFT_STATUS_OK;
}
SiftStatus sift_ile_member(const EquivalenceMember *arg0, uint64 *out) {
	out[0] = (p3(out, arg0->em_is_child, U(arg0->em_expr), U(arg0->em_relids)));
	return SIFT_STATUS_OK;
}
SiftStatus sift_ile_join(const SpecialJoinInfo *arg0, uint64 *out) {
	out[0] = (p3(out, (uint64)arg0->jointype, U(arg0->syn_lefthand), U(arg0->syn_righthand)));
	return SIFT_STATUS_OK;
}
SiftStatus sift_ile_bitmap(uint64 arg0, uint64 arg1, uint64 arg2, uint64 *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		out[0] = ((arg1 == 5   ? (bms_free(P(Bitmapset, arg0)), 0)
				   : arg1 == 0 ? (uint64)bms_membership(P(const Bitmapset, arg0))
				   : arg1 == 1 ? bms_is_member((int)arg2, P(const Bitmapset, arg0))
				   : arg1 == 2 ? bms_overlap(P(const Bitmapset, arg0), P(const Bitmapset, arg2))
				   : arg1 == 3 ? (uint64)bms_num_members(P(const Bitmapset, arg0))
							   : (uint64)(int64)bms_next_member(P(const Bitmapset, arg0), (int)(int64)arg2)));
	); }

SiftStatus sift_ile_attributes(Node *arg0, uint64 arg1, Bitmapset *arg2, uint64 *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		Bitmapset *attrs = arg2;
		out[0] = (pull_varattnos(arg0, (Index)arg1, &attrs), U(attrs));
	); }

SiftStatus sift_ile_vars(Node *arg0, uint64 *out, SiftErrBuf *err) { SIFT_LEAF_TRY(out[0] = (U(pull_var_clause(arg0, PVC_RECURSE_PLACEHOLDERS)))); }
SiftStatus sift_ile_varnos(PlannerInfo *arg0, Node *arg1, uint64 *out, SiftErrBuf *err) { SIFT_LEAF_TRY(out[0] = (U(pull_varnos(arg0, arg1)))); }
SiftStatus sift_ile_clauses(List *arg0, uint64 *out, SiftErrBuf *err) { SIFT_LEAF_TRY(out[0] = (U(extract_actual_clauses(arg0, false)))); }
SiftStatus sift_ile_constants(uint64 *out) {
	out[0] = (p2(out, (uint64)(int64)FirstLowInvalidHeapAttributeNumber, (uint64)(int64)INDEX_VAR));
	return SIFT_STATUS_OK;
}
SiftStatus sift_ile_placeholder(const PlaceHolderVar *arg0, uint64 *out) {
	out[0] = (U(arg0->phexpr));
	return SIFT_STATUS_OK;
}
SiftStatus sift_ile_source_at(const SiftAggRelSource *arg0, uint64 arg1, uint64 *out) {
	out[0] = (U(&arg0[(int)arg1]));
	return SIFT_STATUS_OK;
}
SiftStatus sift_ile_current(uint64 *out) {
	out[0] = (U(CurrentMemoryContext));
	return SIFT_STATUS_OK;
}
SiftStatus sift_ile_boolean(uint64 arg0, List *arg1, uint64 *out, SiftErrBuf *err) { SIFT_LEAF_TRY(out[0] = (U(makeBoolExpr((BoolExprType)arg0, arg1, -1)))); }
SiftStatus sift_ile_function(uint64 arg0, uint64 arg1, List *arg2, uint64 arg3, uint64 arg4, uint64 *out, SiftErrBuf *err) {
	SIFT_LEAF_TRY(out[0] = (U(makeFuncExpr((Oid)arg0, (Oid)arg1, arg2, (Oid)arg3, (Oid)arg4, COERCE_EXPLICIT_CALL))));
}
SiftStatus sift_ile_parameter(uint64 arg0, uint64 arg1, uint64 arg2, uint64 arg3, uint64 arg4, uint64 *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		out[0] = (U(XMK(Param, .paramkind = (ParamKind)arg0, .paramid = (int)arg1, .paramtype = (Oid)arg2,
						.paramtypmod = (int32)arg3, .paramcollid = (Oid)arg4, .location = -1)));
	); }

SiftStatus sift_ile_expression(uint64 arg0, uint64 arg1, uint64 arg2, uint64 *out, SiftErrBuf *err) {
	SiftStatus status;

	if ((arg1 == 0 && P(OpExpr, arg0)->opfuncid != InvalidOid) ||
		(arg1 == 1 && P(ScalarArrayOpExpr, arg0)->opfuncid != InvalidOid) ||
		(arg1 == 11 && arg0 == 0) || (arg1 == 4 && !stack_is_too_deep()))
	{
		out[0] = arg1 == 0 ? p4(out, P(OpExpr, arg0)->opfuncid, P(OpExpr, arg0)->opresulttype, P(OpExpr, arg0)->opcollid, P(OpExpr, arg0)->inputcollid)
			: arg1 == 1 ? p3(out, P(ScalarArrayOpExpr, arg0)->opfuncid, P(ScalarArrayOpExpr, arg0)->inputcollid, U(P(ScalarArrayOpExpr, arg0)->args))
			: 0;
		return SIFT_STATUS_OK;
	}
	if (arg1 >= 5 && arg1 != 11 && arg1 != 12 && arg1 != 13) {
		out[0] = arg1 == 5 ? IsInParallelMode()
			: arg1 == 6 ? IsTransactionState()
			: arg1 == 7 ? bms_is_subset(P(const Bitmapset, arg0), P(const Bitmapset, arg2))
			: arg1 == 8 ? bms_is_empty(P(const Bitmapset, arg0))
			: arg1 == 9 ? list_member_int(P(const List, arg0), (int) arg2)
			: arg1 == 10 ? list_nth_oid(P(const List, arg0), (int) arg2)
			: arg1 == 14 ? is_andclause(P(const void, arg0))
			: arg1 == 15 ? U(get_tle_by_resno(P(List, arg0), (AttrNumber) arg2))
			: arg1 == 16 ? U(P(const RangeTblEntry, arg0)->securityQuals)
			: arg1 == 17 ? P(const FuncExpr, arg0)->funcvariadic
			: P(const FuncExpr, arg0)->funccollid;
		return SIFT_STATUS_OK;
	}
	SIFT_HOST_TRY(err, status)
	{
		if (arg1 == 0) {
			OpExpr *op = P(OpExpr, arg0);

			set_opfuncid(op);
			out[0] = p4(out, op->opfuncid, op->opresulttype, op->opcollid, op->inputcollid);
		}
		else if (arg1 == 1) {
			ScalarArrayOpExpr *op = P(ScalarArrayOpExpr, arg0);

			set_sa_opfuncid(op);
			out[0] = p3(out, op->opfuncid, op->inputcollid, U(op->args));
		}
		else if (arg1 == 4) {
			check_stack_depth();
			out[0] = 0;
		}
		else if (arg1 == 11) {
			list_free(P(List, arg0));
			out[0] = 0;
		}
		else {
			out[0] = arg1 == 2 ? U(eval_const_expressions(NULL, P(Node, arg0)))
				: arg1 == 3 ? sift_pg_expr_nonstrict(P(Node, arg0))
				: arg1 == 12 ? U(list_make1(P(void, arg0)))
				: U(list_make2(P(void, arg0), P(void, arg2)));
		}
	}
	SIFT_HOST_CATCH();
	return status;
}
SiftStatus sift_ile_query_children(const Query *arg0, uint64 *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		Query post = *arg0;
		List *res = NIL;
		post.cteList = post.rtable = NIL, post.jointree = NULL, post.setOperations = NULL;
		out[0] = ((void)query_tree_walker(&post, ile_list_child, &res,
										  QTW_IGNORE_RANGE_TABLE | QTW_IGNORE_CTE_SUBQUERIES),
				  U(res));
	); }

SiftStatus sift_ile_copy_index(uint64 arg0, uint64 arg2, uint64 arg3, uint64 arg4, uint64 arg5, uint64 *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		{
			if (arg2 == 3) {
				RelOptInfo *rel = ile_nd(sizeof(*rel), P(const RelOptInfo, arg0));
				rel->pathlist = rel->ppilist = rel->partial_pathlist = rel->cheapest_parameterized_paths =
					rel->indexlist = NIL;
				rel->cheapest_startup_path = rel->cheapest_total_path = NULL;
				rel->baserestrictinfo = list_concat(list_copy(rel->baserestrictinfo), P(List, arg3));
				foreach_ptr (IndexOptInfo, ix, P(const RelOptInfo, arg0)->indexlist)
				{
					IndexOptInfo *o = ile_nd(sizeof(*o), ix);
					o->rel = rel, rel->indexlist = lappend(rel->indexlist, o);
				}
				{
					out[0] = (set_baserel_size_estimates(P(PlannerInfo, arg4), rel),
							  check_index_predicates(P(PlannerInfo, arg4), rel), U(rel));
					goto done;
				}
			}
			if (arg2 == 4) {
				RelOptInfo *rr = ile_nd(sizeof(*rr), P(const IndexOptInfo, arg0)->rel);
				IndexOptInfo *ri = ile_nd(sizeof(*ri), P(const IndexOptInfo, arg0));
				IndexClause *ic = MK(IndexClause, .rinfo = P(RestrictInfo, arg3),
									 .indexquals = list_make1(P(RestrictInfo, arg3)));
				ri->rel = rr,
				ri->indrestrictinfo = lappend(list_copy(ri->indrestrictinfo), P(RestrictInfo, arg3)),
				rr->baserestrictinfo = lappend(list_copy(rr->baserestrictinfo), P(RestrictInfo, arg3)),
				rr->rows = clamp_row_est(Min(rr->rows, U64F(arg5)));
				{
					out[0] = (p2(out,
								 U(create_index_path(P(PlannerInfo, arg4), ri, list_make1(ic), NIL, NIL, NIL,
													 ForwardScanDirection, false, NULL, 1.0, false)),
								 F64U(rr->baserestrictcost.per_tuple)));
					goto done;
				}
			}
			if (arg2 == 1) {
				OpExpr *c = ile_nd(sizeof(*c), P(const OpExpr, arg0));
				{
					out[0] = ((c->args = P(List, arg3)), U(c));
					goto done;
				}
			}
			ScalarArrayOpExpr *sa = arg2 == 0 && arg0 != 0
										? ile_nd(sizeof(*sa), P(const ScalarArrayOpExpr, arg0))
										: XMK(ScalarArrayOpExpr, .opno = (Oid)arg0,
											  .opfuncid = arg2 == 2 ? get_opcode((Oid)arg0) : InvalidOid,
											  .useOr = true, .inputcollid = (Oid)arg3, .location = -1);
			{
				out[0] = ((sa->args = P(List, (arg2 == 2 ? arg4 : arg3))), U(sa));
				goto done;
			}
		}
	done:
		(void)0;
	); }

uint64 sift_ile_examine_rtes(void) { return QTW_EXAMINE_RTES_BEFORE; }
uint64 sift_ile_skip_subqueries(void) { return QTW_IGNORE_RT_SUBQUERIES | QTW_IGNORE_CTE_SUBQUERIES | QTW_IGNORE_JOINALIASES; }
uint64 sift_ile_skip_join_aliases(void) { return QTW_IGNORE_JOINALIASES; }
const Bitmapset * sift_ile_nulling_rels(const Var *var) { return var->varnullingrels; }
void sift_ile_rebase_var(Var *var) {
	var->varnullingrels = NULL;
	var->varno = 1;
	var->varlevelsup = 0;
}
Index sift_ile_levels_up(const Node *node) {
	switch (nodeTag(node)) {
		case T_Var:
			return ((const Var *) node)->varlevelsup;
		case T_Aggref:
			return ((const Aggref *) node)->agglevelsup;
		case T_GroupingFunc:
			return ((const GroupingFunc *) node)->agglevelsup;
		case T_PlaceHolderVar:
			return ((const PlaceHolderVar *) node)->phlevelsup;
		default:
			return 0;
	}
}
const char * sift_ile_rte_alias(const RangeTblEntry *rte) { return rte->eref ? rte->eref->aliasname : NULL; }
SiftStatus sift_ile_change(uint64 arg0, uint64 arg1, uint64 arg2, uint64 arg3, uint64 *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		out[0] = ((arg1 == 0   ? (ChangeVarNodes(P(Node, arg0), (int)arg2, (int)arg3, 0), 0)
				   : arg1 == 1 ? U(bms_make_singleton((int)arg0))
				   : arg1 == 2 ? U(bms_add_member(P(Bitmapset, arg0), (int)arg2))
				   : arg1 == 3 ? bms_equal(P(const Bitmapset, arg0), P(const Bitmapset, arg2))
				   : arg1 == 4 ? (uint64)bms_singleton_member(P(const Bitmapset, arg0))
				   : arg1 == 5 ? U(list_concat_copy(P(const List, arg0), P(const List, arg2)))
				   : arg1 == 6 ? list_member(P(const List, arg0), P(const void, arg2))
				   : arg1 == 7 ? U(list_append_unique_ptr(P(List, arg0), P(void, arg2)))
							   : U(make_simple_restrictinfo(P(PlannerInfo, arg0), P(Expr, arg2)))));
	); }

SiftStatus sift_ile_state(uint64 arg0, uint64 arg1, uint64 arg2, uint64 arg3, uint64 arg4, uint64 *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		out[0] = ((
			arg1 == 3
				? (IsA(P(const PlanState, arg0)->plan, IndexScan)
					   ? p2(out,
							U(list_concat_copy(
								((const IndexScan *)P(const PlanState, arg0)->plan)->indexqualorig,
								P(const PlanState, arg0)->plan->qual)),
							U(RelationGetIndexPredicate(
								((const IndexScanState *)P(const PlanState, arg0))->iss_RelationDesc)))
					   : p2(out,
							U(list_concat(
								list_concat_copy(
									((const IndexOnlyScan *)P(const PlanState, arg0)->plan)->indexqual,
									((const IndexOnlyScan *)P(const PlanState, arg0)->plan)->recheckqual),
								list_concat_copy(
									((const IndexOnlyScan *)P(const PlanState, arg0)->plan)->indexorderby,
									P(const PlanState, arg0)->plan->qual))),
							U(RelationGetIndexPredicate(
								((const IndexOnlyScanState *)P(const PlanState, arg0))->ioss_RelationDesc))))
			: arg1 == 5 ? ((P(Plan, arg0)->qual = lappend(P(Plan, arg0)->qual, P(void, arg2))), 0)
			: arg1 == 0 ? p4(out, U(P(const Plan, arg0)->targetlist), U(P(const Plan, arg0)->lefttree),
							 U(P(const Plan, arg0)->righttree), U(P(const Plan, arg0)->qual))
			: arg1 == 1 ? (IsA(P(const Plan, arg0), SubqueryScan) ? U(P(const SubqueryScan, arg0)->subplan)
						   : IsA(P(const Plan, arg0), Append)	  ? U(P(const Append, arg0)->appendplans)
																  : (uint64)P(const Join, arg0)->jointype)
			: arg1 == 2 ? p2(out, U(P(const PlanState, arg0)->plan), U(P(const PlanState, arg0)->chgParam))
			: arg1 == 4 ? p2(out, U(&P(CustomScanState, arg0)->ss.ps), U(P(CustomScanState, arg0)->custom_ps))
			: arg1 == 6 ? p2(out, U(P(const FieldSelect, arg0)->arg),
							 (uint64)(int64)P(const FieldSelect, arg0)->fieldnum)
			: arg1 == 7 ? U(P(const NullIfExpr, arg0)->args)
						: U(makeTargetEntry(P(Expr, arg0), (AttrNumber)arg2,
											arg3 != 0 ? pstrdup(P(const char, arg3)) : NULL, arg4 != 0))));
	); }

SiftStatus sift_ile_cons(void *arg0, List *arg1, uint64 *out, SiftErrBuf *err) { SIFT_LEAF_TRY(out[0] = (U(lcons(arg0, arg1)))); }
SiftStatus sift_ile_pop(List *arg0, uint64 *out, SiftErrBuf *err) { SIFT_LEAF_TRY(out[0] = (U(list_delete_first(arg0)))); }
SiftStatus sift_ile_operand(uint64 arg0, uint64 arg1, uint64 arg2, uint64 arg3, Expr *arg4, uint64 *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		out[0] =
			((arg0 == 0	   ? (IncrementVarSublevelsUp(P(Node, arg1), (int)arg2, (int)arg3), 0)
			  : arg0 == 1  ? contain_vars_of_level(P(Node, arg1), 1)
			  : arg0 == 2  ? contain_var_clause(P(Node, arg1))
			  : arg0 == 3  ? contain_agg_clause(P(Node, arg1))
			  : arg0 == 4  ? contain_window_function(P(Node, arg1))
			  : arg0 == 5  ? list_member_ptr(P(const List, arg1), P(const void, arg2))
			  : arg0 == 6  ? U(list_copy_head(P(const List, arg1), (int)arg2))
			  : arg0 == 7  ? U(list_copy_tail(P(const List, arg1), (int)arg2))
			  : arg0 == 8  ? U(list_append_unique(P(List, arg1), P(void, arg2)))
			  : arg0 == 9  ? U(bms_add_members(P(Bitmapset, arg1), P(const Bitmapset, arg2)))
			  : arg0 == 10 ? U(bms_union(P(const Bitmapset, arg1), P(const Bitmapset, arg2)))
			  : arg0 == 11 ? U(bms_difference(P(const Bitmapset, arg1), P(const Bitmapset, arg2)))
			  : arg0 == 12 ? U(bms_copy(P(const Bitmapset, arg1)))
			  : arg0 == 13 ? U(get_notclausearg(P(const Expr, arg1)))
			  : arg0 == 14 ? is_notclause(P(const void, arg1))
			  : arg0 == 15 ? is_orclause(P(const void, arg1))
			  : arg0 == 16 ? U(makeNullConst((Oid)arg1, (int32)arg2, (Oid)arg3))
			  : arg0 == 17 ? U(makeBoolConst(arg1 != 0, arg2 != 0))
			  : arg0 == 18 ? U(makeAlias(P(const char, arg1), P(List, arg2)))
			  : arg0 == 19 ? U(makeFromExpr(P(List, arg1), P(Node, arg2)))
			  : arg0 == 20 ? U(makeVarFromTargetEntry((Index)arg1, P(TargetEntry, arg2)))
			  : arg0 == 21
				  ? U(make_opclause((Oid)arg1, (Oid)arg2, false, P(Expr, arg3), arg4, InvalidOid, InvalidOid))
			  : arg0 == 22 ? op_hashjoinable((Oid)arg1, (Oid)arg2)
						   : match_index_to_operand(P(Node, arg1), (int)arg2, P(IndexOptInfo, arg3))));
	); }

SiftStatus sift_ile_path_info(const Path *arg1, uint64 *out) {
	const Path *p = arg1;
	NodeTag t = nodeTag(p);
	const Path *sub = t == T_SubqueryScanPath	   ? ((const SubqueryScanPath *)p)->subpath
					  : t == T_ProjectionPath	   ? ((const ProjectionPath *)p)->subpath
					  : t == T_SortPath			   ? ((const SortPath *)p)->subpath
					  : t == T_IncrementalSortPath ? ((const IncrementalSortPath *)p)->spath.subpath
					  : t == T_GroupPath		   ? ((const GroupPath *)p)->subpath
					  : t == T_AggPath			   ? ((const AggPath *)p)->subpath
					  : t == T_UniquePath		   ? ((const UniquePath *)p)->subpath
					  : t == T_LimitPath		   ? ((const LimitPath *)p)->subpath
					  : t == T_MaterialPath		   ? ((const MaterialPath *)p)->subpath
					  : t == T_MemoizePath		   ? ((const MemoizePath *)p)->subpath
					  : t == T_BitmapHeapPath	   ? ((const BitmapHeapPath *)p)->bitmapqual
												   : NULL;
	out[0] = (p8(
		out, (uint64)(p->pathtype == T_FunctionScan) | ((uint64)(p->pathtype == T_SeqScan) << 1), U(sub),
		t == T_IndexPath ? U(((const IndexPath *)p)->indexinfo) : 0, U(p->pathkeys),
		t == T_NestPath || t == T_HashPath || t == T_MergePath ? U(((const JoinPath *)p)->outerjoinpath)
		: t == T_CustomPath									   ? U(((const CustomPath *)p)->custom_paths)
															   : 0,
		t == T_NestPath || t == T_HashPath || t == T_MergePath ? U(((const JoinPath *)p)->innerjoinpath) : 0,
		t == T_IndexPath ? U(((const IndexPath *)p)->indexclauses) : 0,
		t == T_IndexPath ? (uint64)((const IndexPath *)p)->indexscandir : 0));
	return SIFT_STATUS_OK;
}
SiftStatus sift_ile_make(uint64 arg0, uint64 arg1, uint64 arg2, uint64 arg3, uint64 arg4, uint64 arg5, uint64 arg6, uint64 arg7, uint64 arg8, uint64 *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		out[0] =
			(arg0 == 0
				 ? ((arg2 != 0 ? (P(Var, arg1)->varno = P(Var, arg1)->varnosyn = (Index)arg3) : 0),
					(arg4 != 0 ? (P(Var, arg1)->varattno = P(Var, arg1)->varattnosyn = (AttrNumber)arg5) : 0),
					(arg6 != 0 ? (P(Var, arg1)->varlevelsup = (Index)arg7) : 0),
					(P(Var, arg1)->varnullingrels = NULL), 0)
			 : arg0 == 4 ? (arg2 == 5	? ((P(RangeTblEntry, arg1)->rtekind = RTE_SUBQUERY),
										   (P(RangeTblEntry, arg1)->relid = InvalidOid),
										   (P(RangeTblEntry, arg1)->perminfoindex = 0),
										   (P(RangeTblEntry, arg1)->subquery = NULL),
										   (P(RangeTblEntry, arg1)->lateral = false), 0)
							: arg2 == 0 ? ((P(RangeTblEntry, arg1)->ctelevelsup += (Index)arg3), 0)
							: arg2 == 1 ? ((P(RangeTblEntry, arg1)->securityQuals = NIL), 0)
							: arg2 == 2 ? ((P(RangeTblEntry, arg1)->functions = P(List, arg3)), 0)
							: arg2 == 3 ? ((P(RangeTblEntry, arg1)->perminfoindex = (Index)arg3), 0)
							: arg2 == 4 ? ((P(RangeTblEntry, arg1)->inFromCl = arg3 != 0), 0)
							: arg2 == 6 ? U(P(RangeTblEntry, arg1)->joinaliasvars)
										: U(P(RangeTblEntry, arg1)->eref))
			 : arg0 == 6 ? (arg2 == 0	 ? ((P(Query, arg1)->rtable = P(List, arg3)), 0)
							: arg2 == 1	 ? ((P(Query, arg1)->rteperminfos = P(List, arg3)), 0)
							: arg2 == 2	 ? ((P(Query, arg1)->jointree = P(FromExpr, arg3)), 0)
							: arg2 == 3	 ? ((P(Query, arg1)->targetList = P(List, arg3)), 0)
							: arg2 == 4	 ? ((P(Query, arg1)->sortClause = P(List, arg3)), 0)
							: arg2 == 5	 ? ((P(Query, arg1)->distinctClause = P(List, arg3)), 0)
							: arg2 == 6	 ? ((P(Query, arg1)->groupClause = P(List, arg3)), 0)
							: arg2 == 7	 ? ((P(Query, arg1)->hasDistinctOn = arg3 != 0), 0)
							: arg2 == 8	 ? ((P(Query, arg1)->limitCount = P(Node, arg3)), 0)
							: arg2 == 9	 ? ((P(Query, arg1)->limitOffset = P(Node, arg3)), 0)
							: arg2 == 10 ? ((P(Query, arg1)->jointree->quals = P(Node, arg3)), 0)
										 : ((P(Query, arg1)->windowClause = P(List, arg3)),
											(P(Query, arg1)->hasWindowFuncs = arg4 != 0), 0))
			 : arg0 == 8 ? ile_make_expression(arg1, arg2, arg3, arg4, arg5, arg6, arg7, arg8, out)
			 : arg0 == 1
				 ? p3(out, P(const PlaceHolderVar, arg1)->phnullingrels == NULL,
					  P(const PlaceHolderVar, arg1)->phlevelsup, U(P(const PlaceHolderVar, arg1)->phexpr))
			 : arg0 == 3  ? p3(out, (uint64)P(const IndexClause, arg1)->indexcol,
							   P(const IndexClause, arg1)->lossy, U(P(const IndexClause, arg1)->indexquals))
			 : arg0 == 5  ? (uint64)(int64)(arg2 != 0 ? (P(FuncExpr, arg1)->location = -1)
													  : P(FuncExpr, arg1)->location)
			 : arg0 == 7  ? (arg2 == 0	 ? ((P(TargetEntry, arg1)->expr = P(Expr, arg3)), 0)
							 : arg2 == 1 ? ((P(TargetEntry, arg1)->resno = (AttrNumber)arg3), 0)
										 : U(P(TargetEntry, arg1)->resname))
			 : arg0 == 9  ? p6(out, (uint64)P(const SpecialJoinInfo, arg1)->jointype,
							   U(P(const SpecialJoinInfo, arg1)->syn_righthand),
							   U(P(const SpecialJoinInfo, arg1)->min_righthand),
							   U(P(const SpecialJoinInfo, arg1)->min_lefthand),
							   P(const SpecialJoinInfo, arg1)->ojrelid,
							   bms_is_empty(P(const SpecialJoinInfo, arg1)->commute_above_l) &&
								   bms_is_empty(P(const SpecialJoinInfo, arg1)->commute_above_r) &&
								   bms_is_empty(P(const SpecialJoinInfo, arg1)->commute_below_l) &&
								   bms_is_empty(P(const SpecialJoinInfo, arg1)->commute_below_r))
			 : arg0 == 10 ? p4(out, P(const EquivalenceClass, arg1)->ec_broken,
							   U(P(const EquivalenceClass, arg1)->ec_opfamilies),
							   sift_agg_ec_equates(P(const EquivalenceClass, arg1)),
							   U(P(const EquivalenceClass, arg1)->ec_members))
			 : arg0 == 11 ? p6(out, U(P(const PlannerInfo, arg1)->outer_join_rels),
							   U(P(const PlannerInfo, arg1)->placeholder_list),
							   U(P(const PlannerInfo, arg1)->processed_tlist),
							   U(P(const PlannerInfo, arg1)->join_info_list),
							   U(P(const PlannerInfo, arg1)->upper_targets[UPPERREL_FINAL]),
							   U(P(const PlannerInfo, arg1)->simple_rel_array != NULL &&
										 P(const PlannerInfo, arg1)->simple_rel_array_size > 1
									 ? P(const PlannerInfo, arg1)->simple_rel_array[1]
									 : NULL))
			 : arg0 == 12 ? p3(out, U(P(const IndexOptInfo, arg1)->sortopfamily),
							   U(P(const IndexOptInfo, arg1)->reverse_sort),
							   U(P(const IndexOptInfo, arg1)->nulls_first))
			 : arg0 == 13 ? p4(out, U(P(const RestrictInfo, arg1)->clause),
							   U(P(const RestrictInfo, arg1)->required_relids),
							   P(const RestrictInfo, arg1)->pseudoconstant,
							   (uint64)P(const RestrictInfo, arg1)->has_clone |
								   ((uint64)P(const RestrictInfo, arg1)->is_clone << 1) |
								   ((uint64)P(const RestrictInfo, arg1)->is_pushed_down << 2))
						  : p2(out, (uint64)P(const BooleanTest, arg1)->booltesttype,
							   U(P(const BooleanTest, arg1)->arg)));
	); }

SiftStatus sift_ile_superset(uint64 arg0, const Bitmapset *arg1, void *arg2, uint64 *out, SiftErrBuf *err) { SIFT_LEAF_TRY(out[0] = (U(((SiftAggLatSupersetFn)(uintptr_t)arg0)(arg1, arg2)))); }
SiftStatus sift_ile_attname(TupleDescData *arg0, uint64 arg1, uint64 *out) {
	out[0] = (U(NameStr(TupleDescAttr(arg0, (int)arg1 - 1)->attname)));
	return SIFT_STATUS_OK;
}
SiftStatus sift_ile_cost(Path *arg0, uint64 arg1, uint64 arg2, uint64 arg3, uint64 *out) {
	out[0] =
		(((arg0->rows = U64F(arg1)), (arg0->startup_cost = U64F(arg2)), (arg0->total_cost = U64F(arg3)), 0));
	return SIFT_STATUS_OK;
}
SiftStatus sift_ile_having(const GroupPathExtraData *arg0, uint64 *out) {
	out[0] = (U(arg0->havingQual));
	return SIFT_STATUS_OK;
}

/* check-memory: allow-allocs planner/explain/sort allocations follow statement metadata */

#define ROW_TRY(context)                                                                                     \
	SiftStatus status = SIFT_STATUS_OK;                                                                      \
	MemoryContext old = CurrentMemoryContext;                                                                \
	MemoryContext target = (context) ? (context) : old;                                                      \
	const uint32 interrupts = InterruptHoldoffCount, cancels = QueryCancelHoldoffCount;                      \
	*failure = NULL;                                                                                         \
	SIFT_PG_TRY_QUIET();                                                                                     \
	{                                                                                                        \
		MemoryContextSwitchTo(target);
#define ROW_END()                                                                                            \
	MemoryContextSwitchTo(old);                                                                              \
	}                                                                                                        \
	SIFT_PG_CATCH_QUIET();                                                                                   \
	{                                                                                                        \
		if (ERRCODE_TO_CATEGORY(geterrcode()) == ERRCODE_DATA_EXCEPTION)                                     \
		{                                                                                                    \
			InterruptHoldoffCount = interrupts;                                                              \
			QueryCancelHoldoffCount = cancels;                                                               \
			MemoryContextSwitchTo(target);                                                                   \
			*failure = CopyErrorData();                                                                      \
			MemoryContextSwitchTo(old);                                                                      \
			FlushErrorState();                                                                               \
		}                                                                                                    \
		else                                                                                                 \
		{                                                                                                    \
			MemoryContextSwitchTo(old);                                                                      \
			status = sift_pg_capture_error(err);                                                             \
		}                                                                                                    \
	}                                                                                                        \
	SIFT_PG_END_TRY_QUIET();                                                                                 \
	return status

extern SiftStatus sift_row_arithmetic(MemoryContext ctx, uint32 code, Datum x, Datum y, Datum *result, ErrorData **failure, SiftErrBuf *err);
SiftStatus sift_row_arithmetic(MemoryContext ctx, uint32 code, Datum x, Datum y, Datum *result, ErrorData **failure, SiftErrBuf *err) {
	ROW_TRY(ctx)
	{
		switch (code) {
		case VOP_ADD:
			*result = DirectFunctionCall2(numeric_add, x, y);
			break;
		case VOP_SUB:
			*result = DirectFunctionCall2(numeric_sub, x, y);
			break;
		case VOP_MUL:
			*result = DirectFunctionCall2(numeric_mul, x, y);
			break;
		case VOP_NEG:
			*result = DirectFunctionCall1(numeric_uminus, x);
			break;
		default:
			*result = DirectFunctionCall1(numeric_abs, x);
			break;
		}
	}
	ROW_END();
}
SiftStatus sift_row_int4(MemoryContext ctx, int32 value, Datum *result, ErrorData **failure, SiftErrBuf *err) {
	ROW_TRY(ctx)
	{
		*result = DirectFunctionCall1(int4_numeric, Int32GetDatum(value));
	}
	ROW_END();
}
SiftStatus sift_row_int8(MemoryContext ctx, int64 value, Datum *result, ErrorData **failure, SiftErrBuf *err) {
	ROW_TRY(ctx)
	{
		*result = DirectFunctionCall1(int8_numeric, Int64GetDatum(value));
	}
	ROW_END();
}
SiftStatus sift_row_parse(MemoryContext ctx, const char *str, Datum *result, ErrorData **failure, SiftErrBuf *err) {
	ROW_TRY(ctx)
	{
		*result = DirectFunctionCall3(numeric_in, CStringGetDatum(str), ObjectIdGetDatum(InvalidOid),
									  Int32GetDatum(-1));
	}
	ROW_END();
}
SiftStatus sift_row_numeric(const char *str, Datum *result, SiftErrBuf *err) { SIFT_LEAF_TRY(
		*result = DirectFunctionCall3(numeric_in, CStringGetDatum(str), ObjectIdGetDatum(InvalidOid),
									  Int32GetDatum(-1));
	); }

SiftStatus sift_row_numeric_cmp(Datum x, Datum y, int *result, ErrorData **failure, SiftErrBuf *err) {
	ROW_TRY(NULL)
	{
		*result = DatumGetInt32(DirectFunctionCall2(numeric_cmp, x, y));
	}
	ROW_END();
}
SiftStatus sift_row_string_cmp(const char *x, int nx, const char *y, int ny, Oid coll, int *result, ErrorData **failure, SiftErrBuf *err) {
	ROW_TRY(NULL)
	{
		*result = varstr_cmp(x, nx, y, ny, coll);
	}
	ROW_END();
}
SiftStatus sift_row_like(MemoryContext ctx, const char *data, uint32 length, text *pattern, Oid coll, bool icase, bool *hit, ErrorData **failure, SiftErrBuf *err) {
	ROW_TRY(ctx)
	{
		char sb[128];
		const uint32 sl = (uint32)length;
		text *t = sl <= 126 ? (SET_VARSIZE_SHORT(sb, sl + VARHDRSZ_SHORT),
							   memcpy(sb + VARHDRSZ_SHORT, data, sl), (text *)sb)
							: cstring_to_text_with_len((const char *)data, (int)sl);
		*hit = DatumGetBool(DirectFunctionCall2Coll(icase ? texticlike : textlike, (Oid)coll,
													PointerGetDatum(t), PointerGetDatum(pattern)));
		if (t != (text *)sb)
			pfree(t);
	}
	ROW_END();
}

SiftStatus
sift_row_regex(MemoryContext ctx, const char *data, uint32 length, text *pattern, Oid coll, int flags,
			   regex_t **cached, bool *hit, ErrorData **failure, SiftErrBuf *err)
{
	ROW_TRY(ctx)
	{
		const uint32 sl = (uint32)length;
		pg_wchar ws[512], *wb = sl < 512 ? ws : palloc((size_t)(sl + 1) * sizeof(pg_wchar));
		int wl = pg_mb2wchar_with_len((const char *)data, wb, (int)sl), rc;
		regex_t *re =
			*cached ? (regex_t *)*cached : RE_compile_and_cache((text *)pattern, (int)flags, (Oid)coll);
		*cached = re;
		rc = pg_regexec(re, wb, (size_t)wl, 0, NULL, 0, NULL, 0);
		if (wb != ws)
			pfree(wb);
		if (rc != REG_OKAY && rc != REG_NOMATCH) {
			char eb[100];
			pg_regerror(rc, re, eb, sizeof(eb));
			ereport(ERROR, (errcode(ERRCODE_INVALID_REGULAR_EXPRESSION),
							errmsg("regular expression failed: %s", eb)));
		}
		*hit = rc == REG_OKAY;
	}
	ROW_END();
}
SiftStatus sift_row_json(MemoryContext ctx, Datum doc, const char *key, uint32 length, const char **data, uint32 *size, bool *isnull, ErrorData **failure, SiftErrBuf *err) {
	ROW_TRY(ctx)
	{
		const uint32 kl = (uint32)length;
		char kb[128];
		Datum kd = kl <= 126 ? (SET_VARSIZE_SHORT(kb, kl + VARHDRSZ_SHORT),
								memcpy(kb + VARHDRSZ_SHORT, key, kl), PointerGetDatum(kb))
							 : PointerGetDatum(cstring_to_text_with_len((const char *)key, (int)kl));
		FmgrInfo fl;
		Datum res;
		LOCAL_FCINFO(fc, 2);
		fmgr_info(F_JSONB_OBJECT_FIELD_TEXT, &fl);
		InitFunctionCallInfoData(*fc, &fl, 2, InvalidOid, NULL, NULL);
		fc->args[0] = (NullableDatum){.value = (Datum)doc, .isnull = false};
		fc->args[1] = (NullableDatum){.value = kd, .isnull = false};
		res = jsonb_object_field_text(fc);
		if (kl > 126)
			pfree(DatumGetPointer(kd));
		*isnull = fc->isnull;
		if (!fc->isnull) {
			text *t = DatumGetTextPP(res);
			*data = VARDATA_ANY(t);
			*size = VARSIZE_ANY_EXHDR(t);
		}
	}
	ROW_END();
}
SiftStatus sift_row_case(MemoryContext ctx, const char *data, uint32 length, Oid coll, bool upper, const char **result, uint32 *size, ErrorData **failure, SiftErrBuf *err) {
	ROW_TRY(ctx)
	{
		char *cv = upper ? str_toupper((const char *)data, (size_t)length, (Oid)coll)
						 : str_tolower((const char *)data, (size_t)length, (Oid)coll);
		*result = cv;
		*size = (uint32)strlen(cv);
	}
	ROW_END();
}
