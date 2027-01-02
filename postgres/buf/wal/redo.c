#include "core/host.h"
#include "datatype/timestamp.h"
#include "executor/instrument.h"
#include "storage/lock.h"
#include "storage/proc.h"
#include "utils/wait_event.h"
#include "access/bufmask.h"
#include "access/xlog_internal.h"
#include "access/xlogutils.h"
#include "catalog/storage.h"
#include "catalog/storage_xlog.h"
#include "storage/buf_internals.h"
#include "storage/bulk_write.h"
#include "col/f2/ffi.h"
#include "col/f2/cube/int.h"
#include "core/ffi.h"
#include "core/f2/ffi.h"
#include "core/pg.h"
#include "core/runtime.h"
#include "core/scan_types.h"
#include "postgres/ffi.h"
#include "table/f2/ffi.h"
#include "postgres/callbacks/buf.h"
SiftOwnerStats sift_owner_stats;
SiftRouteStats sift_route_stats;
#ifdef SIFT_TESTING
bool		sift_test_io_read_stream = true;
extern uint64 sift_test_manifest_full_reads, sift_test_manifest_dir_visits, sift_test_manifest_partlist_reads;
uint64		sift_test_manifest_full_reads, sift_test_manifest_dir_visits, sift_test_manifest_partlist_reads;
static uint64 plan_tail_hydrations;
#endif
#define sift_rs_f2_crc32c ((uint32_t (*)(const uint8_t *data, size_t len)) sift_vtbl_f2_storage_host_pg[232])
#define sift_rs_col_delta_part_map_free ((SiftStatus (*)(SiftColDeltaPartMap *m, SiftErrBuf *err)) sift_vtbl_f2_storage_host_pg[229])
#define sift_rs_manifest_read_range_impl ((SiftManifestRead (*)(Relation rel, const uint8 *lo, const uint8 *hi)) sift_vtbl_f2_storage_host_pg[238])
#define sift_rs_manifest_read_parts_impl ((SiftPartDesc *(*)(Relation rel, const SiftPartitionEntry *entry, int *nparts)) sift_vtbl_f2_storage_host_pg[237])
#define sift_rs_manifest_new_gen_impl ((uint64 (*)(Relation rel, uint32 n)) sift_vtbl_f2_storage_host_pg[236])
extern const char *sift_rs_vm_identify(uint8_t info);
#define sift_rs_cf2_vm_redo ((void (*)(XLogReaderState *r)) sift_vtbl_f2_storage_host_pg[228])
#define sift_rs_cf2_vm_desc ((void (*)(StringInfo buf, XLogReaderState *r)) sift_vtbl_f2_storage_host_pg[227])
#define sift_rs_swept_clean_oldest ((uint64 (*)(void)) sift_vtbl_f2_storage_host_pg[244])
#define sift_rs_swept_clean_evict ((bool (*)(void)) sift_vtbl_f2_storage_host_pg[243])
#define sift_rs_orphan_hints_failed ((bool (*)(void)) sift_vtbl_f2_storage_host_pg[239])
#ifdef SIFT_TESTING
#define sift_rs_cf2_test_sql ((SiftStatus (*)(uint32 which, Oid relid, int64 arg1, int64 *out_val, SiftErrBuf *err)) sift_vtbl_f2_storage_host_pg_testing[7])
#endif
void		sift_cf2_rt_swept_cache_register(void);
void		sift_cf2_rt_register_alloc_cbs(void (*x) (int), void (*s) (bool, uint32, uint32), void (*e) (bool));
uint32		sift_cf2_rt_blk_holdoff(Buffer buf);
void	   *sift_cf2_rt_wide_lru_op(uint32 op, const void *key, void *entry, uint32 *bytes_io, void **data_io);
void		sift_cf2_rt_proc_info(int *max_slots, int *my_slot);
void		sift_cf2_rt_xlog_crit(uint32 op, Relation rel, Buffer buf, const void *d0, uint32 l0, const void *d1, uint32 l1, uint8 rmid, uint8 info, uint32 flags);
uint32 sift_crc32c(const void *d, Size n) { return sift_rs_f2_crc32c((const uint8_t *) d, n); }
void sift_col_delta_part_map_free(SiftColDeltaPartMap *m) { SIFT_RS_CALL(NULL, sift_rs_col_delta_part_map_free(m, &_sift_eb)); }
SiftManifestRead sift_manifest_read_range(Relation r, const uint8 *lo, const uint8 *hi) { return sift_rs_manifest_read_range_impl(r, lo, hi); }
SiftPartDesc *sift_manifest_read_parts(Relation r, const SiftPartitionEntry *e, int *n) { return sift_rs_manifest_read_parts_impl(r, e, n); }
uint64 sift_manifest_new_gen(Relation r, uint32 n) { return sift_rs_manifest_new_gen_impl(r, n); }
bool sift_fsm_scanned_here(Relation rel) { return rel->rd_refcnt > 1; }
uint32 sift_cf2_rt_blk_holdoff(Buffer buf) { return buf != InvalidBuffer && !BufferIsLocal(buf); }
bool sift_blk_locked_by_me(Buffer buf) {
	if (BufferIsLocal(buf))
		return false;
#if PG_VERSION_NUM >= 190000
	return BufferIsLockedByMe(buf);
#else
	return LWLockHeldByMe(BufferDescriptorGetContentLock(GetBufferDescriptor(buf - 1)));
#endif
}
bool sift_blk_share_now(Buffer buf)
{
	if (BufferIsLocal(buf))
		return true;
	Assert(!sift_blk_locked_by_me(buf));
#if PG_VERSION_NUM >= 190000
	return ConditionalLockBuffer(buf);
#else
	return LWLockConditionalAcquire(BufferDescriptorGetContentLock(GetBufferDescriptor(buf - 1)), LW_SHARED);
#endif
}
bool sift_f2_maintenance_busy(Relation rel) {
	LOCKTAG		tag, reltag;
	if (sift_maint_rel_claimed(RelationGetRelid(rel)))
		return true;
	SET_LOCKTAG_RELATION(reltag, rel->rd_lockInfo.lockRelId.dbId, rel->rd_lockInfo.lockRelId.relId);
	SET_LOCKTAG_PAGE(tag, rel->rd_lockInfo.lockRelId.dbId, rel->rd_lockInfo.lockRelId.relId, SIFT_F2_MAINT_LOCK_BLKNO);
	return sift_inspect_lock_busy(&reltag, ShareUpdateExclusiveLock) || sift_inspect_lock_busy(&tag, ExclusiveLock);
}
#define PUBLISH_TRANCHE "SiftManifestPublishWait"
#define PUBLISH_STRIPES 256
static void publish_init(SIFT_DSM_INIT_ARGS)
{
	LWLockPadded *locks = (LWLockPadded *) TYPEALIGN(PG_CACHE_LINE_SIZE, ptr);
	int			tranche = sift_tranche_new(PUBLISH_TRANCHE);
	for (int i = 0; i < PUBLISH_STRIPES; i++)
		LWLockInitialize(&locks[i].lock, tranche);
}
SiftManifestPublish sift_manifest_publish_lock(Relation rel, LWLockMode mode)
{
	static LWLockPadded *locks;
	LWLock	   *lock;
	if (locks == NULL) {
		locks = (LWLockPadded *) TYPEALIGN(PG_CACHE_LINE_SIZE, sift_dsm_join(PUBLISH_TRANCHE, PUBLISH_STRIPES * sizeof(*locks) + PG_CACHE_LINE_SIZE, publish_init));
		sift_tranche_register(locks[0].lock.tranche, PUBLISH_TRANCHE);
	}
	lock = &locks[sift_fmix64(((uint64) rel->rd_locator.dbOid << 32) | rel->rd_locator.relNumber) % PUBLISH_STRIPES].lock;
	LWLockAcquire(lock, mode);
	return (SiftManifestPublish) {lock, InterruptHoldoffCount};
}
void sift_manifest_publish_unlock(SiftManifestPublish publish) {
	if (publish.lock != NULL) {
		InterruptHoldoffCount = Max(InterruptHoldoffCount, publish.holdoff);
		LWLockRelease(publish.lock);
	}
}
void sift_cf2_rt_proc_info(int *max_slots, int *my_slot) {
	*max_slots = MaxBackends + NUM_AUXILIARY_PROCS;
	*my_slot = ParallelLeaderProcNumber == INVALID_PROC_NUMBER ? MyProcNumber : ParallelLeaderProcNumber;
}
void sift_cf2_rt_spin_init(slock_t *lock);
void sift_cf2_rt_spin_acquire(slock_t *lock);
void sift_cf2_rt_spin_release(slock_t *lock);
void sift_cf2_rt_spin_init(slock_t *lock) { SpinLockInit(lock); }
void sift_cf2_rt_spin_acquire(slock_t *lock) { SpinLockAcquire(lock); }
void sift_cf2_rt_spin_release(slock_t *lock) { SpinLockRelease(lock); }
static uint64 swept_oldest_cb(void *ctx pg_attribute_unused())
{
	return sift_rs_swept_clean_oldest();
}
static bool swept_evict_cb(void *ctx pg_attribute_unused()) { return sift_rs_swept_clean_evict(); }
static const SiftCacheKind swept_kind = {.name = "clean_orphan_sweeps", .oldest = swept_oldest_cb, .evict_one = swept_evict_cb};
void sift_cf2_rt_swept_cache_register(void) {
	static bool reg;
	if (!reg) {
		sift_cache_register(&swept_kind);
		reg = true;
	}
}
static void (*rs_xact_cb) (int);
static void (*rs_subxact_cb) (bool, uint32, uint32);
static void (*rs_exit_cb) (bool);
static bool alloc_cb_reg, rmgr_registered;
static void alloc_xact_cb(XactEvent ev, void *a pg_attribute_unused()) {
	if (sift_xact_is_end(ev) && rs_xact_cb != NULL)
		rs_xact_cb((int) ev);
}
static void alloc_subxact_cb(SubXactEvent ev, SubTransactionId my, SubTransactionId p, void *a pg_attribute_unused()) {
	if ((ev == SUBXACT_EVENT_ABORT_SUB || ev == SUBXACT_EVENT_COMMIT_SUB) && rs_subxact_cb != NULL)
		rs_subxact_cb(ev == SUBXACT_EVENT_ABORT_SUB, my, p);
}
static void alloc_exit_cb(int c pg_attribute_unused(), Datum a pg_attribute_unused()) {
	if (rs_exit_cb != NULL)
		rs_exit_cb(sift_rs_orphan_hints_failed());
}
void sift_cf2_rt_register_alloc_cbs(void (*x) (int), void (*s) (bool, uint32, uint32), void (*e) (bool)) {
	rs_xact_cb = x;
	rs_subxact_cb = s;
	rs_exit_cb = e;
	if (!alloc_cb_reg) {
		sift_xact_callback(alloc_xact_cb, NULL);
		sift_subxact_callback(alloc_subxact_cb, NULL);
		sift_shm_register_before_exit(alloc_exit_cb, 0);
		alloc_cb_reg = true;
	}
}
typedef struct WideBlkKey {
	RelFileLocator locator;
	BlockNumber header_blk;
	uint32		part_id;
	uint32		pad;
	uint64		part_gen;
	uint32		stream_id, block_idx;
} WideBlkKey;
typedef struct WideBlkEntry {
	WideBlkKey	key;
	SiftCacheLruNode node;
	uint32		bytes;
	char	   *data;
} WideBlkEntry;
static void wide_blk_drop(void *entry) {
	WideBlkEntry *e = entry;
	if (e->data != NULL) {
		sift_cache_free(e->data);
		e->data = NULL;
	}
}
static SiftCacheLru wide_blk_lru;
static const SiftCacheKind wide_blk_kind = SIFT_CACHE_LRU_KIND("core_f2_wide_blocks", &wide_blk_lru);
static SiftCacheLru wide_blk_lru = SIFT_CACHE_LRU("sift cache wide blocks", WideBlkKey, WideBlkEntry, node, wide_blk_drop, &wide_blk_kind);
void * sift_cf2_rt_wide_lru_op(uint32 op, const void *key, void *entry, uint32 *bytes_io, void **data_io) {
	if (op == 0) {
		WideBlkEntry *e = sift_cache_lru_find(&wide_blk_lru, key);
		if (e != NULL) {
			sift_cache_lru_touch(&wide_blk_lru, e);
			*bytes_io = e->bytes;
			*data_io = e->data;
			pgBufferUsage.shared_blks_hit += (e->bytes + BLCKSZ - 1) / BLCKSZ;
		}
		return e;
	}
	if (op == 1)
		return (sift_cache_limit_bytes() > 0 && sift_cache_room(SIFT_WIDE_BLOCK_SIZE)) ? sift_cache_lru_context(&wide_blk_lru) : NULL;
	if (op == 2) {
		WideBlkEntry *e = sift_cache_lru_enter(&wide_blk_lru, key);
		e->bytes = *bytes_io;
		e->data = *data_io;
		if (!sift_cache_commit())
			sift_cache_lru_remove(&wide_blk_lru, e);
		return e;
	}
	if (op == 3 && entry != NULL)
		sift_cache_free(entry);
	return NULL;
}
bool sift_vm_rmgr_active(void) { return rmgr_registered; }
void sift_cf2_rt_xlog_crit(uint32 op, Relation rel, Buffer buf, const void *d0, uint32 l0, const void *d1, uint32 l1, uint8 rmid, uint8 info, uint32 flags)
{
	Page		page = BufferGetPage(buf);
	START_CRIT_SECTION();
	MarkBufferDirty(buf);
	if (op == 1)
		sift_xlog_pages_written++;
	if (RelationNeedsWAL(rel)) {
		if (flags & 8U)
			log_newpage_buffer(buf, false);
		else {
			XLogBeginInsert();
			if (flags & 4U)
				((PageHeader) page)->pd_lower = (uint16) (flags >> 16);
			if (d0 != NULL && l0 > 0)
				XLogRegisterData((char *) unconstify(void *, d0), l0);
			if (d1 != NULL && l1 > 0 && !(flags & 2U))
				XLogRegisterData((char *) unconstify(void *, d1), l1);
			XLogRegisterBuffer(0, buf, (flags & 1U) ? REGBUF_WILL_INIT : REGBUF_STANDARD);
			if (d1 != NULL && l1 > 0 && (flags & 2U))
				XLogRegisterBufData(0, (char *) unconstify(void *, d1), l1);
			PageSetLSN(page, XLogInsert(rmid, info));
		}
	}
	END_CRIT_SECTION();
}
static void vm_redo(XLogReaderState *r)
{
	uint8		info = XLogRecGetInfo(r) & ~XLR_INFO_MASK;
	if (info == SIFT_XLOG_CD_APPEND || info == SIFT_XLOG_CD_APPEND_ONE || info == SIFT_XLOG_CDDIR_APPEND)
		sift_col_delta_append_redo(r);
	else if (info == SIFT_XLOG_L0_APPEND)
		sift_l0_xlog_redo(r);
	else if (info == SIFT_XLOG_PD_APPEND)
		sift_pd_xlog_redo(r);
	else if (info == SIFT_XLOG_STRUCT_REUSE)
		sift_fsm_struct_reuse_redo(r);
	else
		sift_rs_cf2_vm_redo(r);
}
static void vm_desc(StringInfo buf, XLogReaderState *r)
{
	uint8		info = XLogRecGetInfo(r) & ~XLR_INFO_MASK;
	if (info == SIFT_XLOG_CD_APPEND || info == SIFT_XLOG_CD_APPEND_ONE || info == SIFT_XLOG_CDDIR_APPEND)
		sift_col_delta_append_desc(buf, r);
	else if (info == SIFT_XLOG_L0_APPEND)
		sift_l0_xlog_desc(buf, r);
	else if (info == SIFT_XLOG_STRUCT_REUSE)
		appendStringInfoString(buf, "structural page reuse barrier");
	else
		sift_rs_cf2_vm_desc(buf, r);
}
static void vm_mask(char *page, BlockNumber blkno pg_attribute_unused()) {
	mask_page_lsn_and_checksum(page);
	if (PageGetSpecialSize((Page) page) > 0)
		mask_unused_space(page);
	else
		((PageHeader) page)->pd_lower = MAXALIGN(SizeOfPageHeaderData);
}
void sift_vm_xlog_init(void) {
	static const RmgrData rmgr = {.rm_name = SIFT_RMGR_NAME, .rm_redo = vm_redo, .rm_desc = vm_desc, .rm_identify = sift_rs_vm_identify, .rm_mask = vm_mask};
	if (process_shared_preload_libraries_in_progress) {
		RegisterCustomRmgr(SIFT_RMGR_ID, &rmgr);
		rmgr_registered = true;
	}
}
#ifdef SIFT_TESTING
void sift_vm_redo_test(XLogReaderState *r) { vm_redo(r); }
void sift_f2_note_plan_tail_hydration(const SiftPartTailView *tv) { plan_tail_hydrations += tv->tail_backed || tv->has_col_delta; }
#define CF2_TEST_FN(nm, id, a1, ret) \
	PG_FUNCTION_INFO_V1(nm); \
	Datum nm(PG_FUNCTION_ARGS) { int64 v = 0; SIFT_RS_CALL(NULL, sift_rs_cf2_test_sql((id), PG_GETARG_OID(0), (a1), &v, &_sift_eb)); ret; }
CF2_TEST_FN(sift_test_f2_require_compat, 0, PG_GETARG_INT64(1), PG_RETURN_VOID())
CF2_TEST_FN(sift_test_f2_middle_leaf, 1, 0, PG_RETURN_INT64(v))
CF2_TEST_FN(sift_test_f2_note_orphans, 2, 0, PG_RETURN_VOID())
CF2_TEST_FN(sift_test_f2_swept_start, 3, 0, PG_RETURN_INT64(v))
CF2_TEST_FN(sift_test_f2_swept_current, 4, 0, PG_RETURN_BOOL(v != 0))
#undef CF2_TEST_FN
PG_FUNCTION_INFO_V1(sift_test_f2_plan_tail_hydrations);
Datum sift_test_f2_plan_tail_hydrations(PG_FUNCTION_ARGS) { PG_RETURN_INT64(plan_tail_hydrations); }
#endif
static inline BlockNumber sift_main_nblocks(Relation rel) { return smgrnblocks(RelationGetSmgr(rel), MAIN_FORKNUM); }
#ifdef SIFT_TESTING
#define IO_STREAM_ON sift_test_io_read_stream
#else
#define IO_STREAM_ON true
#endif
#define SIFT_IOS_RING_KB 2048
typedef struct CF2StatusFill {
	int64		data_bytes, meta_bytes, scope_bytes, skip_bytes, slack_bytes, used_bytes, size;
	int32		partitions, slabs, l0_parts, l1_parts, l2_parts, hot_parts, cold_parts;
	int64		granules, dirty_rows;
	int16		scopes;
	const char *due_name;
	int32		maint_failures;
	TimestampTz last_maint_at;
	int64		dirty_granules;
	int16		stale_scopes;
	int64		struct_pending_blocks;
} CF2StatusFill;
#define sift_rs_f2_preagg_bytes ((uint64 (*)(const SiftSecDirEntry *secs, int32 nsec)) sift_vtbl_f2_storage_host_pg[235])
#define sift_rs_ios_next_block_cb ((BlockNumber (*)(void *ios, SiftIoBufMeta *meta)) sift_vtbl_f2_storage_host_pg[236])
static BlockNumber ios_stream_cb(ReadStream *s pg_attribute_unused(), void *priv, void *pb) { return sift_rs_ios_next_block_cb(priv, pb); }
static void emit_part_row(Relation rel, uint64 part_id, const SiftPartDesc *d, void *arg) {
	PartRow    *row = arg;
	SiftPart   *part = sift_part_open_desc(rel, d, (uint32) part_id);
	const char *kind = sift_part_section(part, SEC_SCOPE_COW_EM) != NULL ? "scope_entity_month"
		: sift_part_section(part, SEC_SCOPE_COW_MM) != NULL ? "scope_monthmap" : sift_part_section(part, SEC_SCOPE_COW_CHUNK) != NULL ? "scope_chunk" : "immutable";
	static const int cols[] = {PC_PART_ID, PC_PART_GEN, PC_LEVEL, PC_ROWS, PC_DEAD_ROWS, PC_BYTES, PC_GRANULES, PC_EXTENTS, PC_HAS_DV, PC_UNFROZEN, PC_MIN_XID, PC_MAX_XID, PC_PREAGG_BYTES};
	Datum vals[] = {Int64GetDatum((int64) part_id), Int64GetDatum((int64) d->part_gen), Int16GetDatum((int16) d->level),
					Int64GetDatum((int64) d->nrows), Int64GetDatum((int64) sift_dv_part_ndead(rel, d)), Int64GetDatum((int64) d->nbytes),
					Int32GetDatum((int32) part->hdr.ngranules), Int32GetDatum((int32) part->hdr.total_extents), BoolGetDatum(d->dv_blk != InvalidBlockNumber),
					BoolGetDatum((d->flags & SIFT_PART_FLAG_UNFROZEN) != 0), TransactionIdGetDatum(XidFromFullTransactionId(d->min_xid)),
					TransactionIdGetDatum(XidFromFullTransactionId(d->max_xid)), Int64GetDatum((int64) sift_rs_f2_preagg_bytes(part->secdir, (int32) part->hdr.nsec))};
	part_row_begin(row, kind);
	for (int i = 0; i < (int) lengthof(cols); i++)
		part_row_set(row, cols[i], vals[i]);
	part_row_emit(row);
}
SIFT_PG_LEAF(sift_cf2_pg_meta_page, (void **arg_p1, int64 *arg_i1, void *arg_p0, int64 arg_i0, SiftErrBuf *err)) {
	(*arg_p1) = BufferGetPage((Buffer) ((*arg_i1) = sift_col_meta_lock(arg_p0, (int) arg_i0)));
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_publish, (void **arg_p1, void *arg_p0, bool arg_b0, SiftErrBuf *err)) {
	*(SiftManifestPublish *) (*arg_p1) = sift_manifest_publish_lock(arg_p0, arg_b0 ? LW_EXCLUSIVE : LW_SHARED);
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_lease, (uint64 *arg_u0, void *arg_p0, uint32 arg_n0, void *arg_p1, SiftErrBuf *err)) {
	uint64 got = 0;
	(*arg_u0) = sift_lease_take(SIFT_LEASE_GEN, &((Relation) arg_p0)->rd_locator, arg_n0, arg_n0, arg_p1, arg_p0, &got);
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_combine, (bool arg_b0, void *arg_p0, void *arg_p1, void *arg_p2, void *arg_p3, void *arg_p4, uint64 *arg_u0, SiftErrBuf *err)) {
	if (arg_b0) sift_comb_submit(arg_p0, arg_p1, arg_p2, arg_p3, arg_p4, (Size) (*arg_u0));
	else (*arg_u0) = sift_mc_commit(arg_p0, arg_p1, arg_p2, arg_p3, arg_p4);
} SIFT_PG_END
typedef struct ScopeCowDeadAcc { bool done; uint64 dead_bytes, total_bytes; } ScopeCowDeadAcc;
static void scope_cow_dead_visit(Relation rel, uint64 id pg_attribute_unused(), const SiftPartDesc *part, void *arg) {
	ScopeCowDeadAcc *acc = arg;
	if (!acc->done) { acc->done = true; sift_scope_cow_dead_bytes(rel, part, &acc->dead_bytes, &acc->total_bytes); }
}
SIFT_PG_LEAF(sift_cf2_pg_inspect_dead, (int64 *arg_i0, void *arg_p0, void *arg_p1, bool arg_b0, uint64 *arg_u0, SiftErrBuf *err)) {
	ScopeCowDeadAcc cow = {0};
	(*arg_i0) = sift_derived_inspect_parts(arg_p0, arg_p1, arg_b0 ? scope_cow_dead_visit : NULL, &cow);
	(*arg_u0) = cow.dead_bytes;
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_wal_finish, (void *arg_p0, SiftErrBuf *err)) { sift_xlog_finish(arg_p0); } SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_blocks, (uint32 *arg_n0, bool arg_b0, void *arg_p0, SiftErrBuf *err)) {
	(*arg_n0) = (arg_b0 || ((Relation) arg_p0)->rd_rel->relkind == 0) ? sift_main_nblocks(arg_p0) : RelationGetNumberOfBlocks(arg_p0);
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_point, (void *arg_p0, SiftErrBuf *err)) { SIFT_POINT(arg_p0); } SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_wait_tail, (bool arg_b0, SiftErrBuf *err)) {
	SIFT_TAIL_WAIT_GATE();
	CHECK_FOR_INTERRUPTS();
	(void) WaitLatch(MyLatch, WL_LATCH_SET | WL_TIMEOUT | WL_EXIT_ON_PM_DEATH, arg_b0 ? 1 : SIFT_TAIL_SHRINK_WAIT_MS + (pg_prng_uint32(&pg_global_prng_state) % SIFT_TAIL_SHRINK_WAIT_MS), WAIT_EVENT_VACUUM_TRUNCATE);
	ResetLatch(MyLatch);
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_invalidate_blocks, (void *arg_p0, uint32 *arg_n0, bool *arg_b0, SiftErrBuf *err)) {
	Relation	rel = arg_p0;
	SMgrRelation reln = RelationGetSmgr(rel);
	ForkNumber	fork = MAIN_FORKNUM;
	BlockNumber old;
	reln->smgr_targblock = InvalidBlockNumber;
	for (int i = 0; i <= MAX_FORKNUM; i++)
		reln->smgr_cached_nblocks[i] = InvalidBlockNumber;
	old = smgrnblocks(reln, MAIN_FORKNUM);
	SIFT_F2_GATE(SIFT_F2_GATE_TRUNCATE);
	if (!sift_maint_standby_blocks_tail()) {
		RelationPreTruncate(rel);
		MyProc->delayChkptFlags |= DELAY_CHKPT_START | DELAY_CHKPT_COMPLETE;
		START_CRIT_SECTION();
		if (RelationNeedsWAL(rel)) {
			xl_smgr_truncate xlrec = {.blkno = (*arg_n0), .rlocator = rel->rd_locator, .flags = SMGR_TRUNCATE_HEAP};
			XLogBeginInsert();
			XLogRegisterData((char *) &xlrec, sizeof(xlrec));
			XLogFlush(XLogInsert(RM_SMGR_ID, XLOG_SMGR_TRUNCATE | XLR_SPECIAL_REL_UPDATE));
		}
		sift_smgrtruncate(RelationGetSmgr(rel), &fork, 1, &old, &(*arg_n0));
		END_CRIT_SECTION();
		MyProc->delayChkptFlags &= ~(DELAY_CHKPT_START | DELAY_CHKPT_COMPLETE);
		(*arg_b0) = true;
	}
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_smgr, (void *arg_p0, uint32 arg_n3, uint32 *arg_n2, uint32 arg_n0, uint32 arg_n1, SiftErrBuf *err)) {
	SMgrRelation smgr = RelationGetSmgr((Relation) arg_p0);
	if (arg_n3 == 0) {
		sift_extension_lock(arg_p0);
		(*arg_n2) = smgrnblocks(smgr, MAIN_FORKNUM);
	} else if (arg_n3 == 1)
		smgrzeroextend(smgr, MAIN_FORKNUM, arg_n0, arg_n1, false);
	else if (arg_n3 == 2)
		(*arg_n2) = sift_extend_zeroed_locked_to(arg_p0, smgrnblocks(smgr, MAIN_FORKNUM), arg_n0);
	else {
		smgr->smgr_targblock = InvalidBlockNumber;
		for (int i = 0; i <= MAX_FORKNUM; i++)
			smgr->smgr_cached_nblocks[i] = InvalidBlockNumber;
		(*arg_n2) = smgrnblocks(smgr, MAIN_FORKNUM);
	}
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_bulk_write, (void *arg_p0, uint32 arg_n0, void *arg_p1, SiftErrBuf *err)) {
	smgr_bulk_write(arg_p0, arg_n0, arg_p1, true); /* STOR[STOR-WAL-01] */
	sift_progress_build_pages(1);
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_stream_begin, (uint32 arg_n1, void **arg_p2, void **arg_p3, uint32 arg_n0, void *arg_p0, void *arg_p1, SiftErrBuf *err)) {
	static const int ft[4] = {READ_STREAM_DEFAULT, READ_STREAM_FULL | READ_STREAM_SEQUENTIAL, READ_STREAM_FULL | READ_STREAM_MAINTENANCE | READ_STREAM_SEQUENTIAL, READ_STREAM_FULL};
	BufferAccessStrategy bas = sift_maint_ring != NULL ? sift_maint_ring : arg_n1 == 1 ? GetAccessStrategyWithSize(BAS_BULKREAD, SIFT_IOS_RING_KB) : arg_n1 == 2 ? GetAccessStrategy(BAS_VACUUM) : NULL;
	(*arg_p2) = bas;
	if (IO_STREAM_ON)
		(*arg_p3) = read_stream_begin_relation(ft[arg_n0 & 3] | SIFT_READ_STREAM_BATCHING, bas, arg_p0, MAIN_FORKNUM, ios_stream_cb, arg_p1, sizeof(SiftIoBufMeta));
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_inspect_parts, (uint32 arg_n0, void *arg_p0, void *arg_p1, void *arg_p2, uint64 arg_u0, SiftErrBuf *err)) {
	if (arg_n0 == 0)
		sift_derived_inspect_parts(arg_p0, arg_p1, emit_part_row, arg_p2);
	else if (arg_n0 == 1)
		emit_part_row(arg_p0, arg_u0, arg_p1, arg_p2);
	else {
		part_row_begin(arg_p0, "buffer");
		part_row_set(arg_p0, PC_PART_ID, Int64GetDatum((int64) arg_u0));
		part_row_set(arg_p0, PC_PART_GEN, Int64GetDatum(0));
		part_row_set(arg_p0, PC_LEVEL, Int16GetDatum(0));
		part_row_emit(arg_p0);
	}
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_status, (void *arg_p0, void *arg_p1, SiftErrBuf *err)) {
	StatusRow  *r = arg_p0;
	const CF2StatusFill *f = arg_p1;
	static const int c64[] = {ST_DATA_BYTES, ST_META_BYTES, ST_SCOPE_BYTES, ST_SKIP_BYTES, ST_SLACK_BYTES, ST_GRANULES, ST_DIRTY_ROWS, ST_SHM_MANIFEST_BYTES, ST_DIRTY_GRANULES, ST_STRUCT_PENDING_BLOCKS};
	static const int c32[] = {ST_PARTITIONS, ST_L0_SLABS, ST_L0_PARTS, ST_L1_PARTS, ST_L2_PARTS, ST_HOT_PARTS, ST_COLD_PARTS, ST_MAINT_FAILURES};
	int64		v64[] = {f->data_bytes, f->meta_bytes, f->scope_bytes, f->skip_bytes, f->slack_bytes, f->granules, f->dirty_rows, 0, f->dirty_granules, f->struct_pending_blocks};
	int32		v32[] = {f->partitions, f->slabs, f->l0_parts, f->l1_parts, f->l2_parts, f->hot_parts, f->cold_parts, f->maint_failures};
	for (int i = 0; i < (int) lengthof(c64); i++) put_i64(r, c64[i], v64[i]);
	for (int i = 0; i < (int) lengthof(c32); i++) put_i32(r, c32[i], v32[i]);
	put_percent(r, ST_UTIL_PCT, f->used_bytes, f->size);
	put(r, ST_SCOPES, Int16GetDatum(f->scopes));
	put(r, ST_STALE_SCOPES, Int16GetDatum(f->stale_scopes));
	if (f->due_name != NULL) put_text(r, ST_MAINT_DUE, f->due_name);
	put_ts(r, ST_LAST_MAINT_AT, f->last_maint_at);
	put_bool(r, ST_SHM_MANIFEST_CACHED, false);
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_vacuum, (bool arg_b0, void *arg_p0, bool arg_b1, uint32 *arg_n0, SiftErrBuf *err)) {
	if (arg_b0) {
		IndexVacuumInfo info = {.index = arg_p0};
		SiftMaintStep step = SIFT_MSTEP_DONE;
		(void) sift_f2_vacuum_run_step(&info, NULL, arg_b1 ? SIFT_F2_VACUUM_MERGE_ALL : SIFT_F2_VACUUM_MAINTAIN, &step);
		(*arg_n0) = (uint32) step;
	} else
		sift_tbl_f2_vacuum(arg_p0, &(VacuumParams){.options = VACOPT_VACUUM | (arg_b1 ? VACOPT_FREEZE | VACOPT_DISABLE_PAGE_SKIPPING : 0),
			.freeze_min_age = arg_b1 ? 0 : -1, .freeze_table_age = arg_b1 ? 0 : -1, .multixact_freeze_min_age = arg_b1 ? 0 : -1,
			.multixact_freeze_table_age = arg_b1 ? 0 : -1, .SIFT_VACPARAM_LOG_MIN_DURATION = -1, .index_cleanup = VACOPTVALUE_ENABLED,
			.truncate = VACOPTVALUE_ENABLED}, GetAccessStrategy(BAS_VACUUM), true);
} SIFT_PG_END
SIFT_PG_ACCESSOR(sift_peek_pg_environment, (uint32 *arg_n0, int64 *arg_i0, int64 *arg_i1, uint32 *arg_n1)) {
	(*arg_n0) = ((!AmAutoVacuumWorkerProcess() && MyBgworkerEntry == NULL) ? 1U : 0U) | (((MyProc->statusFlags & PROC_IN_VACUUM) != 0) ? 2U : 0U)
		| (message_level_is_interesting(NOTICE) ? 4U : 0U) | (sift_async_maintenance ? 8U : 0U) | (SIFT_COL_DELTA_ENABLED() ? 16U : 0U)
		| (sift_standby_conflicts ? 32U : 0U) | (IsParallelWorker() ? 64U : 0U) | (sift_f24_ext_write_allowed() ? 128U : 0U);
	(*arg_i0) = sift_format_version;
	(*arg_i1) = sift_log_min_duration;
	(*arg_n1) = MyDatabaseId;
}
SIFT_PG_ACCESSOR(sift_peek_pg_report, (uint32 arg_n0, void *arg_p0, void *arg_p1, void *arg_p2)) {
	int lvl = arg_n0 == 0 ? DEBUG1 : arg_n0 == 1 ? LOG : arg_n0 == 2 ? LOG_SERVER_ONLY : arg_n0 == 3 ? INFO : NOTICE;
	ereport(lvl, (errmsg("%s", (const char *) arg_p0), arg_p1 != NULL ? errdetail("%s", (const char *) arg_p1) : 0, arg_p2 != NULL ? errhint("%s", (const char *) arg_p2) : 0));
}
SIFT_PG_ACCESSOR(sift_peek_pg_runtime, (uint32 arg_n0, int64 arg_i0, void *arg_p0)) {
	switch (arg_n0) {
		case 2: SIFT_NOTE_BLOCK0_X((int) arg_i0); break;
		case 3: sift_struct_epoch_stats.reader_blocked++; break;
		case 4: sift_struct_epoch_stats.replay_blocked++; break;
		case 5: sift_struct_epoch_stats.meta_locks++; break;
		case 6: sift_lru_hold(arg_p0); break;
		case 7: sift_lru_release(arg_p0); break;
	}
}
SIFT_PG_ACCESSOR(sift_peek_pg_phase_log, (bool arg_b0)) {
#ifdef SIFT_TESTING
	if (sift_test_phase_gate)
		elog(DEBUG1, "sift scope directory: guarded=%d", arg_b0);
#endif
}
