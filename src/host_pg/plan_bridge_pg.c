/*
 * host_pg/plan_bridge_pg.c - Thin PG C-API leaf primitives, SIFT_RS_CALL trampolines,
 * and single SIFT_HOST_TRY boundary for Rust `flip6_planner::pb`.
 */
/* check-memory: allow-allocs planner leaf primitives follow query AST nodes, not table rows */
#include "postgres.h"

#include "access/sysattr.h"
#include "access/xact.h"
#include "catalog/pg_type_d.h"
#include "commands/defrem.h"
#include "miscadmin.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/cost.h"
#include "optimizer/optimizer.h"
#include "optimizer/paths.h"
#include "optimizer/restrictinfo.h"
#include "optimizer/tlist.h"
#include "parser/parsetree.h"
#include "rewrite/rewriteManip.h"
#include "utils/builtins.h"
#include "utils/lsyscache.h"
#include "utils/spccache.h"

#include "agg/col_scan.h"
#include "agg/cost/card.h"
#include "agg/cost/card_est.h"
#include "agg/cost/cost.h"
#include "agg/cost/derived_preagg.h"
#include "agg/cost/range_join_internal.h"
#include "agg/first/node.h"
#include "agg/fuse/keys.h"
#include "agg/hybrid/int.h"
#include "agg/join/batch_agg.h"
#include "agg/join/join.h"
#include "agg/join/pairs.h"
#include "agg/join/push.h"
#include "agg/join/series_plan.h"
#include "agg/order/cut.h"
#include "agg/order/order.h"
#include "agg/plan/cte/int.h"
#include "agg/plan/cte_read.h"
#include "agg/plan/cte_read_int.h"
#include "agg/plan/date_shift.h"
#include "agg/plan/distinct_scope.h"
#include "agg/plan/flat_rewrite.h"
#include "agg/plan/host_cb.h"
#include "agg/plan/index_advice.h"
#include "agg/plan/int.h"
#include "agg/plan/join.h"
#include "agg/plan/key_push.h"
#include "agg/plan/lateral_union.h"
#include "agg/plan/lineage.h"
#include "agg/plan/mark_join.h"
#include "agg/plan/part.h"
#include "agg/plan/pk_strip.h"
#include "agg/plan/qual.h"
#include "agg/plan/shape.h"
#include "agg/plan/shared_reduce.h"
#include "agg/plan/shared_reduce_int.h"
#include "agg/plan/union_partial.h"
#include "agg/qual/bqual.h"
#include "agg/qual/qual.h"
#include "agg/qual/step.h"
#include "agg/refuse/int.h"
#include "agg/scope/ext.h"
#include "agg/scope/marker.h"
#include "agg/scope/scope.h"
#include "agg/sip_scan.h"
#include "agg/star/keys.h"
#include "agg/star/lazy_int.h"
#include "agg/star/run.h"
#include "agg/stream.h"
#include "agg/text_qual.h"
#include "agg/topn/topn.h"
#include "agg/two/two.h"
#include "agg/unnest/exists.h"
#include "agg/unnest/exists_lookup.h"
#include "agg/win/carry.h"
#include "agg/win/datebin_pg.h"
#include "agg/win/func.h"
#include "agg/win/window.h"
#include "bm25/planner/int.h"
#include "col/scope/memo.h"
#include "col/scope/scope.h"
#include "core/catalog.h"
#include "core/float4.h"
#include "core/memtrack.h"
#include "core/store/ops.h"
#include "host_pg/plan_bridge.h"

typedef struct SiftPbLeafArgs
{
	void	   *p[8];
	uint64		u[8];
	int64		i[4];
	double		d[6];
} SiftPbLeafArgs;

typedef struct DateShiftCx
{
	AggPlan    *p;
	bool		(*has_var) (const AggPlan *, const Expr *);
	void		(*add_var) (AggPlan *, Expr *);
} DateShiftCx;

struct SiftFilterReg
{
	SiftRsOwned *own;
	SiftRsFilterReg *rs;
};

extern SiftStatus sift_rs_pb_call(uint32 op, SiftPbLeafArgs *a, SiftErrBuf *err);
extern SiftStatus sift_rs_pb_cb(uint32 cb, SiftPbLeafArgs *a, SiftErrBuf *err);
extern SiftStatus sift_rs_pb_walk_step(void *ctx, void *node, bool *stop_out, SiftErrBuf *err);
extern SiftStatus sift_rs_pb_mut_step(void *ctx, void *node, void **out, SiftErrBuf *err);
extern SiftStatus sift_pb_leaf_op(uint32 op, SiftPbLeafArgs *a, SiftErrBuf *err);
extern uint64 sift_pb_leaf_query(uint32 op, SiftPbLeafArgs *a);
extern void sift_pb_leaf_op_ext(uint32 op, SiftPbLeafArgs *a);
extern void sift_shared_reduce_build_ext(uint64 a, uint64 b, uint64 c, int d, const uint64 *u, int nu, const int32 *i, int ni, uint64 *o);
extern RegProcedure sift_pb_lazy_resolve_eq_cb(void *ctx, int ic, Oid key_typid);
extern void sift_pb_forget_cx_cb(void *arg);
extern void sift_pb_forget_arms_xact(XactEvent ev, void *arg);
extern void sift_pb_forget_arms_subxact(SubXactEvent ev, SubTransactionId s, SubTransactionId p, void *arg);
extern void sift_pb_assign_notice(bool v, void *e);
extern void sift_pb_assign_count(bool v, void *e);
extern void sift_pt_list_dispatch(uint64 a, uint64 b, uint64 c, int d, uint64 *o);
extern void sift_pb_mark_cte_cb(Query *q, CommonTableExpr *c, CteRead *r, CteWalk *w);
extern bool sift_pb_may_union_cb(const SiftAggFuseArm *a, const SiftAggFuseArm *b);
extern SiftStatus sift_pb_scope_rw_ext_cb(void *, uint32, uint64, uint64, int, const uint64 *, int, const int32 *, int, uint8 *, int, uint64 *, SiftErrBuf *);

PG_FUNCTION_INFO_V1(sift_agg_explain_why);
PG_FUNCTION_INFO_V1(sift_agg_refusal_slugs);

bool		sift_explain_refusals = false;
bool		sift_refuse_notice = false;
bool		sift_refuse_count = false;
bool		sift_planning_without_sift_agg = false;
const char *const sift_agg_scope_why_subselect =
	"a sub-select reads the scope relation and is no select of it alone: the relation, a view or a sub-select that projects its columns, and the union of the two paths of a scope, are read from the units";

static const char *const limit_names[] = {
#define LIMIT_NAME(id, macro, file, value, unit, what, behaviour, setting, hooked) #id,
	SIFT_LIMITS(LIMIT_NAME)
#undef LIMIT_NAME
};

const char *
sift_agg_limit_name(int lim)
{
	return limit_names[lim];
}

/* ---- Thin C -> Rust callback & entrypoint trampolines ---- */

#define PB_CB(vis, fn, sig, cb, ...) \
vis void fn sig { SiftPbLeafArgs _a = __VA_ARGS__; SIFT_RS_CALL(NULL, sift_rs_pb_cb(cb, &_a, &_sift_eb)); }
#define PB_CB_IF(fn, sig, cond, cb) \
void fn sig { SiftPbLeafArgs _a = {0}; if (cond) SIFT_RS_CALL(NULL, sift_rs_pb_cb(cb, &_a, &_sift_eb)); }
#define PB_V(fn, sig, op, ...) \
void fn sig { SiftPbLeafArgs _a = __VA_ARGS__; SIFT_RS_CALL(NULL, sift_rs_pb_call(op, &_a, &_sift_eb)); }
#define PB_R(rt, fld, fn, sig, op, ...) \
rt fn sig { SiftPbLeafArgs _a = __VA_ARGS__; SIFT_RS_CALL(NULL, sift_rs_pb_call(op, &_a, &_sift_eb)); return (rt) _a.fld; }
#define PB_D2(fn, sig, op, o0, o1, ...) \
void fn sig { SiftPbLeafArgs _a = __VA_ARGS__; SIFT_RS_CALL(NULL, sift_rs_pb_call(op, &_a, &_sift_eb)); *(o0) = _a.d[0]; *(o1) = _a.d[1]; }
#define PB_EX(rt, fld, fn, sig, op, p0, p1, p2, p3, u0, i0, ...) \
rt fn sig { void *ex[] = __VA_ARGS__; SiftPbLeafArgs _a = {.p = {p0, p1, p2, p3, NULL, NULL, NULL, ex}, .u = {u0}, .i = {i0}}; SIFT_RS_CALL(NULL, sift_rs_pb_call(op, &_a, &_sift_eb)); return (rt) _a.fld; }
#define PB_EX_ES(rt, fld, fn, sig, op, p0, p1, p2, p3, u0, i0, ...) \
rt fn sig { void *ex[] = __VA_ARGS__; SiftPbLeafArgs _a = {.p = {p0, p1, p2, p3, NULL, NULL, NULL, ex}, .u = {[0] = u0, [7] = (uintptr_t) SIFT_PLANNER_ES}, .i = {i0}}; SIFT_RS_CALL(NULL, sift_rs_pb_call(op, &_a, &_sift_eb)); return (rt) _a.fld; }
#define PB_PT_CB(fn, cb) \
SIFT_PT_EXT_CB(fn) { SiftPbLeafArgs _a = {.p = {ctx, (void *) in_u64, (void *) in_i32, NULL, out}, .u = {op, a, b, c}, .i = {d, n_u64, n_i32}}; SIFT_RS_CALL(NULL, sift_rs_pb_cb(cb, &_a, &_sift_eb)); }
#define PB_SC_CB(fn, cb) \
SiftStatus fn(void *ctx, uint32 op, uint64 a, uint64 b, int c, const uint64 *in_u64, int n_u64, const int32 *in_i32, int n_i32, uint8 *io_u8, int n_u8, uint64 *out, SiftErrBuf *err) { SiftPbLeafArgs _a = {.p = {ctx, (void *) in_u64, (void *) in_i32, io_u8, out}, .u = {op, a, b}, .i = {c, n_u64, n_i32, n_u8}}; return sift_rs_pb_cb(cb, &_a, err); }
#define PB_WALK(fn, rt, init, call, outv) \
static rt fn(Node *n, void *c) { init; SIFT_RS_CALL(NULL, call); return outv; }

PB_WALK(pb_walk_cb, bool, bool s = false, sift_rs_pb_walk_step(c, n, &s, &_sift_eb), s)
PB_WALK(pb_mut_cb, Node *, void *o = NULL, sift_rs_pb_mut_step(c, n, &o, &_sift_eb), o)
PB_CB(, sift_pb_forget_cx_cb, (void *arg), 1, {.p = {arg}})
PB_CB_IF(sift_pb_forget_arms_xact, (XactEvent ev, void *arg pg_attribute_unused()), ev == XACT_EVENT_ABORT, 2)
PB_CB_IF(sift_pb_forget_arms_subxact, (SubXactEvent ev, SubTransactionId s pg_attribute_unused(), SubTransactionId p pg_attribute_unused(), void *arg pg_attribute_unused()), ev == SUBXACT_EVENT_ABORT_SUB, 2)
PB_CB(, sift_pb_assign_notice, (bool v, void *e pg_attribute_unused()), 3, {.u = {v}})
PB_CB(, sift_pb_assign_count, (bool v, void *e pg_attribute_unused()), 4, {.u = {v}})
PB_CB(static, pb_normal_rels_reset, (void *arg), 5, {.p = {arg}})
PB_CB(, sift_pb_mark_cte_cb, (Query *q, CommonTableExpr *c, CteRead *r, CteWalk *w), 9, {.p = {q, c, r, w}})
PB_PT_CB(sift_pb_all_rewrite_ext_cb, 7)
PB_PT_CB(sift_pb_shared_reduce_ext_cb, 8)
PB_SC_CB(sift_pb_scope_rw_ext_cb, 12)

bool
sift_pb_may_union_cb(const SiftAggFuseArm *a, const SiftAggFuseArm *b)
{
	SiftPbLeafArgs args = {.p = {(void *) a, (void *) b}};

	SIFT_RS_CALL(NULL, sift_rs_pb_cb(11, &args, &_sift_eb));
	return args.u[0] != 0;
}

RegProcedure
sift_pb_lazy_resolve_eq_cb(void *ctx, int ic, Oid key_typid)
{
	Relation	ix = ctx;
	RegProcedure volatile proc = InvalidOid;

	SIFT_PG_TRY_QUIET();
	{
		Oid			eq = get_opfamily_member(ix->rd_opfamily[ic], ix->rd_opcintype[ic], key_typid, BTEqualStrategyNumber);

		if (!OidIsValid(eq))
			eq = get_opfamily_member(ix->rd_opfamily[ic], key_typid, key_typid, BTEqualStrategyNumber);
		if (OidIsValid(eq))
			proc = get_opcode(eq);
	}
	SIFT_PG_CATCH_QUIET();
	{
		FlushErrorState();
		proc = InvalidOid;
	}
	SIFT_PG_END_TRY_QUIET();
	return proc;
}

PB_V(sift_card_estimate, (const SiftCardStatsView *s, const SiftCardQuery *q, SiftCardEst *o), 100, {.p = {(void *) s, (void *) q, o}})
PB_R(SiftFilterReg *, p[0], sift_freg_create, (MemoryContext cx), 101, {.p = {cx}})
PB_R(bool, u[0], sift_agg_plan_query_ok, (PlannerInfo *r, RelOptInfo *o), 102, {.p = {r, o}})
PB_R(bool, u[0], sift_agg_plan_fact_ok, (PlannerInfo *r, RelOptInfo *l), 103, {.p = {r, l}})
PB_R(Relids, p[0], sift_agg_plan_base_relids, (PlannerInfo *r, RelOptInfo *l), 104, {.p = {r, l}})
PB_R(bool, u[0], sift_agg_plan_shape, (PlannerInfo *r, RelOptInfo *i, RelOptInfo *o), 105, {.p = {r, i, o}})
PB_R(List *, p[0], sift_agg_group_exprs_of, (PlannerInfo *r), 106, {.p = {r}})
PB_R(SiftScopeSpecs *, p[0], sift_scope_parse, (const char *t, const char **e), 107, {.p = {(void *) t, e}})
PB_R(SiftScopeSpecs *, p[0], sift_scope_specs, (Relation ix), 108, {.p = {ix}})
PB_R(int, i[0], sift_scope_legs, (Relation ix, int sc, SiftScopeLeg l[2]), 109, {.p = {ix, l}, .i = {sc}})
PB_V(agg_explain_begin, (void), 200, {0})
PB_V(agg_refusals_begin, (void), 201, {0})
PB_V(agg_explain_planned, (const PlannedStmt *ps), 202, {.p = {(void *) ps}})
PB_R(List *, p[0], agg_explain_take, (void), 203, {0})
PB_V(sift_agg_refuse, (const char *ar, AggRefusal w, const char *dt, double sc, double nm), 204, {.p = {(void *) ar, (void *) dt}, .u = {(uint32) w}, .d = {sc, nm}})
PB_V(sift_agg_arm_candidate_priced, (const char *ar, const SiftRefusalCandidate *c, double sc, double nm), 205, {.p = {(void *) ar, (void *) c}, .d = {sc, nm}})
PB_V(sift_agg_arm_candidate_refused, (const char *ar, const SiftRefusalCandidate *c, AggRefusal w, const char *dt, bool os), 206, {.p = {(void *) ar, (void *) c, (void *) dt}, .u = {(uint32) w, os}})
PB_V(sift_agg_arm_priced_spill, (const char *ar, double rw, double sc, double nm, double sp, const char *dt), 207, {.p = {(void *) ar, (void *) dt}, .d = {rw, sc, nm, sp}})
PB_V(sift_agg_arm_priced, (const char *ar, double sc, double nm), 208, {.p = {(void *) ar}, .d = {sc, nm}})
PB_V(sift_agg_arm_used, (int lv, const char *ar), 209, {.p = {(void *) ar}, .i = {lv}})
PB_V(sift_agg_arm_refused_by, (const char *ar, AggRefusal w, const char *dt), 210, {.p = {(void *) ar, (void *) dt}, .u = {(uint32) w}})
PB_V(sift_agg_arm_refused_rows, (const char *ar, AggRefusal w, const char *dt, double rw), 211, {.p = {(void *) ar, (void *) dt}, .u = {(uint32) w}, .d = {rw}})
PB_V(sift_agg_arm_refused_cat, (const char *ar, AggRefusal w, SiftAggRefusalCat ct, const char *dt), 213, {.p = {(void *) ar, (void *) dt}, .u = {(uint32) w, (uint32) ct}})
PB_R(void *, p[0], sift_agg_arms_save, (void), 214, {0})
PB_V(sift_agg_arms_restore, (void *sv, const char *ca, unsigned pm, double sc, double nm), 215, {.p = {sv, (void *) ca}, .u = {pm}, .d = {sc, nm}})
PB_R(Datum, u[0], sift_agg_explain_why, (PG_FUNCTION_ARGS), 216, {.p = {fcinfo}})
PB_R(Datum, u[0], sift_agg_refusal_slugs, (PG_FUNCTION_ARGS), 217, {.p = {fcinfo}})
PB_V(sift_agg_refuse_init, (void), 218, {0})
PB_V(sift_agg_note_preagg_used, (Oid oid), 219, {.u = {oid}})
PB_R(List *, p[0], sift_agg_slice_cuts, (Node *e, Node *h), 300, {.p = {e, h}})
PB_R(Aggref *, p[0], sift_agg_cut_find, (List *c, Aggref *a), 301, {.p = {c, a}})
PB_V(sift_agg_cut_desc, (StringInfo b, const Aggref *a), 302, {.p = {b, (void *) a}})
PB_R(bool, u[0], sift_hybrid_par_shape_ok, (PlannerInfo *r, RelOptInfo *l, RangeTblEntry *t, bool fa), 303, {.p = {r, l, t}, .u = {fa}})
PB_R(bool, u[0], sift_hybrid_par_can_parallel, (PlannerInfo *r, RelOptInfo *l, bool dj, bool rk, int64 k, Expr *ks, List *qs, List *ql, List *cl), 304, {.p = {r, l, ks, qs, ql, cl}, .u = {(uint64) dj | ((uint64) rk << 1)}, .i = {k}})
PB_V(sift_hybrid_par_add_partial, (PlannerInfo *r, RelOptInfo *l, IndexOptInfo *t, const CustomPath *s, double c, double w), 305, {.p = {r, l, t, (void *) s}, .d = {c, w}})
PB_R(bool, u[0], sift_text_qual_of, (const Node *cl, Index ri, SiftTextQual *q, const Var **co), 306, {.p = {(void *) cl, q, co}, .u = {ri}})
PB_R(bool, u[0], sift_scope_memo_publish, (SiftScopeMemoSlot *s, MemoryContext cx), 307, {.p = {s, cx}})
PB_R(uint64, u[0], sift_scope_memo_oldest, (void *ctx), 308, {.p = {ctx}})
PB_R(bool, u[0], sift_scope_memo_evict_oldest, (void *ctx), 309, {.p = {ctx}})
PB_V(sift_scope_memo_register, (bool *reg, const SiftCacheKind *k), 310, {.p = {reg, (void *) k}})
PB_R(Expr *, p[0], sift_agg_make_date_pli, (Expr *b, Expr *s), 311, {.p = {b, s}})
PB_R(bool, u[0], sift_agg_union_day_shifts, (Expr **e, int n, Expr **s, Expr **b), 312, {.p = {e, s, b}, .i = {n}})
PB_R(bool, u[0], sift_agg_place_date_shift_key, (AggPlan *p, Expr *e, const List *g, bool (*hv) (const AggPlan *, const Expr *), void (*av) (AggPlan *, Expr *)), 313, {.p = {p, e, (void *) g, (void *) hv, (void *) av}})
PB_R(bool, u[0], sift_cte_window_subquery_props, (const Query *q, const Query *f, const List *st, bool wh, uint8 *rf, int nr, struct HTAB *fc, bool *pj), 314, {.p = {(void *) q, (void *) f, (void *) st, rf, fc, pj}, .u = {wh}, .i = {nr}})
PB_V(sift_agg_note_normal, (const RelOptInfo *l), 400, {.p = {(void *) l}})
PB_R(double, d[0], sift_agg_normal_cost, (const RelOptInfo *l, double k), 401, {.p = {(void *) l}, .d = {k}})
PB_V(sift_agg_arm_plan_note, (const char *ar, const AggPlan *p, double sc, double jr), 402, {.p = {(void *) ar, (void *) p}, .d = {sc, jr}})
PB_R(bool, u[0], sift_agg_tid_qual, (AggPlan *p, const RestrictInfo *ri), 403, {.p = {p, (void *) ri}})
PB_R(bool, u[0], sift_agg_float_factor_sum, (const Aggref *a), 404, {.p = {(void *) a}})
PB_R(bool, u[0], sift_agg_agg_kind, (const Aggref *a, SiftAggKind *k), 405, {.p = {(void *) a, k}})
PB_R(bool, u[0], sift_agg_agg_kind_with_constant, (const Aggref *a, SiftAggCall *g), 406, {.p = {(void *) a, g}})
PB_R(bool, u[0], sift_agg_kind_takes, (SiftAggKind k, Oid t), 407, {.u = {(uint32) k, t}})
PB_R(bool, u[0], sift_agg_kind_takes_col, (const SiftAggCall *a, bool c), 408, {.p = {(void *) a}, .u = {c}})
PB_R(bool, u[0], sift_agg_const_keys_as_written, (const AggPlan *p), 409, {.p = {(void *) p}})
PB_R(bool, u[0], sift_agg_const_grouping_ok, (const AggPlan *p, const GroupingFunc *g), 410, {.p = {(void *) p, (void *) g}})
PB_R(bool, u[0], sift_agg_const_key_groupings, (AggPlan *p, List **o), 411, {.p = {p, o}})
PB_R(List *, p[0], sift_agg_const_keys_output, (PlannerInfo *r, List *t, List *s, List **q), 412, {.p = {r, t, s, q}})
PB_V(sift_pt_list_dispatch, (uint64 a, uint64 b, uint64 c, int d, uint64 *o), 413, {.p = {o}, .u = {a, b, c}, .i = {d}})
PB_R(Node *, p[0], sift_shared_flatten_join_vars, (Node *n, const List *rt), 414, {.p = {n, (void *) rt}})
PB_R(uint32, u[0], sift_agg_const_array_len, (const Node *e), 500, {.p = {(void *) e}})
PB_V(sift_agg_card_query, (const List *cl, Index ri, const IndexOptInfo *ix, SiftAggCardQuery *o), 501, {.p = {(void *) cl, (void *) ix, o}, .u = {ri}})
PB_R(bool, u[0], sift_agg_card_rel, (PlannerInfo *r, RelOptInfo *l, const IndexOptInfo *ix, const SiftCardStatsView *v), 502, {.p = {r, l, (void *) ix, (void *) v}})
PB_R(double, d[0], sift_agg_card_groups, (PlannerInfo *r, RelOptInfo *l, const IndexOptInfo *ix, const SiftCardStatsView *v, const List *g, double rw), 503, {.p = {r, l, (void *) ix, (void *) v, (void *) g}, .d = {rw}})
PB_V(sift_agg_rel_paths, (PlannerInfo *r, RelOptInfo *l, Index ri, RangeTblEntry *t), 504, {.p = {r, l, t}, .u = {ri}})
PB_R(Cost, d[0], sift_agg_group_spill_cost, (const SiftAggSpec *s, double g, double r, double *nb), 600, {.p = {(void *) s, nb}, .d = {g, r}})
PB_R(double, d[0], sift_agg_lookup_keys_guess, (PlannerInfo *r, RelOptInfo *l, AttrNumber a, const RelOptInfo *lk), 601, {.p = {r, l, (void *) lk}, .i = {a}})
PB_R(double, d[0], sift_agg_lookups_guess, (PlannerInfo *r, RelOptInfo *l, const AttrNumber *at, RelOptInfo *const *lk, int n, double ir), 602, {.p = {r, l, (void *) at, (void *) lk}, .i = {n}, .d = {ir}})
PB_R(PlannerInfo *, p[0], sift_agg_cte_root, (PlannerInfo *r, RangeTblEntry *t), 603, {.p = {r, t}})
PB_R(AttrNumber, i[0], sift_agg_base_lead_att, (Oid ri, bool tb, const IndexOptInfo *ix), 604, {.p = {(void *) ix}, .u = {ri, tb}})
PB_R(double, d[0], sift_agg_join_key_share, (PlannerInfo *r, RelOptInfo *f, AttrNumber ld, const Var *fv, RelOptInfo *dm, const Var *dv, double *ks), 605, {.p = {r, f, (void *) fv, dm, (void *) dv, ks}, .i = {ld}})
PB_R(double, d[0], sift_agg_off_key_sel, (PlannerInfo *r, RelOptInfo *l, AttrNumber ld, double cp), 606, {.p = {r, l}, .i = {ld}, .d = {cp}})
PB_R(int, i[0], sift_agg_card_leaf, (const IndexOptInfo *ix, int c), 608, {.p = {(void *) ix}, .i = {c}})
PB_R(double, d[0], sift_agg_card_group_estimate, (PlannerInfo *r, RelOptInfo *l, const IndexOptInfo *ix, List *g, double rw), 609, {.p = {r, l, (void *) ix, g}, .d = {rw}})
PB_R(int, i[0], sift_agg_spec_ncols_read, (const SiftAggSpec *s), 610, {.p = {(void *) s}})
PB_R(Selectivity, d[0], sift_agg_quals_sel, (PlannerInfo *r, List *q, int vr), 611, {.p = {r, q}, .i = {vr}})
PB_R(Cost, d[0], sift_agg_aggs_row_cost, (PlannerInfo *r, const SiftAggSpec *s), 612, {.p = {r, (void *) s}})
PB_R(Cost, d[0], sift_agg_distinct_sort_cost, (PlannerInfo *r, double g), 613, {.p = {r}, .d = {g}})
PB_R(Cost, d[0], sift_agg_open_cost, (PlannerInfo *r, const RelOptInfo *l, const SiftAggSpec *s, Oid ri, bool tb), 614, {.p = {r, (void *) l, (void *) s}, .u = {ri, tb}})
PB_R(Cost, d[0], sift_agg_two_shared_savings, (const List *ap), 615, {.p = {(void *) ap}})
PB_R(Cost, d[0], sift_agg_two_dim_cost, (const List *ap), 616, {.p = {(void *) ap}})
PB_R(double, d[0], sift_agg_var_clustered, (PlannerInfo *r, Node *v, AttrNumber ld), 700, {.p = {r, v}, .i = {ld}})
PB_R(double, d[0], sift_agg_key_skew, (PlannerInfo *r, RelOptInfo *l, AttrNumber at), 701, {.p = {r, l}, .i = {at}})
PB_R(double, d[0], sift_agg_key_top_excess, (PlannerInfo *r, RelOptInfo *l, AttrNumber at, double k, double sh), 702, {.p = {r, l}, .i = {at}, .d = {k, sh}})
PB_R(double, d[0], sift_agg_sets_groups, (const AggPlan *p, List *g, double rw, bool uc), 703, {.p = {(void *) p, g}, .u = {uc}, .d = {rw}})
PB_R(double, d[0], sift_agg_reported_groups, (const AggPlan *p, List *g, double gp), 704, {.p = {(void *) p, g}, .d = {gp}})
PB_R(double, d[0], sift_agg_clause_prune, (PlannerInfo *r, const List *cl, AttrNumber ld), 705, {.p = {r, (void *) cl}, .i = {ld}})
PB_R(double, d[0], sift_agg_table_prune, (PlannerInfo *r, Index ri, const List *cl, AttrNumber ld), 706, {.p = {r, (void *) cl}, .u = {ri}, .i = {ld}})
PB_R(AttrNumber, i[0], sift_agg_lead_heap_att, (const IndexOptInfo *ix), 707, {.p = {(void *) ix}})
PB_R(double, d[0], sift_agg_index_prune, (PlannerInfo *r, RelOptInfo *l, const IndexOptInfo *ix, List *cl), 708, {.p = {r, l, (void *) ix, cl}})
PB_R(Cost, d[0], sift_agg_parts_open_cost, (Cost b, const RelOptInfo *l, const IndexOptInfo *ix, double pt), 709, {.p = {(void *) l, (void *) ix}, .d = {b, pt}})
PB_R(double, d[0], sift_agg_index_parts, (const IndexOptInfo *ix), 710, {.p = {(void *) ix}})
PB_R(Cost, d[0], sift_agg_in_lists_cost, (const IndexOptInfo *ix, const List *cl), 711, {.p = {(void *) ix, (void *) cl}})
PB_D2(sift_agg_agg_cost, (PlannerInfo *r, RelOptInfo *l, const IndexOptInfo *ix, const SiftAggSpec *s, double g, Cost *st, Cost *tt), 713, st, tt, {.p = {r, l, (void *) ix, (void *) s}, .d = {g}})
PB_D2(sift_agg_scan_price, (PlannerInfo *r, RelOptInfo *l, const IndexOptInfo *ix, AttrNumber k, const List *vq, Cost *op, Cost *tt), 714, op, tt, {.p = {r, l, (void *) ix, (void *) vq}, .i = {k}})
PB_R(Cost, d[0], sift_agg_rel_read_cost, (const RelOptInfo *l), 800, {.p = {(void *) l}})
PB_R(Cost, d[0], sift_agg_native_read_cost, (PlannerInfo *r, const RelOptInfo *l), 801, {.p = {r, (void *) l}})
PB_R(Cost, d[0], sift_agg_probe_run_cost, (const Path *i), 802, {.p = {(void *) i}})
PB_R(Cost, d[0], sift_agg_dim_cost, (const PlannerInfo *r, const Path *c, const RelOptInfo *f), 803, {.p = {(void *) r, (void *) c, (void *) f}})
PB_R(Cost, d[0], sift_agg_read_cost, (const PlannerInfo *r, const Path *c, const RelOptInfo *f), 804, {.p = {(void *) r, (void *) c, (void *) f}})
PB_R(Cost, d[0], sift_agg_scope_join_cost, (const Path *c, Index f), 805, {.p = {(void *) c}, .u = {f}})
PB_R(bool, u[0], cte_runs_agg_scan, (const PlannedStmt *s), 900, {.p = {(void *) s}})
PB_R(PlannedStmt *, p[0], cte_plan_query, (SIFT_PLANNER_PARAMS), 901, {.p = {parse, (void *) query_string, boundParams}, .u = {[7] = (uintptr_t) SIFT_PLANNER_ES}, .i = {cursorOptions}})
PB_R(PlannedStmt *, p[0], cte_plan_plain_in, (SIFT_PLANNER_PARAMS, MemoryContext ca, MemoryContext *pcx, CteWalk *w, Query *pg, bool si, bool iso), 902, {.p = {parse, (void *) query_string, boundParams, ca, pcx, w, pg}, .u = {[0] = (uint64) si | ((uint64) iso << 1), [7] = (uintptr_t) SIFT_PLANNER_ES}, .i = {cursorOptions}})
PB_R(Query *, p[0], cte_prepare_cte_variant, (const Query *ps, MemoryContext ca, const char *nm, bool hc, bool md, CteWalk *w, MemoryContext *cxo), 903, {.p = {(void *) ps, ca, (void *) nm, w, cxo}, .u = {(uint64) hc | ((uint64) md << 1)}})
PB_EX_ES(PlannedStmt *, p[0], cte_plan_cte_alternative, (SIFT_PLANNER_PARAMS, Query *ao, CteWalk *w, MemoryContext ca, MemoryContext cx, PlannedStmt **po, MemoryContext *pcx, MemoryContext *bcx, Query *pg), 904, parse, (void *) query_string, boundParams, pg, 0, cursorOptions, {ao, w, ca, cx, po, pcx, bcx})
PB_EX_ES(PlannedStmt *, p[0], cte_plan_dimension_alternative, (SIFT_PLANNER_PARAMS, const Query *op, CteWalk *w, bool md, MemoryContext cx, PlannedStmt *pl, PlannedStmt **po, MemoryContext *pcx), 905, parse, (void *) query_string, boundParams, NULL, md, cursorOptions, {(void *) op, w, cx, pl, po, pcx})
PB_EX_ES(PlannedStmt *, p[0], cte_plan_lateral_share_alternative, (SIFT_PLANNER_PARAMS, Query *lt, MemoryContext lcx, ScanMemo *mm, const SiftJoinOrigins *jo, MemoryContext ca, PlannedStmt *bt, MemoryContext bcx, const PlannedStmt *pl), 906, parse, (void *) query_string, boundParams, NULL, 0, cursorOptions, {lt, lcx, mm, (void *) jo, ca, bt, bcx, (void *) pl})
PB_R(PlannedStmt *, p[0], cte_plan_union_buckets_alternative, (SIFT_PLANNER_PARAMS, MemoryContext ca), 907, {.p = {parse, (void *) query_string, boundParams, ca}, .u = {[7] = (uintptr_t) SIFT_PLANNER_ES}, .i = {cursorOptions}})
PB_R(Query *, p[0], sift_cte_resolve_values_rtes, (Query *q, const List *oq), 908, {.p = {q, (void *) oq}})
PB_R(bool, u[0], sift_gset_having_safe, (const Query *q), 1000, {.p = {(void *) q}})
PB_R(Node *, p[0], sift_gset_strip_bounded_arith, (Query *q, Node *n), 1001, {.p = {q, n}})
PB_R(char *, p[0], sift_agg_index_advice, (Relation b, const SiftAggSpec *s), 1002, {.p = {b, (void *) s}})
PB_V(sift_agg_scope_index_advice, (const AggPlan *p, RelOptInfo *d, AttrNumber f, AttrNumber m), 1003, {.p = {(void *) p, d}, .i = {f, m}})
PB_R(bool, u[0], sift_agg_score_col, (AggPlan *p, const Expr *e, SiftAggCol *o), 1004, {.p = {p, (void *) e, o}})
PB_R(bool, u[0], sift_agg_reads_other_score, (PlannerInfo *r, Index ri), 1005, {.p = {r}, .u = {ri}})
PB_V(sift_agg_source_group_path, (PlannerInfo *r, RelOptInfo *ir, RelOptInfo *or_, const SiftAggRelSource *s, GroupPathExtraData *ex, List *ge), 1006, {.p = {r, ir, or_, (void *) s, ex, ge}})
PB_EX(bool, u[0], sift_agg_compile_aggregate, (PlannerInfo *r, RelOptInfo *l, RelOptInfo *o, IndexOptInfo *ix, Relation ir, const SiftStoreSchema *tb, void *ex_, SiftAggSpec *sp, List **stl, List **ge), 1007, stl, NULL, NULL, NULL, 0, 0, {r, l, o, ix, ir, (void *) tb, ex_, sp, ge})
PB_R(bool, u[0], sift_agg_text_qual, (AggPlan *p, RestrictInfo *ri), 1008, {.p = {p, ri}})
PB_R(bool, u[0], sift_agg_compile_text, (AggPlan *p), 1009, {.p = {p}})
PB_R(bool, u[0], sift_agg_star_fit_raw_push, (const SiftAggXDim *x, const SiftStarDim *d, int k, SiftStarPush ps, SiftStarPush *o), 1100, {.p = {(void *) x, (void *) d, &ps, o}, .i = {k}})
PB_R(bool, u[0], sift_agg_star_fit_push, (const SiftAggXDim *x, const SiftStarDim *d, int k, SiftStarPush *o), 1101, {.p = {(void *) x, (void *) d, o}, .i = {k}})
PB_R(ScanKey, p[0], sift_agg_star_scan_keys, (SiftAggStarRun *r, Relation ix, ScanKey ks, int nk, uint32 im, int *n), 1102, {.p = {r, ix, ks, n}, .u = {im}, .i = {nk}})
PB_R(bool, u[0], sift_agg_series_rte, (PlannerInfo *r, const RelOptInfo *f, const RelOptInfo *l, const FuncExpr **fn), 1103, {.p = {r, (void *) f, (void *) l, fn}})
PB_R(bool, u[0], sift_agg_series_seed, (AggPlan *p, RelOptInfo *l, const FuncExpr *fn, bool lf), 1104, {.p = {p, l, (void *) fn}, .u = {lf}})
PB_R(bool, u[0], sift_agg_series_column, (const AggPlan *p, const Var *v, SiftAggCol *o), 1105, {.p = {(void *) p, (void *) v, o}})
PB_R(bool, u[0], sift_agg_series_quals, (SiftAggJoinShape *sh), 1106, {.p = {sh}})
PB_V(sift_agg_semi_paths, (PlannerInfo *r, RelOptInfo *j, RelOptInfo *o, RelOptInfo *i, JoinType jt, JoinPathExtraData *ex), 1107, {.p = {r, j, o, i, ex}, .u = {(uint32) jt}})
PB_R(bool, u[0], sift_agg_join_rel_raises, (PlannerInfo *r, const RelOptInfo *l, Relids rl), 1108, {.p = {r, (void *) l, rl}})
PB_R(bool, u[0], sift_agg_join_eclasses_raise, (PlannerInfo *r, Relids rl), 1109, {.p = {r, rl}})
PB_R(bool, u[0], sift_agg_join_dim_quals_raise, (PlannerInfo *r, Relids rl), 1110, {.p = {r, rl}})
PB_R(bool, u[0], sift_agg_join_path_always_read_first, (PlannerInfo *r, Path *p, Relids dr, bool nb), 1111, {.p = {r, p, dr}, .u = {nb}})
PB_R(bool, u[0], sift_agg_join_dim_always_read, (PlannerInfo *r, RelOptInfo *o, Relids dr), 1112, {.p = {r, o, dr}})
PB_R(Node *, p[0], sift_agg_join_fact_probe_quals, (const PlannerInfo *r, const SiftAggJoinShape *sh), 1113, {.p = {(void *) r, (void *) sh}})
PB_R(bool, u[0], sift_agg_join_dim_raises, (PlannerInfo *r, const SiftAggJoinDim *d, Node *pq), 1114, {.p = {r, (void *) d, pq}})
PB_R(bool, u[0], sift_agg_join_memoize_params_may_raise, (PlannerInfo *r, const SiftAggJoinShape *sh), 1115, {.p = {r, (void *) sh}})
PB_R(Expr *, p[0], sift_agg_tests_split, (const AggPlan *p, const Expr *e), 1116, {.p = {(void *) p, (void *) e}})
PB_R(List *, p[0], sift_agg_tests_contains_quals, (AggPlan *p, const Expr *cl, Expr **rs), 1117, {.p = {p, (void *) cl, rs}})
PB_R(const Var *, p[0], sift_star_lazy_resolve_ios_var, (PlanState *ps, const Var *v), 1118, {.p = {ps, (void *) v}})
PB_R(Node *, p[0], sift_star_lazy_rewrite_ios_expr, (Node *n, void *cx), 1119, {.p = {n, cx}})
PB_R(bool, u[0], sift_star_lazy_match_index_keys_at, (Relation ix, int of, int nk, const AttrNumber *ka, const Oid *kt, const Oid *kc, AttrNumber *ic, RegProcedure *ep), 1120, {.p = {ix, (void *) ka, (void *) kt, (void *) kc, ic, ep}, .i = {of, nk}})
PB_R(bool, u[0], sift_star_lazy_match_const_col, (Relation ix, int c, const Node *ie, Index sr, List *sq, ScanKeyData *sk), 1121, {.p = {ix, (void *) ie, sq, sk}, .u = {sr}, .i = {c}})
PB_V(sift_star_lazy_set_index, (SiftStarLazy *lz, Relation ix, const AttrNumber *ic, const RegProcedure *ep, int nc, const ScanKeyData *cs, ScanDirection dr), 1122, {.p = {lz, ix, (void *) ic, (void *) ep, (void *) cs}, .i = {nc, (int) dr}})
PB_V(sift_agg_fuse_describe, (SiftAggFuseArm *ar, Relation rl, bool tb, const SiftAggSpec *s), 1200, {.p = {ar, rl, (void *) s}, .u = {tb}})
PB_R(bool, u[0], sift_agg_fuse_gates_fit, (const SiftAggFuseCohort *c), 1201, {.p = {(void *) c}})
PB_R(ScanKey, p[0], sift_agg_fuse_prep_pass, (SiftAggFuseCohort *c, SiftAggScanArm *ar, PlanState *ps, MemoryContext cx, const SiftAggScanSrc *sr, bool ip, int *nk), 1202, {.p = {c, ar, ps, cx, (void *) sr, nk}, .u = {ip}})
PB_R(pg_tz *, p[0], sift_agg_resolve_tz, (const char *nm), 1203, {.p = {(void *) nm}})
PB_R(bool, u[0], sift_agg_utc_zone, (const Node *e), 1204, {.p = {(void *) e}})
PB_R(int64, i[0], sift_agg_calendar_step, (const Node *e, Index ri, const Var **c, bool *lc), 1205, {.p = {(void *) e, c, lc}, .u = {ri}})
PB_R(bool, u[0], sift_agg_step_open, (MemoryContext cx, const Node *e, Index ri, SiftAggStep *o, const Var **c), 1206, {.p = {cx, (void *) e, o, c}, .u = {ri}})
PB_V(sift_agg_step_runs, (const SiftAggStep *st, const SiftVec *v, const SiftBatchSel *bs, SiftBatchSel *hd, uint16 *ho), 1207, {.p = {(void *) st, (void *) v, (void *) bs, hd, ho}})
PB_R(const char *, p[0], sift_agg_step_text, (int64 us), 1208, {.i = {us}})
PB_R(SiftAggJsonExc, u[0], sift_agg_json_exception_read, (Oid ty, bool jc, const char *pl, uint32 ln, MemoryContext cx, SiftAggJsonValue *o), 1209, {.p = {(void *) pl, cx, o}, .u = {ty, jc, ln}})
PB_V(sift_agg_json_exception_raise, (Oid ty, bool jc, const char *pl, uint32 ln, MemoryContext cx), 1210, {.p = {(void *) pl, cx}, .u = {ty, jc, ln}})
PB_R(SiftAggJsonExc, u[0], sift_agg_json_float_int, (Oid ty, double f, Datum *o), 1211, {.p = {o}, .u = {ty}, .d = {f}})
PB_V(sift_agg_json_float_int_raise, (Oid ty, double f), 1212, {.u = {ty}, .d = {f}})
PB_R(double, d[0], sift_agg_range_join_prune, (PlannerInfo *r, RelOptInfo *l, const IndexOptInfo *ix, const SiftAggSpec *s, const SiftCardStatsView *v, double gr), 1300, {.p = {r, l, (void *) ix, (void *) s, (void *) v}, .d = {gr}})
PB_R(bool, u[0], sift_agg_range_join_list_vals, (PlannerInfo *r, RangeTblEntry *t, int rs, bool an, List **o), 1301, {.p = {r, t, o}, .u = {an}, .i = {rs}})
PB_R(bool, u[0], sift_agg_range_join_periods, (PlannerInfo *r, RelOptInfo *l, const SiftAggSpec *s, AttrNumber *ao, double (*cb) (double, double, void *), void *cx, double *wd, double *cs), 1400, {.p = {r, l, (void *) s, ao, (void *) cb, cx, wd, cs}})
PB_R(bool, u[0], sift_agg_win_frame, (const WindowClause *wc, int *rg, bool *hf, SiftWinFrame *fr), 1401, {.p = {(void *) wc, rg, hf, fr}})
PB_R(bool, u[0], sift_agg_win_rolling_frame, (const WindowClause *wc, SiftWinFrameSpec *o), 1402, {.p = {(void *) wc, o}})
PB_R(bool, u[0], sift_agg_win_compatible_order, (const List *wcs, const List *te, const WindowClause **bo), 1403, {.p = {(void *) wcs, (void *) te, bo}})
PB_V(sift_agg_window_alloc, (SiftAggWindowSpec *sp, int np, int no, int nf), 1404, {.p = {sp}, .i = {np, no, nf}})
PB_R(Datum, u[0], sift_agg_window_datum, (const SiftAggWindowSpec *s, int f, const SiftWinVal *v), 1405, {.p = {(void *) s, (void *) v}, .i = {f}})
PB_R(SiftAggWindowRun *, p[0], sift_agg_window_open, (MemoryContext cx, const SiftAggWindowSpec *sp, SiftAggSource *sr, SiftWinCarry *cy, SiftWinEmit em, void *ea), 1406, {.p = {cx, (void *) sp, sr, cy, (void *) em, ea}})
PB_R(bool, u[0], sift_agg_window_step, (SiftAggWindowRun *r), 1407, {.p = {r}})
PB_R(List *, p[0], sift_agg_scope_spec_pack, (const ScopeSpec *s), 1408, {.p = {(void *) s}})
PB_R(ScopeSpec *, p[0], sift_agg_scope_spec_unpack, (const List *pk), 1409, {.p = {(void *) pk}})
PB_R(List *, p[0], sift_scope_read_indexes, (Relation hp), 1410, {.p = {hp}})
PB_V(sift_datebin_raise, (SiftDateBinStatus s), 1411, {.u = {(uint32) s}})
PB_R(Datum, u[0], sift_numavg_datum, (const SiftNumAvg *a), 1412, {.p = {(void *) a}})
PB_R(bool, u[0], sift_agg_scope_compile_member_rollup, (ScopePlan *p, List *tl), 1500, {.p = {p, tl}})
PB_R(AttrNumber, i[0], sift_agg_scope_union_key_col, (const Query *u, const SiftScopeLeg *lg), 1501, {.p = {(void *) u, (void *) lg}})
PB_V(sift_agg_scope_open, (ScopePlan *p), 1502, {.p = {p}})
PB_R(bool, u[0], sift_agg_scope_index_usable, (ScopePlan *p, const IndexOptInfo *ix), 1503, {.p = {p, (void *) ix}})
PB_V(sift_agg_scope_close, (ScopePlan *p), 1504, {.p = {p}})
PB_R(int, i[0], sift_agg_scope_count, (const ScopePlan *p), 1505, {.p = {(void *) p}})
PB_R(bool, u[0], sift_agg_scope_candidate, (ScopePlan *p, RelOptInfo *l, IndexOptInfo *ix), 1506, {.p = {p, l, ix}})
PB_R(bool, u[0], sift_agg_scope_out_float_sum_has_nan, (const PlannerInfo *r, const RelOptInfo *o), 1507, {.p = {(void *) r, (void *) o}})
PB_R(bool, u[0], sift_agg_marker_take, (AggPlan *p, const RestrictInfo *ri), 1508, {.p = {p, (void *) ri}})
PB_V(sift_agg_marker_joins, (AggPlan *p), 1509, {.p = {p}})
PB_R(List *, p[0], sift_agg_marker_pack, (const SiftAggMarker *m), 1510, {.p = {(void *) m}})
PB_R(SiftAggMarker *, p[0], sift_agg_marker_unpack, (const List *l), 1511, {.p = {(void *) l}})
PB_V(sift_agg_marker_begin, (SiftAggSpec *s, EState *e, int ef), 1512, {.p = {s, e}, .i = {ef}})
PB_V(sift_agg_marker_explain, (const SiftAggMarker *m, Oid ix, ExplainState *es), 1513, {.p = {(void *) m, es}, .u = {ix}})

bool
sift_agg_stat_int_span(PlannerInfo *root, const Var *v, bool ru, int64 *lo, int64 *hi, double *ndv, bool *isdef)
{
	SiftPbLeafArgs a = {.p = {root, (void *) v}, .u = {ru}};

	SIFT_RS_CALL(NULL, sift_rs_pb_call(607, &a, &_sift_eb));
	*lo = a.i[0];
	*hi = a.i[1];
	if (ndv)
		*ndv = a.d[0];
	if (isdef)
		*isdef = a.u[1] != 0;
	return a.u[0] != 0;
}

SiftAggAggPrice
sift_agg_agg_price(PlannerInfo *r, RelOptInfo *l, const IndexOptInfo *ix, const SiftAggSpec *s)
{
	SiftAggAggPrice out = {0};
	SiftPbLeafArgs a = {.p = {r, l, (void *) ix, (void *) s, &out}};

	SIFT_RS_CALL(NULL, sift_rs_pb_call(712, &a, &_sift_eb));
	return out;
}

/* ---- Non-throwing PG/Sift struct queries (ops 1..63) ---- */

static const struct
{
	NodeTag		pg;
	uint8		id;
}			pb_tag_map[] = {
	{T_Var, 1}, {T_Const, 2}, {T_Param, 3}, {T_OpExpr, 4}, {T_FuncExpr, 5}, {T_ScalarArrayOpExpr, 6}, {T_NullTest, 7}, {T_BoolExpr, 8}, {T_BooleanTest, 9}, {T_RelabelType, 10}, {T_Aggref, 11}, {T_GroupingFunc, 12},
	{T_WindowFunc, 13}, {T_SubLink, 14}, {T_SubPlan, 15}, {T_PlaceHolderVar, 16}, {T_SubscriptingRef, 17}, {T_CaseExpr, 18}, {T_NullIfExpr, 19}, {T_Query, 20}, {T_RangeTblEntry, 21}, {T_JoinExpr, 22}, {T_FromExpr, 23},
	{T_RestrictInfo, 24}, {T_List, 25}, {T_SelectStmt, 26}, {T_ExecuteStmt, 27}, {T_ProjectionPath, 30}, {T_GatherPath, 31}, {T_GatherMergePath, 32}, {T_CustomPath, 33}, {T_IndexPath, 34}, {T_BitmapHeapPath, 35},
	{T_LimitPath, 36}, {T_SubqueryScanPath, 37}, {T_SortPath, 38}, {T_IncrementalSortPath, 39}, {T_MemoizePath, 40}, {T_AggPath, 41}, {T_UniquePath, 42}, {T_NestPath, 43}, {T_MergePath, 44}, {T_HashPath, 45},
	{T_MaterialPath, 46}, {T_CustomScan, 50}, {T_SubqueryScan, 51}, {T_Append, 52}, {T_MergeAppend, 53}, {T_BitmapAnd, 54}, {T_BitmapOr, 55}, {T_IndexScan, 56}, {T_IndexOnlyScan, 57}, {T_BitmapIndexScan, 58},
	{T_BitmapHeapScan, 59}, {T_CteScan, 60}, {T_FunctionScan, 61}, {T_NestLoop, 62}, {T_HashJoin, 63}, {T_MergeJoin, 64}, {T_Agg, 65}, {T_Group, 66}, {T_Sort, 67}, {T_IncrementalSort, 68}, {T_Limit, 69},
	{T_Result, 70}, {T_WindowAgg, 71}, {T_ProjectSet, 72}, {T_Unique, 73}, {T_Material, 74}, {T_Gather, 75}, {T_GatherMerge, 76}, {T_Memoize, 77}, {T_Hash, 78}, {T_SeqScan, 79}
};

static uint64
map_node_tag(NodeTag t)
{
	for (size_t i = 0; i < lengthof(pb_tag_map); i++)
		if (pb_tag_map[i].pg == t)
			return pb_tag_map[i].id;
	return 0;
}

static uint64
q_sift_id(uint64 k, const void *ptr)
{
	if (k == 0 || k == 8)
	{
		const CustomPathMethods *m = ((const CustomPath *) ptr)->methods;

		return k == 8 ? (m == sift_agg_group_methods()) : (m == &sift_agg_group_path_methods || m == &sift_agg_asof_path_methods || m == &sift_agg_first_path_methods || m == &sift_agg_batch_agg_path_methods || m == &sift_agg_join_path_methods || m == &sift_agg_push_path_methods || m == &sift_agg_scope_path_methods || m == &sift_agg_sip_path_methods || m == &sift_agg_col_scan_path_methods || m == &sift_agg_stream_path_methods || m == &sift_agg_topn_path_methods || m == &sift_agg_two_path_methods || m == &sift_agg_window_path_methods);
	}
	const CustomScanMethods *m = ((const CustomScan *) ptr)->methods;

	if (k == 1)
	{
		if (m == &sift_agg_scope_scan_methods)
			return 1;
		for (int i = 0; i < sift_store_ops_count(); i++)
			if (sift_store_ops_at(i)->scope && m == sift_store_ops_at(i)->scope->exec)
				return 1;
		return 0;
	}
	if (k == 2)
		return m == &sift_agg_plan_methods || m == &sift_agg_ordered_plan_methods;
	if (k == 3)
		return q_sift_id(2, ptr) || m == &sift_agg_asof_plan_methods || m == &sift_agg_first_plan_methods || m == &sift_agg_batch_agg_plan_methods || m == &sift_agg_join_plan_methods || m == &sift_agg_push_plan_methods || m == &sift_agg_stream_plan_methods || m == &sift_agg_topn_plan_methods || m == &sift_agg_two_plan_methods || m == &sift_agg_window_plan_methods || q_sift_id(1, ptr);
	if (k == 4)
		return m == &sift_agg_sip_plan_methods || m == &sift_agg_col_scan_plan_methods || q_sift_id(3, ptr);
	if (k == 5)
		return m == &sift_hybrid_agg_plan_methods || q_sift_id(4, ptr);
	if (k == 6)
		return (m == &sift_agg_plan_methods || m == &sift_agg_stream_plan_methods) ? 1 : (m == &sift_agg_ordered_plan_methods || m == &sift_agg_topn_plan_methods) ? 2 : m == &sift_agg_two_plan_methods ? 3 : 0;
	return m == &sift_agg_rank_plan_methods;
}

static SiftPbLeafArgs
q_misc_struct(uint64 sub, void *p0, void *p1, int64 i0)
{
	switch (sub)
	{
		case 0: return (SiftPbLeafArgs) {.p = {((const IndexClause *) p0)->rinfo}};
		case 1: return (SiftPbLeafArgs) {.p = {((const IndexClause *) p0)->rinfo->clause}};
		case 5: return (SiftPbLeafArgs) {.p = {((const RangeTblFunction *) p0)->funcexpr}};
		case 7: return (SiftPbLeafArgs) {.p = {((const PlaceHolderVar *) p0)->phexpr}};
		case 8: return (SiftPbLeafArgs) {.p = {((const GroupingFunc *) p0)->refs}};
		case 11: return (SiftPbLeafArgs) {.p = {((const NullTest *) p0)->arg}, .u = {((const NullTest *) p0)->argisrow, (uint64) ((const NullTest *) p0)->nulltesttype}};
		case 12: return (SiftPbLeafArgs) {.p = {((const BoolExpr *) p0)->args}, .u = {(uint64) ((const BoolExpr *) p0)->boolop}};
		case 14: return (SiftPbLeafArgs) {.p = {((const CommonTableExpr *) p0)->ctename}, .u = {((const CommonTableExpr *) p0)->cterecursive}};
		case 15: return (SiftPbLeafArgs) {.p = {i0 < list_length(((const PlannerInfo *) p1)->cte_plan_ids) && list_nth_int(((const PlannerInfo *) p1)->cte_plan_ids, (int) i0) > 0 ? list_nth(((const PlannerInfo *) p0)->glob->subroots, list_nth_int(((const PlannerInfo *) p1)->cte_plan_ids, (int) i0) - 1) : NULL}};
		case 16: return (SiftPbLeafArgs) {.p = {((const RelabelType *) p0)->arg}};
		case 17: return (SiftPbLeafArgs) {.p = {((const PlannerInfo *) p0)->agginfos}};
		case 18: return (SiftPbLeafArgs) {.p = {linitial(((const AggInfo *) p0)->aggrefs)}, .i = {((const AggInfo *) p0)->transno}};
		case 20: return (SiftPbLeafArgs) {.p = {((const FromExpr *) p0)->fromlist, ((const FromExpr *) p0)->quals}};
		case 21: return (SiftPbLeafArgs) {.p = {((const JoinExpr *) p0)->larg, ((const JoinExpr *) p0)->rarg, ((const JoinExpr *) p0)->quals}, .u = {(uint64) ((const JoinExpr *) p0)->jointype}};
		case 22: return (SiftPbLeafArgs) {.p = {((const SubLink *) p0)->subselect}, .u = {(uint64) ((const SubLink *) p0)->subLinkType}};
		case 23: return (SiftPbLeafArgs) {.p = {((const PlannerInfo *) p0)->processed_tlist, ((const PlannerInfo *) p0)->parse->havingQual}, .u = {sift_catalog()->score_func, sift_catalog()->max_score_func}};
		case 24: return (SiftPbLeafArgs) {.p = {((const WindowClause *) p0)->startOffset, ((const WindowClause *) p0)->endOffset, ((const WindowClause *) p0)->orderClause, ((const WindowClause *) p0)->partitionClause}, .u = {((const WindowClause *) p0)->winref}, .i = {((const WindowClause *) p0)->frameOptions}};
		case 25: return (SiftPbLeafArgs) {.u = {((const WindowFunc *) p0)->winfnoid, ((const WindowFunc *) p0)->winref}};
		case 26: return (SiftPbLeafArgs) {.p = {((const IndexOptInfo *) p0)->indexkeys}};
		case 27: return (SiftPbLeafArgs) {.d = {(i0 >= 0 && i0 < ((const IndexOptInfo *) p1)->ncolumns && ((const IndexOptInfo *) p1)->indexkeys[i0] > 0 && (((const IndexOptInfo *) p1)->opcintype[i0] == TEXTOID || ((const IndexOptInfo *) p1)->opcintype[i0] == VARCHAROID || ((const IndexOptInfo *) p1)->opcintype[i0] == BPCHAROID) && ((const IndexOptInfo *) p1)->indexkeys[i0] <= ((const RelOptInfo *) p0)->max_attr) ? (double) ((const RelOptInfo *) p0)->attr_widths[((const IndexOptInfo *) p1)->indexkeys[i0] - ((const RelOptInfo *) p0)->min_attr] : 0.0}};
		default: return (SiftPbLeafArgs) {0};
	}
}

static SiftPbLeafArgs
q_pg_struct(uint32 op, void *p0, uint64 u0, int64 i0)
{
	switch (op)
	{
		case 3: return (SiftPbLeafArgs) {.p = {list_nth(p0, (int) i0)}};
		case 15: return (SiftPbLeafArgs) {.u = {(uint64) sift_enable_agg | ((uint64) sift_planning_without_sift_agg << 1) | ((uint64) sift_enable_scan << 2) | ((uint64) sift_agg_scope << 3) | ((uint64) sift_agg_force << 4) | ((uint64) sift_agg_exact_float << 5) | ((uint64) sift_enable_col_scan << 6) | ((uint64) parallel_leader_participation << 7) | ((uint64) sift_explain_refusals << 8) | ((uint64) enable_hashjoin << 9), (uint64) sift_format_version, sift_planner_epoch}, .i = {max_parallel_workers_per_gather, work_mem}};
		case 16: return (SiftPbLeafArgs) {.u = {(uint64) sift_f2_granule_rows()}, .d = {cpu_operator_cost, cpu_tuple_cost, cpu_index_tuple_cost, random_page_cost, seq_page_cost}};
		case 20: return (SiftPbLeafArgs) {.u = {sift_catalog()->col_am, sift_catalog()->scope_am, sift_catalog()->tbl_am, sift_catalog()->preagg_am, sift_catalog()->proj_am, sift_catalog()->match_op, sift_catalog()->match_func, sift_catalog()->match_idx_func}};
		case 21: return (SiftPbLeafArgs) {.p = {((const PlannerInfo *) p0)->parse, ((const PlannerInfo *) p0)->all_baserels, ((const PlannerInfo *) p0)->processed_groupClause, ((const PlannerInfo *) p0)->rowMarks, ((const PlannerInfo *) p0)->eq_classes, ((const PlannerInfo *) p0)->upper_targets[UPPERREL_GROUP_AGG] ? ((const PlannerInfo *) p0)->upper_targets[UPPERREL_GROUP_AGG]->exprs : NIL, ((const PlannerInfo *) p0)->parent_root}, .u = {((const PlannerInfo *) p0)->glob != NULL && ((const PlannerInfo *) p0)->glob->parallelModeOK}, .i = {((const PlannerInfo *) p0)->simple_rel_array_size, ((const PlannerInfo *) p0)->query_level}};
		case 22: return (SiftPbLeafArgs) {.p = {planner_rt_fetch((Index) u0, (PlannerInfo *) p0)}};
		case 23: return (SiftPbLeafArgs) {.p = {((const PlannerInfo *) p0)->simple_rel_array[i0]}};
		case 24: return (SiftPbLeafArgs) {.p = {((const Query *) p0)->rtable, ((const Query *) p0)->limitCount}, .u = {(uint64) ((const Query *) p0)->commandType, (uint64) ((const Query *) p0)->hasAggs | ((uint64) ((const Query *) p0)->hasWindowFuncs << 1) | ((uint64) ((const Query *) p0)->hasTargetSRFs << 2) | ((uint64) ((const Query *) p0)->hasDistinctOn << 3) | ((uint64) ((const Query *) p0)->hasSubLinks << 4) | ((uint64) ((const Query *) p0)->hasRowSecurity << 5), (uint64) ((const Query *) p0)->limitOption}};
		case 25: return (SiftPbLeafArgs) {.p = {((const Query *) p0)->targetList, ((const Query *) p0)->groupClause, ((const Query *) p0)->groupingSets, ((const Query *) p0)->distinctClause, ((const Query *) p0)->havingQual, ((const Query *) p0)->cteList, ((const Query *) p0)->jointree, ((const Query *) p0)->setOperations}};
		case 26: return (SiftPbLeafArgs) {.p = {((const RelOptInfo *) p0)->relids, ((const RelOptInfo *) p0)->reltarget, ((const RelOptInfo *) p0)->lateral_relids, ((const RelOptInfo *) p0)->pathlist, ((const RelOptInfo *) p0)->indexlist, ((const RelOptInfo *) p0)->cheapest_total_path, ((const RelOptInfo *) p0)->part_scheme, ((const RelOptInfo *) p0)->reltarget ? ((const RelOptInfo *) p0)->reltarget->exprs : NIL}, .u = {(uint64) ((const RelOptInfo *) p0)->reloptkind, ((const RelOptInfo *) p0)->relid, ((const RelOptInfo *) p0)->consider_parallel, ((const RelOptInfo *) p0)->pages, ((const RelOptInfo *) p0)->reltablespace}, .d = {((const RelOptInfo *) p0)->tuples, ((const RelOptInfo *) p0)->rows, ((const RelOptInfo *) p0)->allvisfrac, ((const RelOptInfo *) p0)->baserestrictcost.startup, ((const RelOptInfo *) p0)->baserestrictcost.per_tuple}};
		case 27: return (SiftPbLeafArgs) {.p = {((const RelOptInfo *) p0)->baserestrictinfo, ((const RelOptInfo *) p0)->joininfo, ((const RelOptInfo *) p0)->statlist, ((const RelOptInfo *) p0)->subroot, ((const RelOptInfo *) p0)->cheapest_startup_path}};
		case 28: return (SiftPbLeafArgs) {.p = {((const RangeTblEntry *) p0)->tablesample, ((const RangeTblEntry *) p0)->securityQuals, ((const RangeTblEntry *) p0)->subquery, ((const RangeTblEntry *) p0)->functions, ((const RangeTblEntry *) p0)->values_lists, ((const RangeTblEntry *) p0)->ctename}, .u = {(uint64) ((const RangeTblEntry *) p0)->rtekind, (uint64) (unsigned char) ((const RangeTblEntry *) p0)->relkind, (uint64) ((const RangeTblEntry *) p0)->inh | ((uint64) ((const RangeTblEntry *) p0)->lateral << 1) | ((uint64) ((const RangeTblEntry *) p0)->self_reference << 2) | ((uint64) ((const RangeTblEntry *) p0)->funcordinality << 3), ((const RangeTblEntry *) p0)->relid, ((const RangeTblEntry *) p0)->ctelevelsup}};
		case 29: return (SiftPbLeafArgs) {.p = {((const IndexOptInfo *) p0)->indpred, ((const IndexOptInfo *) p0)->indrestrictinfo}, .u = {((const IndexOptInfo *) p0)->indexoid, ((const IndexOptInfo *) p0)->relam, ((const IndexOptInfo *) p0)->pages, (uint64) ((const IndexOptInfo *) p0)->hypothetical | ((uint64) ((const IndexOptInfo *) p0)->predOK << 1), ((const IndexOptInfo *) p0)->indexcollations ? ((const IndexOptInfo *) p0)->indexcollations[0] : InvalidOid}, .i = {((const IndexOptInfo *) p0)->ncolumns, ((const IndexOptInfo *) p0)->nkeycolumns}};
		case 30: return (SiftPbLeafArgs) {.p = {((const RestrictInfo *) p0)->clause, ((const RestrictInfo *) p0)->orclause, ((const RestrictInfo *) p0)->clause_relids, ((const RestrictInfo *) p0)->required_relids}, .u = {(uint64) ((const RestrictInfo *) p0)->pseudoconstant | ((uint64) ((const RestrictInfo *) p0)->is_pushed_down << 1) | ((uint64) ((const RestrictInfo *) p0)->can_join << 2)}, .d = {((const RestrictInfo *) p0)->norm_selec}};
		case 31: return (SiftPbLeafArgs) {.u = {(uint32) ((const Var *) p0)->varno, ((const Var *) p0)->vartype, ((const Var *) p0)->varlevelsup, ((const Var *) p0)->varcollid}, .i = {((const Var *) p0)->varattno, ((const Var *) p0)->vartypmod}};
		case 34: return (SiftPbLeafArgs) {.p = {((const Aggref *) p0)->args, ((const Aggref *) p0)->aggorder, ((const Aggref *) p0)->aggdistinct, ((const Aggref *) p0)->aggfilter, ((const Aggref *) p0)->aggargtypes, ((const Aggref *) p0)->aggdirectargs}, .u = {((const Aggref *) p0)->aggfnoid, (uint64) (unsigned char) ((const Aggref *) p0)->aggkind, ((const Aggref *) p0)->agglevelsup, ((const Aggref *) p0)->aggtype, (uint64) ((const Aggref *) p0)->aggstar | ((uint64) ((const Aggref *) p0)->aggvariadic << 1) | ((uint64) ((const Aggref *) p0)->aggpresorted << 2)}, .i = {((const Aggref *) p0)->location}};
		case 36: return (SiftPbLeafArgs) {.p = {((const SubscriptingRef *) p0)->refexpr, ((const SubscriptingRef *) p0)->refassgnexpr, ((const SubscriptingRef *) p0)->refupperindexpr, ((const SubscriptingRef *) p0)->reflowerindexpr}};
		case 37: return (SiftPbLeafArgs) {.p = {((const TargetEntry *) p0)->expr}, .u = {((const TargetEntry *) p0)->ressortgroupref, ((const TargetEntry *) p0)->resjunk}, .i = {((const TargetEntry *) p0)->resno}};
		case 38: return (SiftPbLeafArgs) {.u = {((const SortGroupClause *) p0)->tleSortGroupRef, ((const SortGroupClause *) p0)->eqop, ((const SortGroupClause *) p0)->sortop}};
		case 39: return (SiftPbLeafArgs) {.p = {((const Path *) p0)->parent, ((const Path *) p0)->param_info}, .u = {map_node_tag(((const Path *) p0)->pathtype), ((const Path *) p0)->parallel_aware}, .i = {((const Path *) p0)->parallel_workers}, .d = {((const Path *) p0)->rows, ((const Path *) p0)->startup_cost, ((const Path *) p0)->total_cost}};
		case 41: return (SiftPbLeafArgs) {.p = {((const Plan *) p0)->lefttree, ((const Plan *) p0)->righttree, ((const Plan *) p0)->targetlist, ((const Plan *) p0)->qual, ((const Plan *) p0)->initPlan, ((const Plan *) p0)->extParam}, .u = {((const Plan *) p0)->parallel_aware}, .d = {((const Plan *) p0)->plan_rows, ((const Plan *) p0)->total_cost}};
		case 43: return (SiftPbLeafArgs) {.p = {((const PlannedStmt *) p0)->planTree, ((const PlannedStmt *) p0)->subplans, ((const PlannedStmt *) p0)->rtable}, .u = {(uint64) ((const PlannedStmt *) p0)->commandType}};
		case 45: return (SiftPbLeafArgs) {.u = {RelationGetRelid((Relation) p0), ((Relation) p0)->rd_rel->relam, ((Relation) p0)->rd_index != NULL, ((Relation) p0)->rd_index ? ((Relation) p0)->rd_index->indrelid : InvalidOid}, .i = {((Relation) p0)->rd_index ? ((Relation) p0)->rd_index->indkey.values[0] : 0}};
		case 51: return u0 == 0 ? (SiftPbLeafArgs) {.p = {((const SiftScopeMemoRing *) p0)->ring}, .u = {((const SiftScopeMemoRing *) p0)->stride}, .i = {((const SiftScopeMemoRing *) p0)->n}} : (SiftPbLeafArgs) {.p = {((const SiftScopeMemoSlot *) p0)->cx}, .u = {((const SiftScopeMemoSlot *) p0)->used, ((const SiftScopeMemoSlot *) p0)->cx && sift_cache_used_in_xact(((const SiftScopeMemoSlot *) p0)->used)}};
		case 52: return (SiftPbLeafArgs) {.p = {((AggPlan *) p0)->root, ((AggPlan *) p0)->rel, &((AggPlan *) p0)->spec, ((AggPlan *) p0)->out, ((AggPlan *) p0)->xseed, ((AggPlan *) p0)->scan_tlist, ((AggPlan *) p0)->key_bit}, .u = {(uint64) ((AggPlan *) p0)->in_filter | ((uint64) ((AggPlan *) p0)->batch_ok << 1) | ((uint64) (((AggPlan *) p0)->xseed && ((AggPlan *) p0)->xseed->unnest) << 2)}, .i = {((AggPlan *) p0)->xseed ? ((AggPlan *) p0)->xseed->ndims : 0}};
		case 53: return (SiftPbLeafArgs) {.p = {(void *) ((const SiftAggSpec *) p0)->set_mask}, .u = {0, 0, 0, ((const SiftAggSpec *) p0)->tid_range, ((const SiftAggSpec *) p0)->tid_lo, ((const SiftAggSpec *) p0)->tid_hi}, .i = {((const SiftAggSpec *) p0)->nkeys, ((const SiftAggSpec *) p0)->naggs, ((const SiftAggSpec *) p0)->nsets}};
		case 55: return (SiftPbLeafArgs) {.u = {((const SiftRefusalCandidate *) p0)->indexoid, ((const SiftRefusalCandidate *) p0)->amoid}, .i = {((const SiftRefusalCandidate *) p0)->cube_ordinal}, .d = {((const SiftRefusalCandidate *) p0)->coverage, ((const SiftRefusalCandidate *) p0)->linked_ratio}};
		case 57: return (SiftPbLeafArgs) {.p = {(void *) ((const SiftTextQual *) p0)->bytes, (void *) &((const SiftTextQual *) p0)->needle}, .u = {(uint64) ((const SiftTextQual *) p0)->like | ((uint64) ((const SiftTextQual *) p0)->negate << 1), (uint64) ((const SiftTextQual *) p0)->shape, ((const SiftTextQual *) p0)->len}};
		case 60: return (SiftPbLeafArgs) {.u = {(uint64) ((const SiftAggCall *) p0)->kind, ((const SiftAggCall *) p0)->arg.typid}, .i = {((const SiftAggCall *) p0)->arg.jleaf}};
		case 61: return (SiftPbLeafArgs) {.p = {GetMemoryChunkContext(p0)}};
		default: return (SiftPbLeafArgs) {0};
	}
}

uint64
sift_pb_leaf_query(uint32 op, SiftPbLeafArgs *a)
{
	switch (op)
	{
		case 1: return a->p[0] ? map_node_tag(nodeTag(a->p[0])) : 0;
		case 2: return (uint64) list_length(a->p[0]);
		case 4: return (uint64) (int64) list_nth_int(a->p[0], (int) a->i[0]);
		case 5: return (uint64) list_nth_oid(a->p[0], (int) a->i[0]);
		case 6: return (list_nth_cell(a->p[0], (int) a->i[0])->ptr_value = a->p[1], 0);
		case 7: return list_member_ptr(a->p[0], a->p[1]);
		case 8: return list_member_int(a->p[0], (int) a->i[0]);
		case 9: return list_member_oid(a->p[0], (Oid) a->u[0]);
		case 10: return a->u[0] == 0 ? bms_is_empty(a->p[0]) : a->u[0] == 1 ? (uint64) bms_num_members(a->p[0]) : (uint64) bms_membership(a->p[0]);
		case 11: return (uint64) (int64) bms_next_member(a->p[0], (int) a->i[0]);
		case 12: return bms_is_member((int) a->i[0], a->p[0]);
		case 13: return a->u[0] == 0 ? bms_equal(a->p[0], a->p[1]) : bms_is_subset(a->p[0], a->p[1]);
		case 14: return (*(SiftRsPbCostParams *) a->p[0] = (SiftRsPbCostParams) {seq_page_cost, random_page_cost, cpu_tuple_cost, cpu_index_tuple_cost, cpu_operator_cost, parallel_setup_cost, parallel_tuple_cost, (double) effective_cache_size, (double) NBuffers, (uint64_t) Max(work_mem, 64) * 1024ULL, (uint64_t) ((double) ((uint64_t) Max(work_mem, 64) * 1024ULL) * hash_mem_multiplier), max_parallel_workers_per_gather, (uint32_t) sift_f2_granule_rows()}, 0);
		case 18: return (a->u[0] == 0 ? (sift_explain_refusals = a->u[1] != 0) : a->u[0] == 1 ? (sift_planning_without_sift_agg = a->u[1] != 0) : (enable_hashjoin = a->u[1] != 0), 0);
		case 19: return a->u[0] == 0 ? (uint64) sift_limit(pivot_filters, SIFT_PIVOT_MAX_FILTERS) : a->u[0] == 1 ? (uint64) sift_limit(agg_text_arms, SIFT_AGG_TEXT_MAX_ARMS) : (uint64) sift_limit(win_offset, SIFT_WIN_MAX_OFFSET);
		case 32:
			{
				const Const *c = a->p[0];
				int64		iv = !c->constisnull ? (c->consttype == INT2OID ? DatumGetInt16(c->constvalue) : (c->consttype == INT4OID || c->consttype == DATEOID) ? DatumGetInt32(c->constvalue) : (c->consttype == INT8OID || c->consttype == TIMESTAMPOID || c->consttype == TIMESTAMPTZOID) ? DatumGetInt64(c->constvalue) : 0) : 0;
				double		dv = !c->constisnull ? (c->consttype == FLOAT4OID ? sift_f4_datum_wide(c->constvalue) : c->consttype == FLOAT8OID ? DatumGetFloat8(c->constvalue) : 0.0) : 0.0;
				uint64		u3 = !c->constisnull && c->consttype == TIDOID ? (((uint64) ItemPointerGetBlockNumberNoCheck(DatumGetItemPointer(c->constvalue)) << 16) | ItemPointerGetOffsetNumberNoCheck(DatumGetItemPointer(c->constvalue))) : (!c->constisnull && c->consttype == OIDOID ? DatumGetObjectId(c->constvalue) : 0);

				return (*a = (SiftPbLeafArgs) {.u = {c->consttype, c->constisnull, c->constbyval, u3}, .i = {iv, c->constlen}, .d = {dv}}, 0);
			}
		case 33:
			return (*a = IsA(a->p[0], OpExpr) ? (SiftPbLeafArgs) {.p = {((const OpExpr *) a->p[0])->args}, .u = {((const OpExpr *) a->p[0])->opno, ((const OpExpr *) a->p[0])->opfuncid, ((const OpExpr *) a->p[0])->inputcollid}} : IsA(a->p[0], FuncExpr) ? (SiftPbLeafArgs) {.p = {((const FuncExpr *) a->p[0])->args}, .u = {((const FuncExpr *) a->p[0])->funcresulttype, ((const FuncExpr *) a->p[0])->funcid}} : (SiftPbLeafArgs) {.p = {((const ScalarArrayOpExpr *) a->p[0])->args}, .u = {((const ScalarArrayOpExpr *) a->p[0])->opno, ((const ScalarArrayOpExpr *) a->p[0])->opfuncid, ((const ScalarArrayOpExpr *) a->p[0])->inputcollid, ((const ScalarArrayOpExpr *) a->p[0])->useOr}}, 0);
		case 35: return (((Aggref *) a->p[0])->location = (int) a->i[0], 0);
		case 40:
			{
				const Path *p = a->p[0];

				a->p[0] = IsA(p, ProjectionPath) ? ((const ProjectionPath *) p)->subpath : IsA(p, GatherPath) ? ((const GatherPath *) p)->subpath : IsA(p, GatherMergePath) ? ((const GatherMergePath *) p)->subpath : IsA(p, LimitPath) ? ((const LimitPath *) p)->subpath : IsA(p, SubqueryScanPath) ? ((const SubqueryScanPath *) p)->subpath : IsA(p, SortPath) ? ((const SortPath *) p)->subpath : IsA(p, IncrementalSortPath) ? ((const IncrementalSortPath *) p)->spath.subpath : IsA(p, MemoizePath) ? ((const MemoizePath *) p)->subpath : IsA(p, AggPath) ? ((const AggPath *) p)->subpath : IsA(p, UniquePath) ? ((const UniquePath *) p)->subpath : IsA(p, MaterialPath) ? ((const MaterialPath *) p)->subpath : IsA(p, BitmapHeapPath) ? ((const BitmapHeapPath *) p)->bitmapqual : IsA(p, IndexPath) ? (void *) ((const IndexPath *) p)->indexinfo : IsA(p, CustomPath) ? (void *) ((const CustomPath *) p)->custom_paths : (IsA(p, NestPath) || IsA(p, MergePath) || IsA(p, HashPath)) ? (void *) ((const JoinPath *) p)->outerjoinpath : NULL;
				a->p[1] = IsA(p, IndexPath) ? (void *) ((const IndexPath *) p)->indexclauses : (IsA(p, NestPath) || IsA(p, MergePath) || IsA(p, HashPath)) ? (void *) ((const JoinPath *) p)->innerjoinpath : NULL;
				return 0;
			}
		case 42:
			{
				const Plan *p = a->p[0];

				if (IsA(p, IndexScan) || IsA(p, IndexOnlyScan))
					*a = (SiftPbLeafArgs) {.p = {IsA(p, IndexScan) ? ((const IndexScan *) p)->indexqual : ((const IndexOnlyScan *) p)->indexqual}, .u = {IsA(p, IndexScan) ? ((const IndexScan *) p)->indexid : ((const IndexOnlyScan *) p)->indexid, ((const Scan *) p)->scanrelid}};
				else if (IsA(p, HashJoin) || IsA(p, MergeJoin))
					*a = (SiftPbLeafArgs) {.p = {IsA(p, HashJoin) ? ((const HashJoin *) p)->hashclauses : ((const MergeJoin *) p)->mergeclauses, ((const Join *) p)->joinqual}, .u = {(uint64) ((const Join *) p)->jointype}};
				else if (IsA(p, FunctionScan))
					*a = (SiftPbLeafArgs) {.p = {((const FunctionScan *) p)->functions}, .u = {0, ((const Scan *) p)->scanrelid}};
				else if (IsA(p, CteScan))
					a->i[0] = ((const CteScan *) p)->ctePlanId;
				else if (IsA(p, BitmapIndexScan))
					a->u[0] = ((const BitmapIndexScan *) p)->indexid;
				else if (IsA(p, BitmapHeapScan))
					a->u[1] = ((const Scan *) p)->scanrelid;
				else
					a->p[0] = IsA(p, CustomScan) ? (void *) ((const CustomScan *) p)->custom_plans : IsA(p, SubqueryScan) ? (void *) ((const SubqueryScan *) p)->subplan : IsA(p, Append) ? (void *) ((const Append *) p)->appendplans : IsA(p, MergeAppend) ? (void *) ((const MergeAppend *) p)->mergeplans : IsA(p, BitmapAnd) ? (void *) ((const BitmapAnd *) p)->bitmapplans : IsA(p, BitmapOr) ? (void *) ((const BitmapOr *) p)->bitmapplans : IsA(p, NestLoop) ? (void *) ((const NestLoop *) p)->nestParams : NULL;
				return 0;
			}
		case 44:
			switch (a->u[0])
			{
				case 2: return (uint64) ((const IndexClause *) a->p[0])->indexcol;
				case 4: return (uint64) ((const SubPlan *) a->p[0])->plan_id;
				case 6: return (uint64) ((const JoinExpr *) a->p[0])->jointype;
				case 9: return (uint64) ((const PlaceHolderVar *) a->p[0])->phid;
				case 10: return (uint64) ((const Param *) a->p[0])->paramkind;
				case 13: return (uint64) (unsigned char) ((const StatisticExtInfo *) a->p[0])->kind;
				case 19: return ((const IndexOptInfo *) a->p[0])->opfamily[a->i[0]];
				default: return (*a = q_misc_struct(a->u[0], a->p[0], a->p[1], a->i[0]), 0);
			}
		case 48: return q_sift_id(a->u[0], a->p[0]);
		case 50:
			if (a->u[0] == 0)
				SIFT_PLAN_COUNT(specs);
			else
				SIFT_PLAN_COUNT(legs);
			return 0;
		case 54: return (((SiftAggSpec *) a->p[0])->tid_range = true, ((SiftAggSpec *) a->p[0])->tid_lo = a->u[1], ((SiftAggSpec *) a->p[0])->tid_hi = a->u[2], 0);
		case 56: return (uint64) ((TupleDesc) a->p[0])->natts;
		case (57 | 0x8000): return (*(SiftTextQual *) a->p[0] = (SiftTextQual) {.like = (a->u[0] & 1) != 0, .negate = (a->u[0] & 2) != 0, .shape = (SiftLikeShape) a->u[1], .bytes = a->p[1], .len = (uint32) a->u[2]}, 0);
		case 62:
			if (a->u[0] == 0)
				((TargetEntry *) a->p[0])->expr = a->p[1];
			else if (a->u[0] == 1)
				((PlaceHolderVar *) a->p[0])->phexpr = a->p[1];
			else if (a->u[0] == 2)
				((RelOptInfo *) a->p[0])->rows = a->d[0];
			else if (a->u[0] == 3)
				((FromExpr *) a->p[0])->quals = a->p[1];
			else if (a->u[0] == 4)
				((Query *) a->p[0])->targetList = a->p[1], ((Query *) a->p[0])->havingQual = a->p[2];
			return 0;
		case 63:
#if PG_VERSION_NUM >= 180000
			return ((const RangeTblEntry *) a->p[0])->rtekind == RTE_GROUP;
#else
			return 0;
#endif
		default: return (*a = q_pg_struct(op, a->p[0], a->u[0], a->i[0]), 0);
	}
}

/* ---- Core throwing PG leaf helpers (single SIFT_HOST_TRY) ---- */

static void *
op_mem_list_bms(uint32 op, SiftPbLeafArgs *a)
{
	if (op == 1)
		switch (a->u[0])
		{
			case 0: return MemoryContextSwitchTo(a->p[0]);
			case 1: return (MemoryContextReset(a->p[0]), (void *) NULL);
			case 2: return (MemoryContextDelete(a->p[0]), (void *) NULL);
			case 3: return palloc((Size) a->u[1]);
			case 4: return palloc0((Size) a->u[1]);
			case 5: return (pfree(a->p[0]), (void *) NULL);
			case 6: return sift_mem_allocset_create(CurrentMemoryContext, "sift explain derived");
			case 7: return sift_mem_allocset_create(CurrentMemoryContext, "sift cost compare");
			case 8:
				{
					MemoryContextCallback *cb = MemoryContextAlloc(a->p[0], sizeof(*cb));

					*cb = (MemoryContextCallback) {.func = pb_normal_rels_reset, .arg = a->p[0]};
					return (MemoryContextRegisterResetCallback(a->p[0], cb), (void *) NULL);
				}
			default: return NULL;
		}
	if (op == 2)
		switch (a->u[0])
		{
			case 0: return lappend(a->p[0], a->p[1]);
			case 1: return lappend_int(a->p[0], (int) a->i[0]);
			case 2: return lappend_oid(a->p[0], (Oid) a->u[1]);
			case 3: return list_copy(a->p[0]);
			case 4: return list_concat(a->p[0], a->p[1]);
			case 9: return (list_free(a->p[0]), (void *) NULL);
			case 10: return list_make1(a->p[0]);
			case 11: return list_make2(a->p[0], a->p[1]);
			case 12: return list_make3(a->p[0], a->p[1], a->p[2]);
			case 15: return list_make1_oid((Oid) a->u[1]);
			case 17: return list_copy_tail(a->p[0], (int) a->i[0]);
			default: return NULL;
		}
	switch (a->u[0])
	{
		case 0: return bms_add_member(a->p[0], (int) a->i[0]);
		case 2: return bms_del_members(a->p[0], a->p[1]);
		case 3: return bms_union(a->p[0], a->p[1]);
		case 5: return bms_difference(a->p[0], a->p[1]);
		case 7: return (bms_free(a->p[0]), (void *) NULL);
		default: return NULL;
	}
}

static uint64
op_pred_cat(uint32 op, SiftPbLeafArgs *a)
{
	if (op == 4)
		switch (a->u[0])
		{
			case 0: return equal(a->p[0], a->p[1]);
			case 1: return contain_var_clause(a->p[0]);
			case 2: return contain_vars_of_level(a->p[0], (int) a->i[0]);
			case 3: return contain_aggs_of_level(a->p[0], (int) a->i[0]);
			case 4: return contain_volatile_functions(a->p[0]);
			case 5: return contain_subplans(a->p[0]);
			case 6: return expression_returns_set(a->p[0]);
			case 7: return is_parallel_safe(a->p[0], a->p[1]);
			case 10: return list_member(a->p[0], a->p[1]);
			default: return 0;
		}
	if (op == 1002)
		switch (a->u[0])
		{
			case 0: return get_opcode((Oid) a->u[1]);
			case 1: return get_oprrest((Oid) a->u[1]);
			case 2: return (uint64) get_op_opfamily_strategy((Oid) a->u[1], (Oid) a->u[2]);
			case 6: return (uint64) (int64) get_attnum((Oid) a->u[1], a->p[0]);
			case 7: return get_rel_relam((Oid) a->u[1]);
			case 8: return (uint64) (unsigned char) get_rel_relkind((Oid) a->u[1]);
			case 10: return get_func_namespace((Oid) a->u[1]);
			case 14: return get_commutator((Oid) a->u[1]);
			case 17: return get_index_am_oid(pnstrdup(a->p[0], (Size) a->u[1]), true);
			case 18: return get_range_subtype((Oid) a->u[1]);
			default: return 0;
		}
	Query	   *q = a->p[0];

	switch (a->u[0])
	{
		case 0: return sift_pt_run(1, NULL, sift_pb_all_rewrite_ext_cb, SIFT_U64S(SIFT_U64(q))) != 0;
		case 1: return sift_pt_run(2, NULL, NULL, SIFT_U64S(SIFT_U64(q))) != 0;
		case 2: return sift_agg_having_filter_push(q);
		case 3: return sift_agg_distinct_key_presence(q);
		case 4: return sift_agg_cte_lineage_rewrite(q);
		case 5: return sift_agg_inline_laterals(q);
		case 6: return sift_agg_inline_mappings(q);
		case 7: return sift_agg_place_dimension_unnests(q);
		case 8: return sift_agg_flat_decorrelate(q);
		case 9: return sift_agg_mark_join_unnest(q, true);
		case 10: return sift_agg_exists_lookup_rewrite(q);
		case 11: return sift_agg_invert_parents(q);
		case 12: return sift_agg_left_join_partials(q);
		case 14: return sift_agg_lateral_union(q);
		case 15: return sift_pt_run(17, NULL, sift_pb_shared_reduce_ext_cb, SIFT_U64S(SIFT_U64(q))) != 0;
		case 16: return sift_agg_union_partials(q);
		case 17: return sift_agg_window_cut(q);
		case 18: return sift_agg_first_value_distinct(q);
		case 19: return sift_agg_key_push(q);
		case 20: return sift_agg_pk_strip(q);
		case 22: return sift_agg_distinct_semi_scope(q);
		case 99: return sift_cte_prune_materialized_outputs(q);
		default: return 0;
	}
}

static SiftPbLeafArgs
op_extract_sel_win(uint32 op, SiftPbLeafArgs *a)
{
	if (op == 1001)
		switch (a->u[0])
		{
			case 0: return (SiftPbLeafArgs) {.p = {get_opname((Oid) a->u[1])}};
			case 1: return (SiftPbLeafArgs) {.p = {get_attname((Oid) a->u[1], (AttrNumber) a->i[0], true)}};
			case 2: return (SiftPbLeafArgs) {.p = {get_rel_name((Oid) a->u[1])}};
			case 4: return (SiftPbLeafArgs) {.p = {get_func_name((Oid) a->u[1])}};
			case 6: return (SiftPbLeafArgs) {.p = {(void *) quote_identifier(a->p[0])}};
			default: return (SiftPbLeafArgs) {0};
		}
	if (op == 1004)
	{
		Cost		rn = 0, sq = 0;
		QualCost	qc = {0, 0};

		switch (a->u[0])
		{
			case 0: return (get_tablespace_page_costs((Oid) a->u[1], &rn, &sq), (SiftPbLeafArgs) {.d = {rn, sq}});
			case 1: return (SiftPbLeafArgs) {.d = {clauselist_selectivity(a->p[0], a->p[1], (int) a->i[0], JOIN_INNER, NULL)}};
			case 2: return (SiftPbLeafArgs) {.d = {index_pages_fetched(a->d[0], (BlockNumber) a->d[1], a->d[2], a->p[0])}};
			case 3: return (cost_qual_eval_node(&qc, a->p[0], a->p[1]), (SiftPbLeafArgs) {.d = {qc.startup, qc.per_tuple}});
			case 4: return (SiftPbLeafArgs) {.d = {clause_selectivity(a->p[0], a->p[1], (int) a->i[0], JOIN_INNER, NULL)}};
			case 5: return (SiftPbLeafArgs) {.d = {estimate_num_groups(a->p[0], a->p[1], a->d[0], NULL, NULL)}};
			default: return (SiftPbLeafArgs) {0};
		}
	}
	if (op == 1014)
		switch (a->u[0])
		{
			case 0: return (SiftPbLeafArgs) {.u = {agg_node_has_outer_ref(a->p[0], 0)}};
			case 1: return (SiftPbLeafArgs) {.u = {sift_cte_planner_replaces(a->p[0], NULL)}};
			case 2: return get_tle_by_resno(a->p[0], (AttrNumber) a->i[0]) ? (SiftPbLeafArgs) {.p = {get_tle_by_resno(a->p[0], (AttrNumber) a->i[0])->expr}, .u = {1 | ((uint64) get_tle_by_resno(a->p[0], (AttrNumber) a->i[0])->resjunk << 1), get_tle_by_resno(a->p[0], (AttrNumber) a->i[0])->ressortgroupref}} : (SiftPbLeafArgs) {0};
			case 3: return (SiftPbLeafArgs) {.p = {get_sortgroupclause_expr(a->p[0], a->p[1])}};
			case 4: return (SiftPbLeafArgs) {.p = {pull_var_clause(a->p[0], PVC_RECURSE_AGGREGATES | PVC_RECURSE_WINDOWFUNCS | PVC_RECURSE_PLACEHOLDERS)}};
			case 5: return (SiftPbLeafArgs) {.u = {sift_cte_quals_ec_safe(a->p[0], (uint8) a->i[0])}};
			case 6: return (SiftPbLeafArgs) {.p = {make_ands_implicit(a->p[0])}};
			case 7: return (SiftPbLeafArgs) {.u = {contain_window_function(a->p[0])}};
			case 8: return (SiftPbLeafArgs) {.u = {sift_cte_inlined(a->p[0])}};
			case 9: return (SiftPbLeafArgs) {.p = {sift_cte_folded_query_cached(a->p[0], a->p[1])}};
			default: return (SiftPbLeafArgs) {0};
		}
	Bitmapset  *b = NULL;

	switch (a->u[0])
	{
		case 0: return (SiftPbLeafArgs) {.p = {pull_var_clause(a->p[0], PVC_RECURSE_PLACEHOLDERS)}};
		case 1: return (pull_varattnos(a->p[0], (Index) a->u[1], &b), (SiftPbLeafArgs) {.p = {b}});
		case 2: return (SiftPbLeafArgs) {.u = {bms_is_subset(pull_varnos(a->p[0], a->p[1]), a->p[2])}};
		case 3: return (SiftPbLeafArgs) {.p = {pull_paramids(a->p[0])}};
		case 4:
			{
				List	   *ac = extract_actual_clauses(a->p[0], false);

				return (SiftPbLeafArgs) {.p = {pull_var_clause((Node *) ac, PVC_RECURSE_PLACEHOLDERS), ac}};
			}
		case 5: return (SiftPbLeafArgs) {.p = {list_concat_unique(NIL, pull_var_clause(a->p[0], PVC_RECURSE_PLACEHOLDERS))}};
		case 6:
			foreach_node(Var, v, pull_var_clause(a->p[0], 0))
				if (type_is_array(v->vartype))
					b = bms_add_member(b, v->varattno - FirstLowInvalidHeapAttributeNumber);
			return (SiftPbLeafArgs) {.u = {(uint64) bms_num_members(b)}};
		case 7:
			b = a->p[1];
			pull_varattnos(a->p[0], SIFT_AGG_BQ_RELID, &b);
			ChangeVarNodes(a->p[0], SIFT_AGG_BQ_RELID, (int) a->u[1], 0);
			return (SiftPbLeafArgs) {.p = {b}};
		case 8: return (SiftPbLeafArgs) {.p = {make_ands_explicit(a->p[0])}};
		case 9: return (SiftPbLeafArgs) {.p = {make_ands_implicit(a->p[0])}};
		case 10: return (SiftPbLeafArgs) {.p = {copyObjectImpl(a->p[0])}};
		case 11: return (SiftPbLeafArgs) {.p = {pull_var_clause(a->p[0], PVC_INCLUDE_WINDOWFUNCS | PVC_RECURSE_PLACEHOLDERS)}};
		case 12: return (set_opfuncid(a->p[0]), (SiftPbLeafArgs) {0});
		case 14: return (SiftPbLeafArgs) {.p = {get_sortgrouplist_exprs(a->p[0], a->p[1])}};
		case 15: return (SiftPbLeafArgs) {.p = {get_sortgroupclause_expr(a->p[0], a->p[1])}};
		case 16: return (SiftPbLeafArgs) {.p = {get_tle_by_resno(a->p[0], (AttrNumber) a->i[0])}};
		case 17: return (SiftPbLeafArgs) {.p = {tlist_member(a->p[0], a->p[1])}};
		case 18: return (SiftPbLeafArgs) {.u = {get_pathtarget_sortgroupref((PathTarget *) a->p[0], (int) a->i[0])}};
		case 19: return (SiftPbLeafArgs) {.u = {exprType(a->p[0])}};
		case 20: return (SiftPbLeafArgs) {.i = {exprTypmod(a->p[0])}};
		default: return (SiftPbLeafArgs) {0};
	}
}

static void *
op_build(SiftPbLeafArgs *a)
{
	switch (a->u[0])
	{
		case 0:
			{
				GroupingFunc *gf = makeNode(GroupingFunc);

				*gf = (GroupingFunc) {.xpr.type = T_GroupingFunc, .args = list_make1(copyObjectImpl(a->p[0])), .refs = list_make1_int((int) a->u[1]), .location = -1};
				return gf;
			}
		case 1:
			{
				OpExpr	   *h = (OpExpr *) make_opclause(Int4EqualOperator, BOOLOID, false, a->p[0], (Expr *) makeConst(INT4OID, -1, InvalidOid, sizeof(int32), Int32GetDatum(0), false, true), InvalidOid, InvalidOid);

				return (set_opfuncid(h), sift_agg_case_when((Node *) h, copyObjectImpl(a->p[1])));
			}
		case 2: return makeNullConst((Oid) a->u[1], (int32) a->i[0], (Oid) a->u[2]);
		case 3:
			{
				Var		   *v = copyObjectImpl(a->p[0]);

				return (v->varno = v->varnosyn = 1, v);
			}
		case 4:
			{
				const Param *p = a->p[0];
				Datum		val = 0;
				int16		len;
				bool		byval;

				get_typlenbyval(p->paramtype, &len, &byval);
				if (p->paramtype == TEXTOID || p->paramtype == VARCHAROID || p->paramtype == BPCHAROID)
					val = PointerGetDatum(cstring_to_text(""));
				else if (p->paramtype == UUIDOID)
					val = PointerGetDatum(palloc0(16));
				else if (p->paramtype == NUMERICOID)
					val = NumericGetDatum(int64_to_numeric(0));
				else if (!byval)
					return copyObjectImpl(a->p[0]);
				return makeConst(p->paramtype, p->paramtypmod, p->paramcollid, len, val, false, byval);
			}
		default: return NULL;
	}
}

SiftStatus
sift_pb_leaf_op(uint32 op, SiftPbLeafArgs *a, SiftErrBuf *err)
{
	SiftStatus	st = SIFT_STATUS_OK;

	SIFT_HOST_TRY(err, st)
	{
		if (op == 1 || op == 2 || op == 3)
			a->p[0] = op_mem_list_bms(op, a);
		else if (op == 4 || op == 1002 || op == 1013)
			a->u[0] = op_pred_cat(op, a);
		else if (op == 5 || op == 1001 || op == 1004 || op == 1014)
			*a = op_extract_sel_win(op, a);
		else if (op == 6)
			a->p[0] = op_build(a);
		else if (op == 7)
		{
			if (a->u[0] == 0)
				a->u[0] = expression_tree_walker(a->p[0], pb_walk_cb, a->p[1]);
			else if (a->u[0] == 1)
				a->u[0] = query_tree_walker(a->p[0], pb_walk_cb, a->p[1], (int) a->i[0]);
			else
				a->p[0] = expression_tree_mutator(a->p[0], pb_mut_cb, a->p[1]);
		}
		else if (op == 8)
		{
			if (a->u[0] == 0)
				a->p[0] = pnstrdup(a->p[0], (Size) a->u[1]);
			else
				appendBinaryStringInfo(a->p[0], a->p[1], (int) a->u[1]);
		}
		else if (op == 9)
			CHECK_FOR_INTERRUPTS();
		else if (op == 10)
			ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("invalid scope option \"%s\": %s", (const char *) a->p[0], (const char *) a->p[1])));
		else
			sift_pb_leaf_op_ext(op, a);
	}
	SIFT_HOST_CATCH();
	return st;
}
