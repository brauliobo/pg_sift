/*
 * host_pg/f2_scope_pg_access.c - Thin PG C-API leaf dispatcher (Part A), AM handler,
 * bridge DSM/sync primitives, callback trampolines, SIFT_HOST_TRY trampoline,
 * and unified phase visits for F2 scope Rust orchestration (`f2b_scope_ffi`).
 */
#include "postgres.h"
#include "access/parallel.h"
#include "access/relation.h"
#include "access/table.h"
#include "access/xact.h"
#include "commands/progress.h"
#include "commands/vacuum.h"
#include "common/hashfn.h"
#include "fmgr.h"
#include "nodes/value.h"
#include "pgstat.h"
#include "postmaster/autovacuum.h"
#include "storage/buffile.h"
#include "storage/condition_variable.h"
#include "storage/fd.h"
#include "storage/lmgr.h"
#include "storage/proc.h"
#include "storage/sharedfileset.h"
#include "utils/inval.h"
#include "utils/resowner.h"
#include "utils/snapmgr.h"
#include "utils/wait_event.h"

#include "col/compress.h"
#include "col/f2/agg/preagg_source.h"
#include "col/f2/col_delta/idx.h"
#include "col/f2/f2.h"
#include "col/f2/key_sig.h"
#include "col/f2/scope/bridge.h"
#include "col/f2/scope/build_int.h"
#include "col/f2/scope/f2b_hooks_int.h"
#include "col/f2/scope/f2b_rs_ffi.h"
#include "col/f2/scope/hot_cache.h"
#include "col/f2/scope/int.h"
#include "col/f2/scope/list_meas.h"
#include "col/f2/scope/probe.h"
#include "col/f2/scope/spill_impl.h"
#include "col/f2/scope/xstats.h"
#include "col/f2/store/jsonb_path.h"
#include "col/f2/store/ops_int.h"
#include "col/f2/store/store.h"
#include "col/f2/tail_int.h"
#include "col/f2/vacuum/run.h"
#include "col/granule/part/int.h"
#include "core/dispatch.h"
#include "core/explain.h"
#include "core/f2/bulk_run.h"
#include "core/f2/gate.h"
#include "core/f2/manifest/walk.h"
#include "core/f2/progress.h"
#include "core/inspect.h"
#include "core/limits.h"
#include "core/maint/pace.h"
#include "core/maint/pacer.h"
#include "core/par/pool.h"
#include "core/parbuild.h"
#include "core/part_lock.h"
#include "core/quarantine/quarantine.h"
#include "core/shm/dsmreg.h"
#include "core/shm/port.h"
#include "core/spool.h"
#include "core/tempfile.h"
#include "host_pg/ffi_pg.h"
#include "table/f2/tbl.h"

typedef struct F2ScopeArgs
{
	void	   *p[10];
	uint64		u[8];
	int64		i[4];
} F2ScopeArgs;

#define SIFT_BRIDGE_DSM_NAME	"sift_scope_bridge_7"
#define SIFT_BRIDGE_NSTRIPES	8

typedef struct ScopeReloptions
{
	SiftDerivedOptions common;
	int			pairs, dims, measures, topk, ring_cols;
} ScopeReloptions;

typedef struct BridgeShmHdr
{
	int			tranche;
	LWLock		lock[SIFT_BRIDGE_NSTRIPES];
	ConditionVariable cv[SIFT_BRIDGE_NSTRIPES];
} BridgeShmHdr;

static BridgeShmHdr *w6a_bridge_shm = NULL;
static Size w6a_bridge_total = 0;
static bool w6a_exit_registered = false;
static bool w6a_xact_registered = false;
static bool w6b_par_exit_reg = false;

extern bool sift_rs_f2b_am_covers(Relation index, const SiftDerivedBase *base);
extern bool sift_rs_f2b_am_validate(Relation index, const SiftDerivedBase *base, bool creating);
extern void sift_rs_f2b_am_prepare(Relation heap, Relation index, const IndexInfo *info);
extern void sift_rs_f2b_am_prepare_concurrent(Relation heap, Relation index);
extern bool sift_rs_f2b_am_refresh_needed(Relation base, Relation index, const SiftDerivedLedger *previous, bool for_refresh);
extern SiftMaintStep sift_rs_f2b_am_build(Relation heap, Relation index, const SiftDerivedBase *base,
										  const SiftDerivedLedger *previous, const SiftPlanSnapshot *plan,
										  SiftDerivedBuild *build, const IndexInfo *info, uint64 cap);
extern void sift_rs_f2b_bridge_exit_cb(void);
extern void sift_rs_f2b_bridge_xact_cb(bool is_end);
extern void sift_rs_f2b_bridge_subxact_cb(bool is_abort, uint32 my_subid, uint32 parent_subid);
extern void sift_rs_f2b_par_worker_entry(dsm_segment *seg, shm_toc *toc);
extern void sift_rs_f2b_par_worker_exit_cb(void);
extern void sift_rs_f2b_par_pool_detach_cb(void *pool);
extern bool sift_rs_f2b_abs_find_cb(Relation base, const SiftPartitionEntry *entry, void *arg);
extern bool sift_rs_f2b_delta_overlap_cb(Relation rel, const SiftPartitionEntry *entry,
										 const SiftPartTailView *tail, uint64 version, void *arg);
extern SiftF2Rel sift_f2_store_rel(const SiftF2Store *s);

extern SiftStatus sift_f2s_host_try(void (*fn) (void *), void *arg, SiftErrBuf *err);
extern void sift_f2s_phase_visit(uint32 id);
extern uint64 sift_f2s_pg_query(uint32 op, F2ScopeArgs *a);
extern SiftStatus sift_f2s_pg_op_a(uint32 op, F2ScopeArgs *a, SiftErrBuf *err);

/* ---- AM Handler, Reloptions & Exported C Entrypoints ---- */

PG_FUNCTION_INFO_V1(sift_scope_handler);

static const relopt_parse_elt scope_relopt_tab[] = {
	SIFT_DERIVED_RELOPTS(ScopeReloptions, common),
	{"pairs", RELOPT_TYPE_STRING, offsetof(ScopeReloptions, pairs)},
	{"dims", RELOPT_TYPE_STRING, offsetof(ScopeReloptions, dims)},
	{"measures", RELOPT_TYPE_STRING, offsetof(ScopeReloptions, measures)},
	{"topk", RELOPT_TYPE_INT, offsetof(ScopeReloptions, topk)},
	{"ring_cols", RELOPT_TYPE_STRING, offsetof(ScopeReloptions, ring_cols)}
};

static void validate_pairs(const char *value) {
	const char *error = NULL;
	const SiftScopeSpecs *specs = value != NULL ? sift_scope_parse(psprintf("_scope: member -> %s", value), &error) : NULL;
	if (value != NULL && (specs == NULL || specs->n != 1 || specs->s[0]->cols != NIL || specs->s[0]->max_multiplicity != 0))
		ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("invalid scope pairs: \"%s\"", value),
						errdetail("%s", error != NULL ? error : "Specify one pairs declaration.")));
}

static bytea *scope_options(Datum opts, bool validate) {
	static relopt_kind kind;
	if (kind == 0) {
		kind = sift_derived_register_options();
		add_string_reloption(kind, "pairs", "Relations that define the scope", NULL, validate_pairs, ShareUpdateExclusiveLock);
		add_string_reloption(kind, "dims", "Scope dimensions", "auto", sift_scope_validate_dims, ShareUpdateExclusiveLock);
		add_string_reloption(kind, "measures", "Scope measures", "auto", sift_scope_validate_measures, ShareUpdateExclusiveLock);
		add_int_reloption(kind, "topk", "Rows to keep in each scope ring", SIFT_SCOPE_TOPK_CAP, 1, SIFT_SCOPE_TOPK_CAP, ShareUpdateExclusiveLock);
		add_string_reloption(kind, "ring_cols", "Scope ring columns", "auto", sift_scope_validate_ring_cols, ShareUpdateExclusiveLock);
	}
	return sift_derived_parse_options(opts, validate, kind, sizeof(ScopeReloptions), scope_relopt_tab, lengthof(scope_relopt_tab));
}

#ifdef SIFT_TESTING
extern const void *sift_scope_test_reloptions(const relopt_parse_elt **tab, int *n);
const void *sift_scope_test_reloptions(const relopt_parse_elt **tab, int *n) {
	*tab = scope_relopt_tab;
	*n = lengthof(scope_relopt_tab);
	return scope_options((Datum) 0, false);
}
#endif

Relation sift_scope_am_owner(const SiftScopeStorage *storage) {
	return storage->summaries->rd_rel->relam == sift_catalog()->scope_am ? storage->summaries : storage->base;
}

const char *sift_scope_am_pairs(Relation index) {
	const ScopeReloptions *opts = (const ScopeReloptions *) index->rd_options;
	return opts != NULL ? GET_STRING_RELOPTION(opts, pairs) : NULL;
}

void sift_scope_am_options(Relation index, SiftScopeOptions *options) {
	static const ScopeReloptions defaults = {.topk = SIFT_SCOPE_TOPK_CAP};
	const ScopeReloptions *opts = index->rd_options != NULL ? (const ScopeReloptions *) index->rd_options : &defaults;
	const SiftScopeSpecs *specs = sift_scope_specs(index);
	*options = (SiftScopeOptions) {
		.member = index->rd_index->indkey.values[0],
		.time = IndexRelationGetNumberOfKeyAttributes(index) == 2 ? index->rd_index->indkey.values[1] : 0,
		.dims = GET_STRING_RELOPTION(opts, dims), .measures = GET_STRING_RELOPTION(opts, measures),
		.topk = opts->topk, .ring_cols = GET_STRING_RELOPTION(opts, ring_cols),
		.predicate = RelationGetIndexPredicate(index), .spec = specs != NULL ? specs->s[0] : NULL
	};
}

static void hash_options(Relation index, StringInfo spec) {
	SiftScopeOptions options;
	sift_scope_am_options(index, &options);
	appendStringInfo(spec, " %s %s %s %d %s", sift_scope_am_pairs(index), options.dims, options.measures, options.topk, options.ring_cols);
}

const SiftDerivedOps sift_scope_derived_ops = {
	.kind = SIFT_AM_SCOPE, .options = scope_options, .parallel = true,
	.prepare_build = sift_rs_f2b_am_prepare, .prepare_concurrent_scan = sift_rs_f2b_am_prepare_concurrent,
	.covers = sift_rs_f2b_am_covers, .validate = sift_rs_f2b_am_validate, .hash_options = hash_options,
	.refresh_needed = sift_rs_f2b_am_refresh_needed, .build = sift_rs_f2b_am_build, .relocate_tail = sift_scope_relocate_tail
};

Datum sift_scope_handler(PG_FUNCTION_ARGS) {
	PG_RETURN_POINTER(sift_derived_routine(&sift_scope_derived_ops));
}

void sift_scope_xs_count(SiftScopeExecStats *into, void (*read) (void *), void *arg) {
	const bool	was_on = sift_scope_xs_on;
	const SiftScopeExecStats was = sift_scope_xs;
	memset(&sift_scope_xs, 0, sizeof(sift_scope_xs));
	sift_scope_xs_on = into != NULL;
	PG_TRY();
	{
		read(arg);
		if (into != NULL)
			sift_rs_f2b_xs_add(into, &sift_scope_xs);
	}
	PG_FINALLY();
	{
		sift_scope_xs_on = was_on;
		sift_scope_xs = was;
	}
	PG_END_TRY();
}

PGDLLEXPORT void sift_f2_scope_par_worker(dsm_segment *seg, shm_toc *toc);
void sift_f2_scope_par_worker(dsm_segment *seg, shm_toc *toc) {
	sift_rs_f2b_par_worker_entry(seg, toc);
}

SiftStatus sift_f2s_host_try(void (*fn) (void *), void *arg, SiftErrBuf *err) {
	SiftStatus	st = SIFT_STATUS_OK;
	SIFT_HOST_TRY(err, st)
	{
		fn(arg);
	}
	SIFT_HOST_CATCH();
	return st;
}

/* ---- Thin Callback Trampolines ---- */

static void w6a_bridge_init(SIFT_DSM_INIT_ARGS) {
	BridgeShmHdr *s = ptr;
	memset(s, 0, w6a_bridge_total);
	s->tranche = sift_tranche_new("sift_scope_bridge");
	for (int i = 0; i < SIFT_BRIDGE_NSTRIPES; i++) {
		LWLockInitialize(&s->lock[i], s->tranche);
		ConditionVariableInit(&s->cv[i]);
	}
}
static void *w6a_bridge_payload(BridgeShmHdr *s) {
	return s != NULL ? (char *) s + MAXALIGN(sizeof(BridgeShmHdr)) : NULL;
}
static void w6a_bridge_exit_cb(int c pg_attribute_unused(), Datum a pg_attribute_unused()) {
	sift_rs_f2b_bridge_exit_cb();
}
static void w6a_bridge_xact_cb(XactEvent ev, void *a pg_attribute_unused()) {
	sift_rs_f2b_bridge_xact_cb(sift_xact_is_end(ev));
}
static void w6a_bridge_subxact_cb(SubXactEvent ev, SubTransactionId my, SubTransactionId par, void *a pg_attribute_unused()) {
	if (ev == SUBXACT_EVENT_ABORT_SUB || ev == SUBXACT_EVENT_COMMIT_SUB)
		sift_rs_f2b_bridge_subxact_cb(ev == SUBXACT_EVENT_ABORT_SUB, (uint32) my, (uint32) par);
}
static void w6b_par_exit_cb(int c pg_attribute_unused(), Datum a pg_attribute_unused()) {
	sift_rs_f2b_par_worker_exit_cb();
}
static void w6b_par_detach_cb(dsm_segment *seg pg_attribute_unused(), Datum a) {
	sift_rs_f2b_par_pool_detach_cb(DatumGetPointer(a));
}
static void f2b_un_xact_cb(XactEvent ev, void *a pg_attribute_unused()) {
	sift_rs_f2b_unnamed_xact_end(ev == XACT_EVENT_ABORT || ev == XACT_EVENT_PARALLEL_ABORT);
}
static void f2b_un_subxact_cb(SubXactEvent ev, SubTransactionId my, SubTransactionId par, void *a pg_attribute_unused()) {
	sift_rs_f2b_unnamed_subxact_end(ev == SUBXACT_EVENT_ABORT_SUB, ev == SUBXACT_EVENT_COMMIT_SUB, my, par);
}
static void f2b_br_xact_cb(XactEvent ev, void *a pg_attribute_unused()) {
	if (sift_xact_is_end(ev))
		sift_rs_f2b_bridge_xact_end();
}
static void f2b_br_subxact_cb(SubXactEvent ev, SubTransactionId my, SubTransactionId par, void *a pg_attribute_unused()) {
	sift_rs_f2b_bridge_subxact_end(ev == SUBXACT_EVENT_ABORT_SUB, ev == SUBXACT_EVENT_COMMIT_SUB, my, par);
}
static void f2b_br_mcxt_cb(void *a) {
	sift_rs_f2b_bridge_unlink(a);
}
static void f2b_probe_inval_cb(Datum a pg_attribute_unused(), int cid pg_attribute_unused(), uint32 hash) {
	sift_rs_f2b_probe_cache_inval(hash);
}
static void pg_store_fs_cleanup(void *a) {
	sift_phase_visit(sift_resource_id(scope_build_scan, input_cleanup_visits, count));
	FileSetDeleteAll(a);
}
static void pg_pair_drop_cb(void *a) {
	sift_phase_visit(sift_resource_id(scope_pair_probe, drop_files_visits, count));
	HOLD_INTERRUPTS();
	FileSetDeleteAll(a);
	RESUME_INTERRUPTS();
}
static bool pg_abs_find_cb(Relation base, const SiftPartitionEntry *e, void *a) {
	return sift_rs_f2b_abs_find_cb(base, e, a);
}
static bool w5b_delta_overlaps_cb(Relation r, const SiftPartitionEntry *e, const SiftPartTailView *t, uint64 v, void *a) {
	return sift_rs_f2b_delta_overlap_cb(r, e, t, v, a);
}
static void f2s_bridge_lock_acquire(int32 stripe, bool exclusive, bool raw_lwlock) {
	LWLock	   *lk = &w6a_bridge_shm->lock[stripe];
	if (raw_lwlock)
		LWLockAcquire(lk, exclusive ? LW_EXCLUSIVE : LW_SHARED);
	else if (exclusive)
		sift_shm_lock(lk);
	else
		sift_shm_lock_shared(lk);
}
static bool f2s_lineage_lock_try(Relation rel) {
	return ConditionalLockPage(rel, SIFT_F2_LINEAGE_LOCK_BLKNO, ExclusiveLock);
}

/* ---- Unified Phase Visit Table ---- */

void sift_f2s_phase_visit(uint32 id) {
	static const SiftResourceId ids[] = {
		sift_resource_id(scope_refresh_incremental, span_index_visits, count), sift_resource_id(scope_refresh_incremental, scope_cow_read_visits, count), sift_resource_id(scope_read_overlay, f2s_exclude_absorbed_visits, count), sift_resource_id(scope_refresh_absorb, add_hit_visits, count), sift_resource_id(scope_refresh_absorb, f2s_absorb_visits, count), sift_resource_id(scope_refresh_absorb, fresh_rows_visits, count),
		sift_resource_id(scope_refresh_absorb, with_live_row_visits, count), sift_resource_id(scope_refresh_absorb, f2s_moved_visits, count), sift_resource_id(scope_read_overlay, f2s_parts_meta_visits, count), sift_resource_id(scope_refresh_absorb, f2s_absorbed_verify_visits, count), sift_resource_id(scope_refresh_absorb, verify_part_rows_visits, count), sift_resource_id(scope_read_overlay, f2s_patch_counted_visits, count),
		sift_resource_id(scope_read_overlay, f2s_gran_counted_visits, count), sift_resource_id(scope_refresh_absorb, plain_measure_visits, count), sift_resource_id(scope_refresh_absorb, counted_bloom_visits, count), sift_resource_id(scope_refresh_absorb, f2s_absorb_deltas_visits, count), sift_resource_id(scope_refresh_absorb, moved_rows_visits, count), sift_resource_id(scope_refresh_absorb, f2s_diff_deltas_visits, count),
		sift_resource_id(scope_refresh_absorb, plan_deltas_unread_visits, count), sift_resource_id(scope_refresh_absorb, f2s_diff_parts_with_mode_visits, count), sift_resource_id(scope_refresh_part_local, diff_partition_parts_visits, count), sift_resource_id(scope_refresh_part_local, f2s_diff_parts_visits, count), sift_resource_id(scope_read_overlay, f2s_without_absorbed_visits, count), sift_resource_id(scope_read_overlay, replace_rows_visits, count),
		sift_resource_id(scope_read_overlay, f2s_replacements_visits, count), sift_resource_id(scope_read_overlay, replace_part_visits, count), sift_resource_id(scope_read_overlay, selected_rows_visits, count), sift_resource_id(scope_refresh_absorb, read_part_visits, count), sift_resource_id(scope_refresh_absorb, slot_entry_visits, count), sift_resource_id(scope_refresh_absorb, countable_col_visits, count),
		sift_resource_id(col_derived_inputs, scope_attrs_visits, count), sift_resource_id(scope_refresh_incremental, finish_maps_pick_visits, count), sift_resource_id(scope_refresh_incremental, map_key_visits, count), sift_resource_id(scope_refresh_incremental, f2s_maps_append_visits, count), sift_resource_id(scope_refresh_absorb, f2s_lineage_map_holds_visits, count), sift_resource_id(scope_refresh_absorb, f2s_lineage_plan_remap_visits, count),
		sift_resource_id(col_compact_transform_log, attach_prepared_visits, count), sift_resource_id(col_compact_transform_log, lineage_attach_run_visits, count), sift_resource_id(scope_build_scan, input_add_visits, count), sift_resource_id(scope_build_scan, capture_entry_visits, count), sift_resource_id(scope_build_scan, input_at_visits, count), sift_resource_id(scope_build_scan, write_parts_visits, count),
		sift_resource_id(scope_refresh_part_local, write_owners_visits, count), sift_resource_id(scope_build_scan, f2s_snapshot_visits, count), sift_resource_id(scope_build_capture, f2s_capture_visits, count), sift_resource_id(scope_build_capture, f2s_cursor_find_visits, count), sift_resource_id(scope_build_scan, f2s_scan_visits, count), sift_resource_id(scope_pair_ckpt_v2, ckpt_diff_cb_visits, count),
		sift_resource_id(scope_native_v3, refresh_parts_visits, count), sift_resource_id(scope_native_v3, refresh_manifest_part_visits, count), sift_resource_id(scope_native_v3, add_v3_slots_visits, count), sift_resource_id(scope_pair_probe, write_block_visits, count), sift_resource_id(scope_pair_probe, read_block_visits, count), sift_resource_id(scope_pair_probe, member_at_visits, count),
		sift_resource_id(scope_pair_probe, key_at_visits, count), sift_resource_id(scope_pair_probe, ordinal_at_visits, count), sift_resource_id(scope_pair_probe, lower_bound_visits, count), sift_resource_id(scope_pair_probe, index_layout_visits, count), sift_resource_id(scope_pair_probe, close_pages_visits, count), sift_resource_id(scope_pair_probe, view_visits, count),
		sift_resource_id(scope_pair_probe, f2s_pair_attach_visits, count), sift_resource_id(scope_pair_probe, f2s_pair_share_visits, count), sift_resource_id(scope_pair_probe, new_pages_visits, count), sift_resource_id(scope_pair_probe, f2s_pair_pages_visits, count), sift_resource_id(scope_pair_probe, finish_pages_visits, count), sift_resource_id(scope_refresh_absorb, maps_hold_visits, count),
		sift_resource_id(scope_native_v3, plan_handoff_map_visits, count), sift_resource_id(scope_native_v3, handoff_produced_visits, count), sift_resource_id(scope_native_v3, plan_handoff_v3_visits, count), sift_resource_id(scope_native_v3, coalesce_runs_visits, count), sift_resource_id(col_compact_transform_log, plan_handoff_map_visits, count), sift_resource_id(scope_build_project, int_dim_card_visits, count),
		sift_resource_id(scope_refresh_incremental, str_dim_scan_visits, count), sift_resource_id(scope_refresh_incremental, f2s_dims_append_visits, count), sift_resource_id(scope_refresh_part_local, seed_old_dict_visits, count), sift_resource_id(scope_refresh_incremental, canon_plan_of_visits, count), sift_resource_id(scope_build_project, batch_alloc_visits, count), sift_resource_id(scope_build_project, read_headers_visits, count),
		sift_resource_id(scope_build_project, f2s_build_view_visits, count), sift_resource_id(scope_build_project, f2s_project_visits, count), sift_resource_id(scope_build_project, f2s_slot_granule_cols_visits, count), sift_resource_id(scope_read_overlay, granule_excl_mode_visits, count), sift_resource_id(scope_build_project, f2s_slot_gdesc_visits, count), sift_resource_id(scope_read_overlay, f2s_project_want_visits, count),
		sift_resource_id(scope_read_overlay, decode_sel_visits, count), sift_resource_id(scope_build_project, decode_sel_visits, count), sift_resource_id(scope_read_overlay, f2s_added_rows_visits, count), sift_resource_id(scope_read_overlay, load_partitions_visits, count), sift_resource_id(scope_pair_join, next_group_visits, count), sift_resource_id(scope_pair_join, emit_keys_visits, count),
		sift_resource_id(scope_pair_join, join_via_visits, count), sift_resource_id(scope_pair_join, probe_via_visits, count), sift_resource_id(scope_members_lookup, f2s_read_members_visits, count), sift_resource_id(scope_refresh_incremental, f2s_merge_pairs_visits, count), sift_resource_id(col_derived_inputs, scope_delta_only_visits, count), sift_resource_id(scope_bridge_capture, reap_dead_builds_visits, count),
		sift_resource_id(scope_bridge_capture, min_build_serial_visits, count), sift_resource_id(scope_bridge_capture, bridge_begin_visits, count), sift_resource_id(scope_bridge_capture, build_exit_cb_visits, count), sift_resource_id(scope_bridge_capture, build_subxact_cb_visits, count), sift_resource_id(scope_bridge_capture, build_begin_visits, count), sift_resource_id(scope_bridge_capture, build_end_visits, count),
		sift_resource_id(scope_build_scan, infer_shapes_visits, count), sift_resource_id(scope_build_capture, f2s_clustering_visits, count), sift_resource_id(scope_build_scan, f2s_input_buildable_visits, count), sift_resource_id(scope_read_overlay, part_runs_rows_visits, count), sift_resource_id(scope_read_overlay, f2s_parts_rows_visits, count), sift_resource_id(scope_build_scan, build_serial_visits, count),
		sift_resource_id(scope_refresh_part_local, merge_scope_visits, count), sift_resource_id(scope_build_project, fuse_close_visits, count), sift_resource_id(scope_build_merge, f2s_par_begin_visits, count), sift_resource_id(scope_build_merge, write_object_visits, count), sift_resource_id(scope_build_merge, open_merge_readers_visits, count), sift_resource_id(scope_build_merge, range_done_visits, count),
		sift_resource_id(scope_build_merge, finish_ranges_visits, count), sift_resource_id(scope_build_merge, collect_objects_visits, count), sift_resource_id(scope_refresh_absorb, find_absorbed_parts_visits, count), sift_resource_id(scope_refresh_absorb, f2s_deltas_unread_visits, count)
	};
	if (id < lengthof(ids))
		sift_phase_visit(ids[id]);
}

/* ---- Non-Throwing Fast Query Dispatcher ---- */

uint64 sift_f2s_pg_query(uint32 op, F2ScopeArgs *a) {
	uint64		s = a->u[0];
	if (op == 0) {
#ifdef SIFT_TESTING
		elog(DEBUG1, "%s", (const char *) a->p[0]);
#endif
	} else if (op == 1) {
		if (s <= 14)
			return s == 0 ? (uint64) sift_f24_ext_write_allowed() : s == 1 ? (uint64) (sift_f25_write_allowed() || sift_f24_ext_write_allowed())
				: s == 2 ? (uint64) (int64) temp_file_limit : s == 3 ? sift_limit_or(scope_refresh_members, a->u[1])
				: s == 4 ? (uint64) (int64) max_parallel_maintenance_workers : s == 5 ? (uint64) sift_limit(f2_granule_rows, SIFT_GRANULE_ROWS)
				: s == 6 ? (uint64) sift_limit(scope_build_mem_min, SIFT_SCOPE_BUILD_MEM_MIN) : s == 7 ? (uint64) IsInParallelMode()
				: s == 8 ? (uint64) AmAutoVacuumWorkerProcess() : s == 9 ? U64FromFullTransactionId(sift_xid_to_fxid(FrozenTransactionId))
				: s == 10 ? U64FromFullTransactionId(ReadNextFullTransactionId()) : s == 11 ? (uint64) TransactionIdIsValid(GetTopTransactionIdIfAny())
				: s == 12 ? U64FromFullTransactionId(FullTransactionIdIsValid(GetTopFullTransactionIdIfAny()) ? GetTopFullTransactionIdIfAny() : ReadNextFullTransactionId())
				: s == 13 ? (uint64) GetCurrentSubTransactionId() : (uint64) (int64) ParallelWorkerNumber;
		if (s == 15 || s == 16 || s == 18)
			a->p[0] = s == 15 ? (void *) CurrentResourceOwner : s == 16 ? (void *) TopTransactionContext : (void *) CurrentMemoryContext;
		if (s == 17)
			return (uint64) InterruptHoldoffCount;
#ifdef SIFT_TESTING
		if (s == 18)
			sift_test_granule_dir_loads += a->u[1];
		else if (s == 19)
			return sift_test_dsm_fail != NULL && strstr(sift_test_dsm_fail, (const char *) a->p[0]) != NULL;
		else if (s == 20)
			sift_f2s_note_window((SiftScopeCursor *) a->p[0]);
		else if (s == 21)
			sift_f2s_pair_fold((const SiftScopePairMap *) a->p[0], a->u[1] != 0);
#endif
	} else if (op == 2) {
		if (s != 0)
			HOLD_INTERRUPTS();
		else
			RESUME_INTERRUPTS();
	} else if (op == 3)
		return (!sift_par_pool_usable() || sift_par_pool_busy() || s < 2 || sift_worker_paced() || AmAutoVacuumWorkerProcess())
			? 1 : (uint64) Max(1, Min(Min(max_parallel_maintenance_workers + 1, SIFT_PAR_MAX_THREADS), (int) s));
	else if (op == 4) {
		static uint32 ev = 0;
		uint32		e = __atomic_load_n(&ev, __ATOMIC_RELAXED);
		if (e == 0)
			__atomic_store_n(&ev, (e = WaitEventExtensionNew("SiftScopeParBarrier")), __ATOMIC_RELAXED);
		return e;
	} else if (op == 7)
		return s == 0 ? (uint64) ((a->i[0] = MyProcPid), (a->i[1] = (int32) MyProcNumber), 0)
			: (uint64) ((int32) a->i[0] == MyProcPid || ((int32) a->i[1] != INVALID_PROC_NUMBER && GetPGProcByNumber((ProcNumber) a->i[1])->pid == (int32) a->i[0]));
	else if (op == 8)
		ereport(LOG, (errmsg("sift: %s: scope incremental refresh fallback rebuild (reason=%s)",
							 RelationGetRelationName((Relation) a->p[0]), a->p[1] != NULL ? (const char *) a->p[1] : "unknown")));
	else if (op == 9) {
		bool		(*fn) (void);
		memcpy(&fn, &a->p[0], sizeof(fn));
		return fn != NULL && fn();
	} else if (op == 10) {
		if (s <= 3)
			return s == 1 ? (uint64) MemoryContextMemAllocated((MemoryContext) a->p[0], true)
				: (uint64) (uintptr_t) (a->p[0] = s == 0 ? (void *) MemoryContextSwitchTo((MemoryContext) a->p[0])
										: s == 2 ? (void *) GetMemoryChunkContext(a->p[0]) : (void *) MemoryContextGetParent((MemoryContext) a->p[0]));
		if (s == 4 || s == 10)
			MemoryContextSetParent(s == 10 ? ((SiftRowBuf *) a->p[0])->cx : (MemoryContext) a->p[0], (MemoryContext) a->p[1]);
		else if (s == 5 || s == 6)
			s == 5 ? UnregisterSnapshot((Snapshot) a->p[0]) : UnregisterSnapshotFromOwner((Snapshot) a->p[0], (ResourceOwner) a->p[1]);
		else if (s == 7)
			return a->p[0] != NULL && ((Snapshot) a->p[0])->snapshot_type == SNAPSHOT_MVCC;
		else if (s == 8) {
			Snapshot	sn = (Snapshot) a->p[0];
			*a = (F2ScopeArgs) {.p = {sn, sn->xip, sn->subxip}, .u = {8, sn->xmin, sn->xmax, sn->curcid, sn->xcnt, sn->suboverflowed}, .i = {sn->subxcnt}};
		} else if (s == 9) {
			SiftF2ScopeParts *p = (SiftF2ScopeParts *) a->p[0];
			const Size	held = p->batch_mem != NULL ? sift_mem_used(p->batch_mem) : 0;
			return p->batch_mem == NULL ? a->u[1] : sift_mem_shared_pressure(p->batch_mem) == SIFT_MEM_HARD ? 0 : Min((Size) a->u[1], p->batch_mem->hard_limit - Min(held, p->batch_mem->hard_limit));
		} else if (s == 11)
			a->p[0] = dsa_get_address((dsa_area *) a->p[0], (dsa_pointer) a->u[1]);
	} else if (op == 20) {
		Relation	rel = (Relation) a->p[0];
		if (s <= 13)
			return s == 0 ? (uint64) (rel->rd_index != NULL) : s == 1 ? (uint64) (uintptr_t) RelationGetRelationName(rel)
				: s == 2 ? (uint64) RelationGetNumberOfBlocks(rel) : s == 3 ? (uint64) RelationGetRelid(rel)
				: s == 4 ? (uint64) RelationUsesLocalBuffers(rel) : s == 5 ? (uint64) (rel->rd_rel->relam == sift_catalog()->scope_am)
				: s == 6 ? (uint64) (rel->rd_rel->relam == sift_catalog()->tbl_am)
				: s == 7 ? (uint64) (rel->rd_rel->relam == sift_catalog()->col_am || rel->rd_rel->relam == sift_catalog()->tbl_am)
				: s == 8 ? (memcpy(a->p[1], &rel->rd_locator, sizeof(RelFileLocator)), 0ULL)
				: s == 9 ? (uint64) (sift_index_ready(rel) && !sift_index_quarantined(rel)) : s == 10 ? (uint64) sift_bulk_run_eligible(rel)
				: s == 11 ? (uint64) sift_f2_scope_ops.readable(rel) : s == 12 ? (uint64) (rel->rd_index != NULL && sift_scope_stamp_key_of(rel, (int) a->i[0]))
				: (uint64) (uintptr_t) (a->p[1] = (void *) (sift_scope_specs(rel)->s[(int) a->i[0]]));
		if (s == 14)
			return (a->p[1] = (void *) rel->rd_index->indkey.values), (uint64) rel->rd_index->indnkeyatts;
		if (s == 15) {
			double		rt = rel->rd_rel->reltuples;
			memcpy(&a->u[2], &rt, sizeof(rt));
			return rel->rd_rel->relispartition;
		}
		if (s == 16) {
			Form_pg_attribute att = TupleDescAttr(rel->rd_att, (int) a->i[0] - 1);
			*a = (F2ScopeArgs) {.p = {rel, NameStr(att->attname)}, .u = {16, att->atttypid, att->attcollation, att->attbyval}, .i = {a->i[0], att->attlen, (unsigned char) att->attalign}};
		} else if (s == 21) {
			const SiftF2Rel *f = sift_f2_rel(rel);
			return f->spec.time_cols[0] == f->spec.time_col ? ((a->i[0] = 0), (a->i[1] = f->time_unit[0]), 1ULL)
				: f->spec.time_cols[1] == f->spec.time_col ? ((a->i[0] = 1), (a->i[1] = f->time_unit[1]), 1ULL) : 0ULL;
		} else
			return s == 17 ? (uint64) (rel->rd_index != NULL ? rel->rd_index->indrelid : InvalidOid) : s == 18 ? (uint64) RelationGetDescr(rel)->natts
				: s == 19 ? (uint64) IndexRelationGetNumberOfKeyAttributes(rel) : s == 20 ? (uint64) rel->rd_indoption[(int) a->i[0]]
				: s == 22 ? (uint64) sift_f2_scoped(rel) : s == 23 ? (uint64) (uintptr_t) (a->p[1] = (void *) sift_scope_specs(rel))
				: s == 24 ? (uint64) sift_index_quarantined(rel) : s == 25 ? (uint64) sift_index_ready(rel)
				: s == 26 ? (uint64) sift_meta_is_f2(rel) : (uint64) (uintptr_t) (a->p[1] = RelationGetDescr(rel));
	} else if (op == 21) {
		if (s == 0) {
			Relation	r = (Relation) a->p[0];
			*a = (F2ScopeArgs) {.p = {r}, .u = {0, r != NULL && r->rd_rel->relam == sift_catalog()->scope_am, r != NULL ? (uint16) sift_meta_resolve_minor(r) : 0, sift_f24_ext_write_allowed(), sift_f25_write_allowed()}};
		} else
			return s == 1 ? (uint64) (sift_f24_ext_write_allowed() && SIFT_COL_META((const Page) a->p[0])->common.format_minor >= SIFT_F2_FMT_2_4)
				: s == 2 ? (uint64) (uintptr_t) (a->p[1] = (void *) SIFT_COL_META((const Page) a->p[0]))
				: s == 3 ? sift_col_meta_read((Relation) a->p[0]).manifest_version
				: s == 4 ? sift_col_meta_read((Relation) a->p[0]).common.compat_flags
				: (uint64) sift_col_meta_read((Relation) a->p[0]).high_water;
	} else if (op == 22) {
		const SiftF2Store *st = (const SiftF2Store *) (s == 0 ? a->p[1] : a->p[0]);
		if (s == 0) {
			memcpy(a->p[2], &((Relation) a->p[0])->rd_locator, sizeof(RelFileLocator));
			a->u[1] = st->schema_hash;
			a->u[2] = st->schema->hash;
			a->u[3] = sift_f2s_is_table(st);
			a->i[0] = st->ncols;
			a->p[3] = (void *) st->schema->cols;
		} else if (s == 1)
			*a = (F2ScopeArgs) {.p = {a->p[0]}, .i = {st->spec.time_cols[0], st->spec.time_cols[1], st->spec.time_col}};
		else if (s == 2)
			*(SiftF2Rel *) a->p[1] = sift_f2_store_rel(st);
		else if (s == 3)
			*a = (F2ScopeArgs) {.i = {((const SiftF2Rel *) a->p[0])->nkey, ((const SiftF2Rel *) a->p[0])->nkey > 0 ? ((const SiftF2Rel *) a->p[0])->key_cols[0] : -1}};
		else
			return s == 4 ? (uint64) st->natts : (uint64) (uintptr_t) (a->p[1] = (void *) st->schema);
	} else if (op == 23) {
		if (s == 1 || s == 2) {
			SiftPart   *part = (SiftPart *) a->p[0];
			a->p[2] = part->read_page;
			a->u[2] = part->read_page_mask;
			if (s == 2 || part->read_page == NULL)
				sift_part_set_read_page(part, (SiftPartReadPage *) a->p[1], (uint8) a->u[1]);
		} else if (s == 5 || s == 6) {
			a->p[1] = s == 5 ? (void *) ((const SiftPlanSnapshot *) a->p[0])->scopes : NULL;
			a->i[0] = s == 5 ? ((const SiftPlanSnapshot *) a->p[0])->nscopes : ((const IndexInfo *) a->p[0])->ii_ParallelWorkers;
			a->u[1] = s == 6 ? ((const IndexInfo *) a->p[0])->ii_Concurrent : 0;
		} else if (s == 8) {
			const SiftF2ColMap *m = (const SiftF2ColMap *) a->p[0];
			int			lf = (int) a->i[0];
			*a = (F2ScopeArgs) {.i = {lf, m == NULL ? lf : m->phys_col[lf], m == NULL ? SIFT_CMAP_DIRECT : (int) m->mode[lf]}, .u = {8, m == NULL ? 0 : m->missing_null[lf]}};
		} else
			return s == 0 ? (uint64) ((const SiftPart *) a->p[0])->header_blk : s == 3 ? (uint64) sift_part_granule_hdrlen((const SiftPart *) a->p[0])
				: s == 4 ? (uint64) ((const SiftPreaggPart *) a->p[0])->hdr.ngranules
				: (uint64) (((const SiftPartitionEntry *) a->p[0])->l0_count == 0 && sift_partentry_has_l1_count((const SiftPartitionEntry *) a->p[0]) && sift_partentry_l1_count((const SiftPartitionEntry *) a->p[0]) == 0);
	} else if (op == 24)
		return s == 0 ? (uint64) sift_f2s_is_table((const SiftF2Store *) a->p[0]) : s == 1 ? (uint64) sift_scope_list_meas_slots((const SiftScopeListMeasures *) a->p[0])
			: s == 2 ? (uint64) (int64) sift_f2_delta_attnum((const SiftF2Store *) a->p[0], (int) a->i[0]) : s == 3 ? (uint64) (int64) sift_col_def_value_lanes((const SiftColDef *) a->p[0])
			: s == 4 ? (uint64) sift_rowbuf_is_group((const SiftRowBuf *) a->p[0], (int) a->i[0]) : s == 5 ? (uint64) sift_u64set_has((const SiftU64Set *) a->p[0], a->u[1])
			: s == 6 ? (uint64) sift_col_def_is_present((const SiftColDef *) a->p[0]) : s == 7 ? (uint64) (int64) sift_scope_njournals((const SiftScopeSpec *) a->p[0])
			: s == 8 ? (uint64) ((sift_f2s_int_type((Oid) a->u[1]) || sift_keymap_type((Oid) a->u[1])) && (sift_scope_word_type((Oid) a->u[2]) || sift_keymap_type((Oid) a->u[2])))
			: s == 9 ? (uint64) sift_preagg_dv_current((const SiftDerivedRecord *) a->p[0], (const SiftPartDesc *) a->p[1])
			: s == 10 ? (uint64) sift_derived_is_slice((const SiftDerivedRecord *) a->p[0]) : s == 11 ? (uint64) sift_derived_granule_span((const SiftDerivedRecord *) a->p[0])
			: s == 12 ? (uint64) sift_derived_payload_slot((const SiftDerivedRecord *) a->p[0], (uint32) a->u[1])
			: s == 13 ? (uint64) sift_pag_cell_size((const SiftPreaggCubeDesc *) a->p[0]) : s == 14 ? (uint64) sift_pdel_idx_may_hit_granule((const SiftPendDelIndex *) a->p[0], (const SiftTidIndexEntry *) a->p[1])
			: s == 15 ? (uint64) sift_pdel_idx_has((const SiftPendDelIndex *) a->p[0], a->u[1])
			: s == 16 ? (uint64) (a->p[0] != NULL && ((const SiftPendDelIndex *) a->p[0])->n > 0 && !sift_part_tid_excludes((const SiftPartDesc *) a->p[1], ((const SiftPendDelIndex *) a->p[0])->tid_min, ((const SiftPendDelIndex *) a->p[0])->tid_max))
			: s == 17 ? (uint64) (uintptr_t) (a->p[1] = (void *) sift_f2_delta_ops.changes(a->p[0], (uint32) a->u[1])) : s == 18 ? (uint64) sift_cdi_gran_remaps((const SiftColDeltaGranMap *) a->p[0])
			: s == 19 ? (uint64) sift_f2_l0_bounds_wanted((const SiftPartTailView *) a->p[1], (const SiftF2KeySet *) a->p[2], NULL, sift_f2_spec_key_sig(&((const SiftF2Store *) a->p[0])->spec))
			: s == 20 ? (uint64) sift_scope_reconcile_should_rebuild((const SiftScopeReconcileCost *) a->p[0])
			: s == 21 ? sift_tail_blocks_from((const SiftExtent *) a->p[0], (uint32) a->u[1], (BlockNumber) a->u[2]) : (uint64) sift_f2_path_tag_exact((uint8) a->u[1]);
	else if (op == 25) {
		if (s <= 2)
			s == 0 ? table_close((Relation) a->p[0], a->u[1] != 0 ? AccessShareLock : NoLock)
				: s == 1 ? relation_close((Relation) a->p[0], a->u[1] != 0 ? AccessShareLock : NoLock)
				: index_close((Relation) a->p[0], a->u[1] != 0 ? AccessShareLock : NoLock);
		else if (s == 3)
			a->u[1] != 0 ? sift_buffile_close_unwind((BufFile *volatile *) a->p[0]) : sift_buffile_close((BufFile *volatile *) a->p[0]);
		else if (s == 4)
			BufFileDeleteFileSet((FileSet *) a->p[0], (const char *) a->p[1], true);
		else if (s == 5)
			FileClose((File) a->i[0]);
		else if (s == 6)
			sift_f2_spans_release((SiftF2Spans *) a->p[0]);
		else if (s == 7 && a->p[0] != NULL)
			sift_col_delta_part_map_free((SiftColDeltaPartMap *) a->p[0]);
		else if (s == 8)
			sift_f2_delta_ops.close((SiftDeltaReader *) a->p[0]);
		else if (s == 9)
			sift_fsm_note_orphans(&((Relation) a->p[0])->rd_locator);
		else if (s == 10)
			sift_delta_stats_merge((SiftDeltaStats *) a->p[0], (const SiftDeltaStats *) a->p[1]);
		else if (s == 11)
			list_free_deep((List *) a->p[0]);
		else if (s == 12)
			sift_horizon_vacuum_read_end((Relation) a->p[0]);
		else if (s == 13)
			sift_horizon_read_unguard((Relation) a->p[0], a->u[1] != 0);
	} else if (op == 26) {
		Relation	rel = (Relation) a->p[0], ix = (Relation) a->p[1];
		Snapshot	snap = (Snapshot) a->p[2];
		*(CProbeEnv *) a->p[3] = (CProbeEnv) {
			.relid = RelationGetRelid(rel), .ix_oid = RelationGetRelid(ix), .rel_loc = rel->rd_locator, .ix_loc = ix->rd_locator,
			.rel_hash = sift_f2_rel_hash(rel), .ix_hash = sift_f2_rel_hash(ix), .curcid = snap->curcid, .cmd_id = GetCurrentCommandId(false),
			.nest_level = GetCurrentTransactionNestLevel(), .sub_xid = GetCurrentSubTransactionId(), .top_xid = GetTopTransactionIdIfAny(),
			.is_mvcc = snap->snapshot_type == SNAPSHOT_MVCC, .is_serializable = IsolationIsSerializable()
		};
	} else if (op == 27) {
		const SiftScopeStorage *st = (const SiftScopeStorage *) a->p[0];
		Relation	heap = (Relation) a->p[1];
		CParBgPolicyEnv *out = (CParBgPolicyEnv *) a->p[2];
		*out = (CParBgPolicyEnv) {
			.standalone = st->base != st->summaries, .paced = sift_worker_paced(), .max_parallel_maint = max_parallel_maintenance_workers,
			.max_parallel = max_parallel_workers, .rel_pw = RelationGetParallelWorkers(heap, -1),
			.blocked = AmAutoVacuumWorkerProcess() || !IsUnderPostmaster || RecoveryInProgress() || IsInParallelMode() || IsParallelWorker() || IsSubTransaction() ||
				RelationUsesLocalBuffers(heap) || RelationUsesLocalBuffers(st->base) || RelationUsesLocalBuffers(st->summaries) || max_parallel_workers <= 0 ||
				max_parallel_maintenance_workers <= 0 || sift_maint_step_lock_waiter() || !CheckRelationLockedByMe(heap, AccessShareLock, true) ||
				!CheckRelationLockedByMe(st->base, AccessShareLock, true) || !CheckRelationLockedByMe(st->summaries, AccessShareLock, true) ||
				(MyBackendType == B_BG_WORKER && (MyBgworkerEntry == NULL || (MyBgworkerEntry->bgw_flags & BGWORKER_BACKEND_DATABASE_CONNECTION) == 0))
		};
		if (out->paced && (out->maint_async_enabled = sift_maint_async_enabled())) {
			SiftMaintDiag diag = sift_maint_diag();
			out->diag_configured_max = diag.configured_max;
			out->diag_effective_max = diag.effective_max;
		}
	} else if (op == 28) {
		uint64		p = 0;
		if (s == 0) {
			MemoryContext cx = sift_col_plan_memo(&p);
			Snapshot	sn = (Snapshot) a->p[2];
			*a = (F2ScopeArgs) {.u = {0, (IsolationIsSerializable() ? 1U : 0U) | ((sn != NULL && sn->snapshot_type == SNAPSHOT_MVCC) ? 2U : 0U) | (cx != NULL ? 4U : 0U), p, RelationGetRelid((Relation) a->p[0]), a->p[1] != NULL ? RelationGetRelid((Relation) a->p[1]) : InvalidOid, SharedInvalidMessageCounter, GetCurrentCommandId(false), sn != NULL ? sn->curcid : 0}};
		} else if (s == 1)
			return sift_col_plan_memo(&p) == NULL ? 0 : ((a->u[1] = p), (a->u[2] = SharedInvalidMessageCounter), (a->u[3] = (uint32) GetCurrentCommandId(false)), 1ULL);
		else
			*a = (F2ScopeArgs) {.u = {2, sift_explain_wanted((ExplainState *) a->p[0]), ((ExplainState *) a->p[0])->format == EXPLAIN_FORMAT_TEXT}};
	} else if (op == 29)
		return s == 0 ? (uint64) list_member_int((const List *) a->p[0], (int) a->i[0])
			: s == 3 ? (uint64) (int64) intVal(a->p[0]) : s == 4 ? (uint64) (uintptr_t) (a->p[1] = strVal(a->p[0]))
			: s == 5 ? (uint64) (int64) ((const Var *) a->p[0])->varattno
			: sift_cd_att_bit((int) a->i[0] + FirstLowInvalidHeapAttributeNumber);
	else if (op == 30) {
		if (s == 0)
			sift_syscache_register(RELOID, f2b_probe_inval_cb, (Datum) 0);
		else if (s == 1)
			(sift_xact_callback(f2b_un_xact_cb, NULL), sift_subxact_callback(f2b_un_subxact_cb, NULL));
		else if (s == 2)
			sift_xact_touch();
		else if (s == 3)
			(memcpy(a->p[1], &((Relation) a->p[0])->rd_locator, sizeof(RelFileLocator)), (a->u[1] = GetCurrentSubTransactionId()));
		else if (s == 4)
			(sift_xact_callback(f2b_br_xact_cb, NULL), sift_subxact_callback(f2b_br_subxact_cb, NULL));
		else if (s == 5) {
			LockRelId	lr;
			memcpy(&lr, &a->u[1], sizeof(lr));
			sift_horizon_vacuum_read_end_lockrel(lr);
		} else if (s == 6 && !w6a_exit_registered)
			(sift_shm_register_before_exit(w6a_bridge_exit_cb, 0), (w6a_exit_registered = true));
		else if (s == 7) {
			sift_xact_touch();
			if (!w6a_xact_registered)
				(sift_xact_callback(w6a_bridge_xact_cb, NULL), sift_subxact_callback(w6a_bridge_subxact_cb, NULL), (w6a_xact_registered = true));
		} else if (s == 8 && !w6b_par_exit_reg)
			(sift_shm_register_before_exit(w6b_par_exit_cb, 0), (w6b_par_exit_reg = true));
		else if (s == 9)
			a->u[1] != 0 ? cancel_on_dsm_detach(((SiftParLeader *) a->p[0])->pcxt->seg, w6b_par_detach_cb, PointerGetDatum(a->p[1])) : on_dsm_detach(((SiftParLeader *) a->p[0])->pcxt->seg, w6b_par_detach_cb, PointerGetDatum(a->p[1]));
		else if (s == 10 || s == 11)
			s == 10 ? SharedFileSetInit((SharedFileSet *) a->p[0], ((SiftParLeader *) a->p[1])->pcxt->seg) : SharedFileSetAttach((SharedFileSet *) a->p[0], (dsm_segment *) a->p[1]);
	} else if (op == 31) {
		if (s == 0)
			a->p[0] = w6a_bridge_payload(w6a_bridge_shm);
		else if (s == 1)
			return (uint64) (int64) (hash_bytes((const unsigned char *) a->p[0], sizeof(RelFileLocator)) % SIFT_BRIDGE_NSTRIPES);
		else if (s == 2)
			f2s_bridge_lock_acquire((int32) a->i[0], a->u[1] != 0, a->u[2] != 0);
		else if (s == 3)
			a->u[1] != 0 ? LWLockRelease(&w6a_bridge_shm->lock[(int32) a->i[0]]) : sift_shm_unlock(&w6a_bridge_shm->lock[(int32) a->i[0]]);
		else if (s == 4)
			ConditionVariablePrepareToSleep(&w6a_bridge_shm->cv[(int32) a->i[0]]);
		else if (s == 5)
			ConditionVariableTimedSleep(&w6a_bridge_shm->cv[(int32) a->i[0]], (int32) a->i[1], PG_WAIT_EXTENSION);
		else if (s == 6)
			ConditionVariableCancelSleep();
		else if (s == 7)
			ConditionVariableBroadcast(&w6a_bridge_shm->cv[(int32) a->i[0]]);
	} else if (op == 32) {
		if (s == 0)
			return f2s_lineage_lock_try((Relation) a->p[0]);
		if (s == 1)
			UnlockPage((Relation) a->p[0], SIFT_F2_LINEAGE_LOCK_BLKNO, ExclusiveLock);
		else if (s == 2)
			UnlockRelationOid((Oid) a->u[1], AccessShareLock);
		else if (s == 3) {
			if (a->p[0] != NULL)
				relation_close((Relation) a->p[0], NoLock);
			if (a->u[2] != 0)
				UnlockRelationOid((Oid) a->u[1], AccessShareLock);
		}
	} else if (op == 33) {
		if (s == 0) {
			const int	idx[5] = {PROGRESS_CREATEIDX_PHASE, PROGRESS_CREATEIDX_TUPLES_TOTAL, PROGRESS_CREATEIDX_TUPLES_DONE, PROGRESS_SCAN_BLOCKS_TOTAL, PROGRESS_SCAN_BLOCKS_DONE};
			const int64 vals[5] = {PROGRESS_CREATEIDX_PHASE_BUILD, (int64) a->u[2], 0, (int64) a->u[1], 0};
			pgstat_progress_update_multi_param(5, idx, vals);
		} else if (s == 1) {
			sift_progress_build_rows((uint32) a->u[1]);
			if (a->u[3] != 0) {
				pgstat_progress_parallel_incr_param(PROGRESS_CREATEIDX_TUPLES_DONE, (uint32) a->u[1]);
				if (a->u[2] > 0)
					pgstat_progress_parallel_incr_param(PROGRESS_SCAN_BLOCKS_DONE, a->u[2]);
			}
		} else if (s == 2 && !((Relation) a->p[0])->rd_rel->relispartition)
			pgstat_progress_incr_param(PROGRESS_CREATEIDX_PARTITIONS_DONE, 1);
		else if (s == 3)
			pgstat_progress_parallel_incr_param(PROGRESS_CREATEIDX_PARTITIONS_DONE, 1);
		else if (s == 4) {
			const int	idx[2] = {PROGRESS_CREATEIDX_PARTITIONS_TOTAL, PROGRESS_CREATEIDX_PARTITIONS_DONE};
			const int64 vals[2] = {a->i[0], 0};
			bool		is_p = ((Relation) a->p[0])->rd_rel->relispartition;
			if (!is_p)
				pgstat_progress_update_multi_param(2, idx, vals);
			return is_p;
		}
	}
	return 0;
}

/* ---- Throwing PG Leaf Dispatcher Part A (SIFT_HOST_TRY) ---- */

static void f2s_op_a_err(uint64 s, F2ScopeArgs *a) {
	if (s == 0)
		SIFT_SEG_CORRUPT((Relation) a->p[0], a->u[1], "%s", (const char *) a->p[1]);
	else if (s == 1)
		SIFT_CORRUPT((Relation) a->p[0], "%s", (const char *) a->p[1]);
	else if (s == 2)
		SIFT_DAMAGE_OTHER_DATA(errmsg("%s", (const char *) a->p[0]), errhint("%s", (const char *) a->p[1]));
	else if (s == 3)
		SIFT_INVARIANT(false, "%s", (const char *) a->p[0]);
	else if (s == 4)
		ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("invalid scope %s: \"%s\"", (const char *) a->p[0], (const char *) a->p[1])));
	else if (s == 5)
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("scope \"%s\" of %s \"%s\" has a member key that is not an integer, text, varchar or uuid column", (const char *) a->p[0], a->u[1] != 0 ? "table" : "index", RelationGetRelationName((Relation) a->p[1])), errhint("Declare the scope over an integer member column, or a text, varchar or uuid one of an index.")));
	else if (s == 6)
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("%s", (const char *) a->p[0]), errdetail("%s", (const char *) a->p[1])));
	else if (s == 7)
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("scope dims exceed the cube capacity or include an unsupported column"), errhint("Choose fewer low-cardinality dimensions or use dims = 'auto'.")));
	else if (s == 8) {
		const char *name = RelationGetRelationName((Relation) a->p[0]), *hint = "Run VACUUM on the table: it builds the summary again.";
		if (a->u[1] == 3)
			ereport(ERROR, (errcode(ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE), errmsg("the summary of scope %d of \"%s\" is of the columns the table had before it was altered", (int) a->i[0], name), errhint("%s", hint)));
		if (a->u[1] == 4)
			ereport(ERROR, (errcode(ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE), errmsg("the summary of scope %d of \"%s\" describes part %llu, which a compaction has replaced", (int) a->i[0], name, (unsigned long long) a->u[2]), errhint("%s", hint)));
		ereport(ERROR, (errcode(ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE), errmsg("the summary of scope %d of \"%s\" does not serve that NULL filter", (int) a->i[0], name), errhint("%s", hint)));
	} else if (s == 9)
		ereport(ERROR, (errcode(ERRCODE_INSUFFICIENT_RESOURCES), errmsg("scope refresh step budget is too small to publish"), errdetail("step budget " UINT64_FORMAT " bytes cannot cover publication cost " UINT64_FORMAT " bytes", a->u[1], a->u[2])));
	else if (s == 10)
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("the pairs of scope \"%s\" are not integers or strings", (const char *) a->p[0]), errhint("Format major 2 summarizes scopes whose member is an integer, text, varchar or uuid column and whose key is an integer, date, timestamp, timestamptz, text, varchar or uuid column.")));
	else if (s == 11)
		ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("invalid scope WHERE %s: \"%s\"", (const char *) a->p[0], (const char *) a->p[1])));
	else if (s == 12)
		ereport(ERROR, (errcode(ERRCODE_INVALID_OBJECT_DEFINITION), errmsg("unsupported sift_scope index definition"), errdetail("%s", (const char *) a->p[0])));
	else if (s == 13)
		ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg("%s: %m", (const char *) a->p[0])));
	else if (s == 14)
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("scope build needs %zu bytes for projected granule data", (Size) a->u[1]), errhint("Raise maintenance_work_mem.")));
	else if (s == 15)
		ereport(ERROR, (errcode(ERRCODE_DISK_FULL), errmsg("sift test: the in-place flip of a prebuilt summary fails with a page locked (scope_flip)")));
}

static void f2s_op_a_io_part(uint32 op, uint64 s, F2ScopeArgs *a) {
	if (op == 20) {
		if (s <= 2) {
			MemoryContext old = a->p[0] != NULL ? MemoryContextSwitchTo((MemoryContext) a->p[0]) : NULL;
			FileSet    *fs = a->u[1] != 0 ? &((SharedFileSet *) a->p[1])->fs : (FileSet *) a->p[1];
			a->p[3] = s == 0 ? BufFileCreateTemp(false) : s == 1 ? BufFileCreateFileSet(fs, (const char *) a->p[2]) : BufFileOpenFileSet(fs, (const char *) a->p[2], O_RDONLY, false);
			if (old != NULL)
				MemoryContextSwitchTo(old);
			if (s == 0 && a->p[1] != NULL)
				(void) sift_mem_used((SiftMemTracker *) a->p[1]);
		} else if (s == 3)
			BufFileWrite((BufFile *) a->p[0], a->p[1], (Size) a->u[1]);
		else if (s == 4)
			BufFileReadExact((BufFile *) a->p[0], a->p[1], (Size) a->u[1]);
		else if (s == 5) {
			BufFile *volatile p = *(BufFile **) a->p[0];
			if (a->u[1] == 2 && p != NULL)
				BufFileExportFileSet(p);
			if (a->u[1] == 1)
				sift_buffile_close_unwind(&p);
			else if (p != NULL || a->u[1] == 0)
				sift_buffile_close(&p);
			*(BufFile **) a->p[0] = p;
		}
	} else if (op == 21) {
		if (s == 0) {
			FileSet    *fs = (FileSet *) a->p[0];
			MemoryContextCallback *cb = a->p[1] != NULL ? (MemoryContextCallback *) a->p[1] : palloc_object(MemoryContextCallback);
			FileSetInit(fs);
			*cb = (MemoryContextCallback) {.func = a->u[1] != 0 ? pg_pair_drop_cb : pg_store_fs_cleanup, .arg = fs};
			MemoryContextRegisterResetCallback(a->p[2] != NULL ? (MemoryContext) a->p[2] : CurrentMemoryContext, cb);
		} else if (s == 1 || s == 2)
			a->i[0] = s == 1 ? FileSetCreate((FileSet *) a->p[0], (const char *) a->p[1]) : FileSetOpen((FileSet *) a->p[0], (const char *) a->p[1], O_RDONLY);
		else if (s == 3) {
			CHECK_FOR_INTERRUPTS();
			if (a->u[3] != 0 ? (FileWrite((File) a->i[0], a->p[0], (Size) a->u[1], (off_t) a->i[1], WAIT_EVENT_BUFFILE_WRITE) != (int) a->u[1])
				: (FileRead((File) a->i[0], a->p[0], (Size) a->u[1], (off_t) a->i[1], WAIT_EVENT_BUFFILE_READ) != (int) a->u[1]))
				ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg(a->u[3] != 0 ? "could not write scope pair page: %m" : "could not read scope pair page: %m")));
		}
	} else if (op == 22) {
		SiftScopeSpill *w = (SiftScopeSpill *) a->p[0];
		if (s == 0)
			sift_scope_spill_init(w, (BufFile *) a->p[1], (MemoryContext) a->p[2], "scope summary");
		else if (s == 1)
			sift_scope_spill_append(w, a->p[1], a->u[1]);
		else if (s == 2)
			sift_scope_spill_seal(w);
		else if (s == 3)
			sift_scope_spill_seek(w, a->u[1]);
		else if (s == 4)
			sift_scope_spill_position(w, (BufFile *) a->p[1], a->u[1]);
		else if (s == 5)
			sift_scope_spill_read(w, a->u[1], a->u[2], a->p[1]);
		else if (s == 6)
			sift_scope_spill_free(w);
		else if (s == 7)
			sift_colz_require((int) a->i[0], (const char *) a->p[0]);
		else if (s == 8)
			(sift_colz_require(SIFT_CC_ALG_ZSTD, "scope route chunk"), (a->u[3] = sift_colz_decompress(SIFT_CC_ALG_ZSTD, (const char *) a->p[0], (Size) a->u[1], (char *) a->p[1], (Size) a->u[2])));
		else if (s == 9)
			a->u[2] = sift_opt_stream_verify_v2((const SiftScopeSection *) a->p[0], (const SiftScopeSection *) a->p[1], (uint32) a->u[1]);
		else if (s == 10)
			sift_spool_write((SiftSpool *) a->p[0], a->p[1], (Size) a->u[1]);
		else if (s == 11)
			sift_spool_rewind((SiftSpool *) a->p[0]);
		else if (s == 12)
			sift_spool_read((SiftSpool *) a->p[0], a->p[1], (Size) a->u[1]);
		else if (s == 13)
			a->p[0] = sift_spool_budget((Size) a->u[1]);
		else if (s == 14)
			sift_spool_close((SiftSpool *) a->p[0]);
	} else if (op == 30) {
		if (s == 0) {
			Relation	rel = (Relation) a->p[0];
			SiftSecFill fill;
			SiftSecInput sec = {.tag = (uint16) a->u[2], .flags = (uint16) a->u[3], .data = a->p[1], .len = a->u[4], .fill_arg = a->p[3]};
			SiftPartIn	in = {.part_gen = a->u[1], .granule_rows = SIFT_GRANULE_ROWS, .inline_extent_cap = -1, .min_xid = sift_xid_to_fxid(FrozenTransactionId), .max_xid = sift_xid_to_fxid(FrozenTransactionId), .bulk_tail = a->u[5] != 0};
			if (a->i[0] < 0) {
				memcpy(&fill, &a->p[2], sizeof(fill));
				sec.fill = fill;
				in.sections = &sec;
				in.nsections = 1;
				*(SiftPartDesc *) a->p[4] = sift_part_write(rel, &in);
			} else {
				BufferAccessStrategy ring = GetAccessStrategy(BAS_BULKWRITE), prev = sift_maint_ring;
				SiftPartDesc d = {0};
				in.flags = SIFT_PART_FLAG_SCOPE;
				in.nrows = (uint32) a->u[2];
				in.sections = (const SiftSecInput *) a->p[1];
				in.nsections = (int) a->i[0];
				sift_maint_ring = ring;
				PG_TRY();
				{
					d = sift_part_write(rel, &in);
				}
				PG_CATCH();
				{
					sift_maint_ring = prev;
					FreeAccessStrategy(ring);
					sift_fsm_note_orphans(&rel->rd_locator);
					PG_RE_THROW();
				}
				PG_END_TRY();
				sift_maint_ring = prev;
				FreeAccessStrategy(ring);
				*(SiftPartDesc *) a->p[2] = d;
			}
		} else if (s == 1) {
			SiftPart   *part = (SiftPart *) a->p[0];
			if (a->u[1] != 0)
				((a->p[1] = part->read_page), (a->u[2] = part->read_page_mask), sift_part_set_read_page(part, palloc0(sizeof(*part->read_page)), 0));
			else
				sift_part_set_read_page(part, (SiftPartReadPage *) a->p[1], (uint8) a->u[2]);
		} else if (s == 2)
			a->u[2] = sift_manifest_new_gen((Relation) a->p[0], a->u[1]);
		else if (s == 3) {
			int			np = 0;
			a->p[2] = sift_manifest_read_parts((Relation) a->p[0], (const SiftPartitionEntry *) a->p[1], &np);
			a->i[0] = np;
		} else if (s == 4)
			*(SiftManifestRead *) a->p[1] = sift_manifest_read_range((Relation) a->p[0], NULL, NULL);
		else if (s == 5)
			(void) sift_manifest_any_partition((Relation) a->p[0], pg_abs_find_cb, a->p[1]);
		else if (s == 6) {
			Relation	rel = (Relation) a->p[0];
			SiftStructRead rd;
			bool		(*cb) (Relation, const SiftPartitionEntry *, const SiftPartTailView *, uint64, void *);
			bool volatile any = false;
			if (a->u[1] != 0)
				cb = w5b_delta_overlaps_cb;
			else
				memcpy(&cb, &a->p[1], sizeof(cb));
			sift_struct_read_begin(rel, &rd);
			PG_TRY();
			{
				SiftManifestWalk w = sift_manifest_walk_open(&rd);
				a->u[2] = w.version;
				any = (a->u[1] == 0 || a->u[3] == 0 || a->u[3] == w.version) ? sift_manifest_walk_partitions(&w, cb, a->p[2]) : true;
				sift_manifest_walk_close(&w);
			}
			PG_FINALLY();
			{
				sift_struct_read_end(&rd);
			}
			PG_END_TRY();
			a->u[4] = any;
		} else if (s == 7) {
			void		(*cb) (void *);
			memcpy(&cb, &a->p[2], sizeof(cb));
			sift_tail_write_preferred((Relation) a->p[0], (const SiftExtent *) a->p[1], (int) a->i[0], cb, a->p[3]);
		} else if (s == 8)
			a->u[1] = U64FromFullTransactionId(sift_horizon((Relation) a->p[0]));
		else if (s == 9)
			sift_horizon_vacuum_read_begin((Relation) a->p[0]);
		else if (s == 10) {
			Relation	rel = (Relation) a->p[0];
			sift_xact_touch();
			sift_horizon_vacuum_read_pin(rel);
			memcpy(&a->u[1], &rel->rd_lockInfo.lockRelId, sizeof(LockRelId));
			a->u[2] = GetCurrentSubTransactionId();
		} else if (s == 11)
			a->u[1] = sift_horizon_read_guard((Relation) a->p[0]);
		else if (s == 12)
			sift_vacuum_delay_point();
		else if (s == 13)
			sift_f2_pace_pay();
		else if (s == 14) {
			if (w6a_bridge_shm == NULL) {
				const Size	total = MAXALIGN(sizeof(BridgeShmHdr)) + (Size) a->u[2];
				w6a_bridge_total = total;
				w6a_bridge_shm = a->u[1] != 0 ? sift_dsm_try(SIFT_BRIDGE_DSM_NAME, total, w6a_bridge_init) : sift_dsm_find(SIFT_BRIDGE_DSM_NAME, NULL);
				if (w6a_bridge_shm != NULL)
					sift_tranche_register(w6a_bridge_shm->tranche, "sift_scope_bridge");
			}
			a->p[0] = w6a_bridge_payload(w6a_bridge_shm);
		}
	}
}

SiftStatus sift_f2s_pg_op_a(uint32 op, F2ScopeArgs *a, SiftErrBuf *err) {
	SiftStatus	st = SIFT_STATUS_OK;
	uint64		s = a->u[0];
	SIFT_HOST_TRY(err, st)
	{
		if (op == 0)
			f2s_op_a_err(s, a);
		else if (op == 1) {
			if (s == 1)
				SIFT_F2_GATE(SIFT_F2_GATE_SCOPE);
			else if (s == 2)
				SIFT_F2_GATE(SIFT_F2_GATE_SCOPE_LOOKUP);
			else if (s == 3)
				SIFT_F2_GATE(SIFT_F2_GATE_SCOPE_HANDOFF);
			else if (s == 4)
				SIFT_F2_GATE(SIFT_F2_GATE_SCOPE_HANDOFF_END);
			else if (s == 5)
				SIFT_F2_GATE(SIFT_F2_GATE_SCOPE_NEXT);
			else if (s == 6)
				SIFT_F2_GATE(SIFT_F2_GATE_BUILD_SCAN);
			else if (s == 7)
				SIFT_F2_GATE(SIFT_F2_GATE_SCOPE_DELTAS);
		} else if (op == 2) {
			if (s == 0) {
				void		(*fn) (void *, uint64, uint64, void *);
				memcpy(&fn, &a->p[0], sizeof(fn));
				fn(a->p[1], a->u[1], a->u[2], a->p[2]);
			} else if (s == 1) {
				void		(*fn) (void *, const void *, uint64);
				memcpy(&fn, &a->p[0], sizeof(fn));
				fn(a->p[1], a->p[2], a->u[1]);
			} else if (s == 2) {
				void		(*fn) (void *, uint64, const void *, uint64);
				memcpy(&fn, &a->p[0], sizeof(fn));
				fn(a->p[1], a->u[1], a->p[2], a->u[2]);
			} else if (s == 3) {
				void		(*fn) (void *, uint64, uint64, uint16);
				memcpy(&fn, &a->p[0], sizeof(fn));
				fn(a->p[1], a->u[1], a->u[2], (uint16) a->u[3]);
			} else if (s == 4) {
				bool		(*fn) (void *, uint64, uint64, uint16);
				memcpy(&fn, &a->p[0], sizeof(fn));
				a->u[4] = fn(a->p[1], a->u[1], a->u[2], (uint16) a->u[3]);
			} else if (s == 5) {
				bool		(*fn) (void *, int64, SiftScopeSpan, SiftScopeCubeAcc *);
				memcpy(&fn, &a->p[0], sizeof(fn));
				a->u[1] = fn(a->p[1], a->i[0], *(const SiftScopeSpan *) a->p[2], (SiftScopeCubeAcc *) a->p[3]);
			} else if (s == 6)
				a->u[1] = ((SiftF2Scope *) a->p[0])->entity.owns(((SiftF2Scope *) a->p[0])->entity.arg, a->i[0], a->i[1]);
		} else if (op == 10) {
			if (s <= 2)
				a->p[2] = s == 0 ? (a->u[1] != 0 ? AllocSetContextCreateInternal((MemoryContext) a->p[0], (const char *) a->p[1], ALLOCSET_SMALL_SIZES) : sift_mem_allocset_create((MemoryContext) a->p[0], (const char *) a->p[1]))
					: s == 1 ? sift_mem_allocset_exact_create((MemoryContext) a->p[0], (const char *) a->p[1])
					: sift_cache_create_context_in(CurrentMemoryContext, (const char *) a->p[0]);
			else if (s == 3 || s == 5 || s == 6)
				s == 3 ? sift_mem_delete_release((MemoryContext) a->p[0]) : s == 5 ? MemoryContextDelete((MemoryContext) a->p[0]) : MemoryContextReset((MemoryContext) a->p[0]);
			else if (s == 4) {
				MemoryContextCallback *cb = MemoryContextAllocZero((MemoryContext) a->p[0], sizeof(*cb));
				if (a->u[1] != 0)
					cb->func = f2b_br_mcxt_cb;
				else
					memcpy(&cb->func, &a->p[1], sizeof(cb->func));
				cb->arg = a->p[2];
				MemoryContextRegisterResetCallback((MemoryContext) a->p[0], cb);
			}
		} else if (op == 11) {
			if (s == 0) {
				/* check-memory: allow bounded to one granule record or fused build header */
				void	   *p = MemoryContextAllocHuge(CurrentMemoryContext, (Size) a->u[1]);
				if (a->u[2] != 0)
					memset(p, 0, (Size) a->u[1]);
				a->p[0] = p;
			} else if (s == 1)
				/* check-memory: allow fused build header holds pair maps and dim plans */
				a->p[0] = repalloc_huge(a->p[0], (Size) a->u[1]);
			else if (s == 2)
				a->p[2] = a->p[0] != NULL ? sift_mem_alloc((SiftMemTracker *) a->p[0], (MemoryContext) a->p[1], (Size) a->u[1]) : MemoryContextAlloc((MemoryContext) a->p[1], (Size) a->u[1]);
			else if (s == 3)
				sift_mem_init((SiftMemTracker *) a->p[0], (const char *) a->p[1], CurrentMemoryContext, true, SIFT_BUDGET_MAINT_MEM, 1, (int) a->i[0]);
			else if (s == 4)
				sift_mem_init_sub((SiftMemTracker *) a->p[0], (const char *) a->p[1], (MemoryContext) a->p[2], false, (Size) a->u[1]);
			else if (s == 5)
				a->u[1] = (uint64) sift_mem_used((SiftMemTracker *) a->p[0]);
			else if (s == 6)
				sift_mem_end((SiftMemTracker *) a->p[0]);
	} else if (op == 12)
		initStringInfo((StringInfo) a->p[0]);
	else if (op == 13) {
		if (s == 0)
			ExplainPropertyUInteger((const char *) a->p[1], NULL, a->u[1], (ExplainState *) a->p[0]);
		else if (s == 1)
			ExplainPropertyText((const char *) a->p[1], (const char *) a->p[2], (ExplainState *) a->p[0]);
		else
			s == 2 ? ExplainOpenGroup((const char *) a->p[1], (const char *) a->p[1], true, (ExplainState *) a->p[0]) : ExplainCloseGroup((const char *) a->p[1], (const char *) a->p[1], true, (ExplainState *) a->p[0]);
	} else
		f2s_op_a_io_part(op, s, a);
	}
	SIFT_HOST_CATCH();
	return st;
}
