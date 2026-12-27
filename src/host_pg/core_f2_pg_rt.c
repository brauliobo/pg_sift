/*
 * host_pg/core_f2_pg_rt.c - Irreducible PG runtime state (LRU/XLog/RMGR leaves,
 * publish LWLock stripes, global stats/vtables, non-owned C shims, and SQL test
 * trampolines) for Format 2 Core. DSM tables (`McTable`, `RecycledShm`,
 * `OrphanHints`, `WideIoShm`) are orchestrated in Rust (`core_f2_dsm_rt.rs`).
 */
#include "core/host.h"
#include "executor/instrument.h"
#include "storage/lock.h"
#include "storage/proc.h"
#include "access/bufmask.h"
#include "access/xlog_internal.h"
#include "access/xlogutils.h"
#include "storage/buf_internals.h"
#include "core/ffi.h"
#include "core/f2/ffi.h"
#include "core/f2/manifest/ffi.h"
#include "core/shm/ffi.h"
#include "core/sql/inspect_ops.h"
#include "host_pg/ffi_pg.h"
#include "table/f2/col_delta/ffi.h"
SiftOwnerStats sift_owner_stats;
SiftRouteStats sift_route_stats;
#ifdef SIFT_TESTING
bool		sift_test_io_read_stream = true;
extern uint64 sift_test_manifest_full_reads, sift_test_manifest_dir_visits, sift_test_manifest_partlist_reads;
uint64		sift_test_manifest_full_reads, sift_test_manifest_dir_visits, sift_test_manifest_partlist_reads;
static uint64 plan_tail_hydrations;
#endif
extern uint32_t sift_rs_f2_crc32c(const uint8_t *data, size_t len);
extern SiftStatus sift_rs_col_delta_page_summary(const char *page, SiftColDeltaBatch *seen, SiftErrBuf *err);
extern SiftStatus sift_rs_col_delta_part_map_free(SiftColDeltaPartMap *m, SiftErrBuf *err);
extern SiftStatus sift_rs_col_delta_part_map_unref(SiftColDeltaPartMap *map, SiftErrBuf *err);
extern SiftStatus sift_rs_uncommitted_guard_track_part(SiftUncommittedGuard *g, const SiftPartDesc *d, uint32 part_id, SiftErrBuf *err);
extern SiftManifestRead sift_rs_manifest_read_range_impl(Relation rel, const uint8 *lo, const uint8 *hi);
extern SiftPartDesc *sift_rs_manifest_read_parts_impl(Relation rel, const SiftPartitionEntry *entry, int *nparts);
extern uint64 sift_rs_manifest_new_gen_impl(Relation rel, uint32 n);
extern void sift_rs_f2_space(const SiftApiRel *r, SiftApiSpace *s);
extern void sift_rs_f2_parts(PartRow *row, Relation rel);
extern void sift_rs_f2_fill(StatusRow *row, const SiftApiRel *r, const SiftApiSpace *sp);
extern void sift_rs_f2_maintain(const SiftApiRel *r, MaintainResult *res, bool force);
extern int64 sift_rs_f2_progress_total(Relation rel, bool promote);
extern void sift_rs_f2_quarantine_mark(Relation rel, bool already_flagged, int sqlerrcode, const char *reason);
extern const char *sift_rs_vm_identify(uint8_t info);
extern void sift_rs_cf2_vm_redo(XLogReaderState *r);
extern void sift_rs_cf2_vm_desc(StringInfo buf, XLogReaderState *r);
extern uint64 sift_rs_swept_clean_oldest(void);
extern bool sift_rs_swept_clean_evict(void);
extern bool sift_rs_orphan_hints_failed(void);
#ifdef SIFT_TESTING
extern SiftStatus sift_rs_cf2_test_sql(uint32 which, Oid relid, int64 arg1, int64 *out_val, SiftErrBuf *err);
#endif
void		sift_cf2_rt_swept_cache_register(void);
void		sift_cf2_rt_register_alloc_cbs(void (*x) (int), void (*s) (bool, uint32, uint32), void (*e) (bool));
uint32		sift_cf2_rt_blk_holdoff(Buffer buf);
void	   *sift_cf2_rt_wide_lru_op(uint32 op, const void *key, void *entry, uint32 *bytes_io, void **data_io);
void		sift_cf2_rt_proc_info(int *max_slots, int *my_slot);
void		sift_cf2_rt_xlog_crit(uint32 op, Relation rel, Buffer buf, const void *d0, uint32 l0, const void *d1, uint32 l1, uint8 rmid, uint8 info, uint32 flags);
void		sift_cf2_rt_xlog_desc_append(StringInfo buf, const char *s);
const SiftInspectOps sift_f2_inspect_ops = {
	.space = sift_rs_f2_space, .parts = sift_rs_f2_parts, .status = sift_rs_f2_fill,
	.maintain = sift_rs_f2_maintain, .progress_total = sift_rs_f2_progress_total,
	.quarantine_mark = sift_rs_f2_quarantine_mark, .l0_backlog_due = sift_f2_l0_backlog_due,
	.maintain_with_promote = true, .quarantine_on_write = true,
};
uint32 sift_crc32c(const void *d, Size n)
{
	return sift_rs_f2_crc32c((const uint8_t *) d, n);
}
void sift_col_delta_page_summary(const char *p, SiftColDeltaBatch *s)
{
	SIFT_RS_CALL(NULL, sift_rs_col_delta_page_summary(p, s, &_sift_eb));
}
void sift_col_delta_part_map_free(SiftColDeltaPartMap *m)
{
	SIFT_RS_CALL(NULL, sift_rs_col_delta_part_map_free(m, &_sift_eb));
}
void sift_col_delta_part_map_unref(SiftColDeltaPartMap *m)
{
	SIFT_RS_CALL(NULL, sift_rs_col_delta_part_map_unref(m, &_sift_eb));
}
void sift_uncommitted_guard_track_part(SiftUncommittedGuard *g, const SiftPartDesc *d, uint32 id)
{
	SIFT_RS_CALL(NULL, sift_rs_uncommitted_guard_track_part(g, d, id, &_sift_eb));
}
SiftManifestRead sift_manifest_read_range(Relation r, const uint8 *lo, const uint8 *hi)
{
	return sift_rs_manifest_read_range_impl(r, lo, hi);
}
SiftPartDesc *sift_manifest_read_parts(Relation r, const SiftPartitionEntry *e, int *n)
{
	return sift_rs_manifest_read_parts_impl(r, e, n);
}
uint64 sift_manifest_new_gen(Relation r, uint32 n)
{
	return sift_rs_manifest_new_gen_impl(r, n);
}
bool sift_fsm_scanned_here(Relation rel)
{
	return rel->rd_refcnt > 1;
}
uint32 sift_cf2_rt_blk_holdoff(Buffer buf)
{
	return buf != InvalidBuffer && !BufferIsLocal(buf);
}
void
sift_uncommitted_guard_rethrow(SiftUncommittedGuard *g, bool committed)
{
	ErrorData  *edata;
	MemoryContextSwitchTo(g->cx);
	edata = CopyErrorData();
	FlushErrorState();
	sift_uncommitted_guard_finish(g, committed);
	sift_error_rethrow(edata);
}
bool
sift_blk_locked_by_me(Buffer buf)
{
	if (BufferIsLocal(buf))
		return false;
#if PG_VERSION_NUM >= 190000
	return BufferIsLockedByMe(buf);
#else
	return LWLockHeldByMe(BufferDescriptorGetContentLock(GetBufferDescriptor(buf - 1)));
#endif
}
bool
sift_blk_share_now(Buffer buf)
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
bool
sift_f2_maintenance_busy(Relation rel)
{
	LOCKTAG		tag, reltag;
	SiftMaintShmem *m = sift_maint_table();
	if (m != NULL && sift_maint_rel_claimed(m, MyDatabaseId, RelationGetRelid(rel)))
		return true;
	SET_LOCKTAG_RELATION(reltag, rel->rd_lockInfo.lockRelId.dbId, rel->rd_lockInfo.lockRelId.relId);
	SET_LOCKTAG_PAGE(tag, rel->rd_lockInfo.lockRelId.dbId, rel->rd_lockInfo.lockRelId.relId, SIFT_F2_MAINT_LOCK_BLKNO);
	return sift_inspect_lock_busy(&reltag, ShareUpdateExclusiveLock) || sift_inspect_lock_busy(&tag, ExclusiveLock);
}

/* ---- Publish LWLock stripes ---- */
#define PUBLISH_TRANCHE "SiftManifestPublishWait"
#define PUBLISH_STRIPES 256
static void publish_init(SIFT_DSM_INIT_ARGS)
{
	LWLockPadded *locks = (LWLockPadded *) TYPEALIGN(PG_CACHE_LINE_SIZE, ptr);
	int			tranche = sift_tranche_new(PUBLISH_TRANCHE);
	for (int i = 0; i < PUBLISH_STRIPES; i++)
		LWLockInitialize(&locks[i].lock, tranche);
}
SiftManifestPublish
sift_manifest_publish_lock(Relation rel, LWLockMode mode)
{
	static LWLockPadded *locks;
	LWLock	   *lock;
	if (locks == NULL)
	{
		locks = (LWLockPadded *) TYPEALIGN(PG_CACHE_LINE_SIZE, sift_dsm_join(PUBLISH_TRANCHE, PUBLISH_STRIPES * sizeof(*locks) + PG_CACHE_LINE_SIZE, publish_init));
		sift_tranche_register(locks[0].lock.tranche, PUBLISH_TRANCHE);
	}
	lock = &locks[sift_fmix64(((uint64) rel->rd_locator.dbOid << 32) | rel->rd_locator.relNumber) % PUBLISH_STRIPES].lock;
	LWLockAcquire(lock, mode);
	return (SiftManifestPublish) {lock, InterruptHoldoffCount};
}
void
sift_manifest_publish_unlock(SiftManifestPublish publish)
{
	if (publish.lock != NULL)
	{
		InterruptHoldoffCount = Max(InterruptHoldoffCount, publish.holdoff);
		LWLockRelease(publish.lock);
	}
}

/* ---- Minimal DSM/spin/tranche/cache/xact hooks & Wide LRU ---- */
void sift_cf2_rt_proc_info(int *max_slots, int *my_slot)
{
	*max_slots = MaxBackends + NUM_AUXILIARY_PROCS;
	*my_slot = ParallelLeaderProcNumber == INVALID_PROC_NUMBER ? MyProcNumber : ParallelLeaderProcNumber;
}
void sift_cf2_rt_spin_init(slock_t *lock);
void sift_cf2_rt_spin_acquire(slock_t *lock);
void sift_cf2_rt_spin_release(slock_t *lock);
int sift_cf2_rt_tranche_new(const char *name);
void sift_cf2_rt_tranche_register(int id, const char *name);

void sift_cf2_rt_spin_init(slock_t *lock)
{
	SpinLockInit(lock);
}

void sift_cf2_rt_spin_acquire(slock_t *lock)
{
	SpinLockAcquire(lock);
}

void sift_cf2_rt_spin_release(slock_t *lock)
{
	SpinLockRelease(lock);
}

int sift_cf2_rt_tranche_new(const char *name)
{
	return sift_tranche_new(name);
}

void sift_cf2_rt_tranche_register(int id, const char *name)
{
	sift_tranche_register(id, name);
}

static uint64 swept_oldest_cb(void *ctx pg_attribute_unused())
{
	return sift_rs_swept_clean_oldest();
}
static bool swept_evict_cb(void *ctx pg_attribute_unused())
{
	return sift_rs_swept_clean_evict();
}
static const SiftCacheKind swept_kind = {.name = "clean_orphan_sweeps", .oldest = swept_oldest_cb, .evict_one = swept_evict_cb};
void sift_cf2_rt_swept_cache_register(void)
{
	static bool reg;
	if (!reg)
	{
		sift_cache_register(&swept_kind);
		reg = true;
	}
}
static void (*rs_xact_cb) (int);
static void (*rs_subxact_cb) (bool, uint32, uint32);
static void (*rs_exit_cb) (bool);
static bool alloc_cb_reg, rmgr_registered;
static void alloc_xact_cb(XactEvent ev, void *a pg_attribute_unused())
{
	if (sift_xact_is_end(ev) && rs_xact_cb != NULL)
		rs_xact_cb((int) ev);
}
static void alloc_subxact_cb(SubXactEvent ev, SubTransactionId my, SubTransactionId p, void *a pg_attribute_unused())
{
	if ((ev == SUBXACT_EVENT_ABORT_SUB || ev == SUBXACT_EVENT_COMMIT_SUB) && rs_subxact_cb != NULL)
		rs_subxact_cb(ev == SUBXACT_EVENT_ABORT_SUB, my, p);
}
static void alloc_exit_cb(int c pg_attribute_unused(), Datum a pg_attribute_unused())
{
	if (rs_exit_cb != NULL)
		rs_exit_cb(sift_rs_orphan_hints_failed());
}
void sift_cf2_rt_register_alloc_cbs(void (*x) (int), void (*s) (bool, uint32, uint32), void (*e) (bool))
{
	rs_xact_cb = x;
	rs_subxact_cb = s;
	rs_exit_cb = e;
	if (!alloc_cb_reg)
	{
		sift_xact_callback(alloc_xact_cb, NULL);
		sift_subxact_callback(alloc_subxact_cb, NULL);
		sift_shm_register_before_exit(alloc_exit_cb, 0);
		alloc_cb_reg = true;
	}
}
typedef struct WideBlkKey
{
	RelFileLocator locator;
	BlockNumber header_blk;
	uint32		part_id;
	uint64		part_gen;
	uint32		stream_id, block_idx;
} WideBlkKey;
typedef struct WideBlkEntry
{
	WideBlkKey	key;
	SiftCacheLruNode node;
	uint32		bytes;
	char	   *data;
} WideBlkEntry;
static void wide_blk_drop(void *entry)
{
	WideBlkEntry *e = entry;
	if (e->data != NULL)
	{
		sift_cache_free(e->data);
		e->data = NULL;
	}
}
static SiftCacheLru wide_blk_lru;
static const SiftCacheKind wide_blk_kind = SIFT_CACHE_LRU_KIND("core_f2_wide_blocks", &wide_blk_lru);
static SiftCacheLru wide_blk_lru = SIFT_CACHE_LRU("sift cache wide blocks", WideBlkKey, WideBlkEntry, node, wide_blk_drop, &wide_blk_kind);
void *
sift_cf2_rt_wide_lru_op(uint32 op, const void *key, void *entry, uint32 *bytes_io, void **data_io)
{
	if (op == 0)
	{
		WideBlkEntry *e = sift_cache_lru_find(&wide_blk_lru, key);
		if (e != NULL)
		{
			sift_cache_lru_touch(&wide_blk_lru, e);
			*bytes_io = e->bytes;
			*data_io = e->data;
			pgBufferUsage.shared_blks_hit += (e->bytes + BLCKSZ - 1) / BLCKSZ;
		}
		return e;
	}
	if (op == 1)
		return (sift_cache_limit_bytes() > 0 && sift_cache_room(SIFT_WIDE_BLOCK_SIZE)) ? sift_cache_lru_context(&wide_blk_lru) : NULL;
	if (op == 2)
	{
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

/* ---- Irreducible XLog crit-section / RMGR leaves ---- */
bool sift_vm_rmgr_active(void)
{
	return rmgr_registered;
}
void
sift_cf2_rt_xlog_crit(uint32 op, Relation rel, Buffer buf, const void *d0, uint32 l0, const void *d1, uint32 l1, uint8 rmid, uint8 info, uint32 flags)
{
	Page		page = BufferGetPage(buf);
	START_CRIT_SECTION();
	MarkBufferDirty(buf);
	if (op == 1)
		sift_xlog_pages_written++;
	if (RelationNeedsWAL(rel))
	{
		if (flags & 8U)
			log_newpage_buffer(buf, false);
		else
		{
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
bool sift_cf2_redo_record(XLogReaderState *r, const void **data, uint32 *len);
bool sift_cf2_redo_will_init(XLogReaderState *r);
bool sift_cf2_redo_block(XLogReaderState *r, const void **data, uint32 *len);
bool sift_cf2_redo_read(XLogReaderState *r, uint32 mode, Buffer *buf);
void sift_cf2_redo_conflict(uint32 mode, const RelFileLocator *locator);
void sift_cf2_redo_dirty(XLogReaderState *r, uint32 mode, Buffer buffer);
bool sift_cf2_redo_is(XLogReaderState *r, uint32 mode);

bool sift_cf2_redo_record(XLogReaderState *r, const void **data, uint32 *len)
{
	*data = XLogRecGetData(r);
	*len = XLogRecGetDataLen(r);
	return XLogRecHasBlockRef(r, 0);
}

bool sift_cf2_redo_will_init(XLogReaderState *r)
{
	return (XLogRecGetBlock(r, 0)->flags & BKPBLOCK_WILL_INIT) != 0;
}

bool sift_cf2_redo_block(XLogReaderState *r, const void **data, uint32 *len)
{
	Size		blen = 0;
	*data = XLogRecGetBlockData(r, 0, &blen);
	*len = (uint32) blen;
	return *data != NULL;
}

bool sift_cf2_redo_read(XLogReaderState *r, uint32 mode, Buffer *buf)
{
	return (mode == 0 ? XLogReadBufferForRedo(r, 0, buf) : XLogReadBufferForRedoExtended(r, 0, mode == 1 ? RBM_ZERO_AND_LOCK : RBM_ZERO_ON_ERROR, false, buf)) == BLK_NEEDS_REDO;
}

void sift_cf2_redo_conflict(uint32 mode, const RelFileLocator *locator)
{
	if (InHotStandby && TransactionIdIsNormal(mode))
		ResolveRecoveryConflictWithSnapshot(mode, false, *locator);
}

void sift_cf2_redo_dirty(XLogReaderState *r, uint32 mode, Buffer buffer)
{
	Page		page = BufferGetPage(buffer);
	if (mode & 1U)
		PageInit(page, BLCKSZ, mode >> 1);
	PageSetLSN(page, r->EndRecPtr);
	MarkBufferDirty(buffer);
}

bool sift_cf2_redo_is(XLogReaderState *r, uint32 mode)
{
	return (XLogRecGetInfo(r) & ~XLR_INFO_MASK) == mode;
}
void sift_cf2_rt_xlog_desc_append(StringInfo buf, const char *s)
{
	appendStringInfoString(buf, s);
}
static void vm_redo(XLogReaderState *r)
{
	uint8		info = XLogRecGetInfo(r) & ~XLR_INFO_MASK;
	if (info == SIFT_XLOG_CD_APPEND || info == SIFT_XLOG_CD_APPEND_ONE)
		sift_col_delta_append_redo(r);
	else if (info == SIFT_XLOG_L0_APPEND)
		sift_l0_xlog_redo(r);
	else if (info == SIFT_XLOG_PD_APPEND)
		sift_pd_xlog_redo(r);
	else if (info == SIFT_XLOG_STRUCT_REUSE)
		sift_fsm_struct_reuse_redo(r);
	else if (info == SIFT_XLOG_CDDIR_APPEND)
		sift_cddir_xlog_append_redo(r);
	else
		sift_rs_cf2_vm_redo(r);
}
static void vm_desc(StringInfo buf, XLogReaderState *r)
{
	uint8		info = XLogRecGetInfo(r) & ~XLR_INFO_MASK;
	if (info == SIFT_XLOG_CD_APPEND || info == SIFT_XLOG_CD_APPEND_ONE)
		sift_col_delta_append_desc(buf, r);
	else if (info == SIFT_XLOG_L0_APPEND)
		sift_l0_xlog_desc(buf, r);
	else if (info == SIFT_XLOG_PD_APPEND)
		sift_pd_xlog_desc(buf, r);
	else if (info == SIFT_XLOG_STRUCT_REUSE)
		appendStringInfoString(buf, "structural page reuse barrier");
	else if (info == SIFT_XLOG_CDDIR_APPEND)
		sift_cddir_xlog_append_desc(buf, r);
	else
		sift_rs_cf2_vm_desc(buf, r);
}
static void vm_mask(char *page, BlockNumber blkno pg_attribute_unused())
{
	mask_page_lsn_and_checksum(page);
	if (PageGetSpecialSize((Page) page) > 0)
		mask_unused_space(page);
	else
		((PageHeader) page)->pd_lower = MAXALIGN(SizeOfPageHeaderData);
}
void
sift_vm_xlog_init(void)
{
	static const RmgrData rmgr = {.rm_name = SIFT_RMGR_NAME, .rm_redo = vm_redo, .rm_desc = vm_desc, .rm_identify = sift_rs_vm_identify, .rm_mask = vm_mask};
	if (process_shared_preload_libraries_in_progress)
	{
		RegisterCustomRmgr(SIFT_RMGR_ID, &rmgr);
		rmgr_registered = true;
	}
}

#ifdef SIFT_TESTING
void sift_vm_redo_test(XLogReaderState *r)
{
	vm_redo(r);
}
void sift_f2_note_plan_tail_hydration(const SiftPartTailView *tv)
{
	plan_tail_hydrations += tv->tail_backed || tv->has_col_delta;
}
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
Datum sift_test_f2_plan_tail_hydrations(PG_FUNCTION_ARGS)
{
	PG_RETURN_INT64(plan_tail_hydrations);
}
#endif
