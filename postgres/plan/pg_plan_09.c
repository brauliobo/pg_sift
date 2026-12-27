#include "postgres.h"
#include "postgres/pg_exec_group.h"
#include "postgres/ffi.h"
#include "access/amapi.h"
#include "access/detoast.h"
#include "access/genam.h"
#include "access/heapam.h"
#include "access/table.h"
#include "access/xact.h"
#include "access/xlog_internal.h"
#include "catalog/index.h"
#include "catalog/namespace.h"
#include "catalog/pg_constraint.h"
#include "catalog/pg_inherits.h"
#include "commands/defrem.h"
#include "commands/event_trigger.h"
#include "commands/tablecmds.h"
#include "commands/trigger.h"
#include "executor/spi.h"
#include "funcapi.h"
#include "pgstat.h"
#include "replication/decode.h"
#include "replication/slot.h"
#include "replication/snapbuild.h"
#include "storage/dsm.h"
#include "storage/lmgr.h"
#include "storage/shm_toc.h"
#include "tcop/pquery.h"
#include "tcop/utility.h"
#include "utils/builtins.h"
#include "utils/fmgroids.h"
#include "utils/fmgrprotos.h"
#include "utils/guc.h"
#include "utils/inval.h"
#include "utils/lsyscache.h"
#include "utils/portal.h"
#include "utils/regproc.h"
#include "utils/syscache.h"
#include "col/ffi.h"
#include "col/pg.h"
#include "core/runtime.h"
#include "core/sift.h"
#include "core/scan_types.h"
#include "core/ffi.h"
#include "table/f1/ffi.h"
#include "nodes/pg_list.h"

extern const struct {
	double (*sift_agg_off_key_sel)(PlannerInfo *root, RelOptInfo *rel, AttrNumber lead, double cap);
	int (*sift_agg_spec_ncols_read)(const SiftAggSpec *spec);
	double (*sift_agg_key_top_excess)(PlannerInfo *root, RelOptInfo *rel, AttrNumber att, double keys, double share);
	AttrNumber (*sift_agg_lead_heap_att)(const IndexOptInfo *ix);
	double (*sift_agg_index_prune)(PlannerInfo *root, RelOptInfo *rel, const IndexOptInfo *ix, List *clauses);
	Cost (*sift_agg_in_lists_cost)(const IndexOptInfo *ix, const List *clauses);
	Cost (*sift_agg_rel_read_cost)(const RelOptInfo *rel);
	Cost (*sift_agg_probe_run_cost)(const Path *inner);
	Cost (*sift_agg_read_cost)(const PlannerInfo *root, const Path *child, const RelOptInfo *fact);
} sift_fn_tbl_4_part2;
#define sift_agg_off_key_sel (sift_fn_tbl_4_part2.sift_agg_off_key_sel)
#define sift_agg_spec_ncols_read (sift_fn_tbl_4_part2.sift_agg_spec_ncols_read)
#define sift_agg_key_top_excess (sift_fn_tbl_4_part2.sift_agg_key_top_excess)
#define sift_agg_lead_heap_att (sift_fn_tbl_4_part2.sift_agg_lead_heap_att)
#define sift_agg_index_prune (sift_fn_tbl_4_part2.sift_agg_index_prune)
#define sift_agg_in_lists_cost (sift_fn_tbl_4_part2.sift_agg_in_lists_cost)
#define sift_agg_rel_read_cost (sift_fn_tbl_4_part2.sift_agg_rel_read_cost)
#define sift_agg_probe_run_cost (sift_fn_tbl_4_part2.sift_agg_probe_run_cost)
#define sift_agg_read_cost (sift_fn_tbl_4_part2.sift_agg_read_cost)

static inline int sift_agg_join_nmain(const SiftAggJoinShape *sh) { return (sh->semi || sh->test_dims != NIL) ? sh->nmain : sh->nd; }

static inline int
sift_agg_join_closing_dim(const SiftAggJoinShape *sh)
{
	const int	nmain = sift_agg_join_nmain(sh);

	for (int i = nmain - 1; i >= 0; i--)
		if (sh->dim[i].closing && sift_star_preserves_dim(sh->dim[i].mode))
			return i;
	return -1;
}
static uint64 ile_create_index_paths(PlannerInfo *root, RelOptInfo *rel, bool pg17_all_dis) {
#if PG_VERSION_NUM < 180000
	if (pg17_all_dis) {
		enable_indexscan = enable_bitmapscan = enable_indexonlyscan = true;
		PG_TRY();
		{
			create_index_paths(root, rel);
		}
		PG_FINALLY();
		{
			enable_indexscan = enable_bitmapscan = enable_indexonlyscan = false;
		}
		PG_END_TRY();
		return 1;
	}
#endif
	return create_index_paths(root, rel), 0;
}
static uint64
ile_dim_sample_entries(Oid relid, Oid idxoid, Datum arr_d, Oid opno, Oid collid, double cutoff, int samples,
					   double lim)
{
	ArrayType *keys = DatumGetArrayTypeP(arr_d);
	Relation heap = table_open(relid, NoLock), index = index_open(idxoid, AccessShareLock);
	IndexScanDesc scan = sift_index_beginscan(heap, index, GetActiveSnapshot(), 1);
	TypeCacheEntry *tp = lookup_type_cache(ARR_ELEMTYPE(keys), 0);
	Datum *vals;
	bool *nulls;
	int nk;
	double entries = 0;
	deconstruct_array(keys, tp->type_id, tp->typlen, tp->typbyval, tp->typalign, &vals, &nulls, &nk);
	for (int i = 0; i < samples && entries <= lim; i++) {
		int idx = ((2 * (int64)i + 1) * nk) / (2 * samples);
		ScanKeyData skey;
		if (nulls[idx])
			continue;
		ScanKeyEntryInitialize(&skey, 0, 1, BTEqualStrategyNumber, tp->type_id, collid, get_opcode(opno),
							   vals[idx]),
			index_rescan(scan, &skey, 1, NULL, 0);
		while (entries <= lim && index_getnext_tid(scan, ForwardScanDirection) != NULL)
			entries++;
	}
	return index_endscan(scan), index_close(index, AccessShareLock), table_close(heap, NoLock), pfree(nulls),
		   pfree(vals), F64U(entries > lim ? cutoff : entries * nk / samples);
}
SiftStatus sift_ile_path_cost(Path *arg0, uint64 *out) {
#if PG_VERSION_NUM < 180000
	{
		out[0] = (p5(out, F64U(arg0->startup_cost), F64U(arg0->total_cost),
					 F64U(sift_strip_disable_cost(arg0->startup_cost)),
					 F64U(sift_strip_disable_cost(arg0->total_cost)), 1));
		goto done;
	}
#else
	{
		out[0] = (p5(out, F64U(arg0->startup_cost), F64U(arg0->total_cost), F64U(arg0->startup_cost),
					 F64U(arg0->total_cost), 0));
		goto done;
	}
#endif

done:
	(void)0;
	return SIFT_STATUS_OK;
}
SiftStatus sift_ile_set_cost(Path *arg0, uint64 arg1, uint64 arg2, uint64 *out) {
	out[0] = (((arg0->startup_cost = U64F(arg1)), (arg0->total_cost = U64F(arg2)), 0));
	return SIFT_STATUS_OK;
}
SiftStatus sift_ile_cost_params(uint64 *out) {
	out[0] = (p6(
		out, F64U(cpu_operator_cost), F64U(cpu_tuple_cost), F64U(seq_page_cost), F64U(sift_f2_granule_rows()),
		((uint64)enable_indexscan) | ((uint64)enable_bitmapscan << 1) | ((uint64)enable_indexonlyscan << 2) |
			((uint64)parallel_leader_participation << 3) | ((uint64)sift_planning_without_sift_agg << 4) |
			((uint64)(uint32)max_parallel_workers_per_gather << 32),
		(uint64)(int64)work_mem));
	return SIFT_STATUS_OK;
}
SiftStatus sift_ile_index_info(const IndexOptInfo *arg0, uint64 *out) {
	out[0] = (p6(out, arg0->relam, arg0->indexoid, arg0->pages, (uint64)(int64)arg0->indexkeys[0],
				 arg0->opfamily != NULL ? arg0->opfamily[0] : 0,
				 (uint64)arg0->hypothetical | ((uint64)(arg0->indpred != NIL) << 1) |
					 ((uint64)arg0->predOK << 2)));
	return SIFT_STATUS_OK;
}
SiftStatus sift_ile_rel_info(const RelOptInfo *arg0, uint64 *out) {
	out[0] = (p8(out, arg0->relid, arg0->pages, arg0->reltablespace,
				 (uint64)(arg0->reloptkind == RELOPT_BASEREL) | ((uint64)arg0->consider_parallel << 1),
				 F64U(arg0->tuples), F64U(arg0->rows), U(arg0->baserestrictinfo), U(arg0->joininfo)));
	return SIFT_STATUS_OK;
}
SiftStatus sift_ile_rel_paths(const RelOptInfo *arg0, uint64 *out) {
	out[0] = (p3(out, U(arg0->indexlist), arg0->reltarget != NULL ? U(arg0->reltarget->exprs) : 0,
				 U(arg0->reltarget)));
	return SIFT_STATUS_OK;
}
SiftStatus sift_ile_planner(const PlannerInfo *arg0, uint64 *out) {
	out[0] = (p6(out, U(arg0->all_baserels), U(arg0->join_info_list), U(arg0->eq_classes),
				 arg0->glob->parallelModeOK, U(arg0->simple_rel_array), (uint64)arg0->simple_rel_array_size));
	return SIFT_STATUS_OK;
}
SiftStatus sift_ile_rte(PlannerInfo *arg0, uint64 arg1, uint64 *out) {
	out[0] = (U(planner_rt_fetch((Index)arg1, arg0)));
	return SIFT_STATUS_OK;
}
SiftStatus sift_ile_selectivity(PlannerInfo *arg0, List *arg1, uint64 arg2, uint64 *out, SiftErrBuf *err) { SIFT_LEAF_TRY(out[0] = (F64U(clauselist_selectivity(arg0, arg1, (int)arg2, JOIN_INNER, NULL)))); }
SiftStatus sift_ile_dict_cost(IndexOptInfo *arg0, List *arg1, uint64 *out, SiftErrBuf *err) { SIFT_LEAF_TRY(out[0] = (F64U(sift_dict_cost(arg0, arg1)))); }
SiftStatus sift_ile_distinct(PlannerInfo *root, Node *expr, bool require_stats, bool allow_default, uint64 *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		VariableStatData vd;
		bool is_default = false;
		double nd;
		examine_variable(root, expr, 0, &vd);
		nd = (!require_stats || HeapTupleIsValid(vd.statsTuple)) ? get_variable_numdistinct(&vd, &is_default)
																 : 0.0;
		ReleaseVariableStats(vd);
		out[0] = F64U(!allow_default && is_default ? 0.0 : nd);
	); }
SiftStatus sift_ile_match(Node *arg0, IndexOptInfo *arg1, uint64 *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		Expr *q = NULL;
		uint64 rv = 0;
		out[0] = (((rv = sift_match_clause(arg0, arg1, &q)), p2(out, rv, U(q))));
	); }

SiftStatus sift_ile_excess(PlannerInfo *arg0, RelOptInfo *arg1, uint64 arg2, uint64 arg3, uint64 arg4, uint64 *out, SiftErrBuf *err) {
	SIFT_LEAF_TRY(out[0] = (F64U(sift_agg_key_top_excess(arg0, arg1, (AttrNumber)arg2, U64F(arg3), U64F(arg4)))));
}
SiftStatus sift_ile_page_cost(uint64 arg0, uint64 arg1, RelOptInfo *arg2, IndexOptInfo *arg3, List *arg4, uint64 *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		Cost a = 0;
		out[0] = ((arg0 == 5 ? (get_tablespace_page_costs((Oid)arg1, &a, NULL), F64U(a))
							 : F64U(arg0 == 0	? clamp_row_est(U64F(arg1))
									: arg0 == 1 ? sift_agg_index_prune(P(PlannerInfo, arg1), arg2, arg3, arg4)
									: arg0 == 2 ? sift_agg_cold_share((BlockNumber)arg1)
									: arg0 == 3 ? sift_agg_fetch_cost(arg1 != 0)
												: sift_agg_rel_read_cost(P(RelOptInfo, arg1)))));
	); }

SiftStatus sift_ile_source_cost(uint64 arg0, PlannerInfo *arg1, RelOptInfo *arg2, const SiftAggRelSource *arg3, uint64 arg4, uint64 *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		Cost a = 0, b = 0;
		out[0] = (((arg0 == 0 ? sift_agg_source_scan_price
							  : sift_agg_source_filter_price)(arg1, arg2, arg3, (AttrNumber)arg4, &a, &b),
				   p2(out, F64U(a), F64U(b))));
	); }

SiftStatus sift_ile_sources(PlannerInfo *arg0, RelOptInfo *arg1, uint64 *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		int n = 0;
		uint64 rv = 0;
		out[0] = (((rv = U(sift_agg_rel_sources_alloc(arg0, arg1, &n))), p2(out, rv, (uint64)n)));
	); }

SiftStatus sift_ile_source(const SiftAggRelSource *arg0, uint64 arg1, uint64 *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		out[0] =
			(p6(out, arg0[(int)arg1].reloid, arg0[(int)arg1].heapoid,
				(uint64)arg0[(int)arg1].is_table | ((uint64)sift_agg_source_usable(&arg0[(int)arg1]) << 1),
				U(arg0[(int)arg1].ix), U(&arg0[(int)arg1].input),
				arg0[(int)arg1].ix != NULL ? (uint64)(int64)sift_agg_lead_heap_att(arg0[(int)arg1].ix) : 0));
	); }

SiftStatus sift_ile_path(uint64 arg0, RelOptInfo *arg1, uint64 arg2, uint64 arg3, uint64 arg4, List *arg5, uint64 arg6, uint64 *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		out[0] =
			(((arg0 == 0 ? sift_agg_add_path(arg1, &sift_agg_sip_path_methods, U64F(arg2), U64F(arg3),
											 U64F(arg4), NIL, arg5, NIL)
						 : add_partial_path(arg1, sift_agg_make_parallel_path(
													  arg1, &sift_agg_sip_path_methods, U64F(arg2),
													  U64F(arg3), U64F(arg4), (int)arg6, NIL, arg5, NIL))),
			  0));
	); }

SiftStatus sift_ile_worker_count(RelOptInfo *arg0, uint64 arg1, uint64 *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		out[0] = ((uint64)compute_parallel_worker(arg0, (double)Max((BlockNumber)arg1, (BlockNumber)1), -1,
												  max_parallel_workers_per_gather));
	); }

SiftStatus sift_ile_custom_scan(RelOptInfo *arg0, CustomPath *arg1, List *arg2, List *arg3, const CustomScanMethods *arg4, uint64 arg5, uint64 arg6, uint64 *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		CustomPath *best = arg1;
		CustomScan *cs =
			ile_nd(sizeof(*cs), &(CustomScan){.scan.plan.type = T_CustomScan,
											  .scan.plan.targetlist = arg2,
											  .scan.plan.qual = extract_actual_clauses(arg3, false),
											  .scan.plan.parallel_aware = best->path.parallel_aware,
											  .scan.plan.parallel_safe = best->path.parallel_safe,
											  .scan.scanrelid = arg0->relid,
											  .flags = best->flags,
											  .custom_private = best->custom_private,
											  .methods = arg4});
		if (list_length(best->custom_private) > Max((int)arg5, (int)arg6))
			sift_agg_collect_params((Node *)list_nth(best->custom_private, (int)arg5), &cs->custom_exprs),
				sift_agg_collect_params((Node *)list_nth(best->custom_private, (int)arg6), &cs->custom_exprs);
		out[0] = (U(cs));
	); }

SiftStatus sift_ile_may_raise(PlannerInfo *arg1, uint64 arg2, RangeTblEntry *arg3, uint64 *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		PlannerInfo *kr = arg1, kc = *kr;
		Query qc = *kr->parse;
		RangeTblEntry *fc = copyObject(arg3);
		qc.rtable = list_copy(kr->parse->rtable), fc->functions = NIL,
		lfirst(list_nth_cell(qc.rtable, (int)arg2 - 1)) = fc, kc.parse = &qc;
		out[0] = (agg_planned_query_may_raise(&kc));
	); }

SiftStatus
sift_ile_callback(uint64 arg0, uint64 arg1, uint64 *out, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		MemoryContextCallback *cb = MemoryContextAllocZero(P(PlannerInfo, arg0)->planner_cxt, sizeof(*cb));
		out[0] = ((*cb = (MemoryContextCallback){.func = (MemoryContextCallbackFunction)(uintptr_t)arg1,
												 .arg = P(void, arg0)}),
				  MemoryContextRegisterResetCallback(P(PlannerInfo, arg0)->planner_cxt, cb), 0);
	); }

SiftStatus sift_ile_private(PlannerInfo *arg0, CustomPath *arg1, uint64 *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		out[0] = (((arg1->custom_private != NIL && list_length(linitial(arg1->custom_private)) > 2
						? (arg0->glob->relationOids =
							   lappend_oid(lappend_oid(arg0->glob->relationOids,
													   (Oid)list_nth_int(linitial(arg1->custom_private), 0)),
										   (Oid)list_nth_int(linitial(arg1->custom_private), 2)))
						: NIL),
				   U(&sift_agg_sip_plan_methods)));
	); }

SiftStatus sift_ile_eligible(uint64 arg0, uint64 arg1, uint64 arg2, uint64 *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		out[0] = ((arg0 == 0   ? sift_agg_base_rel_ok(P(PlannerInfo, arg1), P(RelOptInfo, arg2))
				   : arg0 == 1 ? agg_rinfos_may_raise(P(const List, arg1))
							   : agg_rte_has_rls(P(PlannerInfo, arg1), P(const RangeTblEntry, arg2))));
	); }

SiftStatus sift_ile_checked(uint64 arg0, uint64 arg1, const RelOptInfo *arg2, uint64 arg3, const char *arg4, uint64 *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		out[0] = ((
			arg0 == 3
				? (IsA(P(const Path, arg1), NestPath)
					   ? p4(out, (uint64)((const NestPath *)P(const Path, arg1))->jpath.jointype,
							U(((const NestPath *)P(const Path, arg1))->jpath.joinrestrictinfo),
							U(((const NestPath *)P(const Path, arg1))->jpath.innerjoinpath),
							U(((const NestPath *)P(const Path, arg1))->jpath.outerjoinpath))
					   : p2(out,
							IsA(P(const Path, arg1), MemoizePath)
								? U(((const MemoizePath *)P(const Path, arg1))->subpath)
								: 0,
							P(const Path, arg1)->parent != NULL ? U(P(const Path, arg1)->parent->relids) : 0))
			: arg0 == 0 ? U(sift_agg_join_whole_input(P(Path, arg1)))
			: arg0 == 1 ? U(sift_agg_guarded_qual(P(PlannerInfo, arg1), arg2, P(const RestrictInfo, arg3)))
			: arg0 == 2
				? U(fetch_upper_rel(P(PlannerInfo, arg1), UPPERREL_FINAL, NULL) != NULL
						? fetch_upper_rel(P(PlannerInfo, arg1), UPPERREL_FINAL, NULL)->cheapest_total_path
						: NULL)
				: sift_agg_jsonb_expr_typeof_checked(P(PlannerInfo, arg1), arg2, 1, P(const Expr, arg3),
													 arg4)));
	); }

SiftStatus sift_ile_scan_cost(uint64 arg0, uint64 arg1, uint64 arg2, uint64 arg3, uint64 arg4, uint64 arg5, uint64 arg6, uint64 *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		{
			if (arg0 >= 1 && arg0 <= 3) {
				Cost a = 0, b = 0;
				QualCost qc;
				PathTarget empty = {.exprs = NIL};
				RelOptInfo filt = arg0 == 2 ? *P(RelOptInfo, arg2) : (RelOptInfo){0};
				if (arg0 == 3) {
					out[0] = (cost_qual_eval_node(&qc, P(Node, arg1), P(PlannerInfo, arg2)),
							  p2(out, F64U(qc.startup), F64U(qc.per_tuple)));
					goto done;
				}
				{
					out[0] = ((arg0 == 1 ? sift_agg_scan_cost(P(const SiftAggCostIn, arg1), &a, &b)
										 : ((filt.reltarget = &empty),
											sift_agg_scan_price(
												P(PlannerInfo, arg1), arg6 != 0 ? &filt : P(RelOptInfo, arg2),
												P(IndexOptInfo, arg3), (AttrNumber)arg4, NIL, &a, &b))),
							  p2(out, F64U(a), F64U(b)));
					goto done;
				}
			}
			{
				out[0] =
					(arg0 == 4 ? (sift_store_order_ops((Oid)arg1, true) != NULL
									  ? (uint64)(int64)sift_store_order_ops((Oid)arg1, true)
											->lead_att((Oid)arg1, true)
									  : 0)
					 : arg0 == 5
						 ? F64U(arg1 == 0	? sift_agg_table_prune(P(PlannerInfo, arg2), (Index)arg3,
																   P(List, arg4), (AttrNumber)arg5)
								: arg1 == 1 ? sift_agg_open_cost(P(PlannerInfo, arg2), P(RelOptInfo, arg3),
																 P(const SiftAggSpec, arg4), (Oid)arg5, true)
								: arg1 == 2 ? sift_agg_range_join_prune(
												  P(PlannerInfo, arg2), P(RelOptInfo, arg3), NULL,
												  P(const SiftAggSpec, arg4), NULL, U64F(arg5))
								: arg1 == 3 ? sift_agg_in_lists_cost(NULL, P(List, arg2))
								: arg1 == 4
									? sift_agg_off_key_sel(P(PlannerInfo, arg2), P(RelOptInfo, arg3),
														   (AttrNumber)arg4, U64F(arg5))
									: sift_agg_dim_cost(P(PlannerInfo, arg2), P(const Path, arg3), NULL))
					 : arg0 == 0  ? sift_agg_index_owned(P(const IndexOptInfo, arg1))
					 : arg0 == 6  ? (uint64)sift_agg_spec_ncols_read(P(const SiftAggSpec, arg1))
					 : arg0 == 7  ? sift_agg_bq_runs_pg(P(const SiftAggInput, arg1), P(const Expr, arg2))
					 : arg0 == 8  ? predicate_implied_by(P(List, arg1), P(List, arg2), false)
					 : arg0 == 9  ? U(find_nonnullable_vars(P(Node, arg1)))
					 : arg0 == 10 ? sift_bm25_scans_only(P(Path, arg1))
								  : sift_nestloop_allowed(P(const RelOptInfo, arg1)));
				goto done;
			}
		}
	done:
		(void)0;
	); }

SiftStatus sift_ile_join_path(uint64 arg0, uint64 arg1, uint64 arg2, uint64 arg3, uint64 arg4, uint64 arg5, uint64 arg6, uint64 arg7, uint64 arg8, uint64 *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		{
			if (arg0 == 7) {
				SpecialJoinInfo sj;
				JoinPathExtraData ex = {0};
				JoinCostWorkspace ws;
				PlannerInfo *root = P(PlannerInfo, arg1);
				RelOptInfo *jrel = P(RelOptInfo, arg2);
				Path *o = P(Path, arg3), *ip = P(Path, arg4);
				init_dummy_sjinfo(&sj, o->parent->relids, ip->parent->relids);
				ex.sjinfo = &sj,
				ex.restrictlist =
					generate_join_implied_equalities(root, jrel->relids, o->parent->relids, ip->parent, &sj);
				foreach_node (RestrictInfo, ri, list_concat_copy(o->parent->joininfo, ip->parent->joininfo))
					if (bms_is_subset(ri->required_relids, jrel->relids))
						ex.restrictlist = list_append_unique_ptr(ex.restrictlist, ri);
				{
					out[0] = (sift_initial_cost_nestloop(root, &ws, jrel, o, ip, &ex),
							  U(create_nestloop_path(root, jrel, JOIN_INNER, &ws, &ex, o, ip, ex.restrictlist,
													 NIL, NULL)));
					goto done;
				}
			}
			{
				out[0] =
					(arg0 == 8
						 ? (P(RangeTblEntry, arg2)->perminfoindex
								? U(list_make1(copyObject(getRTEPermissionInfo(
									  P(PlannerInfo, arg1)->parse->rteperminfos, P(RangeTblEntry, arg2)))))
								: 0)
					 : arg0 == 11
						 ? (SS_make_initplan_from_plan(
								P(PlannerInfo, arg1), P(PlannerInfo, arg2),
								create_plan(P(PlannerInfo, arg2),
											fetch_upper_rel(P(PlannerInfo, arg2), UPPERREL_FINAL, NULL)
												->cheapest_total_path),
								P(Param, arg3)),
							(llast_node(SubPlan, P(PlannerInfo, arg1)->init_plans)->subLinkType =
								 ARRAY_SUBLINK),
							0)
					 : arg0 == 0
						 ? p8(out, (uint64)P(const RelOptInfo, arg1)->max_attr,
							  U(P(const RelOptInfo, arg1)->notnullattnums),
							  U(P(const RelOptInfo, arg1)->pathlist), U(P(const RelOptInfo, arg1)->subroot),
							  U(P(const RelOptInfo, arg1)->cheapest_total_path),
							  U(P(const RelOptInfo, arg1)->lateral_relids),
							  F64U(P(const RelOptInfo, arg1)->baserestrictcost.per_tuple),
							  U(P(const RelOptInfo, arg1)->relids))
					 : arg0 == 1
						 ? p8(out,
							  (uint64)P(const IndexOptInfo, arg1)->unique |
								  ((uint64)P(const IndexOptInfo, arg1)->immediate << 1) |
								  ((uint64)P(const IndexOptInfo, arg1)->hypothetical << 2) |
								  ((uint64)sift_index_nulls_not_distinct(P(const IndexOptInfo, arg1)) << 3),
							  (uint64)P(const IndexOptInfo, arg1)->nkeycolumns,
							  U(P(const IndexOptInfo, arg1)->indpred),
							  U(P(const IndexOptInfo, arg1)->indexprs),
							  U(P(const IndexOptInfo, arg1)->opfamily),
							  U(P(const IndexOptInfo, arg1)->indexcollations),
							  U(P(const IndexOptInfo, arg1)->rel), U(P(const IndexOptInfo, arg1)->indexkeys))
					 : arg0 == 2
						 ? p8(out,
							  (uint64)(P(const Path, arg1)->param_info != NULL) |
								  ((uint64)(P(const Path, arg1)->pathtype == T_Gather ||
											P(const Path, arg1)->pathtype == T_GatherMerge)
								   << 1) |
								  ((uint64)sift_path_disabled(P(const Path, arg1)) << 2),
							  F64U(P(const Path, arg1)->startup_cost),
							  F64U(sift_strip_disable_cost(P(const Path, arg1)->total_cost)),
							  F64U(disable_cost), F64U(P(const Path, arg1)->total_cost),
							  F64U(P(const Path, arg1)->rows),
							  P(const Path, arg1)->param_info != NULL ? U(PATH_REQ_OUTER(P(const Path, arg1)))
																	  : 0,
							  U(P(const Path, arg1)->parent))
					 : arg0 == 3
						 ? ile_create_index_paths(P(PlannerInfo, arg1), P(RelOptInfo, arg2), arg3 != 0)
					 : arg0 == 4 ? U(create_seqscan_path(P(PlannerInfo, arg1), P(RelOptInfo, arg2), NULL, 0))
					 : arg0 == 5 ? (uint64)(int64)compare_path_costs(P(Path, arg1), P(Path, arg2), TOTAL_COST)
					 : arg0 == 6 ? ile_dim_sample_entries((Oid)arg1, (Oid)arg2, (Datum)arg3, (Oid)arg4,
														  (Oid)arg5, U64F(arg6), (int)arg7, U64F(arg8))
					 : arg0 == 9 ? U(sift_subquery_planner(P(PlannerInfo, arg1)->glob, P(Query, arg2),
														   P(PlannerInfo, arg1), P(const char, arg3)))
					 : arg0 == 10
						 ? U(SS_make_initplan_output_param(P(PlannerInfo, arg1), (Oid)arg2, -1, (Oid)arg3))
					 : arg0 == 12 ? ((P(RelOptInfo, arg1)->rows = U64F(arg2)), 0)
					 : arg0 == 13 ? ((P(RelOptInfo, arg1)->subroot = P(PlannerInfo, arg2)), 0)
								  : (uint64)(int64)ArrayGetNItems(ARR_NDIM(P(ArrayType, arg1)),
																  ARR_DIMS(P(ArrayType, arg1))));
				goto done;
			}
		}
	done:
		(void)0;
	); }

SiftStatus sift_ile_json(uint64 arg0, uint64 arg1, uint64 arg2, uint64 arg3, uint64 arg4, uint64 arg5, uint64 arg6, uint64 *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		{
			if (arg0 == 2 || (arg0 == 3 && arg2 == 4) || arg0 == 9) {
				SiftStoreSchema sc = {0};
				if (arg0 == 2) {
					SiftAggRel rel = sift_agg_plan_rel(P(AggPlan, arg1));
					List *path = NIL;
					{
						out[0] =
							((rel.numeric_paths = true),
							 (sift_agg_json_read(&rel, P(Expr, arg2), P(SiftAggCol, arg3)) ||
							  sift_agg_json_map_member(&rel, P(Expr, arg2), P(SiftAggCol, arg3), &path)));
						goto done;
					}
				}
				if (arg0 == 3) {
					bool ok = P(const SiftStoreOps, arg1)->schema != NULL &&
							  P(const SiftStoreOps, arg1)->jsonb != NULL &&
							  P(const SiftStoreOps, arg1)->jsonb->paths_exact != NULL &&
							  P(const SiftStoreOps, arg1)->jsonb->float8_paths_bounded != NULL &&
							  P(const SiftStoreOps, arg1)->jsonb->recordset_exact != NULL &&
							  P(const SiftStoreOps, arg1)->schema((Oid)arg3, false, &sc) && sc.leaves != NULL;
					{
						out[0] = (p2(out, ok, U(sc.leaves)));
						goto done;
					}
				}
				AggPlan *p = P(AggPlan, arg1);
				const SiftAggRelSource *s = P(const SiftAggRelSource, arg2);
				{
					out[0] = ((p->relid = s->reloid), (p->index = s->ix), (p->tab_att = s->part_att),
							  (s->is_table ? sift_agg_plan_table(p, s->reloid)
							   : !sift_agg_index_owned(s->ix)
								   ? 0
								   : (sift_agg_plan_index(p, P(RelationData, arg3)), p->ops != NULL)));
					goto done;
				}
			}
			{
				out[0] =
					(arg0 == 0 ? p8(out, U(P(const AggPlan, arg1)->root), U(P(const AggPlan, arg1)->rel),
									U(P(const AggPlan, arg1)->pg_input), P(const AggPlan, arg1)->relid,
									U(P(const AggPlan, arg1)->index), U(P(const AggPlan, arg1)->ops),
									(uint64)P(const AggPlan, arg1)->is_table |
										((uint64)(P(const AggPlan, arg1)->ops != NULL &&
												  P(const AggPlan, arg1)->ops->jsonb != NULL &&
												  P(const AggPlan, arg1)->ops->jsonb->paths_exact != NULL)
										 << 1) |
										((uint64)(P(const AggPlan, arg1)->ops != NULL &&
												  P(const AggPlan, arg1)->ops->jsonb != NULL &&
												  P(const AggPlan, arg1)->ops->jsonb->recordset_exact != NULL)
										 << 2),
									U(P(const AggPlan, arg1)->leaves.schema))
					 : arg0 == 1
						 ? p4(out, U(&P(const AggPlan, arg1)->spec), U(P(const AggPlan, arg1)->spec.ext),
							  U(P(const AggPlan, arg1)->xseed), U(P(const AggPlan, arg1)->test_dims))
					 : arg0 == 3
						 ? (arg2 == 0 ? P(const SiftStoreOps, arg1)
											->jsonb->paths_exact(P(RelationData, arg3), arg4 != 0,
																 P(const Bitmapset, arg5))
							: arg2 == 1
								? P(const SiftStoreOps, arg1)
									  ->jsonb->float8_paths_bounded(P(RelationData, arg3), arg4 != 0,
																	P(const Bitmapset, arg5), U64F(arg6))
							: arg2 == 2 ? P(const SiftStoreOps, arg1)
											  ->jsonb->recordset_exact(P(RelationData, arg3), arg4 != 0,
																	   (int)arg5, P(const Bitmapset, arg6))
										: (P(const SiftStoreOps, arg1)->jsonb->path_declared != NULL &&
										   P(const SiftStoreOps, arg1)
											   ->jsonb->path_declared((Oid)arg3, false, (int)arg4,
																	  P(const List, arg5))))
					 : arg0 == 4 ? U(sift_agg_member_path(P(const SiftAggSpec, arg1), (int)arg2))
					 : arg0 == 5 ? ((*P(SiftAggCol, arg3) =
										 sift_agg_member_col(P(const SiftAggSpec, arg1), (int)arg2)),
									0)
					 : arg0 == 6 ? ((*P(SiftAggCol, arg5) =
										 sift_agg_vatt_col((int)arg1, (int)arg2, (Oid)arg3, (int)arg4)),
									0)
					 : arg0 == 7
						 ? U(sift_agg_plan_json_vars(P(AggPlan, arg1), P(const Expr, arg2), true))
						 : p4(out, (uint64)P(const SiftColSchema, arg1)->ncols,
							  (uint64)(int64)P(const SiftColSchema, arg1)->cols[(int)arg2].attno,
							  (uint64)P(const SiftColSchema, arg1)->cols[(int)arg2].kind |
								  ((uint64)P(const SiftColSchema, arg1)->cols[(int)arg2].type << 8) |
								  ((uint64)(P(const SiftColSchema, arg1)->cols[(int)arg2].parent >= 0)
								   << 16) |
								  ((uint64)(int64)P(const SiftColSchema, arg1)->cols[(int)arg2].parent << 24),
							  U(P(const SiftColSchema, arg1)->cols[(int)arg2].path)));
				goto done;
			}
		}
	done:
		(void)0;
	); }

SiftStatus
sift_ile_upper(uint64 arg0, uint64 arg1, uint64 arg2, uint64 arg3, uint64 arg4, uint64 arg5, uint64 arg6,
			   uint64 arg7, uint64 *out, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		{
			if (arg0 <= 4 || arg0 == 6) {
				List *l = NIL;
				bool ns = false;
				uint64 rv = 0;
				if (arg0 == 3) {
					MemoryContextCallback *cb =
						MemoryContextAllocZero(P(MemoryContextData, arg1), sizeof(*cb));
					{
						out[0] = ((*cb =
									   (MemoryContextCallback){
										   .func = (MemoryContextCallbackFunction)(uintptr_t)arg2,
										   .arg = P(void, arg3)}),
								  MemoryContextRegisterResetCallback(P(MemoryContextData, arg1), cb), 0);
						goto done;
					}
				}
				if (arg0 == 4) {
					RelOptInfo *fin = fetch_upper_rel(P(PlannerInfo, arg1), UPPERREL_FINAL, NULL);
					if (arg2 != 0)
						set_cheapest(fin);
					{
						out[0] = (p3(out, U(fin), U(fin->pathlist), U(fin->cheapest_total_path)));
						goto done;
					}
				}
				if (arg0 == 6) {
					out[0] =
						(sift_agg_arm_refused_cat(
							 SIFT_AGG_ARM_SINGLE,
							 ((const AggRefusal[]){AGG_REFUSE_JOIN, AGG_REFUSE_JSON_ORDER,
												   AGG_REFUSE_WHERE})[arg1],
							 ((const SiftAggRefusalCat[]){SAGG_RCAT_BUDGET, SAGG_RCAT_EVAL_ORDER,
														  SAGG_RCAT_CHILD_UNAVAIL, SAGG_RCAT_SHAPE})[arg2],
							 P(const char, arg3)),
						 0);
					goto done;
				}
				{
					out[0] =
						(arg0 == 0
							 ? ((rv = U(sift_agg_doc_chain(P(const Expr, arg1), &l))), p2(out, rv, U(l)))
						 : arg0 == 1
							 ? ((void)query_tree_walker(P(Query, arg1), sift_agg_collect_queries_walker, &l,
														QTW_IGNORE_RANGE_TABLE | QTW_IGNORE_CTE_SUBQUERIES),
								U(l))
							 : ((rv = U(sift_agg_join_key_op(P(const RestrictInfo, arg1), &ns))),
								p2(out, rv, ns)));
					goto done;
				}
			}
			{
				out[0] =
					(arg0 == 5
						 ? (arg1 == 0	? U(create_empty_pathtarget())
							: arg1 == 1 ? (add_column_to_pathtarget(P(PathTarget, arg2), P(Expr, arg3), 0), 0)
							: arg1 == 2
								? (add_new_column_to_pathtarget(P(PathTarget, arg2), P(Expr, arg3)), 0)
								: (set_pathtarget_cost_width(P(PlannerInfo, arg2), P(PathTarget, arg3)), 0))
					 : arg0 == 7  ? (sift_agg_lateral_register(P(PlannerInfo, arg1), P(RelOptInfo, arg2),
															   P(Plan, arg3)),
									 0)
					 : arg0 == 8  ? (uint64)(int64)sift_agg_join_role(P(const SiftAggJoinShape, arg1),
																	  P(const Var, arg2))
					 : arg0 == 9  ? (uint64)(int64)sift_agg_join_expr_role(P(const SiftAggJoinShape, arg1),
																		   P(const Node, arg2))
					 : arg0 == 10 ? (uint64)(int64)sift_agg_join_closing_dim(P(const SiftAggJoinShape, arg1))
					 : arg0 == 11 ? sift_agg_join_add_dim(P(SiftAggJoinShape, arg1), P(Bitmapset, arg2),
														  (SiftAggJoinMode)arg3)
					 : arg0 == 12 ? sift_agg_join_add_key_expr_mode(
										P(SiftAggJoinDim, arg1), P(const Node, arg2), P(const Var, arg3),
										P(const Node, arg4), (Oid)arg5, (Oid)arg6, arg7 != 0)
					 : arg0 == 13
						 ? sift_agg_join_unique_on_keys(P(PlannerInfo, arg1), P(const SiftAggJoinDim, arg2))
					 : arg0 == 14 ? U(sift_agg_make_query(P(List, arg1), P(List, arg2), P(List, arg3),
														  P(Node, arg4), P(List, arg5)))
					 : arg0 == 15 ? U(sift_agg_single_rel_query(P(RangeTblEntry, arg1), P(List, arg2),
																P(Node, arg3), P(List, arg4)))
					 : arg0 == 16 ? U(sift_agg_rtr((Index)arg1))
					 : arg0 == 17
						 ? U(sift_agg_tlist_add(P(List *, arg1), P(Expr, arg2),
												arg3 != 0 ? pstrdup(P(const char, arg3)) : NULL, arg4 != 0))
					 : arg0 == 18 ? U(sift_agg_sort_clause(P(Query, arg1), P(TargetEntry, arg2)))
					 : arg0 == 19 ? sift_agg_key_types_agree((Oid)arg1, (Oid)arg2, (Oid)arg3)
					 : arg0 == 20 ? sift_agg_dim_rel_ok(P(PlannerInfo, arg1), P(RelOptInfo, arg2), (int)arg3)
					 : arg0 == 21 ? F64U(sift_agg_read_cost(P(PlannerInfo, arg1), P(const Path, arg2),
															P(const RelOptInfo, arg3)))
					 : arg0 == 22 ? F64U(sift_agg_dim_cost(P(PlannerInfo, arg1), P(const Path, arg2),
														   P(const RelOptInfo, arg3)))
					 : arg0 == 23 ? F64U(sift_agg_probe_run_cost(P(const Path, arg1)))
					 : arg0 == 24 ? sift_agg_pgexpr_plan_ok(P(PlannerInfo, arg1), P(const Expr, arg2))
					 : arg0 == 25
						 ? sift_agg_unnest_exists_rte(P(const RangeTblEntry, arg1), P(const SubPlan, arg2),
													  P(SiftAggElemRte, arg3))
					 : arg0 == 26 ? sift_agg_unnest_array_ok(P(PlannerInfo, arg1), P(const RelOptInfo, arg2),
															 P(const Expr, arg3))
					 : arg0 == 27
						 ? sift_agg_exists_has_subplan_param(P(const Node, arg1), P(const SubPlan, arg2))
					 : arg0 == 28 ? U(create_projection_path(P(PlannerInfo, arg1), P(RelOptInfo, arg2),
															 P(Path, arg3), P(PathTarget, arg4)))
					 : arg0 == 29
						 ? U(sift_create_sorted_unique_path(P(PlannerInfo, arg1), P(RelOptInfo, arg2),
															P(Path, arg3), (int)arg4, U64F(arg5)))
					 : arg0 == 30 ? F64U((double)tbm_calculate_entries((Size)work_mem * 1024))
					 : arg0 == 31 ? U(GetMemoryChunkContext(P(void, arg1)))
								  : U(generate_join_implied_equalities(P(PlannerInfo, arg1),
																	   P(Bitmapset, arg2), P(Bitmapset, arg3),
																	   P(RelOptInfo, arg4), NULL)));
				goto done;
			}
		}
	done:
		(void)0;
	); }

SiftStatus sift_table_pg_rel_namespace(Oid in_oid, Oid *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(*out_value = get_rel_namespace(in_oid)); }

SiftStatus sift_table_pg_rel_kind(Oid in_oid, uint8 *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(*out_value = (uint8)get_rel_relkind(in_oid)); }

SiftStatus sift_table_pg_rel_am(Oid in_oid, Oid *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(*out_value = get_rel_relam(in_oid)); }

SiftStatus sift_table_pg_try_index_relation(Oid in_oid, Oid *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(*out_value = IndexGetRelation(in_oid, true)); }

SiftStatus sift_table_pg_index_relation(Oid in_oid, Oid *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(*out_value = IndexGetRelation(in_oid, false)); }

SiftStatus sift_table_pg_has_subclass(Oid in_oid, bool *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(*out_value = has_subclass(in_oid)); }

SiftStatus sift_table_pg_is_sift_table(Oid in_oid, bool *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(*out_value = sift_relid_is_sift_table(in_oid)); }

SiftStatus sift_table_pg_table_am(Oid in_oid, Oid *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(*out_value = sift_relid_relam(in_oid)); }

SiftStatus sift_table_pg_namespace_oid(const char *in_str, Oid *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(*out_value = get_namespace_oid(in_str, true)); }

SiftStatus sift_table_pg_relname_oid(const char *in_str, Oid in_oid, Oid *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(*out_value = get_relname_relid(in_str, in_oid)); }

SiftStatus sift_table_pg_table_am_oid(const char *in_str, Oid *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(*out_value = get_table_am_oid(in_str, true)); }

SiftStatus sift_table_pg_index_am_oid(const char *in_str, Oid *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(*out_value = get_index_am_oid(in_str, true)); }

SiftStatus sift_table_pg_relation_exists(Oid in_oid, bool *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(*out_value = SearchSysCacheExists1(RELOID, ObjectIdGetDatum(in_oid))); }

SiftStatus sift_table_pg_col_am(Oid *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(*out_value = sift_catalog()->col_am); }

SiftStatus sift_table_pg_scope_am(Oid *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(*out_value = sift_catalog()->scope_am); }

SiftStatus sift_table_pg_owner_check(Oid in_oid, Oid in_oid2, Oid in_oid2b, bool *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(*out_value = object_ownercheck(in_oid2, in_oid, in_oid2b ? in_oid2b : GetUserId())); }

SiftStatus sift_table_pg_attnum(const char *in_str, Oid in_oid, AttrNumber *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(*out_value = get_attnum(in_oid, in_str)); }

SiftStatus sift_table_pg_index_list(Relation in_relation, List **out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(*out_value = RelationGetIndexList(in_relation)); }

SiftStatus sift_table_pg_require_relation(Oid in_oid, Oid *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(*out_value = sift_rel_must_exist(in_oid)); }

SiftStatus sift_table_pg_meta_status(Relation in_relation, int *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(*out_value = sift_meta_peek_format(in_relation).status); }

SiftStatus sift_table_pg_acl_mask(Oid in_oid, AclMode in_mask, AclMode *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(*out_value = pg_class_aclmask(in_oid, GetUserId(), in_mask, ACLMASK_ANY)); }

SiftStatus sift_table_pg_format_vtable(Relation in_relation, const SiftTableFormatOps **out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(*out_value = sift_tbl_ops(in_relation)); }

SiftStatus
sift_table_pg_lock_relation(Oid in_oid, LOCKMODE in_mode, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(LockRelationOid(in_oid, in_mode));
}

SiftStatus sift_table_pg_inheritors(Oid in_oid, LOCKMODE in_mode, List **out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(*out_value = find_all_inheritors(in_oid, in_mode, NULL)); }

SiftStatus sift_table_pg_children(Oid in_oid, LOCKMODE in_mode, List **out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(*out_value = find_inheritance_children(in_oid, in_mode)); }

SiftStatus sift_table_pg_command_increment(SiftErrBuf *err) { SIFT_LEAF_TRY(CommandCounterIncrement()); }

SiftStatus sift_table_pg_range_oid(RangeVar *rangevar, Oid *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(*out_value = RangeVarGetRelid(rangevar, NoLock, true)); }

SiftStatus
sift_table_pg_owned_relation(RangeVar *rangevar, LOCKMODE in_mode, Oid *out_value, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		*out_value =
		    RangeVarGetRelidExtended(rangevar, in_mode, RVR_MISSING_OK, RangeVarCallbackOwnsRelation, NULL);
	); }

SiftStatus sift_table_pg_make_range(List *in_list, RangeVar **out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(*out_value = makeRangeVarFromNameList(in_list)); }

SiftStatus sift_table_pg_qualified_name(const char *in_str, Node *node, List **out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(*out_value = stringToQualifiedNameList(in_str, node)); }

SiftStatus sift_table_pg_open_verifiable(Oid in_oid, Relation *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(*out_value = sift_tbl_open_verifiable(in_oid)); }

SiftStatus
sift_table_pg_open_relation(Oid in_oid, LOCKMODE in_mode, Relation *out_value, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(*out_value = relation_open(in_oid, in_mode));
}

SiftStatus
sift_table_pg_open_table(Oid in_oid, LOCKMODE in_mode, Relation *out_value, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(*out_value = table_open(in_oid, in_mode));
}

SiftStatus
sift_table_pg_open_index(Oid in_oid, LOCKMODE in_mode, Relation *out_value, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(*out_value = index_open(in_oid, in_mode));
}

SiftStatus
sift_table_pg_try_open_table(Oid in_oid, LOCKMODE in_mode, Relation *out_value, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(*out_value = try_table_open(in_oid, in_mode));
}

SiftStatus
sift_table_pg_try_open_index(Oid in_oid, LOCKMODE in_mode, Relation *out_value, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(*out_value = try_index_open(in_oid, in_mode));
}

SiftStatus sift_table_pg_close_relation(Relation in_relation, LOCKMODE in_mode, SiftErrBuf *err) { SIFT_LEAF_TRY(relation_close(in_relation, in_mode)); }

SiftStatus sift_table_pg_close_table(Relation in_relation, LOCKMODE in_mode, SiftErrBuf *err) { SIFT_LEAF_TRY(table_close(in_relation, in_mode)); }

SiftStatus sift_table_pg_close_index(Relation in_relation, LOCKMODE in_mode, SiftErrBuf *err) { SIFT_LEAF_TRY(index_close(in_relation, in_mode)); }

SiftStatus sift_table_pg_has_extension(bool *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(*out_value = sift_db_has_extension()); }

SiftStatus sift_table_pg_read_trigger(FunctionCallInfo in_fc, bool in_bool, Oid *out_old_id, Oid *out_new_id, bool *out_updated, HeapTuple *out_tuple, SiftErrBuf *err) { SIFT_LEAF_TRY(
		TriggerData *td = (TriggerData *)(in_fc)->context;
		TupleDesc d;
		bool nl, is_upd;
		Oid old_id, new_id = InvalidOid;
		sift_check_catalog_trigger(in_fc,
		                           in_bool == 0 ? "sift.table_paths_trg" : "sift.table_option_values_trg",
		                           in_bool == 0 ? "sift.table_paths" : "sift.table_option_values");
		d = td->tg_relation->rd_att;
		is_upd = TRIGGER_FIRED_BY_UPDATE(td->tg_event);
		old_id = DatumGetObjectId(heap_getattr(td->tg_trigtuple, 1, d, &nl));
		if (nl)
			old_id = InvalidOid;
		if (is_upd) {
			new_id = DatumGetObjectId(heap_getattr(td->tg_newtuple, 1, d, &nl));
			if (nl)
				new_id = InvalidOid;
		}
		*out_new_id = new_id;
		*out_updated = is_upd;
		*out_tuple = is_upd ? td->tg_newtuple : td->tg_trigtuple;
		*out_old_id = old_id;
	); }

SiftStatus sift_table_pg_removable(GlobalVisState *globalvisstate, TransactionId in_xid, bool *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(
		TransactionId xm = in_xid;
		*out_value = !TransactionIdIsInProgress(xm) &&
		             (!TransactionIdIsNormal(xm) || TransactionIdDidCommit(xm)) &&
		             sift_vis_removable_xid(globalvisstate, xm);
	); }

SiftStatus sift_table_pg_pack_context(MemoryContext *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(*out_value = sift_mem_allocset_create(CurrentMemoryContext, "sift row pack parts")); }

void sift_table_pg_index_delete_info(Relation in_relation, TM_IndexDeleteOp *tm_indexdeleteop, GlobalVisState **out_visibility, int *out_count) {
	*out_visibility = GlobalVisTestFor(in_relation);
	*out_count = (tm_indexdeleteop)->ndeltids;
}

SiftStatus sift_table_pg_reindex_ready(Oid in_oid, TransactionId in_xid, bool *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(
		HeapTuple t = SearchSysCache1(INDEXRELID, ObjectIdGetDatum(in_oid));
		bool ok = HeapTupleIsValid(t) && ((Form_pg_index)GETSTRUCT(t))->indisvalid &&
		          ((Form_pg_index)GETSTRUCT(t))->indisready &&
		          TransactionIdEquals(HeapTupleHeaderGetXmin(t->t_data), in_xid);
		if (HeapTupleIsValid(t))
			ReleaseSysCache(t);
		*out_value = ok;
	); }

SiftStatus sift_table_pg_constraint_attr(const char *in_str, Oid in_oid, AttrNumber *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(
		AttrNumber att = InvalidAttrNumber;
#ifdef CONSTRAINT_NOTNULL
		Oid co = get_relation_constraint_oid(in_oid, in_str, true);
		HeapTuple tp = OidIsValid(co) ? SearchSysCache1(CONSTROID, ObjectIdGetDatum(co)) : NULL;
		if (HeapTupleIsValid(tp)) {
			if (((Form_pg_constraint)GETSTRUCT(tp))->contype == CONSTRAINT_NOTNULL) {
				bool nl;
				Datum v = SysCacheGetAttr(CONSTROID, tp, Anum_pg_constraint_conkey, &nl);
				if (!nl && ARR_NDIM(DatumGetArrayTypeP(v)) == 1 && ARR_DIMS(DatumGetArrayTypeP(v))[0] == 1)
					att = ((int16 *)ARR_DATA_PTR(DatumGetArrayTypeP(v)))[0];
			}
			ReleaseSysCache(tp);
		}
#endif
		*out_value = att;
	); }
