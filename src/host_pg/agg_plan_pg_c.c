/*
 * host_pg/agg_plan_pg_c.c - Unified PG Planner, Path, Plan, PathTarget,
 * PathKey, Deparse, and Explain leaf primitives, plus PG hooks, CustomPath /
 * CustomScan method tables, SQL entrypoints, and `sift_ap_try_fn`.
 */
/* check-memory: allow-allocs planner paths and plans live in the PG planner context */
#include "postgres.h"

#include "optimizer/joininfo.h"
#include "optimizer/pathnode.h"
#include "optimizer/paths.h"
#include "optimizer/placeholder.h"
#include "optimizer/planmain.h"
#include "optimizer/prep.h"
#include "optimizer/restrictinfo.h"
#include "optimizer/tlist.h"
#include "parser/parse_agg.h"
#include "parser/parse_clause.h"
#include "utils/ruleutils.h"

#include "agg/cscan.h"
#include "agg/fuse/keys.h"
#include "agg/join/batch_pipe.h"
#include "agg/join/found.h"
#include "agg/join/pairs.h"
#include "agg/join/push.h"
#include "agg/plan/cte/int.h"
#include "agg/plan/date_shift.h"
#include "agg/plan/host_cb.h"
#include "agg/plan/join.h"
#include "agg/refuse/int.h"
#include "agg/qual/pg.h"
#include "agg/star/keys.h"
#include "host_pg/agg_plan_pg.h"
#include "host_pg/plan_bridge.h"

#ifdef SIFT_TESTING
#include "tcop/tcopprot.h"
#endif

typedef SiftStatus (*ApScopePgCb) (void *ctx, uint32 op, uint64 a, uint64 b, int c, uint64 *out, SiftErrBuf *err);
typedef SiftStatus (*ApScopeExtCb) (void *ctx, uint32 op, uint64 a, uint64 b, int c, const uint64 *in_u64, int n_u64, const int32 *in_i32, int n_i32, uint8 *io_u8, int n_u8, uint64 *out, SiftErrBuf *err);

extern SiftStatus sift_rs_pl_cte_call(uint16_t op, const uint64_t *a, uint32_t na, uint64_t *o, SiftErrBuf *err);
extern SiftStatus sift_rs_pl_rest_plan_path(PlannerInfo *root, RelOptInfo *rel, CustomPath *best, List *tlist, List *clauses, List *custom_plans, Plan **out_plan, SiftErrBuf *err);
extern SiftStatus sift_rs_pl_rest_order_pathlist(PlannerInfo *root, RelOptInfo *rel, Index rti, RangeTblEntry *rte, SiftErrBuf *err);
extern bool sift_rs_pl_rest_ds_has_var(const AggPlan *p, const Expr *e);
extern void sift_rs_pl_rest_ds_add_var(AggPlan *p, Expr *e);
extern SiftStatus sift_ap_try_fn(uint32 sig, void *fn, const uint64 *a, int na, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_rs_scope_ops_run(uint32 entry, void *ctx, ApScopePgCb pg_cb, ApScopeExtCb ext_cb, const uint64 *args, int n_args, uint64 *out_vals, int out_cap, SiftErrBuf *err);
extern SiftStatus sift_rs_scope_plan_path(void *root, void *rel, void *best, void *tlist, void *clauses, void *custom_plans, void **out_plan, SiftErrBuf *err);
extern SiftStatus sift_rs_scope_scan_cb(uint32 op, void *node, void *a, void *b, int c, void **out_ptr, SiftErrBuf *err);
extern SiftStatus sift_rs_union_probe_cb(uint32 op, void *a, void *b, void *c, void *d, void *e, void *f, int g, void **out_ptr, SiftErrBuf *err);
extern SiftStatus sift_scope_pg_cb(void *ctx, uint32 op, uint64 a, uint64 b, int c, uint64 *out, SiftErrBuf *err);
extern uint64 sift_scope_run(uint32 entry, void *ctx, ApScopeExtCb ext_cb, const uint64 *args, int n_args, uint64 *out4);
extern const CustomPathMethods sift_agg_scope_path_methods;
extern const CustomPathMethods sift_agg_scope_union_path_methods;
extern SiftStatus sift_rs_join_cscan_plan(uint32 kind, PlannerInfo *root, RelOptInfo *rel, CustomPath *best, List *tlist, List *clauses, List *custom_plans, Plan **out, SiftErrBuf *err);
extern SiftStatus sift_rs_join_cscan_exec(uint32 kind, uint32 op, void *node, void *a, void *b, int flags, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_rs_join_cb_dispatch(uint32 kind, void *ctx, uint64 a, uint64 b, uint64 *out, SiftErrBuf *err);
extern const CustomPathMethods sift_agg_join_path_methods;
extern const CustomPathMethods sift_agg_asof_path_methods;
extern const CustomPathMethods sift_agg_batch_agg_path_methods;
extern const CustomPathMethods sift_agg_push_path_methods;
extern const CustomScanMethods sift_agg_join_plan_methods;
extern const CustomScanMethods sift_agg_asof_plan_methods;
extern const CustomScanMethods sift_agg_batch_agg_plan_methods;
extern const CustomScanMethods sift_agg_push_plan_methods;

#define AP_P(i) ((void *) (uintptr_t) a[(i)])
#define AP_V0(expr) ((expr), (uint64) 0)

/* ---- 1. PG Hooks, CustomPath/CustomScan Method Tables & SQL Entrypoints ---- */

static Plan *
sift_agg_plan_path_c(PlannerInfo *root, RelOptInfo *rel, CustomPath *best, List *tlist, List *clauses, List *custom_plans)
{
	Plan	   *res = NULL;

	SIFT_RS_CALL(NULL, sift_rs_pl_rest_plan_path(root, rel, best, tlist, clauses, custom_plans, &res, &_sift_eb));
	return res;
}

const CustomPathMethods sift_agg_group_path_methods = {"Sift Aggregate", sift_agg_plan_path_c, NULL};
static set_rel_pathlist_hook_type prev_order_pathlist_hook;

static void
order_pathlist_c(PlannerInfo *root, RelOptInfo *rel, Index rti, RangeTblEntry *rte)
{
	if (prev_order_pathlist_hook)
		prev_order_pathlist_hook(root, rel, rti, rte);
	SIFT_RS_CALL(NULL, sift_rs_pl_rest_order_pathlist(root, rel, rti, rte, &_sift_eb));
}

void
sift_agg_order_init(void)
{
	prev_order_pathlist_hook = set_rel_pathlist_hook;
	set_rel_pathlist_hook = order_pathlist_c;
}

#ifdef SIFT_TESTING
PG_FUNCTION_INFO_V1(sift_test_cte_cpu_ms);
Datum
sift_test_cte_cpu_ms(PG_FUNCTION_ARGS)
{
	PG_RETURN_FLOAT8(clock() * (1000.0 / CLOCKS_PER_SEC));
}

PG_FUNCTION_INFO_V1(sift_test_cte_full_join_order);
Datum
sift_test_cte_full_join_order(PG_FUNCTION_ARGS)
{
	const char *sql = text_to_cstring(PG_GETARG_TEXT_PP(0));
	RawStmt    *raw = linitial_node(RawStmt, pg_parse_query(sql));
	Query	   *q = linitial_node(Query, pg_analyze_and_rewrite_fixedparams(raw, sql, NULL, 0, NULL));
	CommonTableExpr *base = linitial_node(CommonTableExpr, q->cteList);
	bool		needs = false;

	PG_RETURN_BOOL(sift_cte_readers_raise_alike(q, q, base, sift_cte_folded_cache(),
												SIFT_CTE_READERS_TAKE_OR_EVALUATE, 0, NULL, NIL,
												false, NULL, &needs, NULL, NULL, NULL) && needs);
}
#endif

/* ---- 2. PG Planner / Path / Plan / Deparse / Explain Leaf Ops ---- */

static void
ap_c_path_op(SiftApArgs *a)
{
	uint64		sub = a->u[0];

	switch (sub)
	{
		case 0:
			add_path((RelOptInfo *) a->p[0], (Path *) a->p[1]);
			break;
		case 1:
			add_partial_path((RelOptInfo *) a->p[0], (Path *) a->p[1]);
			break;
		case 2:
			set_cheapest((RelOptInfo *) a->p[0]);
			break;
		case 12:
			add_column_to_pathtarget((PathTarget *) a->p[0], (Expr *) a->p[1], (Index) a->u[1]);
			break;
		case 13:
			set_pathtarget_cost_width((PlannerInfo *) a->p[0], (PathTarget *) a->p[1]);
			break;
		case 15:
			sift_path_adjust_disabled((Path *) a->p[0], (const Path *) a->p[1], (const Path *) a->p[2]);
			break;
		case 8:
		case 9:
			{
				AggClauseCosts cc = {0};

				get_agg_clause_costs((PlannerInfo *) a->p[0], AGGSPLIT_SIMPLE, &cc);
				a->p[0] = sub == 8
					? (void *) create_agg_path((PlannerInfo *) a->p[0], (RelOptInfo *) a->p[1], (Path *) a->p[2], (PathTarget *) a->p[3], (AggStrategy) a->u[1], AGGSPLIT_SIMPLE, (List *) a->p[4], (List *) a->p[5], &cc, a->d[0])
					: (void *) create_groupingsets_path((PlannerInfo *) a->p[0], (RelOptInfo *) a->p[1], (Path *) a->p[2], (List *) a->p[3], (AggStrategy) a->u[1], (List *) a->p[4], &cc);
				break;
			}
		case 14:
			{
				Path		tmp = {0};

				sift_cost_internal_sort(&tmp, (PlannerInfo *) a->p[0], a->d[0], a->d[1], (int) a->i[0], a->d[2], (int) a->i[1], a->d[3]);
				*a = (SiftApArgs) {.d = {tmp.startup_cost, tmp.total_cost}};
				break;
			}
		case 21:
			{
				JoinCostWorkspace ws;

				initial_cost_hashjoin((PlannerInfo *) a->p[0], &ws, (JoinType) a->u[1], (List *) a->p[5], (Path *) a->p[2], (Path *) a->p[3], (JoinPathExtraData *) a->p[4], (int) a->i[0]);
				a->p[0] = create_hashjoin_path((PlannerInfo *) a->p[0], (RelOptInfo *) a->p[1], (JoinType) a->u[1], &ws, (JoinPathExtraData *) a->p[4], (Path *) a->p[2], (Path *) a->p[3], a->u[2] != 0, (List *) a->p[6], (Relids) a->p[7], (List *) a->p[5]);
				break;
			}
		case 26:
			{
#if PG_VERSION_NUM < 190000
				a->p[0] = create_unique_path((PlannerInfo *) a->p[0], (RelOptInfo *) a->p[1], (Path *) a->p[2], (SpecialJoinInfo *) a->p[3]);
#else
				a->p[0] = a->p[2];
#endif
				break;
			}
		case 3:
		case 34:
			a->i[0] = sub == 3 ? compare_path_costs((Path *) a->p[0], (Path *) a->p[1], TOTAL_COST) : a->u[1] == 0 ? compare_path_costs((Path *) a->p[0], (Path *) a->p[1], STARTUP_COST) : compare_fractional_path_costs((Path *) a->p[0], (Path *) a->p[1], a->d[0]);
			break;
		case 16:
			a->d[0] = sift_sort_disabled_cost();
			break;
		case 17:
		case 18:
		case 31:
		case 32:
			a->u[0] = sub == 17 ? (uint64) sift_pathkey_sortop((const PathKey *) a->p[0], (Oid) a->u[1]) : sub == 18 ? (uint64) sift_index_nulls_not_distinct((const IndexOptInfo *) a->p[0]) : sub == 31 ? (uint64) have_relevant_joinclause((PlannerInfo *) a->p[0], (RelOptInfo *) a->p[1], (RelOptInfo *) a->p[2]) : (uint64) match_index_to_operand((Node *) a->p[1], (int) a->i[0], (IndexOptInfo *) a->p[0]);
			break;
		default:
			a->p[0] = sub == 4 ? (void *) create_sort_path((PlannerInfo *) a->p[0], (RelOptInfo *) a->p[1], (Path *) a->p[2], (List *) a->p[3], a->d[0]) : sub == 5 ? (void *) create_incremental_sort_path((PlannerInfo *) a->p[0], (RelOptInfo *) a->p[1], (Path *) a->p[2], (List *) a->p[3], (int) a->i[0], a->d[0]) : sub == 6 ? (void *) create_projection_path((PlannerInfo *) a->p[0], (RelOptInfo *) a->p[1], (Path *) a->p[2], (PathTarget *) a->p[3]) : sub == 7 ? (void *) create_subqueryscan_path((PlannerInfo *) a->p[0], (RelOptInfo *) a->p[1], (Path *) a->p[2], a->u[1] != 0, (List *) a->p[3], (Relids) a->p[4]) : sub == 10 ? (void *) create_empty_pathtarget() : sub == 11 ? (void *) copy_pathtarget((PathTarget *) a->p[0]) : sub == 19 ? (void *) sift_phv_outer_nulling((PlannerInfo *) a->p[0], (const PlaceHolderVar *) a->p[1]) : sub == 20 ? (void *) sift_agg_copy_custom_path((CustomPath *) a->p[0]) : sub == 22 ? (void *) create_plan((PlannerInfo *) a->p[0], (Path *) a->p[1]) : sub == 23 ? (void *) make_pathtarget_from_tlist((List *) a->p[0]) : sub == 24 ? (void *) sift_agg_make_path((RelOptInfo *) a->p[0], a->p[4] != NULL ? (const CustomPathMethods *) a->p[4] : &sift_agg_scope_path_methods, a->d[0], a->d[1], a->d[2], (List *) a->p[1], (List *) a->p[2], (List *) a->p[3]) : sub == 25 ? (void *) sift_agg_postgres_path((PlannerInfo *) a->p[0], (RelOptInfo *) a->p[1], (RelOptInfo *) a->p[2], (PathTarget *) a->p[3], (List *) a->p[4], a->d[0]) : sub == 27 ? memcpy(palloc(IsA(a->p[0], CustomPath) ? sizeof(CustomPath) : sizeof(GatherPath)), a->p[0], IsA(a->p[0], CustomPath) ? sizeof(CustomPath) : sizeof(GatherPath)) : sub == 28 ? (a->u[1] == 0 ? (void *) makeBoolean(a->u[2] != 0) : (void *) makeFloat(psprintf("%.0f", a->d[0]))) : sub == 29 ? (void *) get_sortgroupclause_tle((SortGroupClause *) a->p[0], (List *) a->p[1]) : sub == 30 ? (void *) make_simple_restrictinfo((PlannerInfo *) a->p[0], (Expr *) a->p[1]) : (void *) get_cheapest_parallel_safe_total_inner((List *) a->p[0]);
			break;
	}
}

static void
ap_c_rel_op(SiftApArgs *a)
{
	uint64		sub = a->u[0];

	if (sub == 6)
	{
		int			pre = 0;

		a->u[0] = pathkeys_count_contained_in((List *) a->p[0], (List *) a->p[1], &pre);
		a->i[0] = pre;
	}
	else if (sub == 11)
	{
		EquivalenceMemberIterator it;
		EquivalenceMember *em;
		List	   *ms = NIL;

		setup_eclass_member_iterator(&it, (EquivalenceClass *) a->p[0], bms_make_singleton((int) a->i[0]));
		while ((em = eclass_member_iterator_next(&it)) != NULL)
			ms = lappend(ms, em);
		a->p[0] = ms;
	}
	else if (sub == 20)
		ExplainPropertyText((const char *) a->p[1], (const char *) a->p[2], (ExplainState *) a->p[0]);
	else if (sub == 21)
		ExplainPropertyInteger((const char *) a->p[1], NULL, a->i[0], (ExplainState *) a->p[0]);
	else if (sub == 22)
		ExplainPropertyList((const char *) a->p[1], (List *) a->p[2], (ExplainState *) a->p[0]);
	else if (sub == 5 || sub == 8 || sub == 9 || sub == 10 || sub == 14 || sub == 16)
		a->u[0] = sub == 5 ? (uint64) pathkeys_contained_in((List *) a->p[0], (List *) a->p[1]) : sub == 8 ? (uint64) grouping_is_hashable((List *) a->p[0]) : sub == 9 ? (uint64) get_hash_memory_limit() : sub == 10 ? (uint64) is_parallel_safe((PlannerInfo *) a->p[0], (Node *) a->p[1]) : sub == 14 ? (uint64) assignSortGroupRef((TargetEntry *) a->p[0], (List *) a->p[1]) : (uint64) count_nonjunk_tlist_entries((List *) a->p[0]);
	else
		a->p[0] = sub == 0 ? (void *) find_base_rel((PlannerInfo *) a->p[0], (int) a->i[0]) : sub == 1 ? (void *) find_join_rel((PlannerInfo *) a->p[0], (Relids) a->p[1]) : sub == 2 ? (void *) fetch_upper_rel((PlannerInfo *) a->p[0], (UpperRelationKind) a->u[1], (Relids) a->p[1]) : sub == 3 ? (void *) planner_rt_fetch((Index) a->u[1], (PlannerInfo *) a->p[0]) : sub == 4 ? (void *) find_placeholder_info((PlannerInfo *) a->p[0], (PlaceHolderVar *) a->p[1])->ph_eval_at : sub == 7 ? (void *) make_pathkeys_for_sortclauses((PlannerInfo *) a->p[0], (List *) a->p[1], (List *) a->p[2]) : sub == 12 ? (void *) get_sortgroupclause_expr((SortGroupClause *) a->p[0], (List *) a->p[1]) : sub == 13 ? (void *) get_sortgrouplist_exprs((List *) a->p[0], (List *) a->p[1]) : sub == 15 ? (void *) tlist_member((Expr *) a->p[0], (List *) a->p[1]) : sub == 17 ? (void *) expand_grouping_sets((List *) a->p[0], a->u[1] != 0, (int) a->i[0]) : sub == 18 ? (void *) get_sortgroupref_clause_noerr((Index) a->u[1], (List *) a->p[0]) : (void *) deparse_expression((Node *) a->p[0], deparse_context_for(get_rel_name((Oid) a->u[1]), (Oid) a->u[1]), a->u[2] != 0, a->u[3] != 0);
}

static void ap_c_join_op(SiftApArgs *a);

void
sift_ap_c_op(uint32 op, SiftApArgs *a)
{
	if (op == 200)
		ap_c_path_op(a);
	else if (op == 201)
		ap_c_rel_op(a);
	else if (op == 202)
		ap_c_join_op(a);
}

/* ---- 3. SIFT_HOST_TRY-Guarded Typed-Signature External C Call Dispatcher ---- */

static uint64
ap_try_fn_body(uint32 sig, void *fn, const uint64 *a, uint64 *out)
{
	switch (sig)
	{
		case 0: return ((bool (*) (void *)) fn)(AP_P(0));
		case 1: return ((bool (*) (void *, void *)) fn)(AP_P(0), AP_P(1));
		case 2: return ((bool (*) (void *, void *, bool)) fn)(AP_P(0), AP_P(1), a[2] != 0);
		case 3: return ((bool (*) (void *, void *, void *)) fn)(AP_P(0), AP_P(1), AP_P(2));
		case 4: return ((bool (*) (void *, void *, bool, void *)) fn)(AP_P(0), AP_P(1), a[2] != 0, AP_P(3));
		case 5: return ((bool (*) (uint32)) fn)((uint32) a[0]);
		case 6: return ((bool (*) (uint32, uint32)) fn)((uint32) a[0], (uint32) a[1]);
		case 7: return ((bool (*) (uint32, bool)) fn)((uint32) a[0], a[1] != 0);
		case 8: return ((bool (*) (uint32, int)) fn)((uint32) a[0], (int) a[1]);
		case 9: return ((bool (*) (void *, uint32)) fn)(AP_P(0), (uint32) a[1]);
		case 10: return ((bool (*) (void *, double)) fn)(AP_P(0), ap_u64_f64(a[1]));
		case 11: return ((bool (*) (void *, void *, double)) fn)(AP_P(0), AP_P(1), ap_u64_f64(a[2]));
		case 12: return ((bool (*) (void *, bool)) fn)(AP_P(0), a[1] != 0);
		case 13: return ((bool (*) (uint32, uint32, bool)) fn)((uint32) a[0], (uint32) a[1], a[2] != 0);
		case 14: return ((bool (*) (void *, void *, void *, void *, bool)) fn)(AP_P(0), AP_P(1), AP_P(2), AP_P(3), a[4] != 0);
		case 15: return ((bool (*) (void *, uint32, void *)) fn)(AP_P(0), (uint32) a[1], AP_P(2));
		case 16: return ((bool (*) (uint32, uint32, void *, void *, void *)) fn)((uint32) a[0], (uint32) a[1], AP_P(2), AP_P(3), AP_P(4));
		case 17: return ((bool (*) (uint32, bool, void *, int)) fn)((uint32) a[0], a[1] != 0, AP_P(2), (int) a[3]);
		case 18: return ((bool (*) (void *, void *, void *, void *, void *, void *)) fn)(AP_P(0), AP_P(1), AP_P(2), AP_P(3), AP_P(4), AP_P(5));
		case 19: return ((bool (*) (void *, uint32, void *, void *)) fn)(AP_P(0), (uint32) a[1], AP_P(2), AP_P(3));
		case 20: return ((bool (*) (uint32, int, void *, bool)) fn)((uint32) a[0], (int) a[1], AP_P(2), a[3] != 0);
		case 21: return SIFT_U64_PTR(((void *(*) (void *)) fn)(AP_P(0)));
		case 22: return SIFT_U64_PTR(((void *(*) (void *, void *)) fn)(AP_P(0), AP_P(1)));
		case 23: return SIFT_U64_PTR(((void *(*) (void *, bool)) fn)(AP_P(0), a[1] != 0));
		case 24: return SIFT_U64_PTR(((void *(*) (void *, void *, bool)) fn)(AP_P(0), AP_P(1), a[2] != 0));
		case 25: return SIFT_U64_PTR(((void *(*) (void *, void *, void *)) fn)(AP_P(0), AP_P(1), AP_P(2)));
		case 26: return SIFT_U64_PTR(((void *(*) (void *, int)) fn)(AP_P(0), (int) a[1]));
		case 27: return SIFT_U64_PTR(((void *(*) (uint32, bool)) fn)((uint32) a[0], a[1] != 0));
		case 28: return SIFT_U64_PTR(((void *(*) (void *, int32, bool)) fn)(AP_P(0), (int32) a[1], a[2] != 0));
		case 29: return SIFT_U64_PTR(((void *(*) (void *, void *, void *, void *)) fn)(AP_P(0), AP_P(1), AP_P(2), AP_P(3)));
		case 30: return SIFT_U64_PTR(((void *(*) (void *, uint32, bool, void *, void *)) fn)(AP_P(0), (uint32) a[1], a[2] != 0, AP_P(3), AP_P(4)));
		case 31: return AP_V0(((void (*) (void *)) fn)(AP_P(0)));
		case 32: return AP_V0(((void (*) (void *, void *)) fn)(AP_P(0), AP_P(1)));
		case 33: return AP_V0(((void (*) (void *, void *, void *)) fn)(AP_P(0), AP_P(1), AP_P(2)));
		case 34: return AP_V0(((void (*) (void *, void *, void *, void *)) fn)(AP_P(0), AP_P(1), AP_P(2), AP_P(3)));
		case 35: return AP_V0(((void (*) (void *, void *, void *, void *, void *)) fn)(AP_P(0), AP_P(1), AP_P(2), AP_P(3), AP_P(4)));
		case 36: return AP_V0(((void (*) (void *, void *, void *, void *, void *, void *)) fn)(AP_P(0), AP_P(1), AP_P(2), AP_P(3), AP_P(4), AP_P(5)));
		case 37: return AP_V0(((void (*) (void *, uint32, void *, void *)) fn)(AP_P(0), (uint32) a[1], AP_P(2), AP_P(3)));
		case 38: return AP_V0(((void (*) (void *, void *, void *, uint32, void *)) fn)(AP_P(0), AP_P(1), AP_P(2), (uint32) a[3], AP_P(4)));
		case 39: return AP_V0(((void (*) (void *, double, void *, void *)) fn)(AP_P(0), ap_u64_f64(a[1]), AP_P(2), AP_P(3)));
		case 40: return AP_V0(((void (*) (void *, uint32)) fn)(AP_P(0), (uint32) a[1]));
		case 41: return ap_f64_u64(((double (*) (void *)) fn)(AP_P(0)));
		case 42: return ap_f64_u64(((double (*) (void *, void *)) fn)(AP_P(0), AP_P(1)));
		case 43: return ap_f64_u64(((double (*) (void *, double)) fn)(AP_P(0), ap_u64_f64(a[1])));
		case 44: return ap_f64_u64(((double (*) (void *, void *, double)) fn)(AP_P(0), AP_P(1), ap_u64_f64(a[2])));
		case 45: return ap_f64_u64(((double (*) (void *, void *, int)) fn)(AP_P(0), AP_P(1), (int) a[2]));
		case 46: return ap_f64_u64(((double (*) (void *, void *, int16)) fn)(AP_P(0), AP_P(1), (int16) (int64) a[2]));
		case 47: return ap_f64_u64(((double (*) (void *, void *, double, bool)) fn)(AP_P(0), AP_P(1), ap_u64_f64(a[2]), a[3] != 0));
		case 48: return ap_f64_u64(((double (*) (void *, void *, double, void *)) fn)(AP_P(0), AP_P(1), ap_u64_f64(a[2]), AP_P(3)));
		case 49: return ap_f64_u64(((double (*) (void *, double, double, void *)) fn)(AP_P(0), ap_u64_f64(a[1]), ap_u64_f64(a[2]), AP_P(3)));
		case 50: return ap_f64_u64(((double (*) (double)) fn)(ap_u64_f64(a[0])));
		case 51: return ap_f64_u64(((double (*) (bool)) fn)(a[0] != 0));
		case 52: return ap_f64_u64(((double (*) (uint32)) fn)((uint32) a[0]));
		case 53: return ap_f64_u64(((double (*) (double, double, double)) fn)(ap_u64_f64(a[0]), ap_u64_f64(a[1]), ap_u64_f64(a[2])));
		case 54: return ap_f64_u64(((double (*) (void *, uint32, void *)) fn)(AP_P(0), (uint32) a[1], AP_P(2)));
		case 55: return ap_f64_u64(((double (*) (void *, void *, void *, uint32, bool)) fn)(AP_P(0), AP_P(1), AP_P(2), (uint32) a[3], a[4] != 0));
		case 56: return (uint64) (int64) ((int (*) (void *)) fn)(AP_P(0));
		case 57: return (uint64) (int64) ((int (*) (void *, int)) fn)(AP_P(0), (int) a[1]);
		case 58: return (uint64) (int64) ((int (*) (void *, void *)) fn)(AP_P(0), AP_P(1));
		case 59: return (uint64) (int64) ((int (*) (uint32, uint32)) fn)((uint32) a[0], (uint32) a[1]);
		case 60: return ((uint32 (*) (uint32)) fn)((uint32) a[0]);
		case 61: return ((uint32 (*) (void *, int)) fn)(AP_P(0), (int) a[1]);
		case 62: return ((uint64 (*) (void *)) fn)(AP_P(0));
		case 63: return (uint64) ((int64 (*) (void *, void *)) fn)(AP_P(0), AP_P(1));
		case 64: return ((bool (*) (void *, int, void *, void *)) fn)(AP_P(0), (int) a[1], AP_P(2), AP_P(3));
		case 65: return ((uint32 (*) (void *, bool, void *)) fn)(AP_P(0), a[1] != 0, AP_P(2));
		case 67: return SIFT_U64_PTR(((void *(*) (uint32)) fn)((uint32) a[0]));
		case 68: return ((bool (*) (void)) fn)();
		case 69: return SIFT_U64_PTR(((void *(*) (void)) fn)());
		case 70: return AP_V0(((void (*) (int, void *)) fn)((int) a[0], AP_P(1)));
		case 71: return (uint64) (int64) ((int (*) (uint32, bool)) fn)((uint32) a[0], a[1] != 0);
		case 72: return AP_V0(((void (*) (void *, uint32, void *)) fn)(AP_P(0), (uint32) a[1], AP_P(2)));
		case 74: return AP_V0(((void (*) (void *, void *, void *, int16, void *, void *)) fn)(AP_P(0), AP_P(1), AP_P(2), (int16) (int64) a[3], AP_P(4), AP_P(5)));
		case 75: return AP_V0(((void (*) (void *, void *, void *, int16, void *, void *, void *)) fn)(AP_P(0), AP_P(1), AP_P(2), (int16) (int64) a[3], AP_P(4), AP_P(5), AP_P(6)));
		case 76: return ((bool (*) (uint32, uint32, int, int, void *)) fn)((uint32) a[0], (uint32) a[1], (int) a[2], (int) a[3], AP_P(4));
		case 77: return ((bool (*) (uint32, uint32, int, void *, void *)) fn)((uint32) a[0], (uint32) a[1], (int) a[2], AP_P(3), AP_P(4));
		case 79: return ((bool (*) (void *, uint32, void *, void *, void *)) fn)(AP_P(0), (uint32) a[1], AP_P(2), AP_P(3), AP_P(4));
		case 80: return AP_V0(((void (*) (void *, uint32, void *, double)) fn)(AP_P(0), (uint32) a[1], AP_P(2), ap_u64_f64(a[3])));
		case 81: return AP_V0(((void (*) (void *, uint32, void *, double, double)) fn)(AP_P(0), (uint32) a[1], AP_P(2), ap_u64_f64(a[3]), ap_u64_f64(a[4])));
		case 82: return AP_V0(((void (*) (void *, void *, double, double)) fn)(AP_P(0), AP_P(1), ap_u64_f64(a[2]), ap_u64_f64(a[3])));
		case 83: return AP_V0(((void (*) (void *, double, double, double, double, void *)) fn)(AP_P(0), ap_u64_f64(a[1]), ap_u64_f64(a[2]), ap_u64_f64(a[3]), ap_u64_f64(a[4]), AP_P(5)));
		case 84: return SIFT_U64_PTR(((void *(*) (void *, void *, void *, void *, void *, void *, void *, void *, double, double, double, void *, double, bool)) fn)(AP_P(0), AP_P(1), AP_P(2), AP_P(3), AP_P(4), AP_P(5), AP_P(6), AP_P(7), ap_u64_f64(a[8]), ap_u64_f64(a[9]), ap_u64_f64(a[10]), AP_P(11), ap_u64_f64(a[12]), a[13] != 0));
		case 85: return SIFT_U64_PTR(((void *(*) (void *, void *, void *, void *, void *, void *, double, double)) fn)(AP_P(0), AP_P(1), AP_P(2), AP_P(3), AP_P(4), AP_P(5), ap_u64_f64(a[6]), ap_u64_f64(a[7])));
		case 86: return ap_f64_u64(((double (*) (void *, void *, uint32, void *, void *, double, double, void *, void *)) fn)(AP_P(0), AP_P(1), (uint32) a[2], AP_P(3), AP_P(4), ap_u64_f64(a[5]), ap_u64_f64(a[6]), AP_P(7), AP_P(8)));
		case 87: return AP_V0(((void (*) (void *, void *, void *, void *, double, double, void *)) fn)(AP_P(0), AP_P(1), AP_P(2), AP_P(3), ap_u64_f64(a[4]), ap_u64_f64(a[5]), AP_P(6)));
		case 88: return AP_V0(((void (*) (void *, void *, int64, bool, bool)) fn)(AP_P(0), AP_P(1), (int64) a[2], a[3] != 0, a[4] != 0));
		case 89: return (uint64) (int64) ((int (*) (uint32, uint32, Datum, void *, void *)) fn)((uint32) a[0], (uint32) a[1], (Datum) a[2], AP_P(3), AP_P(4));
		case 90: return SIFT_U64_PTR(sift_agg_source_open((Oid) a[0], a[1] != 0, AccessShareLock, NULL));
		case 91: return AP_V0(sift_agg_source_close(AP_P(0), a[1] != 0, NoLock));
		case 92: return AP_V0(*(SiftAggCompileSnap *) AP_P(1) = sift_agg_compile_snap(AP_P(0)));
		case 93: return sift_agg_place_date_shift_key(AP_P(0), AP_P(1), AP_P(2), sift_rs_pl_rest_ds_has_var, sift_rs_pl_rest_ds_add_var);
		case 94: return SIFT_U64_PTR(expression_tree_mutator(AP_P(0), (Node *(*) (Node *, void *)) fn, AP_P(1)));
		case 95:
			{
				const AggPlan *p = AP_P(0);
				SiftAggInput bi = {.indexoid = p->relid, .is_table = p->is_table, .nkeys = p->is_table ? p->sch.natts : 0, .part_att = p->tab_att};

				if (!p->is_table && p->index != NULL)
					sift_agg_input_init_info(&bi, p->index);
				return a[3] == 0 ? (uint64) (int64) sift_agg_bq_clause_stage(&bi, AP_P(1)) : a[3] == 1 ? (uint64) (int64) sift_agg_bq_plan_stage(AP_P(2), &bi, AP_P(1)) : a[3] == 2 ? (uint64) sift_agg_bq_vx_stable(&bi, AP_P(1)) : (uint64) sift_agg_pgqual_plan_ok(AP_P(2), &bi, AP_P(1));
			}
		case 96:
			{
				AggPlan    *p = AP_P(0);
				SiftClause *cl = palloc(sizeof(SiftClause));
				SiftBytes	canon;

				sift_bytes_init(&canon, CurrentMemoryContext);
				if (sift_agg_clause_make_params(CurrentMemoryContext, AP_P(1), &p->spec, cl, &canon))
				{
					out[0] = 1;
					out[1] = (uint64) (int64) sift_freg_add(p->freg, canon.buf, canon.len);
					return 1;
				}
				out[0] = out[1] = 0;
				return 0;
			}
		case 97: return ((const SiftScopeOps *) AP_P(0))->layout(AP_P(1), (int) a[2], AP_P(3));
		case 98: return SIFT_U64_PTR(sift_agg_resolve_column);
		case 99: return SIFT_U64_PTR(sift_freg_create(CurrentMemoryContext));
		case 100: return ap_f64_u64(((double (*) (uint32, uint32, void *, int, double, double, double, uint64)) fn)((uint32) a[0], (uint32) a[1], AP_P(2), (int) a[3], ap_u64_f64(a[4]), (double) (int) a[5], ap_u64_f64(a[6]), a[7]));
		case 101: return SIFT_U64_PTR(((void *(*) (void *, void *, void *, uint32, int, void *, void *)) fn)(AP_P(0), AP_P(1), AP_P(2), (uint32) a[3], (int) a[4], AP_P(5), AP_P(6)));
		case 102: return ((bool (*) (void *, void *, void *, void *, uint32, void *, int)) fn)(AP_P(0), AP_P(1), AP_P(2), AP_P(3), (uint32) a[4], AP_P(5), (int) a[6]);
		case 103: return ((bool (*) (void *, int, bool, void *, void *, void *, void *, void *)) fn)(AP_P(0), (int) a[1], a[2] != 0, AP_P(3), AP_P(4), AP_P(5), AP_P(6), AP_P(7));
		case 104: return ((bool (*) (void *, void *, void *, void *, void *, void *, void *)) fn)(AP_P(0), AP_P(1), AP_P(2), AP_P(3), AP_P(4), AP_P(5), AP_P(6));
		case 105: return SIFT_U64_PTR(((void *(*) (void *, void *, uint32, int, void *, void *, void *, void *)) fn)(AP_P(0), AP_P(1), (uint32) a[2], (int) a[3], AP_P(4), AP_P(5), AP_P(6), AP_P(7)));
		case 106: return ((uint32 (*) (void *, void *, void *, void *, uint32, bool, void *)) fn)(AP_P(0), AP_P(1), AP_P(2), AP_P(3), (uint32) a[4], a[5] != 0, AP_P(6));
		case 107: return AP_V0(((void (*) (void *, uint32, double, double, double, void *, double, double)) fn)(AP_P(0), (uint32) a[1], ap_u64_f64(a[2]), ap_u64_f64(a[3]), ap_u64_f64(a[4]), AP_P(5), ap_u64_f64(a[6]), ap_u64_f64(a[7])));
		case 108: return AP_V0(((void (*) (void *, void *, void *, void *, double, double, double)) fn)(AP_P(0), AP_P(1), AP_P(2), AP_P(3), ap_u64_f64(a[4]), ap_u64_f64(a[5]), ap_u64_f64(a[6])));
		case 109: return AP_V0(((void (*) (void *, void *, void *, void *, void *, void *, void *)) fn)(AP_P(0), AP_P(1), AP_P(2), AP_P(3), AP_P(4), AP_P(5), AP_P(6)));
		case 110: return AP_V0(((void (*) (void *, void *, uint32, bool, void *, uint32)) fn)(AP_P(0), AP_P(1), (uint32) a[2], a[3] != 0, AP_P(4), (uint32) a[5]));
		case 111: return ((bool (*) (void *, void *, uint32, bool, void *, uint32)) fn)(AP_P(0), AP_P(1), (uint32) a[2], a[3] != 0, AP_P(4), (uint32) a[5]);
		case 112: return SIFT_U64_PTR(((void *(*) (void *, void *, void *, uint64)) fn)(AP_P(0), AP_P(1), AP_P(2), a[3]));
		case 113: return SIFT_U64_PTR(((void *(*) (void *, void *, void *, void *, void *, void *)) fn)(AP_P(0), AP_P(1), AP_P(2), AP_P(3), AP_P(4), AP_P(5)));
		case 114: return SIFT_U64_PTR(((void *(*) (void *, uint32, uint64, uint64)) fn)(AP_P(0), (uint32) a[1], a[2], a[3]));
		case 115: return AP_V0(((void (*) (uint32, void *, uint16, uint64)) fn)((uint32) a[0], AP_P(1), (uint16) a[2], a[3]));
		case 116: return ap_f64_u64(((double (*) (void *, void *, void *, void *, int, double)) fn)(AP_P(0), AP_P(1), AP_P(2), AP_P(3), (int) a[4], ap_u64_f64(a[5])));
		case 117: return SIFT_U64_PTR(((void *(*) (void *, void *, void *, void *, bool)) fn)(AP_P(0), AP_P(1), AP_P(2), AP_P(3), a[4] != 0));
		case 118: return ap_f64_u64(((double (*) (void *, void *, int16, void *, void *, void *, void *)) fn)(AP_P(0), AP_P(1), (int16) a[2], AP_P(3), AP_P(4), AP_P(5), AP_P(6)));
		case 119: return AP_V0(((void (*) (void *, void *, uint32, void *, double, void *, void *)) fn)(AP_P(0), AP_P(1), (uint32) a[2], AP_P(3), ap_u64_f64(a[4]), AP_P(5), AP_P(6)));
		case 120: return ((uint64 (*) (void *, uint32, uint32, int16, void *)) fn)(AP_P(0), (uint32) a[1], (uint32) a[2], (int16) a[3], AP_P(4));
		case 121: return SIFT_U64_PTR(((void *(*) (void *, int16, void *)) fn)(AP_P(0), (int16) a[1], AP_P(2)));
		case 122: return SIFT_U64_PTR(((void *(*) (void *, void *, int16, void *)) fn)(AP_P(0), AP_P(1), (int16) a[2], AP_P(3)));
		case 123: return SIFT_U64_PTR(((void *(*) (void *, void *, void *, bool)) fn)(AP_P(0), AP_P(1), AP_P(2), a[3] != 0));
		case 124: return ((uint64 (*) (uint64, int)) fn)(a[0], (int) a[1]);
		case 125: return AP_V0(((void (*) (void *, uint64, int)) fn)(AP_P(0), a[1], (int) a[2]));
		case 126: return ((uint64 (*) (int)) fn)((int) a[0]);
		case 127: return ((uint64 (*) (void)) fn)();
		case 128: return ((uint64 (*) (uint32, uint64)) fn)((uint32) a[0], a[1]);
		case 129: return ((uint64 (*) (void *, void *, void *, void *)) fn)(AP_P(0), AP_P(1), AP_P(2), AP_P(3));
		case 130: return AP_V0(((void (*) (void *, void *, int64)) fn)(AP_P(0), AP_P(1), (int64) a[2]));
		case 131: return AP_V0(((void (*) (void *, void *, bool)) fn)(AP_P(0), AP_P(1), a[2] != 0));
		case 132: return AP_V0(((void (*) (void *, uint32, bool)) fn)(AP_P(0), (uint32) a[1], a[2] != 0));
		case 133: return ((bool (*) (void *, uint32, void *, uint32, uint32)) fn)(AP_P(0), (uint32) a[1], AP_P(2), (uint32) a[3], (uint32) a[4]);
		case 134: return ((bool (*) (uint32, uint32, uint32)) fn)((uint32) a[0], (uint32) a[1], (uint32) a[2]);
		case 136: return AP_V0(((void (*) (void *, double)) fn)(AP_P(0), ap_u64_f64(a[1])));
		case 137: return AP_V0(((void (*) (void *, void *, void *, void *, double, void *, void *)) fn)(AP_P(0), AP_P(1), AP_P(2), AP_P(3), ap_u64_f64(a[4]), AP_P(5), AP_P(6)));
		case 138: return SIFT_U64_PTR(((void *(*) (void *, void *, int)) fn)(AP_P(0), AP_P(1), (int) a[2]));
		case 139: return ((uint32 (*) (void *, void *, void *, void *, void *)) fn)(AP_P(0), AP_P(1), AP_P(2), AP_P(3), AP_P(4));
		case 140: return ap_f64_u64(((double (*) (void *, void *, int16, void *)) fn)(AP_P(0), AP_P(1), (int16) a[2], AP_P(3)));
		case 141: return ap_f64_u64(((double (*) (void *, void *, void *)) fn)(AP_P(0), AP_P(1), AP_P(2)));
		case 142: return SIFT_U64_PTR(((void *(*) (void *, int, void *, void *)) fn)(AP_P(0), (int) a[1], AP_P(2), AP_P(3)));
		case 143: return ((bool (*) (void *, void *, void *, bool)) fn)(AP_P(0), AP_P(1), AP_P(2), a[3] != 0);
		case 144: return (uint64) (int64) ((int (*) (void *, void *, void *)) fn)(AP_P(0), AP_P(1), AP_P(2));
		case 145: return AP_V0(((void (*) (void *, uint32, uint32, void *)) fn)(AP_P(0), (uint32) a[1], (uint32) a[2], AP_P(3)));
		case 146: return AP_V0(((void (*) (void *, bool, void *)) fn)(AP_P(0), a[1] != 0, AP_P(2)));
		case 147: return AP_V0(((void (*) (void *, int, void *, void *, void *)) fn)(AP_P(0), (int) a[1], AP_P(2), AP_P(3), AP_P(4)));
		case 148: return AP_V0(((void (*) (void *, void *, uint32, void *)) fn)(AP_P(0), AP_P(1), (uint32) a[2], AP_P(3)));
		case 149: return ((bool (*) (void *, void *, void *, void *)) fn)(AP_P(0), AP_P(1), AP_P(2), AP_P(3));
		case 150: return ((bool (*) (void *, void *, bool, void *, void *, void *, void *)) fn)(AP_P(0), AP_P(1), a[2] != 0, AP_P(3), AP_P(4), AP_P(5), AP_P(6));
		case 151: return ((bool (*) (void *, void *, void *, void *, void *)) fn)(AP_P(0), AP_P(1), AP_P(2), AP_P(3), AP_P(4));
		case 152: return (uint64) (int64) ((int16 (*) (void *)) fn)(AP_P(0));
		case 153: return (uint64) (int64) ((int16 (*) (uint32, bool, void *)) fn)((uint32) a[0], a[1] != 0, AP_P(2));
		case 154: return (uint64) ((int64 (*) (void *, uint32, void *, void *)) fn)(AP_P(0), (uint32) a[1], AP_P(2), AP_P(3));
		case 155: return ((bool (*) (void *, void *, uint32, void *, int, void *)) fn)(AP_P(0), AP_P(1), (uint32) a[2], AP_P(3), (int) a[4], AP_P(5));
		case 156: return AP_V0(((void (*) (void *, uint32, void *, void *, void *, double, double, double)) fn)(AP_P(0), (uint32) a[1], AP_P(2), AP_P(3), AP_P(4), ap_u64_f64(a[5]), ap_u64_f64(a[6]), ap_u64_f64(a[7])));
		case 157: return ((uint64 (*) (void *, void *, void *)) fn)(AP_P(0), AP_P(1), AP_P(2));
		case 158: return ((uint32 (*) (void *, void *, void *, void *, void *, void *, void *)) fn)(AP_P(0), AP_P(1), AP_P(2), AP_P(3), AP_P(4), AP_P(5), AP_P(6));
		case 159: return ((bool (*) (void *, void *, void *, void *, int, int, void *, void *)) fn)(AP_P(0), AP_P(1), AP_P(2), AP_P(3), (int) a[4], (int) a[5], AP_P(6), AP_P(7));
		case 160: return ap_f64_u64(((double (*) (void *, void *, uint32, int, void *, uint32, uint64, void *, void *)) fn)(AP_P(0), AP_P(1), (uint32) a[2], (int) a[3], AP_P(4), (uint32) a[5], a[6], AP_P(7), AP_P(8)));
		case 161: return ap_f64_u64(((double (*) (void *, void *, double, double, double, void *)) fn)(AP_P(0), AP_P(1), ap_u64_f64(a[2]), ap_u64_f64(a[3]), ap_u64_f64(a[4]), AP_P(5)));
		case 162: return AP_V0(((void (*) (void *, void *, void *, uint16)) fn)(AP_P(0), AP_P(1), AP_P(2), (uint16) a[3]));
		case 163: return ((bool (*) (void *, uint32, uint64)) fn)(AP_P(0), (uint32) a[1], a[2]);
		case 164: return ((bool (*) (void *, uint32, void *, void *)) fn)(AP_P(0), (uint32) a[1], AP_P(2), AP_P(3));
		case 165: return AP_V0(((void (*) (void *, void *, void *, uint32)) fn)(AP_P(0), AP_P(1), AP_P(2), (uint32) a[3]));
		case 166: return ((bool (*) (void *, int, int, void *, void *, void *, void *, void *)) fn)(AP_P(0), (int) a[1], (int) a[2], AP_P(3), AP_P(4), AP_P(5), AP_P(6), AP_P(7));
		case 167: return ((bool (*) (void *, int, void *, uint32, void *, void *)) fn)(AP_P(0), (int) a[1], AP_P(2), (uint32) a[3], AP_P(4), AP_P(5));
		case 168: return AP_V0(((void (*) (void *, void *, void *, void *, int, void *, int)) fn)(AP_P(0), AP_P(1), AP_P(2), AP_P(3), (int) a[4], AP_P(5), (int) a[6]));
		case 169: return AP_V0(((void (*) (void *, int, uint64, void *)) fn)(AP_P(0), (int) a[1], a[2], AP_P(3)));
		case 170: return ((bool (*) (void *, int, void *, void *, bool, void *)) fn)(AP_P(0), (int) a[1], AP_P(2), AP_P(3), a[4] != 0, AP_P(5));
		case 171: return (uint64) (int64) ((int (*) (void *, uint32, bool, void *, void *, void *, void *, void *)) fn)(AP_P(0), (uint32) a[1], a[2] != 0, AP_P(3), AP_P(4), AP_P(5), AP_P(6), AP_P(7));
		case 172: return AP_V0(((void (*) (void *, void *, void *, bool)) fn)(AP_P(0), AP_P(1), AP_P(2), a[3] != 0));
		case 173: return ((bool (*) (void *, uint32, void *, void *, uint32, bool, void *, void *)) fn)(AP_P(0), (uint32) a[1], AP_P(2), AP_P(3), (uint32) a[4], a[5] != 0, AP_P(6), AP_P(7));
		case 174: return ((bool (*) (void *, uint32, void *, void *, bool, bool, bool, void *)) fn)(AP_P(0), (uint32) a[1], AP_P(2), AP_P(3), a[4] != 0, a[5] != 0, a[6] != 0, AP_P(7));
		case 175: return SIFT_U64_PTR(((void *(*) (void *, void *, int, void *, void *, void *)) fn)(AP_P(0), AP_P(1), (int) a[2], AP_P(3), AP_P(4), AP_P(5)));
		case 176: return AP_V0(*(SiftAggCol *) AP_P(1) = sift_agg_found_col((const SiftAggFound *) AP_P(0)));
		case 177: return ((bool (*) (void *, uint64, void *)) fn)(AP_P(0), a[1], AP_P(2));
		case 178: return SIFT_U64_PTR(((void *(*) (void *, void *, void *, void *, void *)) fn)(AP_P(0), AP_P(1), AP_P(2), AP_P(3), AP_P(4)));
		case 179: return AP_V0(((void (*) (void *, void *, void *, bool, uint32, uint32, uint32)) fn)(AP_P(0), AP_P(1), AP_P(2), a[3] != 0, (uint32) a[4], (uint32) a[5], (uint32) a[6]));
		case 180: return AP_V0(((void (*) (void)) fn)());
		case 181: return AP_V0(((void (*) (uint64)) fn)(a[0]));
		case 182: return AP_V0(((void (*) (void *, uint32, void *, uint64)) fn)(AP_P(0), (uint32) a[1], AP_P(2), a[3]));
		case 183: return ((bool (*) (void *, uint64)) fn)(AP_P(0), a[1]);
		case 184: return ((uint64 (*) (void *, uint16, uint32, int, void *)) fn)(AP_P(0), (uint16) a[1], (uint32) a[2], (int) a[3], AP_P(4));
		case 185: return ((uint64 (*) (void *, uint16, uint32, int)) fn)(AP_P(0), (uint16) a[1], (uint32) a[2], (int) a[3]);
		case 186: return AP_V0(((void (*) (void *, uint64, void *, uint32)) fn)(AP_P(0), a[1], AP_P(2), (uint32) a[3]));
		case 187: return AP_V0(((void (*) (void *, int64)) fn)(AP_P(0), (int64) a[1]));
		case 188: return ((bool (*) (void *, bool, void *)) fn)(AP_P(0), a[1] != 0, AP_P(2));
		case 189: return (uint64) (int64) ((int16 (*) (uint32)) fn)((uint32) a[0]);
		case 190: return ap_f64_u64(((double (*) (void *, uint32, void *, int16)) fn)(AP_P(0), (uint32) a[1], AP_P(2), (int16) a[3]));
		case 191: return ap_f64_u64(((double (*) (void *, void *, void *, void *)) fn)(AP_P(0), AP_P(1), AP_P(2), AP_P(3)));
		case 192: return ((bool (*) (void *, void *, bool, bool, int64, void *, void *, void *, void *)) fn)(AP_P(0), AP_P(1), a[2] != 0, a[3] != 0, (int64) a[4], AP_P(5), AP_P(6), AP_P(7), AP_P(8));
		case 193: return (uint64) (int64) ((int (*) (int, bool, bool)) fn)((int) a[0], a[1] != 0, a[2] != 0);
		case 194: return ap_f64_u64(((double (*) (int)) fn)((int) a[0]));
		case 195: return ((bool (*) (uint32, int16)) fn)((uint32) a[0], (int16) a[1]);
		case 196: return SIFT_U64_PTR(((void *(*) (void *, bool, bool)) fn)(AP_P(0), a[1] != 0, a[2] != 0));
		case 197: return (uint64) ((SiftHybridRun *) AP_P(0))->stats.empty | ((uint64) ((SiftHybridRun *) AP_P(0))->stats.point << 1);
		case 198: return (uint64) (uint32) ((ParallelContext *) AP_P(0))->nworkers;
		case 199: return ((uint32 (*) (void *)) fn)(AP_P(0));
		case 200: return SIFT_U64_PTR(((void *(*) (void *, void *, uint32)) fn)(AP_P(0), AP_P(1), (uint32) a[2]));
		case 201: return SIFT_U64_PTR(((void *(*) (void *, void *, int, int, void *)) fn)(AP_P(0), AP_P(1), (int) a[2], (int) a[3], AP_P(4)));
		case 202: return SIFT_U64_PTR(((void *(*) (void *, void *, int, int)) fn)(AP_P(0), AP_P(1), (int) a[2], (int) a[3]));
		case 203: return AP_V0(((void (*) (void *, void *, void *, void *, uint32)) fn)(AP_P(0), AP_P(1), AP_P(2), AP_P(3), (uint32) a[4]));
		case 204: return (uint64) ((Relation) AP_P(0))->rd_index->indnatts;
		case 205: return AP_V0(((void (*) (void *, void *, uint32, void *)) fn)(AP_P(0), AP_P(1), (uint32) a[2], AP_P(3)));
		case 206: return (uint64) (int64) ((int (*) (void *, uint32, void *)) fn)(AP_P(0), (uint32) a[1], AP_P(2));
		case 207: return SIFT_U64_PTR(&((SiftHybridRun *) AP_P(0))->stats);
		case 208: return AP_V0(((void (*) (void *, void *, uint32)) fn)(AP_P(0), AP_P(1), (uint32) a[2]));
		case 209: return AP_V0(((void (*) (uint32, int)) fn)((uint32) a[0], (int) a[1]));
		case 210: return (uint64) (int64) ((int (*) (void *, double, double, int)) fn)(AP_P(0), ap_u64_f64(a[1]), ap_u64_f64(a[2]), (int) a[3]);
		case 211: return ((uint64 (*) (uint32, void *, void *, void *, int)) fn)((uint32) a[0], AP_P(1), AP_P(2), AP_P(3), (int) a[4]);
		case 212: return ((bool (*) (void *, int32, int32, bool, void *, void *)) fn)(AP_P(0), (int32) a[1], (int32) a[2], a[3] != 0, AP_P(4), AP_P(5));
		case 213: return AP_V0(((void (*) (uint64, uint64, uint64, int, void *, int, void *, int, void *)) fn)(a[0], a[1], a[2], (int) a[3], AP_P(4), (int) a[5], AP_P(6), (int) a[7], AP_P(8)));
		case 214: return SIFT_U64_PTR(((void *(*) (uint32, uint32)) fn)((uint32) a[0], (uint32) a[1]));
		case 215: return (uint64) (int64) ((int (*) (void *, int16)) fn)(AP_P(0), (int16) a[1]);
		case 216: return ((uint64 (*) (void *, uint32)) fn)(AP_P(0), (uint32) a[1]);
		case 217: return AP_V0(((void (*) (void *, void *, uint32, void *)) fn)(AP_P(0), AP_P(1), (uint32) a[2], AP_P(3)));
		case 218: return AP_V0(((void (*) (uint32, uint64)) fn)((uint32) a[0], a[1]));
		case 219: return ((bool (*) (int16)) fn)((int16) a[0]);
		case 220: return ap_f64_u64(((double (*) (void *, void *, void *, double)) fn)(AP_P(0), AP_P(1), AP_P(2), ap_u64_f64(a[3])));
		case 221: return ((bool (*) (void *, void *, int, bool, void *)) fn)(AP_P(0), AP_P(1), (int) a[2], a[3] != 0, AP_P(4));
		case 222: return ((uint32 (*) (void *, void *)) fn)(AP_P(0), AP_P(1));
		case 223: return ((bool (*) (void *, void *, void *, void *, bool, void *, void *, void *)) fn)(AP_P(0), AP_P(1), AP_P(2), AP_P(3), a[4] != 0, AP_P(5), AP_P(6), AP_P(7));
		case 224: return ((bool (*) (void *, void *, void *, void *, uint32, int, void *, void *, bool, void *, void *, void *, void *, void *)) fn)(AP_P(0), AP_P(1), AP_P(2), AP_P(3), (uint32) a[4], (int) a[5], AP_P(6), AP_P(7), a[8] != 0, AP_P(9), AP_P(10), AP_P(11), AP_P(12), AP_P(13));
		case 225: return ((bool (*) (void *, void *, void *, int, void *)) fn)(AP_P(0), AP_P(1), AP_P(2), (int) a[3], AP_P(4));
		case 226: return SIFT_U64_PTR(((void *(*) (void *, void *, bool, bool)) fn)(AP_P(0), AP_P(1), a[2] != 0, a[3] != 0));
		case 227: return AP_V0(((void (*) (uint32, void *, int64, void *)) fn)((uint32) a[0], AP_P(1), (int64) a[2], AP_P(3)));
		case 228: return SIFT_U64_PTR(((void *(*) (uint32, bool, int, void *)) fn)((uint32) a[0], a[1] != 0, (int) a[2], AP_P(3)));
		case 229: return AP_V0(((void (*) (void *, bool, int)) fn)(AP_P(0), a[1] != 0, (int) a[2]));
		case 230: return ((uint64 (*) (uint32, void *, void *, void *, int, void *)) fn)((uint32) a[0], AP_P(1), AP_P(2), AP_P(3), (int) a[4], AP_P(5));
		case 231: return SIFT_U64_PTR(((void *(*) (void *, void *, uint32, void *)) fn)(AP_P(0), AP_P(1), (uint32) a[2], AP_P(3)));
		default: return sift_ap_try_fn_ext(sig, fn, a, out);
	}
}

SiftStatus
sift_ap_try_fn(uint32 sig, void *fn, const uint64 *a, int na, uint64 *out, SiftErrBuf *err)
{
	SiftStatus	st = SIFT_STATUS_OK;

	(void) na;
	SIFT_HOST_TRY(err, st)
	{
		out[0] = ap_try_fn_body(sig, fn, a, out);
	}
	SIFT_HOST_CATCH();
	return st;
}

/* ---- 4. Irreducible pl_cte C-ABI Helpers (all other 70 wrappers exported from Rust) ---- */

typedef struct ApCteAdaptiveCx
{
	SIFT_PLANNER_SAVED;
	MemoryContext cx;
	MemoryContext caller;
	bool		(*runs_agg) (const PlannedStmt *);
} ApCteAdaptiveCx;

static uint64_t
ap_pl_call0(uint16_t op, const uint64_t *a, uint32_t na)
{
	uint64_t	o[8] = {0};

	SIFT_RS_CALL(NULL, sift_rs_pl_cte_call(op, a, na, o, &_sift_eb));
	return o[0];
}

#define PL_CALL(op, ...) ap_pl_call0((op), (const uint64_t[]){__VA_ARGS__}, (uint32_t) lengthof(((const uint64_t[]){__VA_ARGS__})))

SiftStatus
sift_cte_pg_cb(void *ctx, uint32 op, uint64 a, uint64 b, int c, uint64 *out, SiftErrBuf *err)
{
	uint64_t	args[5] = {SIFT_U64(ctx), op, a, b, (uint64_t) (int64_t) c};

	return sift_rs_pl_cte_call(91, args, 5, out, err);
}

PlannedStmt *
sift_agg_try_adaptive_key_plan(SIFT_PLANNER_PARAMS, const Query *alt, MemoryContext cx, MemoryContext cal, const PlannedStmt *pl, const PlannedStmt *rw, bool (*ra) (const PlannedStmt *))
{
	ApCteAdaptiveCx ac = {SIFT_PLANNER_SAVE, .cx = cx, .caller = cal, .runs_agg = ra};

	return (PlannedStmt *) (uintptr_t) PL_CALL(2, SIFT_U64(&ac), SIFT_U64(parse), SIFT_U64(alt), SIFT_U64(pl), SIFT_U64(rw));
}

bool sift_cte_discover_scans(Node *n, ScanDiscovery *d) { return PL_CALL(43, SIFT_U64(n), SIFT_U64(d->memo), SIFT_U64(&d->has_cte), SIFT_U64(&d->scannable)) != 0; }
bool sift_cte_keep_shared_non_scope_dim(const CommonTableExpr *c, const CteRead *r, const CteWalk *w) { return PL_CALL(55, SIFT_U64(c), SIFT_U64(w->top), w->scope_only, r->raises, r->raises_below) != 0; }
bool sift_cte_lateral_share_eligible(const CommonTableExpr *c, const Query *ow, const Query *t, const CteRead *r) { return PL_CALL(56, SIFT_U64(c), SIFT_U64(ow), SIFT_U64(t), r->raises, r->raises_below) != 0; }
bool sift_cte_reads_scannable_walker(Node *n, ScanWalk *w) { return PL_CALL(71, SIFT_U64(n), SIFT_U64(w->memo), SIFT_U64(w), SIFT_U64(&w->scannable), SIFT_U64(&w->mat_agg_producer), SIFT_U64(&w->copies), SIFT_U64(&w->raises)) != 0; }
HTAB *sift_cte_scan_memo_table(const char *nm, Size k, Size e) { return hash_create(nm, 16, &(HASHCTL) {.keysize = k, .entrysize = e, .hcxt = CurrentMemoryContext}, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT); }

#ifdef SIFT_TESTING
PG_FUNCTION_INFO_V1(sift_test_unmapped_cte_scan);
Datum
sift_test_unmapped_cte_scan(PG_FUNCTION_ARGS)
{
	CteScan    *sc = makeNode(CteScan);
	PlannedStmt *st = makeNode(PlannedStmt);

	sc->scan.scanrelid = sc->ctePlanId = 1;
	st->rtable = list_make1(makeNode(RangeTblEntry));
	st->subplans = list_make1(makeNode(Result));
	PG_RETURN_BOOL(PL_CALL(90, SIFT_U64(&sc->scan.plan), SIFT_U64(st)) != 0);
}
#endif

/* ---- 5. Scope CustomPath / CustomScan Method Tables & Entrypoints ---- */

typedef struct ApScopeScanState
{
	CustomScanState css;
	void	   *rs;
} ApScopeScanState;

uint64
sift_scope_run(uint32 entry, void *ctx, ApScopeExtCb ext_cb, const uint64 *args, int n_args, uint64 *out4)
{
	uint64		local[4] = {0};
	uint64	   *dst = out4 != NULL ? out4 : local;

	SIFT_RS_CALL(NULL, sift_rs_scope_ops_run(entry, ctx, sift_scope_pg_cb, ext_cb, args, n_args, dst, 4, &_sift_eb));
	return dst[0];
}

static Plan *
ap_scope_plan_path(PlannerInfo *r, RelOptInfo *rl, CustomPath *b, List *tl, List *cl, List *cp)
{
	void	   *plan = NULL;

	SIFT_RS_CALL(NULL, sift_rs_scope_plan_path(r, rl, b, tl, cl, cp, &plan, &_sift_eb));
	return plan;
}

const CustomPathMethods sift_agg_scope_path_methods = {"Sift Scope Summary", ap_scope_plan_path, NULL};
static void ap_sc_begin(CustomScanState *n, EState *e, int f) { SIFT_RS_CALL(NULL, sift_rs_scope_scan_cb(0, n, e, NULL, f, NULL, &_sift_eb)); }
static void ap_sc_end(CustomScanState *n) { SIFT_RS_CALL(NULL, sift_rs_scope_scan_cb(3, n, NULL, NULL, 0, NULL, &_sift_eb)); }
static void ap_sc_rescan(CustomScanState *n) { SIFT_RS_CALL(NULL, sift_rs_scope_scan_cb(4, n, NULL, NULL, 0, NULL, &_sift_eb)); }
static void ap_sc_explain(CustomScanState *n, List *a, ExplainState *e) { SIFT_RS_CALL(NULL, sift_rs_scope_scan_cb(5, n, a, e, 0, NULL, &_sift_eb)); }
static bool ap_sc_recheck(ScanState *ss pg_attribute_unused(), TupleTableSlot *slot pg_attribute_unused()) { return true; }

static TupleTableSlot *
ap_sc_next(ScanState *ss)
{
	void	   *slot = NULL;

	SIFT_RS_CALL(NULL, sift_rs_scope_scan_cb(1, ss, NULL, NULL, 0, &slot, &_sift_eb));
	return slot;
}

static TupleTableSlot *
ap_sc_join_next(ScanState *ss)
{
	TupleTableSlot *row = ExecProcNode((PlanState *) linitial(((CustomScanState *) ss)->custom_ps));

	return TupIsNull(row) ? NULL : ExecCopySlot(ss->ss_ScanTupleSlot, row);
}

static TupleTableSlot *
ap_sc_exec(CustomScanState *node)
{
	MemoryContext old = CurrentMemoryContext;
	void	   *use_join = NULL;
	TupleTableSlot *slot;

	SIFT_RS_CALL(NULL, sift_rs_scope_scan_cb(2, node, node->ss.ps.state, NULL, 0, &use_join, &_sift_eb));
	slot = ExecScan(&node->ss, use_join != NULL ? ap_sc_join_next : ap_sc_next, ap_sc_recheck);
	MemoryContextSwitchTo(old);
	return slot;
}

static const CustomExecMethods ap_sc_exec_methods = {.CustomName = "Sift Scope Scan", .BeginCustomScan = ap_sc_begin, .ExecCustomScan = ap_sc_exec, .EndCustomScan = ap_sc_end, .ReScanCustomScan = ap_sc_rescan, .ExplainCustomScan = ap_sc_explain};
SIFT_CSCAN_CREATE_STATE(ap_sc_create_state, ApScopeScanState, ap_sc_exec_methods, NULL)
const CustomScanMethods sift_agg_scope_scan_methods = {"Sift Scope Scan", ap_sc_create_state};

static Plan *
ap_union_plan(PlannerInfo *r, RelOptInfo *rl, CustomPath *b, List *tl, List *cl, List *cp)
{
	void	   *plan = NULL;

	SIFT_RS_CALL(NULL, sift_rs_union_probe_cb(0, r, rl, b, tl, cl, cp, 0, &plan, &_sift_eb));
	return plan;
}

static TupleTableSlot *
ap_union_exec(CustomScanState *node)
{
	void	   *slot = NULL;

	SIFT_RS_CALL(NULL, sift_rs_union_probe_cb(2, node, NULL, NULL, NULL, NULL, NULL, 0, &slot, &_sift_eb));
	return slot;
}

static void ap_union_begin(CustomScanState *n, EState *e, int f) { SIFT_RS_CALL(NULL, sift_rs_union_probe_cb(1, n, e, NULL, NULL, NULL, NULL, f, NULL, &_sift_eb)); }
static void ap_union_end(CustomScanState *n) { SIFT_RS_CALL(NULL, sift_rs_union_probe_cb(3, n, NULL, NULL, NULL, NULL, NULL, 0, NULL, &_sift_eb)); }
static void ap_union_rescan(CustomScanState *n) { SIFT_RS_CALL(NULL, sift_rs_union_probe_cb(4, n, NULL, NULL, NULL, NULL, NULL, 0, NULL, &_sift_eb)); }
static const CustomExecMethods ap_union_exec_methods = {.CustomName = "Sift Scope Union Semi-Probe", .BeginCustomScan = ap_union_begin, .ExecCustomScan = ap_union_exec, .EndCustomScan = ap_union_end, .ReScanCustomScan = ap_union_rescan};
SIFT_CSCAN_CREATE_STATE(ap_union_create_state, ApScopeScanState, ap_union_exec_methods, NULL)
const CustomPathMethods sift_agg_scope_union_path_methods = {"Sift Scope Union Semi-Probe", ap_union_plan, NULL};
const CustomScanMethods sift_agg_scope_union_semi_probe_methods = {"Sift Scope Union Semi-Probe", ap_union_create_state};

/* ---- 6. Join CustomPath / CustomScan Method Tables & Callbacks ---- */

static uint64
ap_jpg_call_rs(uint32 mode, uint32 kind, uint32 op, void *a, void *b, void *c, int flags)
{
	uint64		out = 0;

	if (mode == 0)
		SIFT_RS_CALL(NULL, sift_rs_join_cscan_exec(kind, op, a, b, c, flags, &out, &_sift_eb));
	else
		SIFT_RS_CALL(NULL, sift_rs_join_cb_dispatch(kind, a, (uintptr_t) b, (uintptr_t) c, &out, &_sift_eb));
	return out;
}

static Plan *
ap_jpg_plan_path(uint32 kind, PlannerInfo *r, RelOptInfo *rl, CustomPath *b, List *tl, List *cl, List *cp)
{
	Plan	   *res = NULL;

	SIFT_RS_CALL(NULL, sift_rs_join_cscan_plan(kind, r, rl, b, tl, cl, cp, &res, &_sift_eb));
	return res;
}

#define AP_JPG_CS(k, op, n, a, b, f) ap_jpg_call_rs(0, (k), (op), (n), (a), (b), (f))
#define AP_JPG_CB(k, ctx, a, b) ap_jpg_call_rs(1, (k), 0, (ctx), (void *) (uintptr_t) (a), (void *) (uintptr_t) (b), 0)

static Plan *ap_join_plan(PlannerInfo *r, RelOptInfo *rl, CustomPath *b, List *tl, List *cl, List *cp) { return ap_jpg_plan_path(0, r, rl, b, tl, cl, cp); }
static Plan *ap_asof_plan(PlannerInfo *r, RelOptInfo *rl, CustomPath *b, List *tl, List *cl, List *cp) { return ap_jpg_plan_path(1, r, rl, b, tl, cl, cp); }
static Plan *ap_bagg_plan(PlannerInfo *r, RelOptInfo *rl, CustomPath *b, List *tl, List *cl, List *cp) { return ap_jpg_plan_path(2, r, rl, b, tl, cl, cp); }
static Plan *ap_push_plan(PlannerInfo *r, RelOptInfo *rl, CustomPath *b, List *tl, List *cl, List *cp) { return ap_jpg_plan_path(3, r, rl, b, tl, cl, cp); }

const CustomPathMethods sift_agg_join_path_methods = {"Sift Hash Join", ap_join_plan, NULL};
const CustomPathMethods sift_agg_asof_path_methods = {"Sift As-Of Join", ap_asof_plan, NULL};
const CustomPathMethods sift_agg_batch_agg_path_methods = {"Sift Batch Aggregate", ap_bagg_plan, NULL};
const CustomPathMethods sift_agg_push_path_methods = {"Sift Join Key Aggregate", ap_push_plan, NULL};
const CustomPathMethods *sift_agg_push_methods(void) { return &sift_agg_push_path_methods; }

#define AP_JPG_EXEC_FNS(pfx, k) \
	static void pfx##_begin(CustomScanState *n, EState *e, int f) { AP_JPG_CS(k, 1, n, e, NULL, f); } \
	static TupleTableSlot *pfx##_next(ScanState *s) { return (TupleTableSlot *) (uintptr_t) AP_JPG_CS(k, 2, s, NULL, NULL, 0); } \
	static void pfx##_end(CustomScanState *n) { AP_JPG_CS(k, 3, n, NULL, NULL, 0); } \
	static void pfx##_rescan(CustomScanState *n) { AP_JPG_CS(k, 4, n, NULL, NULL, 0); } \
	static void pfx##_explain(CustomScanState *n, List *a, ExplainState *e) { AP_JPG_CS(k, 5, n, a, e, 0); }

AP_JPG_EXEC_FNS(ap_join, 0)
AP_JPG_EXEC_FNS(ap_asof, 1)
AP_JPG_EXEC_FNS(ap_bagg, 2)
AP_JPG_EXEC_FNS(ap_push, 3)

static TupleTableSlot *ap_join_exec(CustomScanState *n) { return ExecScan(&n->ss, ap_join_next, ap_sc_recheck); }
static TupleTableSlot *ap_asof_exec(CustomScanState *n) { return ExecScan(&n->ss, ap_asof_next, ap_sc_recheck); }
static TupleTableSlot *ap_bagg_exec(CustomScanState *n) { return ExecScan(&n->ss, ap_bagg_next, ap_sc_recheck); }
static TupleTableSlot *
ap_push_exec(CustomScanState *n)
{
	MemoryContext old = CurrentMemoryContext;
	TupleTableSlot *slot = ExecScan(&n->ss, ap_push_next, ap_sc_recheck);

	MemoryContextSwitchTo(old);
	return slot;
}

static Size ap_join_par_est(CustomScanState *n, ParallelContext *p) { return (Size) AP_JPG_CS(0, 6, n, p, NULL, p->nworkers); }
static void ap_join_par_init(CustomScanState *n, ParallelContext *p, void *c) { AP_JPG_CS(0, 7, n, p, c, p->nworkers); }
static void ap_join_par_reinit(CustomScanState *n, ParallelContext *p, void *c) { AP_JPG_CS(0, 8, n, p, c, p->nworkers); }
static void ap_join_par_worker(CustomScanState *n, shm_toc *t, void *c) { AP_JPG_CS(0, 9, n, t, c, 0); }
static void ap_join_par_shut(CustomScanState *n) { AP_JPG_CS(0, 10, n, NULL, NULL, 0); }

static const CustomExecMethods ap_join_em = {"Sift Hash Join", ap_join_begin, ap_join_exec, ap_join_end, ap_join_rescan, NULL, NULL, ap_join_par_est, ap_join_par_init, ap_join_par_reinit, ap_join_par_worker, ap_join_par_shut, ap_join_explain};
static const CustomExecMethods ap_asof_em = {.CustomName = "Sift As-Of Join", .BeginCustomScan = ap_asof_begin, .ExecCustomScan = ap_asof_exec, .EndCustomScan = ap_asof_end, .ReScanCustomScan = ap_asof_rescan, .ExplainCustomScan = ap_asof_explain};
static const CustomExecMethods ap_bagg_em = {.CustomName = "Sift Batch Aggregate", .BeginCustomScan = ap_bagg_begin, .ExecCustomScan = ap_bagg_exec, .EndCustomScan = ap_bagg_end, .ReScanCustomScan = ap_bagg_rescan, .ExplainCustomScan = ap_bagg_explain};
static const CustomExecMethods ap_push_em = {.CustomName = "Sift Join Key Aggregate", .BeginCustomScan = ap_push_begin, .ExecCustomScan = ap_push_exec, .EndCustomScan = ap_push_end, .ReScanCustomScan = ap_push_rescan, .ExplainCustomScan = ap_push_explain};

SIFT_CSCAN_CREATE_STATE(ap_join_cs, ApScopeScanState, ap_join_em, &TTSOpsVirtual)
SIFT_CSCAN_CREATE_STATE(ap_asof_cs, ApScopeScanState, ap_asof_em, &TTSOpsVirtual)
SIFT_CSCAN_CREATE_STATE(ap_bagg_cs, ApScopeScanState, ap_bagg_em, &TTSOpsVirtual)
SIFT_CSCAN_CREATE_STATE(ap_push_cs, ApScopeScanState, ap_push_em, NULL)

const CustomScanMethods sift_agg_join_plan_methods = {"Sift Hash Join", ap_join_cs};
const CustomScanMethods sift_agg_asof_plan_methods = {"Sift As-Of Join", ap_asof_cs};
const CustomScanMethods sift_agg_batch_agg_plan_methods = {"Sift Batch Aggregate", ap_bagg_cs};
const CustomScanMethods sift_agg_push_plan_methods = {"Sift Join Key Aggregate", ap_push_cs};

static bool ap_j_fact_compile(AggPlan *p, const void *arg) { return AP_JPG_CB(1, unconstify(void *, arg), (uintptr_t) p, 0) != 0; }
static void ap_j_fact_add(AggPlan *p, const void *arg) { AP_JPG_CB(2, unconstify(void *, arg), (uintptr_t) p, 0); }
static bool ap_j_gjoin_flt(void *ctx, const SiftJoinPair *pair) { return AP_JPG_CB(3, ctx, (uintptr_t) pair, 0) != 0; }
static void ap_j_par_build(void *ctx, bool to_dsm, bool *dsm_ok) { AP_JPG_CB(4, ctx, to_dsm, (uintptr_t) dsm_ok); }
static bool ap_j_asof_next(void *ctx, SiftAsofBatch *out) { return AP_JPG_CB(5, ctx, (uintptr_t) out, 0) != 0; }
static void ap_j_asof_ret(void *ctx, uint64 tag) { AP_JPG_CB(6, ctx, tag, 0); }
static bool ap_j_push_next(void *ctx, TupleTableSlot *slot) { return AP_JPG_CB(7, ctx, (uintptr_t) slot, 0) != 0; }
static bool ap_j_batch_next(void *ctx, SiftPipeBatch *out) { return AP_JPG_CB(8, ctx, (uintptr_t) out, 0) != 0; }
static void ap_j_batch_rst(void *ctx) { AP_JPG_CB(9, ctx, 0, 0); }
static bool ap_j_bagg_next(void *ctx, SiftPipeBatch *out) { return AP_JPG_CB(10, ctx, (uintptr_t) out, 0) != 0; }
static void ap_j_bagg_rst(void *ctx) { AP_JPG_CB(11, ctx, 0, 0); }
static void ap_j_rels_rst(void *arg) { AP_JPG_CB(12, arg, 0, 0); }
static void ap_j_reg_gone(void *arg) { AP_JPG_CB(13, arg, 0, 0); }
static void ap_j_sdim_fgt(void *arg) { AP_JPG_CB(14, arg, 0, 0); }
static Node *ap_j_expr_mut(Node *n, void *ctx) { return (Node *) (uintptr_t) AP_JPG_CB(15, ctx, (uintptr_t) n, 0); }
static bool ap_j_expr_walk(Node *n, void *ctx) { return AP_JPG_CB(16, ctx, (uintptr_t) n, 0) != 0; }
static bool ap_j_ps_walk(PlanState *ps, void *ctx) { return AP_JPG_CB(17, ctx, (uintptr_t) ps, 0) != 0; }

/* ---- 7. PlanBridge Globals, SQL Entrypoints, C-Only Trampolines & Callbacks ---- */

PG_FUNCTION_INFO_V1(sift_agg_explain_why);
PG_FUNCTION_INFO_V1(sift_agg_refusal_slugs);

bool		sift_explain_refusals = false;
bool		sift_refuse_notice = false;
bool		sift_refuse_count = false;
bool		sift_planning_without_sift_agg = false;
const char *const sift_agg_scope_why_subselect =
	"a sub-select reads the scope relation and is no select of it alone: the relation, a view or a sub-select that projects its columns, and the union of the two paths of a scope, are read from the units";

static const char *const ap_limit_names[] = {
#define LIMIT_NAME(id, macro, file, value, unit, what, behaviour, setting, hooked) #id,
	SIFT_LIMITS(LIMIT_NAME)
#undef LIMIT_NAME
};

const char *sift_agg_limit_name(int lim) { return ap_limit_names[lim]; }

static SiftApArgs
ap_pb_run(bool is_cb, uint32 op, SiftApArgs a)
{
	SIFT_RS_CALL(NULL, (is_cb ? sift_rs_pb_cb : sift_rs_pb_call)(op, &a, &_sift_eb));
	return a;
}

static void ap_pb_forget_cx_cb(void *arg) { (void) ap_pb_run(true, 1, (SiftApArgs) {.p = {arg}}); }
static void ap_pb_forget_arms_xact(XactEvent ev, void *arg pg_attribute_unused()) { if (ev == XACT_EVENT_ABORT) (void) ap_pb_run(true, 2, (SiftApArgs) {0}); }
static void ap_pb_forget_arms_subxact(SubXactEvent ev, SubTransactionId s pg_attribute_unused(), SubTransactionId p pg_attribute_unused(), void *arg pg_attribute_unused()) { if (ev == SUBXACT_EVENT_ABORT_SUB) (void) ap_pb_run(true, 2, (SiftApArgs) {0}); }
static void ap_pb_assign_notice(bool v, void *e pg_attribute_unused()) { (void) ap_pb_run(true, 3, (SiftApArgs) {.u = {v}}); }
static void ap_pb_assign_count(bool v, void *e pg_attribute_unused()) { (void) ap_pb_run(true, 4, (SiftApArgs) {.u = {v}}); }
static void ap_pb_normal_rels_reset(void *arg) { (void) ap_pb_run(true, 5, (SiftApArgs) {.p = {arg}}); }
static void ap_pb_mark_cte_cb(Query *q, CommonTableExpr *c, CteRead *r, CteWalk *w) { (void) ap_pb_run(true, 9, (SiftApArgs) {.p = {q, c, r, w}}); }
SIFT_PT_EXT_CB(ap_pb_date_shift_ext_cb) { (void) ap_pb_run(true, 6, (SiftApArgs) {.p = {ctx, (void *) in_u64, (void *) in_i32, NULL, out}, .u = {op, a, b, c}, .i = {d, n_u64, n_i32}}); }
SIFT_PT_EXT_CB(ap_pb_all_rewrite_ext_cb) { (void) ap_pb_run(true, 7, (SiftApArgs) {.p = {ctx, (void *) in_u64, (void *) in_i32, NULL, out}, .u = {op, a, b, c}, .i = {d, n_u64, n_i32}}); }
SIFT_PT_EXT_CB(ap_pb_shared_reduce_ext_cb) { (void) ap_pb_run(true, 8, (SiftApArgs) {.p = {ctx, (void *) in_u64, (void *) in_i32, NULL, out}, .u = {op, a, b, c}, .i = {d, n_u64, n_i32}}); }
static SiftStatus ap_pb_scope_rw_ext_cb(void *ctx, uint32 op, uint64 a, uint64 b, int c, const uint64 *in_u64, int n_u64, const int32 *in_i32, int n_i32, uint8 *io_u8, int n_u8, uint64 *out, SiftErrBuf *err) { return sift_rs_pb_cb(12, &(SiftApArgs) {.p = {ctx, (void *) in_u64, (void *) in_i32, io_u8, out}, .u = {op, a, b}, .i = {c, n_u64, n_i32, n_u8}}, err); }
static bool ap_pb_may_union_cb(const SiftAggFuseArm *a, const SiftAggFuseArm *b) { return ap_pb_run(true, 11, (SiftApArgs) {.p = {(void *) a, (void *) b}}).u[0] != 0; }
static bool ap_pb_is_agg_node(const Plan *p, const void *arg) { return IsA(p, CustomScan) && (arg == NULL ? sift_is_agg_scan_excl_join_filter((const CustomScan *) p) : sift_is_agg_family_scan((const CustomScan *) p)); }
static bool ap_pb_is_par_app(const Plan *p, const void *arg pg_attribute_unused()) { return (IsA(p, Append) || IsA(p, MergeAppend)) && p->parallel_aware; }

static RegProcedure
ap_pb_lazy_resolve_eq_cb(void *ctx, int ic, Oid key_typid)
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

void *
sift_ap_pb_cb(uint32 idx)
{
	static void *const cbs[] = {
		ap_pb_forget_cx_cb, ap_pb_forget_arms_xact, ap_pb_forget_arms_subxact, ap_pb_assign_notice,
		ap_pb_assign_count, ap_pb_normal_rels_reset, ap_pb_mark_cte_cb, ap_pb_date_shift_ext_cb,
		ap_pb_all_rewrite_ext_cb, ap_pb_shared_reduce_ext_cb, ap_pb_scope_rw_ext_cb, ap_pb_may_union_cb,
		ap_pb_lazy_resolve_eq_cb, ap_pb_is_agg_node, ap_pb_is_par_app
	};

	return idx < lengthof(cbs) ? cbs[idx] : NULL;
}

Datum sift_agg_explain_why(PG_FUNCTION_ARGS) { return (Datum) ap_pb_run(false, 216, (SiftApArgs) {.p = {fcinfo}}).u[0]; }
Datum sift_agg_refusal_slugs(PG_FUNCTION_ARGS) { return (Datum) ap_pb_run(false, 217, (SiftApArgs) {.p = {fcinfo}}).u[0]; }
SiftAggAggPrice
sift_agg_agg_price(PlannerInfo *r, RelOptInfo *l, const IndexOptInfo *ix, const SiftAggSpec *s)
{
	SiftAggAggPrice out = {0};

	(void) ap_pb_run(false, 712, (SiftApArgs) {.p = {r, l, (void *) ix, (void *) s, &out}});
	return out;
}
bool sift_agg_star_fit_raw_push(const SiftAggXDim *x, const SiftStarDim *d, int k, SiftStarPush ps, SiftStarPush *o) { return ap_pb_run(false, 1100, (SiftApArgs) {.p = {(void *) x, (void *) d, &ps, o}, .i = {k}}).u[0] != 0; }
PlannedStmt *cte_plan_query(SIFT_PLANNER_PARAMS) { return ap_pb_run(false, 901, (SiftApArgs) {.p = {parse, (void *) query_string, boundParams}, .i = {cursorOptions}}).p[0]; }
PlannedStmt *cte_plan_plain_in(SIFT_PLANNER_PARAMS, MemoryContext ca, MemoryContext *pcx, CteWalk *w, Query *pg, bool si, bool iso) { return ap_pb_run(false, 902, (SiftApArgs) {.p = {parse, (void *) query_string, boundParams, ca, pcx, w, pg}, .u = {(uint64) si | ((uint64) iso << 1)}, .i = {cursorOptions}}).p[0]; }
PlannedStmt *cte_plan_cte_alternative(SIFT_PLANNER_PARAMS, Query *ao, CteWalk *w, MemoryContext ca, MemoryContext cx, PlannedStmt **po, MemoryContext *pcx, MemoryContext *bcx, Query *pg) { return ap_pb_run(false, 904, (SiftApArgs) {.p = {parse, (void *) query_string, boundParams, pg, NULL, NULL, NULL, (void *[]) {ao, w, ca, cx, po, pcx, bcx}}, .i = {cursorOptions}}).p[0]; }
PlannedStmt *cte_plan_dimension_alternative(SIFT_PLANNER_PARAMS, const Query *op, CteWalk *w, bool md, MemoryContext cx, PlannedStmt *pl, PlannedStmt **po, MemoryContext *pcx) { return ap_pb_run(false, 905, (SiftApArgs) {.p = {parse, (void *) query_string, boundParams, NULL, NULL, NULL, NULL, (void *[]) {(void *) op, w, cx, pl, po, pcx}}, .u = {md}, .i = {cursorOptions}}).p[0]; }
PlannedStmt *cte_plan_lateral_share_alternative(SIFT_PLANNER_PARAMS, Query *lt, MemoryContext lcx, ScanMemo *mm, const SiftJoinOrigins *jo, MemoryContext ca, PlannedStmt *bt, MemoryContext bcx, const PlannedStmt *pl) { return ap_pb_run(false, 906, (SiftApArgs) {.p = {parse, (void *) query_string, boundParams, NULL, NULL, NULL, NULL, (void *[]) {lt, lcx, mm, (void *) jo, ca, bt, bcx, (void *) pl}}, .i = {cursorOptions}}).p[0]; }
PlannedStmt *cte_plan_union_buckets_alternative(SIFT_PLANNER_PARAMS, MemoryContext ca) { return ap_pb_run(false, 907, (SiftApArgs) {.p = {parse, (void *) query_string, boundParams, ca}, .i = {cursorOptions}}).p[0]; }

static void
ap_c_join_op(SiftApArgs *a)
{
	uint64		sub = a->u[0];
	const uint64 *in = (const uint64 *) a->p[2];

	if (sub == 0)
	{
		static void *const cbs[] = {
			ap_j_fact_compile, ap_j_fact_add, ap_j_gjoin_flt, ap_j_par_build, ap_j_asof_next, ap_j_asof_ret,
			ap_j_push_next, ap_j_batch_next, ap_j_batch_rst, ap_j_bagg_next, ap_j_bagg_rst, ap_j_rels_rst,
			ap_j_reg_gone, ap_j_sdim_fgt, ap_j_expr_mut, ap_j_expr_walk, ap_j_ps_walk,
			(void *) &sift_agg_join_path_methods, (void *) &sift_agg_asof_path_methods, (void *) &sift_agg_batch_agg_path_methods, (void *) &sift_agg_push_path_methods,
			(void *) &sift_agg_join_plan_methods, (void *) &sift_agg_asof_plan_methods, (void *) &sift_agg_batch_agg_plan_methods, (void *) &sift_agg_push_plan_methods,
			(void *) &sift_agg_sip_path_methods, (void *) &sift_agg_topn_path_methods, (void *) &sift_agg_two_path_methods
		};

		a->p[0] = a->u[1] < lengthof(cbs) ? cbs[a->u[1]] : NULL;
	}
	else if (sub == 1)
	{
		PlannerInfo *root = (PlannerInfo *) a->p[0];
		RelOptInfo *outer = (RelOptInfo *) a->p[1], *inner = (RelOptInfo *) (uintptr_t) in[0];
		SpecialJoinInfo *own = copyObject((SpecialJoinInfo *) (uintptr_t) in[1]);
		List	   *rlist = NIL;
		RelOptInfo *rel;

		own->min_lefthand = own->syn_lefthand = bms_copy(outer->relids);
		rel = build_join_rel(root, (Relids) (uintptr_t) in[2], outer, inner, own, NIL, &rlist);
		add_paths_to_joinrel(root, rel, outer, inner, JOIN_LEFT, own, rlist);
		set_cheapest(rel);
	}
	else if (sub == 2)
	{
		PlannerInfo *root = (PlannerInfo *) a->p[0];
		RelOptInfo *jr = (RelOptInfo *) a->p[1], *ir = (RelOptInfo *) (uintptr_t) in[0];
		JoinPathExtraData *ex = (JoinPathExtraData *) (uintptr_t) in[1];
		int			nin = (int) a->i[0];
		List	   *mat = NIL;
		ListCell   *lc;

		foreach(lc, jr->pathlist)
		{
			Path	   *p = lfirst(lc);
			bool		hit = false;

			for (int i = 3; i < nin && !hit; i++)
				hit = (uintptr_t) p == (uintptr_t) in[i];
			if (hit)
			{
				NestPath   *nest = memcpy(palloc(sizeof(NestPath)), p, sizeof(NestPath));
				Path	   *inner = &sift_create_material_path(ir, nest->jpath.innerjoinpath)->path;
				JoinCostWorkspace cost;

				nest->jpath.innerjoinpath = inner;
				sift_initial_cost_materialized_nestloop(root, &cost, (JoinType) (int) in[2], nest->jpath.outerjoinpath, inner, ex);
				final_cost_nestloop(root, nest, &cost, ex);
				mat = lappend(mat, nest);
				jr->pathlist = foreach_delete_current(jr->pathlist, lc);
			}
		}
		foreach_ptr(Path, p, mat)
			add_path(jr, p);
		list_free(mat);
	}
	else if (sub == 3)
	{
		if (a->i[0] == 0)
			SIFT_PLAN_COUNT(joins);
		else if (a->i[0] == 2)
			*a = (SiftApArgs) {.u = {sift_pg_path_more_disabled((const Path *) a->p[0], (const Path *) a->p[1]), sift_pg_path_less_disabled((const Path *) a->p[0], (const Path *) a->p[1])}};
		else if (a->i[0] == 3)
			sift_pg_path_set_disabled_nodes((Path *) a->p[0], (int32) a->i[1]);
		else if (a->i[0] == 7 || a->i[0] == 9 || a->i[0] == 10)
			a->p[0] = a->i[0] == 7 ? (void *) (sift_is_sorted_unique_path((const Path *) a->p[0]) ? ((const SiftSortedUniquePath *) a->p[0])->subpath : NULL) : a->i[0] == 9 ? (void *) nodeToString(a->p[0]) : (void *) format_type_be((Oid) a->u[1]);
		else
			a->u[0] = a->i[0] == 1 ? (uint64) (uint32) sift_pg_path_disabled_nodes((const Path *) a->p[0]) : a->i[0] == 4 ? (uint64) sift_agg_join_hash_outer_first((const HashPath *) a->p[0]) : a->i[0] == 5 ? (uint64) sift_agg_join_merge_sorts_outer((const MergePath *) a->p[0]) : a->i[0] == 6 ? (uint64) sift_nestloop_materialize_allowed((const JoinPathExtraData *) a->p[0]) : a->i[0] == 8 ? (uint64) sift_agg_join_type_code((JoinType) a->u[1]) : a->i[0] == 11 ? (uint64) RINFO_IS_PUSHED_DOWN((const RestrictInfo *) a->p[0], (Relids) a->p[1]) : (uint64) sift_is_agg_path((const CustomPath *) a->p[0]);
	}
}
