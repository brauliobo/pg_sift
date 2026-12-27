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
#include "col/f2/derived/derived.h"
#include "col/f2/derived/ledger_dir_int.h"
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
#include "core/dispatch.h"
#include "core/errctx.h"
#include "core/f2/chain_io.h"
#include "core/f2/fsm/release_guard.h"
#include "core/f2/meta.h"
#include "core/f2/progress.h"
#include "core/horizon.h"
#include "core/inspect.h"
#include "core/limits.h"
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
#include "core/subxact.h"
#include "core/worker.h"
#include "host_pg/ffi_pg.h"
#include "table/utility/build.h"
#include "table/utility/validate.h"


static SiftCatMemo pdl_derived_deps_ring = SIFT_CATMEMO_SYSCACHES(RELOID, INDEXRELID);
static MemoryContextCallback pdl_demand_cleanup;
static bool pdl_demand_subxact_reg = false;

/* ---- Rust entrypoints invoked by C trampolines ---- */
extern bool sift_preagg_reuse_part(Relation index, const SiftDerivedSourcePart *source, const SiftDerivedRecord *old);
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

#define PG_LEAF(signature, ...) \
    extern signature; signature { SiftStatus status; SIFT_HOST_TRY(error, status) { __VA_ARGS__ } SIFT_HOST_CATCH(); return status; }
PG_LEAF(SiftStatus sift_pdl_pg_build_reloptions(void *p1, uint64 u0, uint64 u1, uint64 u2, uint64 u3, uint64 u4, void **out_p0, SiftErrBuf *error), (*out_p0) = build_reloptions((Datum) u0, u1 != 0, (relopt_kind) u2, (int) u3, p1, (int) u4);)
PG_LEAF(SiftStatus sift_pdl_pg_add_reloption_kind(uint64 *out_u0, SiftErrBuf *error), static relopt_enum_elt_def pop[] = {{"sync", 0}, {"async", 1}, {NULL, 0}};
	static relopt_enum_elt_def ref[] = {{"async", SIFT_DERIVED_ASYNC}, {"vacuum", SIFT_DERIVED_VACUUM}, {"manual", SIFT_DERIVED_MANUAL}, {NULL, 0}};
	relopt_kind k = add_reloption_kind(); sift_maint_register_options(k);
	add_int_reloption(k, "refresh_delay", "Refresh delay in ms", -1, -1, INT_MAX, ShareUpdateExclusiveLock);
	add_int_reloption(k, "refresh_threshold", "Minimum dirty rows", -1, -1, INT_MAX, ShareUpdateExclusiveLock);
	add_real_reloption(k, "refresh_scale_factor", "Live row fraction", -1, -1, 1, ShareUpdateExclusiveLock);
	add_string_reloption(k, "base", "Covering columnar base index", "auto", sift_rs_pdl_validate_base, ShareUpdateExclusiveLock);
	add_enum_reloption(k, "populate", "Initial population policy", pop, 0, NULL, ShareUpdateExclusiveLock);
	add_enum_reloption(k, "refresh", "Refresh policy", ref, SIFT_DERIVED_ASYNC, NULL, ShareUpdateExclusiveLock); (*out_u0) = (uint64) k;)
PG_LEAF(SiftStatus sift_pdl_pg_ereport(int64 i1, void *p0, void *p1, void *p2, uint64 u0, SiftErrBuf *error), ereport((int) i1, (errcode((int) u0), errmsg("%s", (const char *) p0), p1 ? errdetail("%s", (const char *) p1) : 0, p2 ? errhint("%s", (const char *) p2) : 0));)
PG_LEAF(SiftStatus sift_pdl_pg_corrupt(void *p0, void *p1, SiftErrBuf *error), SIFT_CORRUPT((Relation) p0, "%s", (const char *) p1);)
PG_LEAF(SiftStatus sift_pdl_pg_seg_corrupt(void *p0, void *p1, uint64 u0, SiftErrBuf *error), SIFT_SEG_CORRUPT((Relation) p0, u0, "%s", (const char *) p1);)
PG_LEAF(SiftStatus sift_pdl_pg_fail_corrupt(void *p0, SiftErrBuf *error), SIFT_FAIL_CORRUPT("%s", (const char *) p0);)
PG_LEAF(SiftStatus sift_pdl_pg_aclcheck_error(void *p0, SiftErrBuf *error), aclcheck_error(ACLCHECK_NO_PRIV, OBJECT_TABLE, (const char *) p0);)
PG_LEAF(SiftStatus sift_pdl_pg_error_rethrow(void *p0, SiftErrBuf *error), sift_error_rethrow(p0);)
PG_LEAF(SiftStatus sift_pdl_pg_subxact_rethrow(void *p0, SiftErrBuf *error), sift_subxact_rethrow(p0);)
PG_LEAF(SiftStatus sift_pdl_pg_subxact_warn_free(void *p0, void *p1, SiftErrBuf *error), sift_subxact_warn_free(p0, "%s", (const char *) p1);)
PG_LEAF(SiftStatus sift_pdl_pg_free_error_data(void *p0, SiftErrBuf *error), FreeErrorData(p0);)
PG_LEAF(SiftStatus sift_pdl_pg_check_for_interrupts(SiftErrBuf *error), CHECK_FOR_INTERRUPTS();)
PG_LEAF(SiftStatus sift_pdl_pg_check_stack_depth(SiftErrBuf *error), check_stack_depth();)
PG_LEAF(SiftStatus sift_pdl_pg_table_open(uint64 u0, uint64 u1, uint64 u2, void **out_p0, SiftErrBuf *error), Oid			oid = u2 ? sift_rel_must_exist((Oid) u0) : (Oid) u0; LOCKMODE	lk = (LOCKMODE) u1; (*out_p0) = (void *) table_open(oid, lk);)
PG_LEAF(SiftStatus sift_pdl_pg_table_close(void *p0, uint64 u0, SiftErrBuf *error), table_close(p0, (LOCKMODE) u0);)
PG_LEAF(SiftStatus sift_pdl_pg_index_open(uint64 u0, uint64 u1, uint64 u2, void **out_p0, SiftErrBuf *error), Oid			oid = u2 ? sift_rel_must_exist((Oid) u0) : (Oid) u0; LOCKMODE	lk = (LOCKMODE) u1; (*out_p0) = (void *) index_open(oid, lk);)
PG_LEAF(SiftStatus sift_pdl_pg_index_close(void *p0, uint64 u0, SiftErrBuf *error), index_close(p0, (LOCKMODE) u0);)
PG_LEAF(SiftStatus sift_pdl_pg_relation_open(uint64 u0, uint64 u1, uint64 u2, void **out_p0, SiftErrBuf *error), Oid			oid = u2 ? sift_rel_must_exist((Oid) u0) : (Oid) u0; LOCKMODE	lk = (LOCKMODE) u1; (*out_p0) = (void *) relation_open(oid, lk);)
PG_LEAF(SiftStatus sift_pdl_pg_relation_close(void *p0, uint64 u0, SiftErrBuf *error), relation_close(p0, (LOCKMODE) u0);)
PG_LEAF(SiftStatus sift_pdl_pg_try_relation_open(uint64 u0, uint64 u1, void **out_p0, SiftErrBuf *error), LOCKMODE	lk = (LOCKMODE) u1; (*out_p0) = (void *) try_relation_open((Oid) u0, lk);)
PG_LEAF(SiftStatus sift_pdl_pg_try_index_open(uint64 u0, uint64 u1, void **out_p0, SiftErrBuf *error), LOCKMODE	lk = (LOCKMODE) u1; (*out_p0) = (void *) try_index_open((Oid) u0, lk);)
PG_LEAF(SiftStatus sift_pdl_pg_try_table_open(uint64 u0, uint64 u1, void **out_p0, SiftErrBuf *error), LOCKMODE	lk = (LOCKMODE) u1; (*out_p0) = (void *) try_table_open((Oid) u0, lk);)
PG_LEAF(SiftStatus sift_pdl_pg_try_index_open_nowait(uint64 u0, uint64 u1, void **out_p0, SiftErrBuf *error), LOCKMODE	lk = (LOCKMODE) u1; (*out_p0) = (void *) sift_try_index_open_nowait((Oid) u0, lk, NULL);)
PG_LEAF(SiftStatus sift_pdl_pg_conditional_lock_relation_oid(uint64 u0, uint64 u1, uint64 *out_u0, SiftErrBuf *error), *out_u0 = u0; LOCKMODE	lk = (LOCKMODE) u1; (*out_u0) = ConditionalLockRelationOid((Oid) (*out_u0), lk);)
PG_LEAF(SiftStatus sift_pdl_pg_unlock_relation_oid(uint64 u0, uint64 u1, SiftErrBuf *error), LOCKMODE	lk = (LOCKMODE) u1; UnlockRelationOid((Oid) u0, lk);)
PG_LEAF(SiftStatus sift_pdl_pg_lock_relation_oid(uint64 u0, uint64 u1, SiftErrBuf *error), LOCKMODE	lk = (LOCKMODE) u1; LockRelationOid((Oid) u0, lk);)
PG_LEAF(SiftStatus sift_pdl_pg_lock_relation(void *p0, uint64 u0, SiftErrBuf *error), LockRelation(p0, (LOCKMODE) u0);)
PG_LEAF(SiftStatus sift_pdl_pg_conditional_lock_relation(void *p0, uint64 u0, uint64 *out_u0, SiftErrBuf *error), (*out_u0) = ConditionalLockRelation(p0, (LOCKMODE) u0);)
PG_LEAF(SiftStatus sift_pdl_pg_cache_invalidate_relcache(void *p0, SiftErrBuf *error), { CacheInvalidateRelcache(p0); AcceptInvalidationMessages(); })
PG_LEAF(SiftStatus sift_pdl_pg_relation_get_index_list(void *p0, void **out, SiftErrBuf *error), *out = RelationGetIndexList(p0);)
PG_LEAF(SiftStatus sift_pdl_pg_index_get_relation(uint64 u0, uint64 u1, uint64 *out_u0, SiftErrBuf *error), (*out_u0) = IndexGetRelation((Oid) u0, u1 != 0);)
PG_LEAF(SiftStatus sift_pdl_pg_relid_relam(uint64 u0, uint64 *out_u0, SiftErrBuf *error), (*out_u0) = sift_relid_relam((Oid) u0);)
PG_LEAF(SiftStatus sift_pdl_pg_rel_name(uint64 u0, void **out, SiftErrBuf *error), *out = sift_rel_name((Oid) u0);)
PG_LEAF(SiftStatus sift_pdl_pg_get_rel_namespace(uint64 u0, uint64 *out_u0, SiftErrBuf *error), (*out_u0) = get_rel_namespace((Oid) u0);)
PG_LEAF(SiftStatus sift_pdl_pg_namespace_name(uint64 u0, void **out, SiftErrBuf *error), *out = sift_namespace_name((Oid) u0);)
PG_LEAF(SiftStatus sift_pdl_pg_get_rel_name(uint64 u0, const char **out, SiftErrBuf *error), *out = get_rel_name((Oid) u0);)
PG_LEAF(SiftStatus sift_pdl_pg_get_rel_relispartition(uint64 u0, uint64 *out_u0, SiftErrBuf *error), (*out_u0) = get_rel_relispartition((Oid) u0);)
PG_LEAF(SiftStatus sift_pdl_pg_get_partition_ancestors(uint64 u0, void **out, SiftErrBuf *error), *out = get_partition_ancestors((Oid) u0);)
PG_LEAF(SiftStatus sift_pdl_pg_get_partition_parent(uint64 u0, uint64 u1, uint64 *out_u0, SiftErrBuf *error), (*out_u0) = get_partition_parent((Oid) u0, u1 != 0);)
PG_LEAF(SiftStatus sift_pdl_pg_find_inheritance_children(uint64 u0, uint64 u1, void **out, SiftErrBuf *error), *out = find_inheritance_children((Oid) u0, (LOCKMODE) u1);)
PG_LEAF(SiftStatus sift_pdl_pg_range_var_get_relid(void *p0, uint64 u1, uint64 u2, uint64 *out_u0, SiftErrBuf *error), (*out_u0) = RangeVarGetRelid(p0, (LOCKMODE) u1, u2 != 0);)
PG_LEAF(SiftStatus sift_pdl_pg_get_namespace_oid(void *p0, uint64 u1, uint64 *out_u0, SiftErrBuf *error), (*out_u0) = get_namespace_oid(p0, u1 != 0);)
PG_LEAF(SiftStatus sift_pdl_pg_get_relname_relid(void *p0, uint64 u1, uint64 *out_u0, SiftErrBuf *error), (*out_u0) = get_relname_relid(p0, (Oid) u1);)
PG_LEAF(SiftStatus sift_pdl_pg_quote_qualified_identifier(void *p0, void *p1, void **out, SiftErrBuf *error), *out = quote_qualified_identifier(p0, p1);)
PG_LEAF(SiftStatus sift_pdl_pg_quote_identifier(void *p0, const char **out, SiftErrBuf *error), *out = quote_identifier(p0);)
PG_LEAF(SiftStatus sift_pdl_pg_index_ident(void *p0, const char **out, SiftErrBuf *error), *out = sift_index_ident(p0);)
PG_LEAF(SiftStatus sift_pdl_pg_col_set_option(void *p0, void *p1, void *p2, SiftErrBuf *error), sift_col_set_option(p0, p1, p2);)
PG_LEAF(SiftStatus sift_pdl_pg_split_identifier_string(void *p0, uint64 u0, void **out_p1, uint64 *out_u0, SiftErrBuf *error), (*out_u0) = SplitIdentifierString(pstrdup(p0), (char) u0, (List **) &(*out_p1));)
PG_LEAF(SiftStatus sift_pdl_pg_get_am_name(uint64 u0, void **out, SiftErrBuf *error), *out = get_am_name((Oid) u0);)
PG_LEAF(SiftStatus sift_pdl_pg_find_base(void *p0, uint64 u0, uint64 *out_u0, SiftErrBuf *error), *out_u0 = u0; Relation	heap = p0, deps = table_open(DependRelationId, AccessShareLock);
	Oid			indexoid = (Oid) (*out_u0), col_am = sift_catalog()->col_am, base = InvalidOid; List	   *hidx = RelationGetIndexList(heap); ScanKeyData key[2];
	SysScanDesc sc; HeapTuple	tup; ScanKeyInit(&key[0], Anum_pg_depend_classid, BTEqualStrategyNumber, F_OIDEQ, ObjectIdGetDatum(RelationRelationId));
	ScanKeyInit(&key[1], Anum_pg_depend_objid, BTEqualStrategyNumber, F_OIDEQ, ObjectIdGetDatum(indexoid));
	sc = systable_beginscan(deps, DependDependerIndexId, true, NULL, 2, key); while (HeapTupleIsValid(tup = systable_getnext(sc))) {
	const Form_pg_depend d = (Form_pg_depend) GETSTRUCT(tup);
	if (d->deptype == DEPENDENCY_NORMAL && d->objsubid == 0 && d->refclassid == RelationRelationId && d->refobjsubid == 0 && d->refobjid != indexoid && list_member_oid(hidx, d->refobjid) && sift_relid_relam(d->refobjid) == col_am) {
	base = d->refobjid; break; } } systable_endscan(sc); table_close(deps, AccessShareLock); list_free(hidx); (*out_u0) = base;)
PG_LEAF(SiftStatus sift_pdl_pg_base_dependencies(uint64 u0, uint64 u1, uint64 u2, SiftErrBuf *error), ObjectAddress from, to; if (OidIsValid((Oid) u1)) sift_undepend(RelationRelationId, (Oid) u0, DEPENDENCY_NORMAL, RelationRelationId, (Oid) u1);
	ObjectAddressSet(from, RelationRelationId, (Oid) u0); ObjectAddressSet(to, RelationRelationId, (Oid) u2); sift_depend(&from, &to, DEPENDENCY_NORMAL);)
PG_LEAF(SiftStatus sift_pdl_pg_update_options(void *p0, void *p1, SiftErrBuf *error), Relation	index = p0, cat = table_open(RelationRelationId, RowExclusiveLock); Oid			oid = RelationGetRelid(index);
	HeapTuple	old = SearchSysCacheLocked1(RELOID, ObjectIdGetDatum(oid)), tup;
	bool		isnull = false, nulls[Natts_pg_class] = {0}, repl[Natts_pg_class] = {0}; Datum		opts, vals[Natts_pg_class] = {0}; if (!HeapTupleIsValid(old))
	sift_rel_missing(oid); opts = SysCacheGetAttr(RELOID, old, Anum_pg_class_reloptions, &isnull); opts = isnull ? (Datum) 0 : opts;
	foreach_node(AlterTableCmd, cmd, (const List *) p1)
	opts = transformRelOptions(opts, (List *) cmd->def, NULL, NULL, false, cmd->subtype == AT_ResetRelOptions);
	(void) index_reloptions(index->rd_indam->amoptions, opts, true); vals[Anum_pg_class_reloptions - 1] = opts;
	nulls[Anum_pg_class_reloptions - 1] = opts == (Datum) 0; repl[Anum_pg_class_reloptions - 1] = true;
	tup = heap_modify_tuple(old, RelationGetDescr(cat), vals, nulls, repl); sift_cat_update(cat, tup);
	UnlockTuple(cat, &old->t_self, InplaceUpdateTupleLock); InvokeObjectPostAlterHook(RelationRelationId, oid, 0); heap_freetuple(tup);
	ReleaseSysCache(old); table_close(cat, RowExclusiveLock); CommandCounterIncrement();)
PG_LEAF(SiftStatus sift_pdl_pg_attach_partition(void *p0, SiftErrBuf *error), SIFT_INVARIANT(SPI_connect() == SPI_OK_CONNECT, "connect for base index attachment");
	SIFT_INVARIANT(SPI_execute(p0, false, 0) == SPI_OK_UTILITY, "attach the partition of the base index");
	SIFT_INVARIANT(SPI_finish() == SPI_OK_FINISH, "finish base index attachment");)
PG_LEAF(SiftStatus sift_pdl_pg_compare_index_info(void *p0, void *p1, void *p2, void *p3, uint64 *out_u0, SiftErrBuf *error), (*out_u0) = (!((Relation) p0)->rd_rel->relispartition && CompareIndexInfo(BuildIndexInfo(p0), p2, ((Relation) p0)->rd_indcollation, ((Relation) p1)->rd_indcollation, ((Relation) p0)->rd_opfamily, ((Relation) p1)->rd_opfamily, p3));)
PG_LEAF(SiftStatus sift_pdl_pg_build_index_info(void *p0, void **out, SiftErrBuf *error), *out = BuildIndexInfo(p0);)
PG_LEAF(SiftStatus sift_pdl_pg_build_attrmap_by_name(void *p0, void *p1, void **out, SiftErrBuf *error), *out = build_attrmap_by_name(RelationGetDescr((Relation) p0), RelationGetDescr((Relation) p1), false);)
PG_LEAF(SiftStatus sift_pdl_pg_free_attrmap(void *p0, SiftErrBuf *error), free_attrmap(p0);)
PG_LEAF(SiftStatus sift_pdl_pg_relation_get_index_predicate(void *p0, void **out, SiftErrBuf *error), *out = RelationGetIndexPredicate(p0);)
PG_LEAF(SiftStatus sift_pdl_pg_relation_get_index_expressions(void *p0, void **out, SiftErrBuf *error), *out = RelationGetIndexExpressions(p0);)
PG_LEAF(SiftStatus sift_pdl_pg_predicate_implied_by(void *p0, void *p1, uint64 *out_u0, SiftErrBuf *error), (*out_u0) = predicate_implied_by(p0, p1, false);)
PG_LEAF(SiftStatus sift_pdl_pg_pull_varattnos(Node *node, Bitmapset *attrs, Bitmapset **out, SiftErrBuf *error), *out = attrs; pull_varattnos(node, 1, out);)
PG_LEAF(SiftStatus sift_pdl_pg_node_to_string(void *p0, char **out, SiftErrBuf *error), *out = nodeToString(p0);)
PG_LEAF(SiftStatus sift_pdl_pg_make_options(void *p0, void *p1, void *p2, void **out_p0, SiftErrBuf *error), *out_p0 = p0; AlterTableCmd *cmd = makeNode(AlterTableCmd); cmd->subtype = AT_SetRelOptions;
	cmd->def = (Node *) list_make1(makeDefElem(pstrdup(p1), (Node *) makeString(pstrdup(p2)), -1)); (*out_p0) = lappend((*out_p0), cmd);)
PG_LEAF(SiftStatus sift_pdl_pg_f2_store_open(void *p0, void **out, SiftErrBuf *error), *out = sift_f2_store_open(p0);)
PG_LEAF(SiftStatus sift_pdl_pg_meta_peek_format(void *p0, void *p1, SiftErrBuf *error), *(SiftMetaPeek *) p1 = sift_meta_peek_format(p0);)
PG_LEAF(SiftStatus sift_pdl_pg_col_rel(void *p0, uint64 u1, uint64 u2, uint64 u3, uint64 u4, void **out_p1, uint64 *out_u0, uint64 *out_u1, SiftErrBuf *error), *out_u1 = u1; Relation	rel = p0; (*out_u0) = u2 ? sift_col_rel(rel)->stale : 0; (*out_p1) = u3 ? sift_quarantine_reason(rel) : NULL;
	(*out_u1) = u4 ? sift_index_out(rel, (uint32) (*out_u1)) : 0;)
PG_LEAF(SiftStatus sift_pdl_pg_describe_columns(void *p0, void *p1, uint64 *out_u0, SiftErrBuf *error), Relation	index = p0; StringInfoData sp; initStringInfo(&sp); appendStringInfoString(&sp, nodeToString(RelationGetIndexPredicate(index)));
	appendStringInfoString(&sp, nodeToString(RelationGetIndexExpressions(index))); ((const SiftDerivedOps *) p1)->hash_options(index, &sp);
	for (int i = 0; i < IndexRelationGetNumberOfAttributes(index); i++) appendStringInfo(&sp, " %d", index->rd_index->indkey.values[i]);
	for (int i = 0; i < IndexRelationGetNumberOfKeyAttributes(index); i++)
	appendStringInfo(&sp, " %d %u", index->rd_indoption[i], index->rd_indcollation[i]);
	(*out_u0) = DatumGetUInt32(hash_any((const unsigned char *) sp.data, sp.len));)
PG_LEAF(SiftStatus sift_pdl_pg_describe_keys(void *p0, void *p1, void *p2, void *p3, uint64 *out_u0, SiftErrBuf *error), StringInfoData ps, cs; initStringInfo(&ps); initStringInfo(&cs); ((const SiftDerivedOps *) p2)->hash_options(p0, &ps);
	((const SiftDerivedOps *) p3)->hash_options(p1, &cs); (*out_u0) = ps.len == cs.len && memcmp(ps.data, cs.data, ps.len) == 0; pfree(ps.data);
	pfree(cs.data);)
PG_LEAF(SiftStatus sift_pdl_pg_scope_journal_managed(uint64 u0, uint64 *out_u0, SiftErrBuf *error), (*out_u0) = sift_scope_journal_managed((Oid) u0);)
PG_LEAF(SiftStatus sift_pdl_pg_append_string_info_string(void *p0, void *p1, SiftErrBuf *error), appendStringInfoString(p0, p1);)
PG_LEAF(SiftStatus sift_pdl_pg_validate(void *p0, void *p2, void *p3, uint64 u0, uint64 *out_u0, SiftErrBuf *error), *out_u0 = u0; const SiftDerivedOps *ops = p0; (*out_u0) = ops->validate(p2, p3, (*out_u0) != 0);)
PG_LEAF(SiftStatus sift_pdl_pg_prepare(void *p0, void *p1, void *p2, void *p3, uint64 u0, void **out_p4, SiftErrBuf *error), const SiftDerivedOps *ops = p0; (*out_p4) = ops->prepare(p1, p2, p3, u0 != 0);)
PG_LEAF(SiftStatus sift_pdl_pg_base_error(void *p0, void *p1, void *p2, void *p3, void **out_p4, SiftErrBuf *error), const SiftDerivedOps *ops = p0; (*out_p4) = (void *) ops->base_error(p1, p2, p3);)
PG_LEAF(SiftStatus sift_pdl_pg_covers(void *p0, void *p2, void *p3, uint64 *out_u0, SiftErrBuf *error), const SiftDerivedOps *ops = p0; (*out_u0) = ops->covers(p2, p3);)
PG_LEAF(SiftStatus sift_pdl_pg_prepare_build(void *p0, void *p1, void *p2, void *p3, SiftErrBuf *error), const SiftDerivedOps *ops = p0; ops->prepare_build(p1, p2, p3);)
PG_LEAF(SiftStatus sift_pdl_pg_prepare_concurrent_scan(void *p0, void *p1, void *p2, SiftErrBuf *error), const SiftDerivedOps *ops = p0; ops->prepare_concurrent_scan(p1, p2);)
PG_LEAF(SiftStatus sift_pdl_pg_progress_build(void *p0, void *p1, void *p2, SiftErrBuf *error), sift_progress_build(p0, p1, p2);)
PG_LEAF(SiftStatus sift_pdl_pg_progress_build_end(SiftErrBuf *error), sift_progress_build_end();)
PG_LEAF(SiftStatus sift_pdl_pg_f2_progress_parts(void *p0, uint64 u0, uint64 u1, SiftErrBuf *error), sift_f2_progress_parts(p0, u0, (int) u1);)
PG_LEAF(SiftStatus sift_pdl_pg_f2_progress_heap(void *p0, SiftErrBuf *error), sift_f2_progress_heap(p0);)
PG_LEAF(SiftStatus sift_pdl_pg_f2_progress_phase(uint64 u0, SiftErrBuf *error), sift_f2_progress_phase((int) u0); SIFT_TEST_GATE(sift_test_build_gate, 8);)
PG_LEAF(SiftStatus sift_pdl_pg_col_meta_init(void *p0, uint64 u0, uint64 u1, uint64 u2, SiftErrBuf *error), if (u2 == 0) sift_col_meta_init(p0, (SiftAmKind) u0, u1, 0, 0); else sift_col_meta_init_fork(p0, (SiftAmKind) u0, u1, 0, 0);)
PG_LEAF(SiftStatus sift_pdl_pg_col_meta_read(void *p0, void *p1, SiftErrBuf *error), *(SiftColMetaPageData *) p1 = sift_col_meta_read(p0);)
PG_LEAF(SiftStatus sift_pdl_pg_concurrent_validation_remember(void *p0, void *p1, SiftErrBuf *error), sift_concurrent_validation_remember(p0, p1, NULL);)
PG_LEAF(SiftStatus sift_pdl_pg_concurrent_validation_start(void *p0, void *p1, uint64 *out_u0, SiftErrBuf *error), (*out_u0) = sift_concurrent_validation_start(p0, p1);)
PG_LEAF(SiftStatus sift_pdl_pg_concurrent_validation_arm(void *p0, SiftErrBuf *error), sift_concurrent_validation_arm(p0);)
PG_LEAF(SiftStatus sift_pdl_pg_tbl_defer_derived_build(uint64 u0, int64 *out_i2, SiftErrBuf *error), (*out_i2) = sift_tbl_defer_derived_build((Oid) u0);)
PG_LEAF(SiftStatus sift_pdl_pg_tbl_track_reindex_build(uint64 u0, uint64 u1, SiftErrBuf *error), sift_tbl_track_reindex_build((Oid) u0, u1 != 0);)
PG_LEAF(SiftStatus sift_pdl_pg_plan_create_index_workers(uint64 u0, uint64 u1, int64 *out_i2, SiftErrBuf *error), (*out_i2) = plan_create_index_workers((Oid) u0, (Oid) u1);)
PG_LEAF(SiftStatus sift_pdl_pg_quarantine_skips(void *p0, uint64 u0, uint64 *out_u0, SiftErrBuf *error), (*out_u0) = sift_quarantine_skips(p0, (int) u0);)
PG_LEAF(SiftStatus sift_pdl_pg_vacuum_defer(void *p0, uint64 *out_u0, SiftErrBuf *error), (*out_u0) = sift_vacuum_defer(p0, pdl_owed_refresh_cb, NULL);)
PG_LEAF(SiftStatus sift_pdl_pg_run_in_subxact(void *p0, void *p1, void *p2, void *p3, uint64 u0, uint64 u1, void **out_p0, SiftErrBuf *error), (*out_p0) = sift_run_in_subxact(p3 ? (SiftSubxactFn) p3 : pdl_subxact_cb_tramp, p0, p1, u1 ? CurrentMemoryContext : p2, (int) u0);)
PG_LEAF(SiftStatus sift_pdl_pg_f2_queue_refresh(void *p0, void *p1, uint64 u0, SiftErrBuf *error), SiftRefreshPolicy pol = *(const SiftRefreshPolicy *) p1; sift_f2_queue_refresh(p0, (Oid) u0, pol);)
PG_LEAF(SiftStatus sift_pdl_pg_f2_queue_refresh_wake(void *p0, void *p1, uint64 u0, SiftErrBuf *error), SiftRefreshPolicy pol = *(const SiftRefreshPolicy *) p1; sift_f2_queue_refresh_wake(p0, (Oid) u0, pol);)
PG_LEAF(SiftStatus sift_pdl_pg_catmemo_begin(uint64 *out_u0, SiftErrBuf *error), (*out_u0) = sift_catmemo_begin(&pdl_derived_deps_ring);)
extern uint64 sift_pdl_pg_catmemo_valid(uint64 u0);
uint64 sift_pdl_pg_catmemo_valid(uint64 u0) { return sift_catmemo_valid(&pdl_derived_deps_ring, u0); }
PG_LEAF(SiftStatus sift_pdl_pg_register_demand_cleanup(SiftErrBuf *error), pdl_demand_cleanup.func = pdl_reset_demand_cb; MemoryContextRegisterResetCallback(TopTransactionContext, &pdl_demand_cleanup);
	if (!pdl_demand_subxact_reg) { sift_subxact_callback(pdl_end_demand_sub_cb, NULL); pdl_demand_subxact_reg = true; })
PG_LEAF(SiftStatus sift_pdl_pg_xact_touch(SiftErrBuf *error), sift_xact_touch();)
PG_LEAF(SiftStatus sift_pdl_pg_push_active_snapshot(void *p0, SiftErrBuf *error), PushActiveSnapshot(p0 ? p0 : GetTransactionSnapshot());)
PG_LEAF(SiftStatus sift_pdl_pg_pop_active_snapshot(SiftErrBuf *error), PopActiveSnapshot();)
PG_LEAF(SiftStatus sift_pdl_pg_horizon_read_guard(void *p0, uint64 *out_u0, SiftErrBuf *error), (*out_u0) = sift_horizon_read_guard(p0);)
PG_LEAF(SiftStatus sift_pdl_pg_horizon_read_unguard(void *p0, uint64 u0, SiftErrBuf *error), sift_horizon_read_unguard(p0, u0 != 0);)

extern uint32 sift_pdl_rel_oid(const void *p0);
uint32 sift_pdl_rel_oid(const void *p0) { Relation r = (Relation) p0; return (r ? RelationGetRelid(r) : InvalidOid); }
extern uint32 sift_pdl_rel_am(const void *p0);
uint32 sift_pdl_rel_am(const void *p0) { Relation r = (Relation) p0; return r->rd_rel->relam; }
extern uint64 sift_pdl_rel_kind(const void *p0);
uint64 sift_pdl_rel_kind(const void *p0) { Relation r = (Relation) p0; return r->rd_rel->relkind; }
extern uint64 sift_pdl_persistence(const void *p0);
uint64 sift_pdl_persistence(const void *p0) { Relation r = (Relation) p0; return r->rd_rel->relpersistence; }
extern uint64 sift_pdl_is_partition(const void *p0);
uint64 sift_pdl_is_partition(const void *p0) { Relation r = (Relation) p0; return r->rd_rel->relispartition; }
extern uint64 sift_pdl_owner(const void *p0);
uint64 sift_pdl_owner(const void *p0) { Relation r = (Relation) p0; return r->rd_rel->relowner; }
extern const char * sift_pdl_rel_name(const void *p0);
const char * sift_pdl_rel_name(const void *p0) { Relation r = (Relation) p0; return RelationGetRelationName(r); }
extern const void * sift_pdl_rel_options(const void *p0);
const void * sift_pdl_rel_options(const void *p0) { Relation r = (Relation) p0; return r->rd_options; }
extern uint32 sift_pdl_rel_number(const void *p0);
uint32 sift_pdl_rel_number(const void *p0) { Relation r = (Relation) p0; return r->rd_locator.relNumber; }
extern uint32 sift_pdl_tablespace(const void *p0);
uint32 sift_pdl_tablespace(const void *p0) { Relation r = (Relation) p0; return r->rd_locator.spcOid; }
extern uint32 sift_pdl_database(const void *p0);
uint32 sift_pdl_database(const void *p0) { Relation r = (Relation) p0; return r->rd_locator.dbOid; }
extern uint32 sift_pdl_indrelid(const void *p0);
uint32 sift_pdl_indrelid(const void *p0) { Relation r = (Relation) p0; return (r->rd_index ? r->rd_index->indrelid : InvalidOid); }
extern uint64 sift_pdl_index_flags(const void *p0);
uint64 sift_pdl_index_flags(const void *p0) { Relation r = (Relation) p0; return (r->rd_index ? ((r->rd_index->indisvalid ? 1U : 0U) | (r->rd_index->indisready ? 2U : 0U) | (r->rd_index->indisunique ? 4U : 0U) | (r->rd_index->indcheckxmin ? 8U : 0U)) : 0); }
extern int32 sift_pdl_natts(const void *p0);
int32 sift_pdl_natts(const void *p0) { Relation r = (Relation) p0; return RelationGetDescr(r)->natts; }
extern uint64 sift_pdl_index_natts(const void *p0);
uint64 sift_pdl_index_natts(const void *p0) { Relation r = (Relation) p0; return IndexRelationGetNumberOfAttributes(r); }
extern uint64 sift_pdl_index_nkeys(const void *p0);
uint64 sift_pdl_index_nkeys(const void *p0) { Relation r = (Relation) p0; return IndexRelationGetNumberOfKeyAttributes(r); }
extern const int16 * sift_pdl_indkey(const void *p0);
const int16 * sift_pdl_indkey(const void *p0) { Relation r = (Relation) p0; return r->rd_index->indkey.values; }
extern const int16 * sift_pdl_indoption(const void *p0);
const int16 * sift_pdl_indoption(const void *p0) { Relation r = (Relation) p0; return r->rd_indoption; }
extern const uint32 * sift_pdl_indcollation(const void *p0);
const uint32 * sift_pdl_indcollation(const void *p0) { Relation r = (Relation) p0; return r->rd_indcollation; }
extern const uint32 * sift_pdl_opfamily(const void *p0);
const uint32 * sift_pdl_opfamily(const void *p0) { Relation r = (Relation) p0; return r->rd_opfamily; }
extern const uint32 * sift_pdl_opcintype(const void *p0);
const uint32 * sift_pdl_opcintype(const void *p0) { Relation r = (Relation) p0; return r->rd_opcintype; }
extern uint32 sift_pdl_blocks(const void *p0);
uint32 sift_pdl_blocks(const void *p0) { Relation r = (Relation) p0; return RelationGetNumberOfBlocks(r); }
extern uint64 sift_pdl_attname(const void *p0, uintptr_t p1);
uint64 sift_pdl_attname(const void *p0, uintptr_t p1) { Relation r = (Relation) p0; return (uintptr_t) TupleDescAttr(RelationGetDescr(r), (int) p1)->attname.data; }
extern uint64 sift_pdl_atttype(const void *p0, uintptr_t p1);
uint64 sift_pdl_atttype(const void *p0, uintptr_t p1) { Relation r = (Relation) p0; return TupleDescAttr(RelationGetDescr(r), (int) p1)->atttypid; }
extern uint64 sift_pdl_not_null(const void *p0, uintptr_t p1);
uint64 sift_pdl_not_null(const void *p0, uintptr_t p1) { Relation r = (Relation) p0; return TupleDescAttr(RelationGetDescr(r), (int) p1)->attnotnull; }
extern int32 sift_pdl_parallel_workers(const void *p0);
int32 sift_pdl_parallel_workers(const void *p0) { Relation r = (Relation) p0; return RelationGetParallelWorkers(r, -1); }
extern uint64 sift_pdl_local(const void *p0);
uint64 sift_pdl_local(const void *p0) { Relation r = (Relation) p0; return RELATION_IS_LOCAL(r); }
extern uint32 sift_pdl_proj_am(void);
uint32 sift_pdl_proj_am(void) { return sift_catalog()->proj_am; }
extern uint32 sift_pdl_preagg_am(void);
uint32 sift_pdl_preagg_am(void) { return sift_catalog()->preagg_am; }
extern uint32 sift_pdl_scope_am(void);
uint32 sift_pdl_scope_am(void) { return sift_catalog()->scope_am; }
extern uint32 sift_pdl_col_am(void);
uint32 sift_pdl_col_am(void) { return sift_catalog()->col_am; }
extern uint32 sift_pdl_tbl_am(void);
uint32 sift_pdl_tbl_am(void) { return sift_catalog()->tbl_am; }
extern uint64 sift_pdl_proj_ops(void);
uint64 sift_pdl_proj_ops(void) { return (uintptr_t) &sift_proj_derived_ops; }
extern uint64 sift_pdl_preagg_ops(void);
uint64 sift_pdl_preagg_ops(void) { return (uintptr_t) &sift_preagg_derived_ops; }
extern uint64 sift_pdl_scope_ops(void);
uint64 sift_pdl_scope_ops(void) { return (uintptr_t) &sift_scope_derived_ops; }
extern uint32 sift_pdl_my_database(void);
uint32 sift_pdl_my_database(void) { return MyDatabaseId; }
extern uint64 sift_pdl_parallel_mode(void);
uint64 sift_pdl_parallel_mode(void) { return IsInParallelMode(); }
extern uint64 sift_pdl_parallel_worker(void);
uint64 sift_pdl_parallel_worker(void) { return IsParallelWorker(); }
extern int32 sift_pdl_worker_number(void);
int32 sift_pdl_worker_number(void) { return ParallelWorkerNumber; }
extern void * sift_pdl_current_context(void);
void * sift_pdl_current_context(void) { return CurrentMemoryContext; }
extern uint64 sift_pdl_invalidations(void);
uint64 sift_pdl_invalidations(void) { return SharedInvalidMessageCounter; }
extern uint32 sift_pdl_command_id(void);
uint32 sift_pdl_command_id(void) { return GetCurrentCommandId(false); }
extern uint32 sift_pdl_subxid(void);
uint32 sift_pdl_subxid(void) { return GetCurrentSubTransactionId(); }
extern uint64 sift_pdl_wal_bytes(void);
uint64 sift_pdl_wal_bytes(void) { return pgWalUsage.wal_bytes; }
extern int32 sift_pdl_refresh_threshold(void);
int32 sift_pdl_refresh_threshold(void) { return sift_derived_refresh_threshold; }
extern uint64 sift_pdl_refresh_scale(void);
uint64 sift_pdl_refresh_scale(void) { uint64 bits; memcpy(&bits, &sift_derived_refresh_scale_factor, 8); return bits; }
extern int32 sift_pdl_refresh_delay(void);
int32 sift_pdl_refresh_delay(void) { return sift_derived_refresh_delay; }
extern uint64 sift_pdl_async_maintenance(void);
uint64 sift_pdl_async_maintenance(void) { return sift_async_maintenance; }
extern uint64 sift_pdl_maintenance_flags(void);
uint64 sift_pdl_maintenance_flags(void) { return ((AmAutoVacuumWorkerProcess() ? 1U : 0U) | (!IsUnderPostmaster ? 2U : 0U) | (RecoveryInProgress() ? 4U : 0U) | (IsSubTransaction() ? 8U : 0U) | (sift_worker_paced() ? 16U : 0U) | (sift_maint_async_enabled() ? 32U : 0U) | (sift_worker_in_queue() ? 64U : 0U) | (IsTransactionState() ? 128U : 0U)); }
extern int32 sift_pdl_max_workers(void);
int32 sift_pdl_max_workers(void) { return max_parallel_workers; }
extern int32 sift_pdl_max_maintenance_workers(void);
int32 sift_pdl_max_maintenance_workers(void) { return max_parallel_maintenance_workers; }
extern int sift_pdl_max_dims(void);
int sift_pdl_max_dims(void) { return sift_limit(preagg_dims, SIFT_PREAGG_MAX_DIMS); }
extern int sift_pdl_max_measures(void);
int sift_pdl_max_measures(void) { return sift_limit(preagg_meas, SIFT_PREAGG_MAX_MEAS); }
extern int sift_pdl_max_leaves(void);
int sift_pdl_max_leaves(void) { return sift_limit(preagg_rleaves, SIFT_PREAGG_MAX_RLEAVES); }
extern uint64 sift_pdl_max_offset(void);
uint64 sift_pdl_max_offset(void) { return sift_limit(preagg_off_max, SIFT_PREAGG_MAX_OFF); }
extern int32 sift_pdl_list_len(const void *p0);
int32 sift_pdl_list_len(const void *p0) { return list_length((const List *) p0); }
extern uint32 sift_pdl_list_oid(const void *p0, uintptr_t p1);
uint32 sift_pdl_list_oid(const void *p0, uintptr_t p1) { return list_nth_oid((const List *) p0, (int) p1); }
extern void * sift_pdl_list_ptr(const void *p0, uintptr_t p1);
void * sift_pdl_list_ptr(const void *p0, uintptr_t p1) { return list_nth((const List *) p0, (int) p1); }
extern int32 sift_pdl_bms_next(const void *p0, uintptr_t p1);
int32 sift_pdl_bms_next(const void *p0, uintptr_t p1) { return bms_next_member((const Bitmapset *) p0, (int) p1); }
extern uint64 sift_pdl_bms_has(const void *p0, uintptr_t p1);
uint64 sift_pdl_bms_has(const void *p0, uintptr_t p1) { return bms_is_member((int) p1, (const Bitmapset *) p0); }
extern uint64 sift_pdl_concurrent(const void *p0);
uint64 sift_pdl_concurrent(const void *p0) { return ((const IndexInfo *) p0)->ii_Concurrent; }
extern int32 sift_pdl_workers(const void *p0);
int32 sift_pdl_workers(const void *p0) { return ((const IndexInfo *) p0)->ii_ParallelWorkers; }
extern uint64 sift_pdl_set_workers(const void *p0, uintptr_t p1);
uint64 sift_pdl_set_workers(const void *p0, uintptr_t p1) { ((IndexInfo *) p0)->ii_Concurrent = true;
			((IndexInfo *) p0)->ii_ParallelWorkers = (int) p1; return 0; }
extern uint64 sift_pdl_vacuum_info(const void *p0, const void *p1);
uint64 sift_pdl_vacuum_info(const void *p0, const void *p1) { uint64 *o = (uint64 *) p1; const IndexVacuumInfo *vi = p0;

			memcpy(o, (uint64[3]) {(uintptr_t) vi->index, (uintptr_t) vi->heaprel, (vi->report_progress ? 1U : 0U) | (vi->analyze_only ? 2U : 0U)}, 24); return 0; }
extern uint64 sift_pdl_vacuum_result(const void *p0, const void *p1);
uint64 sift_pdl_vacuum_result(const void *p0, const void *p1) { uint64 *o = (uint64 *) p1; IndexBulkDeleteResult *st = (IndexBulkDeleteResult *) p0;

			st->num_pages = (BlockNumber) o[0];
			st->num_index_tuples = (double) o[1];
			st->estimated_count = true; return 0; }
extern uint64 sift_pdl_build_result(const void *p0, uintptr_t p1);
uint64 sift_pdl_build_result(const void *p0, uintptr_t p1) { ((IndexBuildResult *) p0)->heap_tuples = -1.0;
			((IndexBuildResult *) p0)->index_tuples = (double) p1; return 0; }
extern uint64 sift_pdl_ddl_stmt(const void *p0, const void *p1);
uint64 sift_pdl_ddl_stmt(const void *p0, const void *p1) { uint64 *o = (uint64 *) p1; const Node *n = p0;

			if (IsA(n, CreateStmt) && ((const CreateStmt *) n)->partbound != NULL) {
				o[0] = (uintptr_t) ((const CreateStmt *) n)->relation;
				return 1;
			}
			if (IsA(n, AlterTableStmt)) {
				const AlterTableStmt *al = (const AlterTableStmt *) n;

				memcpy(o, (uint64[3]) {(uintptr_t) al->cmds, (uintptr_t) al->relation, al->objtype == OBJECT_INDEX}, 24);
				return 2;
			}
			return 0; }
extern uint64 sift_pdl_partition_cmd(const void *p0, const void *p1);
uint64 sift_pdl_partition_cmd(const void *p0, const void *p1) { uint64 *o = (uint64 *) p1; const AlterTableCmd *c = p0;

			if (c->subtype == AT_AttachPartition || c->subtype == AT_DetachPartition || c->subtype == AT_DetachPartitionFinalize) {
				o[0] = (uintptr_t) castNode(PartitionCmd, c->def)->name;
				return c->subtype == AT_AttachPartition ? 1 : 2;
			}
			return 0; }
extern int32 sift_pdl_error_code(const void *p0);
int32 sift_pdl_error_code(const void *p0) { return ((const ErrorData *) p0)->sqlerrcode; }
extern uint64 sift_pdl_check_lag(const void *p0);
uint64 sift_pdl_check_lag(const void *p0) { return ((const StatusRow *) p0)->check_derived_lag; }
extern uint64 sift_pdl_leader(const void *p0, const void *p1);
uint64 sift_pdl_leader(const void *p0, const void *p1) { uint64 *o = (uint64 *) p1; const SiftParLeader *l = p0;

			memcpy(o, (uint64[5]) {(uintptr_t) l->shared, (uintptr_t) l->parts, (uintptr_t) l->pcxt, (uintptr_t) (l->pcxt ? l->pcxt->seg : NULL), l->pcxt ? (uint64) l->pcxt->nworkers_launched : 0}, 40); return 0; }
extern uint64 sift_pdl_worker(const void *p0, const void *p1);
uint64 sift_pdl_worker(const void *p0, const void *p1) { uint64 *o = (uint64 *) p1; const SiftParWorker *w = p0;

			memcpy(o, (uint64[6]) {(uintptr_t) w->shared, (uintptr_t) w->parts, (uintptr_t) w->heap, (uintptr_t) w->index, (uintptr_t) w->snapshot, w->restored}, 48); return 0; }
extern uint64 sift_pdl_worker_heap(const void *p0, const void *p1);
uint64 sift_pdl_worker_heap(const void *p0, const void *p1) { ((SiftParWorker *) p0)->heaplock = AccessShareLock;
			((SiftParWorker *) p0)->heap = (Relation) p1; return 0; }
extern int32 sift_pdl_store_natts(const void *p0);
int32 sift_pdl_store_natts(const void *p0) { return ((const SiftF2Store *) p0)->natts; }
extern const int32 * sift_pdl_store_first(const void *p0);
const int32 * sift_pdl_store_first(const void *p0) { return ((const SiftF2Store *) p0)->att_first; }
extern uint64 sift_pdl_store_ncols(const void *p0);
uint64 sift_pdl_store_ncols(const void *p0) { return (uint64) (int64) ((const SiftF2Store *) p0)->ncols; }
extern int32 sift_pdl_store_nkey(const void *p0);
int32 sift_pdl_store_nkey(const void *p0) { return ((const SiftF2Store *) p0)->nkey; }
extern const uint8 * sift_pdl_store_sort(const void *p0);
const uint8 * sift_pdl_store_sort(const void *p0) { return ((const SiftF2Store *) p0)->spec.sort_flags; }
extern const uint16 * sift_pdl_store_keys(const void *p0);
const uint16 * sift_pdl_store_keys(const void *p0) { return ((const SiftF2Store *) p0)->key_cols; }
extern uint32 sift_pdl_schema_hash(const void *p0);
uint32 sift_pdl_schema_hash(const void *p0) { return ((const SiftF2Store *) p0)->schema_hash; }
extern uint64 sift_pdl_schema(const void *p0);
uint64 sift_pdl_schema(const void *p0) { return (uintptr_t) ((const SiftF2Store *) p0)->schema; }
extern size_t sift_pdl_worker_size(void);
size_t sift_pdl_worker_size(void) { return sizeof(SiftParWorker); }
