/*
 * host_pg/agg_exec_pg_tgv_two_plan.c - thin PG C-API leaf primitives & CustomScan
 * tables for Wave-32 Slice 4 Two-Level Aggregate.
 */
/* check-memory: allow-allocs planner/explain/sort allocations follow statement metadata */
#include "postgres.h"
#include "access/detoast.h"
#include "access/nbtree.h"
#include "catalog/pg_namespace_d.h"
#include "catalog/pg_proc.h"
#include "catalog/pg_type_d.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/cost.h"
#include "optimizer/optimizer.h"
#include "optimizer/pathnode.h"
#include "optimizer/paths.h"
#include "optimizer/planmain.h"
#include "optimizer/tlist.h"
#include "parser/parsetree.h"
#include "rewrite/rewriteManip.h"
#include "utils/lsyscache.h"
#include "utils/typcache.h"

#include "agg/agg.h"
#include "agg/budget.h"
#include "agg/cost/card.h"
#include "agg/cost/cost.h"
#include "agg/cost/model.h"
#include "agg/cscan.h"
#include "agg/datum.h"
#include "agg/exec/int.h"
#include "agg/gen/gen.h"
#include "agg/ht/generic.h"
#include "agg/join/join.h"
#include "agg/plan/ast.h"
#include "agg/plan/int.h"
#include "agg/plan/join.h"
#include "agg/plan_id.h"
#include "agg/safety.h"
#include "agg/scope/route.h"
#include "agg/two/plan_int.h"
#include "agg/two/two.h"
#include "agg/unnest/cells_two.h"
#include "agg/unnest/jsonb.h"
#include "core/compat.h"
#include "core/granule_rows.h"
#include "core/memtrack.h"
#include "host_pg/ffi_pg.h"

typedef struct TgvIo
{
	void	   *p[6];
	int64		i[6];
	uint64		u[6];
	double		f[2];
	bool		b[6];
} TgvIo;

typedef struct CTwoDisjointCell
{
	int64		int_val;
	const uint8 *text_ptr;
	uint32		text_len, typid;
	uint8		kind;
	bool		bool_val;
	uint8		_pad[6];
} CTwoDisjointCell;

typedef struct TgvDimVarCtx
{
	int			ndims, *offs, outer_dim;
	Relids	   *rels;
	List	  **tlists;
	bool		earlier_inner;
} TgvDimVarCtx;


extern void sift_tgv_two_plan_dispatch(uint32 op, int s, TgvIo *io);

static bool
two_has_phv_w(Node *n, void *cx)
{
	return n != NULL && (IsA(n, PlaceHolderVar) || expression_tree_walker(n, two_has_phv_w, cx));
}

static Node *
two_strip_nulling_m(Node *n, void *cx)
{
	if (!n)
		return NULL;
	if (IsA(n, RelabelType))
		return two_strip_nulling_m((Node *) ((RelabelType *) n)->arg, cx);
	if (IsA(n, Var))
	{
		Var		   *v = copyObject((Var *) n);

		v->varnullingrels = NULL;
		return (Node *) v;
	}
	if (IsA(n, PlaceHolderVar))
	{
		PlaceHolderVar *p = copyObject((PlaceHolderVar *) n);

		p->phnullingrels = NULL;
		p->phexpr = (Expr *) two_strip_nulling_m((Node *) p->phexpr, cx);
		return (Node *) p;
	}
	return expression_tree_mutator(n, two_strip_nulling_m, cx);
}

static bool
two_expr_all_side0_c(const TwoPlan *t, Node *e)
{
	foreach_node(Var, v, pull_var_clause(e, PVC_RECURSE_AGGREGATES | PVC_RECURSE_WINDOWFUNCS | PVC_RECURSE_PLACEHOLDERS))
		if (v->varlevelsup != 0 || v->varattno <= 0 || v->varno != t->srti)
			return false;
	return true;
}

static Node *
two_phvs_m(Node *n, TwoPlan *t)
{
	const PlaceHolderVar *p = (const PlaceHolderVar *) n;

	if (!n)
		return NULL;
	if (IsA(n, PlaceHolderVar) && (!bms_overlap(p->phnullingrels, t->root->outer_join_rels) ||
								   (agg_node_null_on_null((Node *) p->phexpr) && two_expr_all_side0_c(t, (Node *) p->phexpr))))
		return two_phvs_m((Node *) p->phexpr, t);
	return expression_tree_mutator(n, two_phvs_m, t);
}

static Node *
tgv_dim_vars_m(Node *n, TgvDimVarCtx *ctx)
{
	const Var  *vn;

	if (!n)
		return NULL;
	if (IsA(n, Var) && (vn = (const Var *) n)->varlevelsup == 0 && vn->varattno > 0)
	{
		for (int d = 0; d < ctx->ndims; d++)
		{
			if (!bms_is_member(vn->varno, ctx->rels[d]))
				continue;
			foreach_node(TargetEntry, te, ctx->tlists[d])
			{
				const Node *e = (const Node *) te->expr;

				while (IsA(e, PlaceHolderVar))
					e = (const Node *) ((const PlaceHolderVar *) e)->phexpr;
				if (IsA(e, Var) && ((const Var *) e)->varno == vn->varno && ((const Var *) e)->varattno == vn->varattno)
				{
					uint32		nv = ctx->outer_dim < 0 || d == ctx->outer_dim ? OUTER_VAR : (ctx->earlier_inner && d < ctx->outer_dim ? INNER_VAR : 0);

					if (nv)
					{
						Var		   *v = copyObject((Var *) vn);

						v->varno = nv;
						v->varattno = (int16) ((d == ctx->outer_dim ? 0 : ctx->offs[d]) + te->resno);
						v->varnullingrels = NULL;
						return (Node *) v;
					}
				}
			}
		}
	}
	return expression_tree_mutator(n, tgv_dim_vars_m, ctx);
}

static const Var *
tgv_row_col(Node *e)
{
	while (IsA(e, RelabelType) || (IsA(e, PlaceHolderVar) && bms_is_empty(((PlaceHolderVar *) e)->phnullingrels)))
		e = IsA(e, RelabelType) ? (Node *) ((RelabelType *) e)->arg : (Node *) ((PlaceHolderVar *) e)->phexpr;
	return IsA(e, Var) && ((const Var *) e)->varlevelsup == 0 && ((const Var *) e)->varattno > 0 && bms_is_empty(((const Var *) e)->varnullingrels) ? (const Var *) e : NULL;
}

static bool
tgv_var_notnull(const RelOptInfo *rel, const Var *v)
{
	NullTest   *nn;

	if (bms_is_member(v->varattno, rel->notnullattnums))
		return true;
	nn = makeNode(NullTest);
	nn->arg = (Expr *) unconstify(Var *, v);
	nn->nulltesttype = IS_NOT_NULL;
	return predicate_implied_by(list_make1(nn), rel->baserestrictinfo, false);
}

static List *
tgv_qlist(Node *q)
{
	return !q ? NIL : IsA(q, List) ? list_copy((List *) q) : list_copy(make_ands_implicit((Expr *) q));
}

static void
tgv_collect_uncond(const Node *jt, List **out)
{
	if (!jt || IsA(jt, RangeTblRef))
		return;
	if (IsA(jt, FromExpr))
	{
		*out = list_concat(*out, tgv_qlist(((const FromExpr *) jt)->quals));
		foreach_ptr(Node, it, ((const FromExpr *) jt)->fromlist)
			tgv_collect_uncond(it, out);
	}
	else if (IsA(jt, JoinExpr))
	{
		const JoinExpr *je = (const JoinExpr *) jt;

		if (je->jointype == JOIN_INNER)
		{
			*out = list_concat(*out, tgv_qlist(je->quals));
			tgv_collect_uncond(je->larg, out);
			tgv_collect_uncond(je->rarg, out);
		}
		else if (je->jointype == JOIN_LEFT)
			tgv_collect_uncond(je->larg, out);
	}
}

static bool
tgv_qual_nn(const Node *q, const Node *norm)
{
	while (q && IsA(q, RelabelType))
		q = (const Node *) ((const RelabelType *) q)->arg;
	if (!q)
		return false;
	if (IsA(q, NullTest))
		return !((const NullTest *) q)->argisrow && ((const NullTest *) q)->nulltesttype == IS_NOT_NULL && equal(two_strip_nulling_m((Node *) ((const NullTest *) q)->arg, NULL), norm);
	if (is_notclause((Node *) q))
	{
		const Node *in = (const Node *) get_notclausearg((Expr *) q);

		while (in && IsA(in, RelabelType))
			in = (const Node *) ((const RelabelType *) in)->arg;
		return in && IsA(in, NullTest) && !((const NullTest *) in)->argisrow && ((const NullTest *) in)->nulltesttype == IS_NULL && equal(two_strip_nulling_m((Node *) ((const NullTest *) in)->arg, NULL), norm);
	}
	if (IsA(q, OpExpr) && op_strict(((const OpExpr *) q)->opno))
		foreach_ptr(Node, arg, ((const OpExpr *) q)->args)
			if (equal(two_strip_nulling_m(arg, NULL), norm))
				return true;
	if (IsA(q, ScalarArrayOpExpr))
	{
		const ScalarArrayOpExpr *sa = (const ScalarArrayOpExpr *) q;

		return sa->useOr && list_length(sa->args) == 2 && op_strict(sa->opno) && equal(two_strip_nulling_m(linitial(sa->args), NULL), norm);
	}
	return false;
}

static bool
tgv_expr_nn(PlannerInfo *sub, Node *e)
{
	const Node *s = e;
	List	   *quals = NIL;
	Node	   *norm;

	if (!e || contain_volatile_functions(e) || contain_subplans(e))
		return false;
	while (s && IsA(s, RelabelType))
		s = (const Node *) ((const RelabelType *) s)->arg;
	if (!s)
		return false;
	if (IsA(s, Const))
		return !((const Const *) s)->constisnull;
	if (IsA(s, Var))
	{
		const Var  *v = (const Var *) s;

		if (v->varlevelsup == 0 && v->varattno > 0 && bms_is_empty(v->varnullingrels) && v->varno >= 1 && v->varno < sub->simple_rel_array_size)
		{
			const RelOptInfo *r = sub->simple_rel_array[v->varno];

			if (r && r->reloptkind == RELOPT_BASEREL && tgv_var_notnull(r, v))
				return true;
		}
	}
	tgv_collect_uncond((const Node *) sub->parse->jointree, &quals);
	quals = list_concat(quals, tgv_qlist(sub->parse->havingQual));
	if (!quals)
		return false;
	norm = two_strip_nulling_m(eval_const_expressions(sub, e), NULL);
	foreach_ptr(Node, q, quals)
		foreach_ptr(Node, cj, tgv_qlist(eval_const_expressions(sub, q)))
			if (tgv_qual_nn(cj, norm))
				return true;
	return false;
}

void
sift_tgv_two_plan_dispatch(uint32 op, int s, TgvIo *io)
{
	switch ((op << 6) | (uint32) s)
	{
		case (1 << 6) | 5:
			io->p[0] = lappend_int((List *) io->p[0], (int) io->i[1]);
			return;
		case (1 << 6) | 6:
			io->p[0] = lappend_oid((List *) io->p[0], (Oid) io->u[0]);
			return;
		case (1 << 6) | 10:
			io->b[0] = list_member((const List *) io->p[0], io->p[1]);
			return;
		case (2 << 6) | 2:
			io->p[0] = bms_del_member((Bitmapset *) io->p[0], (int) io->i[1]);
			return;
		case (3 << 6) | 1:
			io->p[1] = copyObject((Node *) io->p[0]);
			return;
		case (3 << 6) | 2:
			SIFT_OUT3(io->u, exprType((Node *) io->p[0]), getBaseType(exprType((Node *) io->p[0])), exprCollation((Node *) io->p[0]));
			io->i[1] = exprTypmod((Node *) io->p[0]);
			return;
		case (3 << 6) | 4:
			io->p[1] = two_strip_nulling_m((Node *) io->p[0], NULL);
			return;
		case (3 << 6) | 5:
			io->p[1] = pull_var_clause((Node *) io->p[0], PVC_RECURSE_AGGREGATES | PVC_RECURSE_WINDOWFUNCS | PVC_RECURSE_PLACEHOLDERS);
			return;
		case (3 << 6) | 6:
			io->b[0] = io->p[0] && IsA(io->p[0], Var);
			if (io->b[0])
			{
				const Var  *v = (const Var *) io->p[0];
				SIFT_OUT2(io->i + 1, v->varlevelsup, v->varattno);
				io->u[0] = v->varno;
				io->p[1] = v->varnullingrels;
			}
			return;
		case (3 << 6) | 7:
			SIFT_OUT2(io->b, two_has_phv_w((Node *) io->p[0], NULL), !contain_agg_clause((Node *) io->p[0]) && !contain_subplans((Node *) io->p[0]) && !agg_node_has_exec_param((Node *) io->p[0]) && !contain_volatile_functions((Node *) io->p[0]) && !contain_window_function((Node *) io->p[0]));
			return;
		case (3 << 6) | 8:
			io->b[0] = pull_var_clause((Node *) io->p[0], PVC_RECURSE_PLACEHOLDERS) != NIL;
			return;
		case (3 << 6) | 9:
			io->b[0] = !two_has_phv_w((Node *) io->p[0], NULL) && agg_node_alone((Node *) io->p[0]) && !contain_agg_clause((Node *) io->p[0]) && !contain_window_function((Node *) io->p[0]);
			return;
		case (3 << 6) | 10:
			io->b[0] = IsA(io->p[0], Const) && !((const Const *) io->p[0])->constisnull;
			return;
		case (3 << 6) | 11:
			io->p[1] = pull_var_clause((Node *) io->p[0], PVC_INCLUDE_AGGREGATES | PVC_RECURSE_PLACEHOLDERS);
			return;
		case (3 << 6) | 12:
			io->i[1] = IsA(io->p[0], Aggref) ? 1 : IsA(io->p[0], GroupingFunc) ? 2 : 0;
			return;
		case (3 << 6) | 13:
			io->p[1] = ((const TargetEntry *) io->p[0])->expr;
			return;
		case (3 << 6) | 14:
			{
				Node	   *e = (Node *) io->p[1];
				bool		ok = !sift_agg_key_bin((const SiftAggSpec *) io->p[0], (int) io->i[1]) && e;
				if (ok)
				{
					List	   *vars = pull_var_clause(e, PVC_RECURSE_AGGREGATES | PVC_RECURSE_WINDOWFUNCS | PVC_RECURSE_PLACEHOLDERS);
					ok = vars != NIL;
					foreach_node(Var, v, vars)
						if (v->varno != OUTER_VAR || v->varlevelsup != 0 || v->varattno < 1)
							ok = false;
					list_free(vars);
					ok = ok && !contain_agg_clause(e) && !contain_window_function(e) && agg_node_quiet(e);
				}
				io->b[0] = ok;
			}
			return;
		case (4 << 6) | 0:
			io->u[0] = get_commutator((Oid) io->u[0]);
			return;
		case (4 << 6) | 1:
			{
				Oid			fn = get_opcode((Oid) io->u[0]), l, r;
				io->b[0] = OidIsValid(fn) && func_parallel(fn) == PROPARALLEL_SAFE && get_op_hash_functions((Oid) io->u[0], &l, &r) && func_parallel(l) == PROPARALLEL_SAFE && func_parallel(r) == PROPARALLEL_SAFE;
			}
			return;
		case (4 << 6) | 2:
			{
				Oid			fn = get_opcode((Oid) io->u[0]), opf, opc, cmp, sup;
				SiftCmpStrategy ct;
				io->b[0] = OidIsValid(fn) && func_parallel(fn) == PROPARALLEL_SAFE && get_ordering_op_properties((Oid) io->u[0], &opf, &opc, &ct) &&
					OidIsValid(cmp = get_opfamily_proc(opf, opc, opc, BTORDER_PROC)) && func_parallel(cmp) == PROPARALLEL_SAFE &&
					(!OidIsValid(sup = get_opfamily_proc(opf, opc, opc, BTSORTSUPPORT_PROC)) || func_parallel(sup) == PROPARALLEL_SAFE);
			}
			return;
		case (4 << 6) | 3:
			{
				Oid			rhs_eq = InvalidOid;
				io->b[0] = get_compatible_hash_operators((Oid) io->u[0], NULL, &rhs_eq) && rhs_eq == lookup_type_cache((Oid) io->u[1], TYPECACHE_EQ_OPR)->eq_opr;
			}
			return;
		case (4 << 6) | 4:
			io->b[0] = get_collation_isdeterministic((Oid) io->u[0]);
			return;
		case (4 << 6) | 5:
			io->b[0] = sift_text_bytes_equal((Oid) io->u[0]);
			return;
		case (4 << 6) | 6:
			io->b[0] = sift_agg_type_native((Oid) io->u[0]);
			return;
		case (5 << 6) | 0:
			{
				Node	   *c = (Node *) ((const RestrictInfo *) io->p[0])->clause;
				bool		ns = is_notclause(c) && IsA(get_notclausearg((Expr *) c), DistinctExpr);
				const OpExpr *oe = ns ? (const OpExpr *) get_notclausearg((Expr *) c) : IsA(c, OpExpr) ? (const OpExpr *) c : NULL;
				io->b[0] = oe && list_length(oe->args) == 2 && agg_node_alone(c) && op_hashjoinable(oe->opno, exprType(linitial(oe->args)));
				if (io->b[0])
				{
					io->b[1] = ns;
					SIFT_OUT2(io->u, oe->opno, oe->inputcollid);
					SIFT_OUT2(io->p + 1, linitial(oe->args), lsecond(oe->args));
				}
			}
			return;
		case (5 << 6) | 1:
			{
				const Path *p = (const Path *) io->p[0];
				const RelOptInfo *trel = (const RelOptInfo *) io->p[1];
				while (IsA(p, ProjectionPath))
					p = ((const ProjectionPath *) p)->subpath;
				if (p->parent == trel)
					io->i[1] = 1;
				else if (IsA(p, CustomPath) || IsA(p, NestPath) || IsA(p, MergePath) || IsA(p, HashPath))
				{
					JoinType	jt = JOIN_INNER;
					List	   *rl = NIL;
					const Path *o = NULL, *in = NULL;
					if (IsA(p, CustomPath))
					{
						if (!sift_agg_join_path_info((const CustomPath *) p, &jt, &rl))
							return;
						o = linitial(((const CustomPath *) p)->custom_paths);
						in = lsecond(((const CustomPath *) p)->custom_paths);
					}
					else
					{
						jt = ((const JoinPath *) p)->jointype;
						rl = ((const JoinPath *) p)->joinrestrictinfo;
						o = ((const JoinPath *) p)->outerjoinpath;
						in = ((const JoinPath *) p)->innerjoinpath;
					}
					io->i[1] = 2;
					SIFT_OUT3(io->p + 2, unconstify(Path *, o), unconstify(Path *, in), rl);
					SIFT_OUT2(io->b, bms_is_subset(trel->relids, o->parent->relids), bms_is_subset(trel->relids, in->parent->relids));
					io->u[0] = jt == JOIN_INNER ? 0 : jt == JOIN_LEFT ? 1 : jt == JOIN_RIGHT ? 2 : jt == JOIN_SEMI ? 3 :
#if PG_VERSION_NUM >= 180000
						jt == JOIN_RIGHT_SEMI ? 4 :
#endif
						jt == JOIN_ANTI ? 5 : jt == JOIN_RIGHT_ANTI ? 6 : 7;
				}
			}
			return;
		case (5 << 6) | 2:
			{
				const Path *dp = (const Path *) io->p[0], *ap = (const Path *) io->p[1];
				io->p[3] = dp->parent;
				while (dp && (IsA(dp, ProjectionPath) || IsA(dp, MaterialPath) || IsA(dp, SortPath)))
					dp = IsA(dp, ProjectionPath) ? ((const ProjectionPath *) dp)->subpath : IsA(dp, MaterialPath) ? ((const MaterialPath *) dp)->subpath : ((const SortPath *) dp)->subpath;
				while (IsA(ap, ProjectionPath))
					ap = ((const ProjectionPath *) ap)->subpath;
				SIFT_OUT2(io->b, dp && IsA(dp, UniquePath), ap->parent == (const RelOptInfo *) io->p[2]);
			}
			return;
		case (5 << 6) | 3:
			io->b[0] = ((const RestrictInfo *) io->p[0])->is_pushed_down;
			io->p[1] = ((const RestrictInfo *) io->p[0])->clause;
			return;
		case (5 << 6) | 4:
			{
				RelOptInfo *dr = (RelOptInfo *) io->p[1];
				Path	   *dp = dr->cheapest_total_path;
				SIFT_OUT2(io->p + 2, sift_agg_plan_base_relids((PlannerInfo *) io->p[0], dr), dp);
				io->b[0] = dp && !dp->param_info && !dr->lateral_relids;
				if (io->b[0])
				{
					io->f[0] = dp->rows;
					SIFT_OUT2(io->i + 1, dp->pathtarget->width, list_length(dp->pathtarget->exprs));
				}
			}
			return;
		case (5 << 6) | 5:
			io->f[0] = (double) sift_hash_budget();
			return;
		case (5 << 6) | 6:
			{
				PlannerInfo *r = (PlannerInfo *) io->p[0];
				RelOptInfo *in = (RelOptInfo *) io->p[1];
				io->i[1] = in->reloptkind == RELOPT_BASEREL ? 1 : in->reloptkind == RELOPT_JOINREL ? 2 : 0;
				if (io->i[1] == 1)
					io->b[0] = planner_rt_fetch(in->relid, r)->rtekind == RTE_SUBQUERY && !in->lateral_relids && !IS_DUMMY_REL(in);
				else if (io->i[1] == 2)
					io->p[2] = sift_agg_plan_base_relids(r, in);
			}
			return;
		case (5 << 6) | 7:
			{
				PlannerInfo *r = (PlannerInfo *) io->p[0];
				RelOptInfo *rel = find_base_rel(r, (int) io->i[1]);
				const RangeTblEntry *rte = planner_rt_fetch((int) io->i[1], r);
				io->p[1] = rel;
				io->b[0] = rel->reloptkind == RELOPT_BASEREL && rte->rtekind == RTE_SUBQUERY && !rel->lateral_relids && !IS_DUMMY_REL(rel) && (rte->inh || rte->subquery->hasAggs || rte->subquery->groupClause != NIL);
			}
			return;
		case (5 << 6) | 8:
			io->u[0] = ((const RelOptInfo *) io->p[0])->relid;
			io->b[0] = ((const RelOptInfo *) io->p[1])->reloptkind == RELOPT_BASEREL;
			io->p[2] = ((const RelOptInfo *) io->p[1])->pathlist;
			return;
		case (5 << 6) | 9:
			io->f[0] = ((const Path *) io->p[0])->total_cost;
			return;
		case (5 << 6) | 10:
			io->p[1] = ((const Plan *) io->p[0])->targetlist;
			return;
		case (5 << 6) | 11:
			{
				TgvDimVarCtx ctx = {(int) io->i[1], (int *) io->p[3], (int) io->i[2], (Relids *) io->p[1], (List **) io->p[2], io->b[0]};
				io->p[4] = tgv_dim_vars_m((Node *) io->p[0], &ctx);
			}
			return;
		case (5 << 6) | 12:
			{
				PlannerInfo *r = (PlannerInfo *) io->p[0];
				io->b[0] = r->glob->parallelModeOK && is_parallel_safe(r, (Node *) io->p[1]) && is_parallel_safe(r, (Node *) io->p[2]) && is_parallel_safe(r, (Node *) ((RelOptInfo *) io->p[3])->reltarget->exprs) && is_parallel_safe(r, (Node *) io->p[4]);
			}
			return;
		case (5 << 6) | 13:
			io->b[0] = is_parallel_safe((PlannerInfo *) io->p[0], (Node *) list_make3(io->p[1], io->p[2], io->p[3]));
			return;
		case (5 << 6) | 14:
			{
				PlannerInfo *sub = (PlannerInfo *) io->p[0];
				const Query *q = sub->parse;
				List	   *grps = NIL, *best = NIL;
				foreach_node(SortGroupClause, sgc, q->groupClause)
					grps = lappend(grps, get_sortgroupclause_expr(sgc, q->targetList));
				for (int i = 1; i < sub->simple_rel_array_size; i++)
				{
					const RelOptInfo *rel = sub->simple_rel_array[i];
					if (!rel || rel->reloptkind != RELOPT_BASEREL)
						continue;
					foreach_node(IndexOptInfo, ix, rel->indexlist)
					{
						List	   *id = NIL;
						const bool	nnd = sift_index_nulls_not_distinct(ix);
						if (!ix->unique || !ix->immediate || ix->hypothetical || (ix->indpred && !ix->predOK))
							continue;
						for (int k = 0; k < ix->nkeycolumns; k++)
						{
							const AttrNumber att = ix->indexkeys[k];
							Node	   *key = NULL;
							if (att <= 0)
							{
								id = NIL;
								break;
							}
							foreach_ptr(Node, e, grps)
							{
								const Var  *v = tgv_row_col(e);
								if (v && v->varno == rel->relid && v->varattno == att && v->varcollid == ix->indexcollations[k])
								{
									key = e;
									break;
								}
							}
							if (!key || (!nnd && !tgv_var_notnull(rel, tgv_row_col(key))))
							{
								id = NIL;
								break;
							}
							id = lappend(id, key);
						}
						if (id && (!best || list_length(id) < list_length(best)))
							best = id;
					}
				}
				io->p[1] = best;
			}
			return;
		case (5 << 6) | 15:
			{
				PlannerInfo *sub = (PlannerInfo *) io->p[0];
				const Var  *v = tgv_row_col((Node *) io->p[1]);
				const RelOptInfo *rel = (v && v->varno >= 1 && v->varno < sub->simple_rel_array_size) ? sub->simple_rel_array[v->varno] : NULL;
				io->b[0] = rel && rel->reloptkind == RELOPT_BASEREL && tgv_var_notnull(rel, v);
			}
			return;
		case (5 << 6) | 16:
			{
				const Node *sn = (const Node *) io->p[1];
				CTwoDisjointCell *cell = (CTwoDisjointCell *) io->p[2];
				*cell = (CTwoDisjointCell) {0};
				while (sn && IsA(sn, RelabelType))
					sn = (const Node *) ((const RelabelType *) sn)->arg;
				if (sn && IsA(sn, Const))
				{
					const Const *c = (const Const *) sn;
					cell->typid = c->consttype;
					if (c->constisnull)
						cell->kind = 1;
					else if (c->consttype == INT2OID || c->consttype == INT4OID || c->consttype == INT8OID)
					{
						cell->kind = 3;
						cell->int_val = c->consttype == INT2OID ? DatumGetInt16(c->constvalue) : c->consttype == INT4OID ? DatumGetInt32(c->constvalue) : DatumGetInt64(c->constvalue);
					}
					else if (c->consttype == BOOLOID)
					{
						cell->kind = 4;
						cell->bool_val = DatumGetBool(c->constvalue);
					}
					else if (c->consttype == TEXTOID || c->consttype == VARCHAROID)
					{
						struct varlena *x = pg_detoast_datum_packed((struct varlena *) DatumGetPointer(c->constvalue));
						cell->kind = 5;
						cell->text_ptr = (const uint8 *) VARDATA_ANY(x);
						cell->text_len = (uint32) VARSIZE_ANY_EXHDR(x);
						if ((Pointer) x != DatumGetPointer(c->constvalue))
							io->p[3] = x;
					}
				}
				else if (tgv_expr_nn((PlannerInfo *) io->p[0], (Node *) io->p[1]))
					cell->kind = 2;
			}
			return;
		case (5 << 6) | 17:
			{
				const CustomPath *cp = (const CustomPath *) io->p[1];
				double		t = cp ? cp->path.total_cost : 0.0, r = cp ? cp->path.rows : 0.0;
				SIFT_OUT2(io->f, ((const Path *) io->p[0])->rows, ((const Path *) io->p[0])->total_cost);
				memcpy(&io->u[0], &t, sizeof(double));
				memcpy(&io->u[1], &r, sizeof(double));
			}
			return;
		case (5 << 6) | 18:
			io->p[2] = two_phvs_m((Node *) io->p[0], (TwoPlan *) io->p[1]);
			return;
		case (5 << 6) | 19:
			{
				RelOptInfo *rel = (RelOptInfo *) io->p[0];
				io->b[0] = rel->subroot && !IS_DUMMY_REL(rel) && !rel->lateral_relids;
				if (io->b[0])
				{
					const Query *q = rel->subroot->parse;
					const bool	oz = q->limitOffset && IsA(q->limitOffset, Const) && !((const Const *) q->limitOffset)->constisnull && DatumGetInt64(((const Const *) q->limitOffset)->constvalue) == 0;
					Path	   *bs = NULL, *ba = NULL;
					io->p[1] = rel->subroot;
					io->u[0] = (q->groupClause ? 1 : 0) | (q->hasAggs ? 2 : 0) | (q->groupingSets ? 4 : 0) | (q->distinctClause ? 8 : 0) | (q->hasWindowFuncs ? 16 : 0) |
						(q->hasTargetSRFs ? 32 : 0) | (q->setOperations ? 64 : 0) | (q->limitCount ? 128 : 0) | (oz ? 256 : 0) | (q->sortClause ? 512 : 0);
					foreach_ptr(Path, p, fetch_upper_rel(rel->subroot, UPPERREL_FINAL, NULL)->pathlist)
					{
						const Path *w = p;
						if (p->param_info || p->parallel_aware)
							continue;
						while (w && (IsA(w, ProjectionPath) || IsA(w, LimitPath) || IsA(w, SortPath) || IsA(w, IncrementalSortPath)))
							w = IsA(w, ProjectionPath) ? ((const ProjectionPath *) w)->subpath : IsA(w, LimitPath) ? ((const LimitPath *) w)->subpath : IsA(w, SortPath) ? ((const SortPath *) w)->subpath : ((const IncrementalSortPath *) w)->spath.subpath;
						if (IsA(w, CustomPath) && ((const CustomPath *) w)->methods == sift_agg_group_methods())
						{
							if (!bs || p->total_cost < bs->total_cost)
								bs = p;
						}
						else if (!ba || p->total_cost < ba->total_cost)
							ba = p;
					}
					io->p[2] = bs ? bs : ba;
					io->b[1] = bs != NULL;
				}
			}
			return;
		case (5 << 6) | 20:
			{
				const TargetEntry *te = get_tle_by_resno(((PlannerInfo *) io->p[0])->parse->targetList, ((const Var *) io->p[1])->varattno);
				io->p[2] = te ? te->expr : NULL;
			}
			return;
		case (5 << 6) | 21:
			{
				PlannerInfo *r = (PlannerInfo *) io->p[0], *sub = (PlannerInfo *) io->p[3];
				Path	   *p = (Path *) io->p[2], *sp = &create_subqueryscan_path(r, (RelOptInfo *) io->p[1], p, list_length(sub->processed_tlist) == (int) io->i[1], NIL, NULL)->path;
				PathTarget *pt = create_empty_pathtarget();
				foreach_ptr(Expr, v, (List *) io->p[4])
					add_column_to_pathtarget(pt, v, 0);
				sp->pathtarget = set_pathtarget_cost_width(r, pt);
				sp->rows = p->rows;
				io->p[5] = sp;
			}
			return;
		case (5 << 6) | 22:
			io->p[1] = ((PlannerInfo *) io->p[0])->append_rel_list;
			return;
		case (5 << 6) | 23:
			{
				PlannerInfo *r = (PlannerInfo *) io->p[0];
				const AppendRelInfo *ai = (const AppendRelInfo *) io->p[1];
				List	   *pvars = (List *) io->p[2], *cv = NIL;
				io->b[0] = ai->parent_relid == (Index) io->u[0];
				if (io->b[0])
				{
					bool		ok = ai->child_relid >= 1 && ai->child_relid < (Index) r->simple_rel_array_size;
					const RangeTblEntry *cr = ok ? planner_rt_fetch(ai->child_relid, r) : NULL;
					RelOptInfo *ch = ok ? r->simple_rel_array[ai->child_relid] : NULL;
					ok = ok && cr->rtekind == RTE_SUBQUERY && ch && !IS_DUMMY_REL(ch) && !ch->lateral_relids;
					if (ok && !pvars)
					{
						ok = list_length(ai->translated_vars) >= (int) io->i[1];
						for (int c = 1; ok && c <= (int) io->i[1]; c++)
						{
							Node	   *tv = list_nth(ai->translated_vars, c - 1);
							ok = IsA(tv, Var) && ((const Var *) tv)->varno == ai->child_relid && ((const Var *) tv)->varattno > 0;
							cv = lappend(cv, tv);
						}
					}
					else if (ok)
						foreach_ptr(Var, pv, pvars)
						{
							Node	   *tv = (pv->varattno >= 1 && pv->varattno <= list_length(ai->translated_vars)) ? list_nth(ai->translated_vars, pv->varattno - 1) : NULL;
							if (!tv || !IsA(tv, Var) || ((const Var *) tv)->varno != ai->child_relid || ((const Var *) tv)->varattno <= 0)
							{
								ok = false;
								break;
							}
							cv = lappend(cv, tv);
						}
					SIFT_OUT2(io->b + 1, ok, ok && cr->inh);
					io->u[1] = ai->child_relid;
					SIFT_OUT2(io->p + 3, ch, cv);
				}
			}
			return;
		case (5 << 6) | 24:
			{
				const RangeTblEntry *rte = planner_rt_fetch((Index) io->u[0], (PlannerInfo *) io->p[0]);
				const int	nc = list_length(rte->eref->colnames);
				io->i[1] = nc;
				io->b[0] = rte->inh;
				if (!rte->inh)
				{
					List	   *tl = ((RelOptInfo *) io->p[1])->subroot->parse->targetList, *vs = NIL;
					for (int c = 1; c <= nc; c++)
					{
						const TargetEntry *te = get_tle_by_resno(tl, c);
						vs = lappend(vs, makeVar((Index) io->u[0], c, exprType((Node *) te->expr), exprTypmod((Node *) te->expr), exprCollation((Node *) te->expr), 0));
					}
					io->p[2] = vs;
				}
			}
			return;
		case (5 << 6) | 25:
			{
				PlannerInfo *r = (PlannerInfo *) io->p[0];
				SIFT_OUT3(io->b, r->parse->groupingSets != NIL, r->parse->sortClause != NIL, r->parse->groupClause != NIL);
				io->p[1] = r->processed_groupClause;
			}
			return;
		case (5 << 6) | 26:
			io->u[0] = ((const SortGroupClause *) io->p[0])->sortop;
			io->b[0] = ((const SortGroupClause *) io->p[0])->nulls_first;
			return;
		case (5 << 6) | 27:
			io->i[1] = -1;
			foreach_node(SortGroupClause, sgc, ((PlannerInfo *) io->p[0])->processed_groupClause)
				if (sgc->tleSortGroupRef == (Index) io->u[0])
				{
					io->i[1] = foreach_current_index(sgc);
					break;
				}
			return;
		case (5 << 6) | 28:
			io->p[1] = ((PlannerInfo *) io->p[0])->parse->groupingSets;
			return;
		case (5 << 6) | 29:
			io->p[0] = list_make5(makeInteger((int) io->i[1]), io->p[0], io->p[1], io->p[2], list_make4(io->p[3], io->p[4], io->p[5], (void *) (uintptr_t) io->u[0]));
			return;
		case (5 << 6) | 30:
			SIFT_OUT2(io->f, ((const Path *) io->p[0])->rows, ((const RelOptInfo *) io->p[1])->rows);
			SIFT_OUT2(io->b, ((const Path *) io->p[0])->parallel_safe, io->p[2] && ((const CustomPath *) io->p[2])->path.parallel_aware);
			return;
		case (5 << 6) | 31:
			SIFT_OUT2(io->f, ((const Path *) io->p[0])->total_cost, ((const Path *) io->p[0])->rows);
			io->b[0] = ((const Path *) io->p[0])->parallel_safe;
			return;
		case (5 << 6) | 32:
			io->b[0] = ((PlannerInfo *) io->p[0])->parse->hasAggs && !IS_DUMMY_REL((RelOptInfo *) io->p[1]);
			io->p[4] = io->p[3] ? (void *) ((GroupPathExtraData *) io->p[3])->havingQual : NULL;
			return;
		case (5 << 6) | 33:
			{
				PlannerInfo *r = (PlannerInfo *) io->p[0];
				RelOptInfo *out = (RelOptInfo *) io->p[1];
				double		c = -1, g = 1;
				if (r->numOrderedAggs > 0)
					sift_agg_price_distinct_sorts(r, out);
				foreach_ptr(Path, p, out->pathlist)
					if (c < 0 || p->total_cost < c)
					{
						c = p->total_cost;
						g = p->rows;
					}
				SIFT_OUT2(io->f, c, g);
			}
			return;
		case (5 << 6) | 34:
			sift_agg_arm_used(((PlannerInfo *) io->p[0])->query_level, SIFT_AGG_ARM_TWO_LEVEL);
			io->p[2] = ((CustomPath *) io->p[1])->custom_private;
			return;
		case (5 << 6) | 35:
			{
				CustomPath *best = (CustomPath *) io->p[0];
				CustomScan *cs = makeNode(CustomScan);
				List	   *rest = (List *) io->p[5];
				cs->scan.plan.targetlist = (List *) io->p[1];
				cs->flags = best->flags;
				cs->custom_scan_tlist = lsecond(best->custom_private);
				cs->custom_plans = (List *) io->p[2];
				cs->custom_private = lappend(lappend(lappend(lappend(list_make5(linitial(best->custom_private), io->p[3], linitial(rest), lsecond(rest), io->p[4]), lfourth(rest)), list_nth(rest, 4)), list_nth(rest, 5)), list_nth(rest, 6));
				cs->scan.plan.qual = lthird(best->custom_private);
				cs->methods = &sift_agg_two_plan_methods;
				io->p[0] = &cs->scan.plan;
			}
			return;
		case (8 << 6) | 0:
			{
				const Path *p = (const Path *) io->p[0];
				if (p && IsA(p, SubqueryScanPath))
					p = ((const SubqueryScanPath *) p)->subpath;
				if (p && IsA(p, ProjectionPath))
					p = ((const ProjectionPath *) p)->subpath;
				if (!p || !IsA(p, CustomPath) || ((const CustomPath *) p)->methods != sift_agg_group_methods() || !((const CustomPath *) p)->custom_private)
					io->u[0] = TWO_ARM_PG;
				else
				{
					io->p[1] = unconstify(Path *, p);
					if (!io->b[0])
						io->u[0] = TWO_ARM_RAW;
					else
					{
						SiftAggSpec *is = sift_agg_spec_unpack(linitial(((const CustomPath *) p)->custom_private), NULL);
						const SiftStoreOps *ops = sift_store_ops_for_oid(is->relid, is->is_table);
						io->p[2] = is;
						io->u[0] = (is->route && is->route->keys && OidIsValid(is->route->summary_oid) && is->ext && is->ext->unnest && ops && ops->jsonb && ops->jsonb->two_scope_level && ops->jsonb->two_scope_eligible && ops->jsonb->two_scope_eligible(is)) ? TWO_ARM_SCOPE :
							(OidIsValid(is->derived_list_preagg) || OidIsValid(is->derived_preagg) || (is->ext && is->ext->unnest && ops && ops->preagg && ops->preagg->keeps_cubes && ops->preagg->keeps_cubes(is->relid, is->is_table))) ? TWO_ARM_STORED : TWO_ARM_RAW;
					}
				}
			}
			return;
		case (8 << 6) | 1:
			{
				const SiftAggSpec *is = (const SiftAggSpec *) io->p[0];
				const SiftStoreOps *ops = sift_store_ops_for_oid(is->relid, is->is_table);
				double		sh = (ops && ops->preagg && ops->preagg->stored_share) ? ops->preagg->stored_share(is) : 0.0;
				Oid			oid = InvalidOid;
				SIFT_OUT2(io->f, sh, (sh > 0.0 && ops && ops->preagg && ops->preagg->stored_read_cost) ? ops->preagg->stored_read_cost(is, io->f[0], sh, &oid) : 0.0);
				io->u[0] = oid;
			}
			return;
		case (8 << 6) | 2:
			{
				const SiftAggSpec *is = (const SiftAggSpec *) io->p[0];
				const SiftStoreOps *ops = sift_store_ops_for_oid(is->relid, is->is_table);
				SIFT_OUT2(io->f, ((OidIsValid(is->derived_list_preagg) || OidIsValid(is->derived_preagg) || (is->ext && is->ext->unnest)) && ops && ops->preagg && ops->preagg->stored_share) ? ops->preagg->stored_share(is) : 0.0, sift_f2_granule_rows());
			}
			return;
		case (8 << 6) | 3:
			{
				const SiftAggSpec *is = (const SiftAggSpec *) io->p[0];
				const SiftStoreOps *ops = sift_store_ops_for_oid(is->relid, is->is_table);
				Oid			oid = InvalidOid;
				io->f[0] = (ops && ops->preagg && ops->preagg->stored_read_cost) ? ops->preagg->stored_read_cost(is, io->f[0], io->f[1], &oid) : 0.0;
				io->u[0] = oid;
			}
			return;
		case (8 << 6) | 4:
			{
				const SiftAggSpec *const *sp = (const SiftAggSpec *const *) io->p[0];
				const SiftStoreOps *ops = sift_store_ops_for_oid(sp[0]->relid, sp[0]->is_table);
				io->b[0] = ops && ops->jsonb && ops->jsonb->two_stream_specs && ops->jsonb->two_stream_specs(sp, (int) io->i[1]);
			}
			return;
		case (10 << 6) | 10:
			sift_two_plan_sort((TwoPlan *) io->p[0]);
			return;
		case (10 << 6) | 11:
			io->b[0] = sift_two_cohort_worth_stored((const TwoPlan *) io->p[0], (const List *) io->p[1]);
			return;
		case (10 << 6) | 12:
			{
				double		ir = ((const RelOptInfo *) io->p[1])->rows;
				SIFT_OUT2(io->f, sift_agg_two_shared_savings((List *) io->p[0]), sift_agg_two_dim_cost((List *) io->p[0]));
				memcpy(&io->u[0], &ir, sizeof(double));
			}
			return;
		case (10 << 6) | 13:
			io->b[0] = sift_agg_spec_has_gen(((const TwoPlan *) io->p[0])->spec) && !sift_two_gen_fits((const TwoPlan *) io->p[0], io->f[0], io->f[1]);
			return;
		case (10 << 6) | 14:
			{
				const TwoPlan *t = (const TwoPlan *) io->p[0];
				QualCost	j, te;
				double		need, hsel = !io->p[2] ? 1.0 : sift_agg_quals_sel(t->root, (List *) io->p[2], 0);
				double		adj = Min(io->f[1] / (!io->p[2] ? 1.0 : Max(hsel, 1.0 / Max(io->f[0], 1.0))), Max(io->f[0], 1.0));
				cost_qual_eval(&j, (List *) io->p[1], t->root);
				cost_qual_eval(&te, (List *) io->p[2], t->root);
				memcpy(&io->u[0], &j.startup, sizeof(double));
				memcpy(&io->u[1], &j.per_tuple, sizeof(double));
				memcpy(&io->u[2], &te.startup, sizeof(double));
				memcpy(&io->u[3], &te.per_tuple, sizeof(double));
				SIFT_OUT2(io->f, hsel, sift_agg_group_spill_cost(t->spec, adj, io->f[0], &need));
			}
			return;
		case (10 << 6) | 15:
			{
				TwoPlan    *t = (TwoPlan *) io->p[0];
				List	   *rest = lappend(lappend(list_make5(sift_two_labels(t), io->b[0] ? t->sort : NIL, io->p[4], makeInteger((int) io->i[1]), io->p[5]), (void *) (uintptr_t) io->u[0]), (void *) (uintptr_t) io->u[1]);
				double		su, tot;
				CustomPath *cp;
				memcpy(&su, &io->u[2], sizeof(double));
				memcpy(&tot, &io->u[3], sizeof(double));
				cp = (CustomPath *) sift_agg_make_path((RelOptInfo *) io->p[1], &sift_agg_two_path_methods, su, tot, io->f[0], io->b[0] ? make_pathkeys_for_sortclauses(t->root, t->sort_clauses, t->root->processed_tlist) : NIL, list_make5(sift_agg_spec_pack(t->spec), t->scan_tlist, io->p[2], t->inputs, rest), (List *) io->p[3]);
				cp->path.parallel_safe = io->b[1];
				io->p[0] = cp;
			}
			return;
		case (10 << 6) | 16:
			SIFT_OUT2(io->p + 3, sift_agg_group_exprs_of((PlannerInfo *) io->p[0]), list_concat_copy(((RelOptInfo *) io->p[1])->reltarget->exprs, (List *) io->p[2]));
			return;
		case (10 << 6) | 17:
			if (io->p[1])
			{
				sift_agg_arm_priced(SIFT_AGG_ARM_TWO_LEVEL, ((CustomPath *) io->p[1])->path.total_cost, io->f[0]);
				sift_agg_force_price(&((CustomPath *) io->p[1])->path);
				add_path((RelOptInfo *) io->p[0], &((CustomPath *) io->p[1])->path);
			}
			else if (io->p[2])
			{
				if ((AggRefusal) io->u[0] == AGG_REFUSE_TWO_ARMS)
					sift_agg_refuse(SIFT_AGG_ARM_TWO_LEVEL, AGG_REFUSE_TWO_ARMS, (const char *) io->p[2], 0, -1);
				else
					sift_agg_arm_refused_by(SIFT_AGG_ARM_TWO_LEVEL, (AggRefusal) io->u[0], (const char *) io->p[2]);
			}
			return;
	}
}
