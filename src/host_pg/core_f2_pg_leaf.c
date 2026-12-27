/*
 * host_pg/core_f2_pg_leaf.c - Ultra-thin flat SIFT_HOST_TRY PG C-API leaf
 * operations for Format 2 Core. Non-throwing PG/sift C symbols are called
 * directly from Rust; only throwing PG calls and PG macros live here.
 */
#include "core/host.h"
#include "table/f2/ffi.h"
#include "datatype/timestamp.h"
#include "executor/instrument.h"
#include "storage/proc.h"
#include "utils/wait_event.h"
#include "access/relation.h"
#include "catalog/storage.h"
#include "catalog/storage_xlog.h"
#include "storage/bulk_write.h"
#include "col/f2/col_delta/idx.h"
#include "col/f2/derived/ffi.h"
#include "col/f2/ffi.h"
#include "col/f2/l0/shard_dir.h"
#include "col/f2/scope/ffi.h"
#include "col/f2/scope/chunk_tree.h"
#include "col/f2/vacuum/ffi.h"
#include "col/granule/filter.h"
#include "core/runtime.h"
#include "core/ffi.h"
#include "core/f2/ffi.h"
#include "core/f2/fsm/ffi.h"
#include "core/f2/manifest/ffi.h"
#include "core/maint/maint.h"
#include "core/pg.h"
#include "core/shm/ffi.h"
#include "core/sql/inspect_ops.h"
#include "host_pg/ffi_pg.h"

static inline BlockNumber
sift_main_nblocks(Relation rel)
{
	return smgrnblocks(RelationGetSmgr(rel), MAIN_FORKNUM);
}


#ifdef SIFT_TESTING
extern bool sift_test_io_read_stream;
#define IO_STREAM_ON sift_test_io_read_stream
#else
#define IO_STREAM_ON true
#endif
#define SIFT_IOS_RING_KB 2048
typedef struct CF2StatusFill
{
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
typedef struct SlabDirCbCtx
{
	void	   *ctx;
	void		(*cb) (void *, uint32, BlockNumber);
} SlabDirCbCtx;
typedef struct SlabWideCbCtx
{
	Relation	rel;
	const SiftF2HostOps *host;
	SiftExtVec *wide;
} SlabWideCbCtx;
typedef struct ScopeCowDeadAcc
{
	bool		done;
	uint64		dead_bytes, total_bytes;
} ScopeCowDeadAcc;
extern uint64 sift_rs_f2_preagg_bytes(const SiftSecDirEntry *secs, int32 nsec);
extern BlockNumber sift_rs_ios_next_block_cb(void *ios, SiftIoBufMeta *meta);
extern uint32_t sift_rs_f2_codec_class(uint16_t enc);

static void pm_unref_cb(void *arg)
{
	sift_col_delta_part_map_unref(arg);
}
static BlockNumber ios_stream_cb(ReadStream *s pg_attribute_unused(), void *priv, void *pb)
{
	return sift_rs_ios_next_block_cb(priv, pb);
}
static void walk_slab_dir_cb(void *ctx, BlockNumber blk, const char *pg)
{
	((SlabDirCbCtx *) ctx)->cb(((SlabDirCbCtx *) ctx)->ctx, SiftPageGetOpaque((Page) unconstify(char *, pg))->type == SIFT_PT_PEND_DEL ? SIFT_BLK_PEND : SIFT_BLK_SLAB, blk);
}
static void walk_slab_wide_cb(const SiftRowBuf *rb pg_attribute_unused(), int col pg_attribute_unused(), int row pg_attribute_unused(), const char *b, uint32 len, void *arg)
{
	((SlabWideCbCtx *) arg)->host->release_wide_ref(((SlabWideCbCtx *) arg)->rel, b, len, ((SlabWideCbCtx *) arg)->wide);
}
static void scope_cow_dead_visit(Relation rel, uint64 id pg_attribute_unused(), const SiftPartDesc *part, void *arg)
{
	ScopeCowDeadAcc *acc = arg;
	if (!acc->done)
	{
		acc->done = true;
		sift_scope_cow_dead_bytes(rel, part, &acc->dead_bytes, &acc->total_bytes);
	}
}
static void copy_extents_out(MemoryContext old, MemoryContext open_cx, const SiftExtent *src, int n, void **out_p, int64 *out_n, bool rel_os)
{
	uint64		smem;
	Assert(old != open_cx);	/* the copy must outlive the reset below */
	MemoryContextSwitchTo(old);
	if (n > 0 && src != NULL)
	{
		*out_p = palloc((Size) n * sizeof(SiftExtent));
		memcpy(*out_p, src, (Size) n * sizeof(SiftExtent));
		*out_n = n;
	}
	smem = rel_os ? MemoryContextMemAllocated(open_cx, true) : 0;
	MemoryContextReset(open_cx);
	if (smem > 0)
		sift_mem_release_os(smem);
}
static void
emit_part_row(Relation rel, uint64 part_id, const SiftPartDesc *d, void *arg)
{
	PartRow    *row = arg;
	SiftPart   *part = sift_part_open_desc(rel, d, (uint32) part_id);
	const char *kind = sift_part_section(part, SEC_SCOPE_COW_EM) != NULL ? "scope_entity_month"
		: sift_part_section(part, SEC_SCOPE_COW_MM) != NULL ? "scope_monthmap" : sift_part_section(part, SEC_SCOPE_COW_CHUNK) != NULL ? "scope_chunk" : "immutable";
	static const int cols[] = {PC_PART_ID, PC_PART_GEN, PC_LEVEL, PC_ROWS, PC_DEAD_ROWS, PC_BYTES, PC_GRANULES, PC_EXTENTS, PC_HAS_DV, PC_UNFROZEN, PC_MIN_XID, PC_MAX_XID, PC_PREAGG_BYTES};
	Datum vals[] = {Int64GetDatum((int64) part_id),
					Int64GetDatum((int64) d->part_gen),
					Int16GetDatum((int16) d->level),
					Int64GetDatum((int64) d->nrows),
					Int64GetDatum((int64) sift_dv_part_ndead(rel, d)),
					Int64GetDatum((int64) d->nbytes),
					Int32GetDatum((int32) part->hdr.ngranules),
					Int32GetDatum((int32) part->hdr.total_extents),
					BoolGetDatum(d->dv_blk != InvalidBlockNumber),
					BoolGetDatum((d->flags & SIFT_PART_FLAG_UNFROZEN) != 0),
					TransactionIdGetDatum(XidFromFullTransactionId(d->min_xid)),
					TransactionIdGetDatum(XidFromFullTransactionId(d->max_xid)),
					Int64GetDatum((int64) sift_rs_f2_preagg_bytes(part->secdir, (int32) part->hdr.nsec))};
	part_row_begin(row, kind);
	for (int i = 0; i < (int) lengthof(cols); i++)
		part_row_set(row, cols[i], vals[i]);
	part_row_emit(row);
}
SIFT_PG_LEAF(sift_cf2_pg_alloc, (void **arg_p1, void *arg_p0, uint64 arg_u0, bool arg_b0, bool arg_b1, SiftErrBuf *err)) {
	(*arg_p1) = MemoryContextAllocExtended(arg_p0 ? arg_p0 : CurrentMemoryContext, (Size) arg_u0, (arg_b0 ? MCXT_ALLOC_ZERO : 0) | (arg_b1 ? MCXT_ALLOC_HUGE : 0));
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_resize, (void **arg_p1, bool arg_b0, void *arg_p0, uint64 arg_u0, SiftErrBuf *err)) {
	(*arg_p1) = arg_b0 ? repalloc_huge(arg_p0, (Size) arg_u0) : repalloc(arg_p0, (Size) arg_u0);
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_generation, (void **arg_p2, void *arg_p0, void *arg_p1, SiftErrBuf *err)) {
	(*arg_p2) = GenerationContextCreate(arg_p0, arg_p1, SIFT_MEM_INIT_BLOCK, SIFT_MEM_GEN_BLOCK, SIFT_MEM_GEN_BLOCK);
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_cache_context, (void **arg_p2, void *arg_p0, void *arg_p1, SiftErrBuf *err)) {
	(*arg_p2) = arg_p0 ? sift_cache_create_context_in(arg_p0, arg_p1) : sift_cache_create_context(arg_p1);
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_delta_write, (void *arg_p0, uint32 arg_n0, uint32 *arg_n1, uint32 arg_n2, void *arg_p1, bool *arg_b0, uint64 *arg_u0, int64 arg_i0, uint32 arg_n3, void *arg_p2, SiftErrBuf *err)) {
	const SiftColDeltaWriter *wr = arg_p0;
	if (arg_n0 == 0)
		(*arg_n1) = wr->dir_data_head(wr->ctx, arg_n2);
	else if (arg_n0 == 1)
		wr->commit_anchor(wr->ctx, arg_p1);
	else if (arg_n0 == 2)
		(*arg_b0) = wr->append_head(wr->ctx, (*arg_n1), arg_n2, arg_p1, (FullTransactionId) {.value = (*arg_u0)});
	else if (arg_n0 == 3)
		(*arg_u0) = wr->reserve_gens(wr->ctx, (*arg_n1));
	else if (arg_n0 == 4)
		(*arg_n1) = wr->dir_promote(wr->ctx, arg_n2, (int) arg_i0);
	else if (arg_n0 == 5)
		(*arg_n1) = wr->new_page(wr->ctx, arg_p1, arg_n2, (uint16) arg_n3, (*arg_u0));
	else if (arg_n0 == 6)
		(*arg_n1) = wr->dir_add(wr->ctx, arg_n2, arg_p1, arg_p2, (int) arg_i0);
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_delta_read, (void **arg_p4, uint32 arg_n0, void *arg_p0, uint32 arg_n1, void *arg_p1, void *arg_p2, void *arg_p3, SiftErrBuf *err)) {
	(*arg_p4) = arg_n0 == 0 ? (void *) ((const SiftColDeltaPageReader *) arg_p0)->read(((const SiftColDeltaPageReader *) arg_p0)->ctx, arg_n1, arg_p1) : (void *) sift_cddir_chain_read(arg_p0, arg_p1, arg_p2, arg_p3);
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_delta_apply, (void *arg_p0, void *arg_p1, bool *arg_b0, bool *arg_b1, bool *arg_b2, void *arg_p2, uint64 arg_u0, uint32 arg_n0, bool *arg_b3, SiftErrBuf *err)) {
	const SiftColDeltaOps *o = arg_p0;
	const SiftColDeltaLast *last = arg_p1;
	if (o->is_current(o->ctx, last->xid))
		(*arg_b0) = true;
	else if (o->in_progress(o->ctx, last->xid))
		(*arg_b1) = true;
	else if (o->visible(o->ctx, last->xid, last->cid))
		(*arg_b2) = true;
	else if (sift_epq_ack_matches(arg_p2, arg_u0, arg_n0, last))
		(*arg_b3) = true;
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_visible, (bool *arg_b0, void *arg_p0, uint32 arg_n0, uint32 arg_n1, SiftErrBuf *err)) {
	(*arg_b0) = ((const SiftColDeltaOps *) arg_p0)->visible(((const SiftColDeltaOps *) arg_p0)->ctx, arg_n0, arg_n1);
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_xid_test, (bool *arg_b0, void *arg_p0, void *arg_p1, uint32 arg_n0, SiftErrBuf *err)) {
	(*arg_b0) = ((bool (*) (void *, TransactionId)) arg_p0) (arg_p1, arg_n0);
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_collector, (void **arg_p2, void *arg_p0, void *arg_p1, uint64 arg_u0, uint32 arg_n0, SiftErrBuf *err)) {
	(*arg_p2) = ((SiftColDeltaCollectorForGen) arg_p0) (arg_p1, arg_u0, arg_n0);
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_observe, (void *arg_p0, int64 arg_i0, SiftErrBuf *err)) {
	const SiftColDeltaMapObserver *obs = arg_p0;
	if (obs->pages_read != NULL)
		*obs->pages_read += (int) arg_i0;
	obs->before_release(obs->arg);
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_load_leaves, (void *arg_p0, void *arg_p1, void *arg_p2, int64 arg_i0, SiftErrBuf *err)) {
	((SiftCdLoadLeavesFn) arg_p0) (arg_p1, arg_p2, (int) arg_i0);
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_group_cell, (void *arg_p0, uint32 arg_n0, uint32 arg_n1, bool arg_b0, uint32 arg_n2, uint32 arg_n3, void *arg_p1, void *arg_p2, SiftErrBuf *err)) {
	((SiftCdGroupCellFn) arg_p0) ((uint16) arg_n0, (SiftCellKind) arg_n1, arg_b0, arg_n2, arg_n3, arg_p1, arg_p2);
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_stream_untailed, (bool *arg_b0, void *arg_p0, uint32 arg_n0, uint32 *arg_n1, SiftErrBuf *err)) {
	(*arg_b0) = sift_dv_stream_untailed(arg_p0, arg_n0, &(*arg_n1));
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_stream_length, (uint32 *arg_n1, void *arg_p0, uint32 arg_n0, SiftErrBuf *err)) {
	(*arg_n1) = sift_dv_stream_len(arg_p0, arg_n0);
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_meta_page, (void **arg_p1, int64 *arg_i1, void *arg_p0, int64 arg_i0, SiftErrBuf *err)) {
	(*arg_p1) = BufferGetPage((Buffer) ((*arg_i1) = sift_col_meta_lock(arg_p0, (int) arg_i0)));
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_meta_read, (void **arg_p1, void *arg_p2, void *arg_p0, void *arg_p3, SiftErrBuf *err)) {
	*(SiftColMetaPageData *) (*arg_p1) = arg_p2 ? sift_col_meta_read_inline(arg_p0, arg_p2, arg_p3) : sift_col_meta_read(arg_p0);
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_meta_copy, (int64 arg_i0, void *arg_p0, void *arg_p1, SiftErrBuf *err)) {
	sift_col_meta_copy_inline(BufferGetPage((Buffer) arg_i0), arg_p0, arg_p1);
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_meta_version, (uint64 *arg_u0, void *arg_p0, SiftErrBuf *err)) {
	(*arg_u0) = sift_col_meta_recheck_version(arg_p0);
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_meta_now, (bool *arg_b0, void *arg_p0, void *arg_p1, SiftErrBuf *err)) {
	(*arg_b0) = sift_col_meta_read_now(arg_p0, arg_p1);
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_wal_start, (void **arg_p1, void *arg_p0, SiftErrBuf *err)) {
	*(SiftXlog *) (*arg_p1) = sift_xlog_start(arg_p0);
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_wal_register, (void **arg_p1, void *arg_p0, int64 arg_i0, int64 arg_i1, SiftErrBuf *err)) {
	(*arg_p1) = sift_xlog_register(arg_p0, (Buffer) arg_i0, (int) arg_i1);
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_wal_finish, (void *arg_p0, SiftErrBuf *err)) {
	sift_xlog_finish(arg_p0);
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_blocks, (uint32 *arg_n0, bool arg_b0, void *arg_p0, SiftErrBuf *err)) {
	(*arg_n0) = (arg_b0 || ((Relation) arg_p0)->rd_rel->relkind == 0) ? sift_main_nblocks(arg_p0) : RelationGetNumberOfBlocks(arg_p0);
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_point, (void *arg_p0, SiftErrBuf *err)) {
	SIFT_POINT(arg_p0);
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_gate, (uint32 arg_n0, SiftErrBuf *err)) {
#ifdef SIFT_TESTING
	static const int gates[] = {SIFT_F2_GATE_TAIL_SHRINK, SIFT_F2_GATE_MANIFEST, SIFT_F2_GATE_MANIFEST_BUILT, SIFT_F2_GATE_MANIFEST_CHECK_OWNERS, SIFT_F2_GATE_TRUNCATE};
	if (arg_n0 < lengthof(gates))
		sift_test_phase_wait_id(gates[arg_n0]);
#endif
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_horizon, (uint64 *arg_u0, bool arg_b0, void *arg_p0, SiftErrBuf *err)) {
	(*arg_u0) = U64FromFullTransactionId(arg_b0 ? sift_standby_safe_horizon(arg_p0, false) : sift_horizon(arg_p0));
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_snapshot_conflict, (void *arg_p0, uint64 arg_u0, SiftErrBuf *err)) {
	(void) sift_wal_snapshot_conflict(arg_p0, InvalidBlockNumber, FullTransactionIdFromU64(arg_u0));
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_reuse_log, (void *arg_p0, void *arg_p1, uint32 arg_n0, SiftErrBuf *err)) {
	sift_fsm_struct_reuse_log(arg_p0, arg_p1, arg_n0);
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_maintenance, (void *arg_p0, bool arg_b0, SiftErrBuf *err)) {
	(void) sift_f2_maint_request(arg_p0, arg_b0 ? SIFT_MK_DERIVED_REFRESH : SIFT_MK_TAIL_SHRINK, 0, NULL);
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_fence, (uint64 *arg_u1, void *arg_p0, uint32 arg_n0, uint32 arg_n1, uint64 arg_u0, SiftErrBuf *err)) {
	(*arg_u1) = sift_f2s_bridge_fence(arg_p0, arg_n0, arg_n1, FullTransactionIdFromU64(arg_u0));
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_try_relation, (bool *arg_b0, void *arg_p0, bool arg_b1, SiftErrBuf *err)) {
	(*arg_b0) = ConditionalLockRelation(arg_p0, arg_b1 ? AccessExclusiveLock : ExclusiveLock);
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_wait_tail, (bool arg_b0, SiftErrBuf *err)) {
	SIFT_TAIL_WAIT_GATE();
	CHECK_FOR_INTERRUPTS();
	(void) WaitLatch(MyLatch, WL_LATCH_SET | WL_TIMEOUT | WL_EXIT_ON_PM_DEATH, SIFT_TAIL_SHRINK_WAIT_MS + (arg_b0 ? 0 : pg_prng_uint32(&pg_global_prng_state) % SIFT_TAIL_SHRINK_WAIT_MS), WAIT_EVENT_VACUUM_TRUNCATE);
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
	if (!sift_maint_standby_blocks_tail())
	{
		RelationPreTruncate(rel);
		MyProc->delayChkptFlags |= DELAY_CHKPT_START | DELAY_CHKPT_COMPLETE;
		START_CRIT_SECTION();
		if (RelationNeedsWAL(rel))
		{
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
SIFT_PG_LEAF(sift_cf2_pg_try_page, (bool *arg_b0, void *arg_p0, uint32 arg_n0, SiftErrBuf *err)) {
	(*arg_b0) = ConditionalLockPage(arg_p0, arg_n0, ExclusiveLock);
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_split_lock, (void *arg_p0, bool arg_b0, SiftErrBuf *err)) {
	LockPage(arg_p0, SIFT_F2_SPLIT_LOCK_BLKNO, arg_b0 ? ExclusiveLock : ShareLock);
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_part_lock, (void *arg_p0, uint64 arg_u0, bool arg_b0, SiftErrBuf *err)) {
	sift_part_lock_acquire(arg_p0, arg_u0, SIFT_PART_CHANGE, arg_b0 ? ExclusiveLock : ShareLock, false);
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_allocset, (void *arg_p0, void **arg_p1, void **arg_p2, SiftErrBuf *err)) {
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, arg_p0);
	(*arg_p1) = MemoryContextSwitchTo(cx);
	(*arg_p2) = cx;
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_fsm_callback, (void *arg_p0, void *arg_p1, void *arg_p2, SiftErrBuf *err)) {
	((void (*) (FsmCtx *, void *)) arg_p0) (arg_p1, arg_p2);
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_preferred_page, (bool *arg_b0, void *arg_p0, uint32 *arg_n0, SiftErrBuf *err)) {
	(*arg_b0) = sift_part_take_preferred_page(arg_p0, &(*arg_n0));
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_spool, (void *arg_p0, uint32 arg_n0, void *arg_p1, uint64 arg_u0, SiftErrBuf *err)) {
	void	  **sp = arg_p0;
	if (arg_n0 == 0)
		*sp = sift_spool_budget(256);
	else if (arg_n0 == 1)
		sift_spool_write(*sp, arg_p1, (Size) arg_u0);
	else if (arg_n0 == 2)
		sift_spool_rewind(*sp);
	else
		sift_spool_read(*sp, arg_p1, (Size) arg_u0);
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_file, (void *arg_p0, uint32 arg_n0, void *arg_p1, uint64 arg_u0, SiftErrBuf *err)) {
	void	  **h = arg_p0;
	if (arg_n0 == 0)
		*h = BufFileCreateTemp(false);
	else if (arg_n0 == 1)
		BufFileWrite(*h, arg_p1, (Size) arg_u0);
	else if (arg_n0 == 2 && BufFileSeek(*h, 0, 0, SEEK_SET))
		ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg("could not rewind packed ownership run: %m")));
	else if (arg_n0 == 3)
		BufFileReadExact(*h, arg_p1, (Size) arg_u0);
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_own, (void **arg_p2, void *arg_p0, void *arg_p1, SiftErrBuf *err)) {
	(*arg_p2) = sift_rs_own(CurrentMemoryContext, arg_p0, arg_p1);
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_publish, (void **arg_p1, void *arg_p0, bool arg_b0, SiftErrBuf *err)) {
	*(SiftManifestPublish *) (*arg_p1) = sift_manifest_publish_lock(arg_p0, arg_b0 ? LW_EXCLUSIVE : LW_SHARED);
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_transaction, (uint64 *arg_u0, SiftErrBuf *err)) {
	(*arg_u0) = U64FromFullTransactionId(GetTopFullTransactionId());
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_lease, (uint64 *arg_u0, void *arg_p0, uint32 arg_n0, void *arg_p1, SiftErrBuf *err)) {
	uint64		got = 0;
	(*arg_u0) = sift_lease_take(SIFT_LEASE_GEN, &((Relation) arg_p0)->rd_locator, arg_n0, arg_n0, arg_p1, arg_p0, &got);
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_manifest_write, (void *arg_p0, uint32 arg_n0, void *arg_p1, SiftErrBuf *err)) {
	sift_mf_write_image(arg_p0, arg_n0, arg_p1);
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_combine, (bool arg_b0, void *arg_p0, void *arg_p1, void *arg_p2, void *arg_p3, void *arg_p4, uint64 *arg_u0, SiftErrBuf *err)) {
	if (arg_b0)
		sift_comb_submit(arg_p0, arg_p1, arg_p2, arg_p3, arg_p4, (Size) (*arg_u0));
	else
		(*arg_u0) = sift_mc_commit(arg_p0, arg_p1, arg_p2, arg_p3, arg_p4);
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_tail_view, (void *arg_p1, void *arg_p0, uint32 arg_n0, uint64 arg_u0, bool arg_b0, void *arg_p2, void **arg_p4, void **arg_p3, SiftErrBuf *err)) {
	SiftPartTailView *v = arg_p1;
	SiftColDeltaDiskReader d = {.rel = arg_p0, .part_id = arg_n0, .snap_manifest_ver = arg_u0, .head_mask = &v->cd_mask};
	if (arg_b0)
	{
		SiftColDeltaPageReader r = sift_col_delta_disk_reader(&d);
		BlockNumber *blks = NULL;
		int			ndir = 0;
		MemoryContext old = MemoryContextSwitchTo(arg_p2);
		(*arg_p4) = (void *) sift_cddir_chain_entries_cov(&v->col_delta, &r, &v->cd_entries, &v->cd_cov, &v->ncd_cov, &v->cd_cov_complete, &blks, &ndir);
		MemoryContextSwitchTo(old);
		(*arg_p3) = blks;
		v->ncd_entries = v->col_delta.npages;
	}
	else
		v->cd_mask = sift_col_delta_head_mask(&d, v);
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_plan_cache, (void *arg_p0, void *arg_p1, bool *arg_b1, bool arg_b0, void **arg_p3, void *arg_p2, SiftErrBuf *err)) {
	SiftShmIndexMeta meta = sift_col_meta_shm(arg_p0, arg_p1);
	if (((*arg_b1) = (!arg_b0 || sift_plan_cache_matches(arg_p0, &meta))))
		(*arg_p3) = (void *) sift_plan_cache_get_meta(arg_p0, &meta, arg_p2);
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_manifest_match, (bool *arg_b0, void *arg_p2, void *arg_p0, void *arg_p1, void *arg_p3, SiftErrBuf *err)) {
	(*arg_b0) = ((SiftManifestMatch) arg_p2) (arg_p0, arg_p1, arg_p3);
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_part_match, (bool *arg_b0, void *arg_p1, void *arg_p0, void *arg_p2, SiftErrBuf *err)) {
	(*arg_b0) = ((SiftPlanPartMatch) arg_p1) (arg_p0, arg_p2);
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_visit_part, (bool *arg_b0, void *arg_p3, void *arg_p0, void *arg_p1, void *arg_p2, uint64 arg_u0, void *arg_p4, SiftErrBuf *err)) {
	(*arg_b0) = ((SiftManifestPartVisit) arg_p3) (arg_p0, arg_p1, arg_p2, arg_u0, arg_p4);
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_visit_block, (void *arg_p0, void *arg_p1, uint32 arg_n0, SiftErrBuf *err)) {
	((void (*) (void *, BlockNumber)) arg_p0) (arg_p1, arg_n0);
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_test_point, (uint32 arg_n0, SiftErrBuf *err)) {
#ifdef SIFT_TESTING
	static const char *const toks[] = {"manifest_reserve", "manifest_held", "bulk_extent", "chain_write"};
	static const char *const reasons[] = {
		"the extents of the commit find no room in the release queue",
		"the commit fails after its hold",
		"the file grew and its high-water mark did not",
		"a page of a new chain is not written"
	};
	if (arg_n0 == 4)
		sift_shm_manifest_test_postwal_fault();
	else if (arg_n0 < lengthof(toks) && sift_test_dsm_fail != NULL && strstr(sift_test_dsm_fail, toks[arg_n0]) != NULL)
		ereport(ERROR, (errcode(ERRCODE_DISK_FULL), errmsg("sift test: %s (%s)", reasons[arg_n0], toks[arg_n0]))); /* check-errors: allow */
#endif
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_emit_block, (void *arg_p0, void *arg_p1, uint32 arg_n0, uint64 arg_u0, uint32 arg_n1, uint32 arg_n2, SiftErrBuf *err)) {
	((SiftF2BlockEmit) arg_p0) (arg_p1, (SiftF2BlockKind) arg_n0, arg_u0, arg_n1, arg_n2);
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_store_context, (void *arg_p1, void *arg_p2, void *arg_p0, uint32 arg_n2, uint32 arg_n1, uint64 arg_u0, uint32 arg_n0, bool *arg_b0, uint32 *arg_n3, void **arg_p3, int64 *arg_i0, SiftErrBuf *err)) {
	MemoryContext old = MemoryContextSwitchTo(arg_p1);
	SiftPart   *part = arg_p2 != NULL ? sift_part_open_desc(arg_p0, arg_p2, arg_n2) : sift_part_open(arg_p0, arg_n1, arg_u0, arg_n2);
	int			n = 0;
	SiftExtent *tmp = part->is_packed ? NULL : (arg_n0 == SIFT_BLK_SCOPE ? sift_scope_part_blocks(arg_p0, part, NULL, false, &n) : sift_part_blocks(part, &n));
	(*arg_b0) = part->is_packed;
	(*arg_n3) = part->header_blk;
	copy_extents_out(old, arg_p1, tmp, n, &(*arg_p3), &(*arg_i0), false);
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_store_open, (void *arg_p0, void *arg_p1, void *arg_p2, uint32 arg_n0, void **arg_p3, int64 *arg_i0, SiftErrBuf *err)) {
	SiftF2Store *store = sift_f2_store_open(arg_p0);
	if (store->host->reclaim_dead_blobs != NULL && store->host->release_wide_ref != NULL)
	{
		SiftExtVec	wide = {0};
		MemoryContext old = MemoryContextSwitchTo(arg_p1);
		SiftF2PartPin *pin = sift_f2_pin_hold(sift_f2_pin_open(arg_p0, store, arg_p2, arg_n0));
		sift_part_wide_extents(arg_p0, store, pin, &wide);
		sift_f2_pin_unhold(pin);
		copy_extents_out(old, arg_p1, wide.ext, wide.n, &(*arg_p3), &(*arg_i0), false);
	}
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_delta_extents, (void *arg_p0, uint32 arg_n0, bool *arg_b0, void *arg_p1, void **arg_p2, int64 *arg_i0, SiftErrBuf *err)) {
	SiftColDeltaDiskReader disk = {.rel = arg_p0, .part_id = arg_n0};
	SiftColDeltaPageReader reader = sift_col_delta_disk_reader(&disk);
	SiftColDeltaChain chain;
	if (!((*arg_b0) = (sift_col_delta_chain_read(arg_p1, &reader, &chain) != NULL)))
	{
		int			n = 0;
		(*arg_p2) = sift_col_delta_chain_extents(&chain, &n);
		(*arg_i0) = n;
		sift_col_delta_chain_free(&chain);
	}
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_dv_extents, (int64 *arg_i0, void *arg_p0, void *arg_p1, void **arg_p2, SiftErrBuf *err)) {
	SiftExtent *ext = NULL;
	(*arg_i0) = sift_dv_extents(arg_p0, arg_p1, &ext);
	(*arg_p2) = ext;
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_store_extents, (void *arg_p0, bool arg_b0, uint64 arg_u0, uint32 arg_n0, void *arg_p2, void *arg_p3, void *arg_p1, void **arg_p4, int64 *arg_i0, SiftErrBuf *err)) {
	SiftF2Store *store = sift_f2_store_open(arg_p0);
	if (arg_b0)
		sift_l0_dir_pages(arg_p0, arg_u0, arg_n0, walk_slab_dir_cb, &(SlabDirCbCtx) {arg_p2, arg_p3});
	if (store->host->reclaim_dead_blobs != NULL && store->host->release_wide_ref != NULL)
	{
		SiftExtVec	wide = {0};
		SlabWideCbCtx wc = {arg_p0, store->host, &wide};
		MemoryContext old = MemoryContextSwitchTo(arg_p1);
		SiftRowBuf *rb = sift_rowbuf_new(&store->spec); /* check-memory: allow bounded to one micro-slab */
		BlockNumber *pages = NULL;
		int			np = 0;
		sift_l0_slab_read(arg_p0, arg_u0, arg_n0, rb, &store->spec, InvalidSnapshot, &pages, &np);
		sift_rowbuf_visit_wide(rb, 0, rb->n, walk_slab_wide_cb, &wc);
		sift_rowbuf_free(rb);
		if (pages != NULL)
			pfree(pages);
		copy_extents_out(old, arg_p1, wide.ext, wide.n, &(*arg_p4), &(*arg_i0), true);
	}
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_ledger, (void *arg_p0, void *arg_p1, void **arg_p2, int64 *arg_i0, void **arg_p3, int64 *arg_i1, uint32 *arg_n0, SiftErrBuf *err)) {
	SiftDerivedLedger ledger = {0};
	sift_derived_ledger_read(arg_p0, arg_p1, &ledger, false);
	(*arg_p2) = ledger.blocks;
	(*arg_i0) = ledger.nblocks;
	(*arg_p3) = ledger.records;
	(*arg_i1) = ledger.n;
	(*arg_n0) = sift_derived_part_id(arg_p0);
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_vacuum_delay, (SiftErrBuf *err)) {
	sift_vacuum_delay_point();
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_extend, (int64 *arg_i0, void *arg_p0, uint32 arg_n0, SiftErrBuf *err)) {
	(*arg_i0) = sift_extend_zeroed_to(arg_p0, arg_n0);
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_aligned_blocks, (void **arg_p0, int64 arg_i0, SiftErrBuf *err)) {
	(*arg_p0) = palloc_aligned(sizeof(PGIOAlignedBlock) * (Size) arg_i0, PG_IO_ALIGN_SIZE, 0);
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_log_pages, (void *arg_p0, void *arg_p1, void *arg_p2, int64 arg_i0, SiftErrBuf *err)) {
	sift_log_pages(arg_p0, arg_p1, arg_p2, (int) arg_i0);
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_disk_full, (uint32 arg_n0, SiftErrBuf *err)) {
	sift_test_check_disk_full(arg_n0);
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_smgr, (void *arg_p0, uint32 arg_n3, uint32 *arg_n2, uint32 arg_n0, uint32 arg_n1, SiftErrBuf *err)) {
	SMgrRelation smgr = RelationGetSmgr((Relation) arg_p0);
	if (arg_n3 == 0)
	{
		sift_extension_lock(arg_p0);
		(*arg_n2) = smgrnblocks(smgr, MAIN_FORKNUM);
	}
	else if (arg_n3 == 1)
		smgrzeroextend(smgr, MAIN_FORKNUM, arg_n0, arg_n1, false);
	else if (arg_n3 == 2)
		(*arg_n2) = sift_extend_zeroed_locked_to(arg_p0, smgrnblocks(smgr, MAIN_FORKNUM), arg_n0);
	else
	{
		smgr->smgr_targblock = InvalidBlockNumber;
		for (int i = 0; i <= MAX_FORKNUM; i++)
			smgr->smgr_cached_nblocks[i] = InvalidBlockNumber;
		(*arg_n2) = smgrnblocks(smgr, MAIN_FORKNUM);
	}
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_bulk_start, (void **arg_p1, uint32 arg_n0, void *arg_p0, SiftErrBuf *err)) {
	(*arg_p1) = arg_n0 == 0 ? (void *) smgr_bulk_start_rel(arg_p0, MAIN_FORKNUM) : (void *) smgr_bulk_get_buf(arg_p0);
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_bulk_write, (void *arg_p0, uint32 arg_n0, void *arg_p1, SiftErrBuf *err)) {
	smgr_bulk_write(arg_p0, arg_n0, arg_p1, true); /* STOR[STOR-WAL-01] */
	sift_progress_build_pages(1);
} SIFT_PG_END
extern SiftStatus sift_cf2_pg_bulk_finish(bool arg_b0, void *arg_p0, SiftErrBuf *err);
SiftStatus sift_cf2_pg_bulk_finish(bool arg_b0, void *arg_p0, SiftErrBuf *err)
{
	if (arg_b0)
	{
		SIFT_PG_TRY_QUIET();
		{
			smgr_bulk_finish(arg_p0);
		}
		SIFT_PG_CATCH_QUIET();
		{
			FlushErrorState();
		}
		SIFT_PG_END_TRY_QUIET();
		return SIFT_STATUS_OK;
	}
	SiftStatus st;
	SIFT_HOST_TRY(err, st) { smgr_bulk_finish(arg_p0); }
	SIFT_HOST_CATCH();
	return st;
}
SIFT_PG_LEAF(sift_cf2_pg_prepare, (void *arg_p0, SiftErrBuf *err)) {
	sift_extension_prepare(arg_p0);
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_fill_pages, (void *arg_p0, void *arg_p1, int64 arg_i0, void *arg_p2, int64 arg_i1, void *arg_p3, SiftErrBuf *err)) {
	((SiftPagesFill) arg_p0) (arg_p1, (int) arg_i0, arg_p2, (int) arg_i1, arg_p3);
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_allocate_block, (uint32 *arg_n0, void *arg_p0, void *arg_p1, void *arg_p2, SiftErrBuf *err)) {
	(*arg_n0) = ((SiftBlkAlloc) arg_p0) (arg_p1, arg_p2);
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_fill_chain, (void *arg_p0, void *arg_p1, int64 arg_i0, int64 arg_i1, uint32 arg_n0, void *arg_p2, SiftErrBuf *err)) {
	((SiftChainFill) arg_p0) (arg_p1, (int) arg_i0, (int) arg_i1, arg_n0, arg_p2);
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_chain_page, (uint32 *arg_n1, void *arg_p0, void *arg_p1, uint32 arg_n0, void *arg_p2, void *arg_p3, SiftErrBuf *err)) {
	(*arg_n1) = ((SiftChainPageFn) arg_p0) (arg_p1, arg_n0, arg_p2, arg_p3);
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_stream_begin, (uint32 arg_n1, void **arg_p2, void **arg_p3, uint32 arg_n0, void *arg_p0, void *arg_p1, SiftErrBuf *err)) {
	static const int ft[4] = {READ_STREAM_DEFAULT, READ_STREAM_FULL | READ_STREAM_SEQUENTIAL, READ_STREAM_FULL | READ_STREAM_MAINTENANCE | READ_STREAM_SEQUENTIAL, READ_STREAM_FULL};
	BufferAccessStrategy bas = sift_maint_ring != NULL ? sift_maint_ring : arg_n1 == 1 ? GetAccessStrategyWithSize(BAS_BULKREAD, SIFT_IOS_RING_KB) : arg_n1 == 2 ? GetAccessStrategy(BAS_VACUUM) : NULL;
	(*arg_p2) = bas;
	if (IO_STREAM_ON)
		(*arg_p3) = read_stream_begin_relation(ft[arg_n0 & 3] | SIFT_READ_STREAM_BATCHING, bas, arg_p0, MAIN_FORKNUM, ios_stream_cb, arg_p1, sizeof(SiftIoBufMeta));
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_stream_next, (void *arg_p0, int64 *arg_i0, void **arg_p3, void *arg_p1, uint32 arg_n0, bool arg_b0, bool arg_b1, void *arg_p2, SiftErrBuf *err)) {
	if (arg_p0 != NULL)
	{
		void	   *pb = NULL;
		Buffer		b = read_stream_next_buffer(arg_p0, &pb);
		(*arg_i0) = b;
		if (BufferIsValid(b) && pb != NULL)
			*(SiftIoBufMeta *) (*arg_p3) = *(SiftIoBufMeta *) pb;
	}
	else
		(*arg_i0) = ReadBufferExtended(arg_p1, MAIN_FORKNUM, arg_n0, arg_b0 ? RBM_ZERO_AND_LOCK : RBM_NORMAL, arg_b1 ? sift_maint_ring : arg_p2);
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_read_guard, (bool *arg_b0, void *arg_p0, SiftErrBuf *err)) {
	(*arg_b0) = sift_horizon_read_guard(arg_p0);
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_partition, (bool *arg_b0, void *arg_p0, void *arg_p1, void *arg_p2, void *arg_p3, void *arg_p4, int64 arg_i0, void *arg_p5, SiftErrBuf *err)) {
	(*arg_b0) = ((SiftF2PartitionFn) arg_p0) (arg_p1, arg_p2, arg_p3, arg_p4, (int) arg_i0, arg_p5);
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_inspect_dead, (int64 *arg_i0, void *arg_p0, void *arg_p1, bool arg_b0, uint64 *arg_u0, SiftErrBuf *err)) {
	ScopeCowDeadAcc cow = {0};
	(*arg_i0) = sift_derived_inspect_parts(arg_p0, arg_p1, arg_b0 ? scope_cow_dead_visit : NULL, &cow);
	(*arg_u0) = cow.dead_bytes;
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_inspect_parts, (uint32 arg_n0, void *arg_p0, void *arg_p1, void *arg_p2, uint64 arg_u0, SiftErrBuf *err)) {
	if (arg_n0 == 0)
		sift_derived_inspect_parts(arg_p0, arg_p1, emit_part_row, arg_p2);
	else if (arg_n0 == 1)
		emit_part_row(arg_p0, arg_u0, arg_p1, arg_p2);
	else
	{
		part_row_begin(arg_p0, "buffer");
		part_row_set(arg_p0, PC_PART_ID, Int64GetDatum((int64) arg_u0));
		part_row_set(arg_p0, PC_PART_GEN, Int64GetDatum(0));
		part_row_set(arg_p0, PC_LEVEL, Int16GetDatum(0));
		part_row_emit(arg_p0);
	}
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_crowded, (bool *arg_b0, void *arg_p0, SiftErrBuf *err)) {
	(*arg_b0) = sift_f2_l0_crowded(arg_p0);
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_slab_rows, (uint32 *arg_n1, void *arg_p0, uint64 arg_u0, uint32 arg_n0, SiftErrBuf *err)) {
	(*arg_n1) = sift_l0_slab_rows(arg_p0, arg_u0, arg_n0);
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_pending_live, (void **arg_p1, void *arg_p0, uint64 arg_u0, uint32 arg_n0, int64 *arg_i0, SiftErrBuf *err)) {
	int			n = 0;
	(*arg_p1) = sift_pend_del_read_live(arg_p0, arg_u0, arg_n0, &n);
	(*arg_i0) = n;
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_pending_index, (void **arg_p1, void *arg_p0, int64 arg_i0, SiftErrBuf *err)) {
	(*arg_p1) = sift_pdel_idx_build(arg_p0, (int) arg_i0);
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_pending_pages, (void *arg_p0, uint64 arg_u0, uint32 arg_n0, int64 *arg_i0, SiftErrBuf *err)) {
	int			n = 0, np = 0;
	BlockNumber *pages = NULL;
	pfree(sift_pend_del_read(arg_p0, arg_u0, arg_n0, &n, &pages, &np));
	pfree(pages);
	(*arg_i0) = np;
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_fold_due, (bool *arg_b0, void *arg_p0, void *arg_p1, uint64 arg_u0, SiftErrBuf *err)) {
	(*arg_b0) = sift_f2_fold_due(arg_p0, *(const SiftColDeltaAnchor *) arg_p1, arg_u0);
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_compact_cut, (bool arg_b1, void *arg_p0, bool arg_b0, uint64 arg_u0, void *arg_p1, int64 arg_i0, bool *arg_b3, bool arg_b2, uint32 *arg_n0, SiftErrBuf *err)) {
	int			cnt = 0;
	if (arg_b1)
	{
		SiftCompactCut cut = sift_col_is_index(arg_p0) ? sift_f2_rel_cut(sift_f2_rel(arg_p0)) : sift_f2_store_cut(sift_f2_store_open(arg_p0));
		SiftCompactChain ch = {.l0_crowded = arg_b0, .rel = arg_p0, .part_id = arg_u0};
		(void) sift_compact_plan_chained_cut(arg_p1, (int) arg_i0, UINT64_MAX, &cut, &ch, &cnt);
		(*arg_b3) = cnt > 0;
	}
	if (arg_b2)
	{
		(void) sift_compact_candidates(arg_p1, (int) arg_i0, &cnt);
		(*arg_n0) = cnt > 0 ? 1 : 0;
	}
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_open_desc, (void *arg_p0, void *arg_p1, uint32 arg_n0, void **arg_p2, void **arg_p3, int64 *arg_i0, uint64 *arg_u0, uint32 *arg_n1, SiftErrBuf *err)) {
	SiftPart   *part = sift_part_open_desc(arg_p0, arg_p1, arg_n0);
	(*arg_p2) = part;
	(*arg_p3) = (void *) part->secdir;
	(*arg_i0) = (int32) part->hdr.nsec;
	(*arg_u0) = part->hdr.stream_bytes;
	(*arg_n1) = part->hdr.ngranules;
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_dirty_granules, (uint32 *arg_n1, void *arg_p0, void *arg_p1, void *arg_p2, uint32 arg_n0, void *arg_p3, SiftErrBuf *err)) {
	(*arg_n1) = sift_dv_dirty_granules(arg_p0, arg_p1, arg_p2, arg_n0, arg_p3);
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_read_section, (void **arg_p2, bool arg_b0, void *arg_p0, void *arg_p1, uint64 *arg_u0, SiftErrBuf *err)) {
	(*arg_p2) = arg_b0 ? (void *) sift_part_read_section(arg_p0, arg_p1, SEC_TID_INDEX, &(*arg_u0)) : (void *) sift_part_granule_dir(arg_p0, arg_p1);
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_open_part, (uint64 *arg_u1, void *arg_p0, uint32 arg_n0, uint64 arg_u0, bool *arg_b0, uint32 arg_n1, SiftErrBuf *err)) {
	bool		cur = true;
	(*arg_u1) = sift_part_open(arg_p0, arg_n0, arg_u0, 0)->hdr.stream_bytes;
	(*arg_b0) = sift_f2_scope_current_nowait(arg_p0, (uint16) arg_n1, &cur) && !cur;
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_status, (void *arg_p0, void *arg_p1, SiftErrBuf *err)) {
	StatusRow  *r = arg_p0;
	const CF2StatusFill *f = arg_p1;
	static const int c64[] = {ST_DATA_BYTES, ST_META_BYTES, ST_SCOPE_BYTES, ST_SKIP_BYTES, ST_SLACK_BYTES, ST_GRANULES, ST_DIRTY_ROWS, ST_SHM_MANIFEST_BYTES, ST_DIRTY_GRANULES, ST_STRUCT_PENDING_BLOCKS};
	static const int c32[] = {ST_PARTITIONS, ST_L0_SLABS, ST_L0_PARTS, ST_L1_PARTS, ST_L2_PARTS, ST_HOT_PARTS, ST_COLD_PARTS, ST_MAINT_FAILURES};
	int64		v64[] = {f->data_bytes, f->meta_bytes, f->scope_bytes, f->skip_bytes, f->slack_bytes, f->granules, f->dirty_rows, 0, f->dirty_granules, f->struct_pending_blocks};
	int32		v32[] = {f->partitions, f->slabs, f->l0_parts, f->l1_parts, f->l2_parts, f->hot_parts, f->cold_parts, f->maint_failures};
	for (int i = 0; i < (int) lengthof(c64); i++)
		put_i64(r, c64[i], v64[i]);
	for (int i = 0; i < (int) lengthof(c32); i++)
		put_i32(r, c32[i], v32[i]);
	put_percent(r, ST_UTIL_PCT, f->used_bytes, f->size);
	put(r, ST_SCOPES, Int16GetDatum(f->scopes));
	put(r, ST_STALE_SCOPES, Int16GetDatum(f->stale_scopes));
	if (f->due_name != NULL)
		put_text(r, ST_MAINT_DUE, f->due_name);
	put_ts(r, ST_LAST_MAINT_AT, f->last_maint_at);
	put_bool(r, ST_SHM_MANIFEST_CACHED, false);
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_heap, (void *arg_p0, bool arg_b0, bool *arg_b1, SiftErrBuf *err)) {
	Relation	rel = arg_p0;
	Oid			heapoid = arg_b0 ? rel->rd_index->indrelid : RelationGetRelid(rel);
	if (arg_b0)
		sift_check_maintain(RelationGetRelid(rel));
	else
		sift_inspect_maintain_table_acl(rel);
	if (!sift_f2_maintenance_busy(rel) && sift_f2_maint_lock_try(rel) && !((*arg_b1) = ConditionalLockRelationOid(heapoid, ShareUpdateExclusiveLock)))
		sift_f2_maint_lock_release(rel);
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_vacuum, (bool arg_b0, void *arg_p0, bool arg_b1, uint32 *arg_n0, SiftErrBuf *err)) {
	if (arg_b0)
	{
		IndexVacuumInfo info = {.index = arg_p0};
		SiftMaintStep step = SIFT_MSTEP_DONE;
		(void) sift_f2_vacuum_run_step(&info, NULL, arg_b1 ? SIFT_F2_VACUUM_MERGE_ALL : SIFT_F2_VACUUM_MAINTAIN, &step);
		(*arg_n0) = (uint32) step;
	}
	else
		sift_tbl_f2_vacuum(
			arg_p0,
			&(VacuumParams){.options = VACOPT_VACUUM | (arg_b1 ? VACOPT_FREEZE | VACOPT_DISABLE_PAGE_SKIPPING : 0),
							.freeze_min_age = arg_b1 ? 0 : -1,
							.freeze_table_age = arg_b1 ? 0 : -1,
							.multixact_freeze_min_age = arg_b1 ? 0 : -1,
							.multixact_freeze_table_age = arg_b1 ? 0 : -1,
							.SIFT_VACPARAM_LOG_MIN_DURATION = -1,
							.index_cleanup = VACOPTVALUE_ENABLED,
							.truncate = VACOPTVALUE_ENABLED},
			GetAccessStrategy(BAS_VACUUM), true);
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_open_relation, (void **arg_p0, bool arg_b0, uint32 arg_n0, SiftErrBuf *err)) {
	(*arg_p0) = arg_b0 ? index_open(sift_rel_must_exist(arg_n0), AccessShareLock) : relation_open(sift_rel_must_exist(arg_n0), AccessShareLock);
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_read_granule, (void *arg_p0, void *arg_p1, void *arg_p2, SiftErrBuf *err)) {
	SiftGranuleDesc gd;
	char	   *rec = sift_part_read_granule(arg_p0, arg_p1, 0, &gd);
	SiftGranuleView v = sift_granule_open_part(arg_p0, arg_p1, rec, gd.data_len, &gd);
	for (int i = 0; i < (int) v.hdr->nchunks; i++)
	{
		SiftChunk	ch;
		sift_chunk_open(&v, i, &ch);
		((uint64 *) arg_p2)[sift_rs_f2_codec_class(ch.ref->enc)]++;
	}
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_load_block, (uint32 *arg_n0, void *arg_p0, void *arg_p1, void *arg_p2, SiftErrBuf *err)) {
	(*arg_n0) = ((SiftBlockLoadFn) arg_p0) (arg_p1, arg_p2, SIFT_WIDE_BLOCK_SIZE);
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_qualified_name, (void **arg_p1, void *arg_p0, SiftErrBuf *err)) {
	(*arg_p1) = quote_qualified_identifier(get_namespace_name(RelationGetNamespace((Relation) arg_p0)), RelationGetRelationName((Relation) arg_p0));
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_options, (bool *arg_b0, void *arg_p0, bool *arg_b1, bool *arg_b2, SiftErrBuf *err)) {
	(*arg_b0) = sift_col_options_key_order_auto(arg_p0);
	(*arg_b1) = sift_col_paths_redecide(arg_p0);
	(*arg_b2) = sift_f2_scoped(arg_p0);
} SIFT_PG_END
SIFT_PG_LEAF(sift_cf2_pg_scope_count, (uint32 *arg_n0, void *arg_p0, SiftErrBuf *err)) {
	(*arg_n0) = (uint32) sift_col_rel(arg_p0)->nscope;
} SIFT_PG_END
extern SiftStatus sift_cf2_pg_register_unref(void *arg_p0, void *arg_p1, SiftErrBuf *err);
SiftStatus sift_cf2_pg_register_unref(void *arg_p0, void *arg_p1, SiftErrBuf *err)
{
	return sift_host_mcxt_register_cb(arg_p0, pm_unref_cb, arg_p1, err);
}

#ifdef SIFT_TESTING
static const SiftResourceId fsm_phases[] = {
	[0] = sift_resource_id(core_fsm_reclaim, fsm_queue_summarize_visits, count),
	[1] = sift_resource_id(core_fsm_reclaim, fsm_xlog_release_own_visits, count),
	[2] = sift_resource_id(core_fsm_directory, reclaim_head_visits, count),
	[3] = sift_resource_id(core_fsm_directory, fsm_reclaim_batch_visits, count),
	[4] = sift_resource_id(core_fsm_directory, queue_head_record_visits, count),
	[5] = sift_resource_id(core_manifest_retire, fsm_stage_batch_visits, count),
	[6] = sift_resource_id(core_manifest_retire, fence_batch_visits, count),
	[7] = sift_resource_id(core_manifest_retire, fsm_attach_batches_visits, count),
	[8] = sift_resource_id(core_fsm_reclaim, orphan_runs_visits, count),
	[9] = sift_resource_id(core_fsm_reclaim, release_orphans_visits, count),
	[10] = sift_resource_id(col_tail_rehome, fsm_rehome_cut_visits, count),
	[11] = sift_resource_id(core_fsm_reclaim, note_page_visits, count),
	[12] = sift_resource_id(core_fsm_directory, read_tree_visits, count),
	[13] = sift_resource_id(core_fsm_directory, fsm_queue_load_visits, count),
	[14] = sift_resource_id(core_fsm_directory, fsm_queue_select_visits, count),
	[15] = sift_resource_id(core_fsm_reclaim, queue_summary_visits, count),
	[16] = sift_resource_id(core_fsm_reclaim, fsm_quarantine_refresh_visits, count),
	[17] = sift_resource_id(core_fsm_directory, repair_path_visits, count),
	[18] = sift_resource_id(core_fsm_directory, write_tree_visits, count),
	[19] = sift_resource_id(core_fsm_reclaim, fsm_coalesce_classes_visits, count),
	[20] = sift_resource_id(core_fsm_reclaim, fsm_coalesce_classes_visits, count),
};

static const SiftResourceId manifest_phases[] = {
	[0] = sift_resource_id(core_manifest_inspect, mf_read_image_visits, count),
	[1] = sift_resource_id(core_manifest_inspect, mf_read_page_visits, count),
	[2] = sift_resource_id(core_manifest_publish, mf_publish_visits, count),
	[3] = sift_resource_id(core_manifest_retire, discard_staged_visits, count),
	[4] = sift_resource_id(core_manifest_retire, mf_retire_init_visits, count),
	[5] = sift_resource_id(core_manifest_retire, mf_prepare_retire_visits, count),
	[6] = sift_resource_id(core_manifest_publish, edit_parts_visits, count),
	[7] = sift_resource_id(core_manifest_publish, manifest_batch_begin_visits, count),
	[8] = sift_resource_id(core_manifest_publish, batch_current_visits, count),
	[9] = sift_resource_id(core_manifest_publish, retire_list_visits, count),
	[10] = sift_resource_id(core_manifest_publish, manifest_batch_end_visits, count),
	[11] = sift_resource_id(core_manifest_inspect, manifest_check_visits, count),
	[12] = sift_resource_id(core_manifest_ownership, walk_root_visits, count),
	[13] = sift_resource_id(core_manifest_ownership, walk_node_visits, count),
	[14] = sift_resource_id(core_manifest_inspect, check_owner_slots_visits, count),
	[15] = sift_resource_id(core_manifest_stream, source_delta_visits, count),
	[16] = sift_resource_id(core_manifest_stream, source_edit_visits, count),
	[17] = sift_resource_id(core_manifest_stream, source_next_visits, count),
	[18] = sift_resource_id(core_manifest_ownership, append_edit_visits, count),
	[19] = sift_resource_id(core_manifest_publish, mf_batch_owners_visits, count),
	[20] = sift_resource_id(core_manifest_ownership, prepare_owners_visits, count),
	[21] = sift_resource_id(core_manifest_ownership, sort_edits_visits, count),
	[22] = sift_resource_id(core_manifest_ownership, apply_page_visits, count),
	[23] = sift_resource_id(core_manifest_ownership, rewrite_node_visits, count),
	[24] = sift_resource_id(col_derived_inputs, ensure_inputs_visits, count),
};

static const SiftResourceId repack_phases[] = {
	[0] = sift_resource_id(core_fsm_reclaim, repack_lists_visits, count),
	[1] = sift_resource_id(core_fsm_reclaim, plan_slab_move_visits, count),
	[2] = sift_resource_id(core_fsm_reclaim, finish_run_visits, count),
	[3] = sift_resource_id(core_fsm_reclaim, fsm_sort_begin_visits, count),
	[4] = sift_resource_id(core_fsm_reclaim, split_runs_visits, count),
	[5] = sift_resource_id(core_fsm_reclaim, fsm_queue_summarize_visits, count),
	[6] = sift_resource_id(core_fsm_reclaim, fsm_repack_lists_newlog_try_visits, count),
	[7] = sift_resource_id(core_fsm_reclaim, fsm_repack_write_try_visits, count),
};
#endif

static void
cf2_phase_visit(uint32 group, uint32 id)
{
#ifdef SIFT_TESTING
	if (group == 0)
	{
		if (id >= 1 && id <= lengthof(fsm_phases))
			sift_phase_visit(fsm_phases[id - 1]);
		if (id == 9)
			sift_phase_visit(sift_resource_id(core_fsm_reclaim, add_orphans_visits, count));
		if (id == 20 || id == 21)
			sift_phase_visit(sift_resource_id(core_fsm_reclaim, coalesce_visits, count));
		if (id == 21)
			sift_phase_visit(sift_resource_id(core_fsm_reclaim, cut_into_classes_visits, count));
	}
	else if (group == 1)
	{
		if (id >= 1 && id <= lengthof(manifest_phases))
			sift_phase_visit(manifest_phases[id - 1]);
		if (id == 22)
		{
			sift_phase_visit(sift_resource_id(core_manifest_ownership, flush_run_visits, count));
			sift_phase_visit(sift_resource_id(core_manifest_ownership, merge_pair_visits, count));
			sift_phase_visit(sift_resource_id(core_manifest_ownership, advance_visits, count));
		}
	}
	else if (group == 2)
	{
		if (id < lengthof(repack_phases))
			sift_phase_visit(repack_phases[id]);
		if (id == 3)
			sift_phase_visit(sift_resource_id(core_fsm_reclaim, merge_runs_visits, count));
	}
	else if (group == 3)
		sift_phase_visit(id == 0 ? sift_resource_id(core_cache_eviction, col_delta_part_map_unref_visits, count) : sift_resource_id(core_cache_eviction, col_delta_part_map_ref_visits, count));
#else
	(void) group;
	(void) id;
#endif
}
SIFT_PG_ACCESSOR(sift_peek_pg_phase, (uint32 arg_n0, uint32 arg_n1))
{
	cf2_phase_visit(arg_n0, arg_n1);
}
SIFT_PG_ACCESSOR(sift_peek_pg_switch_context, (void **arg_p1, void *arg_p0))
{
	(*arg_p1) = MemoryContextSwitchTo(arg_p0);
}
SIFT_PG_ACCESSOR(sift_peek_pg_page, (void **arg_p0, int64 arg_i0))
{
	(*arg_p0) = BufferGetPage((Buffer) arg_i0);
}
SIFT_PG_ACCESSOR(sift_peek_pg_relation, (void *arg_p0, void **arg_p1, void **arg_p2, uint32 *arg_n0, uint32 *arg_n1, int64 *arg_i0, uint32 *arg_n2))
{
	Relation	rel = arg_p0;
	bool		has_rel = rel != NULL && rel->rd_rel != NULL;
	(*arg_p1) = rel != NULL ? &rel->rd_locator : NULL;
	(*arg_p2) = has_rel ? (void *) RelationGetRelationName(rel) : (void *) "";
	(*arg_n0) =
		!has_rel
			? 0U
			: ((rel->rd_rel->relkind == RELKIND_INDEX ? 1U : 0U) | (RelationNeedsWAL(rel) ? 2U : 0U) |
			   ((rel->rd_rel->relkind == RELKIND_INDEX && sift_am_oid_is_derived(rel->rd_rel->relam)) ? 4U : 0U) |
			   ((rel->rd_createSubid != InvalidSubTransactionId ||
				 rel->rd_newRelfilelocatorSubid != InvalidSubTransactionId)
					? 8U
					: 0U) |
			   ((!RecoveryInProgress() && rel->rd_createSubid == InvalidSubTransactionId &&
				 rel->rd_firstRelfilelocatorSubid == InvalidSubTransactionId &&
				 (rel->rd_rel->relkind != RELKIND_INDEX || (rel->rd_index != NULL && rel->rd_index->indisready)))
					? 16U
					: 0U) |
			   ((rel->rd_createSubid != InvalidSubTransactionId ||
				 (rel->rd_index != NULL && !rel->rd_index->indisready))
					? 32U
					: 0U) |
			   (RelationUsesLocalBuffers(rel) ? 64U : 0U) |
			   ((sift_maint_file_is_new(rel) ||
				 (rel->rd_rel->relkind == RELKIND_INDEX && rel->rd_index != NULL && !sift_index_ready(rel)))
					? 128U
					: 0U) |
			   (rel->rd_rel->relispartition ? 256U : 0U) |
			   ((rel->rd_rel->relkind == RELKIND_RELATION || rel->rd_rel->relkind == RELKIND_MATVIEW) ? 512U : 0U) |
			   (rel->rd_rel->relpersistence == RELPERSISTENCE_TEMP ? 1024U : 0U));
	(*arg_n1) = rel != NULL ? RelationGetRelid(rel) : InvalidOid;
	(*arg_i0) = has_rel ? (int64) rel->rd_rel->reltuples : 0;
	(*arg_n2) = (rel != NULL && rel->rd_index != NULL) ? rel->rd_index->indrelid : (*arg_n1);
}
SIFT_PG_ACCESSOR(sift_peek_pg_environment, (uint32 *arg_n0, int64 *arg_i0, int64 *arg_i1, uint32 *arg_n1))
{
	(*arg_n0) = ((!AmAutoVacuumWorkerProcess() && MyBgworkerEntry == NULL) ? 1U : 0U) | (((MyProc->statusFlags & PROC_IN_VACUUM) != 0) ? 2U : 0U)
		| (message_level_is_interesting(NOTICE) ? 4U : 0U) | (sift_async_maintenance ? 8U : 0U) | (SIFT_COL_DELTA_ENABLED() ? 16U : 0U)
		| (sift_standby_conflicts ? 32U : 0U) | (IsParallelWorker() ? 64U : 0U) | (sift_f24_ext_write_allowed() ? 128U : 0U);
	(*arg_i0) = sift_format_version;
	(*arg_i1) = sift_log_min_duration;
	(*arg_n1) = MyDatabaseId;
}
SIFT_PG_ACCESSOR(sift_peek_pg_runtime, (uint32 arg_n0, int64 arg_i0, void *arg_p0))
{
	switch (arg_n0)
	{
		case 0:
			HOLD_INTERRUPTS();
			break;
		case 1:
			RESUME_INTERRUPTS();
			break;
		case 2:
			SIFT_NOTE_BLOCK0_X((int) arg_i0);
			break;
		case 3:
			sift_struct_epoch_stats.reader_blocked++;
			break;
		case 4:
			sift_struct_epoch_stats.replay_blocked++;
			break;
		case 5:
			sift_struct_epoch_stats.meta_locks++;
			break;
		case 6:
			sift_lru_hold(arg_p0);
			break;
		case 7:
			sift_lru_release(arg_p0);
			break;
	}
}
SIFT_PG_ACCESSOR(sift_peek_pg_usage, (uint64 *arg_u0, uint64 *arg_u1))
{
	(*arg_u0) = pgBufferUsage.shared_blks_hit + pgBufferUsage.shared_blks_read;
	(*arg_u1) = pgWalUsage.wal_bytes;
}
SIFT_PG_ACCESSOR(sift_peek_pg_append_count, (void *arg_p0, uint32 arg_n0))
{
	Relation	rel = arg_p0;
	(void) pg_atomic_fetch_add_u64(sift_part_append_counter(&rel->rd_locator, arg_n0), 1);
	(void) pg_atomic_fetch_add_u64(sift_part_cd_append_counter(&rel->rd_locator, arg_n0), 1);
}
SIFT_PG_ACCESSOR(sift_peek_pg_limit, (int64 *arg_i1, int64 arg_i0, int64 arg_i2))
{
	(*arg_i1) = arg_i0 == 0 ? sift_limit_or(fsm_release_batch, arg_i2) : sift_limit_or(owner_run, arg_i2);
}
SIFT_PG_ACCESSOR(sift_peek_pg_report, (uint32 arg_n0, void *arg_p0, void *arg_p1, void *arg_p2))
{
	int lvl = arg_n0 == 0	? DEBUG1
			  : arg_n0 == 1 ? LOG
			  : arg_n0 == 2 ? LOG_SERVER_ONLY
			  : arg_n0 == 3 ? INFO
							: NOTICE;
	ereport(lvl, (errmsg("%s", (const char *) arg_p0), arg_p1 != NULL ? errdetail("%s", (const char *) arg_p1) : 0, arg_p2 != NULL ? errhint("%s", (const char *) arg_p2) : 0));
}
SIFT_PG_ACCESSOR(sift_peek_pg_phase_log, (bool arg_b0))
{
#ifdef SIFT_TESTING
	if (sift_test_phase_gate)
		elog(DEBUG1, "sift scope directory: guarded=%d", arg_b0);
#endif
}
