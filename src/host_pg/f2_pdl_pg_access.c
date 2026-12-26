/*
 * host_pg/f2_pdl_pg_access.c - Thin PG C-API leaf primitives, AM/worker trampolines,
 * phase-visit table, and catalog/bind/AM leaves for Format 2 PDL (`pdl_pg`).
 */
/* check-memory: allow-allocs leaf allocations follow PG query/DDL/build context lifetime */
#include "postgres.h"
#include "core/bounds.h"

#include "access/attmap.h"
#include "access/genam.h"
#include "access/htup_details.h"
#include "access/parallel.h"
#include "access/relation.h"
#include "access/reloptions.h"
#include "access/table.h"
#include "access/xact.h"
#include "catalog/index.h"
#include "catalog/indexing.h"
#include "catalog/namespace.h"
#include "catalog/objectaccess.h"
#include "catalog/partition.h"
#include "catalog/pg_class.h"
#include "catalog/pg_depend.h"
#include "catalog/pg_inherits.h"
#include "commands/defrem.h"
#include "commands/vacuum.h"
#include "common/hashfn.h"
#include "executor/instrument.h"
#include "executor/spi.h"
#include "miscadmin.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/cost.h"
#include "optimizer/optimizer.h"
#include "postmaster/autovacuum.h"
#include "storage/bufmgr.h"
#include "storage/lmgr.h"
#include "utils/acl.h"
#include "utils/builtins.h"
#include "utils/fmgroids.h"
#include "utils/inval.h"
#include "utils/lsyscache.h"
#include "utils/memutils.h"
#include "utils/rel.h"
#include "utils/snapmgr.h"
#include "utils/syscache.h"
#include "utils/varlena.h"

#include "col/api/rel.h"
#include "col/f2/build/par.h"
#include "col/f2/derived/derived.h"
#include "col/f2/derived/ledger_dir_int.h"
#include "col/f2/derived/rs.h"
#include "col/f2/f2.h"
#include "col/f2/meta.h"
#include "col/f2/preagg/am.h"
#include "col/f2/proj/proj.h"
#include "col/f2/vacuum/run.h"
#include "col/scope/scope.h"
#include "core/catalog.h"
#include "core/catmemo.h"
#include "core/catname.h"
#include "core/compat.h"
#include "core/damage.h"
#include "core/depend.h"
#include "core/dispatch.h"
#include "core/errctx.h"
#include "core/f2/chain_io.h"
#include "core/f2/fsm/release_guard.h"
#include "core/f2/meta.h"
#include "core/f2/progress.h"
#include "core/horizon.h"
#include "core/inspect.h"
#include "core/limits.h"
#include "core/maint/maint.h"
#include "core/maint/sched.h"
#include "core/maint/vacuum.h"
#include "core/meta_peek.h"
#include "core/page_io.h"
#include "core/par/arena.h"
#include "core/parbuild.h"
#include "core/progress.h"
#include "core/quarantine/quarantine.h"
#include "core/restrict.h"
#include "core/sift.h"
#include "core/sql/inspect_ops.h"
#include "core/steps.h"
#include "core/subxact.h"
#include "core/worker.h"
#include "host_pg/ffi_pg.h"
#include "table/utility/build.h"
#include "table/utility/validate.h"

typedef struct SiftPdlArgs {
	void	   *p[10];
	uint64		u[8];
	int64		i[4];
} SiftPdlArgs;

static SiftCatMemo pdl_derived_deps_ring = SIFT_CATMEMO_SYSCACHES(RELOID, INDEXRELID);
static MemoryContextCallback pdl_demand_cleanup;
static bool pdl_demand_subxact_reg = false;

/* ---- Rust entrypoints invoked by C trampolines ---- */
extern bool sift_preagg_reuse_part(Relation index, const SiftDerivedSourcePart *source, const SiftDerivedRecord *old);
extern SiftStatus sift_pdl_leaf_a_op(uint32 op, SiftPdlArgs *a, SiftErrBuf *err);
extern uint64 sift_pdl_leaf_a_query(uint32 op, const void *p0, const void *p1, int64 i0);
extern IndexBulkDeleteResult *sift_rs_pdl_ambulkdelete(IndexVacuumInfo *info, IndexBulkDeleteResult *stats);
extern IndexBulkDeleteResult *sift_rs_pdl_amvacuumcleanup(IndexVacuumInfo *info, IndexBulkDeleteResult *stats);
extern IndexBuildResult *sift_rs_pdl_ambuild(Relation heap, Relation index, IndexInfo *info);
extern void sift_rs_pdl_ambuildempty(Relation index);
extern void sift_rs_pdl_validate_base(const char *value);
extern void sift_rs_pdl_validate_list_lookup(const char *value);
extern void sift_rs_pdl_preagg_hash(Relation index, StringInfo out);
extern uint64 sift_rs_pdl_preagg_col_delta_bloom(const void *spec);
extern void sift_rs_pdl_derived_build_worker(dsm_segment *seg, shm_toc *toc);
extern void sift_rs_pdl_preagg_span_worker(dsm_segment *seg, shm_toc *toc);
extern void sift_rs_pdl_owed_refresh(Oid indexoid);
extern void sift_rs_pdl_subxact_cb(void *arg);
extern void sift_rs_pdl_demand_reset(void);
extern void sift_rs_pdl_demand_end_sub(bool is_abort, SubTransactionId my_sub, SubTransactionId parent_sub);

/* ---- 1. Generic SIFT_HOST_TRY thunk & O(1) phase-visit table ---- */
extern SiftStatus sift_host_try_thunk(void (*fn) (void *), void *arg, SiftErrBuf *err);
SiftStatus sift_host_try_thunk(void (*fn) (void *), void *arg, SiftErrBuf *err) {
	SiftStatus	st;

	SIFT_HOST_TRY(err, st) {
		fn(arg);
	} SIFT_HOST_CATCH();
	return st;
}

extern void sift_f2c_phase_visit(int which);
void sift_f2c_phase_visit(int which) {
#ifdef SIFT_TESTING
	static const int pv_tab[172] = {
		[1] = sift_resource_id(col_preagg_rollup_elide, children_visits, count), [2] = sift_resource_id(col_preagg_rollup_elide, elide_granule_visits, count),
		[3] = sift_resource_id(col_preagg_rollup_elide, group_end_visits, count), [4] = sift_resource_id(col_preagg_rollup_elide, same_refs_visits, count),
		[5] = sift_resource_id(col_preagg_rollup_elide, elide_visits, count), [6] = sift_resource_id(col_preagg_rollup_elide, fill_visits, count),
		[7] = sift_resource_id(col_preagg_rollup_elide, read_filled_visits, count), [10] = sift_resource_id(col_preagg_soa_codec, unpack_bins_visits, count),
		[11] = sift_resource_id(col_preagg_soa_codec, get_meas_head_visits, count), [12] = sift_resource_id(col_preagg_soa_codec, put_meas_head_visits, count),
		[13] = sift_resource_id(col_preagg_soa_codec, pack_fact_cols_visits, count), [14] = sift_resource_id(col_preagg_soa_codec, unpack_fact_cols_visits, count),
		[15] = sift_resource_id(col_preagg_soa_codec, bins_pick_elide_visits, count), [16] = sift_resource_id(col_preagg_soa_codec, bins_track_elide_visits, count),
		[17] = sift_resource_id(col_preagg_soa_codec, pack_bins_visits, count), [20] = sift_resource_id(col_lookup_deps, bloom_may_match_visits, count),
		[21] = sift_resource_id(col_lookup_deps, deps_vec_push_visits, count), [22] = sift_resource_id(col_lookup_deps, range_overlaps_sorted_visits, count),
		[23] = sift_resource_id(col_lookup_deps, gran_deps_finish_visits, count), [24] = sift_resource_id(col_lookup_deps, i64_sets_intersect_visits, count),
		[25] = sift_resource_id(col_lookup_deps, map_key_hash_visits, count), [26] = sift_resource_id(col_lookup_deps, sort_unique_i64_visits, count),
		[30] = sift_resource_id(col_lookup_deps_v2, deps_sec_validate_visits, count), [31] = sift_resource_id(col_lookup_deps_v2, sorted_i64_contains_visits, count),
		[32] = sift_resource_id(col_lookup_deps_v2, deps_pool_parse_visits, count), [33] = sift_resource_id(col_lookup_deps_v2, deps_pooled_refs_validate_visits, count),
		[34] = sift_resource_id(col_lookup_deps_v2, deps_ref_iter_next_visits, count), [35] = sift_resource_id(col_lookup_deps_v2, varint_put_visits, count),
		[36] = sift_resource_id(col_lookup_deps_v2, varint_get_visits, count), [40] = sift_resource_id(col_compact_hosts, add_group_ex_visits, count),
		[41] = sift_resource_id(col_compact_hosts, plan_strays_visits, count), [42] = sift_resource_id(col_compact_hosts, strays_of_visits, count),
		[43] = sift_resource_id(col_compact_hosts, match_hosts_visits, count), [44] = sift_resource_id(col_compact_plan, epoch_end_visits, count),
		[45] = sift_resource_id(col_compact_plan, epoch_ordered_visits, count), [46] = sift_resource_id(col_compact_plan, plan_groups_visits, count),
		[47] = sift_resource_id(col_compact_plan, compact_plan_all_cut_visits, count), [48] = sift_resource_id(col_compact_plan, attach_l2_overlaps_visits, count),
		[49] = sift_resource_id(col_compact_plan, plan_overlap_visits, count), [50] = sift_resource_id(col_preagg_null_patterns, assemble_visits, count),
		[51] = sift_resource_id(col_preagg_null_patterns, cube_nulls_visits, count), [52] = sift_resource_id(col_preagg_null_patterns, gran_nulls_add_visits, count),
		[53] = sift_resource_id(col_preagg_overlay, patch_open_visits, count), [54] = sift_resource_id(scope_read_overlay, patch_next_visits, count),
		[55] = sift_resource_id(col_preagg_overlay, patch_changes_visits, count), [56] = sift_resource_id(col_preagg_overlay, patch_close_visits, count),
		[57] = sift_resource_id(col_derived_stream, preagg_index_finish_visits, count), [58] = sift_resource_id(col_derived_inputs, mark_inputs_visits, count),
		[60] = sift_resource_id(col_preagg_compact_merge, derived_list_assemble_visits, count), [61] = sift_resource_id(col_preagg_compact_merge, serialize_dict_enc_visits, count),
		[62] = sift_resource_id(col_preagg_compact_merge, open_list_merge_sources_visits, count), [63] = sift_resource_id(col_preagg_compact_merge, merge_lookup_parts_visits, count),
		[64] = sift_resource_id(col_preagg_compact_merge, rewrite_granule_run_visits, count), [65] = sift_resource_id(col_derived_lineage, relink_granules_visits, count),
		[66] = sift_resource_id(col_preagg_refresh, granule_digest_visits, count), [67] = sift_resource_id(col_preagg_refresh, apply_rowbuf_visits, count),
		[68] = sift_resource_id(col_derived_stream, derived_sources_visits, count), [70] = sift_resource_id(col_derived_fair_cursor, derived_carry_records_visits, count),
		[71] = sift_resource_id(col_derived_fair_cursor, derived_copy_granule_prefix_visits, count), [72] = sift_resource_id(col_derived_fair_cursor, derived_copy_granule_suffix_visits, count),
		[73] = sift_resource_id(col_derived_inputs, source_current_visits, count), [74] = sift_resource_id(col_derived_inspect, derived_dirty_summary_visits, count),
		[75] = sift_resource_id(col_derived_inspect, derived_status_visits, count), [76] = sift_resource_id(col_derived_inspect, ledger_gens_visits, count),
		[77] = sift_resource_id(col_derived_lineage, derived_list_refs_match_visits, count), [78] = sift_resource_id(col_derived_lineage, preagg_validate_lookup_visits, count),
		[79] = sift_resource_id(col_derived_locality, merge_settled_epochs_visits, count), [80] = sift_resource_id(col_derived_locality, range_clean_in_plan_visits, count),
		[81] = sift_resource_id(col_derived_refresh, derived_refresh_visits, count), [82] = sift_resource_id(col_derived_refresh, live_tail_part_visits, count),
		[83] = sift_resource_id(col_derived_refresh, move_idle_tail_visits, count), [84] = sift_resource_id(col_derived_schedule, derived_output_end_visits, count),
		[85] = sift_resource_id(col_derived_schedule, fill_node_visits, count), [86] = sift_resource_id(col_derived_seek, derived_cursor_find_visits, count),
		[87] = sift_resource_id(col_derived_seek, derived_cursor_open_visits, count), [88] = sift_resource_id(col_derived_seek, probe_leaf_visits, count),
		[89] = sift_resource_id(col_derived_stream, build_parts_visits, count), [90] = sift_resource_id(col_derived_stream, capture_epochs_visits, count),
		[91] = sift_resource_id(col_derived_stream, contrib_tree_finish_visits, count), [92] = sift_resource_id(col_derived_stream, derived_dir_write_visits, count),
		[93] = sift_resource_id(col_derived_stream, derived_lower_visits, count), [94] = sift_resource_id(col_derived_stream, derived_note_prev_tail_visits, count),
		[95] = sift_resource_id(col_derived_stream, derived_same_records_visits, count), [96] = sift_resource_id(col_derived_stream, derived_source_current_visits, count),
		[97] = sift_resource_id(col_derived_stream, global_merge_visits, count), [98] = sift_resource_id(col_derived_stream, layout_visits, count),
		[99] = sift_resource_id(col_derived_stream, merge_opened_parts_visits, count), [100] = sift_resource_id(col_derived_stream, preagg_mark_global_members_visits, count),
		[101] = sift_resource_id(col_derived_stream, read_epochs_visits, count), [102] = sift_resource_id(col_derived_stream, read_ledger_visits, count),
		[103] = sift_resource_id(col_derived_stream, read_node_visits, count), [104] = sift_resource_id(col_derived_stream, read_run_visits, count),
		[105] = sift_resource_id(col_derived_stream, record_at_visits, count), [106] = sift_resource_id(col_derived_stream, retire_records_visits, count),
		[107] = sift_resource_id(col_derived_stream, retirement_diff_visits, count), [108] = sift_resource_id(col_derived_stream, source_record_visits, count),
		[109] = sift_resource_id(col_derived_stream, unchanged_sources_visits, count), [110] = sift_resource_id(col_derived_stream, write_epochs_visits, count),
		[111] = sift_resource_id(col_derived_v3, cursor_leaf_bsearch_visits, count), [112] = sift_resource_id(col_derived_v3, v3_cursor_find_visits, count),
		[113] = sift_resource_id(col_derived_v3, v3_read_root_branches_visits, count), [114] = sift_resource_id(col_granule_refresh, cd_read_visits, count),
		[115] = sift_resource_id(col_granule_refresh, folded_matches_visits, count), [116] = sift_resource_id(col_lookup_deps, derived_list_load_deps_visits, count),
		[117] = sift_resource_id(col_lookup_deps, derived_list_open_plan_visits, count), [118] = sift_resource_id(col_lookup_deps, lookup_plan_part_visits, count),
		[119] = sift_resource_id(col_lookup_deps, validate_part_records_visits, count), [120] = sift_resource_id(col_lookup_deps_v2, deps_copy_slot_visits, count),
		[121] = sift_resource_id(col_lookup_deps_v2, deps_encode_refs_visits, count), [122] = sift_resource_id(col_lookup_deps_v2, deps_replay_refs_visits, count),
		[123] = sift_resource_id(col_lookup_deps_v2, deps_sec_serialize_visits, count), [124] = sift_resource_id(col_lookup_raw_copy, copy_granule_visits, count),
		[125] = sift_resource_id(col_lookup_raw_copy, order_copied_dims_visits, count), [126] = sift_resource_id(col_preagg_compact_merge, preagg_index_merge_visits, count),
		[127] = sift_resource_id(col_preagg_compact_merge, retain_superseded_visits, count), [128] = sift_resource_id(col_preagg_part_stream, read_run_visits, count),
		[129] = sift_resource_id(col_preagg_part_stream, spill_run_visits, count), [130] = sift_resource_id(col_preagg_refresh, begin_visits, count),
		[131] = sift_resource_id(col_preagg_refresh, dicts_match_visits, count), [132] = sift_resource_id(col_preagg_refresh, dirty_granules_visits, count),
		[133] = sift_resource_id(col_preagg_refresh, image_deletes_visits, count), [134] = sift_resource_id(col_preagg_refresh, part_dv_visits, count),
		[135] = sift_resource_id(col_preagg_refresh, record_current_visits, count), [136] = sift_resource_id(col_preagg_refresh, same_dictionary_visits, count),
		[137] = sift_resource_id(col_preagg_refresh, serialize_visits, count), [138] = sift_resource_id(col_preagg_refresh, slot_visits, count),
		[139] = sift_resource_id(col_preagg_refresh, source_current_visits, count), [140] = sift_resource_id(col_derived_v3, v3_check_branch_visits, count),
		[141] = sift_resource_id(col_derived_v3, v3_branch_summary_visits, count), [142] = sift_resource_id(col_derived_schedule, execute_claims_visits, count),
		[143] = sift_resource_id(col_derived_schedule, flush_claims_visits, count), [144] = sift_resource_id(col_derived_schedule, least_loaded_visits, count),
		[145] = sift_resource_id(col_derived_schedule, assign_split_visits, count), [146] = sift_resource_id(col_derived_schedule, visit_parts_visits, count),
		[147] = sift_resource_id(col_derived_schedule, dispatch_visits, count), [148] = sift_resource_id(col_derived_schedule, derived_parallel_build_visits, count),
		[149] = sift_resource_id(col_derived_schedule, preagg_span_worker_visits, count), [150] = sift_resource_id(col_derived_schedule, run_schedule_visits, count),
		[151] = sift_resource_id(col_derived_schedule, derived_schedule_visits, count), [152] = sift_resource_id(col_derived_demand, aborted_rows_visits, count),
		[153] = sift_resource_id(col_derived_lineage, derived_queue_change_visits, count), [154] = sift_resource_id(col_derived_stream, derived_request_for_base_part_visits, count),
		[155] = sift_resource_id(col_derived_stream, visit_derived_deps_visits, count), [156] = sift_resource_id(col_derived_stream, derived_flush_requests_visits, count),
		[157] = sift_resource_id(col_lookup_deps, deps_base_part_pruned_visits, count), [158] = sift_resource_id(col_lookup_deps, dirty_view_visits, count),
		[159] = sift_resource_id(col_lookup_deps, lookup_attrs_mask_visits, count), [160] = sift_resource_id(col_journal_update, mvcc_lock_visits, count),
		[161] = sift_resource_id(col_lookup_alter, old_lookup_dependency_visits, count), [162] = sift_resource_id(col_lookup_alter, clear_lookup_columns_visits, count),
		[163] = sift_resource_id(col_lookup_alter, depend_on_lookup_visits, count), [164] = sift_resource_id(col_lookup_alter, list_lookup_reset_visits, count),
		[165] = sift_resource_id(col_lookup_alter, list_lookup_journal_alter_visits, count), [166] = sift_resource_id(col_lookup_alter, list_lookup_check_type_visits, count),
		[167] = sift_resource_id(col_derived_stream, preagg_verdict_visits, count), [168] = sift_resource_id(col_derived_lineage, preagg_request_lookup_visits, count),
		[169] = sift_resource_id(col_preagg_overlay, pending_mask_visits, count), [170] = sift_resource_id(col_preagg_refresh, load_part_visits, count),
	};
	if (which > 0 && (size_t) which < lengthof(pv_tab) && pv_tab[which] != 0)
		sift_phase_visit((SiftResourceId) pv_tab[which]);
#else
	(void) which;
#endif
}

/* ---- 2. Derived AM, Preagg handler/reloptions, Workers, IO callbacks ---- */
static bool pdl_aminsert(Relation i pg_attribute_unused(), Datum *v pg_attribute_unused(), bool *n pg_attribute_unused(), ItemPointer t pg_attribute_unused(), Relation h pg_attribute_unused(), IndexUniqueCheck c pg_attribute_unused(), bool u pg_attribute_unused(), IndexInfo *ii pg_attribute_unused()) {
	return false;
}
static IndexBulkDeleteResult *pdl_ambulkdelete(IndexVacuumInfo *info, IndexBulkDeleteResult *stats, IndexBulkDeleteCallback cb pg_attribute_unused(), void *st pg_attribute_unused()) {
	return sift_rs_pdl_ambulkdelete(info, stats);
}
static IndexBulkDeleteResult *pdl_amvacuumcleanup(IndexVacuumInfo *info, IndexBulkDeleteResult *stats) {
	return sift_rs_pdl_amvacuumcleanup(info, stats);
}
static IndexBuildResult *pdl_ambuild(Relation heap, Relation index, IndexInfo *info) {
	return sift_rs_pdl_ambuild(heap, index, info);
}
static void pdl_ambuildempty(Relation index) {
	sift_rs_pdl_ambuildempty(index);
}
static bool pdl_amvalidate(Oid opclassoid pg_attribute_unused()) {
	return true;
}
static void pdl_costestimate(PlannerInfo *r pg_attribute_unused(), IndexPath *p pg_attribute_unused(), double lc pg_attribute_unused(), Cost *sc, Cost *tc, Selectivity *sel, double *corr, double *pages) {
	*sc = *tc = 1.0e10;
	*sel = 1.0;
	*corr = 0.0;
	*pages = 1.0;
}
static IndexScanDesc pdl_ambeginscan(Relation i pg_attribute_unused(), int nk pg_attribute_unused(), int no pg_attribute_unused()) {
	ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("derived indexes are scanned by Sift custom plan nodes"), errhint("Query the base table directly so the Sift planner can select this index.")));
	pg_unreachable();
}
static void pdl_amrescan(IndexScanDesc s pg_attribute_unused(), ScanKey k pg_attribute_unused(), int nk pg_attribute_unused(), ScanKey o pg_attribute_unused(), int no pg_attribute_unused()) {
}
static void pdl_amendscan(IndexScanDesc s pg_attribute_unused()) {
}
IndexAmRoutine *sift_derived_routine(const SiftDerivedOps *ops) {
	IndexAmRoutine *am = makeNode(IndexAmRoutine);

	am->amcanorder = ops->ordered;
	am->amcanmulticol = am->amusemaintenanceworkmem = true;
	am->amcaninclude = ops->include;
	am->amsummarizing = !ops->include;
	am->amcanbuildparallel = ops->parallel;
	am->ambuild = pdl_ambuild;
	am->ambuildempty = pdl_ambuildempty;
	am->ambuildphasename = sift_f2_ambuildphasename;
	am->aminsert = pdl_aminsert;
	am->ambulkdelete = pdl_ambulkdelete;
	am->amvacuumcleanup = pdl_amvacuumcleanup;
	am->amcostestimate = pdl_costestimate;
	am->amoptions = ops->options;
	am->amvalidate = pdl_amvalidate;
	am->ambeginscan = pdl_ambeginscan;
	am->amrescan = pdl_amrescan;
	am->amendscan = pdl_amendscan;
	return am;
}

static const relopt_parse_elt pdl_preagg_relopt_tab[] = {
	SIFT_DERIVED_RELOPTS(SiftPreaggIndexOptions, common),
	{"measures", RELOPT_TYPE_STRING, offsetof(SiftPreaggIndexOptions, measures)},
	{"sketches", RELOPT_TYPE_STRING, offsetof(SiftPreaggIndexOptions, sketches)},
	{"unnest", RELOPT_TYPE_STRING, offsetof(SiftPreaggIndexOptions, unnest)},
	{"dims", RELOPT_TYPE_STRING, offsetof(SiftPreaggIndexOptions, dims)},
	{"list_lookup", RELOPT_TYPE_STRING, offsetof(SiftPreaggIndexOptions, list_lookup)},
	{"element_enum", RELOPT_TYPE_STRING, offsetof(SiftPreaggIndexOptions, element_enum)},
	{"grouping_sets", RELOPT_TYPE_STRING, offsetof(SiftPreaggIndexOptions, grouping_sets)},
	{"granularity", RELOPT_TYPE_ENUM, offsetof(SiftPreaggIndexOptions, granularity)}
};
static bytea *pdl_preagg_reloptions(Datum opts, bool validate) {
	static relopt_kind kind;
	static relopt_enum_elt_def gran[] = {{"part", SIFT_PREAGG_PART}, {"granule", SIFT_PREAGG_GRANULE}, {"global", SIFT_PREAGG_GLOBAL}, {NULL, 0}};

	if (kind == 0) {
		kind = sift_derived_register_options();
		add_string_reloption(kind, "measures", "Aggregate measures", NULL, sift_preagg_validate_measures, ShareUpdateExclusiveLock);
		add_string_reloption(kind, "sketches", "Aggregate sketches", NULL, sift_preagg_validate_sketches, ShareUpdateExclusiveLock);
		add_string_reloption(kind, "unnest", "Shredded path to aggregate", NULL, sift_preagg_validate_unnest, ShareUpdateExclusiveLock);
		add_string_reloption(kind, "dims", "Additional dimensions", NULL, sift_preagg_validate_dims, ShareUpdateExclusiveLock);
		add_string_reloption(kind, "list_lookup", "List dimension lookup", NULL, sift_rs_pdl_validate_list_lookup, ShareUpdateExclusiveLock);
		add_string_reloption(kind, "element_enum", "Text element for filtered counts", NULL, NULL, ShareUpdateExclusiveLock);
		add_string_reloption(kind, "grouping_sets", "Grouping sets for multi-cube rollups", NULL, sift_preagg_validate_grouping_sets, ShareUpdateExclusiveLock);
		add_enum_reloption(kind, "granularity", "Rollup granularity", gran, SIFT_PREAGG_PART, NULL, ShareUpdateExclusiveLock);
	}
	return sift_derived_parse_options(opts, validate, kind, sizeof(SiftPreaggIndexOptions), pdl_preagg_relopt_tab, lengthof(pdl_preagg_relopt_tab));
}
#ifdef SIFT_TESTING
extern const void *sift_preagg_test_reloptions(const relopt_parse_elt **tab, int *n);
const void *sift_preagg_test_reloptions(const relopt_parse_elt **tab, int *n) {
	*tab = pdl_preagg_relopt_tab;
	*n = lengthof(pdl_preagg_relopt_tab);
	return pdl_preagg_reloptions((Datum) 0, false);
}
#endif
const SiftDerivedOps sift_preagg_derived_ops = {
	.kind = SIFT_AM_PREAGG, .options = pdl_preagg_reloptions, .include = true, .parallel = true,
	.base_error = sift_preagg_index_base_error, .prepare = sift_preagg_index_prepare,
	.build_part = sift_preagg_index_part, .reuse_part = sift_preagg_reuse_part,
	.check_source = sift_preagg_index_source_current, .merge_part = sift_preagg_index_merge,
	.finish = sift_preagg_index_finish, .hash_options = sift_rs_pdl_preagg_hash,
	.col_delta_bloom = sift_rs_pdl_preagg_col_delta_bloom, .relocate_tail = sift_derived_move_idle_tail
};
PG_FUNCTION_INFO_V1(sift_preagg_handler);
PGDLLEXPORT Datum sift_preagg_handler(PG_FUNCTION_ARGS) {
	PG_RETURN_POINTER(sift_derived_routine(&sift_preagg_derived_ops));
}
PGDLLEXPORT void sift_derived_build_worker(dsm_segment *seg, shm_toc *toc);
PGDLLEXPORT void sift_preagg_span_worker(dsm_segment *seg, shm_toc *toc);
PGDLLEXPORT void sift_derived_build_worker(dsm_segment *seg, shm_toc *toc) {
	sift_rs_pdl_derived_build_worker(seg, toc);
}
PGDLLEXPORT void sift_preagg_span_worker(dsm_segment *seg, shm_toc *toc) {
	sift_rs_pdl_preagg_span_worker(seg, toc);
}

/* ---- 3. Small C callback trampolines & SiftDerivedIoHostC factory ---- */
static void pdl_fill_raw_page_cb(char *img, int p, const BlockNumber *b pg_attribute_unused(), int nb pg_attribute_unused(), void *arg) {
	memcpy(img, (const uint8 *) arg + (Size) p * BLCKSZ, BLCKSZ);
}
static SiftStatus pdl_page_read_try(void *arg, BlockNumber blk, uint8 *out, SiftErrBuf *err) {
	const SiftDerivedPgIoCtx *c = arg;
	SiftStatus	st;

	SIFT_HOST_TRY(err, st) {
		Buffer		buf = sift_blk_read(c->index, blk, SIFT_BUF_LOCK_SHARE);

		memcpy(out, BufferGetPage(buf), BLCKSZ);
		UnlockReleaseBuffer(buf);
	} SIFT_HOST_CATCH();
	return st;
}
static SiftStatus pdl_meta_alloc_try(void *arg, BlockNumber *out, SiftErrBuf *err) {
	const SiftDerivedPgIoCtx *c = arg;
	SiftStatus	st;

	*out = InvalidBlockNumber;
	SIFT_HOST_TRY(err, st) {
		*out = sift_uncommitted_guard_alloc_meta(c->guard, c->index);
	} SIFT_HOST_CATCH();
	return st;
}
static SiftStatus pdl_pages_write_try(void *arg, const BlockNumber *blks, const uint8 *imgs, int n, SiftErrBuf *err) {
	const SiftDerivedPgIoCtx *c = arg;
	SiftStatus	st;

	SIFT_HOST_TRY(err, st) {
		sift_f2_pages_write(c->index, (BlockNumber *) blks, n, pdl_fill_raw_page_cb, (void *) imgs);
	} SIFT_HOST_CATCH();
	return st;
}
SiftDerivedIoHostC sift_derived_io_host_make(SiftDerivedPgIoCtx *ctx, Relation index, SiftUncommittedGuard *guard) {
	ctx->index = index;
	ctx->guard = guard;
	return (SiftDerivedIoHostC) {.ctx = ctx, .read_page = pdl_page_read_try, .alloc_meta = guard != NULL ? pdl_meta_alloc_try : NULL, .write_pages = pdl_pages_write_try};
}
static void pdl_owed_refresh_cb(Relation index, const void *arg pg_attribute_unused(), int lvl pg_attribute_unused()) {
	sift_rs_pdl_owed_refresh(RelationGetRelid(index));
}
static void pdl_reset_demand_cb(void *arg pg_attribute_unused()) {
	sift_rs_pdl_demand_reset();
}
static void pdl_end_demand_sub_cb(SubXactEvent ev, SubTransactionId my_sub, SubTransactionId par_sub, void *arg pg_attribute_unused()) {
	sift_f2c_phase_visit(152);
	if (ev == SUBXACT_EVENT_ABORT_SUB || ev == SUBXACT_EVENT_COMMIT_SUB)
		sift_rs_pdl_demand_end_sub(ev == SUBXACT_EVENT_ABORT_SUB, my_sub, par_sub);
}
static void pdl_subxact_cb_tramp(void *arg) {
	sift_rs_pdl_subxact_cb(arg);
}

/* ---- 4. Flat SIFT_HOST_TRY Leaf Dispatcher A (Catalog/Rel/Bind/AM) ---- */
static void leaf_a_cat_rel(uint32 op, SiftPdlArgs *a) {
	int64		s = a->i[0];

	if (op == 1) {
		if (s == 0)
			a->p[0] = build_reloptions((Datum) a->u[0], a->u[1] != 0, (relopt_kind) a->u[2], (int) a->u[3], a->p[1], (int) a->u[4]);
		else {
			static relopt_enum_elt_def pop[] = {{"sync", 0}, {"async", 1}, {NULL, 0}};
			static relopt_enum_elt_def ref[] = {{"async", SIFT_DERIVED_ASYNC}, {"vacuum", SIFT_DERIVED_VACUUM}, {"manual", SIFT_DERIVED_MANUAL}, {NULL, 0}};
			relopt_kind k = add_reloption_kind();

			sift_maint_register_options(k);
			add_int_reloption(k, "refresh_delay", "Refresh delay in ms", -1, -1, INT_MAX, ShareUpdateExclusiveLock);
			add_int_reloption(k, "refresh_threshold", "Minimum dirty rows", -1, -1, INT_MAX, ShareUpdateExclusiveLock);
			add_real_reloption(k, "refresh_scale_factor", "Live row fraction", -1, -1, 1, ShareUpdateExclusiveLock);
			add_string_reloption(k, "base", "Covering columnar base index", "auto", sift_rs_pdl_validate_base, ShareUpdateExclusiveLock);
			add_enum_reloption(k, "populate", "Initial population policy", pop, 0, NULL, ShareUpdateExclusiveLock);
			add_enum_reloption(k, "refresh", "Refresh policy", ref, SIFT_DERIVED_ASYNC, NULL, ShareUpdateExclusiveLock);
			a->u[0] = (uint64) k;
		}
	} else if (op == 2) {
		if (s == 0)
			ereport((int) a->i[1], (errcode((int) a->u[0]), errmsg("%s", (const char *) a->p[0]), a->p[1] ? errdetail("%s", (const char *) a->p[1]) : 0, a->p[2] ? errhint("%s", (const char *) a->p[2]) : 0));
		else if (s == 1)
			SIFT_CORRUPT((Relation) a->p[0], "%s", (const char *) a->p[1]);
		else if (s == 4)
			SIFT_SEG_CORRUPT((Relation) a->p[0], a->u[0], "%s", (const char *) a->p[1]);
		else if (s == 6)
			SIFT_FAIL_CORRUPT("%s", (const char *) a->p[0]);
		else if (s == 7)
			aclcheck_error(ACLCHECK_NO_PRIV, OBJECT_TABLE, (const char *) a->p[0]);
		else if (s == 8)
			sift_rel_missing((Oid) a->u[0]);
		else if (s == 9)
			sift_error_rethrow(a->p[0]);
		else if (s == 10)
			sift_subxact_rethrow(a->p[0]);
		else if (s == 11)
			sift_subxact_warn_free(a->p[0], "%s", (const char *) a->p[1]);
		else if (s == 12)
			FreeErrorData(a->p[0]);
		else if (s == 13)
			CHECK_FOR_INTERRUPTS();
		else
			check_stack_depth();
	} else if (op == 3) {
		Oid			oid = a->u[2] ? sift_rel_must_exist((Oid) a->u[0]) : (Oid) a->u[0];
		LOCKMODE	lk = (LOCKMODE) a->u[1];

		if (s == 1)
			table_close(a->p[0], (LOCKMODE) a->u[0]);
		else if (s == 3)
			index_close(a->p[0], (LOCKMODE) a->u[0]);
		else if (s == 5)
			relation_close(a->p[0], (LOCKMODE) a->u[0]);
		else if (s <= 9)
			a->p[0] = s == 0 ? (void *) table_open(oid, lk) : s == 2 ? (void *) index_open(oid, lk) : s == 4 ? (void *) relation_open(oid, lk) : s == 6 ? (void *) try_relation_open((Oid) a->u[0], lk) : s == 7 ? (void *) try_index_open((Oid) a->u[0], lk) : s == 8 ? (void *) try_table_open((Oid) a->u[0], lk) : (void *) sift_try_index_open_nowait((Oid) a->u[0], lk, NULL);
		else if (s == 10)
			a->u[0] = ConditionalLockRelationOid((Oid) a->u[0], lk);
		else if (s == 11)
			UnlockRelationOid((Oid) a->u[0], lk);
		else if (s == 12)
			LockRelationOid((Oid) a->u[0], lk);
		else if (s == 13)
			LockRelation(a->p[0], (LOCKMODE) a->u[0]);
		else if (s == 14)
			a->u[0] = ConditionalLockRelation(a->p[0], (LOCKMODE) a->u[0]);
		else if (s == 15) {
			CacheInvalidateRelcache(a->p[0]);
			AcceptInvalidationMessages();
		}
	} else if (op == 4) {
		if (s == 18)
			sift_col_set_option(a->p[0], a->p[1], a->p[2]);
		else if (s == 19)
			a->u[0] = SplitIdentifierString(pstrdup(a->p[0]), (char) a->u[0], (List **) &a->p[1]);
		else
			a->u[0] = s == 0 ? (uintptr_t) RelationGetIndexList(a->p[0]) : s == 1 ? IndexGetRelation((Oid) a->u[0], a->u[1] != 0) : s == 2 ? sift_relid_relam((Oid) a->u[0]) : s == 3 ? (uintptr_t) sift_rel_name((Oid) a->u[0]) : s == 4 ? get_rel_namespace((Oid) a->u[0]) : s == 5 ? (uintptr_t) sift_namespace_name((Oid) a->u[0]) : s == 6 ? get_rel_relkind((Oid) a->u[0]) : s == 7 ? (uintptr_t) get_rel_name((Oid) a->u[0]) : s == 8 ? get_rel_relispartition((Oid) a->u[0]) : s == 9 ? (uintptr_t) get_partition_ancestors((Oid) a->u[0]) : s == 10 ? get_partition_parent((Oid) a->u[0], a->u[1] != 0) : s == 11 ? (uintptr_t) find_inheritance_children((Oid) a->u[0], (LOCKMODE) a->u[1]) : s == 12 ? RangeVarGetRelid(a->p[0], (LOCKMODE) a->u[1], a->u[2] != 0) : s == 13 ? get_namespace_oid(a->p[0], a->u[1] != 0) : s == 14 ? get_relname_relid(a->p[0], (Oid) a->u[1]) : s == 15 ? (uintptr_t) quote_qualified_identifier(a->p[0], a->p[1]) : s == 16 ? (uintptr_t) quote_identifier(a->p[0]) : s == 17 ? (uintptr_t) sift_index_ident(a->p[0]) : s == 20 ? (uintptr_t) get_am_name((Oid) a->u[0]) : sift_rel_must_exist((Oid) a->u[0]);
	}
}

static void leaf_a_bind_am(uint32 op, SiftPdlArgs *a) {
	int64		s = a->i[0], m = a->i[1];

	if (op == 5) {
		if (s == 0) {
			Relation	heap = a->p[0], deps = table_open(DependRelationId, AccessShareLock);
			Oid			indexoid = (Oid) a->u[0], col_am = sift_catalog()->col_am, base = InvalidOid;
			List	   *hidx = RelationGetIndexList(heap);
			ScanKeyData key[2];
			SysScanDesc sc;
			HeapTuple	tup;

			ScanKeyInit(&key[0], Anum_pg_depend_classid, BTEqualStrategyNumber, F_OIDEQ, ObjectIdGetDatum(RelationRelationId));
			ScanKeyInit(&key[1], Anum_pg_depend_objid, BTEqualStrategyNumber, F_OIDEQ, ObjectIdGetDatum(indexoid));
			sc = systable_beginscan(deps, DependDependerIndexId, true, NULL, 2, key);
			while (HeapTupleIsValid(tup = systable_getnext(sc))) {
				const Form_pg_depend d = (Form_pg_depend) GETSTRUCT(tup);

				if (d->deptype == DEPENDENCY_NORMAL && d->objsubid == 0 && d->refclassid == RelationRelationId && d->refobjsubid == 0 && d->refobjid != indexoid && list_member_oid(hidx, d->refobjid) && sift_relid_relam(d->refobjid) == col_am) {
					base = d->refobjid;
					break;
				}
			}
			systable_endscan(sc);
			table_close(deps, AccessShareLock);
			list_free(hidx);
			a->u[0] = base;
		} else if (s == 1) {
			ObjectAddress from, to;

			if (OidIsValid((Oid) a->u[1]))
				sift_undepend(RelationRelationId, (Oid) a->u[0], DEPENDENCY_NORMAL, RelationRelationId, (Oid) a->u[1]);
			ObjectAddressSet(from, RelationRelationId, (Oid) a->u[0]);
			ObjectAddressSet(to, RelationRelationId, (Oid) a->u[2]);
			sift_depend(&from, &to, DEPENDENCY_NORMAL);
		} else if (s == 2) {
			Relation	index = a->p[0], cat = table_open(RelationRelationId, RowExclusiveLock);
			Oid			oid = RelationGetRelid(index);
			HeapTuple	old = SearchSysCacheLocked1(RELOID, ObjectIdGetDatum(oid)), tup;
			bool		isnull = false, nulls[Natts_pg_class] = {0}, repl[Natts_pg_class] = {0};
			Datum		opts, vals[Natts_pg_class] = {0};

			if (!HeapTupleIsValid(old))
				sift_rel_missing(oid);
			opts = SysCacheGetAttr(RELOID, old, Anum_pg_class_reloptions, &isnull);
			opts = isnull ? (Datum) 0 : opts;
			foreach_node(AlterTableCmd, cmd, (const List *) a->p[1])
				opts = transformRelOptions(opts, (List *) cmd->def, NULL, NULL, false, cmd->subtype == AT_ResetRelOptions);
			(void) index_reloptions(index->rd_indam->amoptions, opts, true);
			vals[Anum_pg_class_reloptions - 1] = opts;
			nulls[Anum_pg_class_reloptions - 1] = opts == (Datum) 0;
			repl[Anum_pg_class_reloptions - 1] = true;
			tup = heap_modify_tuple(old, RelationGetDescr(cat), vals, nulls, repl);
			sift_cat_update(cat, tup);
			UnlockTuple(cat, &old->t_self, InplaceUpdateTupleLock);
			InvokeObjectPostAlterHook(RelationRelationId, oid, 0);
			heap_freetuple(tup);
			ReleaseSysCache(old);
			table_close(cat, RowExclusiveLock);
			CommandCounterIncrement();
		} else if (s == 3) {
			SIFT_INVARIANT(SPI_connect() == SPI_OK_CONNECT, "connect for base index attachment");
			SIFT_INVARIANT(SPI_execute(a->p[0], false, 0) == SPI_OK_UTILITY, "attach the partition of the base index");
			SIFT_INVARIANT(SPI_finish() == SPI_OK_FINISH, "finish base index attachment");
		} else if (s == 11)
			pull_varattnos(a->p[0], 1, (Bitmapset **) &a->p[1]);
		else if (s == 13) {
			AlterTableCmd *cmd = makeNode(AlterTableCmd);

			cmd->subtype = AT_SetRelOptions;
			cmd->def = (Node *) list_make1(makeDefElem(pstrdup(a->p[1]), (Node *) makeString(pstrdup(a->p[2])), -1));
			a->p[0] = lappend(a->p[0], cmd);
		} else if (s == 15)
			*(SiftMetaPeek *) a->p[1] = sift_meta_peek_format(a->p[0]);
		else if (s == 16) {
			Relation	rel = a->p[0];

			a->u[0] = a->u[2] ? sift_col_rel(rel)->stale : 0;
			a->p[1] = a->u[3] ? sift_quarantine_reason(rel) : NULL;
			a->u[1] = a->u[4] ? sift_index_out(rel, (uint32) a->u[1]) : 0;
		} else if (s == 17) {
			Relation	index = a->p[0];
			StringInfoData sp;

			initStringInfo(&sp);
			appendStringInfoString(&sp, nodeToString(RelationGetIndexPredicate(index)));
			appendStringInfoString(&sp, nodeToString(RelationGetIndexExpressions(index)));
			((const SiftDerivedOps *) a->p[1])->hash_options(index, &sp);
			for (int i = 0; i < IndexRelationGetNumberOfAttributes(index); i++)
				appendStringInfo(&sp, " %d", index->rd_index->indkey.values[i]);
			for (int i = 0; i < IndexRelationGetNumberOfKeyAttributes(index); i++)
				appendStringInfo(&sp, " %d %u", index->rd_indoption[i], index->rd_indcollation[i]);
			a->u[0] = DatumGetUInt32(hash_any((const unsigned char *) sp.data, sp.len));
		} else if (s == 18) {
			StringInfoData ps, cs;

			initStringInfo(&ps);
			initStringInfo(&cs);
			((const SiftDerivedOps *) a->p[2])->hash_options(a->p[0], &ps);
			((const SiftDerivedOps *) a->p[3])->hash_options(a->p[1], &cs);
			a->u[0] = ps.len == cs.len && memcmp(ps.data, cs.data, ps.len) == 0;
			pfree(ps.data);
			pfree(cs.data);
		} else if (s == 7)
			free_attrmap(a->p[0]);
		else if (s == 20)
			appendStringInfoString(a->p[0], a->p[1]);
		else
			a->u[0] = s == 4 ? (!((Relation) a->p[0])->rd_rel->relispartition && CompareIndexInfo(BuildIndexInfo(a->p[0]), a->p[2], ((Relation) a->p[0])->rd_indcollation, ((Relation) a->p[1])->rd_indcollation, ((Relation) a->p[0])->rd_opfamily, ((Relation) a->p[1])->rd_opfamily, a->p[3])) : s == 5 ? (uintptr_t) BuildIndexInfo(a->p[0]) : s == 6 ? (uintptr_t) build_attrmap_by_name(RelationGetDescr((Relation) a->p[0]), RelationGetDescr((Relation) a->p[1]), false) : s == 8 ? (uintptr_t) RelationGetIndexPredicate(a->p[0]) : s == 9 ? (uintptr_t) RelationGetIndexExpressions(a->p[0]) : s == 10 ? predicate_implied_by(a->p[0], a->p[1], false) : s == 12 ? (uintptr_t) nodeToString(a->p[0]) : s == 14 ? (uintptr_t) sift_f2_store_open(a->p[0]) : sift_scope_journal_managed((Oid) a->u[0]);
	} else if (op == 6) {
		if (s == 0) {
			const SiftDerivedOps *ops = a->p[0];

			if (m == 0)
				a->u[0] = ops->validate(a->p[2], a->p[3], a->u[0] != 0);
			else if (m == 1)
				a->p[4] = ops->prepare(a->p[1], a->p[2], a->p[3], a->u[0] != 0);
			else if (m == 2)
				a->p[4] = (void *) ops->base_error(a->p[1], a->p[2], a->p[3]);
			else if (m == 3)
				a->u[0] = ops->covers(a->p[2], a->p[3]);
			else if (m == 4)
				ops->prepare_build(a->p[1], a->p[2], a->p[3]);
			else
				ops->prepare_concurrent_scan(a->p[1], a->p[2]);
		} else if (s == 1) {
			if (m == 0)
				sift_progress_build(a->p[0], a->p[1], a->p[2]);
			else if (m == 1)
				sift_progress_build_end();
			else if (m == 2)
				sift_f2_progress_parts(a->p[0], a->u[0], (int) a->u[1]);
			else if (m == 3)
				sift_f2_progress_heap(a->p[0]);
			else {
				sift_f2_progress_phase((int) a->u[0]);
				SIFT_TEST_GATE(sift_test_build_gate, 8);
			}
		} else if (s == 6) {
			if (a->u[2] == 0)
				sift_col_meta_init(a->p[0], (SiftAmKind) a->u[0], a->u[1], 0, 0);
			else
				sift_col_meta_init_fork(a->p[0], (SiftAmKind) a->u[0], a->u[1], 0, 0);
		} else if (s == 7)
			*(SiftColMetaPageData *) a->p[1] = sift_col_meta_read(a->p[0]);
		else if (s == 8) {
			if (m == 0)
				sift_concurrent_validation_remember(a->p[0], a->p[1], NULL);
			else if (m == 1)
				a->u[0] = sift_concurrent_validation_start(a->p[0], a->p[1]);
			else
				sift_concurrent_validation_arm(a->p[0]);
		} else if (s == 9) {
			if (m == 1)
				sift_tbl_track_reindex_build((Oid) a->u[0], a->u[1] != 0);
			else
				a->i[2] = m == 0 ? sift_tbl_defer_derived_build((Oid) a->u[0]) : plan_create_index_workers((Oid) a->u[0], (Oid) a->u[1]);
		} else if (s == 10)
			a->u[0] = m == 0 ? sift_quarantine_skips(a->p[0], (int) a->u[0]) : sift_vacuum_defer(a->p[0], pdl_owed_refresh_cb, NULL);
		else if (s == 11)
			a->p[0] = sift_run_in_subxact(a->p[3] ? (SiftSubxactFn) a->p[3] : pdl_subxact_cb_tramp, a->p[0], a->p[1], a->u[1] ? CurrentMemoryContext : a->p[2], (int) a->u[0]);
		else if (s == 12) {
			SiftRefreshPolicy pol = *(const SiftRefreshPolicy *) a->p[1];

			if (m == 0)
				sift_f2_queue_refresh(a->p[0], (Oid) a->u[0], pol);
			else
				sift_f2_queue_refresh_wake(a->p[0], (Oid) a->u[0], pol);
		} else if (s == 14) {
			if (m == 0)
				a->u[0] = sift_catmemo_begin(&pdl_derived_deps_ring);
			else if (m == 1)
				a->u[0] = sift_catmemo_valid(&pdl_derived_deps_ring, a->u[0]);
			else if (m == 2) {
				pdl_demand_cleanup.func = pdl_reset_demand_cb;
				MemoryContextRegisterResetCallback(TopTransactionContext, &pdl_demand_cleanup);
				if (!pdl_demand_subxact_reg) {
					sift_subxact_callback(pdl_end_demand_sub_cb, NULL);
					pdl_demand_subxact_reg = true;
				}
			} else
				sift_xact_touch();
		} else if (s == 15) {
			if (m == 0)
				PushActiveSnapshot(a->p[0] ? a->p[0] : GetTransactionSnapshot());
			else
				PopActiveSnapshot();
		} else if (s == 16) {
			if (m == 0)
				a->u[0] = sift_horizon_read_guard(a->p[0]);
			else
				sift_horizon_read_unguard(a->p[0], a->u[0] != 0);
		}
	}
}

SiftStatus sift_pdl_leaf_a_op(uint32 op, SiftPdlArgs *a, SiftErrBuf *err) {
	SiftStatus	st;

	SIFT_HOST_TRY(err, st) {
		if (op <= 4)
			leaf_a_cat_rel(op, a);
		else
			leaf_a_bind_am(op, a);
	} SIFT_HOST_CATCH();
	return st;
}

/* ---- 5. Non-throwing PG struct/global/catalog queries ---- */
uint64 sift_pdl_leaf_a_query(uint32 op, const void *p0, const void *p1, int64 i0) {
	if (op == 0) {
		const Relation r = (const Relation) p0;

		return i0 == 0 ? (r ? RelationGetRelid(r) : InvalidOid) : i0 == 1 ? r->rd_rel->relam : i0 == 2 ? r->rd_rel->relkind : i0 == 3 ? r->rd_rel->relpersistence : i0 == 4 ? r->rd_rel->relispartition : i0 == 5 ? r->rd_rel->relowner : i0 == 6 ? (uintptr_t) RelationGetRelationName(r) : i0 == 7 ? (uintptr_t) r->rd_options : i0 == 8 ? r->rd_locator.relNumber : i0 == 9 ? r->rd_locator.spcOid : i0 == 10 ? r->rd_locator.dbOid : i0 == 11 ? (r->rd_index ? r->rd_index->indrelid : InvalidOid) : i0 == 12 ? (r->rd_index ? ((r->rd_index->indisvalid ? 1U : 0U) | (r->rd_index->indisready ? 2U : 0U) | (r->rd_index->indisunique ? 4U : 0U) | (r->rd_index->indcheckxmin ? 8U : 0U)) : 0) : i0 == 13 ? RelationGetDescr(r)->natts : i0 == 14 ? IndexRelationGetNumberOfAttributes(r) : i0 == 15 ? IndexRelationGetNumberOfKeyAttributes(r) : i0 == 16 ? (uintptr_t) r->rd_index->indkey.values : i0 == 17 ? (uintptr_t) r->rd_indoption : i0 == 18 ? (uintptr_t) r->rd_indcollation : i0 == 19 ? (uintptr_t) r->rd_opfamily : i0 == 20 ? (uintptr_t) r->rd_opcintype : i0 == 21 ? RelationGetNumberOfBlocks(r) : i0 == 22 ? (uintptr_t) TupleDescAttr(RelationGetDescr(r), (int) (uintptr_t) p1)->attname.data : i0 == 23 ? TupleDescAttr(RelationGetDescr(r), (int) (uintptr_t) p1)->atttypid : i0 == 24 ? TupleDescAttr(RelationGetDescr(r), (int) (uintptr_t) p1)->attnotnull : i0 == 25 ? (uint64) (int64) RelationGetParallelWorkers(r, -1) : i0 == 26 ? RELATION_IS_LOCAL(r) : (uintptr_t) r->rd_indextuple;
	}
	if (op == 1) {
		uint64		sc = 0;

		if (i0 <= 4) {
			const SiftCatalog *c = sift_catalog();

			return i0 == 0 ? c->proj_am : i0 == 1 ? c->preagg_am : i0 == 2 ? c->scope_am : i0 == 3 ? c->col_am : c->tbl_am;
		}
		memcpy(&sc, &sift_derived_refresh_scale_factor, 8);
		return i0 == 5 ? (uintptr_t) &sift_proj_derived_ops : i0 == 6 ? (uintptr_t) &sift_preagg_derived_ops : i0 == 7 ? (uintptr_t) &sift_scope_derived_ops : i0 == 8 ? MyDatabaseId : i0 == 9 ? IsInParallelMode() : i0 == 10 ? IsParallelWorker() : i0 == 11 ? (uint64) (int64) ParallelWorkerNumber : i0 == 12 ? (uintptr_t) CurrentMemoryContext : i0 == 13 ? SharedInvalidMessageCounter : i0 == 14 ? GetCurrentCommandId(false) : i0 == 15 ? GetCurrentSubTransactionId() : i0 == 16 ? pgWalUsage.wal_bytes : i0 == 17 ? (uint64) (int64) sift_derived_refresh_threshold : i0 == 18 ? sc : i0 == 19 ? (uint64) (int64) sift_derived_refresh_delay : i0 == 20 ? sift_async_maintenance : i0 == 21 ? ((AmAutoVacuumWorkerProcess() ? 1U : 0U) | (!IsUnderPostmaster ? 2U : 0U) | (RecoveryInProgress() ? 4U : 0U) | (IsSubTransaction() ? 8U : 0U) | (sift_worker_paced() ? 16U : 0U) | (sift_maint_async_enabled() ? 32U : 0U) | (sift_worker_in_queue() ? 64U : 0U) | (IsTransactionState() ? 128U : 0U)) : i0 == 22 ? (uint64) (int64) max_parallel_workers : i0 == 23 ? (uint64) (int64) max_parallel_maintenance_workers : i0 == 24 ? sift_limit(preagg_dims, SIFT_PREAGG_MAX_DIMS) : i0 == 25 ? sift_limit(preagg_meas, SIFT_PREAGG_MAX_MEAS) : i0 == 26 ? sift_limit(preagg_rleaves, SIFT_PREAGG_MAX_RLEAVES) : sift_limit(preagg_off_max, SIFT_PREAGG_MAX_OFF);
	}
	if (op == 2) {
		uint64	   *o = (uint64 *) p1;

		if (i0 == 7) {
			((IndexInfo *) p0)->ii_Concurrent = true;
			((IndexInfo *) p0)->ii_ParallelWorkers = (int) (uintptr_t) p1;
		} else if (i0 == 8) {
			const IndexVacuumInfo *vi = p0;

			memcpy(o, (uint64[3]) {(uintptr_t) vi->index, (uintptr_t) vi->heaprel, (vi->report_progress ? 1U : 0U) | (vi->analyze_only ? 2U : 0U)}, 24);
		} else if (i0 == 9) {
			IndexBulkDeleteResult *st = (IndexBulkDeleteResult *) p0;

			st->num_pages = (BlockNumber) o[0];
			st->num_index_tuples = (double) o[1];
			st->estimated_count = true;
		} else if (i0 == 10) {
			((IndexBuildResult *) p0)->heap_tuples = -1.0;
			((IndexBuildResult *) p0)->index_tuples = (double) (uintptr_t) p1;
		} else if (i0 == 11) {
			const Node *n = p0;

			if (IsA(n, CreateStmt) && ((const CreateStmt *) n)->partbound != NULL) {
				o[0] = (uintptr_t) ((const CreateStmt *) n)->relation;
				return 1;
			}
			if (IsA(n, AlterTableStmt)) {
				const AlterTableStmt *al = (const AlterTableStmt *) n;

				memcpy(o, (uint64[3]) {(uintptr_t) al->cmds, (uintptr_t) al->relation, al->objtype == OBJECT_INDEX}, 24);
				return 2;
			}
			return 0;
		} else if (i0 == 12) {
			const AlterTableCmd *c = p0;

			if (c->subtype == AT_AttachPartition || c->subtype == AT_DetachPartition || c->subtype == AT_DetachPartitionFinalize) {
				o[0] = (uintptr_t) castNode(PartitionCmd, c->def)->name;
				return c->subtype == AT_AttachPartition ? 1 : 2;
			}
			return 0;
		} else if (i0 == 15) {
			const SiftParLeader *l = p0;

			memcpy(o, (uint64[5]) {(uintptr_t) l->shared, (uintptr_t) l->parts, (uintptr_t) l->pcxt, (uintptr_t) (l->pcxt ? l->pcxt->seg : NULL), l->pcxt ? (uint64) l->pcxt->nworkers_launched : 0}, 40);
		} else if (i0 == 16) {
			const SiftParWorker *w = p0;

			memcpy(o, (uint64[6]) {(uintptr_t) w->shared, (uintptr_t) w->parts, (uintptr_t) w->heap, (uintptr_t) w->index, (uintptr_t) w->snapshot, w->restored}, 48);
		} else if (i0 == 17) {
			((SiftParWorker *) p0)->heaplock = AccessShareLock;
			((SiftParWorker *) p0)->heap = (Relation) p1;
		} else
			return i0 == 0 ? list_length((const List *) p0) : i0 == 1 ? list_nth_oid((const List *) p0, (int) (uintptr_t) p1) : i0 == 2 ? (uintptr_t) list_nth((const List *) p0, (int) (uintptr_t) p1) : i0 == 3 ? (uint64) (int64) bms_next_member((const Bitmapset *) p0, (int) (uintptr_t) p1) : i0 == 4 ? bms_is_member((int) (uintptr_t) p1, (const Bitmapset *) p0) : i0 == 5 ? ((const IndexInfo *) p0)->ii_Concurrent : i0 == 6 ? (uint64) (int64) ((const IndexInfo *) p0)->ii_ParallelWorkers : i0 == 13 ? ((const ErrorData *) p0)->sqlerrcode : i0 == 14 ? ((const StatusRow *) p0)->check_derived_lag : i0 == 18 ? (uint64) (int64) ((const SiftF2Store *) p0)->natts : i0 == 19 ? (uintptr_t) ((const SiftF2Store *) p0)->att_first : i0 == 20 ? (uint64) (int64) ((const SiftF2Store *) p0)->ncols : i0 == 21 ? (uint64) (int64) ((const SiftF2Store *) p0)->nkey : i0 == 22 ? (uintptr_t) ((const SiftF2Store *) p0)->spec.sort_flags : i0 == 23 ? (uintptr_t) ((const SiftF2Store *) p0)->key_cols : i0 == 24 ? ((const SiftF2Store *) p0)->schema_hash : i0 == 25 ? (uintptr_t) ((const SiftF2Store *) p0)->schema : sizeof(SiftParWorker);
		return 0;
	}
	return 0;
}
