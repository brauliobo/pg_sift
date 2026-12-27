/*
 * host_pg/f2_scope_pg_access.c - PG C-API functions (Part A), AM handler,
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

#define PG_LEAF(signature, ...) \
    extern signature; signature { SiftStatus status; SIFT_HOST_TRY(error, status) { __VA_ARGS__ } SIFT_HOST_CATCH(); return status; }
#define PG_READ(signature, ...) extern signature; signature { __VA_ARGS__ }
extern uint64 sift_f2s_pg_debug1(void *p0);
uint64 sift_f2s_pg_debug1(void *p0) {
#ifdef SIFT_TESTING
elog(DEBUG1, "%s", (const char *) p0);
#endif
return 0;
}
PG_READ(uint64 sift_f2s_pg_f24_ext_write_allowed_f24_ext_write_allowed(void), return (uint64) sift_f24_ext_write_allowed();)
PG_READ(uint64 sift_f2s_pg_f25_write_allowed(void), return (uint64) (sift_f25_write_allowed() || sift_f24_ext_write_allowed());)
PG_READ(uint64 sift_f2s_pg_temp_file_limit(void), return (uint64) (int64) temp_file_limit;)
PG_READ(uint64 sift_f2s_pg_limit_or(uint64 u1), return sift_limit_or(scope_refresh_members, u1);)
PG_READ(uint64 sift_f2s_pg_w6b_max_par_maint_workers(void), return (uint64) (int64) max_parallel_maintenance_workers;)
PG_READ(uint64 sift_f2s_pg_w6b_limit_granule_rows(void), return (uint64) sift_limit(f2_granule_rows, SIFT_GRANULE_ROWS);)
PG_READ(uint64 sift_f2s_pg_w6b_limit_build_mem_min(void), return (uint64) sift_limit(scope_build_mem_min, SIFT_SCOPE_BUILD_MEM_MIN);)
PG_READ(uint64 sift_f2s_pg_is_in_parallel_mode_w6b_is_in_parallel_mode(void), return (uint64) IsInParallelMode();)
PG_READ(uint64 sift_f2s_pg_am_auto_vacuum_worker_process(void), return (uint64) AmAutoVacuumWorkerProcess();)
PG_READ(uint64 sift_f2s_pg_frozen_fxid(void), return U64FromFullTransactionId(sift_xid_to_fxid(FrozenTransactionId));)
PG_READ(uint64 sift_f2s_pg_read_next_fxid(void), return U64FromFullTransactionId(ReadNextFullTransactionId());)
PG_READ(uint64 sift_f2s_pg_transaction_id_is_valid(void), return (uint64) TransactionIdIsValid(GetTopTransactionIdIfAny());)
PG_READ(uint64 sift_f2s_pg_w6a_top_fxid(void), return U64FromFullTransactionId(FullTransactionIdIsValid(GetTopFullTransactionIdIfAny()) ? GetTopFullTransactionIdIfAny() : ReadNextFullTransactionId());)
PG_READ(uint64 sift_f2s_pg_w6a_cur_subxid(void), return (uint64) GetCurrentSubTransactionId();)
PG_READ(uint64 sift_f2s_pg_w6b_par_worker_num(void), return (uint64) (int64) ParallelWorkerNumber;)
PG_READ(void sift_f2s_pg_w6b_current_resowner(void **out_p0), (*out_p0) = (void *) CurrentResourceOwner;)
PG_READ(void sift_f2s_pg_w6b_top_xact_mcxt(void **out_p0), (*out_p0) = (void *) TopTransactionContext;)
PG_READ(uint64 sift_f2s_pg_interrupt_holdoff(void), return (uint64) InterruptHoldoffCount;)
PG_READ(void *sift_f2s_pg_current_memory_context(void), return CurrentMemoryContext;)
extern void sift_f2s_pg_note_dir_load(void);
void sift_f2s_pg_note_dir_load(void) {
#ifdef SIFT_TESTING
    sift_test_granule_dir_loads++;
#endif
}
extern uint64 sift_f2s_pg_test_dsm_fail(void *p0);
uint64 sift_f2s_pg_test_dsm_fail(void *p0) {
#ifdef SIFT_TESTING
return sift_test_dsm_fail != NULL && strstr(sift_test_dsm_fail, (const char *) p0) != NULL;
#endif
return 0;
}
extern uint64 sift_f2s_pg_f2s_note_window(void *p0);
uint64 sift_f2s_pg_f2s_note_window(void *p0) {
#ifdef SIFT_TESTING
sift_f2s_note_window((SiftScopeCursor *) p0);
#endif
return 0;
}
extern uint64 sift_f2s_pg_f2s_pair_fold(void *p0, uint64 u1);
uint64 sift_f2s_pg_f2s_pair_fold(void *p0, uint64 u1) {
#ifdef SIFT_TESTING
sift_f2s_pair_fold((const SiftScopePairMap *) p0, u1 != 0);
#endif
return 0;
}
PG_READ(void sift_f2s_pg_hold_interrupts(uint64 u0), if (u0) HOLD_INTERRUPTS(); else RESUME_INTERRUPTS();)
PG_READ(uint64 sift_f2s_pg_par_pool_usable(uint64 u0), return (!sift_par_pool_usable() || sift_par_pool_busy() || u0 < 2 || sift_worker_paced() || AmAutoVacuumWorkerProcess())
	? 1 : (uint64) Max(1, Min(Min(max_parallel_maintenance_workers + 1, SIFT_PAR_MAX_THREADS), (int) u0));)
PG_READ(uint64 sift_f2s_pg___atomic_load_n(void), static uint32 ev = 0; uint32		e = __atomic_load_n(&ev, __ATOMIC_RELAXED); if (e == 0)
	__atomic_store_n(&ev, (e = WaitEventExtensionNew("SiftScopeParBarrier")), __ATOMIC_RELAXED); return e;)
PG_READ(uint64 sift_f2s_pg_w6a_proc_self(int64 *out_i0, int64 *out_i1), return (uint64) (((*out_i0) = MyProcPid), ((*out_i1) = (int32) MyProcNumber), 0);)
PG_READ(uint64 sift_f2s_pg_get_pgproc_by_number(int64 i0, int64 i1), return (uint64) ((int32) i0 == MyProcPid || ((int32) i1 != INVALID_PROC_NUMBER && GetPGProcByNumber((ProcNumber) i1)->pid == (int32) i0));)
PG_READ(uint64 sift_f2s_pg_w6b_log_refresh_fallback(void *p0, void *p1), ereport(LOG, (errmsg("sift: %s: scope incremental refresh fallback rebuild (reason=%s)",
	RelationGetRelationName((Relation) p0), p1 != NULL ? (const char *) p1 : "unknown"))); return 0;)
PG_READ(uint64 sift_f2s_pg_call_write_stop(void *p0), bool		(*fn) (void); memcpy(&fn, &p0, sizeof(fn)); return fn != NULL && fn();)
PG_READ(uint64 sift_f2s_pg_mcxt_switch(void *p0, void **out_p0), *out_p0 = p0; return (uint64) (uintptr_t) ((*out_p0) = (void *) MemoryContextSwitchTo((MemoryContext) (*out_p0)));)
PG_READ(uint64 sift_f2s_pg_memory_context_mem_allocated(void *p0), return (uint64) MemoryContextMemAllocated((MemoryContext) p0, true);)
PG_READ(uint64 sift_f2s_pg_get_memory_chunk_context(void *p0, void **out_p0), *out_p0 = p0; return (uint64) (uintptr_t) ((*out_p0) = (void *) GetMemoryChunkContext((*out_p0)));)
PG_READ(uint64 sift_f2s_pg_memory_context_get_parent(void *p0, void **out_p0), *out_p0 = p0; return (uint64) (uintptr_t) ((*out_p0) = (void *) MemoryContextGetParent((MemoryContext) (*out_p0)));)
PG_READ(void sift_f2s_pg_memory_context_set_parent_w6b_mcxt_set_parent(void *p0, void *p1), MemoryContextSetParent((MemoryContext) p0, (MemoryContext) p1);)
PG_READ(void sift_f2s_pg_unregister_snapshot(void *p0), UnregisterSnapshot((Snapshot) p0);)
PG_READ(void sift_f2s_pg_unregister_snapshot_from_owner(void *p0, void *p1), UnregisterSnapshotFromOwner((Snapshot) p0, (ResourceOwner) p1);)
PG_READ(uint64 sift_f2s_pg_w5a_snap_is_mvcc(void *p0), return p0 != NULL && ((Snapshot) p0)->snapshot_type == SNAPSHOT_MVCC;)
PG_READ(void sift_f2s_pg_w5b_snap_fields(Snapshot snap, uint32 *xmin, uint32 *xmax, uint32 *cid, uint32 *count, int32 *subcount, bool *overflow, const uint32 **xip, const uint32 **subxip),
	*xmin=snap->xmin;
	*xmax=snap->xmax;
	*cid=snap->curcid;
	*count=snap->xcnt;
	*subcount=snap->subxcnt;
	*overflow=snap->suboverflowed;
	*xip=snap->xip;
	*subxip=snap->subxip;)
PG_READ(uint64 sift_f2s_pg_mem_used_w5a_batch_room(void *p0, uint64 u1), SiftF2ScopeParts *p = (SiftF2ScopeParts *) p0; const Size	held = p->batch_mem != NULL ? sift_mem_used(p->batch_mem) : 0;
	return p->batch_mem == NULL ? u1 : sift_mem_shared_pressure(p->batch_mem) == SIFT_MEM_HARD ? 0 : Min((Size) u1, p->batch_mem->hard_limit - Min(held, p->batch_mem->hard_limit));)
PG_READ(void sift_f2s_pg_memory_context_set_parent_w5a_rowbuf_reparent(void *p0, void *p1), MemoryContextSetParent(((SiftRowBuf *) p0)->cx, (MemoryContext) p1);)
PG_READ(void sift_f2s_pg_dsa_get_address(void *p0, uint64 u1, void **out_p0), (*out_p0) = dsa_get_address((dsa_area *) p0, (dsa_pointer) u1);)
PG_READ(uint64 sift_f2s_pg_rel_is_index(void *p0), Relation	rel = (Relation) p0; return (uint64) (rel->rd_index != NULL);)
PG_READ(uint64 sift_f2s_pg_rel_name(void *p0), Relation	rel = (Relation) p0; return (uint64) (uintptr_t) RelationGetRelationName(rel);)
PG_READ(uint64 sift_f2s_pg_relation_get_number_of_blocks(void *p0), Relation	rel = (Relation) p0; return (uint64) RelationGetNumberOfBlocks(rel);)
PG_READ(uint64 sift_f2s_pg_relation_uses_local_buffers(void *p0), Relation	rel = (Relation) p0; return (uint64) RelationUsesLocalBuffers(rel);)
PG_READ(uint64 sift_f2s_pg_w5b_rel_is_scope_am(void *p0), Relation	rel = (Relation) p0; return (uint64) (rel->rd_rel->relam == sift_catalog()->scope_am);)
PG_READ(uint64 sift_f2s_pg_w6a_rel_is_tbl_am(void *p0), Relation	rel = (Relation) p0; return (uint64) (rel->rd_rel->relam == sift_catalog()->tbl_am);)
PG_READ(uint64 sift_f2s_pg_w6a_bridge_rel_flags(void *p0), Relation	rel = (Relation) p0; return (uint64) (rel->rd_rel->relam == sift_catalog()->col_am || rel->rd_rel->relam == sift_catalog()->tbl_am);)
PG_READ(uint64 sift_f2s_pg_rel_locator_copy(void *p0, void *p1), Relation	rel = (Relation) p0; return (memcpy(p1, &rel->rd_locator, sizeof(RelFileLocator)), 0ULL);)
PG_READ(uint64 sift_f2s_pg_index_ready_index_ready_ok(void *p0), Relation	rel = (Relation) p0; return (uint64) (sift_index_ready(rel) && !sift_index_quarantined(rel));)
PG_READ(uint64 sift_f2s_pg_bulk_run_eligible(void *p0), Relation	rel = (Relation) p0; return (uint64) sift_bulk_run_eligible(rel);)
PG_READ(uint64 sift_f2s_pg_readable(void *p0), Relation	rel = (Relation) p0; return (uint64) sift_f2_scope_ops.readable(rel);)
PG_READ(uint64 sift_f2s_pg_scope_stamp_key_of(int64 i0, void *p0), Relation	rel = (Relation) p0; return (uint64) (rel->rd_index != NULL && sift_scope_stamp_key_of(rel, (int) i0));)
PG_READ(uint64 sift_f2s_pg_scope_specs_scope_spec_at(int64 i0, void *p0, void **out_p1), Relation	rel = (Relation) p0; return (uint64) (uintptr_t) ((*out_p1) = (void *) (sift_scope_specs(rel)->s[(int) i0]));)
PG_READ(uint64 sift_f2s_pg_rel_indkey_find(void *p0, void **out_p1), Relation	rel = (Relation) p0; return ((*out_p1) = (void *) rel->rd_index->indkey.values), (uint64) rel->rd_index->indnkeyatts;)
PG_READ(uint64 sift_f2s_pg_build_pairs_leads(void *p0, uint64 *out_u2), Relation	rel = (Relation) p0; double		rt = rel->rd_rel->reltuples; memcpy(&(*out_u2), &rt, sizeof(rt)); return rel->rd_rel->relispartition;)
PG_READ(void sift_f2s_pg_attribute_metadata(Relation rel, int16 number, Oid *type, Oid *collation, bool *byval, int16 *len, int8 *align),
	Form_pg_attribute att=TupleDescAttr(rel->rd_att,number-1);
	*type=att->atttypid;
	*collation=att->attcollation;
	*byval=att->attbyval;
	*len=att->attlen;
	*align=(int8)att->attalign;)
PG_READ(uint64 sift_f2s_pg_index_heap_oid(void *p0), Relation	rel = (Relation) p0; return (uint64) (rel->rd_index != NULL ? rel->rd_index->indrelid : InvalidOid);)
PG_READ(uint64 sift_f2s_pg_rel_natts(void *p0), Relation	rel = (Relation) p0; return (uint64) RelationGetDescr(rel)->natts;)
PG_READ(uint64 sift_f2s_pg_index_relation_get_number_of_key_attributes(void *p0), Relation	rel = (Relation) p0; return (uint64) IndexRelationGetNumberOfKeyAttributes(rel);)
PG_READ(uint64 sift_f2s_pg_w5b_scan_pairs(int64 i0, void *p0), Relation	rel = (Relation) p0; return (uint64) rel->rd_indoption[(int) i0];)
PG_READ(uint64 sift_f2s_pg_w5b_f2_rel_time_info(void *p0, int64 *out_i0, int64 *out_i1), Relation	rel = (Relation) p0; { const SiftF2Rel *f = sift_f2_rel(rel);
	return f->spec.time_cols[0] == f->spec.time_col ? (((*out_i0) = 0), ((*out_i1) = f->time_unit[0]), 1ULL)
	: f->spec.time_cols[1] == f->spec.time_col ? (((*out_i0) = 1), ((*out_i1) = f->time_unit[1]), 1ULL) : 0ULL; } return 0;)
PG_READ(uint64 sift_f2s_pg_f2_scoped(void *p0), Relation	rel = (Relation) p0; return (uint64) sift_f2_scoped(rel);)
PG_READ(uint64 sift_f2s_pg_scope_specs_w6a_validate_index_shape(void *p0, void **out_p1), Relation	rel = (Relation) p0; return (uint64) (uintptr_t) ((*out_p1) = (void *) sift_scope_specs(rel));)
PG_READ(uint64 sift_f2s_pg_index_quarantined(void *p0), Relation	rel = (Relation) p0; return (uint64) sift_index_quarantined(rel);)
PG_READ(uint64 sift_f2s_pg_index_ready_sift_rs_f2b_preagg_floor_cb(void *p0), Relation	rel = (Relation) p0; return (uint64) sift_index_ready(rel);)
#ifdef SIFT_TESTING
PG_READ(uint64 sift_f2s_pg_meta_is_f2(void *p0), Relation	rel = (Relation) p0; return (uint64) sift_meta_is_f2(rel);)
#endif
PG_READ(uint64 sift_f2s_pg_tuple_desc(void *p0, void **out_p1), Relation	rel = (Relation) p0; return (uint64) (uintptr_t) ((*out_p1) = RelationGetDescr(rel));)
PG_READ(void sift_f2s_pg_meta_resolve_minor(Relation rel, bool *scope, uint16 *minor, bool *ext, bool *f25),
	*scope=rel && rel->rd_rel->relam==sift_catalog()->scope_am;
	*minor=rel ? (uint16) sift_meta_resolve_minor(rel) : 0;
	*ext=sift_f24_ext_write_allowed();
	*f25=sift_f25_write_allowed();)
PG_READ(uint64 sift_f2s_pg_f24_ext_write_allowed_syn_page_meta_ok(void *p0), return (uint64) (sift_f24_ext_write_allowed() && SIFT_COL_META((const Page) p0)->common.format_minor >= SIFT_F2_FMT_2_4);)
PG_READ(uint64 sift_f2s_pg_col_meta(void *p0, void **out_p1), return (uint64) (uintptr_t) ((*out_p1) = (void *) SIFT_COL_META((const Page) p0));)
PG_READ(uint64 sift_f2s_pg_col_meta_read_col_meta_manifest_version(void *p0), return sift_col_meta_read((Relation) p0).manifest_version;)
PG_READ(uint64 sift_f2s_pg_col_meta_read_col_meta_compat_flags(void *p0), return sift_col_meta_read((Relation) p0).common.compat_flags;)
PG_READ(uint64 sift_f2s_pg_col_meta_read_col_meta_high_water(void *p0), return (uint64) sift_col_meta_read((Relation) p0).high_water;)
PG_READ(uint64 sift_f2s_pg_rel_and_store_meta(void *p0, void *p1, void *p2, int64 *out_i0, void **out_p3, uint64 *out_u1, uint64 *out_u2, uint64 *out_u3), const SiftF2Store *st = (const SiftF2Store *) (p1); { memcpy(p2, &((Relation) p0)->rd_locator, sizeof(RelFileLocator)); (*out_u1) = st->schema_hash;
	(*out_u2) = st->schema->hash; (*out_u3) = sift_f2s_is_table(st); (*out_i0) = st->ncols; (*out_p3) = (void *) st->schema->cols; } return 0;)
PG_READ(uint64 sift_f2s_pg_w5a_store_time_cols(void *p0, int64 *out_i0, int64 *out_i1, int64 *out_i2, void **out_p0), *out_p0 = p0; const SiftF2Store *st = (const SiftF2Store *) ((*out_p0));
	{(*out_p0) = (*out_p0); (*out_i0) = st->spec.time_cols[0]; (*out_i1) = st->spec.time_cols[1]; (*out_i2) = st->spec.time_col;} return 0;)
PG_READ(void sift_f2s_pg_f2_store_rel(void *p0, void *p1), const SiftF2Store *st = (const SiftF2Store *) (p0); *(SiftF2Rel *) p1 = sift_f2_store_rel(st);)
PG_READ(void sift_f2s_pg_f2_rel_key_info(void *p0, int64 *out_i0, int64 *out_i1), 	{(*out_i0) = ((const SiftF2Rel *) p0)->nkey; (*out_i1) = ((const SiftF2Rel *) p0)->nkey > 0 ? ((const SiftF2Rel *) p0)->key_cols[0] : -1;})
PG_READ(uint64 sift_f2s_pg_part_header_blk(void *p0), return (uint64) ((const SiftPart *) p0)->header_blk;)
PG_READ(uint64 sift_f2s_pg_part_set_read_page_part_set_read_page_if_unset(void *p0, void *p1, uint64 u1, void **out_p2, uint64 *out_u2), SiftPart   *part = (SiftPart *) p0; (*out_p2) = part->read_page; (*out_u2) = part->read_page_mask; if (part->read_page == NULL)
	sift_part_set_read_page(part, (SiftPartReadPage *) p1, (uint8) u1); return 0;)
PG_READ(uint64 sift_f2s_pg_part_set_read_page_part_swap_read_page(void *p0, void *p1, uint64 u1, void **out_p2, uint64 *out_u2), SiftPart   *part = (SiftPart *) p0; (*out_p2) = part->read_page; (*out_u2) = part->read_page_mask;
	sift_part_set_read_page(part, (SiftPartReadPage *) p1, (uint8) u1); return 0;)
PG_READ(uint64 sift_f2s_pg_part_granule_hdrlen(void *p0), return (uint64) sift_part_granule_hdrlen((const SiftPart *) p0);)
PG_READ(uint64 sift_f2s_pg_preagg_ngranules(void *p0), return (uint64) ((const SiftPreaggPart *) p0)->hdr.ngranules;)
PG_READ(void sift_f2s_pg_plan_scopes(const SiftPlanSnapshot *plan, const void **scopes, int32 *count),
	*scopes=plan->scopes;
	*count=plan->nscopes;)
PG_READ(void sift_f2s_pg_w6a_index_info_read(const IndexInfo *info, int32 *workers, bool *concurrent),
	*workers=info->ii_ParallelWorkers;
	*concurrent=info->ii_Concurrent;)
PG_READ(uint64 sift_f2s_pg_partentry_has_l1_count(void *p0), return (uint64) (((const SiftPartitionEntry *) p0)->l0_count == 0 && sift_partentry_has_l1_count((const SiftPartitionEntry *) p0) && sift_partentry_l1_count((const SiftPartitionEntry *) p0) == 0);)
PG_READ(uint64 sift_f2s_pg_w5a_col_map_info(int64 i0, void *p0, int64 *out_i0, int64 *out_i1, int64 *out_i2, uint64 *out_u1), *out_i0 = i0; const SiftF2ColMap *m = (const SiftF2ColMap *) p0; int			lf = (int) (*out_i0);
	{(*out_i0) = lf; (*out_i1) = m == NULL ? lf : m->phys_col[lf]; (*out_i2) = m == NULL ? SIFT_CMAP_DIRECT : (int) m->mode[lf]; (*out_u1) = m == NULL ? 0 : m->missing_null[lf];} return 0;)
PG_READ(uint64 sift_f2s_pg_store_is_table(void *p0), return (uint64) sift_f2s_is_table((const SiftF2Store *) p0);)
PG_READ(uint64 sift_f2s_pg_scope_list_meas_slots(void *p0), return (uint64) sift_scope_list_meas_slots((const SiftScopeListMeasures *) p0);)
PG_READ(uint64 sift_f2s_pg_f2_delta_attnum(int64 i0, void *p0), return (uint64) (int64) sift_f2_delta_attnum((const SiftF2Store *) p0, (int) i0);)
PG_READ(uint64 sift_f2s_pg_col_def_value_lanes(void *p0), return (uint64) (int64) sift_col_def_value_lanes((const SiftColDef *) p0);)
PG_READ(uint64 sift_f2s_pg_rowbuf_is_group(int64 i0, void *p0), return (uint64) sift_rowbuf_is_group((const SiftRowBuf *) p0, (int) i0);)
PG_READ(uint64 sift_f2s_pg_u64set_has(void *p0, uint64 u1), return (uint64) sift_u64set_has((const SiftU64Set *) p0, u1);)
PG_READ(uint64 sift_f2s_pg_col_def_is_present(void *p0), return (uint64) sift_col_def_is_present((const SiftColDef *) p0);)
PG_READ(uint64 sift_f2s_pg_scope_njournals(void *p0), return (uint64) (int64) sift_scope_njournals((const SiftScopeSpec *) p0);)
PG_READ(uint64 sift_f2s_pg_f2s_int_type(uint64 u1, uint64 u2), return (uint64) ((sift_f2s_int_type((Oid) u1) || sift_keymap_type((Oid) u1)) && (sift_scope_word_type((Oid) u2) || sift_keymap_type((Oid) u2)));)
PG_READ(uint64 sift_f2s_pg_preagg_dv_current(void *p0, void *p1), return (uint64) sift_preagg_dv_current((const SiftDerivedRecord *) p0, (const SiftPartDesc *) p1);)
PG_READ(uint64 sift_f2s_pg_derived_is_slice(void *p0), return (uint64) sift_derived_is_slice((const SiftDerivedRecord *) p0);)
PG_READ(uint64 sift_f2s_pg_derived_granule_span(void *p0), return (uint64) sift_derived_granule_span((const SiftDerivedRecord *) p0);)
PG_READ(uint64 sift_f2s_pg_derived_payload_slot(void *p0, uint64 u1), return (uint64) sift_derived_payload_slot((const SiftDerivedRecord *) p0, (uint32) u1);)
PG_READ(uint64 sift_f2s_pg_pag_cell_size(void *p0), return (uint64) sift_pag_cell_size((const SiftPreaggCubeDesc *) p0);)
PG_READ(uint64 sift_f2s_pg_pdel_idx_may_hit_granule(void *p0, void *p1), return (uint64) sift_pdel_idx_may_hit_granule((const SiftPendDelIndex *) p0, (const SiftTidIndexEntry *) p1);)
PG_READ(uint64 sift_f2s_pg_pdel_idx_has(void *p0, uint64 u1), return (uint64) sift_pdel_idx_has((const SiftPendDelIndex *) p0, u1);)
PG_READ(uint64 sift_f2s_pg_part_tid_excludes(void *p0, void *p1), return (uint64) (p0 != NULL && ((const SiftPendDelIndex *) p0)->n > 0 && !sift_part_tid_excludes((const SiftPartDesc *) p1, ((const SiftPendDelIndex *) p0)->tid_min, ((const SiftPendDelIndex *) p0)->tid_max));)
PG_READ(uint64 sift_f2s_pg_changes(void *p0, uint64 u1, void **out_p1), return (uint64) (uintptr_t) ((*out_p1) = (void *) sift_f2_delta_ops.changes(p0, (uint32) u1));)
PG_READ(uint64 sift_f2s_pg_cdi_gran_remaps(void *p0), return (uint64) sift_cdi_gran_remaps((const SiftColDeltaGranMap *) p0);)
PG_READ(uint64 sift_f2s_pg_f2_l0_bounds_wanted(void *p0, void *p1, void *p2), return (uint64) sift_f2_l0_bounds_wanted((const SiftPartTailView *) p1, (const SiftF2KeySet *) p2, NULL, sift_f2_spec_key_sig(&((const SiftF2Store *) p0)->spec));)
PG_READ(uint64 sift_f2s_pg_scope_reconcile_should_rebuild(void *p0), return (uint64) sift_scope_reconcile_should_rebuild((const SiftScopeReconcileCost *) p0);)
PG_READ(uint64 sift_f2s_pg_tail_blocks_from(void *p0, uint64 u1, uint64 u2), return sift_tail_blocks_from((const SiftExtent *) p0, (uint32) u1, (BlockNumber) u2);)
PG_READ(uint64 sift_f2s_pg_f2_path_tag_exact(uint64 u1), return (uint64) sift_f2_path_tag_exact((uint8) u1);)
PG_READ(void sift_f2s_pg_table_close(void *p0, uint64 u1), table_close((Relation) p0, u1 != 0 ? AccessShareLock : NoLock);)
PG_READ(void sift_f2s_pg_relation_close_w4_rel_close_nolock(void *p0, uint64 u1), relation_close((Relation) p0, u1 != 0 ? AccessShareLock : NoLock);)
PG_READ(void sift_f2s_pg_index_close(void *p0, uint64 u1), index_close((Relation) p0, u1 != 0 ? AccessShareLock : NoLock);)
PG_READ(void sift_f2s_pg_buffile_close_unwind(void *p0, uint64 u1), u1 != 0 ? sift_buffile_close_unwind((BufFile *volatile *) p0) : sift_buffile_close((BufFile *volatile *) p0);)
PG_READ(void sift_f2s_pg_buf_file_delete_file_set(void *p0, void *p1), BufFileDeleteFileSet((FileSet *) p0, (const char *) p1, true);)
PG_READ(void sift_f2s_pg_file_close(int64 i0), FileClose((File) i0);)
PG_READ(void sift_f2s_pg_f2_spans_release(void *p0), sift_f2_spans_release((SiftF2Spans *) p0);)
PG_READ(void sift_f2s_pg_col_delta_part_map_free(void *p0), if (p0 != NULL) sift_col_delta_part_map_free((SiftColDeltaPartMap *) p0);)
PG_READ(void sift_f2s_pg_close(void *p0), sift_f2_delta_ops.close((SiftDeltaReader *) p0);)
PG_READ(void sift_f2s_pg_fsm_note_orphans(void *p0), sift_fsm_note_orphans(&((Relation) p0)->rd_locator);)
PG_READ(void sift_f2s_pg_delta_stats_merge(void *p0, void *p1), sift_delta_stats_merge((SiftDeltaStats *) p0, (const SiftDeltaStats *) p1);)
PG_READ(void sift_f2s_pg_horizon_vacuum_read_end(void *p0), sift_horizon_vacuum_read_end((Relation) p0);)
PG_READ(void sift_f2s_pg_horizon_read_unguard(void *p0, uint64 u1), sift_horizon_read_unguard((Relation) p0, u1 != 0);)
PG_READ(uint64 sift_f2s_pg_f2_rel_hash(void *p0, void *p1, void *p2, void *p3), Relation	rel = (Relation) p0, ix = (Relation) p1; Snapshot	snap = (Snapshot) p2; *(CProbeEnv *) p3 = (CProbeEnv) {
	.relid = RelationGetRelid(rel), .ix_oid = RelationGetRelid(ix), .rel_loc = rel->rd_locator, .ix_loc = ix->rd_locator,
	.rel_hash = sift_f2_rel_hash(rel), .ix_hash = sift_f2_rel_hash(ix), .curcid = snap->curcid, .cmd_id = GetCurrentCommandId(false),
	.nest_level = GetCurrentTransactionNestLevel(), .sub_xid = GetCurrentSubTransactionId(), .top_xid = GetTopTransactionIdIfAny(),
	.is_mvcc = snap->snapshot_type == SNAPSHOT_MVCC, .is_serializable = IsolationIsSerializable() }; return 0;)
PG_READ(uint64 sift_f2s_pg_worker_paced(void *p0, void *p1, void *p2), const SiftScopeStorage *st = (const SiftScopeStorage *) p0; Relation	heap = (Relation) p1; CParBgPolicyEnv *out = (CParBgPolicyEnv *) p2;
	*out = (CParBgPolicyEnv) {
	.standalone = st->base != st->summaries, .paced = sift_worker_paced(), .max_parallel_maint = max_parallel_maintenance_workers,
	.max_parallel = max_parallel_workers, .rel_pw = RelationGetParallelWorkers(heap, -1),
	.blocked = AmAutoVacuumWorkerProcess() || !IsUnderPostmaster || RecoveryInProgress() || IsInParallelMode() || IsParallelWorker() || IsSubTransaction() ||
	RelationUsesLocalBuffers(heap) || RelationUsesLocalBuffers(st->base) || RelationUsesLocalBuffers(st->summaries) || max_parallel_workers <= 0 ||
	max_parallel_maintenance_workers <= 0 || sift_maint_step_lock_waiter() || !CheckRelationLockedByMe(heap, AccessShareLock, true) ||
	!CheckRelationLockedByMe(st->base, AccessShareLock, true) || !CheckRelationLockedByMe(st->summaries, AccessShareLock, true) ||
	(MyBackendType == B_BG_WORKER && (MyBgworkerEntry == NULL || (MyBgworkerEntry->bgw_flags & BGWORKER_BACKEND_DATABASE_CONNECTION) == 0)) };
	if (out->paced && (out->maint_async_enabled = sift_maint_async_enabled())) { SiftMaintDiag diag = sift_maint_diag();
	out->diag_configured_max = diag.configured_max; out->diag_effective_max = diag.effective_max; } return 0;)
PG_READ(uint64 sift_f2s_pg_col_plan_memo_readiness_env(void *p0, void *p1, void *p2, uint64 *out_u1, uint64 *out_u2, uint64 *out_u3, uint64 *out_u4, uint64 *out_u5, uint64 *out_u6, uint64 *out_u7), uint64		p = 0; { MemoryContext cx = sift_col_plan_memo(&p); Snapshot	sn = (Snapshot) p2;
	{(*out_u1) = (IsolationIsSerializable() ? 1U : 0U) | ((sn != NULL && sn->snapshot_type == SNAPSHOT_MVCC) ? 2U : 0U) | (cx != NULL ? 4U : 0U); (*out_u2) = p; (*out_u3) = RelationGetRelid((Relation) p0); (*out_u4) = p1 != NULL ? RelationGetRelid((Relation) p1) : InvalidOid; (*out_u5) = SharedInvalidMessageCounter; (*out_u6) = GetCurrentCommandId(false); (*out_u7) = sn != NULL ? sn->curcid : 0;}
	} return 0;)
PG_READ(uint64 sift_f2s_pg_col_plan_memo_w6a_plan_memo_ctx(uint64 *out_u1, uint64 *out_u2, uint64 *out_u3), uint64		p = 0;
	return sift_col_plan_memo(&p) == NULL ? 0 : (((*out_u1) = p), ((*out_u2) = SharedInvalidMessageCounter), ((*out_u3) = (uint32) GetCurrentCommandId(false)), 1ULL);)
PG_READ(void sift_f2s_pg_explain_wanted(void *p0, uint64 *out_u1, uint64 *out_u2), {(*out_u1) = sift_explain_wanted((ExplainState *) p0); (*out_u2) = ((ExplainState *) p0)->format == EXPLAIN_FORMAT_TEXT;})
PG_READ(uint64 sift_f2s_pg_list_member_int(int64 i0, void *p0), return (uint64) list_member_int((const List *) p0, (int) i0);)
PG_READ(uint64 sift_f2s_pg_int_val(void *p0), return (uint64) (int64) intVal(p0);)
PG_READ(uint64 sift_f2s_pg_str_val(void *p0, void **out_p1), return (uint64) (uintptr_t) ((*out_p1) = strVal(p0));)
PG_READ(uint64 sift_f2s_pg_pull_var_attnos(void *p0), return (uint64) (int64) ((const Var *) p0)->varattno;)
PG_READ(uint64 sift_f2s_pg_cd_att_bit(int64 i0), return sift_cd_att_bit((int) i0 + FirstLowInvalidHeapAttributeNumber);)
PG_READ(void sift_f2s_pg_syscache_register(void), sift_syscache_register(RELOID, f2b_probe_inval_cb, (Datum) 0);)
PG_READ(void sift_f2s_pg_xact_callback_unnamed_register(void), (sift_xact_callback(f2b_un_xact_cb, NULL), sift_subxact_callback(f2b_un_subxact_cb, NULL));)
PG_READ(void sift_f2s_pg_xact_touch_unnamed_xact_touch(void), sift_xact_touch();)
PG_READ(void sift_f2s_pg_unnamed_rel_info(void *p0, void *p1, uint64 *out_u1), (memcpy(p1, &((Relation) p0)->rd_locator, sizeof(RelFileLocator)), ((*out_u1) = GetCurrentSubTransactionId()));)
PG_READ(void sift_f2s_pg_xact_callback_bridge_register_cbs(void), (sift_xact_callback(f2b_br_xact_cb, NULL), sift_subxact_callback(f2b_br_subxact_cb, NULL));)
PG_READ(void sift_f2s_pg_horizon_vacuum_read_end_lockrel(uint64 u1), LockRelId	lr; memcpy(&lr, &u1, sizeof(lr)); sift_horizon_vacuum_read_end_lockrel(lr);)
PG_READ(void sift_f2s_pg_shm_register_before_exit_w6a_bridge_register_exit(void), if (!w6a_exit_registered) (sift_shm_register_before_exit(w6a_bridge_exit_cb, 0), (w6a_exit_registered = true));)
PG_READ(uint64 sift_f2s_pg_xact_touch_w6a_bridge_register_xact(void), sift_xact_touch(); if (!w6a_xact_registered)
	(sift_xact_callback(w6a_bridge_xact_cb, NULL), sift_subxact_callback(w6a_bridge_subxact_cb, NULL), (w6a_xact_registered = true)); return 0;)
PG_READ(void sift_f2s_pg_shm_register_before_exit_w6b_par_worker_reg_exit(void), if (!w6b_par_exit_reg) (sift_shm_register_before_exit(w6b_par_exit_cb, 0), (w6b_par_exit_reg = true));)
PG_READ(void sift_f2s_pg_cancel_on_dsm_detach(void *p0, void *p1, uint64 u1), u1 != 0 ? cancel_on_dsm_detach(((SiftParLeader *) p0)->pcxt->seg, w6b_par_detach_cb, PointerGetDatum(p1)) : on_dsm_detach(((SiftParLeader *) p0)->pcxt->seg, w6b_par_detach_cb, PointerGetDatum(p1));)
PG_READ(void sift_f2s_pg_shared_file_set_init(void *p0, void *p1), SharedFileSetInit((SharedFileSet *) p0, ((SiftParLeader *) p1)->pcxt->seg);)
PG_READ(void sift_f2s_pg_shared_file_set_attach(void *p0, void *p1), SharedFileSetAttach((SharedFileSet *) p0, (dsm_segment *) p1);)
PG_READ(void sift_f2s_pg_w6a_bridge_payload(void **out_p0), (*out_p0) = w6a_bridge_payload(w6a_bridge_shm);)
PG_READ(uint64 sift_f2s_pg_w6a_bridge_stripe(void *p0), return (uint64) (int64) (hash_bytes((const unsigned char *) p0, sizeof(RelFileLocator)) % SIFT_BRIDGE_NSTRIPES);)
PG_READ(void sift_f2s_pg_f2s_bridge_lock_acquire(int64 i0, uint64 u1, uint64 u2), f2s_bridge_lock_acquire((int32) i0, u1 != 0, u2 != 0);)
PG_READ(void sift_f2s_pg_lwlock_release(int64 i0, uint64 u1), u1 != 0 ? LWLockRelease(&w6a_bridge_shm->lock[(int32) i0]) : sift_shm_unlock(&w6a_bridge_shm->lock[(int32) i0]);)
PG_READ(void sift_f2s_pg_condition_variable_prepare_to_sleep(int64 i0), ConditionVariablePrepareToSleep(&w6a_bridge_shm->cv[(int32) i0]);)
PG_READ(void sift_f2s_pg_condition_variable_timed_sleep(int64 i0, int64 i1), ConditionVariableTimedSleep(&w6a_bridge_shm->cv[(int32) i0], (int32) i1, PG_WAIT_EXTENSION);)
PG_READ(void sift_f2s_pg_condition_variable_cancel_sleep(void), ConditionVariableCancelSleep();)
PG_READ(void sift_f2s_pg_condition_variable_broadcast(int64 i0), ConditionVariableBroadcast(&w6a_bridge_shm->cv[(int32) i0]);)
PG_READ(uint64 sift_f2s_pg_f2s_lineage_lock_try(void *p0), return f2s_lineage_lock_try((Relation) p0);)
PG_READ(void sift_f2s_pg_unlock_page(void *p0), UnlockPage((Relation) p0, SIFT_F2_LINEAGE_LOCK_BLKNO, ExclusiveLock);)
PG_READ(void sift_f2s_pg_unlock_relation_oid(uint64 u1), UnlockRelationOid((Oid) u1, AccessShareLock);)
PG_READ(void sift_f2s_pg_relation_close_w6a_unlock_heap(void *p0, uint64 u1, uint64 u2), if (p0 != NULL) relation_close((Relation) p0, NoLock); if (u2 != 0) UnlockRelationOid((Oid) u1, AccessShareLock);)
PG_READ(uint64 sift_f2s_pg_w6b_scan_progress(uint64 u1, uint64 u2), const int	idx[5] = {PROGRESS_CREATEIDX_PHASE, PROGRESS_CREATEIDX_TUPLES_TOTAL, PROGRESS_CREATEIDX_TUPLES_DONE, PROGRESS_SCAN_BLOCKS_TOTAL, PROGRESS_SCAN_BLOCKS_DONE};
	const int64 vals[5] = {PROGRESS_CREATEIDX_PHASE_BUILD, (int64) u2, 0, (int64) u1, 0}; pgstat_progress_update_multi_param(5, idx, vals); return 0;)
PG_READ(uint64 sift_f2s_pg_progress_build_rows(uint64 u1, uint64 u2, uint64 u3), sift_progress_build_rows((uint32) u1); if (u3 != 0) { pgstat_progress_parallel_incr_param(PROGRESS_CREATEIDX_TUPLES_DONE, (uint32) u1); if (u2 > 0)
	pgstat_progress_parallel_incr_param(PROGRESS_SCAN_BLOCKS_DONE, u2); } return 0;)
PG_READ(void sift_f2s_pg_pgstat_progress_incr_param(void *p0), if (!((Relation) p0)->rd_rel->relispartition) pgstat_progress_incr_param(PROGRESS_CREATEIDX_PARTITIONS_DONE, 1);)
PG_READ(void sift_f2s_pg_pgstat_progress_parallel_incr_param(void), pgstat_progress_parallel_incr_param(PROGRESS_CREATEIDX_PARTITIONS_DONE, 1);)
PG_READ(uint64 sift_f2s_pg_w6b_progress_set_parts_total(int64 i0, void *p0), const int	idx[2] = {PROGRESS_CREATEIDX_PARTITIONS_TOTAL, PROGRESS_CREATEIDX_PARTITIONS_DONE}; const int64 vals[2] = {i0, 0};
	bool		is_p = ((Relation) p0)->rd_rel->relispartition; if (!is_p) pgstat_progress_update_multi_param(2, idx, vals); return is_p;)
PG_LEAF(SiftStatus sift_f2s_pg_error_seg_corrupt(void *p0, void *p1, uint64 u1, SiftErrBuf *error), SIFT_SEG_CORRUPT((Relation) p0, u1, "%s", (const char *) p1);)
PG_LEAF(SiftStatus sift_f2s_pg_error_corrupt(void *p0, void *p1, SiftErrBuf *error), SIFT_CORRUPT((Relation) p0, "%s", (const char *) p1);)
PG_LEAF(SiftStatus sift_f2s_pg_error_damage_other_data(void *p0, void *p1, SiftErrBuf *error), SIFT_DAMAGE_OTHER_DATA(errmsg("%s", (const char *) p0), errhint("%s", (const char *) p1));)
PG_LEAF(SiftStatus sift_f2s_pg_error_invariant_fail(void *p0, SiftErrBuf *error), SIFT_INVARIANT(false, "%s", (const char *) p0);)
PG_LEAF(SiftStatus sift_f2s_pg_error_bad_opt_err(void *p0, void *p1, SiftErrBuf *error), ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("invalid scope %s: \"%s\"", (const char *) p0, (const char *) p1)));)
PG_LEAF(SiftStatus sift_f2s_pg_error_unsupported_member_err(void *p0, void *p1, uint64 u1, SiftErrBuf *error), ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("scope \"%s\" of %s \"%s\" has a member key that is not an integer, text, varchar or uuid column", (const char *) p0, u1 != 0 ? "table" : "index", RelationGetRelationName((Relation) p1)), errhint("Declare the scope over an integer member column, or a text, varchar or uuid one of an index.")));)
PG_LEAF(SiftStatus sift_f2s_pg_error_limit_exceeded_err(void *p0, void *p1, SiftErrBuf *error), ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("%s", (const char *) p0), errdetail("%s", (const char *) p1)));)
PG_LEAF(SiftStatus sift_f2s_pg_error_w4_unsupported_dims_err(SiftErrBuf *error), ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("scope dims exceed the cube capacity or include an unsupported column"), errhint("Choose fewer low-cardinality dimensions or use dims = 'auto'.")));)
PG_LEAF(SiftStatus sift_f2s_pg_error_w5b_open_stale_err(int64 i0, void *p0, uint64 u1, uint64 u2, SiftErrBuf *error), const char *name = RelationGetRelationName((Relation) p0), *hint = "Run VACUUM on the table: it builds the summary again."; if (u1 == 3)
	ereport(ERROR, (errcode(ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE), errmsg("the summary of scope %d of \"%s\" is of the columns the table had before it was altered", (int) i0, name), errhint("%s", hint)));
	if (u1 == 4)
	ereport(ERROR, (errcode(ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE), errmsg("the summary of scope %d of \"%s\" describes part %llu, which a compaction has replaced", (int) i0, name, (unsigned long long) u2), errhint("%s", hint)));
	ereport(ERROR, (errcode(ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE), errmsg("the summary of scope %d of \"%s\" does not serve that NULL filter", (int) i0, name), errhint("%s", hint)));)
PG_LEAF(SiftStatus sift_f2s_pg_error_w6a_err_budget_small(uint64 u1, uint64 u2, SiftErrBuf *error), ereport(ERROR, (errcode(ERRCODE_INSUFFICIENT_RESOURCES), errmsg("scope refresh step budget is too small to publish"), errdetail("step budget " UINT64_FORMAT " bytes cannot cover publication cost " UINT64_FORMAT " bytes", u1, u2)));)
PG_LEAF(SiftStatus sift_f2s_pg_error_w5b_check_pair_types(void *p0, SiftErrBuf *error), ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("the pairs of scope \"%s\" are not integers or strings", (const char *) p0), errhint("Format major 2 summarizes scopes whose member is an integer, text, varchar or uuid column and whose key is an integer, date, timestamp, timestamptz, text, varchar or uuid column.")));)
PG_LEAF(SiftStatus sift_f2s_pg_error_pred_lf(void *p0, void *p1, SiftErrBuf *error), ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("invalid scope WHERE %s: \"%s\"", (const char *) p0, (const char *) p1)));)
PG_LEAF(SiftStatus sift_f2s_pg_error_w6a_validate_index_shape(void *p0, SiftErrBuf *error), ereport(ERROR, (errcode(ERRCODE_INVALID_OBJECT_DEFINITION), errmsg("unsupported sift_scope index definition"), errdetail("%s", (const char *) p0)));)
PG_LEAF(SiftStatus sift_f2s_pg_error_fileset_open_files(void *p0, SiftErrBuf *error), ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg("%s: %m", (const char *) p0)));)
PG_LEAF(SiftStatus sift_f2s_pg_error_w5a_batch_alloc(uint64 u1, SiftErrBuf *error), ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("scope build needs %zu bytes for projected granule data", (Size) u1), errhint("Raise maintenance_work_mem.")));)
PG_LEAF(SiftStatus sift_f2s_pg_error_flip_page(SiftErrBuf *error), ereport(ERROR, (errcode(ERRCODE_DISK_FULL), errmsg("sift test: the in-place flip of a prebuilt summary fails with a page locked (scope_flip)")));)
PG_LEAF(SiftStatus sift_f2s_pg_gate_scope(SiftErrBuf *error), SIFT_F2_GATE(SIFT_F2_GATE_SCOPE);)
PG_LEAF(SiftStatus sift_f2s_pg_gate_scope_lookup(SiftErrBuf *error), SIFT_F2_GATE(SIFT_F2_GATE_SCOPE_LOOKUP);)
PG_LEAF(SiftStatus sift_f2s_pg_gate_scope_handoff(SiftErrBuf *error), SIFT_F2_GATE(SIFT_F2_GATE_SCOPE_HANDOFF);)
PG_LEAF(SiftStatus sift_f2s_pg_gate_scope_handoff_end(SiftErrBuf *error), SIFT_F2_GATE(SIFT_F2_GATE_SCOPE_HANDOFF_END);)
PG_LEAF(SiftStatus sift_f2s_pg_gate_scope_next(SiftErrBuf *error), SIFT_F2_GATE(SIFT_F2_GATE_SCOPE_NEXT);)
PG_LEAF(SiftStatus sift_f2s_pg_gate_build_scan(SiftErrBuf *error), SIFT_F2_GATE(SIFT_F2_GATE_BUILD_SCAN);)
PG_LEAF(SiftStatus sift_f2s_pg_gate_scope_deltas(SiftErrBuf *error), SIFT_F2_GATE(SIFT_F2_GATE_SCOPE_DELTAS);)
PG_LEAF(SiftStatus sift_f2s_pg_call_sec_read_raw(void *p0, void *p1, void *p2, uint64 u1, uint64 u2, SiftErrBuf *error), void		(*fn) (void *, uint64, uint64, void *); memcpy(&fn, &p0, sizeof(fn)); fn(p1, u1, u2, p2);)
PG_LEAF(SiftStatus sift_f2s_pg_call_write_append(void *p0, void *p1, void *p2, uint64 u1, SiftErrBuf *error), void		(*fn) (void *, const void *, uint64); memcpy(&fn, &p0, sizeof(fn)); fn(p1, p2, u1);)
PG_LEAF(SiftStatus sift_f2s_pg_call_write_at(void *p0, void *p1, void *p2, uint64 u1, uint64 u2, SiftErrBuf *error), void		(*fn) (void *, uint64, const void *, uint64); memcpy(&fn, &p0, sizeof(fn)); fn(p1, u1, p2, u2);)
PG_LEAF(SiftStatus sift_f2s_pg_call_write_mark(void *p0, void *p1, uint64 u1, uint64 u2, uint64 u3, SiftErrBuf *error), void		(*fn) (void *, uint64, uint64, uint16); memcpy(&fn, &p0, sizeof(fn)); fn(p1, u1, u2, (uint16) u3);)
PG_LEAF(SiftStatus sift_f2s_pg_call_write_mark_reused(void *p0, void *p1, uint64 u1, uint64 u2, uint64 u3, uint64 *out_u4, SiftErrBuf *error), bool		(*fn) (void *, uint64, uint64, uint16); memcpy(&fn, &p0, sizeof(fn)); (*out_u4) = fn(p1, u1, u2, (uint16) u3);)
PG_LEAF(SiftStatus sift_f2s_pg_call_added_cube(int64 i0, void *p0, void *p1, void *p2, void *p3, uint64 *out_u1, SiftErrBuf *error), bool		(*fn) (void *, int64, SiftScopeSpan, SiftScopeCubeAcc *); memcpy(&fn, &p0, sizeof(fn));
	(*out_u1) = fn(p1, i0, *(const SiftScopeSpan *) p2, (SiftScopeCubeAcc *) p3);)
PG_LEAF(SiftStatus sift_f2s_pg_owns(int64 i0, int64 i1, void *p0, uint64 *out_u1, SiftErrBuf *error), (*out_u1) = ((SiftF2Scope *) p0)->entity.owns(((SiftF2Scope *) p0)->entity.arg, i0, i1);)
PG_LEAF(SiftStatus sift_f2s_pg_alloc_set_context_create_internal(void *p0, void *p1, uint64 u1, void **out_p2, SiftErrBuf *error), (*out_p2) = (u1 != 0 ? AllocSetContextCreateInternal((MemoryContext) p0, (const char *) p1, ALLOCSET_SMALL_SIZES) : sift_mem_allocset_create((MemoryContext) p0, (const char *) p1));)
PG_LEAF(SiftStatus sift_f2s_pg_mem_allocset_exact_create(void *p0, void *p1, void **out_p2, SiftErrBuf *error), (*out_p2) = sift_mem_allocset_exact_create((MemoryContext) p0, (const char *) p1);)
PG_LEAF(SiftStatus sift_f2s_pg_cache_create_context_in(void *p0, void **out_p2, SiftErrBuf *error), (*out_p2) = sift_cache_create_context_in(CurrentMemoryContext, (const char *) p0);)
PG_LEAF(SiftStatus sift_f2s_pg_mem_delete_release(void *p0, SiftErrBuf *error), sift_mem_delete_release((MemoryContext) p0);)
PG_LEAF(SiftStatus sift_f2s_pg_memory_context_alloc_zero(void *p0, void *p1, void *p2, uint64 u1, SiftErrBuf *error), MemoryContextCallback *cb = MemoryContextAllocZero((MemoryContext) p0, sizeof(*cb)); if (u1 != 0) cb->func = f2b_br_mcxt_cb; else
	memcpy(&cb->func, &p1, sizeof(cb->func)); cb->arg = p2; MemoryContextRegisterResetCallback((MemoryContext) p0, cb);)
PG_LEAF(SiftStatus sift_f2s_pg_memory_context_delete(void *p0, SiftErrBuf *error), MemoryContextDelete((MemoryContext) p0);)
PG_LEAF(SiftStatus sift_f2s_pg_memory_context_reset(void *p0, SiftErrBuf *error), MemoryContextReset((MemoryContext) p0);)
PG_LEAF(SiftStatus sift_f2s_pg_memory_context_alloc_huge(uint64 u1, uint64 u2, void **out_p0, SiftErrBuf *error), void	   *p = MemoryContextAllocHuge(CurrentMemoryContext, (Size) u1); if (u2 != 0) memset(p, 0, (Size) u1); (*out_p0) = p;)
PG_LEAF(SiftStatus sift_f2s_pg_repalloc_huge(void *p0, uint64 u1, void **out_p0, SiftErrBuf *error), (*out_p0) = repalloc_huge(p0, (Size) u1);)
PG_LEAF(SiftStatus sift_f2s_pg_mem_alloc(void *p0, void *p1, uint64 u1, void **out_p2, SiftErrBuf *error), (*out_p2) = p0 != NULL ? sift_mem_alloc((SiftMemTracker *) p0, (MemoryContext) p1, (Size) u1) : MemoryContextAlloc((MemoryContext) p1, (Size) u1);)
PG_LEAF(SiftStatus sift_f2s_pg_mem_init(int64 i0, void *p0, void *p1, SiftErrBuf *error), sift_mem_init((SiftMemTracker *) p0, (const char *) p1, CurrentMemoryContext, true, SIFT_BUDGET_MAINT_MEM, 1, (int) i0);)
PG_LEAF(SiftStatus sift_f2s_pg_mem_init_sub(void *p0, void *p1, void *p2, uint64 u1, SiftErrBuf *error), sift_mem_init_sub((SiftMemTracker *) p0, (const char *) p1, (MemoryContext) p2, false, (Size) u1);)
PG_LEAF(SiftStatus sift_f2s_pg_mem_used_fuse_par_merge_worker(void *p0, uint64 *out_u1, SiftErrBuf *error), (*out_u1) = (uint64) sift_mem_used((SiftMemTracker *) p0);)
PG_LEAF(SiftStatus sift_f2s_pg_mem_end(void *p0, SiftErrBuf *error), sift_mem_end((SiftMemTracker *) p0);)
PG_LEAF(SiftStatus sift_f2s_pg_init_string_info(void *p0, SiftErrBuf *error), initStringInfo((StringInfo) p0);)
PG_LEAF(SiftStatus sift_f2s_pg_explain_property_uinteger(void *p0, void *p1, uint64 u1, SiftErrBuf *error), ExplainPropertyUInteger((const char *) p1, NULL, u1, (ExplainState *) p0);)
PG_LEAF(SiftStatus sift_f2s_pg_explain_property_text(void *p0, void *p1, void *p2, SiftErrBuf *error), ExplainPropertyText((const char *) p1, (const char *) p2, (ExplainState *) p0);)
PG_LEAF(SiftStatus sift_f2s_pg_explain_open_group(void *p0, void *p1, SiftErrBuf *error), ExplainOpenGroup((const char *) p1, (const char *) p1, true, (ExplainState *) p0);)
PG_LEAF(SiftStatus sift_f2s_pg_explain_close_group(void *p0, void *p1, SiftErrBuf *error), ExplainCloseGroup((const char *) p1, (const char *) p1, true, (ExplainState *) p0);)
PG_LEAF(SiftStatus sift_f2s_pg_spool_new_file(void *p0, void *p1, void **out_p3, SiftErrBuf *error), MemoryContext old = p0 != NULL ? MemoryContextSwitchTo((MemoryContext) p0) : NULL;
	(*out_p3) = BufFileCreateTemp(false); if (old != NULL)
	MemoryContextSwitchTo(old); if (p1 != NULL) (void) sift_mem_used((SiftMemTracker *) p1);)
PG_LEAF(SiftStatus sift_f2s_pg_fs_create(void *p0, void *p1, void *p2, uint64 u1, void **out_p3, SiftErrBuf *error), MemoryContext old = p0 != NULL ? MemoryContextSwitchTo((MemoryContext) p0) : NULL;
	FileSet    *fs = u1 != 0 ? &((SharedFileSet *) p1)->fs : (FileSet *) p1; (*out_p3) = BufFileCreateFileSet(fs, (const char *) p2); if (old != NULL)
	MemoryContextSwitchTo(old);)
PG_LEAF(SiftStatus sift_f2s_pg_fs_open(void *p0, void *p1, void *p2, uint64 u1, void **out_p3, SiftErrBuf *error), MemoryContext old = p0 != NULL ? MemoryContextSwitchTo((MemoryContext) p0) : NULL;
	FileSet    *fs = u1 != 0 ? &((SharedFileSet *) p1)->fs : (FileSet *) p1; (*out_p3) = BufFileOpenFileSet(fs, (const char *) p2, O_RDONLY, false);
	if (old != NULL) MemoryContextSwitchTo(old);)
PG_LEAF(SiftStatus sift_f2s_pg_buffile_write(void *p0, void *p1, uint64 u1, SiftErrBuf *error), BufFileWrite((BufFile *) p0, p1, (Size) u1);)
PG_LEAF(SiftStatus sift_f2s_pg_buf_file_read_exact(void *p0, void *p1, uint64 u1, SiftErrBuf *error), BufFileReadExact((BufFile *) p0, p1, (Size) u1);)
PG_LEAF(SiftStatus sift_f2s_pg_buf_file_export_file_set(void *p0, uint64 u1, SiftErrBuf *error), BufFile *volatile p = *(BufFile **) p0; if (u1 == 2 && p != NULL) BufFileExportFileSet(p); if (u1 == 1) sift_buffile_close_unwind(&p);
	else if (p != NULL || u1 == 0) sift_buffile_close(&p); *(BufFile **) p0 = p;)
PG_LEAF(SiftStatus sift_f2s_pg_palloc_object(void *p0, void *p1, void *p2, uint64 u1, SiftErrBuf *error), FileSet    *fs = (FileSet *) p0; MemoryContextCallback *cb = p1 != NULL ? (MemoryContextCallback *) p1 : palloc_object(MemoryContextCallback);
	FileSetInit(fs); *cb = (MemoryContextCallback) {.func = u1 != 0 ? pg_pair_drop_cb : pg_store_fs_cleanup, .arg = fs};
	MemoryContextRegisterResetCallback(p2 != NULL ? (MemoryContext) p2 : CurrentMemoryContext, cb);)
PG_LEAF(SiftStatus sift_f2s_pg_file_set_create(void *p0, void *p1, int64 *out_i0, SiftErrBuf *error), (*out_i0) = FileSetCreate((FileSet *) p0, (const char *) p1);)
PG_LEAF(SiftStatus sift_f2s_pg_file_set_open(void *p0, void *p1, int64 *out_i0, SiftErrBuf *error), (*out_i0) = FileSetOpen((FileSet *) p0, (const char *) p1, O_RDONLY);)
PG_LEAF(SiftStatus sift_f2s_pg_check_for_interrupts(int64 i0, int64 i1, void *p0, uint64 u1, uint64 u3, SiftErrBuf *error), CHECK_FOR_INTERRUPTS(); if (u3 != 0 ? (FileWrite((File) i0, p0, (Size) u1, (off_t) i1, WAIT_EVENT_BUFFILE_WRITE) != (int) u1)
	: (FileRead((File) i0, p0, (Size) u1, (off_t) i1, WAIT_EVENT_BUFFILE_READ) != (int) u1))
	ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg(u3 != 0 ? "could not write scope pair page: %m" : "could not read scope pair page: %m")));)
PG_LEAF(SiftStatus sift_f2s_pg_scope_spill_init(void *p0, void *p1, void *p2, SiftErrBuf *error), SiftScopeSpill *w = (SiftScopeSpill *) p0; sift_scope_spill_init(w, (BufFile *) p1, (MemoryContext) p2, "scope summary");)
PG_LEAF(SiftStatus sift_f2s_pg_scope_spill_append(void *p0, void *p1, uint64 u1, SiftErrBuf *error), SiftScopeSpill *w = (SiftScopeSpill *) p0; sift_scope_spill_append(w, p1, u1);)
PG_LEAF(SiftStatus sift_f2s_pg_scope_spill_seal(void *p0, SiftErrBuf *error), SiftScopeSpill *w = (SiftScopeSpill *) p0; sift_scope_spill_seal(w);)
PG_LEAF(SiftStatus sift_f2s_pg_scope_spill_seek(void *p0, uint64 u1, SiftErrBuf *error), SiftScopeSpill *w = (SiftScopeSpill *) p0; sift_scope_spill_seek(w, u1);)
PG_LEAF(SiftStatus sift_f2s_pg_scope_spill_position(void *p0, void *p1, uint64 u1, SiftErrBuf *error), SiftScopeSpill *w = (SiftScopeSpill *) p0; sift_scope_spill_position(w, (BufFile *) p1, u1);)
PG_LEAF(SiftStatus sift_f2s_pg_scope_spill_read(void *p0, void *p1, uint64 u1, uint64 u2, SiftErrBuf *error), SiftScopeSpill *w = (SiftScopeSpill *) p0; sift_scope_spill_read(w, u1, u2, p1);)
PG_LEAF(SiftStatus sift_f2s_pg_scope_spill_free(void *p0, SiftErrBuf *error), SiftScopeSpill *w = (SiftScopeSpill *) p0; sift_scope_spill_free(w);)
PG_LEAF(SiftStatus sift_f2s_pg_colz_require(int64 i0, void *p0, SiftErrBuf *error), sift_colz_require((int) i0, (const char *) p0);)
PG_LEAF(SiftStatus sift_f2s_pg_opt_stream_verify_v2(void *p0, void *p1, uint64 u1, uint64 *out_u2, SiftErrBuf *error), (*out_u2) = sift_opt_stream_verify_v2((const SiftScopeSection *) p0, (const SiftScopeSection *) p1, (uint32) u1);)
PG_LEAF(SiftStatus sift_f2s_pg_spool_write(void *p0, void *p1, uint64 u1, SiftErrBuf *error), sift_spool_write((SiftSpool *) p0, p1, (Size) u1);)
PG_LEAF(SiftStatus sift_f2s_pg_spool_rewind(void *p0, SiftErrBuf *error), sift_spool_rewind((SiftSpool *) p0);)
PG_LEAF(SiftStatus sift_f2s_pg_spool_read(void *p0, void *p1, uint64 u1, SiftErrBuf *error), sift_spool_read((SiftSpool *) p0, p1, (Size) u1);)
PG_LEAF(SiftStatus sift_f2s_pg_spool_budget(uint64 u1, void **out_p0, SiftErrBuf *error), (*out_p0) = sift_spool_budget((Size) u1);)
PG_LEAF(SiftStatus sift_f2s_pg_spool_close(void *p0, SiftErrBuf *error), sift_spool_close((SiftSpool *) p0);)
PG_LEAF(SiftStatus sift_f2s_pg_xid_to_fxid(int64 i0, void *p0, void *p1, void *p2, void *p3, void *p4, uint64 u1, uint64 u2, uint64 u3, uint64 u4, uint64 u5, SiftErrBuf *error), Relation	rel = (Relation) p0; SiftSecFill fill; SiftSecInput sec = {.tag = (uint16) u2, .flags = (uint16) u3, .data = p1, .len = u4, .fill_arg = p3};
	SiftPartIn	in = {.part_gen = u1, .granule_rows = SIFT_GRANULE_ROWS, .inline_extent_cap = -1, .min_xid = sift_xid_to_fxid(FrozenTransactionId), .max_xid = sift_xid_to_fxid(FrozenTransactionId), .bulk_tail = u5 != 0};
	if (i0 < 0) { memcpy(&fill, &p2, sizeof(fill)); sec.fill = fill; in.sections = &sec; in.nsections = 1;
	*(SiftPartDesc *) p4 = sift_part_write(rel, &in); } else { BufferAccessStrategy ring = GetAccessStrategy(BAS_BULKWRITE), prev = sift_maint_ring;
	SiftPartDesc d = {0}; in.flags = SIFT_PART_FLAG_SCOPE; in.nrows = (uint32) u2; in.sections = (const SiftSecInput *) p1; in.nsections = (int) i0;
	sift_maint_ring = ring; PG_TRY(); { d = sift_part_write(rel, &in); } PG_CATCH(); { sift_maint_ring = prev; FreeAccessStrategy(ring);
	sift_fsm_note_orphans(&rel->rd_locator); PG_RE_THROW(); } PG_END_TRY(); sift_maint_ring = prev; FreeAccessStrategy(ring); *(SiftPartDesc *) p2 = d; })
PG_LEAF(SiftStatus sift_f2s_pg_part_set_read_page_w5a_part_set_read_page(void *p0, void *p1, uint64 u1, uint64 u2, void **out_p1, uint64 *out_u2, SiftErrBuf *error), *out_u2 = u2; *out_p1 = p1; SiftPart   *part = (SiftPart *) p0; if (u1 != 0)
	(((*out_p1) = part->read_page), ((*out_u2) = part->read_page_mask), sift_part_set_read_page(part, palloc0(sizeof(*part->read_page)), 0)); else
	sift_part_set_read_page(part, (SiftPartReadPage *) (*out_p1), (uint8) (*out_u2));)
PG_LEAF(SiftStatus sift_f2s_pg_manifest_new_gen(void *p0, uint64 u1, uint64 *out_u2, SiftErrBuf *error), (*out_u2) = sift_manifest_new_gen((Relation) p0, u1);)
PG_LEAF(SiftStatus sift_f2s_pg_manifest_read_parts(void *p0, void *p1, int64 *out_i0, void **out_p2, SiftErrBuf *error), int			np = 0; (*out_p2) = sift_manifest_read_parts((Relation) p0, (const SiftPartitionEntry *) p1, &np); (*out_i0) = np;)
PG_LEAF(SiftStatus sift_f2s_pg_manifest_read_range(void *p0, void *p1, SiftErrBuf *error), *(SiftManifestRead *) p1 = sift_manifest_read_range((Relation) p0, NULL, NULL);)
PG_LEAF(SiftStatus sift_f2s_pg_manifest_any_partition(void *p0, void *p1, SiftErrBuf *error), (void) sift_manifest_any_partition((Relation) p0, pg_abs_find_cb, p1);)
PG_LEAF(SiftStatus sift_f2s_pg_struct_read_begin(void *p0, void *p1, void *p2, uint64 u1, uint64 u3, uint64 *out_u2, uint64 *out_u4, SiftErrBuf *error), Relation	rel = (Relation) p0; SiftStructRead rd; bool		(*cb) (Relation, const SiftPartitionEntry *, const SiftPartTailView *, uint64, void *);
	bool volatile any = false; if (u1 != 0) cb = w5b_delta_overlaps_cb; else memcpy(&cb, &p1, sizeof(cb)); sift_struct_read_begin(rel, &rd); PG_TRY(); {
	SiftManifestWalk w = sift_manifest_walk_open(&rd); (*out_u2) = w.version;
	any = (u1 == 0 || u3 == 0 || u3 == w.version) ? sift_manifest_walk_partitions(&w, cb, p2) : true; sift_manifest_walk_close(&w); } PG_FINALLY(); {
	sift_struct_read_end(&rd); } PG_END_TRY(); (*out_u4) = any;)
PG_LEAF(SiftStatus sift_f2s_pg_tail_write_preferred(int64 i0, void *p0, void *p1, void *p2, void *p3, SiftErrBuf *error), void		(*cb) (void *); memcpy(&cb, &p2, sizeof(cb)); sift_tail_write_preferred((Relation) p0, (const SiftExtent *) p1, (int) i0, cb, p3);)
PG_LEAF(SiftStatus sift_f2s_pg_horizon_u64(void *p0, uint64 *out_u1, SiftErrBuf *error), (*out_u1) = U64FromFullTransactionId(sift_horizon((Relation) p0));)
PG_LEAF(SiftStatus sift_f2s_pg_horizon_vacuum_read_begin(void *p0, SiftErrBuf *error), sift_horizon_vacuum_read_begin((Relation) p0);)
PG_LEAF(SiftStatus sift_f2s_pg_xact_touch_bridge_pin_rel(void *p0, uint64 *out_u1, uint64 *out_u2, SiftErrBuf *error), Relation	rel = (Relation) p0; sift_xact_touch(); sift_horizon_vacuum_read_pin(rel); memcpy(&(*out_u1), &rel->rd_lockInfo.lockRelId, sizeof(LockRelId));
	(*out_u2) = GetCurrentSubTransactionId();)
PG_LEAF(SiftStatus sift_f2s_pg_horizon_read_guard(void *p0, uint64 *out_u1, SiftErrBuf *error), (*out_u1) = sift_horizon_read_guard((Relation) p0);)
PG_LEAF(SiftStatus sift_f2s_pg_vacuum_delay_point(SiftErrBuf *error), sift_vacuum_delay_point();)
PG_LEAF(SiftStatus sift_f2s_pg_f2_pace_pay(SiftErrBuf *error), sift_f2_pace_pay();)
PG_LEAF(SiftStatus sift_f2s_pg_maxalign(uint64 u1, uint64 u2, void **out_p0, SiftErrBuf *error), if (w6a_bridge_shm == NULL) { const Size	total = MAXALIGN(sizeof(BridgeShmHdr)) + (Size) u2; w6a_bridge_total = total;
	w6a_bridge_shm = u1 != 0 ? sift_dsm_try(SIFT_BRIDGE_DSM_NAME, total, w6a_bridge_init) : sift_dsm_find(SIFT_BRIDGE_DSM_NAME, NULL);
	if (w6a_bridge_shm != NULL) sift_tranche_register(w6a_bridge_shm->tranche, "sift_scope_bridge"); } (*out_p0) = w6a_bridge_payload(w6a_bridge_shm);)
