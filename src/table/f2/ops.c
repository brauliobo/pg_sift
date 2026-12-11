/*
 * table/f2/ops.c - the Format 2.0 table of the table access method (table/dispatch.h) and the host of the shared columnar engine (col/f2/store/store.h).
 */
#include "postgres.h"

#include "table/f2/slot.h"

#include "access/tableam.h"

#include "core/compat.h"
#include "core/errctx.h"
#include "core/f2/inspect.h"
#include "core/shm/manifest.h"
#include "col/f2/f2.h"
#include "col/pg.h"
#include "table/dispatch.h"
#include "table/f2/blob.h"
#include "table/f2/scan_prune.h"
#include "table/f2/col_delta/col_delta.h"
#include "table/f2/cost_hook.h"
#include "table/f2/lock/rowlock.h"
#include "table/f2/row/state.h"
#include "table/f2/tbl.h"
#include "table/f2/vm/vm.h"

static bool
keyed_partition(Relation rel, const SiftPartitionEntry *entry, const SiftPartTailView *tail pg_attribute_unused(), const SiftPartDesc *parts, int n, void *arg)
{
	bool	   *unkeyed = arg;

	for (int p = 0; p < n; p++)
		*unkeyed |= (parts[p].flags & SIFT_PART_FLAG_UNKEYED) != 0;
	return !*unkeyed;
}

static bool
options_unapplied(Relation rel)
{
	SiftF2Store *store = sift_f2_store_open(rel);

	bool		unkeyed = false;

	if (store->nkey > 0)
		(void) sift_f2_inspect_partitions(rel, true, keyed_partition, &unkeyed);
	return unkeyed || (store->paths != NULL && !sift_tbl_f2_paths_ready(rel, store));
}

/* A read of the table runs under its error scope, as one of Format 1 does: damage a decoder finds in it is the table's, not that of an index whose scope reads it */
#define SIFT_TBL_F2_SCOPED(type, fn, params, rel, args) \
	static type fn##_in_scope params \
	{ \
		SiftErrCtx	ctx; \
		type		ret; \
		sift_errctx_push(&ctx, RelationGetRelid(rel)); \
		ret = fn args; \
		sift_errctx_pop(&ctx); \
		return ret; \
	}
#define SIFT_TBL_F2_SCOPED_VOID(fn, params, rel, args) \
	static void fn##_in_scope params \
	{ \
		SiftErrCtx	ctx; \
		sift_errctx_push(&ctx, RelationGetRelid(rel)); \
		fn args; \
		sift_errctx_pop(&ctx); \
	}

SIFT_TBL_F2_SCOPED(TableScanDesc, sift_tbl_f2_scan_begin, (Relation rel, Snapshot snap, int nkeys, struct ScanKeyData *key, ParallelTableScanDesc pscan, uint32 flags), rel,
				   (rel, snap, nkeys, key, pscan, flags))
SIFT_TBL_F2_SCOPED_VOID(sift_tbl_f2_scan_rescan, (TableScanDesc scan, struct ScanKeyData *key, bool set_params, bool allow_strat, bool allow_sync, bool allow_pagemode), scan->rs_rd,
						(scan, key, set_params, allow_strat, allow_sync, allow_pagemode))
SIFT_TBL_F2_SCOPED(bool, sift_tbl_f2_scan_getnextslot, (TableScanDesc scan, ScanDirection dir, TupleTableSlot *slot), scan->rs_rd, (scan, dir, slot))
SIFT_TBL_F2_SCOPED_VOID(sift_tbl_f2_scan_set_tidrange, (TableScanDesc scan, ItemPointer mintid, ItemPointer maxtid), scan->rs_rd, (scan, mintid, maxtid))
SIFT_TBL_F2_SCOPED(bool, sift_tbl_f2_scan_getnextslot_tidrange, (TableScanDesc scan, ScanDirection dir, TupleTableSlot *slot), scan->rs_rd, (scan, dir, slot))
SIFT_TBL_F2_SCOPED(Size, sift_tbl_f2_parallelscan_estimate, (Relation rel), rel, (rel))
SIFT_TBL_F2_SCOPED(bool, sift_tbl_f2_index_fetch_tuple, (IndexFetchTableData *scan, ItemPointer tid, Snapshot snap, TupleTableSlot *slot, bool *again, bool *dead),
				   scan->rel, (scan, tid, snap, slot, again, dead))
SIFT_TBL_F2_SCOPED(bool, sift_tbl_f2_fetch_row_scoped, (Relation rel, ItemPointer tid, Snapshot snap, TupleTableSlot *slot), rel, (rel, tid, snap, slot))
SIFT_TBL_F2_SCOPED_VOID(sift_tbl_f2_tuple_get_latest_tid, (TableScanDesc scan, ItemPointer tid), scan->rs_rd, (scan, tid))
SIFT_TBL_F2_SCOPED(bool, sift_tbl_f2_tuple_satisfies_snapshot, (Relation rel, TupleTableSlot *slot, Snapshot snap), rel, (rel, slot, snap))
SIFT_TBL_F2_SCOPED(TM_Result, sift_tbl_f2_tuple_delete, (Relation rel, ItemPointer tid, CommandId cid, Snapshot snap, Snapshot crosscheck, bool wait, TM_FailureData *tmfd, bool moving),
				   rel, (rel, tid, cid, snap, crosscheck, wait, tmfd, moving))
SIFT_TBL_F2_SCOPED(TM_Result, sift_tbl_f2_tuple_update, (Relation rel, ItemPointer otid, TupleTableSlot *slot, CommandId cid, Snapshot snap, Snapshot crosscheck, bool wait,
														  TM_FailureData *tmfd, LockTupleMode *lockmode, TU_UpdateIndexes *update_indexes),
				   rel, (rel, otid, slot, cid, snap, crosscheck, wait, tmfd, lockmode, update_indexes))
SIFT_TBL_F2_SCOPED(TM_Result, sift_tbl_f2_tuple_lock, (Relation rel, ItemPointer tid, Snapshot snap, TupleTableSlot *slot, CommandId cid, LockTupleMode mode, LockWaitPolicy wait_policy,
													uint8 flags, TM_FailureData *tmfd), rel, (rel, tid, snap, slot, cid, mode, wait_policy, flags, tmfd))
SIFT_TBL_F2_SCOPED(TransactionId, sift_tbl_f2_index_delete_tuples, (Relation rel, TM_IndexDeleteOp *delstate), rel, (rel, delstate))
SIFT_TBL_F2_SCOPED(bool, sift_tbl_f2_scan_analyze_next_block, (TableScanDesc scan, ReadStream *stream), scan->rs_rd, (scan, stream))
SIFT_TBL_F2_SCOPED(bool, sift_tbl_f2_scan_analyze_next_tuple, (TableScanDesc scan, SIFT_TAM_ANALYZE_XMIN double *live, double *dead, TupleTableSlot *slot), scan->rs_rd,
				   (scan, SIFT_TAM_ANALYZE_XMIN_ARG live, dead, slot))
SIFT_TBL_F2_SCOPED(bool, sift_tbl_f2_scan_sample_next_block, (TableScanDesc scan, struct SampleScanState *state), scan->rs_rd, (scan, state))
SIFT_TBL_F2_SCOPED(bool, sift_tbl_f2_scan_sample_next_tuple, (TableScanDesc scan, struct SampleScanState *state, TupleTableSlot *slot), scan->rs_rd, (scan, state, slot))
#if PG_VERSION_NUM >= 180000
SIFT_TBL_F2_SCOPED(bool, sift_tbl_f2_scan_bitmap_next_tuple, (TableScanDesc scan, TupleTableSlot *slot, bool *recheck, uint64 *lossy, uint64 *exact), scan->rs_rd,
				   (scan, slot, recheck, lossy, exact))
#endif
SIFT_TBL_F2_SCOPED(int, sift_tbl_f2_fetch_filter_page, (IndexFetchTableData *fetch, Snapshot snap, BlockNumber vblock, uint64 *offmask), fetch->rel, (fetch, snap, vblock, offmask))
SIFT_TBL_F2_SCOPED(uint64, sift_tbl_f2_fetch_order, (IndexFetchTableData *fetch, const ItemPointerData *tid), fetch->rel, (fetch, tid))

/* sift.check of the table: the damage it finds is its answer, and does not take the table out of service */
static void
check_diagnostic(struct SiftCheck *ck, Relation rel)
{
	SiftErrCtx	ctx;

	sift_errctx_push_diagnostic(&ctx, RelationGetRelid(rel));
	sift_f2_check_relation(ck, rel);
	sift_errctx_pop(&ctx);
}

SIFT_TAM_DELETE_ADAPTER(sift_tbl_f2_tuple_delete_in_scope)
SIFT_TAM_UPDATE_ADAPTER(sift_tbl_f2_tuple_update_in_scope)

const TableAmRoutine sift_tbl_v2_methods = {
	.type = T_TableAmRoutine,
	.slot_callbacks = sift_tbl_f2_slot_callbacks,
	.scan_begin = sift_tbl_f2_scan_begin_in_scope,
	.scan_end = sift_tbl_f2_scan_end,
	.scan_rescan = sift_tbl_f2_scan_rescan_in_scope,
	.scan_getnextslot = sift_tbl_f2_scan_getnextslot_in_scope,
	.scan_set_tidrange = sift_tbl_f2_scan_set_tidrange_in_scope,
	.scan_getnextslot_tidrange = sift_tbl_f2_scan_getnextslot_tidrange_in_scope,
	.parallelscan_estimate = sift_tbl_f2_parallelscan_estimate_in_scope,
	.parallelscan_initialize = sift_tbl_f2_parallelscan_initialize,
	.parallelscan_reinitialize = sift_tbl_f2_parallelscan_reinitialize,
	.index_fetch_begin = sift_tbl_f2_index_fetch_begin,
	.index_fetch_reset = sift_tbl_f2_index_fetch_reset,
	.index_fetch_end = sift_tbl_f2_index_fetch_end,
	.index_fetch_tuple = sift_tbl_f2_index_fetch_tuple_in_scope,
	.tuple_fetch_row_version = sift_tbl_f2_fetch_row_scoped_in_scope,
	.tuple_tid_valid = sift_tbl_f2_tuple_tid_valid,
	.tuple_get_latest_tid = sift_tbl_f2_tuple_get_latest_tid_in_scope,
	.tuple_satisfies_snapshot = sift_tbl_f2_tuple_satisfies_snapshot_in_scope,
	.index_delete_tuples = sift_tbl_f2_index_delete_tuples_in_scope,
	.tuple_insert = sift_tbl_f2_tuple_insert,
	.tuple_insert_speculative = sift_tbl_f2_tuple_insert_speculative,
	.tuple_complete_speculative = sift_tbl_f2_tuple_complete_speculative,
	.multi_insert = sift_tbl_f2_multi_insert,
	.tuple_delete = SIFT_TAM(sift_tbl_f2_tuple_delete_in_scope),
	.tuple_update = SIFT_TAM(sift_tbl_f2_tuple_update_in_scope),
	.tuple_lock = sift_tbl_f2_tuple_lock_in_scope,
	.finish_bulk_insert = sift_tbl_f2_finish_bulk_insert,
	.relation_set_new_filelocator = sift_tbl_f2_relation_set_new_filelocator,
	.relation_nontransactional_truncate = sift_tbl_f2_relation_nontransactional_truncate,
	.relation_copy_data = sift_tbl_f2_relation_copy_data,
	.relation_copy_for_cluster = sift_tbl_f2_relation_copy_for_cluster,
	.relation_vacuum = sift_tbl_f2_relation_vacuum,
	.scan_analyze_next_block = sift_tbl_f2_scan_analyze_next_block_in_scope,
	.scan_analyze_next_tuple = sift_tbl_f2_scan_analyze_next_tuple_in_scope,
	.index_build_range_scan = sift_tbl_f2_index_build_range_scan,
	.index_validate_scan = sift_tbl_f2_index_validate_scan,
	.relation_size = sift_tbl_f2_relation_size,
	.relation_needs_toast_table = sift_tbl_f2_relation_needs_toast_table,
	.relation_estimate_size = sift_tbl_f2_relation_estimate_size,
	SIFT_TAM_BITMAP_TUPLE(sift_tbl_f2_scan_bitmap_next_tuple_in_scope)
	.scan_sample_next_block = sift_tbl_f2_scan_sample_next_block_in_scope,
	.scan_sample_next_tuple = sift_tbl_f2_scan_sample_next_tuple_in_scope,
};

static bool
row_ends(Relation rel, uint64 tid, TransactionId *xmin, CommandId *cmin, TransactionId *xmax, CommandId *cmax)
{
	SiftRowState rs = sift_row_state_read(rel, tid);

	*xmin = rs.xmin;
	*cmin = rs.cmin;
	*xmax = rs.xmax;
	*cmax = rs.cmax;
	return rs.found;
}

const SiftTableFormatOps sift_tbl_v2_ops = {
	.format_major = 2,
	.name = "v2",
	.tam = &sift_tbl_v2_methods,
	.stages_rows = true,
	.option_check_set = sift_tbl_f2_option_check_set,
	.options_unapplied = options_unapplied,
	.option_known = sift_tbl_f2_option_known,
	.option_names = sift_tbl_f2_option_names_array,
	.option_default = sift_tbl_f2_option_default,
	.ddl_before = sift_tbl_f2_ddl_before,
	.ddl_after = sift_tbl_f2_ddl_after,
	.paths_changed = sift_tbl_f2_paths_changed,
	.paths_check = sift_tbl_f2_paths_check,
	.filter_page = sift_tbl_f2_fetch_filter_page_in_scope,
	.slot_getattr_single = sift_f2_slot_getattr_single,
	.fetch_order = sift_tbl_f2_fetch_order_in_scope,
	.nvblocks = sift_tbl_f2_nvblocks,
	.row_ends = row_ends,
	.check = check_diagnostic,
	.dropping = sift_tbl_vm_orphan_dropping,
};

static void
tbl_reset_shred_keys(Relation rel pg_attribute_unused(), const SiftF2Store *store)
{
	sift_col_shred_reset_keys(store->paths);
}

static int
tbl_key_leaf(const SiftF2Store *st, int att, const char *key, int len)
{
	if (att < 1 || att > st->natts || st->path_first == NULL || st->path_first[att] < 0)
		return -1;
	for (int c = st->path_first[att]; c < st->ncols && st->leaf_attno[c] == att; c++)
	{
		const char *k;
		int			klen;

		if (sift_f2_def_top_key(&st->path_def[c], &k, &klen) && klen == len && memcmp(k, key, klen) == 0)
			return c;
	}
	return -1;
}

const SiftF2HostOps sift_tbl_host_ops = {
	.host_kind = SIFT_F2_HOST_TABLE,
	.am_kind = SIFT_AM_TABLE,
	.base_compat_flags = SIFT_COMPAT_PARTITIONED | SIFT_COMPAT_NATIVE_MVCC | SIFT_COMPAT_TRACK_DELETES | SIFT_COMPAT_NATIVE_STRINGS,
	.hot_tier = false,
	.build_col_map = sift_tbl_f2_build_col_map,
	.build_col_remap = sift_tbl_f2_build_col_remap,
	.reclaim_dead_blobs = sift_tbl_blob_reclaim,
	.release_wide_ref = sift_tbl_blob_release_ref,
	.on_vacuum_dead_tids = sift_tbl_f2_vacuum_dead_tids,
	.read_wide_blob = sift_tbl_blob_read,
	.spill_wide_blobs = sift_tbl_blob_spill_rows,
	.on_stage_written = sift_tbl_rowlock_staged_written,
	.load_options = sift_tbl_f2_load_options,
	.reset_shred_keys = tbl_reset_shred_keys,
	.key_leaf = tbl_key_leaf,
};

void
sift_tbl_v2_init(void)
{
	sift_tbl_f2_locks_init();
	sift_shm_manifest_register_drop(sift_tbl_rowlock_drop_rel, sift_tbl_rowlock_drop_db);
	sift_col_delta_fold_install();
	sift_tbl_f2_cost_hook_init();
	sift_epq_init();
	sift_tbl_f2_prune_init();
}
