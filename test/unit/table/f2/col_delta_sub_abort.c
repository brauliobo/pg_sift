/*
 * test/unit/table/f2/col_delta_sub_abort.c - the books of the transaction stage after a rollback to a savepoint drops the column deltas of the subtransaction (table/f2/col_delta/flush.c,
 * SIFT_STAGE_SUB_ABORT): a stage left with no record has nothing pending for the next read of the relation, and the memory it tells the stages of the transaction is what it still holds.
 */
#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "test/common/bench.h"

bool		sift_test_col_delta = true;
sigjmp_buf *PG_exception_stack = NULL;

void
pg_re_throw(void)
{
	siglongjmp(*PG_exception_stack, 1);
}
MemoryContext TopTransactionContext = (MemoryContext) 1;

#include "core/f2/col_delta/col_delta.c"
#include "core/f2/col_delta/batch_enc.c"
#include "table/f2/col_delta/flush.c"

void
sift_stage_host_dropped(SiftTxnStage *st, uint64 bytes)
{
	st->host_mem = bytes;
}

/* A record of row `row` staged by subtransaction `sub`, with the books the host keeps (sift_col_delta_stage_plan) */
static void
stage(SiftTxnStage *st, uint64 row, SubTransactionId sub)
{
	SiftColDeltaTarget t = {.part_gen = 7,.granule_id = 0,.row_ordinal = (uint32) row,.tid = (row << 16) | 1};
	SiftColDeltaCol col = {.attnum = 2,.kind = SIFT_CELL_INT,.cell.i = (int64) row};
	uint8		rec[SIFT_COL_DELTA_MAX_REC_BYTES];
	uint8		key_lo[SIFT_BOUND_BYTES] = {0};

	SIFT_CHECKF(sift_col_delta_encode(rec, sizeof(rec), &t, 100, 0, 0, &col, 1) > 0, "row %llu: the record is encoded", (unsigned long long) row);
	sift_col_delta_stage_add(st->host_stage, 1, key_lo, sub, rec);
	st->host_pending++;
	st->host_mem = ((const SiftColDeltaStage *) st->host_stage)->bytes;
}

static void
check_abort(int top_rows, int sub_rows, const char *what)
{
	SiftTxnStage st = {.host_stage = MemoryContextAllocZero(TopTransactionContext, sizeof(SiftColDeltaStage))};
	uint64		top_bytes;

	for (int i = 0; i < top_rows; i++)
		stage(&st, (uint64) i + 1, TopSubTransactionId);
	top_bytes = ((const SiftColDeltaStage *) st.host_stage)->bytes;
	for (int i = 0; i < sub_rows; i++)
		stage(&st, (uint64) (top_rows + i) + 1, TopSubTransactionId + 1);
	sift_col_delta_stage_event(NULL, &st, SIFT_STAGE_SUB_ABORT, TopSubTransactionId + 1, TopSubTransactionId);
	SIFT_CHECKF((st.host_pending > 0) == (top_rows > 0), "%s: %u records pending, the stage holds %d", what, st.host_pending, top_rows);
	SIFT_CHECKF(st.host_mem == top_bytes, "%s: the stage tells %llu bytes, it holds %llu", what, (unsigned long long) st.host_mem, (unsigned long long) top_bytes);
}

int
main(void)
{
	check_abort(0, 1, "a savepoint that staged one record");
	check_abort(0, 40, "a savepoint that staged 40 records");
	check_abort(3, 5, "three records of the transaction and five of the savepoint");
	check_abort(4, 0, "a savepoint that staged nothing");
	return sift_check_summary();
}

/* Explicit unreached in-tree test doubles (not autostubbed) */
extern void pgshim_unreached(const char *what) __attribute__((noreturn));
void sift_cdi_fallback(Relation index, const SiftColDeltaStage *cd, const int *ord, int lo, int hi) { pgshim_unreached("sift_cdi_fallback"); }
bool sift_cdi_locate_published(Relation index, struct SiftF2Store *store, struct SiftTxnStage *st, uint64 tid, struct SiftF2Loc *loc, SiftPartTailView *tail, const SiftF2KeyRange *range) { pgshim_unreached("sift_cdi_locate_published"); }
void sift_col_delta_disk_abort(SiftColDeltaDiskChain *d) { pgshim_unreached("sift_col_delta_disk_abort"); }
bool sift_col_delta_disk_append_in_place(SiftColDeltaDiskChain *d, const SiftColDeltaAnchor *a, SiftColDeltaBatch *b, FullTransactionId next) { pgshim_unreached("sift_col_delta_disk_append_in_place"); }
SiftColDeltaWriter sift_col_delta_disk_writer(SiftColDeltaDiskChain *d) { pgshim_unreached("sift_col_delta_disk_writer"); }
int sift_col_delta_stage_coalesce(struct SiftColDeltaStage *st) { pgshim_unreached("sift_col_delta_stage_coalesce"); }
void sift_crash_point(SiftCrashPoint cp) { pgshim_unreached("sift_crash_point"); }
void sift_f2_cell_of_datum(const SiftF2Store *store, Form_pg_attribute att, Datum d, MemoryContext row_cx, bool spill, SiftCell *c) { pgshim_unreached("sift_f2_cell_of_datum"); }
bool sift_f2_fold_due(Relation rel, SiftColDeltaAnchor anchor, uint64 bytes) { pgshim_unreached("sift_f2_fold_due"); }
SiftF2GranuleBuf * sift_f2_gbuf_hold(SiftF2GranuleBuf *gb) { pgshim_unreached("sift_f2_gbuf_hold"); }
void sift_f2_gbuf_unhold(SiftF2GranuleBuf *gb) { pgshim_unreached("sift_f2_gbuf_unhold"); }
void sift_f2_gbuf_unref(SiftF2GranuleBuf *gb) { pgshim_unreached("sift_f2_gbuf_unref"); }
bool sift_f2_locate_cached_read(Relation rel, SiftF2Store *store, uint64 tid, SiftF2Loc *loc) { pgshim_unreached("sift_f2_locate_cached_read"); }
bool sift_f2_locate_published(Relation rel, SiftF2Store *store, uint64 tid, SiftF2Loc *loc) { pgshim_unreached("sift_f2_locate_published"); }
bool sift_f2_maint_request_tier(Relation rel, SiftMaintKind kind, int tier, uint64 part_id, const uint8 *key_lo) { pgshim_unreached("sift_f2_maint_request_tier"); }
const TupleTableSlotOps * sift_f2_slot_ops(void) { pgshim_unreached("sift_f2_slot_ops"); }
Datum sift_f2_slot_patch_datum(const SiftF2Store *store, Form_pg_attribute att, SiftCellKind kind, uint8 scale, const SiftColDeltaPatch *p, MemoryContext cx) { pgshim_unreached("sift_f2_slot_patch_datum"); }
SiftF2Store * sift_f2_store_open(Relation rel) { pgshim_unreached("sift_f2_store_open"); }
void sift_f2_store_pack_row(Relation rel, SiftF2Store *store, MemoryContext row_cx, const ItemPointerData *tid, const Datum *values, const bool *isnull, bool spill_wide_blobs, SiftCell *cells, SiftCell **elem, uint8 *key) { pgshim_unreached("sift_f2_store_pack_row"); }
void sift_fsm_note_orphans(const RelFileLocator *loc) { pgshim_unreached("sift_fsm_note_orphans"); }
bool sift_manifest_find_entry(Relation rel, uint64 part_id, const uint8 *key_lo, SiftPartitionEntry *out) { pgshim_unreached("sift_manifest_find_entry"); }
SiftColDeltaAnchor sift_manifest_read_col_delta(Relation rel, const SiftPartitionEntry *entry) { pgshim_unreached("sift_manifest_read_col_delta"); }
SiftPartDesc * sift_manifest_read_parts(Relation rel, const SiftPartitionEntry *entry, int *nparts) { pgshim_unreached("sift_manifest_read_parts"); }
MemoryContext sift_mem_allocset_create(MemoryContext parent, const char *name) { pgshim_unreached("sift_mem_allocset_create"); }
bool sift_part_lock_acquire(Relation rel, uint32 part_id, SiftPartLockKind kind, LOCKMODE mode, bool nowait) { pgshim_unreached("sift_part_lock_acquire"); }
void sift_part_lock_release(Relation rel, uint32 part_id, SiftPartLockKind kind, LOCKMODE mode) { pgshim_unreached("sift_part_lock_release"); }
void sift_row_key(const SiftPartSpec *spec, const SiftCell *cells, uint64 tid, uint8 *key) { pgshim_unreached("sift_row_key"); }
SiftRowState sift_row_state_at(Relation rel, uint64 tid, const SiftF2Loc *loc) { pgshim_unreached("sift_row_state_at"); }
void sift_stage_add(Relation rel, SiftTxnStage *st, const uint8 *key, uint64 tid, SiftStageBy by, const SiftCell *cells, const SiftCell *const *elem) { pgshim_unreached("sift_stage_add"); }
void sift_stage_conflict_in(Relation rel, BlockNumber *pages, int n) { pgshim_unreached("sift_stage_conflict_in"); }
SubTransactionId sift_stage_delete_sub(const SiftTxnStage *st, uint64 tid) { pgshim_unreached("sift_stage_delete_sub"); }
void sift_stage_delete_update(SiftTxnStage *st, const uint8 *key, uint64 old_tid, uint64 new_tid, SiftStageBy by) { pgshim_unreached("sift_stage_delete_update"); }
void sift_stage_flush_with_deletes(Relation rel) { pgshim_unreached("sift_stage_flush_with_deletes"); }
SiftTxnStage * sift_stage_get(Relation rel, const SiftPartSpec *spec) { pgshim_unreached("sift_stage_get"); }
bool sift_stage_has_pending(Relation rel) { pgshim_unreached("sift_stage_has_pending"); }
void sift_stage_host_staged(SiftTxnStage *st, uint64 bytes) { pgshim_unreached("sift_stage_host_staged"); }
void sift_struct_read_begin(Relation rel, SiftStructRead *read) { pgshim_unreached("sift_struct_read_begin"); }
void sift_struct_read_end(SiftStructRead *read) { pgshim_unreached("sift_struct_read_end"); }
void sift_tbl_f2_publish_staged(Relation rel, SiftF2Store *store, uint64 tid, SiftStageBy by, uint32 token) { pgshim_unreached("sift_tbl_f2_publish_staged"); }
void sift_tbl_f2_record_update(Relation rel, uint64 old_tid, uint64 new_tid, TransactionId xid, CommandId cid) { pgshim_unreached("sift_tbl_f2_record_update"); }
bool sift_tbl_f2_store_locked_row(Relation rel, SiftF2Store *store, SiftF2Loc *loc, TupleTableSlot *slot) { pgshim_unreached("sift_tbl_f2_store_locked_row"); }
void sift_tbl_f2_tid_next(Relation rel, SiftF2Store *store, ItemPointer tid) { pgshim_unreached("sift_tbl_f2_tid_next"); }
void sift_test_phase_wait(int phase) { pgshim_unreached("sift_test_phase_wait"); }
void sift_xlog_catch_release(SiftXlog *x, uint32 holdoff, Buffer extra) { pgshim_unreached("sift_xlog_catch_release"); }
