/*
 * host_pg/agg_exec_pg_two_level.c - thin SIFT_HOST_TRY PG C-API leaf dispatchers for
 * Two-Level Aggregate (plan & exec) and Core-B Pipe/Prune/Scan/ColScan.
 */
/* check-memory: allow-allocs statement/planner/scan leaf primitives only */
#include "postgres.h"
#include "access/table.h"
#include "catalog/pg_aggregate_d.h"
#include "executor/nodeIndexscan.h"
#include "optimizer/appendinfo.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
#include "optimizer/pathnode.h"
#include "optimizer/planmain.h"
#include "optimizer/restrictinfo.h"
#include "parser/parsetree.h"
#include "partitioning/partdesc.h"
#include "partitioning/partprune.h"
#include "rewrite/rewriteManip.h"
#include "utils/datum.h"
#include "utils/partcache.h"
#include "utils/selfuncs.h"
#include "utils/spccache.h"
#include "utils/typcache.h"

#include "agg/col_scan.h"
#include "agg/cost/card.h"
#include "agg/cscan.h"
#include "agg/exec/int.h"
#include "agg/join/join.h"
#include "agg/plan/ast.h"
#include "agg/plan/join.h"
#include "agg/safety.h"
#include "agg/scope/route.h"
#include "agg/sip_int.h"
#include "agg/source_rel.h"
#include "agg/two/exec_int.h"
#include "agg/two/plan_int.h"
#include "agg/two/two.h"
#include "agg/unnest/cells_two.h"
#include "agg/unnest/jsonb.h"
#include "core/steps.h"
#include "host_pg/ffi_pg.h"

#undef SIFT_OUT2
#undef SIFT_OUT3
#undef SIFT_OUT4
#define SIFT_OUT2(o, a, b) ((o)[0] = (a), (void) ((o)[1] = (b)))
#define SIFT_OUT3(o, a, b, c) ((o)[0] = (a), (o)[1] = (b), (void) ((o)[2] = (c)))
#define SIFT_OUT4(o, a, b, c, d) ((o)[0] = (a), (o)[1] = (b), (o)[2] = (c), (void) ((o)[3] = (d)))
typedef struct TgvIo {
	void	   *p[6];
	int64		i[6];
	uint64		u[6];
	double		f[2];
	bool		b[6];
} TgvIo;
typedef struct SiftCoreBArgs {
	void	   *p0, *p1, *p2, *p3, *p4;
	int64		i0, i1;
	uint64		u0, u1, u2;
	double		d0, d1;
	bool		b0, b1;
} SiftCoreBArgs;
typedef struct TgvPairElemMap {
	int			ncols, map[SIFT_AGG_XELEM_COLS];
	bool		ok;
} TgvPairElemMap;
typedef struct CTwoDisjointCell {
	int64		int_val;
	const uint8 *text_ptr;
	uint32		text_len, typid;
	uint8		kind;
	bool		bool_val;
	uint8		_pad[6];
} CTwoDisjointCell;
typedef struct TgvDimVarCtx {
	int			ndims, *offs, outer_dim;
	Relids	   *rels;
	List	  **tlists;
	bool		earlier_inner;
} TgvDimVarCtx;
typedef struct PruneLevel {
	const PartitionedRelPruneInfo *pi;
	PartitionKey key;
	PartitionDesc desc;
	List	   *steps;
	PartitionPruneContext cx;
	bool		reinit_exprs;
} PruneLevel;
typedef struct PruneKeepCx {
	MemoryContext prune_cxt, scratch, old;
	Const	   *slot;
	Datum	   *values;
	bool	   *nulls;
	int			n;
	Bitmapset  *keep;
} PruneKeepCx;
typedef struct SipEmitReq {
	AttrNumber *attnos;
	Datum	   *fvals;
	bool	   *fnull;
	int		   *slots;
	SiftAggInCol *cols;
	uint64	   *fetches;
	int			nattrs;
} SipEmitReq;
typedef struct RsCScanState {
	CustomScanState css;
	void	   *rs;
} RsCScanState;

extern TupleTableSlot *sift_tgv_two_next(ScanState *ss);
extern void *sift_tgv_two_state_tail(void *st);
extern SiftStatus sift_tgv_two_op(uint32 op, TgvIo *io, SiftErrBuf *err);
extern SiftStatus sift_cb_prune_op(uint32 op, SiftCoreBArgs *a, SiftErrBuf *err);
extern SiftStatus sift_cb_scan_op(uint32 op, SiftCoreBArgs *a, SiftErrBuf *err);

void *sift_tgv_two_state_tail(void *st) { return (void *) &((TwoState *) st)->spec; }

/* ---- 1. Two-Level Plan & Exec Helpers ---- */
static bool two_has_phv_w(Node *n, void *cx) { return n != NULL && (IsA(n, PlaceHolderVar) || expression_tree_walker(n, two_has_phv_w, cx)); }
static Node *two_strip_nulling_m(Node *n, void *cx) {
	if (!n)
		return NULL;
	if (IsA(n, RelabelType))
		return two_strip_nulling_m((Node *) ((RelabelType *) n)->arg, cx);
	if (IsA(n, Var)) {
		Var		   *v = copyObject((Var *) n);
		return (v->varnullingrels = NULL), (Node *) v;
	}
	if (IsA(n, PlaceHolderVar)) {
		PlaceHolderVar *p = copyObject((PlaceHolderVar *) n);
		return (p->phnullingrels = NULL), (p->phexpr = (Expr *) two_strip_nulling_m((Node *) p->phexpr, cx)), (Node *) p;
	}
	return expression_tree_mutator(n, two_strip_nulling_m, cx);
}
static bool two_expr_all_side0_c(const TwoPlan *t, Node *e) {
	foreach_node(Var, v, pull_var_clause(e, PVC_RECURSE_AGGREGATES | PVC_RECURSE_WINDOWFUNCS | PVC_RECURSE_PLACEHOLDERS))
		if (v->varlevelsup != 0 || v->varattno <= 0 || v->varno != t->srti)
			return false;
	return true;
}
static Node *two_phvs_m(Node *n, TwoPlan *t) {
	const PlaceHolderVar *p = (const PlaceHolderVar *) n;
	if (!n)
		return NULL;
	if (IsA(n, PlaceHolderVar) && (!bms_overlap(p->phnullingrels, t->root->outer_join_rels) || (agg_node_null_on_null((Node *) p->phexpr) && two_expr_all_side0_c(t, (Node *) p->phexpr))))
		return two_phvs_m((Node *) p->phexpr, t);
	return expression_tree_mutator(n, two_phvs_m, t);
}
static Node *tgv_dim_vars_m(Node *n, TgvDimVarCtx *ctx) {
	const Var  *vn;
	if (!n)
		return NULL;
	if (IsA(n, Var) && (vn = (const Var *) n)->varlevelsup == 0 && vn->varattno > 0) {
		for (int d = 0; d < ctx->ndims; d++) {
			if (!bms_is_member(vn->varno, ctx->rels[d]))
				continue;
			foreach_node(TargetEntry, te, ctx->tlists[d]) {
				const Node *e = (const Node *) te->expr;
				while (IsA(e, PlaceHolderVar))
					e = (const Node *) ((const PlaceHolderVar *) e)->phexpr;
				if (IsA(e, Var) && ((const Var *) e)->varno == vn->varno && ((const Var *) e)->varattno == vn->varattno) {
					uint32		nv = ctx->outer_dim < 0 || d == ctx->outer_dim ? OUTER_VAR : (ctx->earlier_inner && d < ctx->outer_dim ? INNER_VAR : 0);
					if (nv) {
						Var		   *v = copyObject((Var *) vn);
						return (v->varno = nv), (v->varattno = (int16) ((d == ctx->outer_dim ? 0 : ctx->offs[d]) + te->resno)), (v->varnullingrels = NULL), (Node *) v;
					}
				}
			}
		}
	}
	return expression_tree_mutator(n, tgv_dim_vars_m, ctx);
}
static const Var *tgv_row_col(Node *e) {
	while (IsA(e, RelabelType) || (IsA(e, PlaceHolderVar) && bms_is_empty(((PlaceHolderVar *) e)->phnullingrels)))
		e = IsA(e, RelabelType) ? (Node *) ((RelabelType *) e)->arg : (Node *) ((PlaceHolderVar *) e)->phexpr;
	return IsA(e, Var) && ((const Var *) e)->varlevelsup == 0 && ((const Var *) e)->varattno > 0 && bms_is_empty(((const Var *) e)->varnullingrels) ? (const Var *) e : NULL;
}
static bool tgv_var_notnull(const RelOptInfo *rel, const Var *v) {
	NullTest   *nn;
	if (bms_is_member(v->varattno, rel->notnullattnums))
		return true;
	nn = makeNode(NullTest), nn->arg = (Expr *) unconstify(Var *, v), nn->nulltesttype = IS_NOT_NULL;
	return predicate_implied_by(list_make1(nn), rel->baserestrictinfo, false);
}
static List *tgv_qlist(Node *q) { return !q ? NIL : IsA(q, List) ? list_copy((List *) q) : list_copy(make_ands_implicit((Expr *) q)); }
static void tgv_collect_uncond(const Node *jt, List **out) {
	if (!jt || IsA(jt, RangeTblRef))
		return;
	if (IsA(jt, FromExpr)) {
		*out = list_concat(*out, tgv_qlist(((const FromExpr *) jt)->quals));
		foreach_ptr(Node, it, ((const FromExpr *) jt)->fromlist)
			tgv_collect_uncond(it, out);
	} else if (IsA(jt, JoinExpr)) {
		const JoinExpr *je = (const JoinExpr *) jt;
		if (je->jointype == JOIN_INNER)
			*out = list_concat(*out, tgv_qlist(je->quals)), tgv_collect_uncond(je->larg, out), tgv_collect_uncond(je->rarg, out);
		else if (je->jointype == JOIN_LEFT)
			tgv_collect_uncond(je->larg, out);
	}
}
static bool tgv_qual_nn(const Node *q, const Node *norm) {
	while (q && IsA(q, RelabelType))
		q = (const Node *) ((const RelabelType *) q)->arg;
	if (!q)
		return false;
	if (IsA(q, NullTest))
		return !((const NullTest *) q)->argisrow && ((const NullTest *) q)->nulltesttype == IS_NOT_NULL && equal(two_strip_nulling_m((Node *) ((const NullTest *) q)->arg, NULL), norm);
	if (is_notclause((Node *) q)) {
		const Node *in = (const Node *) get_notclausearg((Expr *) q);
		while (in && IsA(in, RelabelType))
			in = (const Node *) ((const RelabelType *) in)->arg;
		return in && IsA(in, NullTest) && !((const NullTest *) in)->argisrow && ((const NullTest *) in)->nulltesttype == IS_NULL && equal(two_strip_nulling_m((Node *) ((const NullTest *) in)->arg, NULL), norm);
	}
	if (IsA(q, OpExpr) && op_strict(((const OpExpr *) q)->opno))
		foreach_ptr(Node, arg, ((const OpExpr *) q)->args)
			if (equal(two_strip_nulling_m(arg, NULL), norm))
				return true;
	return IsA(q, ScalarArrayOpExpr) && ((const ScalarArrayOpExpr *) q)->useOr && list_length(((const ScalarArrayOpExpr *) q)->args) == 2 && op_strict(((const ScalarArrayOpExpr *) q)->opno) && equal(two_strip_nulling_m(linitial(((const ScalarArrayOpExpr *) q)->args), NULL), norm);
}
static bool tgv_expr_nn(PlannerInfo *sub, Node *e) {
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
	if (IsA(s, Var)) {
		const Var  *v = (const Var *) s;
		if (v->varlevelsup == 0 && v->varattno > 0 && bms_is_empty(v->varnullingrels) && v->varno >= 1 && v->varno < sub->simple_rel_array_size) {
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
static bool tgv_same_pe(const Node *a, Index ra, const Node *b, Index rb) {
	Node	   *m;
	if (a == b)
		return true;
	if (!a || !b)
		return false;
	if (ra == rb)
		return equal(a, b);
	return (m = copyObject(unconstify(Node *, a))), ChangeVarNodes(m, ra, rb, 0), equal(m, b);
}
static bool tgv_same_dim_plan(EState *es, const Plan *a, const Plan *b) {
	if (a == b)
		return true;
	if (!a || !b || nodeTag(a) != nodeTag(b))
		return false;
	if (IsA(a, CteScan))
		return ((const CteScan *) a)->ctePlanId == ((const CteScan *) b)->ctePlanId && tgv_same_pe((const Node *) a->qual, ((const Scan *) a)->scanrelid, (const Node *) b->qual, ((const Scan *) b)->scanrelid);
	if (IsA(a, SeqScan) || IsA(a, IndexScan) || IsA(a, IndexOnlyScan) || IsA(a, BitmapHeapScan) || IsA(a, BitmapIndexScan)) {
		const Scan *sa = (const Scan *) a, *sb = (const Scan *) b;
		if (rt_fetch(sa->scanrelid, es->es_range_table)->relid != rt_fetch(sb->scanrelid, es->es_range_table)->relid)
			return false;
		if (!IsA(a, BitmapIndexScan) && !tgv_same_pe((const Node *) a->qual, sa->scanrelid, (const Node *) b->qual, sb->scanrelid))
			return false;
		return IsA(a, IndexScan) ? (((const IndexScan *) a)->indexid == ((const IndexScan *) b)->indexid && tgv_same_pe((const Node *) ((const IndexScan *) a)->indexqual, sa->scanrelid, (const Node *) ((const IndexScan *) b)->indexqual, sb->scanrelid)) : IsA(a, IndexOnlyScan) ? (((const IndexOnlyScan *) a)->indexid == ((const IndexOnlyScan *) b)->indexid && tgv_same_pe((const Node *) ((const IndexOnlyScan *) a)->indexqual, sa->scanrelid, (const Node *) ((const IndexOnlyScan *) b)->indexqual, sb->scanrelid)) : IsA(a, BitmapHeapScan) ? (tgv_same_pe((const Node *) ((const BitmapHeapScan *) a)->bitmapqualorig, sa->scanrelid, (const Node *) ((const BitmapHeapScan *) b)->bitmapqualorig, sb->scanrelid) && tgv_same_dim_plan(es, a->lefttree, b->lefttree)) : IsA(a, BitmapIndexScan) ? (((const BitmapIndexScan *) a)->indexid == ((const BitmapIndexScan *) b)->indexid && tgv_same_pe((const Node *) ((const BitmapIndexScan *) a)->indexqual, sa->scanrelid, (const Node *) ((const BitmapIndexScan *) b)->indexqual, sb->scanrelid)) : true;
	}
	if (IsA(a, SubqueryScan))
		return tgv_same_pe((const Node *) a->qual, ((const Scan *) a)->scanrelid, (const Node *) b->qual, ((const Scan *) b)->scanrelid) && tgv_same_dim_plan(es, ((const SubqueryScan *) a)->subplan, ((const SubqueryScan *) b)->subplan);
	if (IsA(a, ValuesScan))
		return tgv_same_pe((const Node *) ((const ValuesScan *) a)->values_lists, ((const Scan *) a)->scanrelid, (const Node *) ((const ValuesScan *) b)->values_lists, ((const Scan *) b)->scanrelid) && tgv_same_pe((const Node *) a->qual, ((const Scan *) a)->scanrelid, (const Node *) b->qual, ((const Scan *) b)->scanrelid);
	if (IsA(a, Result))
		return !a->qual && !b->qual && equal(((const Result *) a)->resconstantqual, ((const Result *) b)->resconstantqual) && tgv_same_dim_plan(es, a->lefttree, b->lefttree);
	if (IsA(a, Agg) || IsA(a, Sort) || IsA(a, Unique) || IsA(a, Material) || IsA(a, Limit) || IsA(a, Hash))
		return !a->qual && !b->qual && tgv_same_dim_plan(es, a->lefttree, b->lefttree);
	if (IsA(a, HashJoin) || IsA(a, NestLoop) || IsA(a, MergeJoin))
		return !a->qual && !b->qual && tgv_same_dim_plan(es, a->lefttree, b->lefttree) && tgv_same_dim_plan(es, a->righttree, b->righttree);
	if (IsA(a, Append)) {
		const Append *aa = (const Append *) a, *ab = (const Append *) b;
		if (a->qual || b->qual || list_length(aa->appendplans) != list_length(ab->appendplans))
			return false;
		for (int i = 0; i < list_length(aa->appendplans); i++)
			if (!tgv_same_dim_plan(es, list_nth(aa->appendplans, i), list_nth(ab->appendplans, i)))
				return false;
		return true;
	}
	return false;
}
static Node *tgv_remap_elem_m(Node *n, TgvPairElemMap *m) {
	if (!n)
		return NULL;
	if (IsA(n, Var)) {
		Var		   *v = (Var *) copyObject(n);
		if (v->varno == INDEX_VAR && v->varattno >= SIFT_AGG_ELEM_VATT && v->varattno < SIFT_AGG_ELEM_VATT + SIFT_AGG_XELEM_COLS) {
			const int	c = v->varattno - SIFT_AGG_ELEM_VATT;
			if (c < 0 || c >= m->ncols || m->map[c] < 0)
				return (m->ok = false), (Node *) v;
			v->varattno = (AttrNumber) (SIFT_AGG_ELEM_VATT + m->map[c]);
		}
		return (Node *) v;
	}
	return expression_tree_mutator(n, tgv_remap_elem_m, m);
}
static bool tgv_pair_key_eq(const SiftAggSpec *s0, const SiftAggSpec *s1, const SiftTwoExtPlan *p0, const SiftTwoExtPlan *p1, const SiftTwoKeyPlan *k0, const SiftTwoKeyPlan *k1, const TgvPairElemMap *m) {
	return k0->kind != k1->kind ? false : k0->kind == STWO_KEY_CONST ? equal(p0->consts[k0->idx], p1->consts[k1->idx]) : k0->kind == STWO_KEY_ELEM ? (k0->idx >= 0 && k0->idx < m->ncols && m->map[k0->idx] == k1->idx) : k0->kind == STWO_KEY_ATTR ? (k0->idx >= 0 && k0->idx < s0->nkeys && k1->idx >= 0 && k1->idx < s1->nkeys && s0->key[k0->idx].src == s1->key[k1->idx].src && s0->key[k0->idx].attno == s1->key[k1->idx].attno) : k0->kind == STWO_KEY_JEXPR ? (k0->idx < list_length(s0->ext->jexpr) && k1->idx < list_length(s1->ext->jexpr) && equal(list_nth(s0->ext->jexpr, k0->idx), list_nth(s1->ext->jexpr, k1->idx))) : (k0->idx == k1->idx && k0->dim == k1->dim && k0->pay == k1->pay);
}
static bool tgv_two_recheck(ScanState *ss pg_attribute_unused(), TupleTableSlot *slot pg_attribute_unused()) { return true; }

/* ---- 2. Two-Level Plan Dispatcher (ops 1..5, 8, 10:14..16) ---- */
static void tgv_two_plan_dispatch(uint32 op, int s, TgvIo *io) {
	uint32		code = (op << 6) | (uint32) s;
	if (op <= 4) {
		if (op == 4) {
			Oid			rhs_eq = InvalidOid;
			io->b[0] = get_compatible_hash_operators((Oid) io->u[0], NULL, &rhs_eq) && rhs_eq == lookup_type_cache((Oid) io->u[1], TYPECACHE_EQ_OPR)->eq_opr;
		} else
			(void) (code == ((3 << 6) | 4) ? (io->p[1] = two_strip_nulling_m((Node *) io->p[0], NULL), 0) : code == ((3 << 6) | 6) ? (io->b[0] = io->p[0] && IsA(io->p[0], Var), io->b[0] ? (SIFT_OUT2(io->i + 1, ((const Var *) io->p[0])->varlevelsup, ((const Var *) io->p[0])->varattno), io->u[0] = ((const Var *) io->p[0])->varno, io->p[1] = ((const Var *) io->p[0])->varnullingrels, 0) : 0) : code == ((3 << 6) | 7) ? (SIFT_OUT2(io->b, two_has_phv_w((Node *) io->p[0], NULL), !contain_agg_clause((Node *) io->p[0]) && !contain_subplans((Node *) io->p[0]) && !agg_node_has_exec_param((Node *) io->p[0]) && !contain_volatile_functions((Node *) io->p[0]) && !contain_window_function((Node *) io->p[0])), 0) : code == ((3 << 6) | 9) ? (io->b[0] = !two_has_phv_w((Node *) io->p[0], NULL) && agg_node_alone((Node *) io->p[0]) && !contain_agg_clause((Node *) io->p[0]) && !contain_window_function((Node *) io->p[0])) : code == ((3 << 6) | 10) ? (io->b[0] = IsA(io->p[0], Const) && !((const Const *) io->p[0])->constisnull) : code == ((3 << 6) | 12) ? (io->i[1] = IsA(io->p[0], Aggref) ? 1 : IsA(io->p[0], GroupingFunc) ? 2 : 0, 0) : (io->p[1] = ((const TargetEntry *) io->p[0])->expr, 0));
		return;
	}
	if (op == 5) {
		if (s == 0) {
			Node	   *c = (Node *) ((const RestrictInfo *) io->p[0])->clause;
			bool		ns = is_notclause(c) && IsA(get_notclausearg((Expr *) c), DistinctExpr);
			const OpExpr *oe = ns ? (const OpExpr *) get_notclausearg((Expr *) c) : IsA(c, OpExpr) ? (const OpExpr *) c : NULL;
			io->b[0] = oe && list_length(oe->args) == 2 && agg_node_alone(c) && op_hashjoinable(oe->opno, exprType(linitial(oe->args)));
			if (io->b[0])
				io->b[1] = ns, SIFT_OUT2(io->u, oe->opno, oe->inputcollid), SIFT_OUT2(io->p + 1, linitial(oe->args), lsecond(oe->args));
		} else if (s == 1) {
			const Path *p = (const Path *) io->p[0];
			const RelOptInfo *trel = (const RelOptInfo *) io->p[1];
			while (IsA(p, ProjectionPath))
				p = ((const ProjectionPath *) p)->subpath;
			if (p->parent == trel)
				io->i[1] = 1;
			else if (IsA(p, CustomPath) || IsA(p, NestPath) || IsA(p, MergePath) || IsA(p, HashPath)) {
				JoinType	jt = JOIN_INNER;
				List	   *rl = NIL;
				const Path *o = NULL, *in = NULL;
				if (IsA(p, CustomPath)) {
					if (!sift_agg_join_path_info((const CustomPath *) p, &jt, &rl))
						return;
					o = linitial(((const CustomPath *) p)->custom_paths), in = lsecond(((const CustomPath *) p)->custom_paths);
				} else
					jt = ((const JoinPath *) p)->jointype, rl = ((const JoinPath *) p)->joinrestrictinfo, o = ((const JoinPath *) p)->outerjoinpath, in = ((const JoinPath *) p)->innerjoinpath;
				io->i[1] = 2, SIFT_OUT3(io->p + 2, unconstify(Path *, o), unconstify(Path *, in), rl), SIFT_OUT2(io->b, bms_is_subset(trel->relids, o->parent->relids), bms_is_subset(trel->relids, in->parent->relids));
				io->u[0] = jt == JOIN_INNER ? 0 : jt == JOIN_LEFT ? 1 : jt == JOIN_RIGHT ? 2 : jt == JOIN_SEMI ? 3 :
#if PG_VERSION_NUM >= 180000
					jt == JOIN_RIGHT_SEMI ? 4 :
#endif
					jt == JOIN_ANTI ? 5 : jt == JOIN_RIGHT_ANTI ? 6 : 7;
			}
		} else if (s == 2) {
			const Path *dp = (const Path *) io->p[0], *ap = (const Path *) io->p[1];
			io->p[3] = dp->parent;
			while (dp && (IsA(dp, ProjectionPath) || IsA(dp, MaterialPath) || IsA(dp, SortPath)))
				dp = IsA(dp, ProjectionPath) ? ((const ProjectionPath *) dp)->subpath : IsA(dp, MaterialPath) ? ((const MaterialPath *) dp)->subpath : ((const SortPath *) dp)->subpath;
			while (IsA(ap, ProjectionPath))
				ap = ((const ProjectionPath *) ap)->subpath;
			SIFT_OUT2(io->b, dp && IsA(dp, UniquePath), ap->parent == (const RelOptInfo *) io->p[2]);
		} else if (s == 14) {
			PlannerInfo *sub = (PlannerInfo *) io->p[0];
			const Query *q = sub->parse;
			List	   *grps = NIL, *best = NIL;
			foreach_node(SortGroupClause, sgc, q->groupClause)
				grps = lappend(grps, get_sortgroupclause_expr(sgc, q->targetList));
			for (int i = 1; i < sub->simple_rel_array_size; i++) {
				const RelOptInfo *rel = sub->simple_rel_array[i];
				if (!rel || rel->reloptkind != RELOPT_BASEREL)
					continue;
				foreach_node(IndexOptInfo, ix, rel->indexlist) {
					List	   *id = NIL;
					const bool	nnd = sift_index_nulls_not_distinct(ix);
					if (!ix->unique || !ix->immediate || ix->hypothetical || (ix->indpred && !ix->predOK))
						continue;
					for (int k = 0; k < ix->nkeycolumns; k++) {
						const AttrNumber att = ix->indexkeys[k];
						Node	   *key = NULL;
						if (att <= 0) {
							id = NIL;
							break;
						}
						foreach_ptr(Node, e, grps) {
							const Var  *v = tgv_row_col(e);
							if (v && v->varno == rel->relid && v->varattno == att && v->varcollid == ix->indexcollations[k]) {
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
			io->p[1] = best;
		} else if (s == 16) {
			const Node *sn = (const Node *) io->p[1];
			CTwoDisjointCell *cell = (CTwoDisjointCell *) io->p[2];
			*cell = (CTwoDisjointCell) {0};
			while (sn && IsA(sn, RelabelType))
				sn = (const Node *) ((const RelabelType *) sn)->arg;
			if (sn && IsA(sn, Const)) {
				const Const *c = (const Const *) sn;
				cell->typid = c->consttype;
				if (c->constisnull)
					cell->kind = 1;
				else if (c->consttype == INT2OID || c->consttype == INT4OID || c->consttype == INT8OID)
					cell->kind = 3, cell->int_val = c->consttype == INT2OID ? DatumGetInt16(c->constvalue) : c->consttype == INT4OID ? DatumGetInt32(c->constvalue) : DatumGetInt64(c->constvalue);
				else if (c->consttype == BOOLOID)
					cell->kind = 4, cell->bool_val = DatumGetBool(c->constvalue);
				else if (c->consttype == TEXTOID || c->consttype == VARCHAROID) {
					struct varlena *x = pg_detoast_datum_packed((struct varlena *) DatumGetPointer(c->constvalue));
					cell->kind = 5, cell->text_ptr = (const uint8 *) VARDATA_ANY(x), cell->text_len = (uint32) VARSIZE_ANY_EXHDR(x);
					if ((Pointer) x != DatumGetPointer(c->constvalue))
						io->p[3] = x;
				}
			} else if (tgv_expr_nn((PlannerInfo *) io->p[0], (Node *) io->p[1]))
				cell->kind = 2;
		} else if (s == 19) {
			RelOptInfo *rel = (RelOptInfo *) io->p[0];
			io->b[0] = rel->subroot && !IS_DUMMY_REL(rel) && !rel->lateral_relids;
			if (io->b[0]) {
				const Query *q = rel->subroot->parse;
				const bool	oz = q->limitOffset && IsA(q->limitOffset, Const) && !((const Const *) q->limitOffset)->constisnull && DatumGetInt64(((const Const *) q->limitOffset)->constvalue) == 0;
				Path	   *bs = NULL, *ba = NULL;
				io->p[1] = rel->subroot;
				io->u[0] = (q->groupClause ? 1 : 0) | (q->hasAggs ? 2 : 0) | (q->groupingSets ? 4 : 0) | (q->distinctClause ? 8 : 0) | (q->hasWindowFuncs ? 16 : 0) | (q->hasTargetSRFs ? 32 : 0) | (q->setOperations ? 64 : 0) | (q->limitCount ? 128 : 0) | (oz ? 256 : 0) | (q->sortClause ? 512 : 0);
				foreach_ptr(Path, p, fetch_upper_rel(rel->subroot, UPPERREL_FINAL, NULL)->pathlist) {
					const Path *w = p;
					if (p->param_info || p->parallel_aware)
						continue;
					while (w && (IsA(w, ProjectionPath) || IsA(w, LimitPath) || IsA(w, SortPath) || IsA(w, IncrementalSortPath)))
						w = IsA(w, ProjectionPath) ? ((const ProjectionPath *) w)->subpath : IsA(w, LimitPath) ? ((const LimitPath *) w)->subpath : IsA(w, SortPath) ? ((const SortPath *) w)->subpath : ((const IncrementalSortPath *) w)->spath.subpath;
					if (IsA(w, CustomPath) && ((const CustomPath *) w)->methods == sift_agg_group_methods()) {
						if (!bs || p->total_cost < bs->total_cost)
							bs = p;
					} else if (!ba || p->total_cost < ba->total_cost)
						ba = p;
				}
				io->p[2] = bs ? bs : ba, io->b[1] = bs != NULL;
			}
		} else if (s == 23) {
			PlannerInfo *r = (PlannerInfo *) io->p[0];
			const AppendRelInfo *ai = (const AppendRelInfo *) io->p[1];
			List	   *pvars = (List *) io->p[2], *cv = NIL;
			io->b[0] = ai->parent_relid == (Index) io->u[0];
			if (io->b[0]) {
				bool		ok = ai->child_relid >= 1 && ai->child_relid < (Index) r->simple_rel_array_size;
				const RangeTblEntry *cr = ok ? planner_rt_fetch(ai->child_relid, r) : NULL;
				RelOptInfo *ch = ok ? r->simple_rel_array[ai->child_relid] : NULL;
				ok = ok && cr->rtekind == RTE_SUBQUERY && ch && !IS_DUMMY_REL(ch) && !ch->lateral_relids;
				if (ok && !pvars) {
					ok = list_length(ai->translated_vars) >= (int) io->i[1];
					for (int c = 1; ok && c <= (int) io->i[1]; c++) {
						Node	   *tv = list_nth(ai->translated_vars, c - 1);
						ok = IsA(tv, Var) && ((const Var *) tv)->varno == ai->child_relid && ((const Var *) tv)->varattno > 0, cv = lappend(cv, tv);
					}
				} else if (ok)
					foreach_ptr(Var, pv, pvars) {
						Node	   *tv = (pv->varattno >= 1 && pv->varattno <= list_length(ai->translated_vars)) ? list_nth(ai->translated_vars, pv->varattno - 1) : NULL;
						if (!tv || !IsA(tv, Var) || ((const Var *) tv)->varno != ai->child_relid || ((const Var *) tv)->varattno <= 0) {
							ok = false;
							break;
						}
						cv = lappend(cv, tv);
					}
				SIFT_OUT2(io->b + 1, ok, ok && cr->inh), io->u[1] = ai->child_relid, SIFT_OUT2(io->p + 3, ch, cv);
			}
		} else if (s == 24) {
			const RangeTblEntry *rte = planner_rt_fetch((Index) io->u[0], (PlannerInfo *) io->p[0]);
			const int	nc = list_length(rte->eref->colnames);
			io->i[1] = nc, io->b[0] = rte->inh;
			if (!rte->inh) {
				List	   *tl = ((RelOptInfo *) io->p[1])->subroot->parse->targetList, *vs = NIL;
				for (int c = 1; c <= nc; c++) {
					const TargetEntry *te = get_tle_by_resno(tl, c);
					vs = lappend(vs, makeVar((Index) io->u[0], c, exprType((Node *) te->expr), exprTypmod((Node *) te->expr), exprCollation((Node *) te->expr), 0));
				}
				io->p[2] = vs;
			}
		} else if (s == 35) {
			CustomPath *best = (CustomPath *) io->p[0];
			CustomScan *cs = makeNode(CustomScan);
			List	   *rest = (List *) io->p[5];
			cs->scan.plan.targetlist = (List *) io->p[1], cs->flags = best->flags, cs->custom_scan_tlist = lsecond(best->custom_private), cs->custom_plans = (List *) io->p[2];
			cs->custom_private = lappend(lappend(lappend(lappend(list_make5(linitial(best->custom_private), io->p[3], linitial(rest), lsecond(rest), io->p[4]), lfourth(rest)), list_nth(rest, 4)), list_nth(rest, 5)), list_nth(rest, 6));
			cs->scan.plan.qual = lthird(best->custom_private), cs->methods = &sift_agg_two_plan_methods, io->p[0] = &cs->scan.plan;
		} else if (s == 11) {
			TgvDimVarCtx ctx = {(int) io->i[1], (int *) io->p[3], (int) io->i[2], (Relids *) io->p[1], (List **) io->p[2], io->b[0]};
			io->p[4] = tgv_dim_vars_m((Node *) io->p[0], &ctx);
		} else if (s == 15) {
			PlannerInfo *sub = (PlannerInfo *) io->p[0];
			const Var  *v = tgv_row_col((Node *) io->p[1]);
			const RelOptInfo *rel = (v && v->varno >= 1 && v->varno < sub->simple_rel_array_size) ? sub->simple_rel_array[v->varno] : NULL;
			io->b[0] = rel && rel->reloptkind == RELOPT_BASEREL && tgv_var_notnull(rel, v);
		} else if (s == 7) {
			PlannerInfo *r = (PlannerInfo *) io->p[0];
			RelOptInfo *rel = find_base_rel(r, (int) io->i[1]);
			const RangeTblEntry *rte = planner_rt_fetch((int) io->i[1], r);
			io->p[1] = rel, io->b[0] = rel->reloptkind == RELOPT_BASEREL && rte->rtekind == RTE_SUBQUERY && !rel->lateral_relids && !IS_DUMMY_REL(rel) && (rte->inh || rte->subquery->hasAggs || rte->subquery->groupClause != NIL);
		} else
			(void) (s == 3 ? (io->b[0] = ((const RestrictInfo *) io->p[0])->is_pushed_down, io->p[1] = ((const RestrictInfo *) io->p[0])->clause, 0) : s == 6 ? (io->i[1] = ((RelOptInfo *) io->p[1])->reloptkind == RELOPT_BASEREL ? 1 : ((RelOptInfo *) io->p[1])->reloptkind == RELOPT_JOINREL ? 2 : 0, io->i[1] == 1 ? (io->b[0] = planner_rt_fetch(((RelOptInfo *) io->p[1])->relid, (PlannerInfo *) io->p[0])->rtekind == RTE_SUBQUERY && !((RelOptInfo *) io->p[1])->lateral_relids && !IS_DUMMY_REL((RelOptInfo *) io->p[1])) : io->i[1] == 2 ? (io->p[2] = sift_agg_plan_base_relids((PlannerInfo *) io->p[0], (RelOptInfo *) io->p[1]), 0) : 0) : s == 8 ? (io->u[0] = ((const RelOptInfo *) io->p[0])->relid, io->b[0] = ((const RelOptInfo *) io->p[1])->reloptkind == RELOPT_BASEREL, io->p[2] = ((const RelOptInfo *) io->p[1])->pathlist, 0) : s == 9 ? (io->f[0] = ((const Path *) io->p[0])->total_cost, 0) : s == 10 ? (io->p[1] = ((const Plan *) io->p[0])->targetlist, 0) : s == 12 ? (io->b[0] = ((PlannerInfo *) io->p[0])->glob->parallelModeOK && is_parallel_safe((PlannerInfo *) io->p[0], (Node *) io->p[1]) && is_parallel_safe((PlannerInfo *) io->p[0], (Node *) io->p[2]) && is_parallel_safe((PlannerInfo *) io->p[0], (Node *) ((RelOptInfo *) io->p[3])->reltarget->exprs) && is_parallel_safe((PlannerInfo *) io->p[0], (Node *) io->p[4])) : s == 13 ? (io->b[0] = is_parallel_safe((PlannerInfo *) io->p[0], (Node *) list_make3(io->p[1], io->p[2], io->p[3]))) : s == 18 ? (io->p[2] = two_phvs_m((Node *) io->p[0], (TwoPlan *) io->p[1]), 0) : s == 20 ? (io->p[2] = get_tle_by_resno(((PlannerInfo *) io->p[0])->parse->targetList, ((const Var *) io->p[1])->varattno) ? get_tle_by_resno(((PlannerInfo *) io->p[0])->parse->targetList, ((const Var *) io->p[1])->varattno)->expr : NULL, 0) : s == 22 ? (io->p[1] = ((PlannerInfo *) io->p[0])->append_rel_list, 0) : s == 25 ? (SIFT_OUT3(io->b, ((PlannerInfo *) io->p[0])->parse->groupingSets != NIL, ((PlannerInfo *) io->p[0])->parse->sortClause != NIL, ((PlannerInfo *) io->p[0])->parse->groupClause != NIL), io->p[1] = ((PlannerInfo *) io->p[0])->processed_groupClause, 0) : s == 26 ? (io->u[0] = ((const SortGroupClause *) io->p[0])->sortop, io->b[0] = ((const SortGroupClause *) io->p[0])->nulls_first) : s == 28 ? (io->p[1] = ((PlannerInfo *) io->p[0])->parse->groupingSets, 0) : s == 29 ? (io->p[0] = list_make5(makeInteger((int) io->i[1]), io->p[0], io->p[1], io->p[2], list_make4(io->p[3], io->p[4], io->p[5], (void *) (uintptr_t) io->u[0])), 0) : s == 30 ? (SIFT_OUT2(io->f, ((const Path *) io->p[0])->rows, ((const RelOptInfo *) io->p[1])->rows), SIFT_OUT2(io->b, ((const Path *) io->p[0])->parallel_safe, io->p[2] && ((const CustomPath *) io->p[2])->path.parallel_aware), 0) : s == 31 ? (SIFT_OUT2(io->f, ((const Path *) io->p[0])->total_cost, ((const Path *) io->p[0])->rows), io->b[0] = ((const Path *) io->p[0])->parallel_safe) : s == 32 ? (io->b[0] = ((PlannerInfo *) io->p[0])->parse->hasAggs && !IS_DUMMY_REL((RelOptInfo *) io->p[1]), io->p[4] = io->p[3] ? (void *) ((GroupPathExtraData *) io->p[3])->havingQual : NULL, 0) : (sift_agg_arm_used(((PlannerInfo *) io->p[0])->query_level, SIFT_AGG_ARM_TWO_LEVEL), io->p[2] = ((CustomPath *) io->p[1])->custom_private, 0));
	}
}

/* ---- 3. Two-Level Exec Dispatcher (ops 6, 9, 10:1..9, 11, 12) ---- */
static void tgv_two_exec_dispatch(uint32 op, int s, TgvIo *io) {
	if (op == 6) {
		if (s == 17) {
			CustomScanState *css = (CustomScanState *) io->p[1];
			SubqueryScanState *sub = (SubqueryScanState *) io->p[2];
			TupleTableSlot *is = css->ss.ss_ScanTupleSlot;
			ExecClearTuple(is);
			io->b[0] = sift_agg_group_next((SiftAggGroup *) io->p[0], is->tts_values, is->tts_isnull);
			if (io->b[0]) {
				TupleTableSlot *mid = ExecStoreVirtualTuple(is);
				if (css->ss.ps.ps_ProjInfo)
					ResetExprContext(css->ss.ps.ps_ExprContext), css->ss.ps.ps_ExprContext->ecxt_scantuple = mid, mid = ExecProject(css->ss.ps.ps_ProjInfo);
				if (sub && sub->ss.ps.ps_ProjInfo)
					ResetExprContext(sub->ss.ps.ps_ExprContext), sub->ss.ps.ps_ExprContext->ecxt_scantuple = mid, mid = ExecProject(sub->ss.ps.ps_ProjInfo);
				io->p[3] = mid;
			}
		} else if (s == 22) {
			TwoState   *st_p = (TwoState *) io->p[0];
			SiftTwoExtPlan *pl = (SiftTwoExtPlan *) io->p[1];
			SiftAggSpec *os = sift_two_fold_outer_spec(st_p->spec, pl, io->b[0], st_p->gcx);
			pl->bail_no_cube = io->b[1], SIFT_OUT2(io->p + 3, os, sift_two_fold_new(os, st_p->inputs, st_p->fold_cx, st_p->gcx, (TupleDesc) io->p[2]));
		} else
			(void) (s == 0 ? (ResetExprContext((ExprContext *) io->p[1]), ((ExprContext *) io->p[1])->ecxt_scantuple = (TupleTableSlot *) io->p[2], ((ExprContext *) io->p[1])->ecxt_outertuple = (TupleTableSlot *) io->p[3], io->b[0] = ExecQual((ExprState *) io->p[0], (ExprContext *) io->p[1])) : s == 2 ? (io->p[1] = ExecStoreAllNullTuple(MakeSingleTupleTableSlot(ExecGetResultType((PlanState *) io->p[0]), &TTSOpsVirtual)), 0) : s == 4 ? (io->p[1] = ExecProcNode((PlanState *) io->p[0]), io->b[0] = !TupIsNull((TupleTableSlot *) io->p[1])) : s == 6 ? (sift_two_hash_join_spilled((TwoHash *) io->p[0], io->p[1] ? ExecGetResultType((PlanState *) io->p[1]) : NULL, (SiftTwoPairFn) io->p[2], io->p[3]), 0) : (((ExprContext *) io->p[0])->ecxt_outertuple = ((ExprContext *) io->p[0])->ecxt_innertuple = (TupleTableSlot *) io->p[1], sift_two_hash_probe((TwoHash *) io->p[2], (TupleTableSlot *) io->p[3]), 0));
	} else if (op == 9) {
		if (s == 2) {
			const SiftAggState *a = (const SiftAggState *) io->p[0], *b = (const SiftAggState *) io->p[1];
			const SiftAggScanSrc *sa = a->nsources == 1 ? &a->sources[0] : NULL, *sb = b->nsources == 1 ? &b->sources[0] : NULL;
			io->b[0] = sa && sb;
			if (io->b[0]) {
				const SiftAggScopeRoute *ra = a->spec->route, *rb = b->spec->route;
				bool		sk_eq = sa->nkeys == sb->nkeys;
				for (int i = 0; sk_eq && i < sa->nkeys; i++) {
					const ScanKeyData *ka = &sa->keys[i], *kb = &sb->keys[i];
					if (ka->sk_flags != kb->sk_flags || ka->sk_attno != kb->sk_attno || ka->sk_strategy != kb->sk_strategy || ka->sk_subtype != kb->sk_subtype || ka->sk_collation != kb->sk_collation || ka->sk_func.fn_oid != kb->sk_func.fn_oid)
						sk_eq = false;
					else if (!(ka->sk_flags & SK_ISNULL)) {
						if (ka->sk_flags & SK_SEARCHARRAY)
							sk_eq = datumIsEqual(ka->sk_argument, kb->sk_argument, false, -1);
						else if (OidIsValid(ka->sk_subtype)) {
							int16		tl;
							bool		bv;
							get_typlenbyval(ka->sk_subtype, &tl, &bv), sk_eq = datumIsEqual(ka->sk_argument, kb->sk_argument, bv, tl);
						} else
							sk_eq = ka->sk_argument == kb->sk_argument;
					}
				}
				SIFT_OUT4(io->i + 1, a->nsources, b->nsources, sa->spec->ext ? sa->spec->ext->elem.group_leaf : -1, sb->spec->ext ? sb->spec->ext->elem.group_leaf : -1), io->i[5] = (int64) (uintptr_t) a->css.ss.ps.state;
				SIFT_OUT4(io->u, (a->star ? 1 : 0) | (b->star ? 2 : 0) | (a->spec->marker ? 4 : 0) | (b->spec->marker ? 8 : 0) | (ra ? 16 : 0) | (rb ? 32 : 0) | (ra && !ra->keys ? 64 : 0) | (rb && !rb->keys ? 128 : 0) | (ra && rb && sift_agg_scope_route_same(ra, rb) ? 256 : 0) | (ra && ra->next ? 512 : 0) | (rb && rb->next ? 1024 : 0) | (ra && ra->once ? 2048 : 0) | (rb && rb->once ? 4096 : 0) | (sa->ops && sa->ops->jsonb && sa->ops->jsonb->unnest_two_level_multi ? 8192 : 0) | (sa->router ? 16384 : 0) | (sb->router ? 32768 : 0) | (sa->spec->ext ? 65536 : 0) | (sb->spec->ext ? 131072 : 0), (uint64) (ra ? (uint32) ra->summary_oid : 0) | ((uint64) (rb ? (uint32) rb->summary_oid : 0) << 32), (uint64) (ra ? ra->ord : 0) | ((uint64) (rb ? rb->ord : 0) << 32), (uint64) (sa->index ? (uint32) RelationGetRelid(sa->index) : 0) | ((uint64) (sb->index ? (uint32) RelationGetRelid(sb->index) : 0) << 32));
				SIFT_OUT2(io->u + 4, (uint64) (uint32) RelationGetRelid(sa->heap) | ((uint64) (uint32) RelationGetRelid(sb->heap) << 32), (uint64) (sa->spec->ext ? (uint32) sa->spec->ext->elem.fn : 0) | ((uint64) (sb->spec->ext ? (uint32) sb->spec->ext->elem.fn : 0) << 32));
				SIFT_OUT4(io->p + 2, a->spec->ext, b->spec->ext, ((const CustomScan *) a->css.ss.ps.plan)->custom_plans, ((const CustomScan *) b->css.ss.ps.plan)->custom_plans);
				io->b[1] = sk_eq && equal(sa->spec->fact_quals, sb->spec->fact_quals) && equal(sa->spec->ext->where, sb->spec->ext->where) && equal(sa->spec->vqual, sb->spec->vqual);
			}
		} else if (s == 4) {
			const SiftTwoExtPlan *p0 = (const SiftTwoExtPlan *) io->p[2], *p1 = (const SiftTwoExtPlan *) io->p[3];
			uint64	   *m0 = (uint64 *) io->p[4], *m1 = (uint64 *) io->p[5];
			io->b[0] = p0->base.rewrite_dist_id && p0->base.rewrite_dist_id == p1->base.rewrite_dist_id;
			if (io->b[0]) {
				const SiftAggExt *x0 = ((const SiftAggState *) io->p[0])->sources[0].spec->ext, *x1 = ((const SiftAggState *) io->p[1])->sources[0].spec->ext;
				SIFT_OUT3(io->u, p0->base.rewrite_dist_id, SIFT_U64_PTR(x0->elem.col_leaf), SIFT_U64_PTR(x1->elem.col_leaf)), SIFT_OUT2(io->i + 1, x0->elem.ncols, x1->elem.ncols);
				SIFT_OUT4(m0, p0->mapped_elem_where_cols, p0->elem_where_cols, p0->elem_notnull_cols, p0->mapped_notnull_elem_mask), m0[4] = p0->mapped_null_elem_mask;
				SIFT_OUT4(m1, p1->mapped_elem_where_cols, p1->elem_where_cols, p1->elem_notnull_cols, p1->mapped_notnull_elem_mask), m1[4] = p1->mapped_null_elem_mask;
			}
		} else if (s == 5) {
			static int	meta_buf[13];
			const SiftAggSpec *os = (const SiftAggSpec *) io->p[0], *s0 = ((const SiftAggState *) io->p[1])->sources[0].spec, *s1 = ((const SiftAggState *) io->p[2])->sources[0].spec;
			const SiftTwoExtPlan *p0 = (const SiftTwoExtPlan *) io->p[3], *p1 = (const SiftTwoExtPlan *) io->p[4];
			TgvPairElemMap m = {.ncols = (int) io->i[1]};
			bool		ok;
			int			nsub = 0;
			memcpy(m.map, io->p[5], sizeof(m.map));
			ok = (!s0->ext->elem_where && !s1->ext->elem_where) || (io->b[0] ? equal(s0->ext->elem_where, s1->ext->elem_where) : ((m.ok = true), equal(tgv_remap_elem_m((Node *) s0->ext->elem_where, &m), s1->ext->elem_where) && m.ok));
			ok = ok && ((!p0->mapped_elem_quals && !p1->mapped_elem_quals) || (io->b[0] ? equal(p0->mapped_elem_quals, p1->mapped_elem_quals) : ((m.ok = true), equal(tgv_remap_elem_m((Node *) p0->mapped_elem_quals, &m), p1->mapped_elem_quals) && m.ok)));
			for (int k = 0; ok && k < os->nkeys; k++)
				if (p0->keys[k].kind == STWO_KEY_ELEM && p0->keys[k].idx == (int) io->i[2] && p1->keys[k].kind == STWO_KEY_CONST && p1->consts[p1->keys[k].idx]->constisnull)
					nsub++;
				else if (!tgv_pair_key_eq(s0, s1, p0, p1, &p0->keys[k], &p1->keys[k], &m))
					ok = false;
			ok = ok && nsub == 1;
			for (int k = 0; ok && k < p0->n_spine_keys; k++)
				ok = tgv_pair_key_eq(s0, s1, p0, p1, &p0->spine_keys[k], &p1->spine_keys[k], &m);
			io->b[1] = ok;
			if (ok) {
				int			tmp[13] = {p0->mapped_raw_leaf, p1->mapped_raw_leaf, p0->dead_left_dim, p1->dead_left_dim, p0->mapping_entity_dim, p1->mapping_entity_dim, p0->n_spine_keys, p1->n_spine_keys, p0->month_date_rcol, p1->month_date_rcol, p0->month_iv_pay, p1->month_iv_pay, (int) lengthof(p0->lookup_group_pay)};
				memcpy(meta_buf, tmp, sizeof(tmp)), memcpy((void *) (uintptr_t) io->u[0], p0->lookup_group_pay, sizeof(p0->lookup_group_pay)), memcpy((void *) (uintptr_t) io->u[1], p1->lookup_group_pay, sizeof(p1->lookup_group_pay)), io->p[0] = meta_buf;
				SIFT_OUT4(io->u + 2, (uint64) p0->lookup_dims | ((uint64) p1->lookup_dims << 32), p0->elem_where_cols | p0->mapped_elem_where_cols | p0->mapped_null_elem_mask | p0->mapped_notnull_elem_mask, (p0->has_month ? 1 : 0) | (p1->has_month ? 2 : 0) | (p0->month_shifted ? 4 : 0) | (p1->month_shifted ? 8 : 0), (uint64) (uint32) p0->month_unit | ((uint64) (uint32) p1->month_unit << 32));
			}
		} else if (s == 8) {
			TwoState   *st_p = (TwoState *) io->p[0];
			SubqueryScanState *sub = (SubqueryScanState *) io->p[2];
			CustomScanState *css = (CustomScanState *) io->p[3];
			SiftAggState *ist = (SiftAggState *) css;
			SiftTwoExtPlan *pl = (SiftTwoExtPlan *) (uintptr_t) io->u[0];
			bool		ok = true;
			for (int k = 0; ok && k < ist->nsources; k++)
				ok = ist->sources[k].ops && ist->sources[k].ops->jsonb && ist->sources[k].ops->jsonb->unnest_two_level && ist->sources[k].ops->jsonb->two_lookup_distinct_ok && ist->sources[k].ops->jsonb->two_gran_set_new;
			ok = ok && sift_agg_two_ext_plan_f2(st_p->spec, st_p->inputs, ist->spec, sub ? sub->ss.ps.plan->targetlist : NIL, css->ss.ps.plan->targetlist, (int) io->i[2], sift_two_unused_left_dim(ist->spec->ext, css->custom_ps), true, true, (List *) io->p[4], (List *) io->p[5], pl);
			if (ok) {
				pl->dead_lookup.dim_states = css->custom_ps;
				if (pl->mapped_raw_leaf >= 0)
					sift_two_bind_dead_lookup_plan(&ist->spec->ext->dim[pl->dead_left_dim], list_nth(css->custom_ps, pl->dead_left_dim), ist->nsources == 1 ? &ist->sources[0] : NULL, &pl->dead_lookup, st_p->gcx);
				if (pl->njexpr > 0 && !st_p->jexpr_cache[(int) io->i[1]])
					st_p->jexpr_cache[(int) io->i[1]] = MemoryContextAllocZero(((EState *) io->p[1])->es_query_cxt, pl->njexpr * sizeof(*st_p->jexpr_cache[(int) io->i[1]]));
				pl->jexpr_cache = st_p->jexpr_cache[(int) io->i[1]];
			}
			io->b[0] = ok;
		} else
			(void) (s == 0 ? (SIFT_OUT2(io->u, ((const SiftTwoExtPlan *) io->p[0])[(int) io->i[1]].keys[(int) io->i[3]].kind, ((const SiftTwoExtPlan *) io->p[0])[(int) io->i[2]].keys[(int) io->i[3]].kind), SIFT_OUT2(io->i + 4, ((const SiftTwoExtPlan *) io->p[0])[(int) io->i[1]].keys[(int) io->i[3]].idx, ((const SiftTwoExtPlan *) io->p[0])[(int) io->i[2]].keys[(int) io->i[3]].idx), SIFT_OUT2(io->b, ((const SiftTwoExtPlan *) io->p[0])[(int) io->i[1]].keys[(int) io->i[3]].kind == STWO_KEY_CONST && ((const SiftTwoExtPlan *) io->p[0])[(int) io->i[1]].consts[((const SiftTwoExtPlan *) io->p[0])[(int) io->i[1]].keys[(int) io->i[3]].idx]->constisnull, ((const SiftTwoExtPlan *) io->p[0])[(int) io->i[2]].keys[(int) io->i[3]].kind == STWO_KEY_CONST && ((const SiftTwoExtPlan *) io->p[0])[(int) io->i[2]].consts[((const SiftTwoExtPlan *) io->p[0])[(int) io->i[2]].keys[(int) io->i[3]].idx]->constisnull), 0) : s == 1 ? (io->b[0] = tgv_same_dim_plan((EState *) io->p[0], list_nth((const List *) io->p[1], (int) io->i[1]), list_nth((const List *) io->p[2], (int) io->i[2]))) : s == 3 ? (io->b[0] = ((SiftAggState *) io->p[1])->nsources == 1 && ((SiftAggState *) io->p[1])->sources[0].ops->jsonb->unnest_two_level_multi, (io->b[0] && ((SiftAggState *) io->p[1])->sources[0].nrt > 0) ? (ExecIndexEvalRuntimeKeys(((CustomScanState *) io->p[0])->ss.ps.ps_ExprContext, ((SiftAggState *) io->p[1])->sources[0].rtkeys, ((SiftAggState *) io->p[1])->sources[0].nrt), 0) : 0) : s == 6 ? (SIFT_OUT2(io->u, ((const SiftTwoExtPlan *) io->p[0])->base.agg[(int) io->i[1]].src, ((const SiftTwoExtPlan *) io->p[1])->base.agg[(int) io->i[1]].src), SIFT_OUT3(io->b, ((const SiftTwoExtPlan *) io->p[0])->base.agg[(int) io->i[1]].has_bin, ((const SiftTwoExtPlan *) io->p[1])->base.agg[(int) io->i[1]].has_bin, memcmp(&((const SiftTwoExtPlan *) io->p[0])->base.agg[(int) io->i[1]].bin, &((const SiftTwoExtPlan *) io->p[1])->base.agg[(int) io->i[1]].bin, sizeof(((const SiftTwoExtPlan *) io->p[0])->base.agg[(int) io->i[1]].bin)) == 0), SIFT_OUT2(io->i + 2, ((const SiftTwoExtPlan *) io->p[0])->base.agg[(int) io->i[1]].ecol, ((const SiftTwoExtPlan *) io->p[1])->base.agg[(int) io->i[1]].ecol), 0) : s == 9 ? (io->u[0] = sizeof(SiftTwoExtPlan)) : s == 10 ? (io->u[0] = ((const SiftTwoExtPlan *) io->p[0])->base.rewrite_dist_id) : s == 11 ? (((SiftTwoExtPlan *) io->p[1])->pair_disjoint_ecol = (int) io->i[1], ((SiftTwoExtPlan *) io->p[1])->pair_rollup_ok = io->b[0], ((SiftTwoExtPlan *) io->p[1])->pair_ok_grans = ((SiftTwoExtPlan *) io->p[2])->pair_check_grans = ((SiftAggState *) io->p[0])->sources[0].ops->jsonb->two_gran_set_new((MemoryContext) io->p[3]), 0) : s == 12 ? (((SiftTwoExtPlan *) io->p[2])->data_bailed = (bool *) io->p[3], io->b[1] = io->b[0] && sift_two_arm_star_open((SiftAggState *) io->p[1], (SiftTwoExtPlan *) io->p[2]), io->b[1] ? (sift_two_bind_plan_hash((const TwoState *) io->p[0], (int) io->i[1], (TwoHash *) io->p[4], (SiftTwoExtPlan *) io->p[2]), 0) : 0) : (((SiftTwoExtPlan *) io->p[0])->bail_no_cube = io->b[0]));
	} else if (op == 10 && s < 10) {
		if (s == 1) {
			const Aggref *a = (const Aggref *) io->p[0];
			Aggref		pl = *a;
			SiftAggKind k = 0;
			pl.aggfilter = NULL, io->i[1] = list_length(a->args);
			SIFT_OUT3(io->b, a->agglevelsup == 0, a->agglevelsup == 0 && sift_agg_agg_kind(&pl, &k), io->i[1] == 1 && IsA(linitial_node(TargetEntry, a->args)->expr, RowExpr)), SIFT_OUT2(io->u, a->aggtype, k);
		} else if (s == 3) {
			const Aggref *a = (const Aggref *) io->p[0];
			SiftAggKind k = (SiftAggKind) io->u[0];
			Expr	   *arg = k == SAGG_COUNT_STAR ? (Expr *) makeBoolConst(true, false) : linitial_node(TargetEntry, a->args)->expr;
			io->p[1] = !a->aggfilter ? (Node *) (k == SAGG_COUNT_STAR ? NULL : arg) : sift_agg_case_when((Node *) a->aggfilter, (Node *) arg), io->u[0] = (a->aggfilter && k == SAGG_COUNT_STAR) ? SAGG_COUNT : k;
		} else if (s == 5) {
			TwoPlan    *t = (TwoPlan *) io->p[0];
			Aggref	   *a = (Aggref *) io->p[1];
			SiftAggCall *g = (SiftAggCall *) io->p[2];
			Expr	   *arg = (Expr *) io->p[3];
			io->b[0] = a->aggsplit == AGGSPLIT_SIMPLE && (!a->aggdistinct || list_length(a->aggdistinct) == 1);
			if (io->b[0]) {
				Aggref	   *ref = copyObject(a);
				g->kind = SAGG_GEN_PG, ref->aggfilter = NULL, linitial_node(TargetEntry, ref->args)->expr = (Expr *) makeVar(1, g->arg.attno, exprType((Node *) arg), exprTypmod((Node *) arg), exprCollation((Node *) arg), 0);
				t->spec->genref = lappend(t->spec->genref, ref), record_plan_function_dependency(t->root, a->aggfnoid), t->spec->agg[t->spec->naggs++] = *g;
			}
		} else
			SIFT_OUT4(io->b, get_func_namespace(((const Aggref *) io->p[0])->aggfnoid) == PG_CATALOG_NAMESPACE, ((const Aggref *) io->p[0])->aggorder != NIL, ((const Aggref *) io->p[0])->aggkind == AGGKIND_NORMAL, ((const Aggref *) io->p[0])->aggvariadic), io->b[4] = ((const Aggref *) io->p[0])->aggdistinct != NIL, io->p[1] = get_func_name(((const Aggref *) io->p[0])->aggfnoid);
	} else if (op == 12) {
		TwoState   *st_p = (TwoState *) io->p[0];
		if (s == 1) {
			EState	   *es = (EState *) io->p[1];
			const CustomScan *cs = (const CustomScan *) st_p->css.ss.ps.plan;
			List	   *dp = (List *) list_nth(cs->custom_private, 4);
			int			narms;
			st_p->spec = sift_agg_spec_unpack(linitial(cs->custom_private), es->es_param_list_info), st_p->inputs = copyObject(lsecond(cs->custom_private)), st_p->labels = lthird(cs->custom_private), st_p->sort = lfourth(cs->custom_private), st_p->dims = dp ? copyObject(linitial(dp)) : NIL, st_p->ndims = list_length(st_p->dims), st_p->id_attno = list_length(cs->custom_private) >= 6 ? intVal(list_nth(cs->custom_private, 5)) : 0, st_p->arm_id_attnos = list_length(cs->custom_private) >= 8 ? (List *) list_nth(cs->custom_private, 7) : NIL;
			foreach_int(a, (List *) list_nth(cs->custom_private, 6))
				st_p->disjoint_arms = bms_add_member(st_p->disjoint_arms, a);
			if (list_length(cs->custom_private) >= 9)
				foreach_int(a, (List *) list_nth(cs->custom_private, 8))
					st_p->stored_arms = bms_add_member(st_p->stored_arms, a);
			fix_opfuncids((Node *) st_p->inputs);
			if (dp) {
				Node	   *post = copyObject(lsecond(dp));
				st_p->dim_kind = palloc_array(int, st_p->ndims);
				foreach_node(List, dm, st_p->dims)
					fix_opfuncids(lsecond(dm)), fix_opfuncids(lthird(dm)), fix_opfuncids(lfourth((List *) lfourth(dm))), st_p->dim_kind[foreach_current_index(dm)] = intVal(linitial(dm));
				fix_opfuncids(post), st_p->post = ExecInitQual((List *) post, NULL), st_p->post_cx = CreateExprContext(es), st_p->hash_cx = CreateExprContext(es);
			}
			st_p->fold_cx = CreateExprContext(es);
			if (st_p->sort)
				st_p->sorted_slot = ExecInitExtraTupleSlot(es, st_p->css.ss.ss_ScanTupleSlot->tts_tupleDescriptor, &TTSOpsMinimalTuple);
			narms = list_length(cs->custom_plans) - st_p->ndims, st_p->jexpr_cache = palloc0_array(struct SiftAggPgExpr **, narms);
			foreach_ptr(Plan, arm, cs->custom_plans)
				if (foreach_current_index(arm) >= narms)
					st_p->css.custom_ps = lappend(st_p->css.custom_ps, ExecInitNode(arm, es, (int) io->i[1]));
				else
					st_p->arms = lappend(st_p->arms, ExecInitNode(arm, es, (int) io->i[1]));
		} else if (s == 6) {
			MemoryContext old = CurrentMemoryContext;
			io->p[1] = ExecScan(&st_p->css.ss, sift_tgv_two_next, tgv_two_recheck), MemoryContextSwitchTo(old);
		} else
			s == 0 ? (SIFT_OUT2(io->p + 1, st_p->css.custom_ps, st_p->css.ss.ss_ScanTupleSlot->tts_tupleDescriptor), (void) 0) : (void) (io->p[1] = st_p->css.ss.ps.state);
	} else
		tgv_two_plan_dispatch(op, s, io);
}

SiftStatus sift_tgv_two_op(uint32 op, TgvIo *io, SiftErrBuf *err) {
	SiftStatus	st = SIFT_STATUS_OK;
	SIFT_HOST_TRY(err, st) {
		tgv_two_exec_dispatch(op, (int) io->i[0], io);
	} SIFT_HOST_CATCH();
	return st;
}

/* ---- 4. Core-B Prune and Scan/ColScan Dispatchers ---- */
static bool is_elem_param(const Node *n) { return IsA(n, Param) && ((const Param *) n)->paramkind == PARAM_EXTERN && ((const Param *) n)->paramid == 0; }
static bool uses_elem_param(Node *n, void *ctx) { return n && (is_elem_param(n) || expression_tree_walker(n, uses_elem_param, ctx)); }
static bool exec_value_w(Node *n, void *ctx) { return n && ((IsA(n, Param) && ((const Param *) n)->paramkind == PARAM_EXEC) || IsA(n, SubPlan) || expression_tree_walker(n, exec_value_w, ctx)); }
static Node *elem_as_const(Node *n, Const *elem) { return !n ? NULL : is_elem_param(n) ? (Node *) elem : expression_tree_mutator(n, elem_as_const, elem); }
static bool part_key_eq(PlannerInfo *root, RelOptInfo *parent, Node *e, Oid opno, Oid collid) {
	for (int r = 1; r < root->simple_rel_array_size; r++) {
		RelOptInfo *rel = root->simple_rel_array[r];
		Node	   *x;
		if (!rel || !rel->part_scheme || (rel != parent && !bms_equal(rel->top_parent_relids, parent->relids)))
			continue;
		x = rel == parent ? e : adjust_appendrel_attrs_multilevel(root, e, rel, parent);
		x = IsA(x, RelabelType) ? (Node *) ((RelabelType *) x)->arg : x;
		for (int i = 0; i < rel->part_scheme->partnatts; i++)
			if (list_member(rel->partexprs[i], x) && (!OidIsValid(rel->part_scheme->partcollation[i]) || rel->part_scheme->partcollation[i] == collid) && get_op_opfamily_strategy(opno, rel->part_scheme->partopfamily[i]) == (rel->part_scheme->strategy == PARTITION_STRATEGY_HASH ? HTEqualStrategyNumber : BTEqualStrategyNumber))
				return true;
	}
	return false;
}
static bool init_step_exprs(PartitionPruneContext *cx, const PartitionPruneStepOp *op, PlanState *ps) {
	ListCell   *e = list_head(op->exprs);
	bool		has_nc = false;
	for (int k = 0; k < cx->partnatts && e; k++) {
		if (bms_is_member(k, op->nullkeys))
			continue;
		if (!IsA(lfirst(e), Const))
			cx->exprstates[PruneCxtStateIdx(cx->partnatts, op->step.step_id, k)] = ExecInitExpr(lfirst(e), ps), has_nc = true;
		e = lnext(op->exprs, e);
	}
	return has_nc;
}
static void match_level(PruneLevel *lv, int j, Bitmapset **keep, MemoryContext scratch) {
	const PartitionedRelPruneInfo *pi = lv[j].pi;
	Bitmapset  *parts = pi->present_parts;
	if (lv[j].desc) {
		MemoryContext old = MemoryContextSwitchTo(scratch);
		parts = get_matching_partitions(&lv[j].cx, lv[j].steps), MemoryContextSwitchTo(old);
	}
	for (int i = -1; (i = bms_next_member(parts, i)) >= 0;)
		if (pi->subplan_map[i] >= 0)
			*keep = bms_add_member(*keep, pi->subplan_map[i]);
		else if (pi->subpart_map[i] >= 0)
			match_level(lv, pi->subpart_map[i], keep, scratch);
}

SiftStatus sift_cb_prune_op(uint32 op, SiftCoreBArgs *a, SiftErrBuf *err) {
	SiftStatus	st;
	SIFT_HOST_TRY(err, st) {
		if (op == 1) {
			RelOptInfo *parent = a->p1;
			List	   *quals = extract_actual_clauses(parent->baserestrictinfo, false), *subpaths = NIL, *ordered;
			a->b0 = enable_partition_pruning && quals != NIL;
			if (a->b0) {
				SIFT_LINEAR_WALK(leaf_w, list_length((List *) a->p2));
				foreach_ptr(RelOptInfo, leaf, (List *) a->p2) {
					Path	   *p = makeNode(Path);
					SIFT_WALK_STEP(leaf_w), p->parent = leaf, subpaths = lappend(subpaths, p);
				}
				ordered = sift_agg_quals_in_order(a->p0, parent->baserestrictinfo), a->p0 = quals, a->p1 = subpaths, a->p2 = ordered, a->i0 = list_length(ordered);
			}
		} else if (op == 2) {
			Expr	   *cl = list_nth(a->p2, (int) a->i0);
			const ScalarArrayOpExpr *sa = IsA(cl, ScalarArrayOpExpr) ? (const ScalarArrayOpExpr *) cl : NULL;
			Expr	   *arr = sa ? lsecond(sa->args) : NULL;
			if (a->p4 == NULL && arr && sa->useOr && !IsA(arr, Const) && !IsA(arr, ArrayExpr) && !contain_var_clause((Node *) arr) && !contain_volatile_functions((Node *) arr) && !exec_value_w((Node *) arr, NULL) && part_key_eq(a->p0, a->p1, linitial(sa->args), sa->opno, sa->inputcollid)) {
				Param	   *p = makeNode(Param);
				*p = (Param) {.xpr.type = T_Param, .paramkind = PARAM_EXTERN, .paramid = 0, .paramtype = get_element_type(getBaseType(exprType((Node *) arr))), .paramtypmod = -1, .paramcollid = exprCollation((Node *) arr), .location = -1};
				a->p4 = arr, cl = make_opclause(sa->opno, BOOLOID, false, linitial(sa->args), (Expr *) p, InvalidOid, sa->inputcollid);
			}
			a->p3 = lappend(a->p3, cl);
		} else if (op == 4) {
			List	   *pi_list = (List *) list_nth(((PartitionPruneInfo *) a->p1)->prune_infos, (int) a->i0);
			SIFT_LINEAR_WALK(pi_w, list_length(pi_list));
			a->b0 = false, a->b1 = false;
			foreach_node(PartitionedRelPruneInfo, pi, pi_list) {
				SIFT_WALK_STEP(pi_w), fix_opfuncids((Node *) pi->initial_pruning_steps), a->p2 = lappend_oid(a->p2, planner_rt_fetch(pi->rtindex, (PlannerInfo *) a->p0)->relid);
				a->b0 |= uses_elem_param((Node *) pi->initial_pruning_steps, NULL), a->b1 |= (pi->initial_pruning_steps != NIL);
			}
		} else if (op == 8) {
			PartitionPruneInfo *pr = a->p0;
			PlanState  *ps = a->p2;
			MemoryContext pcxt = sift_mem_allocset_create(CurrentMemoryContext, "sift part prune"), sc = AllocSetContextCreate(pcxt, "sift part prune step", ALLOCSET_SMALL_SIZES), old = MemoryContextSwitchTo(pcxt);
			PruneKeepCx *kc = palloc0(sizeof(PruneKeepCx));
			kc->prune_cxt = pcxt, kc->scratch = sc, kc->old = old;
			if (a->p1 != NULL) {
				bool		isnull;
				Datum		d = ExecEvalExprSwitchContext(ExecInitExpr(a->p1, ps), ps->ps_ExprContext, &isnull);
				if (!isnull) {
					ArrayType  *arr = DatumGetArrayTypePCopy(d);
					Oid			et = ARR_ELEMTYPE(arr);
					int16		len;
					bool		byval;
					char		align;
					get_typlenbyvalalign(et, &len, &byval, &align), deconstruct_array(arr, et, len, byval, align, &kc->values, &kc->nulls, &kc->n);
					kc->slot = makeConst(et, -1, exprCollation(a->p1), len, 0, true, byval);
				}
			}
			kc->keep = bms_copy(pr->other_subplans), a->p0 = kc, a->i0 = list_length(pr->prune_infos), a->i1 = kc->n, a->b0 = kc->slot != NULL;
		} else if (op == 9) {
			PruneKeepCx *kc = a->p0;
			List	   *levels = list_nth(((PartitionPruneInfo *) a->p1)->prune_infos, (int) a->i0);
			PlanState  *ps = a->p3;
			const int	nlv = list_length(levels);
			PruneLevel *lv = palloc(nlv * sizeof(PruneLevel));
			int			ri = (int) a->i1;
			for (int j = 0; j < nlv; j++, ri++) {
				Relation	r = table_open(list_nth_oid(a->p2, ri), AccessShareLock);
				const PartitionedRelPruneInfo *pi = list_nth(levels, j);
				PartitionDesc desc;
				if (!ps->state->es_partition_directory)
					ps->state->es_partition_directory = CreatePartitionDirectory(ps->state->es_query_cxt, false);
				desc = PartitionDirectoryLookup(ps->state->es_partition_directory, r), lv[j] = (PruneLevel) {.pi = pi, .key = RelationGetPartitionKey(r)};
				if (pi->initial_pruning_steps != NIL && desc->nparts == pi->nparts && memcmp(desc->oids, pi->relid_map, sizeof(Oid) * pi->nparts) == 0)
					lv[j].desc = desc;
				table_close(r, NoLock);
			}
			a->p0 = lv, a->i0 = nlv, a->i1 = ri, a->u0 = bms_num_members(kc->keep);
		} else if (op == 10) {
			PruneKeepCx *kc = a->p0;
			PruneLevel *lv = &((PruneLevel *) a->p1)[(int) a->i0];
			if (lv->desc) {
				const int	nn = list_length(lv->pi->initial_pruning_steps) * lv->key->partnatts;
				lv->steps = kc->slot == NULL ? lv->pi->initial_pruning_steps : (List *) elem_as_const((Node *) lv->pi->initial_pruning_steps, kc->slot);
				lv->cx = (PartitionPruneContext) {lv->key->strategy, lv->key->partnatts, lv->desc->nparts, lv->desc->boundinfo, lv->key->partcollation, lv->key->partsupfunc, palloc0(sizeof(FmgrInfo) * nn), kc->prune_cxt, a->p2, ((PlanState *) a->p2)->ps_ExprContext, palloc0(sizeof(ExprState *) * nn)};
				lv->reinit_exprs = false;
				SIFT_LINEAR_WALK(step_w, list_length(lv->steps));
				foreach_ptr(PartitionPruneStep, step, lv->steps) {
					SIFT_WALK_STEP(step_w);
					if (IsA(step, PartitionPruneStepOp))
						lv->reinit_exprs |= init_step_exprs(&lv->cx, (PartitionPruneStepOp *) step, a->p2);
				}
				if (!a->b0)
					lv->reinit_exprs = false;
			}
		} else if (op == 12) {
			PruneKeepCx *kc = a->p0;
			PruneLevel *lv = a->p1;
			a->b0 = !kc->nulls[(int) a->i0];
			if (a->b0) {
				kc->slot->constisnull = false, kc->slot->constvalue = kc->values[(int) a->i0];
				for (int j = 0; j < (int) a->i1; j++)
					if (lv[j].desc && lv[j].reinit_exprs) {
						SIFT_LINEAR_WALK(re_w, list_length(lv[j].steps));
						MemoryContextSwitchTo(kc->scratch);
						foreach_ptr(PartitionPruneStep, step, lv[j].steps) {
							SIFT_WALK_STEP(re_w);
							if (IsA(step, PartitionPruneStepOp))
								(void) init_step_exprs(&lv[j].cx, (PartitionPruneStepOp *) step, a->p2);
						}
						MemoryContextSwitchTo(kc->prune_cxt);
					}
			}
		} else if (op == 20 || op == 21) {
			PlannerInfo *root = op == 21 ? a->p0 : NULL;
			const List *pinfos = ((const PartitionPruneInfo *) (op == 21 ? a->p1 : a->p0))->prune_infos;
			bool		has_s = false, eq = true;
			SIFT_LINEAR_WALK(lv_w, list_length(pinfos));
			foreach_ptr(List, levels, pinfos) {
				SIFT_LINEAR_WALK(pi_w, list_length(levels));
				SIFT_WALK_STEP(lv_w);
				foreach_node(PartitionedRelPruneInfo, pi, levels) {
					SIFT_WALK_STEP(pi_w);
					has_s |= (pi->initial_pruning_steps != NIL);
					if (op == 21) {
						const StrategyNumber eqs = root->simple_rel_array[pi->rtindex]->part_scheme->strategy == PARTITION_STRATEGY_HASH ? HTEqualStrategyNumber : BTEqualStrategyNumber;
						SIFT_LINEAR_WALK(st_w, list_length(pi->initial_pruning_steps));
						foreach_ptr(PartitionPruneStep, step, pi->initial_pruning_steps) {
							SIFT_WALK_STEP(st_w);
							if (IsA(step, PartitionPruneStepOp) && ((const PartitionPruneStepOp *) step)->opstrategy != eqs)
								eq = false;
						}
					}
				}
			}
			a->b0 = has_s;
			if (op == 21)
				a->b1 = eq, a->d0 = a->p2 != NULL ? estimate_array_length(root, a->p2) : 1.0;
		} else
			(void) (op == 3 ? (a->p0 = sift_make_partition_pruneinfo(a->p0, a->p1, a->p2, a->p3), a->i0 = a->p0 != NULL ? list_length(((PartitionPruneInfo *) a->p0)->prune_infos) : 0, 0) : op == 7 ? (a->b0 = IsA(a->p0, Const) || IsA(a->p0, Param)) : (match_level(a->p1, 0, &((PruneKeepCx *) a->p0)->keep, ((PruneKeepCx *) a->p0)->scratch), MemoryContextReset(((PruneKeepCx *) a->p0)->scratch), a->b0 ? (ResetExprContext(((PlanState *) a->p2)->ps_ExprContext), 0) : 0, a->u0 = bms_num_members(((PruneKeepCx *) a->p0)->keep)));
	} SIFT_HOST_CATCH();
	return st;
}

static bool has_exec_param_w(Node *n, void *ctx) { return n != NULL && ((IsA(n, Param) && ((const Param *) n)->paramkind != PARAM_EXTERN) || expression_tree_walker(n, has_exec_param_w, ctx)); }

SiftStatus sift_cb_scan_op(uint32 op, SiftCoreBArgs *a, SiftErrBuf *err) {
	SiftStatus	st;
	SIFT_HOST_TRY(err, st) {
		if (op == 18) {
			SiftAggState *as = a->p0;
			const CustomScan *plan = (const CustomScan *) as->css.ss.ps.plan;
			if (as->par != NULL || as->spec->ext != NULL) {
				if (as->pg_fallback == NULL)
					as->pg_fallback = ExecInitNode(llast(plan->custom_plans), as->css.ss.ps.state, as->eflags);
				as->fallback = as->pg_fallback;
			} else {
				if (as->css.custom_ps == NIL)
					as->css.custom_ps = list_make1(ExecInitNode(llast(plan->custom_plans), as->css.ss.ps.state, as->eflags));
				as->fallback = linitial(as->css.custom_ps);
			}
		} else if (op == 25) {
			PlanState  *ps = a->p0;
			while (ps != NULL && IsA(ps, SubqueryScanState))
				ps = ((SubqueryScanState *) ps)->subplan;
			if (ps != NULL && IsA(ps, NestLoopState) && outerPlanState(ps) != NULL && IsA(outerPlanState(ps), CustomScanState) && sift_has_agg_spec((const CustomScan *) outerPlanState(ps)->plan))
				((SiftAggState *) outerPlanState(ps))->arm.detached = true;
		} else if (op == 40) {
			PlannerInfo *root = a->p0;
			RelOptInfo *rel = a->p1;
			Bitmapset  *attrs = NULL;
			int			first;
			SIFT_LINEAR_WALK(ri_w, list_length(rel->baserestrictinfo));
			foreach_node(RestrictInfo, r, rel->baserestrictinfo)
				SIFT_WALK_STEP(ri_w), pull_varattnos((Node *) r->clause, rel->relid, &attrs);
			pull_varattnos((Node *) rel->reltarget->exprs, rel->relid, &attrs), first = bms_next_member(attrs, -1);
			a->u0 = (uint64) sift_enable_agg | ((uint64) sift_enable_col_scan << 1) | ((uint64) enable_indexscan << 2) | ((uint64) sift_planning_without_sift_agg << 3) | ((uint64) (((RangeTblEntry *) a->p2)->rtekind == RTE_RELATION) << 4) | ((uint64) (rel->reloptkind == RELOPT_BASEREL) << 5) | ((uint64) (rel->baserestrictinfo != NIL) << 6) | ((uint64) (root->rowMarks != NIL || root->parse->rowMarks != NIL) << 7) | ((uint64) (root->parse->resultRelation == rel->relid) << 8) | ((uint64) (root->parse->hasAggs || root->parse->groupClause != NIL || root->parse->groupingSets != NIL || root->parse->distinctClause != NIL) << 9) | ((uint64) sift_agg_base_rel_ok(root, rel) << 10) | ((uint64) (first >= 0 && first < -FirstLowInvalidHeapAttributeNumber) << 11);
			a->u1 = rel->relid, a->p0 = rel->baserestrictinfo;
		} else if (op == 43) {
			SiftAggVexpr vx;
			RestrictInfo *ri = a->p1;
			SiftAggInput probe = *(SiftAggInput *) a->p2;
			a->i0 = 0;
			if (!ri->pseudoconstant && ri->security_level == 0 && !contain_volatile_functions((Node *) ri->clause) && !contain_subplans((Node *) ri->clause) && !has_exec_param_w((Node *) ri->clause, NULL) && !agg_node_may_raise((Node *) ri->clause)) {
				if (sift_agg_vexpr_quals(CurrentMemoryContext, list_make1(ri->clause), (Index) a->u0, NULL, &probe, &vx))
					*(SiftAggInput *) a->p2 = probe, a->i0 = 1, a->p0 = ri->clause;
				else {
					Node	   *batch = copyObject((Node *) ri->clause);
					ChangeVarNodes(batch, (Index) a->u0, SIFT_AGG_BQ_RELID, 0);
					if (sift_agg_bq_plan_ok(a->p0, a->p3, (Expr *) batch))
						a->i0 = 2, a->p0 = ri->clause, a->p1 = batch;
				}
			}
		} else if (op == 46) {
			if (!a->b0) {
				RelOptInfo *rel = a->p0;
				Relation	heap = table_open((Oid) a->u0, NoLock);
				AttrNumber *atts = palloc(Max(RelationGetNumberOfAttributes(heap), 1) * sizeof(AttrNumber));
				a->i0 = sift_agg_sip_read_attrs(heap, list_make2(rel->reltarget->exprs, extract_actual_clauses(rel->baserestrictinfo, false)), rel->relid, atts), table_close(heap, NoLock), a->p0 = atts;
			} else {
				RelOptInfo *rel = a->p1;
				const SiftAggRelSource *src = a->p2;
				double	   *c = (double *) (uintptr_t) a->u0;
				if (a->b1)
					sift_agg_scan_price(a->p0, rel, src->ix, 0, a->p3, &c[0], &c[1]);
				else {
					PathTarget	empty = {.exprs = NIL};
					RelOptInfo	filt = *rel;
					filt.reltarget = &empty;
					c[10] = list_length(a->p4) == list_length(rel->baserestrictinfo) ? rel->rows : clamp_row_est(rel->tuples * clauselist_selectivity(a->p0, a->p4, rel->relid, JOIN_INNER, NULL));
					sift_agg_scan_price(a->p0, &filt, src->ix, 0, a->p3, &c[0], &c[1]), get_tablespace_page_costs(rel->reltablespace, &c[13], NULL), c[11] = sift_agg_fetch_cost(false), c[12] = sift_agg_cold_share(rel->pages);
				}
				c[2] = rel->reltarget->cost.startup, c[3] = rel->reltarget->cost.per_tuple, c[4] = rel->baserestrictcost.startup, c[5] = rel->baserestrictcost.per_tuple, c[6] = cpu_tuple_cost, c[7] = cpu_operator_cost, c[8] = rel->rows, c[9] = (double) rel->pages;
			}
		} else if (op == 49) {
			RsCScanState *cs = a->p0;
			EState	   *estate = cs->css.ss.ps.state;
			Relation	source = sift_agg_source_open((Oid) a->u0, false, AccessShareLock, a->p1);
			MemoryContext cx = sift_mem_allocset_create(estate->es_query_cxt, "sift col scan");
			List	   *bq = NIL;
			SiftAggVexpr *vxp = NULL;
			sift_agg_source_enter(source, false, estate->es_snapshot), sift_agg_source_close(source, false, NoLock);
			if (a->p3 != NULL) {
				MemoryContext old = MemoryContextSwitchTo(cx);
				bq = (List *) sift_agg_bind_param_node(a->p3, estate->es_param_list_info), MemoryContextSwitchTo(old);
			}
			if (a->p2 != NULL) {
				vxp = MemoryContextAllocZero(cx, sizeof(SiftAggVexpr));
				SIFT_INVARIANT(sift_agg_vexpr_quals(cx, a->p2, (Index) a->u1, estate->es_param_list_info, a->p1, vxp), "columnar scan vexpr quals of index %u failed to compile", (Oid) a->u0);
			}
			a->p0 = cx, a->p1 = bq, a->p2 = vxp, a->p3 = estate, a->u0 = RelationGetRelid(cs->css.ss.ss_currentRelation);
		} else if (op == 47 && !a->b0) {
			CustomPath *best = a->p2;
			CustomScan *cs = sift_agg_sip_plan_init(a->p1, best, a->p3, a->p4, &sift_agg_col_scan_plan_methods, 1, 2);
			if (best->custom_private != NIL && linitial(best->custom_private) != NIL)
				((PlannerInfo *) a->p0)->glob->relationOids = lappend_oid(((PlannerInfo *) a->p0)->glob->relationOids, (Oid) linitial_int(linitial(best->custom_private)));
			a->p0 = &cs->scan.plan;
		} else if (op == 48) {
			RsCScanState *cs = a->p0;
			AttrNumber *attnos = NULL;
			Datum	   *fvals = NULL;
			bool	   *fnull = NULL;
			int			nattrs = 0;
			sift_agg_sip_begin_attrs(cs->css.ss.ss_currentRelation, (const CustomScan *) cs->css.ss.ps.plan, &attnos, &nattrs, &fvals, &fnull);
			a->p0 = ((EState *) a->p1)->es_query_cxt, a->p1 = ((const CustomScan *) cs->css.ss.ps.plan)->custom_private, a->p2 = attnos, a->p3 = fvals, a->p4 = fnull, a->i0 = nattrs;
		} else
			(void) (op == 44 ? (a->i0 = sift_agg_input_add_value(a->p0, makeVar((Index) (a->u0 >> 32), (AttrNumber) (a->i0 >> 32), (Oid) a->u0, (int32) a->i0, (Oid) a->u1, 0)), 0) : op == 47 ? (sift_agg_add_path(a->p0, &sift_agg_col_scan_path_methods, a->d0, a->d1, ((RelOptInfo *) a->p0)->rows, NIL, list_make3(list_make3_int((int) a->u0, (int) a->u1, (int) a->b1), a->p1, a->p2), NIL), 0) : op == 50 ? (a->p0 = sift_agg_sip_emit_row(((RsCScanState *) a->p0)->css.ss.ss_ScanTupleSlot, a->p2, a->p3, a->p4, ((SipEmitReq *) a->p1)->attnos, ((SipEmitReq *) a->p1)->nattrs, ((SipEmitReq *) a->p1)->fvals, ((SipEmitReq *) a->p1)->fnull, ((SipEmitReq *) a->p1)->slots, ((SipEmitReq *) a->p1)->cols, ((RsCScanState *) a->p0)->css.ss.ps.ps_ExprContext->ecxt_per_tuple_memory, ((SipEmitReq *) a->p1)->fetches), 0) : (sift_agg_release_src_cx(a->p0, a->p1), a->b0 ? (sift_cscan_rescan(a->p2), 0) : 0));
	} SIFT_HOST_CATCH();
	return st;
}
