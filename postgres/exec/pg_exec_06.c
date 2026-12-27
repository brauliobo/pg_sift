/* check-memory: allow-allocs generic PG host leaf primitives follow caller MemoryContext */
#include "postgres.h"
#include "postgres/pg_exec_group.h"
#include "postgres/ffi.h"
#include "access/heapam.h"
#include "access/nbtree.h"
#include "access/parallel.h"
#include "catalog/pg_aggregate.h"
#include "catalog/pg_statistic.h"
#include "nodes/nodeFuncs.h"
#include "parser/parse_agg.h"
#include "utils/lsyscache.h"
#include "utils/syscache.h"
#include "utils/typcache.h"
#include "agg/ffi.h"
#include "agg/expr/pg.h"
#include "core/compat.h"
#include "core/ffi.h"
#include "core/scan_types.h"

/* check-memory: allow-allocs statement/planner/scan leaf primitives only */
typedef struct CTwoDisjointCell {
	int64 int_val;
	const uint8 *text_ptr;
	uint32 text_len, typid;
	uint8 kind;
	bool bool_val;
	uint8 _pad[6];
} CTwoDisjointCell;
typedef struct TgvDimVarCtx {
	int ndims, *offs, outer_dim;
	Relids *rels;
	List **tlists;
	bool earlier_inner;
} TgvDimVarCtx;
static bool two_has_phv_w(Node *n, void *cx) { return n != NULL && (IsA(n, PlaceHolderVar) || expression_tree_walker(n, two_has_phv_w, cx)); }
static Node * two_strip_nulling_m(Node *n, void *cx) {
	if (!n)
		return NULL;
	if (IsA(n, RelabelType))
		return two_strip_nulling_m((Node *)((RelabelType *)n)->arg, cx);
	if (IsA(n, Var)) {
		Var *v = copyObject((Var *)n);
		return (v->varnullingrels = NULL), (Node *)v;
	}
	if (IsA(n, PlaceHolderVar)) {
		PlaceHolderVar *p = copyObject((PlaceHolderVar *)n);
		return (p->phnullingrels = NULL), (p->phexpr = (Expr *)two_strip_nulling_m((Node *)p->phexpr, cx)),
			   (Node *)p;
	}
	return expression_tree_mutator(n, two_strip_nulling_m, cx);
}
static bool two_expr_all_side0_c(const TwoPlan *t, Node *e) {
	foreach_node (
		Var, v,
		pull_var_clause(e, PVC_RECURSE_AGGREGATES | PVC_RECURSE_WINDOWFUNCS | PVC_RECURSE_PLACEHOLDERS))
		if (v->varlevelsup != 0 || v->varattno <= 0 || v->varno != t->srti)
			return false;
	return true;
}
static Node * two_phvs_m(Node *n, TwoPlan *t) {
	const PlaceHolderVar *p = (const PlaceHolderVar *)n;
	if (!n)
		return NULL;
	if (IsA(n, PlaceHolderVar) &&
		(!bms_overlap(p->phnullingrels, t->root->outer_join_rels) ||
		 (agg_node_null_on_null((Node *)p->phexpr) && two_expr_all_side0_c(t, (Node *)p->phexpr))))
		return two_phvs_m((Node *)p->phexpr, t);
	return expression_tree_mutator(n, two_phvs_m, t);
}
static Node *
tgv_dim_vars_m(Node *n, TgvDimVarCtx *ctx)
{
	const Var *vn;
	if (!n)
		return NULL;
	if (IsA(n, Var) && (vn = (const Var *)n)->varlevelsup == 0 && vn->varattno > 0) {
		for (int d = 0; d < ctx->ndims; d++) {
			if (!bms_is_member(vn->varno, ctx->rels[d]))
				continue;
			foreach_node (TargetEntry, te, ctx->tlists[d])
			{
				const Node *e = (const Node *)te->expr;
				while (IsA(e, PlaceHolderVar))
					e = (const Node *)((const PlaceHolderVar *)e)->phexpr;
				if (IsA(e, Var) && ((const Var *)e)->varno == vn->varno &&
					((const Var *)e)->varattno == vn->varattno)
				{
					uint32 nv = ctx->outer_dim < 0 || d == ctx->outer_dim
									? OUTER_VAR
									: (ctx->earlier_inner && d < ctx->outer_dim ? INNER_VAR : 0);
					if (nv) {
						Var *v = copyObject((Var *)vn);
						return (v->varno = nv),
							   (v->varattno = (int16)((d == ctx->outer_dim ? 0 : ctx->offs[d]) + te->resno)),
							   (v->varnullingrels = NULL), (Node *)v;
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
	while (IsA(e, RelabelType) ||
		   (IsA(e, PlaceHolderVar) && bms_is_empty(((PlaceHolderVar *)e)->phnullingrels)))
		e = IsA(e, RelabelType) ? (Node *)((RelabelType *)e)->arg : (Node *)((PlaceHolderVar *)e)->phexpr;
	return IsA(e, Var) && ((const Var *)e)->varlevelsup == 0 && ((const Var *)e)->varattno > 0 &&
				   bms_is_empty(((const Var *)e)->varnullingrels)
			   ? (const Var *)e
			   : NULL;
}
static bool tgv_var_notnull(const RelOptInfo *rel, const Var *v) {
	NullTest *nn;
	if (bms_is_member(v->varattno, rel->notnullattnums))
		return true;
	nn = makeNode(NullTest), nn->arg = (Expr *)unconstify(Var *, v), nn->nulltesttype = IS_NOT_NULL;
	return predicate_implied_by(list_make1(nn), rel->baserestrictinfo, false);
}
static List * tgv_qlist(Node *q) { return !q ? NIL : IsA(q, List) ? list_copy((List *)q) : list_copy(make_ands_implicit((Expr *)q)); }
static void tgv_collect_uncond(const Node *jt, List **out) {
	if (!jt || IsA(jt, RangeTblRef))
		return;
	if (IsA(jt, FromExpr)) {
		*out = list_concat(*out, tgv_qlist(((const FromExpr *)jt)->quals));
		foreach_ptr (Node, it, ((const FromExpr *)jt)->fromlist)
			tgv_collect_uncond(it, out);
	}
	else if (IsA(jt, JoinExpr)) {
		const JoinExpr *je = (const JoinExpr *)jt;
		if (je->jointype == JOIN_INNER)
			*out = list_concat(*out, tgv_qlist(je->quals)), tgv_collect_uncond(je->larg, out),
			tgv_collect_uncond(je->rarg, out);
		else if (je->jointype == JOIN_LEFT)
			tgv_collect_uncond(je->larg, out);
	}
}
static bool
tgv_qual_nn(const Node *q, const Node *norm)
{
	while (q && IsA(q, RelabelType))
		q = (const Node *)((const RelabelType *)q)->arg;
	if (!q)
		return false;
	if (IsA(q, NullTest))
		return !((const NullTest *)q)->argisrow && ((const NullTest *)q)->nulltesttype == IS_NOT_NULL &&
			   equal(two_strip_nulling_m((Node *)((const NullTest *)q)->arg, NULL), norm);
	if (is_notclause((Node *)q)) {
		const Node *in = (const Node *)get_notclausearg((Expr *)q);
		while (in && IsA(in, RelabelType))
			in = (const Node *)((const RelabelType *)in)->arg;
		return in && IsA(in, NullTest) && !((const NullTest *)in)->argisrow &&
			   ((const NullTest *)in)->nulltesttype == IS_NULL &&
			   equal(two_strip_nulling_m((Node *)((const NullTest *)in)->arg, NULL), norm);
	}
	if (IsA(q, OpExpr) && op_strict(((const OpExpr *)q)->opno))
		foreach_ptr (Node, arg, ((const OpExpr *)q)->args)
			if (equal(two_strip_nulling_m(arg, NULL), norm))
				return true;
	return IsA(q, ScalarArrayOpExpr) && ((const ScalarArrayOpExpr *)q)->useOr &&
		   list_length(((const ScalarArrayOpExpr *)q)->args) == 2 &&
		   op_strict(((const ScalarArrayOpExpr *)q)->opno) &&
		   equal(two_strip_nulling_m(linitial(((const ScalarArrayOpExpr *)q)->args), NULL), norm);
}
static bool
tgv_expr_nn(PlannerInfo *sub, Node *e)
{
	const Node *s = e;
	List *quals = NIL;
	Node *norm;
	if (!e || contain_volatile_functions(e) || contain_subplans(e))
		return false;
	while (s && IsA(s, RelabelType))
		s = (const Node *)((const RelabelType *)s)->arg;
	if (!s)
		return false;
	if (IsA(s, Const))
		return !((const Const *)s)->constisnull;
	if (IsA(s, Var)) {
		const Var *v = (const Var *)s;
		if (v->varlevelsup == 0 && v->varattno > 0 && bms_is_empty(v->varnullingrels) && v->varno >= 1 &&
			v->varno < sub->simple_rel_array_size)
		{
			const RelOptInfo *r = sub->simple_rel_array[v->varno];
			if (r && r->reloptkind == RELOPT_BASEREL && tgv_var_notnull(r, v))
				return true;
		}
	}
	tgv_collect_uncond((const Node *)sub->parse->jointree, &quals);
	quals = list_concat(quals, tgv_qlist(sub->parse->havingQual));
	if (!quals)
		return false;
	norm = two_strip_nulling_m(eval_const_expressions(sub, e), NULL);
	foreach_ptr (Node, q, quals)
		foreach_ptr (Node, cj, tgv_qlist(eval_const_expressions(sub, q)))
			if (tgv_qual_nn(cj, norm))
				return true;
	return false;
}
SiftStatus sift_two_pg_strip(Node *arg0, void **arg1, SiftErrBuf *err) { SIFT_LEAF_TRY((*arg1) = two_strip_nulling_m((Node *)arg0, NULL)); }
SiftStatus sift_two_pg_var(bool *flag0, int64 *index1, int64 *index2, const Var *arg0, void **arg1, uint64 *value0) {
	(*flag0) = arg0 && IsA(arg0, Var);
	if ((*flag0)) {
		(*index1) = ((const Var *)arg0)->varlevelsup, (*index2) = ((const Var *)arg0)->varattno;
		(*value0) = ((const Var *)arg0)->varno;
		(*arg1) = ((const Var *)arg0)->varnullingrels;
	}
	return SIFT_STATUS_OK;
}
SiftStatus sift_two_pg_placeholder(bool *flag0, bool *flag1, Node *arg0, SiftErrBuf *err) {
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		{
			(*flag0) = two_has_phv_w((Node *)arg0, NULL);
			(*flag1) = !contain_agg_clause((Node *)arg0) && !contain_subplans((Node *)arg0) &&
					   !agg_node_has_exec_param((Node *)arg0) && !contain_volatile_functions((Node *)arg0) &&
					   !contain_window_function((Node *)arg0);
		}
	}
	SIFT_HOST_CATCH();
	return st;
}
SiftStatus sift_two_pg_independent(bool *flag0, Node *arg0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		(*flag0) = !two_has_phv_w((Node *)arg0, NULL) && agg_node_alone((Node *)arg0) &&
				   !contain_agg_clause((Node *)arg0) && !contain_window_function((Node *)arg0);
	); }

SiftStatus sift_two_pg_constant(bool *flag0, const Const *arg0) {
	(*flag0) = IsA(arg0, Const) && !((const Const *)arg0)->constisnull;
	return SIFT_STATUS_OK;
}
SiftStatus sift_two_pg_kind(int64 *index1, void *arg0) {
	(*index1) = IsA(arg0, Aggref) ? 1 : IsA(arg0, GroupingFunc) ? 2 : 0;
	return SIFT_STATUS_OK;
}
SiftStatus sift_two_pg_target(const TargetEntry *arg0, void **arg1) {
	(*arg1) = ((const TargetEntry *)arg0)->expr;
	return SIFT_STATUS_OK;
}
SiftStatus sift_two_pg_hashable(bool *flag0, uint64 value0, uint64 value1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		Oid rhs_eq = InvalidOid;
		(*flag0) = get_compatible_hash_operators((Oid)value0, NULL, &rhs_eq) &&
				   rhs_eq == lookup_type_cache((Oid)value1, TYPECACHE_EQ_OPR)->eq_opr;
	); }

SiftStatus sift_two_pg_join(bool *flag0, bool *flag1, const RestrictInfo *arg0, void **arg1, void **arg2, uint64 *value0, uint64 *value1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		Node *c = (Node *)((const RestrictInfo *)arg0)->clause;
		bool ns = is_notclause(c) && IsA(get_notclausearg((Expr *)c), DistinctExpr);
		const OpExpr *oe = ns				? (const OpExpr *)get_notclausearg((Expr *)c)
						   : IsA(c, OpExpr) ? (const OpExpr *)c
											: NULL;
		(*flag0) = oe && list_length(oe->args) == 2 && agg_node_alone(c) &&
				   op_hashjoinable(oe->opno, exprType(linitial(oe->args)));
		if ((*flag0)) {
			(*flag1) = ns;
			(*value0) = oe->opno;
			(*value1) = oe->inputcollid;
			(*arg1) = linitial(oe->args);
			(*arg2) = lsecond(oe->args);
		}
	); }

SiftStatus
sift_two_pg_path(bool *flag0, bool *flag1, int64 *index1, const Path *arg0, const RelOptInfo *arg1,
				 void **arg2, void **arg3, void **arg4, uint64 *value0)
{
	const Path *p = (const Path *)arg0;
	const RelOptInfo *trel = (const RelOptInfo *)arg1;
	while (IsA(p, ProjectionPath))
		p = ((const ProjectionPath *)p)->subpath;
	if (p->parent == trel)
		(*index1) = 1;
	else if (IsA(p, CustomPath) || IsA(p, NestPath) || IsA(p, MergePath) || IsA(p, HashPath)) {
		JoinType jt = JOIN_INNER;
		List *rl = NIL;
		const Path *o = NULL, *in = NULL;
		if (IsA(p, CustomPath)) {
			if (!sift_agg_join_path_info((const CustomPath *)p, &jt, &rl))
				goto done;
			{
				o = linitial(((const CustomPath *)p)->custom_paths);
				in = lsecond(((const CustomPath *)p)->custom_paths);
			}
		}
		else {
			jt = ((const JoinPath *)p)->jointype;
			rl = ((const JoinPath *)p)->joinrestrictinfo;
			o = ((const JoinPath *)p)->outerjoinpath;
			in = ((const JoinPath *)p)->innerjoinpath;
		}
		{
			(*index1) = 2;
			(*arg2) = unconstify(Path *, o);
			(*arg3) = unconstify(Path *, in);
			(*arg4) = rl;
			(*flag0) = bms_is_subset(trel->relids, o->parent->relids);
			(*flag1) = bms_is_subset(trel->relids, in->parent->relids);
		}
		(*value0) = jt == JOIN_INNER   ? 0
					: jt == JOIN_LEFT  ? 1
					: jt == JOIN_RIGHT ? 2
					: jt == JOIN_SEMI  ? 3
					:
#if PG_VERSION_NUM >= 180000
					jt == JOIN_RIGHT_SEMI ? 4
					:
#endif
					jt == JOIN_ANTI			? 5
					: jt == JOIN_RIGHT_ANTI ? 6
											: 7;
	}
done:
	(void)0;
	return SIFT_STATUS_OK;
}

SiftStatus
sift_two_pg_unique(bool *flag0, bool *flag1, const Path *arg0, const Path *arg1, const RelOptInfo *arg2,
				   void **arg3)
{
	const Path *dp = (const Path *)arg0, *ap = (const Path *)arg1;
	(*arg3) = dp->parent;
	while (dp && (IsA(dp, ProjectionPath) || IsA(dp, MaterialPath) || IsA(dp, SortPath)))
		dp = IsA(dp, ProjectionPath) ? ((const ProjectionPath *)dp)->subpath
			 : IsA(dp, MaterialPath) ? ((const MaterialPath *)dp)->subpath
									 : ((const SortPath *)dp)->subpath;
	while (IsA(ap, ProjectionPath))
		ap = ((const ProjectionPath *)ap)->subpath;
	{
		(*flag0) = dp && IsA(dp, UniquePath);
		(*flag1) = ap->parent == (const RelOptInfo *)arg2;
	}
	return SIFT_STATUS_OK;
}

SiftStatus
sift_two_pg_groups(PlannerInfo *arg0, void **arg1, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		PlannerInfo *sub = (PlannerInfo *)arg0;
		const Query *q = sub->parse;
		List *grps = NIL, *best = NIL;
		foreach_node (SortGroupClause, sgc, q->groupClause)
			grps = lappend(grps, get_sortgroupclause_expr(sgc, q->targetList));
		for (int i = 1; i < sub->simple_rel_array_size; i++) {
			const RelOptInfo *rel = sub->simple_rel_array[i];
			if (!rel || rel->reloptkind != RELOPT_BASEREL)
				continue;
			foreach_node (IndexOptInfo, ix, rel->indexlist)
			{
				List *id = NIL;
				const bool nnd = sift_index_nulls_not_distinct(ix);
				if (!ix->unique || !ix->immediate || ix->hypothetical || (ix->indpred && !ix->predOK))
					continue;
				for (int k = 0; k < ix->nkeycolumns; k++) {
					const AttrNumber att = ix->indexkeys[k];
					Node *key = NULL;
					if (att <= 0) {
						id = NIL;
						break;
					}
					foreach_ptr (Node, e, grps)
					{
						const Var *v = tgv_row_col(e);
						if (v && v->varno == rel->relid && v->varattno == att &&
							v->varcollid == ix->indexcollations[k])
						{
							key = e;
							break;
						}
					}
					if (!key || (!nnd && !tgv_var_notnull(rel, tgv_row_col(key)))) {
						id = NIL;
						break;
					}
					id = lappend(id, key);
				}
				if (id && (!best || list_length(id) < list_length(best)))
					best = id;
			}
		}
		(*arg1) = best;
	); }

SiftStatus
sift_two_pg_literal(PlannerInfo *arg0, const Node *arg1, CTwoDisjointCell *arg2, void **arg3, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		const Node *sn = (const Node *)arg1;
		CTwoDisjointCell *cell = (CTwoDisjointCell *)arg2;
		*cell = (CTwoDisjointCell){0};
		while (sn && IsA(sn, RelabelType))
			sn = (const Node *)((const RelabelType *)sn)->arg;
		if (sn && IsA(sn, Const)) {
			const Const *c = (const Const *)sn;
			cell->typid = c->consttype;
			if (c->constisnull)
				cell->kind = 1;
			else if (c->consttype == INT2OID || c->consttype == INT4OID || c->consttype == INT8OID) {
				cell->kind = 3;
				cell->int_val = c->consttype == INT2OID	  ? DatumGetInt16(c->constvalue)
								: c->consttype == INT4OID ? DatumGetInt32(c->constvalue)
														  : DatumGetInt64(c->constvalue);
			}
			else if (c->consttype == BOOLOID) {
				cell->kind = 4;
				cell->bool_val = DatumGetBool(c->constvalue);
			}
			else if (c->consttype == TEXTOID || c->consttype == VARCHAROID) {
				struct varlena *x = pg_detoast_datum_packed((struct varlena *)DatumGetPointer(c->constvalue));
				{
					cell->kind = 5;
					cell->text_ptr = (const uint8 *)VARDATA_ANY(x);
					cell->text_len = (uint32)VARSIZE_ANY_EXHDR(x);
				}
				if ((Pointer)x != DatumGetPointer(c->constvalue))
					(*arg3) = x;
			}
		}
		else if (tgv_expr_nn((PlannerInfo *)arg0, (Node *)arg1))
			cell->kind = 2;
	); }

SiftStatus
sift_two_pg_subquery(bool *flag0, bool *flag1, RelOptInfo *arg0, void **arg1, void **arg2, uint64 *value0,
					 SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		RelOptInfo *rel = (RelOptInfo *)arg0;
		(*flag0) = rel->subroot && !IS_DUMMY_REL(rel) && !rel->lateral_relids;
		if ((*flag0)) {
			const Query *q = rel->subroot->parse;
			const bool oz = q->limitOffset && IsA(q->limitOffset, Const) &&
							!((const Const *)q->limitOffset)->constisnull &&
							DatumGetInt64(((const Const *)q->limitOffset)->constvalue) == 0;
			Path *bs = NULL, *ba = NULL;
			(*arg1) = rel->subroot;
			(*value0) = (q->groupClause ? 1 : 0) | (q->hasAggs ? 2 : 0) | (q->groupingSets ? 4 : 0) |
						(q->distinctClause ? 8 : 0) | (q->hasWindowFuncs ? 16 : 0) |
						(q->hasTargetSRFs ? 32 : 0) | (q->setOperations ? 64 : 0) |
						(q->limitCount ? 128 : 0) | (oz ? 256 : 0) | (q->sortClause ? 512 : 0);
			foreach_ptr (Path, p, fetch_upper_rel(rel->subroot, UPPERREL_FINAL, NULL)->pathlist)
			{
				const Path *w = p;
				if (p->param_info || p->parallel_aware)
					continue;
				while (w && (IsA(w, ProjectionPath) || IsA(w, LimitPath) || IsA(w, SortPath) ||
							 IsA(w, IncrementalSortPath)))
					w = IsA(w, ProjectionPath) ? ((const ProjectionPath *)w)->subpath
						: IsA(w, LimitPath)	   ? ((const LimitPath *)w)->subpath
						: IsA(w, SortPath)	   ? ((const SortPath *)w)->subpath
											   : ((const IncrementalSortPath *)w)->spath.subpath;
				if (IsA(w, CustomPath) && ((const CustomPath *)w)->methods == sift_agg_group_methods()) {
					if (!bs || p->total_cost < bs->total_cost)
						bs = p;
				}
				else if (!ba || p->total_cost < ba->total_cost)
					ba = p;
			}
			{
				(*arg2) = bs ? bs : ba;
				(*flag1) = bs != NULL;
			}
		}
	); }

SiftStatus
sift_two_pg_append(bool *flag0, bool *flag1, bool *flag2, int64 index1, PlannerInfo *arg0,
				   const AppendRelInfo *arg1, List *arg2, void **arg3, void **arg4, uint64 value0,
				   uint64 *value1, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		PlannerInfo *r = (PlannerInfo *)arg0;
		const AppendRelInfo *ai = (const AppendRelInfo *)arg1;
		List *pvars = (List *)arg2, *cv = NIL;
		(*flag0) = ai->parent_relid == (Index)value0;
		if ((*flag0)) {
			bool ok = ai->child_relid >= 1 && ai->child_relid < (Index)r->simple_rel_array_size;
			const RangeTblEntry *cr = ok ? planner_rt_fetch(ai->child_relid, r) : NULL;
			RelOptInfo *ch = ok ? r->simple_rel_array[ai->child_relid] : NULL;
			ok = ok && cr->rtekind == RTE_SUBQUERY && ch && !IS_DUMMY_REL(ch) && !ch->lateral_relids;
			if (ok && !pvars) {
				ok = list_length(ai->translated_vars) >= (int)index1;
				for (int c = 1; ok && c <= (int)index1; c++) {
					Node *tv = list_nth(ai->translated_vars, c - 1);
					{
						ok = IsA(tv, Var) && ((const Var *)tv)->varno == ai->child_relid &&
							 ((const Var *)tv)->varattno > 0;
						cv = lappend(cv, tv);
					}
				}
			}
			else if (ok)
				foreach_ptr (Var, pv, pvars)
				{
					Node *tv = (pv->varattno >= 1 && pv->varattno <= list_length(ai->translated_vars))
								   ? list_nth(ai->translated_vars, pv->varattno - 1)
								   : NULL;
					if (!tv || !IsA(tv, Var) || ((const Var *)tv)->varno != ai->child_relid ||
						((const Var *)tv)->varattno <= 0)
					{
						ok = false;
						break;
					}
					cv = lappend(cv, tv);
				}
			{
				(*flag1) = ok;
				(*flag2) = ok && cr->inh;
				(*value1) = ai->child_relid;
				(*arg3) = ch;
				(*arg4) = cv;
			}
		}
	); }

SiftStatus
sift_two_pg_columns(bool *flag0, int64 *index1, PlannerInfo *arg0, RelOptInfo *arg1, void **arg2,
					uint64 value0, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		const RangeTblEntry *rte = planner_rt_fetch((Index)value0, (PlannerInfo *)arg0);
		const int nc = list_length(rte->eref->colnames);
		{
			(*index1) = nc;
			(*flag0) = rte->inh;
		}
		if (!rte->inh) {
			List *tl = ((RelOptInfo *)arg1)->subroot->parse->targetList, *vs = NIL;
			for (int c = 1; c <= nc; c++) {
				const TargetEntry *te = get_tle_by_resno(tl, c);
				vs = lappend(vs, makeVar((Index)value0, c, exprType((Node *)te->expr),
										 exprTypmod((Node *)te->expr), exprCollation((Node *)te->expr), 0));
			}
			(*arg2) = vs;
		}
	); }

SiftStatus sift_two_pg_scan(void **arg0, List *arg1, List *arg2, void *arg3, void *arg4, List *arg5, SiftErrBuf *err) { SIFT_LEAF_TRY(
		CustomPath *best = (CustomPath *)(*arg0);
		CustomScan *cs = makeNode(CustomScan);
		List *rest = (List *)arg5;
		SIFT_INVARIANT(list_length(best->custom_private) >= 3, "incomplete two-level path");
		{
			cs->scan.plan.targetlist = (List *)arg1;
			cs->flags = best->flags;
			cs->custom_scan_tlist = lsecond(best->custom_private);
			cs->custom_plans = (List *)arg2;
		}
		cs->custom_private = lappend(lappend(lappend(lappend(list_make5(linitial(best->custom_private), arg3,
																		linitial(rest), lsecond(rest), arg4),
															 lfourth(rest)),
													 list_nth(rest, 4)),
											 list_nth(rest, 5)),
									 list_nth(rest, 6));
		{
			cs->scan.plan.qual = lthird(best->custom_private);
			cs->methods = &sift_agg_two_plan_methods;
			(*arg0) = &cs->scan.plan;
		}
	); }

SiftStatus sift_two_pg_dim_vars(bool flag0, int64 index1, int64 index2, Node *arg0, Relids *arg1, List **arg2, int *arg3, void **arg4, SiftErrBuf *err) { SIFT_LEAF_TRY(
		TgvDimVarCtx ctx = {(int)index1, (int *)arg3, (int)index2, (Relids *)arg1, (List **)arg2, flag0};
		(*arg4) = tgv_dim_vars_m((Node *)arg0, &ctx);
	); }

SiftStatus sift_two_pg_notnull(bool *flag0, PlannerInfo *arg0, Node *arg1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		PlannerInfo *sub = (PlannerInfo *)arg0;
		const Var *v = tgv_row_col((Node *)arg1);
		*flag0 = false;
		if (v && v->varno >= 1 && v->varno < sub->simple_rel_array_size) {
			const RelOptInfo *rel = sub->simple_rel_array[v->varno];
			*flag0 = rel != NULL && rel->reloptkind == RELOPT_BASEREL && tgv_var_notnull(rel, v);
		}
	); }

SiftStatus sift_two_pg_base_rel(bool *flag0, int64 index1, PlannerInfo *arg0, void **arg1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		PlannerInfo *r = (PlannerInfo *)arg0;
		RelOptInfo *rel = find_base_rel(r, (int)index1);
		const RangeTblEntry *rte = planner_rt_fetch((int)index1, r);
		{
			(*arg1) = rel;
			(*flag0) = rel->reloptkind == RELOPT_BASEREL && rte->rtekind == RTE_SUBQUERY &&
					   !rel->lateral_relids && !IS_DUMMY_REL(rel) &&
					   (rte->inh || rte->subquery->hasAggs || rte->subquery->groupClause != NIL);
		}
	); }

SiftStatus sift_two_pg_restriction(bool *flag0, const RestrictInfo *arg0, void **arg1) {
	(*flag0) = ((const RestrictInfo *)arg0)->is_pushed_down;
	(*arg1) = ((const RestrictInfo *)arg0)->clause;
	return SIFT_STATUS_OK;
}
SiftStatus sift_two_pg_relkind(bool *flag0, int64 *index1, PlannerInfo *arg0, RelOptInfo *arg1, void **arg2) {
	(*index1) = ((RelOptInfo *)arg1)->reloptkind == RELOPT_BASEREL	 ? 1
				: ((RelOptInfo *)arg1)->reloptkind == RELOPT_JOINREL ? 2
																	 : 0;
	if ((*index1) == 1) {
		(*flag0) =
			planner_rt_fetch(((RelOptInfo *)arg1)->relid, (PlannerInfo *)arg0)->rtekind == RTE_SUBQUERY &&
			!((RelOptInfo *)arg1)->lateral_relids && !IS_DUMMY_REL((RelOptInfo *)arg1);
	}
	else {
		if ((*index1) == 2) {
			(*arg2) = sift_agg_plan_base_relids((PlannerInfo *)arg0, (RelOptInfo *)arg1);
		}
	}
	return SIFT_STATUS_OK;
}
SiftStatus sift_two_pg_relid(bool *flag0, const RelOptInfo *arg0, const RelOptInfo *arg1, void **arg2, uint64 *value0) {
	(*value0) = ((const RelOptInfo *)arg0)->relid;
	(*flag0) = ((const RelOptInfo *)arg1)->reloptkind == RELOPT_BASEREL;
	(*arg2) = ((const RelOptInfo *)arg1)->pathlist;
	return SIFT_STATUS_OK;
}
SiftStatus sift_two_pg_cost(double *cost0, const Path *arg0) {
	(*cost0) = ((const Path *)arg0)->total_cost;
	return SIFT_STATUS_OK;
}
SiftStatus sift_two_pg_targets(const Plan *arg0, void **arg1) {
	(*arg1) = ((const Plan *)arg0)->targetlist;
	return SIFT_STATUS_OK;
}
SiftStatus sift_two_pg_parallel(bool *flag0, PlannerInfo *arg0, Node *arg1, Node *arg2, RelOptInfo *arg3, Node *arg4, SiftErrBuf *err) { SIFT_LEAF_TRY(
		(*flag0) = ((PlannerInfo *)arg0)->glob->parallelModeOK &&
				   is_parallel_safe((PlannerInfo *)arg0, (Node *)arg1) &&
				   is_parallel_safe((PlannerInfo *)arg0, (Node *)arg2) &&
				   is_parallel_safe((PlannerInfo *)arg0, (Node *)((RelOptInfo *)arg3)->reltarget->exprs) &&
				   is_parallel_safe((PlannerInfo *)arg0, (Node *)arg4);
	); }

SiftStatus sift_two_pg_safe(bool *flag0, PlannerInfo *arg0, void *arg1, void *arg2, void *arg3, SiftErrBuf *err) { SIFT_LEAF_TRY((*flag0) = is_parallel_safe((PlannerInfo *)arg0, (Node *)list_make3(arg1, arg2, arg3))); }
SiftStatus sift_two_pg_replace(Node *arg0, TwoPlan *arg1, void **arg2, SiftErrBuf *err) { SIFT_LEAF_TRY((*arg2) = two_phvs_m((Node *)arg0, (TwoPlan *)arg1)); }
SiftStatus sift_two_pg_tle(PlannerInfo *arg0, const Var *arg1, void **arg2, SiftErrBuf *err) { SIFT_LEAF_TRY(
		(*arg2) =
			get_tle_by_resno(((PlannerInfo *)arg0)->parse->targetList, ((const Var *)arg1)->varattno)
				? get_tle_by_resno(((PlannerInfo *)arg0)->parse->targetList, ((const Var *)arg1)->varattno)
					  ->expr
				: NULL;
	); }

SiftStatus sift_two_pg_append_list(PlannerInfo *arg0, void **arg1) {
	(*arg1) = ((PlannerInfo *)arg0)->append_rel_list;
	return SIFT_STATUS_OK;
}
SiftStatus sift_two_pg_grouping(bool *flag0, bool *flag1, bool *flag2, PlannerInfo *arg0, void **arg1) {
	{
		(*flag0) = ((PlannerInfo *)arg0)->parse->groupingSets != NIL;
		(*flag1) = ((PlannerInfo *)arg0)->parse->sortClause != NIL;
		(*flag2) = ((PlannerInfo *)arg0)->parse->groupClause != NIL;
		(*arg1) = ((PlannerInfo *)arg0)->processed_groupClause;
	}
	return SIFT_STATUS_OK;
}
SiftStatus sift_two_pg_sort(bool *flag0, const SortGroupClause *arg0, uint64 *value0) {
	(*value0) = ((const SortGroupClause *)arg0)->sortop;
	(*flag0) = ((const SortGroupClause *)arg0)->nulls_first;
	return SIFT_STATUS_OK;
}
SiftStatus sift_two_pg_grouping_sets(PlannerInfo *arg0, void **arg1) {
	(*arg1) = ((PlannerInfo *)arg0)->parse->groupingSets;
	return SIFT_STATUS_OK;
}
SiftStatus sift_two_pg_dim(int64 index1, void **arg0, void *arg1, void *arg2, void *arg3, void *arg4, void *arg5, uint64 value0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		(*arg0) = list_make5(makeInteger((int)index1), (*arg0), arg1, arg2,
							 list_make4(arg3, arg4, arg5, (void *)(uintptr_t)value0));
	); }

SiftStatus sift_two_pg_rows(bool *flag0, bool *flag1, double *cost0, double *cost1, const Path *arg0, const RelOptInfo *arg1, const CustomPath *arg2) {
	{
		(*cost0) = ((const Path *)arg0)->rows;
		(*cost1) = ((const RelOptInfo *)arg1)->rows;
		(*flag0) = ((const Path *)arg0)->parallel_safe;
		(*flag1) = arg2 && ((const CustomPath *)arg2)->path.parallel_aware;
	}
	return SIFT_STATUS_OK;
}
SiftStatus sift_two_pg_costs(bool *flag0, double *cost0, double *cost1, const Path *arg0) {
	{
		(*cost0) = ((const Path *)arg0)->total_cost;
		(*cost1) = ((const Path *)arg0)->rows;
		(*flag0) = ((const Path *)arg0)->parallel_safe;
	}
	return SIFT_STATUS_OK;
}
SiftStatus sift_two_pg_eligible(bool *flag0, PlannerInfo *arg0, RelOptInfo *arg1, GroupPathExtraData *arg3, void **arg4) {
	(*flag0) = ((PlannerInfo *)arg0)->parse->hasAggs && !IS_DUMMY_REL((RelOptInfo *)arg1);
	(*arg4) = arg3 ? (void *)((GroupPathExtraData *)arg3)->havingQual : NULL;
	return SIFT_STATUS_OK;
}
SiftStatus sift_two_pg_private(PlannerInfo *arg0, CustomPath *arg1, void **arg2, SiftErrBuf *err) { SIFT_LEAF_TRY(
		sift_agg_arm_used(((PlannerInfo *)arg0)->query_level, SIFT_AGG_ARM_TWO_LEVEL);
		(*arg2) = ((CustomPath *)arg1)->custom_private;
	); }

typedef struct PwtScopeUsage {
	BufferUsage buffer;
	WalUsage	wal;
} PwtScopeUsage;

void sift_pwt_log(int level, const char *message) { elog(level, "%s", message); }

void sift_pwt_error(int code, const char *message, const char *detail, const char *hint) {
	ereport(ERROR,
			(errcode(code == 1 ? ERRCODE_IO_ERROR :
					 code == 2 ? ERRCODE_CONNECTION_FAILURE :
					 code == 3 ? ERRCODE_NUMERIC_VALUE_OUT_OF_RANGE : ERRCODE_PROGRAM_LIMIT_EXCEEDED),
			 errmsg("%s", message),
			 detail ? errdetail("%s", detail) : 0,
			 hint ? errhint("%s", hint) : 0));
}

void sift_pwt_invariant(const char *message) { SIFT_INVARIANT(false, "%s", message); }

void sift_pwt_chunk(ParallelContext *ctx, Size bytes) { shm_toc_estimate_chunk(&ctx->estimator, bytes); }

void sift_pwt_keys(ParallelContext *ctx, int count) { shm_toc_estimate_keys(&ctx->estimator, count); }

Size sift_pwt_usage_size(void) { return sizeof(PwtScopeUsage); }

void sift_pwt_end(PwtScopeUsage *usage) { InstrEndParallelQuery(&usage[ParallelWorkerNumber].buffer, &usage[ParallelWorkerNumber].wal); }

void sift_pwt_accum(PwtScopeUsage *usage, Size worker) { InstrAccumParallelQuery(&usage[worker].buffer, &usage[worker].wal); }

void sift_pwt_type(Oid oid, int flags, FmgrInfo *info, MemoryContext ctx, bool equality, uint64 *r) {
	TypeCacheEntry *te = lookup_type_cache(oid, flags);

	r[0] = te->cmp_proc;
	r[1] = te->eq_opr;
	r[2] = te->lt_opr;
	r[3] = te->gt_opr;
	r[4] = SIFT_U64_PTR(&te->cmp_proc_finfo);
	r[5] = SIFT_U64_PTR(&te->hash_proc_finfo);
	if (info)
		fmgr_info_copy(info, equality ? &te->eq_opr_finfo : &te->cmp_proc_finfo, ctx);
}

Datum
sift_pwt_bytes(const void *data, Size len)
{
	bytea *b = palloc(VARHDRSZ + len);

	SET_VARSIZE(b, VARHDRSZ + len);
	if (len > 0)
		memcpy(VARDATA(b), data, len);
	return PointerGetDatum(b);
}

void sift_pwt_unpack(Datum value, uint64 *r) {
	const bytea *b = DatumGetByteaPP(value);

	r[0] = SIFT_U64_PTR(VARDATA_ANY(b));
	r[1] = VARSIZE_ANY_EXHDR(b);
}

void sift_pwt_copy(TupleTableSlot *slot, TupleTableSlot *source) { ExecCopySlot(slot, source); }

MinimalTuple sift_pwt_minimal(TupleTableSlot *slot) { return ExecCopySlotMinimalTuple(slot); }

void sift_pwt_attribute(TupleTableSlot *slot, int att, uint64 *r) {
	bool isnull = false;

	r[0] = slot_getattr(slot, att, &isnull);
	r[1] = isnull;
}

void sift_pwt_deform(TupleTableSlot *slot) { slot_getallattrs(slot); }

bool sift_pwt_fetch(Relation heap, TupleTableSlot *slot, uint64 address, Snapshot snap) {
	ItemPointerData tid;

	sift_f2_tid_set(&tid, address);
	return table_tuple_fetch_row_version(heap, &tid, snap, slot);
}

bool sift_pwt_index_fetch(IndexFetchTableData *scan, TupleTableSlot *slot, uint64 address, Snapshot snap) {
	ItemPointerData tid;
	bool again = false, dead = false;

	sift_f2_tid_set(&tid, address);
	return table_index_fetch_tuple(scan, &tid, snap, slot, &again, &dead);
}

void sift_pwt_release(TupleTableSlot *slot, Buffer *buffer) {
	if (BufferIsValid(*buffer)) {
		ExecClearTuple(slot);
		ReleaseBuffer(*buffer);
		*buffer = InvalidBuffer;
	}
}

bool sift_pwt_buffer_fetch(Relation heap, TupleTableSlot *slot, uint64 address, Snapshot snap, Buffer *buffer, BlockNumber *current) {
	ItemPointerData tid;
	BlockNumber block;
	OffsetNumber off;
	Page page;
	HeapTuple tuple = &((BufferHeapTupleTableSlot *) slot)->base.tupdata;
	bool visible = false;

	sift_f2_tid_set(&tid, address);
	block = ItemPointerGetBlockNumber(&tid);
	off = ItemPointerGetOffsetNumber(&tid);
	if (block != *current) {
		ExecClearTuple(slot);
		*buffer = ReleaseAndReadBuffer(*buffer, heap, block);
		*current = block;
	}
	LockBuffer(*buffer, BUFFER_LOCK_SHARE);
	page = BufferGetPage(*buffer);
	if (off >= FirstOffsetNumber && off <= PageGetMaxOffsetNumber(page) && ItemIdIsNormal(PageGetItemId(page, off))) {
		ItemId item = PageGetItemId(page, off);

		tuple->t_self = tid;
		tuple->t_tableOid = RelationGetRelid(heap);
		tuple->t_data = (HeapTupleHeader) PageGetItem(page, item);
		tuple->t_len = ItemIdGetLength(item);
		visible = HeapTupleSatisfiesVisibility(tuple, snap, *buffer);
	}
	LockBuffer(*buffer, BUFFER_LOCK_UNLOCK);
	if (visible)
		ExecStoreBufferHeapTuple(tuple, slot, *buffer);
	return visible;
}

void sift_pwt_statistic(Oid relid, int att, uint64 *r) {
	HeapTuple tuple = SearchSysCache3(STATRELATTINH, ObjectIdGetDatum(relid), Int16GetDatum((AttrNumber) att), BoolGetDatum(false));

	r[0] = HeapTupleIsValid(tuple);
	if (HeapTupleIsValid(tuple)) {
		double nd = ((Form_pg_statistic) GETSTRUCT(tuple))->stadistinct;

		memcpy(r + 1, &nd, sizeof(nd));
		ReleaseSysCache(tuple);
	}
}

int sift_pwt_index_att(Oid indexid, int att) {
	HeapTuple tuple = SearchSysCache1(INDEXRELID, ObjectIdGetDatum(indexid));
	int result = 0;

	if (HeapTupleIsValid(tuple)) {
		Form_pg_index index = (Form_pg_index) GETSTRUCT(tuple);

		if (att >= 1 && att <= index->indnatts)
			result = index->indkey.values[att - 1];
		ReleaseSysCache(tuple);
	}
	return result;
}

bool sift_pwt_combinable(Aggref *agg) {
	HeapTuple tuple = SearchSysCache1(AGGFNOID, ObjectIdGetDatum(agg->aggfnoid));
	Form_pg_aggregate form;
	Oid args[FUNC_MAX_ARGS], trans;
	bool ok;

	SIFT_INVARIANT(HeapTupleIsValid(tuple), "cache lookup failed for aggregate %u", agg->aggfnoid);
	form = (Form_pg_aggregate) GETSTRUCT(tuple);
	trans = resolve_aggregate_transtype(agg->aggfnoid, form->aggtranstype, args, get_aggregate_argtypes(agg, args));
	ok = OidIsValid(form->aggcombinefn) &&
		(trans != INTERNALOID || (OidIsValid(form->aggserialfn) && OidIsValid(form->aggdeserialfn)));
	ReleaseSysCache(tuple);
	return ok;
}

void sift_pwt_search(ScanKey key, int att, ArrayType *array) {
	*key = (ScanKeyData) {
		.sk_flags = SK_SEARCHARRAY,
		.sk_attno = (AttrNumber) att,
		.sk_strategy = BTEqualStrategyNumber,
		.sk_argument = PointerGetDatum(array)
	};
}

void sift_pwt_key_read(IndexRuntimeKeyInfo *keys, int idx, uint64 *r) {
	ScanKey key = keys[idx].scan_key;
	int16 len;
	bool byval;

	get_typlenbyval(exprType((Node *) keys[idx].key_expr->expr), &len, &byval);
	r[0] = key->sk_argument;
	r[1] = (key->sk_flags & SK_ISNULL) != 0;
	r[2] = byval;
	r[3] = (uint64) (int64) len;
}

void sift_pwt_key_set(IndexRuntimeKeyInfo *keys, int idx, Datum value, bool isnull) {
	ScanKey key = keys[idx].scan_key;

	key->sk_argument = value;
	if (isnull)
		key->sk_flags |= SK_ISNULL;
	else
		key->sk_flags &= ~SK_ISNULL;
}

void sift_pwt_rescan(CustomScanState *state) { sift_cscan_rescan(state); }

void sift_pwt_progress(Relation rel, uint64 limit) {
	SiftPhaseInputs inputs = sift_phase_inputs();

	inputs.limit_rows = sift_bound_value(limit);
	inputs.offset_rows = sift_bound_value(0);
	sift_progress_enter(rel, SIFT_PHASE_agg_topn_f2_expand, &inputs);
}

void sift_pwt_finalize(TupleDesc desc) { sift_tupdesc_finalize(desc); }
