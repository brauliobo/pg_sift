/*
 * host_pg/agg_plan_leaf_hybrid.c - Minimal PG hooks, CustomScan vtables, and flat
 * `SIFT_HOST_TRY` leaf primitives for Sift Hybrid Scan & Aggregate, driven by Rust
 * `r3_apc_ffi::s1_hybrid_{plan,semi,store,exec}`. Zero C loops.
 * check-memory: allow-allocs arrays follow one chunk of hits or one batch of rows under work_mem
 */
#include "postgres.h"


#include "access/relation.h"
#include "access/table.h"
#include "access/visibilitymap.h"
#include "catalog/pg_am_d.h"
#include "commands/defrem.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
#include "optimizer/pathnode.h"
#include "optimizer/paths.h"
#include "optimizer/planner.h"
#include "optimizer/tlist.h"
#include "parser/parse_relation.h"
#include "parser/parsetree.h"
#include "storage/predicate.h"
#include "utils/ruleutils.h"
#include "utils/selfuncs.h"
#include "utils/uuid.h"

#include "agg/agg.h"
#include "agg/cost/card.h"
#include "agg/cscan.h"
#include "agg/expr/pg.h"
#include "agg/gen/gen.h"
#include "agg/hybrid/core.h"
#include "agg/hybrid/state.h"
#include "agg/join/join.h"
#include "agg/par/pg.h"
#include "agg/plan/ast.h"
#include "agg/safety.h"
#include "agg/source_rel.h"
#include "agg/test_gucs.h"
#include "agg/unique_key.h"
#include "bm25/planner/int.h"
#include "col/am/preds.h"
#include "core/catalog.h"
#include "core/dispatch.h"
#include "core/store/table_qual.h"
#include "host_pg/agg_plan_leaf.h"

typedef struct HybPlanScratch
{
	SiftStoreSchema tsch;
	SiftAggSpec spec;
	PathKey    *pk;
	List	   *scan_tlist, *group_exprs;
} HybPlanScratch;

typedef struct HybShell
{
	CustomScanState css;
	void	   *rs;
	SiftRsOwned *rs_owned;
	IndexInfo  *iinfo;
	TupleTableSlot *heapslot;
	ItemPointerData out_tid;
	SiftVis		vis;
	SiftPar		par;
	SiftHybridStore store;
	SiftStoreSchema tsch;
	Buffer		vmbuf;
	SiftMatchKeys matches;
	SiftPageMatch pm;
	SiftAggScanStats fstats;
	SiftAggParOwner owner;
	SiftAggParShape shape;
	SiftAggParEngine eng;
	SiftHybridStats stats, a_stats;
} HybShell;

static set_rel_pathlist_hook_type prev_pathlist_hook;
static create_upper_paths_hook_type prev_upper_hook;
static planner_hook_type prev_planner_hook;
static bool semi_planning = false;
static HybShell *cur_par_shell;

static Oid
hyb_int_family(void)
{
	static Oid	fam;
	if (!OidIsValid(fam))
		fam = get_opclass_family(GetDefaultOpClass(INT4OID, BTREE_AM_OID));
	return fam;
}

static const SiftColDef *hyb_leaf_def(Relation ix, int col) { return &sift_col_rel(ix)->schema->cols[sift_col_rel(ix)->first[col + 1]]; }
static bool hyb_num_stored(Relation ix, const SiftColDef *d) { return d->type == SIFT_COLT_NUMERIC && !sift_col_def_is_wide(d) && sift_store_ops_require(RelationGetRelid(ix), false)->hybrid->numeric_keys; }

static text *
hyb_index_text(void *arg)
{
	HybShell   *sh = (HybShell *) arg;
	Datum		v[INDEX_MAX_KEYS];
	bool		nu[INDEX_MAX_KEYS];
	FormIndexDatum(sh->iinfo, sh->heapslot, sh->css.ss.ps.state, v, nu);
	return nu[0] ? NULL : DatumGetTextPP(v[0]);
}

static void hyb_store_scan_quals(void *a, SiftHybridSink s, void *sa) { (void) s1_call_i(239, S1_U(a), S1_U(s), S1_U(sa), 0, 0, 0); }
static void hyb_store_scan_bridge(void *a, const SiftTidBridge *br, SiftHybridSink s, void *sa, SiftHybridStats *st) { (void) s1_call_6i(239, S1_U(a), S1_U(br), S1_U(s), S1_U(sa), S1_U(st), 0, 1, 0); }
static void hyb_vis_batch_cb(void *a, const SiftHybridBatch *b, uint64 *l) { (void) s1_call(241, S1_U(a), S1_U(b), S1_U(l), 0, 0, 0); }
static bool hyb_heap_check_cb(void *a, SiftKey k, bool q) { return s1_call_i(237, S1_U(a), k, 0, 0, q, 0) != 0; }
static bool hyb_verify_a_cb(void *a, ItemPointer t, bool w, text **d) { return s1_call_i(238, S1_U(a), S1_U(t), S1_U(d), 0, 0, w) != 0; }
static bool hyb_verify_b_cb(void *a, ItemPointer t, bool w, text **d) { return s1_call_i(238, S1_U(a), S1_U(t), S1_U(d), 0, 1, w) != 0; }
static bool hyb_verify_pt_cb(void *a, ItemPointer t, bool w, text **d) { return s1_call_i(238, S1_U(a), S1_U(t), S1_U(d), 0, 2, w) != 0; }
static bool hyb_verify_rest_cb(void *a, ItemPointer t, bool w, text **d) { return s1_call_i(238, S1_U(a), S1_U(t), S1_U(d), 0, 3, w) != 0; }
static bool hyb_next_cand_cb(void *a, SiftKey *k, float4 *s) { return s1_call_i(240, S1_U(a), S1_U(k), S1_U(s), 0, 0, 0) != 0; }
static bool hyb_next_hit_cb(void *a, SiftKey *k, float4 *s) { return s1_call_i(240, S1_U(a), S1_U(k), S1_U(s), 0, 1, 0) != 0; }
static bool hyb_match_pages_cb(void *a, BlockNumber *b, uint64 *m) { return s1_call_i(257, S1_U(a), S1_U(b), S1_U(m), 0, 1, 0) != 0; }
static void hyb_row_sink(void *a, const SiftHybridBatch *b) { (void) s1_call_i(256, S1_U(a), S1_U(b), 0, 0, 0, 0); }
static void hyb_or_sink_scan(void *a, const SiftHybridBatch *b) { (void) s1_call_i(256, S1_U(a), S1_U(b), 0, 0, 1, 0); }
static void hyb_fold_sink(void *a, const SiftHybridBatch *b) { (void) s1_call_i(267, S1_U(a), S1_U(b), 0, 0, 0, 0); }
static void hyb_or_sink_agg(void *a, const SiftHybridBatch *b) { (void) s1_call_i(267, S1_U(a), S1_U(b), 0, 0, 1, 0); }
static bool hyb_agg_recheck(void *a, uint64 k) { return hyb_heap_check_cb(a, k, true); }
static bool hyb_vetted_later(void *a pg_attribute_unused(), SiftKey k pg_attribute_unused(), bool q pg_attribute_unused()) { return true; }
static bool hyb_par_next_sb_range(void *a, uint32 *lo, uint32 *hi) { return s1_call_i(266, S1_U(a), S1_U(lo), S1_U(hi), 0, 1, 0) != 0; }
static bool hyb_par_iter_hit(void *a, SiftKey *k, float4 *s) { return s1_call_i(266, S1_U(a), S1_U(k), S1_U(s), 0, 2, 0) != 0; }
static void hyb_par_scan_morsel(void *l, const SiftMorsel *m, SiftAggParWorkerStats *s pg_attribute_unused()) { (void) s1_call_i(266, S1_U(cur_par_shell), S1_U(sift_agg_par_local_group(l)), m->first, m->n, 0, 0); }
static bool hyb_iter_page(void *a, BlockNumber *blk, uint64 *m) { return s1_call_i(266, S1_U(a), S1_U(blk), S1_U(m), 0, 3, 0) != 0; }
static Plan *sift_hybrid_plan_path(PlannerInfo *r, RelOptInfo *rel, CustomPath *b, List *tl, List *cl, List *cp pg_attribute_unused()) { return S1_P(Plan *, s1_call(212, S1_U(r), S1_U(rel), S1_U(b), S1_U(tl), S1_U(cl), 0)); }
static Plan *sift_hybrid_agg_plan_path(PlannerInfo *r, RelOptInfo *rel pg_attribute_unused(), CustomPath *b, List *tl, List *cl pg_attribute_unused(), List *cp pg_attribute_unused()) { return S1_P(Plan *, s1_call(213, S1_U(r), S1_U(b), S1_U(tl), 0, 0, 0)); }
static const CustomPathMethods sift_hybrid_path_methods = {"Sift Hybrid Scan", sift_hybrid_plan_path, NULL};
static const CustomPathMethods sift_hybrid_agg_path_methods = {"Sift Hybrid Aggregate", sift_hybrid_agg_plan_path, NULL};

static uint64
hyb_plan_inner(S1Io *io)
{
	uint64		a0 = io->a[0], a1 = io->a[1], a2 = io->a[2], a3 = io->a[3], a4 = io->a[4], a5 = io->a[5];
	int64		sub = io->i[1];
	switch (io->i[0])
	{
		case 0:
			{
				PlannerInfo *r = S1_P(PlannerInfo *, a0);
				RelOptInfo *rel = S1_P(RelOptInfo *, a1);
				bool		ok = (!sub || sift_agg_plan_shape(r, rel, S1_P(RelOptInfo *, a2))) && (a3 && sift_hybrid_par_shape_ok(r, rel, S1_P(RangeTblEntry *, a3), sub != 0));
				return (io->out[1] = S1_U(score_exprs(r, rel)), io->out[2] = (uint64) rel->relid | ((uint64) sift_query_touches_sift(r) << 32), io->out[3] = S1_U(rel->indexlist), (uint64) ok | ((uint64) is_partition(rel) << 1) | ((uint64) (bms_membership(r->all_baserels) == BMS_SINGLETON) << 2) | ((uint64) (uint32) sift_format_version << 32));
			}
		case 1:
			{
				IndexOptInfo *ix = S1_P(IndexOptInfo *, a0);
				bool		cand = (!ix->indpred || ix->predOK) && !ix->hypothetical && sift_store_ops_may_own(ix->relam, false) && sift_store_ops_serves_hybrid(sift_store_ops_for_oid(ix->indexoid, false));
				return (io->out[1] = (uint64) sift_agg_text_index(ix) | ((uint64) cand << 1) | ((uint64) (ix->relam == BTREE_AM_OID && !ix->indpred) << 2) | ((uint64) (ix->indpred != NIL) << 3) | ((uint64) (uint32) ix->nkeycolumns << 32), io->out[2] = S1_U(ix->indexkeys), io->out[3] = S1_U(ix->opfamily), (uint64) ix->indexoid | ((uint64) (uint32) ix->ncolumns << 32));
			}
		case 2:
			{
				RestrictInfo *ri = S1_P(RestrictInfo *, a0);
				ScoreRefs	sr = {(Index) a1, NIL};
				score_walker((Node *) ri->clause, &sr);
				return (io->out[1] = (uint64) ri->pseudoconstant | ((uint64) contain_volatile_functions((Node *) ri->clause) << 1) | ((uint64) is_orclause((Node *) ri->clause) << 2) | ((uint64) (sr.found != NIL) << 3), io->out[2] = is_orclause((Node *) ri->clause) ? (uint64) list_length(((BoolExpr *) ri->clause)->args) : 0, S1_U(ri->clause));
			}
		case 3:
			{
				Expr	   *q = NULL;
				bool		ok = sift_match_clause(S1_P(Node *, a0), S1_P(IndexOptInfo *, a1), &q);
				return (io->out[1] = S1_U(q), (uint64) ok);
			}
		case 5:
			{
				RangeTblEntry *rte = S1_P(RangeTblEntry *, a0);
				const SiftStoreOps *ops = sift_relid_is_sift_table(rte->relid) ? sift_store_ops_for_oid(rte->relid, true) : NULL;
				bool		tbl = sift_store_ops_serves_hybrid(ops) && ops->zone && ops->schema(rte->relid, true, &S1_P(HybPlanScratch *, a1)->tsch);
				return (io->out[1] = rte->relid, (uint64) tbl | ((uint64) (tbl && ops->hybrid->numeric_keys) << 1));
			}
		case 6:
			if (sub == 0)
			{
				Relation	cr = S1_P(Relation, a1);
				const SiftColDef *d = cr ? hyb_leaf_def(cr, (int) a3) : NULL;
				bool		in_st = !cr && (int) a3 > 0 && (int) a3 <= S1_P(HybPlanScratch *, a0)->tsch.natts && S1_P(HybPlanScratch *, a0)->tsch.att_first[a3] >= 0;
				return cr ? (1ULL | ((uint64) ((Oid) a2 == NUMERICOID && hyb_num_stored(cr, d)) << 2) | ((uint64) sift_col_def_array_image(d) << 3) | ((uint64) sift_col_def_arrlen_head(d) << 4)) : ((uint64) in_st | ((uint64) (in_st && sift_store_table_col_exact(&S1_P(HybPlanScratch *, a0)->tsch, (int) a3)) << 1));
			}
			{
				ScoreRefs	sr = {(Index) a3, NIL};
				Node	   *e = S1_P(Node *, a2);
				if (sub == 11)
					score_walker(e, &sr);
				return sub == 1 ? sift_collate_is_c((Oid) a2) : sub == 2 ? S1_U(sift_store_bool_qual((Expr *) e)) : sub == 3 ? (uint64) get_op_opfamily_strategy((Oid) a2, S1_P(Oid *, a0)[(int) a3]) : sub == 4 ? (uint64) get_op_opfamily_strategy((Oid) a2, hyb_int_family()) : sub == 5 ? S1_U(sift_store_table_qual(&S1_P(HybPlanScratch *, a0)->tsch, S1_P(Expr *, a1))) : sub == 6 ? (hyb_num_stored(S1_P(Relation, a1), hyb_leaf_def(S1_P(Relation, a1), (int) a3)) && (IsA(e, Param) || (IsA(e, Const) && sift_col_numeric_key_fits(hyb_leaf_def(S1_P(Relation, a1), (int) a3)->scale, ((Const *) e)->constvalue)))) : sub == 7 ? !isnan(((const Const *) e)->consttype == FLOAT4OID ? sift_f4_datum_wide(((const Const *) e)->constvalue) : DatumGetFloat8(((const Const *) e)->constvalue)) : sub == 10 ? (e && !contain_var_clause(e) && !contain_volatile_functions(e) && !contain_subplans(e) && !(IsA(e, Const) && ((Const *) e)->constisnull)) : (contain_mutable_functions(e) || sr.found != NIL);
			}
		case 7:
			if (sub == 0)
				return (io->out[1] = (uint64) (int64) effective_cache_size, io->out[2] = (uint64) (uint32) max_parallel_workers_per_gather | ((uint64) (enable_nestloop && enable_indexscan) << 32) | ((uint64) (SIFT_BLK_PAGES & 0xffff) << 40), io->f[0] = sift_f2_granule_rows(), io->f[1] = cpu_operator_cost, io->f[2] = random_page_cost, io->f[3] = cpu_tuple_cost, (uint64) (int64) work_mem);
			if (sub == 2)
			{
				const Node *lim = IsA(S1_P(Plan *, a0), Limit) ? ((const Limit *) S1_P(Plan *, a0))->limitCount : NULL;
				return (io->out[1] = (lim && IsA(lim, Const)) ? (uint64) DatumGetInt64(((const Const *) lim)->constvalue) : 0, io->f[0] = S1_P(Plan *, a0)->plan_rows, (uint64) (lim && IsA(lim, Const)));
			}
			return sub == 1 ? (io->out[1] = (uint64) (uint32) S1_P(SubPlan *, a0)->plan_id, (uint64) list_member_int(S1_P(SubPlan *, a0)->setParam, (int) a1))
				: sub == 3 ? (io->out[1] = (uint64) scan_limit(S1_P(PlannerInfo *, a0), true), (uint64) sorted_by_score(S1_P(PlannerInfo *, a0), S1_P(RelOptInfo *, a1), &S1_P(HybPlanScratch *, a2)->pk) | ((uint64) (score_exprs(S1_P(PlannerInfo *, a0), S1_P(RelOptInfo *, a1)) != NIL) << 1))
				: (io->f[0] = S1_P(Path *, a0)->total_cost, 0ULL);
		case 8:
			if (sub == 2)
			{
				RelOptInfo *rel = S1_P(RelOptInfo *, a0);
				double		docs = Max(rel->tuples, 1.0) * io->f[0], posts = docs;
				Cost		dict = 0;
				bool		ok = sift_query_estimate(S1_P(IndexOptInfo *, a1), S1_P(List *, a2), &docs, &posts, &dict);
				return (io->f[0] = docs, io->f[1] = posts, io->f[2] = dict, io->f[3] = rel->allvisfrac, io->out[1] = (uint64) rel->pages, memcpy(&io->out[2], &rel->tuples, sizeof(double)), (uint64) ok);
			}
			io->f[0] = sub == 0 ? clause_selectivity(S1_P(PlannerInfo *, a0), S1_P(Node *, a1), (Index) a2, JOIN_INNER, NULL) : sub == 1 ? clauselist_selectivity(S1_P(PlannerInfo *, a0), S1_P(List *, a1), (Index) a2, JOIN_INNER, NULL) : a4 ? sift_agg_table_prune(S1_P(PlannerInfo *, a0), (Index) a1, S1_P(List *, a2), sift_agg_table_lead((Oid) a3)) : sift_agg_index_prune(S1_P(PlannerInfo *, a0), S1_P(RelOptInfo *, a1), S1_P(IndexOptInfo *, a3), S1_P(List *, a2));
			return 0;
		case 10:
			{
				CustomPath *cp = (CustomPath *) sift_agg_make_path(S1_P(RelOptInfo *, a1), &sift_hybrid_path_methods, io->f[0], io->f[1], io->f[2], (sub & 1) ? list_make1(S1_P(HybPlanScratch *, a2)->pk) : NIL, S1_P(List *, a4), NIL);
				cp->path.parallel_safe = (sub & 2) != 0;
				if (sub & 4)
					sift_hybrid_par_add_partial(S1_P(PlannerInfo *, a0), S1_P(RelOptInfo *, a1), S1_P(IndexOptInfo *, a3), cp, io->f[1], cp->path.rows);
				return S1_V(add_path(S1_P(RelOptInfo *, a1), &cp->path));
			}
		case 11:
			{
				HybPlanScratch *sc = S1_P(HybPlanScratch *, a3);
				List	   *a = S1_P(List *, a4);
				bool		ok = sift_agg_compile_aggregate(S1_P(PlannerInfo *, a0), S1_P(RelOptInfo *, a1), S1_P(RelOptInfo *, a2), list_nth(a, 0), list_nth(a, 1), sub ? &sc->tsch : NULL, list_nth(a, 2), &sc->spec, &sc->scan_tlist, &sc->group_exprs);
				return (io->out[1] = ok ? S1_U(&sc->spec) : 0, io->out[2] = ok ? S1_U(sc->scan_tlist) : 0, (uint64) ok | ((uint64) (ok && sift_agg_spec_reads_score(&sc->spec)) << 1));
			}
		case 14:
			{
				PlannerInfo *r = S1_P(PlannerInfo *, a0);
				RelOptInfo *rel = S1_P(RelOptInfo *, a1), *out = S1_P(RelOptInfo *, a2);
				HybPlanScratch *sc = S1_P(HybPlanScratch *, a3);
				if (sub == 0)
				{
					RangeTblEntry *rte = planner_rt_fetch(rel->relid, r);
					bool		ok = max_parallel_workers_per_gather > 0 && sift_parallel_scan && rel->consider_parallel && r->glob->parallelModeOK && sc->spec.lock_k <= 0 && !sc->spec.ext && !r->parse->hasRowSecurity && !rte->securityQuals && !rte->security_barrier && is_parallel_safe(r, S1_P(Node *, a4)) && is_parallel_safe(r, (Node *) out->reltarget->exprs) && is_parallel_safe(r, S1_P(Node *, a5)) && !sift_agg_spec_serial_why(r, &sc->spec) && !(sift_agg_exact_float && sift_agg_has_float_sum_avg(&sc->spec)) && !sift_agg_par_distinct_why(&sc->spec);
					return (io->out[1] = (uint64) (int64) sift_agg_par_min_rows, io->out[2] = (uint64) (uint32) sift_agg_par_count_distinct(&sc->spec) | ((uint64) (uint32) sc->spec.nkeys << 16) | ((uint64) (uint32) sc->spec.nsets << 32), io->f[0] = parallel_setup_cost, io->f[1] = cpu_tuple_cost, io->f[2] = parallel_tuple_cost, (uint64) ok | ((uint64) (parallel_setup_cost == 0.0 || debug_parallel_query != DEBUG_PARALLEL_OFF || sift_agg_par_min_rows == 0) << 1) | ((uint64) (uint32) max_parallel_workers_per_gather << 32));
				}
				if (sub == 1)
				{
					int			nw = sift_agg_par_fit_workers((int) a4, false, sift_agg_par_count_distinct(&sc->spec) != 0);
					return (io->out[1] = nw > 0 ? sift_agg_par_two_stage_cap((uint32) nw) : 0, io->f[0] = nw > 0 ? sift_agg_par_participants(nw) : 1.0, (uint64) (uint32) nw);
				}
				{
					List	   *p = S1_P(List *, a4);
					SiftAggSpec ps = sc->spec;
					double		gr = io->f[1];
					CustomPath *cp;
					GatherPath *g;
					ps.par_strategy = (SiftAggParStrategy) ((a5 >> 16) & 0xffff);
					ps.par_workers = (int) (a5 & 0xffff);
					ps.part_finish = false;
					ps.serial_because = NULL;
					cp = (CustomPath *) sift_agg_make_parallel_path(out, &sift_hybrid_agg_path_methods, io->f[0], io->f[0], gr / io->f[2], ps.par_workers, NIL, list_make5(linitial(p), lsecond(p), sift_agg_spec_pack(&ps), lthird(p), list_make2(lfourth(p), makeInteger((int) (a5 >> 32)))), NIL);
					g = create_gather_path(r, out, &cp->path, out->reltarget, NULL, &gr);
					g->path.startup_cost = g->path.total_cost = io->f[0];
					return S1_V(add_path(out, (Path *) g));
				}
			}
		case 15:
			{
				PlannerInfo *r = S1_P(PlannerInfo *, a0);
				CustomPath *best = S1_P(CustomPath *, a1);
				List	   *p = S1_P(List *, a2), *ints = linitial(p);
				CustomScan *cs = makeNode(CustomScan);
				cs->scan.plan.targetlist = lsecond(p);
				cs->scan.plan.qual = lthird(p);
				cs->custom_scan_tlist = lfourth(p);
				cs->custom_exprs = list_nth(p, 4);
				cs->custom_private = list_nth(p, 5);
				cs->flags = best->flags;
				cs->scan.plan.parallel_aware = sub ? best->path.parallel_aware : false;
				cs->scan.plan.parallel_safe = sub ? best->path.parallel_safe : false;
				cs->scan.scanrelid = sub ? 0 : (Index) a3;
				cs->methods = sub ? &sift_hybrid_agg_plan_methods : &sift_hybrid_plan_methods;
				r->glob->relationOids = lappend_oid(lappend_oid(r->glob->relationOids, (Oid) list_nth_int(ints, SIFT_HYBP_TEXT_INDEX)), (Oid) list_nth_int(ints, SIFT_HYBP_STORE_OID));
				return S1_U(&cs->scan.plan);
			}
		case 16:
			if (sub == 1)
			{
				Query	   *s = copyObject(S1_P(Query *, a0));
				const OpExpr *j = S1_P(const OpExpr *, a1);
				SubLink    *arr = memcpy(makeNode(SubLink), &(SubLink) {.xpr.type = T_SubLink, .subLinkType = ARRAY_SUBLINK, .subselect = (Node *) s, .location = -1}, sizeof(SubLink));
				ScalarArrayOpExpr *sa = memcpy(makeNode(ScalarArrayOpExpr), &(ScalarArrayOpExpr) {.xpr.type = T_ScalarArrayOpExpr, .opno = j->opno, .opfuncid = get_opcode(j->opno), .useOr = true, .inputcollid = j->inputcollid, .args = list_make2(copyObject(S1_P(Var *, a3)), arr), .location = -1}, sizeof(ScalarArrayOpExpr));
				s->targetList = list_make1(S1_P(void *, a2));
				s->jointree->quals = (Node *) make_ands_explicit(S1_P(List *, a4));
				s->limitCount = S1_P(Node *, a5);
				((Var *) linitial(sa->args))->varlevelsup = 0;
				return S1_U(sa);
			}
			if (sub == 2)
			{
				Plan	   *pl = S1_P(Plan *, a0);
				const CustomScanMethods *m = (pl && IsA(pl, CustomScan)) ? ((const CustomScan *) pl)->methods : NULL;
				return (io->out[1] = pl ? S1_U(pl->lefttree) : 0, io->out[2] = pl ? S1_U(pl->righttree) : 0, io->f[0] = pl ? pl->total_cost : 0.0, (uint64) (m == &sift_hybrid_plan_methods || m == &sift_hybrid_agg_plan_methods));
			}
			if (sub == 4)
			{
				List	   *l = S1_P(List *, a0);
				return (sift_agg_tlist_add(&l, copyObject(S1_P(Expr *, a1)), NULL, false), S1_U(l));
			}
			if (sub == 5)
			{
				bool		im = false;
				return (uint64) sift_is_score_expr(S1_P(Node *, a0), (Index) a1, &im) | ((uint64) im << 1);
			}
			return sub == 0 ? (io->out[1] = (uint64) sift_catalog()->match_idx_func | ((uint64) sift_enable_scan << 32), io->out[2] = semi_planning, (uint64) sift_catalog()->match_op | ((uint64) sift_catalog()->match_func << 32))
				: sub == 3 ? (io->out[1] = agg_query_has_extern_param(S1_P(const Node *, a0)), (uint64) (sift_enable_scan && S1_P(const Query *, a0)->commandType == CMD_SELECT && S1_P(const Query *, a0)->hasSubLinks && !S1_P(const Query *, a0)->rowMarks))
				: sub == 6 ? sift_agg_att_not_null((Oid) a0, (AttrNumber) a1)
				: sub == 7 ? S1_V(S1_P(Query *, a0)->jointree->quals = (Node *) make_ands_explicit(S1_P(List *, a1)))
				: sub == 8 ? S1_U(score_outputs(S1_P(PlannerInfo *, a0), S1_P(RelOptInfo *, a1), S1_P(List *, a2)))
				: sub == 9 ? S1_U(S1_P(CustomPath *, a0)->custom_private)
				: sub == 10 ? S1_U(S1_P(RestrictInfo *, a0)->clause)
				: sub == 11 ? (a2 == 0 ? (tlist_member(S1_P(Expr *, a1), S1_P(List *, a0)) != NULL) : a2 == 1 ? list_member(S1_P(List *, a0), S1_P(void *, a1)) : S1_U(list_append_unique(S1_P(List *, a0), S1_P(void *, a1))))
				: sub == 12 ? (uint64) (int64) sift_hyb_acl_push_max((int) a0, (int) a1)
				: sub == 13 ? S1_U(relation_open((Oid) a0, AccessShareLock))
				: sub == 14 ? S1_V(relation_close(S1_P(Relation, a0), AccessShareLock))
				: sub == 15 ? (IsA(S1_P(const Node *, a0), SubPlan) ? (io->out[1] = S1_P(const SubPlan *, a0)->subLinkType, 2ULL) : IsA(S1_P(const Node *, a0), AlternativeSubPlan) ? (io->out[1] = S1_U(linitial(S1_P(const AlternativeSubPlan *, a0)->subplans)), 1ULL) : 0ULL)
				: (io->out[1] = (uint64) (int64) S1_P(const BooleanTest *, a0)->location, (uint64) S1_P(const BooleanTest *, a0)->booltesttype);
		default:
			return io->i[0] == 4 ? (io->out[1] = sub ? S1_U(S1_P(PlannerInfo *, a0)->init_plans) : S1_U(S1_P(PlannerInfo *, a0)->processed_tlist), io->out[2] = sub ? S1_U(S1_P(PlannerInfo *, a0)->glob->subplans) : (a2 ? S1_U(((GroupPathExtraData *) S1_P(void *, a2))->havingQual) : 0), io->out[3] = a1 ? (sub ? S1_U(planner_rt_fetch(S1_P(RelOptInfo *, a1)->relid, S1_P(PlannerInfo *, a0))) : S1_U(S1_P(RelOptInfo *, a1)->baserestrictinfo)) : 0, a1 ? (sub ? S1_U(S1_P(RelOptInfo *, a1)->pathlist) : S1_U(S1_P(RelOptInfo *, a1)->reltarget->exprs)) : 0)
				: io->i[0] == 9 ? sift_hybrid_par_can_parallel(S1_P(PlannerInfo *, a0), S1_P(RelOptInfo *, a1), (a3 & 1) != 0, (a3 & 2) != 0, sub, list_nth(S1_P(List *, a2), 0), list_nth(S1_P(List *, a2), 1), list_nth(S1_P(List *, a2), 2), list_nth(S1_P(List *, a2), 3))
				: io->i[0] == 12 ? (sub < 0 ? S1_V(sift_agg_refuse("search", AGG_REFUSE_COST, "a scan of a btree on the other conditions reads fewer rows than the scan walks postings", 0, -1)) : (io->f[0] = sub == 0 ? 1.0 : estimate_num_groups(S1_P(PlannerInfo *, a0), S1_P(HybPlanScratch *, a2)->group_exprs, io->f[1], NULL, NULL), (uint64) (a3 && sift_agg_search_key_first(S1_P(PlannerInfo *, a0), S1_P(RelOptInfo *, a1), io->f[2]))))
				: (sub ? S1_V(sift_agg_add_path(S1_P(RelOptInfo *, a0), &sift_hybrid_agg_path_methods, io->f[0], io->f[0], io->f[1], NIL, list_make5(linitial(S1_P(List *, a2)), lsecond(S1_P(List *, a2)), sift_agg_spec_pack(&S1_P(HybPlanScratch *, a1)->spec), lthird(S1_P(List *, a2)), list_make2(lfourth(S1_P(List *, a2)), makeInteger(list_length(S1_P(HybPlanScratch *, a1)->scan_tlist)))), NIL)) : 0ULL, (uint64) list_length(S1_P(HybPlanScratch *, a1)->scan_tlist));
	}
}

void sift_s1_hyb_plan_leaf(S1Io *io) { io->out[0] = hyb_plan_inner(io); }

static uint64
hyb_exec_inner(S1Io *io)
{
	uint64		a0 = io->a[0], a1 = io->a[1], a2 = io->a[2], a3 = io->a[3], a4 = io->a[4], a5 = io->a[5];
	HybShell   *sh = S1_P(HybShell *, a0);
	switch (io->i[0])
	{
		case 0:
			{
				CustomScan *cs = (CustomScan *) sh->css.ss.ps.plan;
				TupleTableSlot *sl = sh->css.ss.ss_ScanTupleSlot;
				uint64		p[24] = {S1_U(sh->rs), S1_U(cs), S1_U(sh->css.ss.ss_currentRelation), S1_U(sh->css.ss.ps.state), S1_U(cs->custom_private), S1_U(cs->custom_exprs), S1_U(cs->custom_scan_tlist), S1_U(sh->css.ss.ps.state->es_query_cxt), S1_U(&sh->vis), S1_U(&sh->par), S1_U(&sh->matches), S1_U(&sh->pm), S1_U(&sh->stats), S1_U(&sh->out_tid), S1_U(sl), S1_U(sl->tts_values), S1_U(sl->tts_isnull), (uint64) sl->tts_tupleDescriptor->natts, S1_U(sh->css.ss.ps.ps_ExprContext->ecxt_per_tuple_memory), (uint64) (int64) work_mem, S1_U(&sh->a_stats), S1_U(&sh->vmbuf), S1_U(sh->css.ss.ps.state->es_snapshot), (uint64) cs->scan.scanrelid | ((uint64) cs->scan.plan.parallel_aware << 32)};
				return (memcpy(S1_P(uint64 *, a1), p, sizeof(p)), S1_U(sh->rs));
			}
		case 1:
			if (a1)
			{
				sh->rs = S1_P(void *, a1);
				sh->rs_owned = sift_rs_own(S1_P(EState *, a2)->es_query_cxt, sh->rs, S1_P(void (*) (void *), a3));
			}
			else
			{
				if (sh->rs_owned)
					sift_rs_owned_drop(sh->rs_owned);
				sh->rs_owned = NULL;
				sh->rs = NULL;
			}
			return 0;
		case 2:
			if (a3 == 1)
				return S1_U(a2 ? table_open((Oid) a1, AccessShareLock) : index_open((Oid) a1, AccessShareLock));
			if (a3 == 2)
				return a2 ? S1_V(table_close(S1_P(Relation, a1), AccessShareLock)) : S1_V(index_close(S1_P(Relation, a1), AccessShareLock));
			{
				const SiftStoreOps *ops = sift_store_ops_require((Oid) a1, a2 != 0);
				if (a2)
					ops->schema((Oid) a1, true, &sh->tsch);
				return (io->out[1] = a2 ? S1_U(sh->tsch.att_first) : 0, io->out[2] = (uint64) IndexGetRelation((Oid) a1, true), S1_U(ops));
			}
		case 3:
			sh->iinfo = BuildIndexInfo(S1_P(Relation, a1));
			sh->heapslot = table_slot_create(S1_P(Relation, a2), NULL);
			return (io->out[1] = S1_U(CreateExprContext(sh->css.ss.ps.state)), io->out[2] = S1_U(sh->heapslot), io->out[3] = S1_U(sift_mem_allocset_create(sh->css.ss.ps.state->es_query_cxt, "sift hybrid scan")), S1_U(CreateExprContext(sh->css.ss.ps.state)));
		case 5:
			{
				ScanKey		k = NULL;
				IndexRuntimeKeyInfo *rt = NULL;
				IndexArrayKeyInfo *ak = NULL;
				int			nk = 0, nrt = 0, na = 0;
				ExecIndexBuildScanKeys(&sh->css.ss.ps, S1_P(Relation, a1), S1_P(List *, a2), false, &k, &nk, &rt, &nrt, &ak, &na);
				SIFT_INVARIANT(na == 0, "sift: the index of a hybrid scan takes an array qual as one key");
				return (io->out[1] = S1_U(rt), io->out[2] = (uint64) (uint32) nk | ((uint64) (uint32) nrt << 32), io->out[3] = sizeof(ScanKeyData), S1_U(k));
			}
		case 7:
			{
				const ScanKeyData *sk = a4 ? S1_P(IndexRuntimeKeyInfo *, a1)[a2].scan_key : &S1_P(const ScanKeyData *, a1)[a2];
				int			sz = ((sk->sk_flags & SK_SEARCHARRAY) && !(sk->sk_flags & SK_ISNULL) && DatumGetPointer(sk->sk_argument)) ? ArrayGetNItems(ARR_NDIM(DatumGetArrayTypeP(sk->sk_argument)), ARR_DIMS(DatumGetArrayTypeP(sk->sk_argument))) : 0;
				Relation	ix = S1_P(Relation, a3);
				Oid			ty = ix ? TupleDescAttr(RelationGetDescr(ix), sk->sk_attno - 1)->atttypid : InvalidOid;
				bool		ex = (!ix || (sk->sk_flags & (SK_ISNULL | SK_SEARCHNULL | SK_SEARCHNOTNULL | SK_SEARCHARRAY))) ? true : ty == NUMERICOID ? sift_col_numeric_key_fits(sift_col_rel(ix)->schema->cols[sift_col_rel(ix)->first[sk->sk_attno]].scale, sk->sk_argument) : (ty == FLOAT4OID || ty == FLOAT8OID) ? !isnan((OidIsValid(sk->sk_subtype) ? sk->sk_subtype : ty) == FLOAT4OID ? sift_f4_datum_wide(sk->sk_argument) : DatumGetFloat8(sk->sk_argument)) : true;
				return (io->out[1] = (uint64) (uint32) sz, io->out[2] = ex, (uint64) sk->sk_flags);
			}
		case 8:
			{
				Oid			ty = (Oid) a1;
				SiftColValue *v = S1_P(SiftColValue *, a3);
				key_value(ty == VARCHAROID ? TEXTOID : ty, -1, (Datum) a2, v);
				if (ty == TEXTOID || ty == VARCHAROID)
					v->v.s = memcpy(MemoryContextAlloc(S1_P(MemoryContext, a4), Max(v->len, 1)), v->v.s, v->len);
				return 0;
			}
		case 9:
			if (a1 == 0)
				return (sift_phase_visit(sift_resource_id(agg_hybrid_arrays, eval_array_visits, count)), io->out[1] = S1_U(MemoryContextAllocZero(S1_P(MemoryContext, a3), sizeof(SiftArrQuery))), S1_P(SiftArrQuery *, io->out[1])->kind = (SiftArrKind) a4, S1_U(array_create_iterator(DatumGetArrayTypeP((Datum) a2), 0, NULL)));
			if (a1 == 1)
			{
				Datum		val = 0;
				bool		nu = false;
				SiftArrQuery *aq = S1_P(SiftArrQuery *, a3);
				if (!array_iterate(S1_P(ArrayIterator, a2), &val, &nu))
					return 0;
				if (nu)
					return (aq->has_null = true, 1ULL);
				{
					MemoryContext old = MemoryContextSwitchTo(S1_P(MemoryContext, a5));
					text	   *t = aq->kind == SIFT_ARR_TEXT ? DatumGetTextPP(val) : NULL;
					io->out[1] = !sift_arr_query_add(aq, t ? (const uint8 *) VARDATA_ANY(t) : NULL, t ? VARSIZE_ANY_EXHDR(t) : 0, t ? 0 : (aq->kind == SIFT_ARR_INT4 ? DatumGetInt32(val) : DatumGetInt64(val)), S1_P(Size *, a4));
					return (MemoryContextSwitchTo(old), 1ULL);
				}
			}
			array_free_iterator(S1_P(ArrayIterator, a2));
			if (!a4 && S1_P(SiftArrQuery *, a3)->n > 0)
				S1_P(SiftArrQuery *, a3)->seen = MemoryContextAllocZero(S1_P(MemoryContext, a5), S1_P(SiftArrQuery *, a3)->n * sizeof(uint32));
			return (io->out[1] = S1_P(SiftArrQuery *, a3)->has_null, io->out[2] = sizeof(SiftArrQuery), (uint64) S1_P(SiftArrQuery *, a3)->n);
		case 18:
			if (a4 == 1)
			{
				MemoryContext old = MemoryContextSwitchTo(S1_P(MemoryContext, a2));
				text	   *d = NULL;
				bool		m = sift_rank_verify_doc(&sh->vis, sh->heapslot, S1_P(ItemPointer, a1), true, &d, hyb_index_text, sh) && sift_plan_recheck(S1_P(SiftPlan *, a3), d);
				return (MemoryContextSwitchTo(old), MemoryContextReset(S1_P(MemoryContext, a2)), (uint64) m);
			}
			return sift_rank_verify_doc(&sh->vis, sh->heapslot, S1_P(ItemPointer, a1), a3 != 0, S1_P(text **, a2), hyb_index_text, sh);
		case 20:
			{
				MemoryContext cx = AllocSetContextCreate(CurrentMemoryContext, "sift hybrid bound selectivity", ALLOCSET_SMALL_SIZES), old = MemoryContextSwitchTo(cx);
				Query	   *q = memcpy(makeNode(Query), &(Query) {.type = T_Query, .commandType = CMD_SELECT}, sizeof(Query));
				PlannerInfo *r = memcpy(makeNode(PlannerInfo), &(PlannerInfo) {.type = T_PlannerInfo, .parse = q, .glob = makeNode(PlannerGlobal), .query_level = 1, .planner_cxt = CurrentMemoryContext, .wt_param_id = -1, .join_domains = list_make1(makeNode(JoinDomain))}, sizeof(PlannerInfo));
				RangeTblEntry *rte = memcpy(makeNode(RangeTblEntry), &(RangeTblEntry) {.type = T_RangeTblEntry, .rtekind = RTE_RELATION, .relid = RelationGetRelid(S1_P(Relation, a1)), .relkind = RELKIND_RELATION, .rellockmode = AccessShareLock, .inFromCl = true}, sizeof(RangeTblEntry));
				r->glob->boundParams = sh->css.ss.ps.state->es_param_list_info;
				q->rtable = list_make1(rte);
				addRTEPermissionInfo(&q->rteperminfos, rte);
				setup_simple_rel_arrays(r);
				build_simple_rel(r, 1, NULL);
				io->f[0] = clauselist_selectivity(r, (List *) estimate_expression_value(r, copyObject(S1_P(Node *, a2))), 1, JOIN_INNER, NULL);
				return (MemoryContextSwitchTo(old), S1_V(MemoryContextDelete(cx)));
			}
		case 21:
			if (a1 == 3)
				return S1_V(sh->par = (SiftPar) {.sh = S1_P(void *, a3), .area = sh->css.ss.ps.state->es_query_dsa});
			{
				uint32		nsb = (uint32) (((uint64) sift_vis_nblocks(S1_P(Relation, a4)) + SIFT_SB_PAGES - 1) / SIFT_SB_PAGES);
				MemoryContext tmp = sift_mem_allocset_create(CurrentMemoryContext, "sift hybrid par dir"), old = MemoryContextSwitchTo(tmp);
				SiftIndexState *ist = sift_state_open(S1_P(Relation, a5), tmp);
				Size		len = 0;
				void	   *blob = sift_dir_export(ist->dir, &len);
				sh->par = (SiftPar) {.sh = a1 == 2 ? sh->par.sh : S1_P(void *, a3), .area = sh->css.ss.ps.state->es_query_dsa};
				if (a1 == 2)
					sift_par_reinit(sh->par.sh, sh->par.area, S1_P(ParallelContext *, a2)->nworkers, nsb);
				else
					sift_par_init(sh->par.sh, S1_P(ParallelContext *, a2)->nworkers, nsb);
				sift_par_set_bind(sh->par.sh, sh->par.area, blob, len);
				sift_state_close(ist);
				return (MemoryContextSwitchTo(old), S1_V(MemoryContextDelete(tmp)));
			}
		case 25:
			{
				dsa_area   *dsa = sh->css.ss.ps.state->es_query_dsa;
				if (a1 == 0)
				{
					dsa_pointer dp;
					if ((Size) a3 > sh->shape.shared_bytes)
						ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("hybrid directory exceeds the reserved parallel layout")));
					dp = dsa ? dsa_allocate_extended(dsa, (Size) a3, DSA_ALLOC_NO_OOM) : InvalidDsaPointer;
					return DsaPointerIsValid(dp) ? (memcpy(dsa_get_address(dsa, dp), S1_P(const void *, a2), (Size) a3), io->out[1] = S1_U(dsa_get_address(dsa, dp)), (uint64) dp) : InvalidDsaPointer;
				}
				return a1 == 1 ? ((DsaPointerIsValid((dsa_pointer) a2) && dsa) ? S1_V(dsa_free(dsa, (dsa_pointer) a2)) : 0) : ((DsaPointerIsValid((dsa_pointer) a2) && dsa) ? S1_U(dsa_get_address(dsa, (dsa_pointer) a2)) : 0);
			}
		case 27:
			{
				SiftAggParDsmHdr *ah = S1_P(SiftAggParDsmHdr *, a1);
				SiftAggParRun *run = S1_P(SiftAggParRun *, a3);
				MemoryContext old = MemoryContextSwitchTo(S1_P(MemoryContext, a4));
				HybShell   *prev = cur_par_shell;
				bool		got = false;
				sift_agg_par_launched(&sh->owner, S1_P(MemoryContext, a4), &ah->mem_budget);
				if (!run)
				{
					sift_agg_par_engine_make(&sh->eng, S1_P(const SiftAggSpec *, a5), S1_P(MemoryContext, a4), sh->css.ss.ps.ps_ExprContext->ecxt_per_tuple_memory, S1_P(TupleDesc, (uintptr_t) io->i[2]), ah, NULL, NULL, sh->css.ss.ps.state->es_snapshot);
					sh->eng.scan_morsel = hyb_par_scan_morsel;
					sh->eng.scan_unmatched = NULL;
					run = sift_agg_par_run_new(ah, &sh->eng, NULL);
				}
				cur_par_shell = sh;
				PG_TRY();
				{
					got = sift_agg_par_next(run, S1_P(TupleTableSlot *, a2)->tts_values, S1_P(TupleTableSlot *, a2)->tts_isnull);
				}
				PG_CATCH();
				{
					cur_par_shell = prev;
					MemoryContextSwitchTo(old);
					PG_RE_THROW();
				}
				PG_END_TRY();
				cur_par_shell = prev;
				return (MemoryContextSwitchTo(old), io->out[1] = S1_U(run), (uint64) got);
			}
		case 29:
			if (a1 == 0)
				return sift_iter_next(S1_P(SiftMatchIter *, a2), S1_P(SiftPageMatch *, a3));
			if (a1 == 1)
				return S1_V(sift_vis_blocks_allvisible(S1_P(SiftVis *, a2), S1_P(const BlockNumber *, a3), (uint32) a4, S1_P(uint64 *, a5)));
			if (a1 == 2)
				return (uint64) (int64) sift_vis_filter_page(S1_P(SiftVis *, a2), (BlockNumber) a3, S1_P(uint64 *, a4));
			if (a1 == 3)
				return S1_P(bool (*) (void *), a2)(S1_P(void *, a3));
			if (a1 == 4)
			{
				const ColView *cv = S1_P(const ColView *, a2);
				int			r = (int) a3;
				Oid			ty = (Oid) a4;
				if (cv->isnull && cv->isnull[r])
					return (io->out[1] = 1, (uint64) (!cv->tag || cv->tag[r] == 0));
				if (cv->tag && cv->tag[r])
					return 0;
				io->out[2] = (ty == TEXTOID || ty == VARCHAROID) ? (uint64) PointerGetDatum(cstring_to_text_with_len(cv->s[r], (int) cv->slen[r]))
					: ty == NUMERICOID ? (uint64) sift_agg_scaled_numeric(sift_i128_of_i64(cv->i[r]), (int) io->i[2])
					: ty == FLOAT4OID ? (uint64) sift_f4_datum(cv->f[r])
					: ty == FLOAT8OID ? (uint64) Float8GetDatum(cv->f[r])
					: ty == UUIDOID ? (uint64) UUIDPGetDatum(memcpy(palloc(UUID_LEN), cv->s[r], UUID_LEN))
					: (ty == TEXTARRAYOID || ty == INT4ARRAYOID || ty == INT8ARRAYOID) ? (uint64) PointerGetDatum(memcpy(palloc(cv->slen[r]), cv->s[r], cv->slen[r]))
					: (uint64) group_int_datum(ty, cv->i[r]);
				return 1;
			}
			return a1 == 5 ? (IsMVCCSnapshot(sh->css.ss.ps.state->es_snapshot) && VM_ALL_VISIBLE(S1_P(Relation, a2), (BlockNumber) a3, &sh->vmbuf))
				: a1 == 6 ? S1_V(tuplestore_puttupleslot(S1_P(Tuplestorestate *, a2), S1_P(TupleTableSlot *, a3)))
				: a1 == 7 ? tuplestore_gettupleslot(S1_P(Tuplestorestate *, a2), true, false, S1_P(TupleTableSlot *, a3))
				: a1 == 8 ? S1_V(tuplestore_end(S1_P(Tuplestorestate *, a2)))
				: a1 == 9 ? (BufferIsValid(sh->vmbuf) ? S1_V(ReleaseBuffer(sh->vmbuf), sh->vmbuf = InvalidBuffer) : 0ULL)
				: a1 == 10 ? S1_V(sift_vis_end(&sh->vis))
				: a1 == 11 ? S1_V(sift_hybrid_end(S1_P(SiftHybridRun *, a2)))
				: a1 == 12 ? sift_hybrid_a_accept(S1_P(SiftHybridRun *, a2), a3)
				: a1 == 13 ? (uint64) sift_plan_dir_version(S1_P(SiftPlan *, a2))
				: a1 == 14 ? S1_V(sift_rank_end(S1_P(SiftRanker *, a2)))
				: a1 == 15 ? S1_V(sift_iter_end(S1_P(SiftMatchIter *, a2)))
				: a1 == 16 ? S1_V(sift_state_close(S1_P(SiftIndexState *, a2)))
				: a1 == 17 ? (io->f[0] = sift_plan_docs(S1_P(SiftPlan *, a2)), io->f[1] = sift_plan_est_postings(S1_P(SiftPlan *, a2)), 0ULL)
				: a1 == 18 ? (uint64) sift_par_estimate((int) a2)
				: a1 == 19 ? (uint64) sift_agg_par_dsm_size(&sh->shape)
				: a1 == 20 ? S1_V(sift_mem_commit(&sh->owner.grant, NULL, 0))
				: a1 == 21 ? S1_U(&S1_P(SiftHybridRun *, a2)->stats)
				: a1 == 22 ? (a2 == 0 ? (uint64) sift_f4_datum(io->f[0]) : a2 == 1 ? (io->f[0] = sift_f4_datum_wide((Datum) a3), 0ULL) : a2 == 2 ? (uint64) sift_col_numeric_key((int) a4, (Datum) a3, SIFT_COL_ROUND_NEAREST) : (io->f[0] = DatumGetFloat8((Datum) a3), 0ULL))
				: (uint64) (S1_P(const SiftAggSpec *, a2)->lock_k);
		default:
			if (io->i[0] == 6)
				return (io->out[1] = (uint64) (int64) sift_col_rel(S1_P(Relation, a1))->schema->cols[(int) a2].scale, (uint64) sift_col_rel(S1_P(Relation, a1))->schema->cols[(int) a2].flags | ((uint64) sift_col_def_arrlen_head(&sift_col_rel(S1_P(Relation, a1))->schema->cols[(int) a2]) << 16) | ((uint64) ((Oid) a3 == NUMERICOID && hyb_num_stored(S1_P(Relation, a1), &sift_col_rel(S1_P(Relation, a1))->schema->cols[(int) a2])) << 17));
			if (io->i[0] == 10)
			{
				Size		bl = 0;
				return a3 == 1 ? S1_U(sift_state_open_dir(S1_P(Relation, a1), S1_P(MemoryContext, a2), sift_shared_dir(sift_par_get_bind(&sh->par, &bl)))) : a3 == 2 ? S1_U(sift_state_open_shared(S1_P(Relation, a1), S1_P(MemoryContext, a2), S1_P(const void *, a4))) : S1_U(sift_state_open(S1_P(Relation, a1), S1_P(MemoryContext, a2)));
			}
			if (io->i[0] == 11)
			{
				SiftRanker *rk = sift_rank_begin(S1_P(SiftPlan *, a1), (int64) a2, a3 == 0 ? hyb_verify_a_cb : a3 == 1 ? hyb_verify_b_cb : a3 == 2 ? hyb_verify_pt_cb : hyb_verify_rest_cb, sh);
				return (a4 ? S1_V(sift_rank_ties(rk)) : 0ULL, S1_U(rk));
			}
			if (io->i[0] == 12)
			{
				SiftMatchIter *it = sift_iter_begin(S1_P(SiftPlan *, a1));
				if (a2)
					sift_iter_ranges(it, a2 == 1 ? sift_par_next_range : hyb_par_next_sb_range, a2 == 1 ? (void *) &sh->par : (void *) sh);
				return S1_U(it);
			}
			if (io->i[0] == 13)
			{
				SiftHybridRun *r = sift_hybrid_begin(S1_P(MemoryContext, a1), (SiftHybridDir) a2, &sh->store, (Size) a3, a4 ? hyb_vetted_later : hyb_heap_check_cb, sh);
				if (a5 & 1)
					sift_hybrid_set_batch_check(r, hyb_vis_batch_cb);
				if (a5 >> 1)
					sift_hybrid_set_limit(r, (int64) (a5 >> 1));
				return S1_U(r);
			}
			if (io->i[0] == 17)
			{
				ItemPointerData t = sift_hybrid_tid_of(a1);
				return sift_vis_fetch(&sh->vis, &t, sh->heapslot) ? (io->out[1] = sift_f2_tid(&t), 1ULL) : 0ULL;
			}
			if (io->i[0] == 19)
			{
				ItemPointerData t;
				float4		sc = 0;
				return sift_rank_next(S1_P(SiftRanker *, a1), &t, &sc) ? (io->out[1] = sift_f2_tid(&t), io->f[0] = (double) sc, 1ULL) : 0ULL;
			}
			if (io->i[0] == 22)
			{
				const SiftStoreOps *ops = S1_P(const SiftStoreOps *, a1);
				int			nc = 0;
				if (a2 == 0)
				{
					SiftAggFold *f = ops->hybrid->fold_begin(S1_P(const SiftAggSpec *, a3), S1_P(SiftAggGroup *, a4), S1_P(Relation, a5), S1_P(Relation, (uintptr_t) io->i[2]), sh->css.ss.ps.state->es_snapshot, &sh->fstats, hyb_agg_recheck, sh);
					return (io->out[1] = S1_U(ops->hybrid->fold_cols(f, &nc)), io->out[2] = (uint64) (uint32) nc, S1_U(f));
				}
				return a2 == 1 ? S1_V(ops->hybrid->fold_end(S1_P(SiftAggFold *, a3))) : a2 == 2 ? S1_V(ops->hybrid->fold_batch_scored(S1_P(SiftAggFold *, a3), S1_P(const SiftHybridBatch *, a4)->tid, S1_P(const uint64 *, a5), S1_P(const uint64 *, (uintptr_t) io->i[2]), S1_P(const SiftHybridBatch *, a4)->cols, S1_P(const SiftHybridBatch *, a4)->score, S1_P(const SiftHybridBatch *, a4)->n, S1_P(const SiftHybridBatch *, a4)->vm_trusted, S1_P(const SiftHybridBatch *, a4)->vm_arg)) : S1_V(ops->hybrid->fold_batch_scored(S1_P(SiftAggFold *, a3), S1_P(const uint64 *, a4), S1_P(const uint64 *, a5), NULL, S1_P(const void *, (uintptr_t) io->i[2]), S1_P(const float4 *, (uintptr_t) io->i[3]), (int) io->f[0], NULL, NULL));
			}
			if (io->i[0] == 23 || io->i[0] == 24 || io->i[0] == 26)
			{
				if (io->i[0] == 23)
				{
					const SiftAggSpec *sp = S1_P(const SiftAggSpec *, a2);
					SiftAggParStrategy s = sp->par_strategy != SAGG_P_SERIAL ? (SiftAggParStrategy) sp->par_strategy : SAGG_P_TWO_STAGE;
					sift_mem_commit(&sh->owner.grant, S1_P(MemoryContext, a3), sift_mem_raw_bytes(SIFT_BUDGET_HASH_MEM));
					return (io->out[1] = (uint64) (uint32) sp->naggs | ((uint64) sift_agg_par_radix_parts(s, S1_P(ParallelContext *, a1)->nworkers) << 32), io->out[2] = get_hash_memory_limit(), io->out[3] = s, io->f[0] = (double) sp->groups_est, io->f[1] = (double) sizeof(SiftAggRecHdr), io->f[2] = (double) sizeof(AggAcc), io->f[3] = (double) SIFT_RADIX_CHUNK_SIZE, (uint64) sift_vis_nblocks(S1_P(Relation, a4)) | ((uint64) (uint32) S1_P(ParallelContext *, a1)->nworkers << 32));
				}
				if (io->i[0] == 24)
					return (sift_agg_par_shape_fill(&sh->shape, S1_P(const SiftAggSpec *, a2), (SiftAggParStrategy) a3, S1_P(ParallelContext *, a1)->nworkers, 1, 0, 0, 0, io->f[0], 0), sh->shape.prefix_bytes = SIFT_PAR_SHM_ALIGN + TYPEALIGN(SIFT_PAR_SHM_ALIGN, (Size) io->i[2]), sh->shape.leader_bytes = a4 ? GetMemoryChunkSpace(S1_P(void *, a4)) : 0, sh->shape.shared_bytes = MAXALIGN((Size) a5), (uint64) sift_agg_par_admit(&sh->shape, 0));
				{
					char	   *hdr = (char *) TYPEALIGN(SIFT_PAR_SHM_ALIGN, S1_P(void *, a2));
					Size		off = TYPEALIGN(SIFT_PAR_SHM_ALIGN, (Size) io->i[2]);
					uint32		g[1] = {(uint32) a3};
					if (!a4)
						memset(hdr, 0, (Size) io->i[2]);
					else
						sift_mem_commit(&sh->owner.grant, S1_P(MemoryContext, a4), sh->shape.mem_budget);
					sh->owner.launch = S1_P(ParallelContext *, a1);
					io->out[1] = a4 ? S1_U(sift_agg_par_dsm_block(hdr + off)) : S1_U(sift_agg_par_dsm_init(hdr + off, S1_P(ParallelContext *, a1)->seg, &sh->shape, g));
					if (a4)
						sift_agg_par_dsm_reinit(S1_P(SiftAggParDsmHdr *, io->out[1]), g);
					return (io->out[2] = off, S1_U(hdr));
				}
			}
			if (io->i[0] == 14)
				return (io->out[1] = (uint64) S1_P(SiftHybridRun *, a1)->stats.empty | ((uint64) S1_P(SiftHybridRun *, a1)->stats.point << 1), S1_U(sift_hybrid_a_bridge(S1_P(SiftHybridRun *, a1), false, false)));
			if (io->i[0] == 15)
				return a2 == 0 ? sift_hybrid_b_chunk(S1_P(SiftHybridRun *, a1), a3 ? hyb_next_hit_cb : hyb_next_cand_cb, sh, a4 != 0) : a2 == 1 ? sift_hybrid_b_chunk_pages(S1_P(SiftHybridRun *, a1), hyb_match_pages_cb, &sh->matches) : a2 == 2 ? (sift_hybrid_b_emit(S1_P(SiftHybridRun *, a1), hyb_row_sink, sh), a3 ? S1_V(sift_rank_feedback(S1_P(SiftRanker *, a3), S1_P(SiftHybridRun *, a1)->stats.bridge_tids, S1_P(SiftHybridRun *, a1)->stats.rows_emitted, (int64) a4)) : 0ULL) : a2 == 3 ? S1_V(sift_hybrid_agg_b(S1_P(SiftHybridRun *, a1), a3 == 0 ? hyb_next_hit_cb : a3 == 1 ? hyb_next_cand_cb : hyb_par_iter_hit, sh, a4 != 0, hyb_fold_sink, sh)) : S1_V(sift_hybrid_agg_b_pages(S1_P(SiftHybridRun *, a1), hyb_iter_page, sh, hyb_fold_sink, sh));
			if (io->i[0] == 16)
				return a3 == 1 ? (io->f[0] = (double) S1_P(const SiftStoreOps *, a1)->hybrid->survey(S1_P(const SiftHybridScan *, a2)), 0ULL) : a3 == 0 ? S1_V(S1_P(const SiftStoreOps *, a1)->hybrid->scan(S1_P(const SiftHybridScan *, a2), S1_P(SiftHybridSink, a4), S1_P(void *, a5))) : a3 == 2 ? S1_P(const SiftStoreOps *, a1)->hybrid->table_has_preds(S1_P(const struct SiftStoreQuals *, a2)) : S1_V(sh->store.scan_quals(sh->store.arg, a4 ? hyb_or_sink_agg : hyb_or_sink_scan, sh));
			if (io->i[0] == 28 && a1 <= 6)
			{
				if (a1 == 0)
				{
					int			ng = intVal(S1_P(Node *, a3));
					io->out[1] = S1_U(CreateTemplateTupleDesc(ng));
					a4 = S1_U(sift_agg_spec_unpack(S1_P(List *, a2), sh->css.ss.ps.state->es_param_list_info));
					io->out[2] = (uint64) sift_agg_spec_reads_score(S1_P(const SiftAggSpec *, a4)) | ((uint64) (uint32) ng << 32);
					io->out[3] = (uint64) (uint32) S1_P(const SiftAggSpec *, a4)->par_workers | ((uint64) (uint32) S1_P(const SiftAggSpec *, a4)->par_strategy << 32);
					return a4;
				}
				if (a1 == 1)
				{
					Size		len = 0;
					void	   *p = sift_index_dir_export(S1_P(Relation, a2), &len);
					return (io->out[1] = len, S1_U(p));
				}
				if (a1 == 2)
				{
					char	   *hdr = (char *) TYPEALIGN(SIFT_PAR_SHM_ALIGN, S1_P(void *, a2));
					SiftAggParDsmHdr *ah;
					if (a3 == 0)
						return S1_U(hdr);
					ah = sift_agg_par_dsm_block(hdr + a3);
					SIFT_INVARIANT(ah->magic == SIFT_AGG_PAR_DSM_MAGIC, "sift: leader initialized aggregate parallel shared block");
					return (sift_par_worker_attach_custom(sift_agg_par_coord(ah), dsm_find_mapping(ah->seg_handle)), io->out[1] = S1_U(ah), S1_U(hdr));
				}
				if (a1 == 3)
					return (a2 ? S1_V(sift_agg_par_run_end(S1_P(SiftAggParRun *, a2)), sift_agg_par_engine_end(&sh->eng)) : 0ULL, io->out[1] = IsParallelWorker(), (uint64) (a3 && pg_atomic_read_u32(&S1_P(SiftAggParDsmHdr *, a3)->escalated) != 0));
				if (a1 == 4)
					return (io->out[1] = sh->fstats.heap_vet_rows, a3 = sh->fstats.rows, a2 ? S1_V(sh->fstats = (SiftAggScanStats) {0}) : 0ULL, a3);
				return a1 == 5 ? (io->out[1] = S1_U(MakeSingleTupleTableSlot(sh->css.ss.ss_ScanTupleSlot->tts_tupleDescriptor, &TTSOpsMinimalTuple)), S1_U(tuplestore_begin_heap(false, false, Max(64, work_mem / 2)))) : (io->out[1] = a3 ? (uint64) (uint32) S1_P(ParallelContext *, a3)->nworkers : 0, (uint64) sift_vis_nblocks(S1_P(Relation, a2)));
			}
			return a1 == 7 ? S1_V(sh->store = (SiftHybridStore) {.host = (SiftHybridHost) a2, .hot_chains = !a3, .exact_quals = a4 != 0, .arg = sh, .scan_quals = hyb_store_scan_quals, .scan_bridge = hyb_store_scan_bridge})
				: a1 == 8 ? S1_U(sift_state_query(S1_P(SiftIndexState *, a2), S1_P(const char *, a3), (uint32) a4))
				: a1 == 9 ? (a5 ? S1_U(sift_plan_bind_bridge(S1_P(SiftIndexState *, a2), S1_P(SiftQuery **, a3), (int) a4, (int) io->i[2], S1_P(const SiftTidBridge *, a5))) : S1_U(sift_plan_bind(S1_P(SiftIndexState *, a2), S1_P(SiftQuery **, a3), (int) a4, (int) io->i[2])))
				: a1 == 10 ? S1_V(sift_vis_begin(&sh->vis, S1_P(Relation, a2), sh->css.ss.ps.state->es_snapshot, S1_P(Relation, a3), (uint32) a4))
				: a1 == 11 ? S1_U(sift_agg_group_new(S1_P(const SiftAggSpec *, a2), S1_P(MemoryContext, a3), S1_P(TupleDesc, a4)))
				: a1 == 12 ? S1_V(sift_agg_group_finish(S1_P(SiftAggGroup *, a2)))
				: a1 == 13 ? S1_V(sift_agg_group_free(S1_P(SiftAggGroup *, a2)))
				: a1 == 14 ? sift_agg_group_next(S1_P(SiftAggGroup *, a2), S1_P(TupleTableSlot *, a3)->tts_values, S1_P(TupleTableSlot *, a3)->tts_isnull)
				: a1 == 15 ? S1_V(TupleDescCopyEntry(S1_P(TupleDesc, a2), (AttrNumber) a3, sh->css.ss.ss_ScanTupleSlot->tts_tupleDescriptor, (AttrNumber) a3))
				: a1 == 16 ? S1_V(sift_tupdesc_finalize(S1_P(TupleDesc, a2)))
				: a1 == 17 ? S1_V(sh->out_tid = sift_hybrid_tid_of(a2))
				: a1 == 18 ? S1_V(sift_cscan_rescan(&sh->css))
				: a1 == 19 ? S1_U(RelationGetRelationName(S1_P(Relation, a2)))
				: a1 == 20 ? (uint64) TupleDescAttr(sh->heapslot->tts_tupleDescriptor, (int) a2 - 1)->atttypid
				: a1 == 21 ? ((uint64) S1_P(ExplainState *, a2)->analyze | ((uint64) S1_P(ExplainState *, a2)->verbose << 1))
				: a1 == 22 ? S1_U(S1_P(const SiftStoreOps *, a2)->zone->compile_quals(S1_P(Relation, a3), S1_P(List *, a4), NIL, sh->css.ss.ps.state->es_query_cxt))
				: a1 == 23 ? S1_V(PredicateLockRelation(S1_P(Relation, a2), sh->css.ss.ps.state->es_snapshot))
				: a1 == 24 ? S1_V(ExecIndexEvalRuntimeKeys(S1_P(ExprContext *, a2), S1_P(IndexRuntimeKeyInfo *, a3), (int) a4))
				: a1 == 25 ? S1_V(S1_P(ScanKeyData *, a2)[a3] = S1_P(const ScanKeyData *, a4)[a5])
				: a1 == 26 ? !sift_ctype_is_c((Oid) a2)
				: a1 == 27 ? S1_U(S1_P(Relation, a2)->rd_index->indkey.values)
				: a1 == 28 ? S1_U(sift_col_rel(S1_P(Relation, a2))->first)
				: a1 == 29 ? (uint64) S1_P(Relation, a2)->rd_index->indnatts
				: (a2 == 0 ? S1_V(ExplainPropertyText(S1_P(const char *, a3), S1_P(const char *, a4), S1_P(ExplainState *, a0)))
				   : a2 == 1 ? S1_V(ExplainPropertyInteger(S1_P(const char *, a3), S1_P(const char *, a5), (int64) a4, S1_P(ExplainState *, a0)))
				   : a2 == 2 ? S1_V(ExplainPropertyBool(S1_P(const char *, a3), a4 != 0, S1_P(ExplainState *, a0)))
				   : S1_U(deparse_expression((Node *) make_ands_explicit(S1_P(List *, a4)), set_deparse_context_plan(S1_P(ExplainState *, a0)->deparse_cxt, S1_P(Plan *, a3), S1_P(List *, a5)), false, false)));
	}
}

void sift_s1_hyb_exec_leaf(uint32 op pg_attribute_unused(), S1Io *io) { io->out[0] = hyb_exec_inner(io); }

PlannedStmt *
sift_hybrid_plan_base(SIFT_PLANNER_PARAMS)
{
	SIFT_PLAN_COUNT(plan_passes);
	return prev_planner_hook ? prev_planner_hook(SIFT_PLANNER_ARGS(parse)) : standard_planner(SIFT_PLANNER_ARGS(parse));
}

static PlannedStmt *
semi_planner(SIFT_PLANNER_PARAMS)
{
	S1Io		io = {.a = {S1_U(parse), S1_U(boundParams)}};
	Query	   *alt;
	PlannedStmt *std, *hyb;
	bool		outer;
	SIFT_RS_CALL(NULL, sift_rs_s1_dispatch(214, &io, &_sift_eb));
	alt = S1_P(Query *, io.out[0]);
	std = io.out[1] ? NULL : sift_hybrid_plan_base(SIFT_PLANNER_ARGS(parse));
	if (!alt)
		return std;
	outer = semi_planning;
	semi_planning = true;
	PG_TRY();
	{
		hyb = sift_hybrid_plan_base(SIFT_PLANNER_ARGS(alt));
	}
	PG_FINALLY();
	{
		semi_planning = outer;
	}
	PG_END_TRY();
	return s1_call(215, S1_U(hyb->planTree), S1_U(std ? std->planTree : NULL), 0, 0, 0, 0) ? hyb : (std ? std : sift_hybrid_plan_base(SIFT_PLANNER_ARGS(parse)));
}

static void
sift_hybrid_pathlist(PlannerInfo *r, RelOptInfo *rel, Index rti, RangeTblEntry *rte)
{
	HybPlanScratch sc = {0};
	if (prev_pathlist_hook)
		prev_pathlist_hook(r, rel, rti, rte);
	(void) s1_call(210, S1_U(r), S1_U(rel), S1_U(rte), S1_U(&sc), 0, 0);
}

static void
sift_hybrid_upper_paths(PlannerInfo *r, UpperRelationKind s, RelOptInfo *in, RelOptInfo *out, void *ex)
{
	if (prev_upper_hook)
		prev_upper_hook(r, s, in, out, ex);
	if (s == UPPERREL_GROUP_AGG && in->reloptkind == RELOPT_BASEREL)
	{
		HybPlanScratch sc = {0};
		(void) s1_call(211, S1_U(r), S1_U(in), S1_U(out), S1_U(ex), S1_U(&sc), 0);
	}
}

static bool hyb_recheck_slot(ScanState *ss pg_attribute_unused(), TupleTableSlot *s pg_attribute_unused()) { return true; }
static TupleTableSlot *hyb_scan_next(ScanState *ss) { return S1_P(TupleTableSlot *, s1_call(251, S1_U(ss), S1_U(ss->ss_ScanTupleSlot), 0, 0, 0, 0)); }
static TupleTableSlot *hyb_scan_exec(CustomScanState *n) { return ExecScan(&n->ss, hyb_scan_next, hyb_recheck_slot); }
static void hyb_scan_begin(CustomScanState *n, EState *e, int f pg_attribute_unused()) { (void) s1_call(250, S1_U(n), S1_U(e), 0, 0, 0, 0); }
static void hyb_scan_rescan(CustomScanState *n) { (void) s1_call(252, S1_U(n), 0, 0, 0, 0, 0); }
static void hyb_scan_end(CustomScanState *n) { (void) s1_call(253, S1_U(n), 0, 0, 0, 0, 0); }
static void hyb_scan_explain(CustomScanState *n, List *a, ExplainState *e) { (void) s1_call(254, S1_U(n), S1_U(a), S1_U(e), 0, 0, 0); }
static Size hyb_scan_est_dsm(CustomScanState *n, ParallelContext *p) { return (Size) s1_call_i(255, S1_U(n), S1_U(p), 0, 0, 0, 0); }
static void hyb_scan_init_dsm(CustomScanState *n, ParallelContext *p, void *c) { (void) s1_call_i(255, S1_U(n), S1_U(p), S1_U(c), 0, 1, 0); }
static void hyb_scan_reinit_dsm(CustomScanState *n, ParallelContext *p, void *c) { (void) s1_call_i(255, S1_U(n), S1_U(p), S1_U(c), 0, 2, 0); }
static void hyb_scan_worker(CustomScanState *n, shm_toc *t pg_attribute_unused(), void *c) { (void) s1_call_i(255, S1_U(n), 0, S1_U(c), 0, 3, 0); }
static TupleTableSlot *hyb_agg_next(ScanState *ss) { return S1_P(TupleTableSlot *, s1_call(261, S1_U(ss), S1_U(ss->ss_ScanTupleSlot), 0, 0, 0, 0)); }
static TupleTableSlot *
hyb_agg_exec(CustomScanState *n)
{
	MemoryContext old = CurrentMemoryContext;
	TupleTableSlot *s = ExecScan(&n->ss, hyb_agg_next, hyb_recheck_slot);
	MemoryContextSwitchTo(old);
	return s;
}
static void hyb_agg_begin(CustomScanState *n, EState *e, int f pg_attribute_unused()) { (void) s1_call(260, S1_U(n), S1_U(e), 0, 0, 0, 0); }
static void hyb_agg_rescan(CustomScanState *n) { (void) s1_call(262, S1_U(n), 0, 0, 0, 0, 0); }
static void hyb_agg_end(CustomScanState *n) { (void) s1_call(263, S1_U(n), 0, 0, 0, 0, 0); }
static void hyb_agg_explain(CustomScanState *n, List *a, ExplainState *e) { (void) s1_call(264, S1_U(n), S1_U(a), S1_U(e), 0, 0, 0); }
static Size hyb_agg_est_dsm(CustomScanState *n, ParallelContext *p) { return (Size) s1_call_i(265, S1_U(n), S1_U(p), 0, 0, 0, 0); }
static void hyb_agg_init_dsm(CustomScanState *n, ParallelContext *p, void *c) { (void) s1_call_i(265, S1_U(n), S1_U(p), S1_U(c), 0, 1, 0); }
static void hyb_agg_reinit_dsm(CustomScanState *n, ParallelContext *p, void *c) { (void) s1_call_i(265, S1_U(n), S1_U(p), S1_U(c), 0, 2, 0); }
static void hyb_agg_worker(CustomScanState *n, shm_toc *t pg_attribute_unused(), void *c) { (void) s1_call_i(265, S1_U(n), 0, S1_U(c), 0, 3, 0); }
static void hyb_agg_shutdown(CustomScanState *n) { (void) s1_call_i(265, S1_U(n), 0, 0, 0, 4, 0); }

static const CustomExecMethods hybrid_exec_methods = {.CustomName = "Sift Hybrid Scan", .BeginCustomScan = hyb_scan_begin, .ExecCustomScan = hyb_scan_exec, .EndCustomScan = hyb_scan_end, .ReScanCustomScan = hyb_scan_rescan, .ExplainCustomScan = hyb_scan_explain, .EstimateDSMCustomScan = hyb_scan_est_dsm, .InitializeDSMCustomScan = hyb_scan_init_dsm, .ReInitializeDSMCustomScan = hyb_scan_reinit_dsm, .InitializeWorkerCustomScan = hyb_scan_worker};
static const CustomExecMethods agg_exec_methods = {.CustomName = "Sift Hybrid Aggregate", .BeginCustomScan = hyb_agg_begin, .ExecCustomScan = hyb_agg_exec, .EndCustomScan = hyb_agg_end, .ReScanCustomScan = hyb_agg_rescan, .ExplainCustomScan = hyb_agg_explain, .EstimateDSMCustomScan = hyb_agg_est_dsm, .InitializeDSMCustomScan = hyb_agg_init_dsm, .ReInitializeDSMCustomScan = hyb_agg_reinit_dsm, .InitializeWorkerCustomScan = hyb_agg_worker, .ShutdownCustomScan = hyb_agg_shutdown};
SIFT_CSCAN_CREATE_STATE(hybrid_create_state, HybShell, hybrid_exec_methods, NULL)
SIFT_CSCAN_CREATE_STATE(agg_create_state, HybShell, agg_exec_methods, NULL)
const CustomScanMethods sift_hybrid_plan_methods = {"Sift Hybrid Scan", hybrid_create_state};
const CustomScanMethods sift_hybrid_agg_plan_methods = {"Sift Hybrid Aggregate", agg_create_state};

void
sift_hybrid_init(void)
{
	RegisterCustomScanMethods(&sift_hybrid_plan_methods);
	RegisterCustomScanMethods(&sift_hybrid_agg_plan_methods);
	prev_planner_hook = planner_hook;
	planner_hook = semi_planner;
	prev_pathlist_hook = set_rel_pathlist_hook;
	set_rel_pathlist_hook = sift_hybrid_pathlist;
	prev_upper_hook = create_upper_paths_hook;
	create_upper_paths_hook = sift_hybrid_upper_paths;
}
