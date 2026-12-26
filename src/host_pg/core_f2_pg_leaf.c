/*
 * host_pg/core_f2_pg_leaf.c - Ultra-thin flat SIFT_HOST_TRY PG C-API leaf
 * dispatcher for Format 2 Core. Non-throwing PG/sift C symbols are called
 * directly from Rust; only throwing PG calls and PG macros live here.
 */
#include "core/host.h"
#include "datatype/timestamp.h"
#include "executor/instrument.h"
#include "storage/proc.h"
#include "utils/wait_event.h"
#include "access/relation.h"
#include "catalog/storage.h"
#include "catalog/storage_xlog.h"
#include "storage/bulk_write.h"
#include "col/f2/col_delta/idx.h"
#include "col/f2/derived/derived.h"
#include "col/f2/drop/parts.h"
#include "col/f2/l0/shard_dir.h"
#include "col/f2/scope/bridge.h"
#include "col/f2/scope/chunk_cow.h"
#include "col/f2/vacuum/run.h"
#include "col/granule/int.h"
#include "core/catname.h"
#include "core/extlock.h"
#include "core/f2/block_walk.h"
#include "core/f2/chain_io.h"
#include "core/f2/fsm/int.h"
#include "core/f2/fsm/struct_xlog.h"
#include "core/f2/gate.h"
#include "core/f2/inspect.h"
#include "core/f2/manifest/int.h"
#include "core/f2/manifest/walk.h"
#include "core/horizon.h"
#include "core/maint/maint.h"
#include "core/manifest_combiner.h"
#include "core/progress.h"
#include "core/shm/dsmreg.h"
#include "core/shm/lease.h"
#include "core/sql/inspect_ops.h"
#include "core/wal_conflict.h"
#include "host_pg/ffi_pg.h"
#include "table/f2/col_delta/dir.h"
#include "table/f2/col_delta/dir_cov.h"

#ifdef SIFT_TESTING
extern bool sift_test_io_read_stream;
#define IO_STREAM_ON sift_test_io_read_stream
#else
#define IO_STREAM_ON true
#endif
#define SIFT_IOS_RING_KB 2048
typedef struct SiftCoreF2PgArgs
{
	void	   *p[8];
	uint64		u[4];
	int64		i[4];
	uint32		n[6];
	bool		b[4];
} SiftCoreF2PgArgs;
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

SiftStatus	sift_core_f2_pg_op(uint32 op, SiftCoreF2PgArgs *a, SiftErrBuf *err);
void		sift_core_f2_pg_query(uint32 op, SiftCoreF2PgArgs *a);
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
	Datum		vals[] = {Int64GetDatum((int64) part_id), Int64GetDatum((int64) d->part_gen), Int16GetDatum((int16) d->level), Int64GetDatum((int64) d->nrows), Int64GetDatum((int64) sift_dv_part_ndead(rel, d)), Int64GetDatum((int64) d->nbytes), Int32GetDatum((int32) part->hdr.ngranules), Int32GetDatum((int32) part->hdr.total_extents), BoolGetDatum(d->dv_blk != InvalidBlockNumber), BoolGetDatum((d->flags & SIFT_PART_FLAG_UNFROZEN) != 0), TransactionIdGetDatum(XidFromFullTransactionId(d->min_xid)), TransactionIdGetDatum(XidFromFullTransactionId(d->max_xid)), Int64GetDatum((int64) sift_rs_f2_preagg_bytes(part->secdir, (int32) part->hdr.nsec))};
	part_row_begin(row, kind);
	for (int i = 0; i < (int) lengthof(cols); i++)
		part_row_set(row, cols[i], vals[i]);
	part_row_emit(row);
}
static void
cf2_op_lo(uint32 op, SiftCoreF2PgArgs *a)
{
	if (op == 1)
		a->p[1] = MemoryContextAllocExtended(a->p[0] ? a->p[0] : CurrentMemoryContext, (Size) a->u[0], (a->b[0] ? MCXT_ALLOC_ZERO : 0) | (a->b[1] ? MCXT_ALLOC_HUGE : 0));
	else if (op == 2)
		a->p[1] = a->b[0] ? repalloc_huge(a->p[0], (Size) a->u[0]) : repalloc(a->p[0], (Size) a->u[0]);
	else if (op == 3)
		a->p[2] = GenerationContextCreate(a->p[0], a->p[1], SIFT_MEM_INIT_BLOCK, SIFT_MEM_GEN_BLOCK, SIFT_MEM_GEN_BLOCK);
	else if (op == 4)
		a->p[2] = a->p[0] ? sift_cache_create_context_in(a->p[0], a->p[1]) : sift_cache_create_context(a->p[1]);
	else if (op == 5)
	{
		const SiftColDeltaWriter *wr = a->p[0];
		if (a->n[0] == 0)
			a->n[1] = wr->dir_data_head(wr->ctx, a->n[2]);
		else if (a->n[0] == 1)
			wr->commit_anchor(wr->ctx, a->p[1]);
		else if (a->n[0] == 2)
			a->b[0] = wr->append_head(wr->ctx, a->n[1], a->n[2], a->p[1], (FullTransactionId) {.value = a->u[0]});
		else if (a->n[0] == 3)
			a->u[0] = wr->reserve_gens(wr->ctx, a->n[1]);
		else if (a->n[0] == 4)
			a->n[1] = wr->dir_promote(wr->ctx, a->n[2], (int) a->i[0]);
		else if (a->n[0] == 5)
			a->n[1] = wr->new_page(wr->ctx, a->p[1], a->n[2], (uint16) a->n[3], a->u[0]);
		else if (a->n[0] == 6)
			a->n[1] = wr->dir_add(wr->ctx, a->n[2], a->p[1], a->p[2], (int) a->i[0]);
	}
	else if (op == 6)
		a->p[4] = a->n[0] == 0 ? (void *) ((const SiftColDeltaPageReader *) a->p[0])->read(((const SiftColDeltaPageReader *) a->p[0])->ctx, a->n[1], a->p[1]) : (void *) sift_cddir_chain_read(a->p[0], a->p[1], a->p[2], a->p[3]);
	else if (op == 7)
	{
		const SiftColDeltaOps *o = a->p[0];
		const SiftColDeltaLast *last = a->p[1];
		if (o->is_current(o->ctx, last->xid))
			a->b[0] = true;
		else if (o->in_progress(o->ctx, last->xid))
			a->b[1] = true;
		else if (o->visible(o->ctx, last->xid, last->cid))
			a->b[2] = true;
		else if (sift_epq_ack_matches(a->p[2], a->u[0], a->n[0], last))
			a->b[3] = true;
	}
	else if (op == 8)
		a->b[0] = ((const SiftColDeltaOps *) a->p[0])->visible(((const SiftColDeltaOps *) a->p[0])->ctx, a->n[0], a->n[1]);
	else if (op == 9)
		a->b[0] = ((bool (*) (void *, TransactionId)) a->p[0]) (a->p[1], a->n[0]);
	else if (op == 10)
		a->p[2] = ((SiftColDeltaCollectorForGen) a->p[0]) (a->p[1], a->u[0], a->n[0]);
	else if (op == 11)
	{
		const SiftColDeltaMapObserver *obs = a->p[0];
		if (obs->pages_read != NULL)
			*obs->pages_read += (int) a->i[0];
		obs->before_release(obs->arg);
	}
	else if (op == 12)
		((SiftCdLoadLeavesFn) a->p[0]) (a->p[1], a->p[2], (int) a->i[0]);
	else if (op == 13)
		((SiftCdGroupCellFn) a->p[0]) ((uint16) a->n[0], (SiftCellKind) a->n[1], a->b[0], a->n[2], a->n[3], a->p[1], a->p[2]);
	else if (op == 14)
		a->b[0] = sift_dv_stream_untailed(a->p[0], a->n[0], &a->n[1]);
	else if (op == 15)
		a->n[1] = sift_dv_stream_len(a->p[0], a->n[0]);
	else if (op == 16)
		a->p[1] = BufferGetPage((Buffer) (a->i[1] = sift_col_meta_lock(a->p[0], (int) a->i[0])));
	else if (op == 17)
		*(SiftColMetaPageData *) a->p[1] = a->p[2] ? sift_col_meta_read_inline(a->p[0], a->p[2], a->p[3]) : sift_col_meta_read(a->p[0]);
	else if (op == 18)
		sift_col_meta_copy_inline(BufferGetPage((Buffer) a->i[0]), a->p[0], a->p[1]);
	else if (op == 19)
		a->u[0] = sift_col_meta_recheck_version(a->p[0]);
	else if (op == 20)
		a->b[0] = sift_col_meta_read_now(a->p[0], a->p[1]);
	else if (op == 21)
		*(SiftXlog *) a->p[1] = sift_xlog_start(a->p[0]);
	else if (op == 22)
		a->p[1] = sift_xlog_register(a->p[0], (Buffer) a->i[0], (int) a->i[1]);
	else if (op == 23)
		sift_xlog_finish(a->p[0]);
	else if (op == 24)
		a->n[0] = (a->b[0] || ((Relation) a->p[0])->rd_rel->relkind == 0) ? sift_main_nblocks(a->p[0]) : RelationGetNumberOfBlocks(a->p[0]);
	else if (op == 25)
		SIFT_POINT(a->p[0]);
	else if (op == 26)
	{
#ifdef SIFT_TESTING
		static const int gates[] = {SIFT_F2_GATE_TAIL_SHRINK, SIFT_F2_GATE_MANIFEST, SIFT_F2_GATE_MANIFEST_BUILT, SIFT_F2_GATE_MANIFEST_CHECK_OWNERS, SIFT_F2_GATE_TRUNCATE};
		if (a->n[0] < lengthof(gates))
			SIFT_F2_GATE(gates[a->n[0]]);
#endif
	}
	else if (op == 27)
		a->u[0] = U64FromFullTransactionId(a->b[0] ? sift_standby_safe_horizon(a->p[0], false) : sift_horizon(a->p[0]));
	else if (op == 28)
		(void) sift_wal_snapshot_conflict(a->p[0], InvalidBlockNumber, FullTransactionIdFromU64(a->u[0]));
	else if (op == 29)
		sift_fsm_struct_reuse_log(a->p[0], a->p[1], a->n[0]);
	else if (op == 30)
		(void) sift_f2_maint_request(a->p[0], a->b[0] ? SIFT_MK_DERIVED_REFRESH : SIFT_MK_TAIL_SHRINK, 0, NULL);
	else if (op == 31)
		a->u[1] = sift_f2s_bridge_fence(a->p[0], a->n[0], a->n[1], FullTransactionIdFromU64(a->u[0]));
	else if (op == 32)
		a->b[0] = ConditionalLockRelation(a->p[0], a->b[1] ? AccessExclusiveLock : ExclusiveLock);
	else if (op == 33)
	{
		SIFT_TAIL_WAIT_GATE();
		CHECK_FOR_INTERRUPTS();
		(void) WaitLatch(MyLatch, WL_LATCH_SET | WL_TIMEOUT | WL_EXIT_ON_PM_DEATH, SIFT_TAIL_SHRINK_WAIT_MS + (a->b[0] ? 0 : pg_prng_uint32(&pg_global_prng_state) % SIFT_TAIL_SHRINK_WAIT_MS), WAIT_EVENT_VACUUM_TRUNCATE);
		ResetLatch(MyLatch);
	}
	else if (op == 34)
	{
		Relation	rel = a->p[0];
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
				xl_smgr_truncate xlrec = {.blkno = a->n[0], .rlocator = rel->rd_locator, .flags = SMGR_TRUNCATE_HEAP};
				XLogBeginInsert();
				XLogRegisterData((char *) &xlrec, sizeof(xlrec));
				XLogFlush(XLogInsert(RM_SMGR_ID, XLOG_SMGR_TRUNCATE | XLR_SPECIAL_REL_UPDATE));
			}
			sift_smgrtruncate(RelationGetSmgr(rel), &fork, 1, &old, &a->n[0]);
			END_CRIT_SECTION();
			MyProc->delayChkptFlags &= ~(DELAY_CHKPT_START | DELAY_CHKPT_COMPLETE);
			a->b[0] = true;
		}
	}
	else if (op == 35)
		a->b[0] = ConditionalLockPage(a->p[0], a->n[0], ExclusiveLock);
	else if (op == 36)
		LockPage(a->p[0], SIFT_F2_SPLIT_LOCK_BLKNO, a->b[0] ? ExclusiveLock : ShareLock);
	else if (op == 37)
		sift_part_lock_acquire(a->p[0], a->u[0], SIFT_PART_CHANGE, a->b[0] ? ExclusiveLock : ShareLock, false);
	else if (op == 38)
	{
		MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, a->p[0]);
		a->p[1] = MemoryContextSwitchTo(cx);
		a->p[2] = cx;
	}
	else if (op == 39)
		((void (*) (FsmCtx *, void *)) a->p[0]) (a->p[1], a->p[2]);
	else if (op == 40)
		a->b[0] = sift_part_take_preferred_page(a->p[0], &a->n[0]);
	else if (op == 41)
	{
		void	  **sp = a->p[0];
		if (a->n[0] == 0)
			*sp = sift_spool_budget(256);
		else if (a->n[0] == 1)
			sift_spool_write(*sp, a->p[1], (Size) a->u[0]);
		else if (a->n[0] == 2)
			sift_spool_rewind(*sp);
		else
			sift_spool_read(*sp, a->p[1], (Size) a->u[0]);
	}
	else if (op == 42)
	{
		void	  **h = a->p[0];
		if (a->n[0] == 0)
			*h = BufFileCreateTemp(false);
		else if (a->n[0] == 1)
			BufFileWrite(*h, a->p[1], (Size) a->u[0]);
		else if (a->n[0] == 2 && BufFileSeek(*h, 0, 0, SEEK_SET))
			ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg("could not rewind packed ownership run: %m")));
		else if (a->n[0] == 3)
			BufFileReadExact(*h, a->p[1], (Size) a->u[0]);
	}
	else if (op == 43)
		a->p[2] = sift_rs_own(CurrentMemoryContext, a->p[0], a->p[1]);
	else if (op == 44)
		*(SiftManifestPublish *) a->p[1] = sift_manifest_publish_lock(a->p[0], a->b[0] ? LW_EXCLUSIVE : LW_SHARED);
	else if (op == 45)
		a->u[0] = U64FromFullTransactionId(GetTopFullTransactionId());
	else if (op == 46)
	{
		uint64		got = 0;
		a->u[0] = sift_lease_take(SIFT_LEASE_GEN, &((Relation) a->p[0])->rd_locator, a->n[0], a->n[0], a->p[1], a->p[0], &got);
	}
	else if (op == 47)
		sift_mf_write_image(a->p[0], a->n[0], a->p[1]);
	else if (op == 48)
	{
		if (a->b[0])
			sift_comb_submit(a->p[0], a->p[1], a->p[2], a->p[3], a->p[4], (Size) a->u[0]);
		else
			a->u[0] = sift_mc_commit(a->p[0], a->p[1], a->p[2], a->p[3], a->p[4]);
	}
	else if (op == 49)
	{
		SiftPartTailView *v = a->p[1];
		SiftColDeltaDiskReader d = {.rel = a->p[0], .part_id = a->n[0], .snap_manifest_ver = a->u[0], .head_mask = &v->cd_mask};
		if (a->b[0])
		{
			SiftColDeltaPageReader r = sift_col_delta_disk_reader(&d);
			BlockNumber *blks = NULL;
			int			ndir = 0;
			MemoryContext old = MemoryContextSwitchTo(a->p[2]);
			a->p[4] = (void *) sift_cddir_chain_entries_cov(&v->col_delta, &r, &v->cd_entries, &v->cd_cov, &v->ncd_cov, &v->cd_cov_complete, &blks, &ndir);
			MemoryContextSwitchTo(old);
			a->p[3] = blks;
			v->ncd_entries = v->col_delta.npages;
		}
		else
			v->cd_mask = sift_col_delta_head_mask(&d, v);
	}
}
static void
cf2_op_hi(uint32 op, SiftCoreF2PgArgs *a)
{
	if (op == 50)
	{
		SiftShmIndexMeta meta = sift_col_meta_shm(a->p[0], a->p[1]);
		if ((a->b[1] = (!a->b[0] || sift_plan_cache_matches(a->p[0], &meta))))
			a->p[3] = (void *) sift_plan_cache_get_meta(a->p[0], &meta, a->p[2]);
	}
	else if (op == 52)
		a->b[0] = ((SiftManifestMatch) a->p[2]) (a->p[0], a->p[1], a->p[3]);
	else if (op == 53)
		a->b[0] = ((SiftPlanPartMatch) a->p[1]) (a->p[0], a->p[2]);
	else if (op == 54)
		a->b[0] = ((SiftManifestPartVisit) a->p[3]) (a->p[0], a->p[1], a->p[2], a->u[0], a->p[4]);
	else if (op == 55)
		((void (*) (void *, BlockNumber)) a->p[0]) (a->p[1], a->n[0]);
	else if (op == 56)
	{
#ifdef SIFT_TESTING
		static const char *const toks[] = {"manifest_reserve", "manifest_held", "bulk_extent", "chain_write"};
		if (a->n[0] < lengthof(toks) && sift_test_dsm_fail != NULL && strstr(sift_test_dsm_fail, toks[a->n[0]]) != NULL)
			ereport(ERROR, (errcode(ERRCODE_DISK_FULL), errmsg("sift test: injected fault (%s)", toks[a->n[0]]))); /* check-errors: allow */
#endif
	}
	else if (op == 57)
		((SiftF2BlockEmit) a->p[0]) (a->p[1], (SiftF2BlockKind) a->n[0], a->u[0], a->n[1], a->n[2]);
	else if (op == 58)
	{
		MemoryContext old = MemoryContextSwitchTo(a->p[1]);
		SiftPart   *part = a->p[2] != NULL ? sift_part_open_desc(a->p[0], a->p[2], a->n[2]) : sift_part_open(a->p[0], a->n[1], a->u[0], a->n[2]);
		int			n = 0;
		SiftExtent *tmp = part->is_packed ? NULL : (a->n[0] == SIFT_BLK_SCOPE ? sift_scope_part_blocks(a->p[0], part, NULL, false, &n) : sift_part_blocks(part, &n));
		a->b[0] = part->is_packed;
		a->n[3] = part->header_blk;
		copy_extents_out(old, a->p[1], tmp, n, &a->p[3], &a->i[0], false);
	}
	else if (op == 59)
	{
		SiftF2Store *store = sift_f2_store_open(a->p[0]);
		if (store->host->reclaim_dead_blobs != NULL && store->host->release_wide_ref != NULL)
		{
			SiftExtVec	wide = {0};
			MemoryContext old = MemoryContextSwitchTo(a->p[1]);
			SiftF2PartPin *pin = sift_f2_pin_hold(sift_f2_pin_open(a->p[0], store, a->p[2], a->n[0]));
			sift_part_wide_extents(a->p[0], store, pin, &wide);
			sift_f2_pin_unhold(pin);
			copy_extents_out(old, a->p[1], wide.ext, wide.n, &a->p[3], &a->i[0], false);
		}
	}
	else if (op == 60)
	{
		SiftColDeltaDiskReader disk = {.rel = a->p[0], .part_id = a->n[0]};
		SiftColDeltaPageReader reader = sift_col_delta_disk_reader(&disk);
		SiftColDeltaChain chain;
		if (!(a->b[0] = (sift_col_delta_chain_read(a->p[1], &reader, &chain) != NULL)))
		{
			int			n = 0;
			a->p[2] = sift_col_delta_chain_extents(&chain, &n);
			a->i[0] = n;
			sift_col_delta_chain_free(&chain);
		}
	}
	else if (op == 61)
	{
		SiftExtent *ext = NULL;
		a->i[0] = sift_dv_extents(a->p[0], a->p[1], &ext);
		a->p[2] = ext;
	}
	else if (op == 62)
	{
		SiftF2Store *store = sift_f2_store_open(a->p[0]);
		if (a->b[0])
			sift_l0_dir_pages(a->p[0], a->u[0], a->n[0], walk_slab_dir_cb, &(SlabDirCbCtx) {a->p[2], a->p[3]});
		if (store->host->reclaim_dead_blobs != NULL && store->host->release_wide_ref != NULL)
		{
			SiftExtVec	wide = {0};
			SlabWideCbCtx wc = {a->p[0], store->host, &wide};
			MemoryContext old = MemoryContextSwitchTo(a->p[1]);
			SiftRowBuf *rb = sift_rowbuf_new(&store->spec); /* check-memory: allow bounded to one micro-slab */
			BlockNumber *pages = NULL;
			int			np = 0;
			sift_l0_slab_read(a->p[0], a->u[0], a->n[0], rb, &store->spec, InvalidSnapshot, &pages, &np);
			sift_rowbuf_visit_wide(rb, 0, rb->n, walk_slab_wide_cb, &wc);
			sift_rowbuf_free(rb);
			if (pages != NULL)
				pfree(pages);
			copy_extents_out(old, a->p[1], wide.ext, wide.n, &a->p[4], &a->i[0], true);
		}
	}
	else if (op == 63)
	{
		SiftDerivedLedger ledger = {0};
		sift_derived_ledger_read(a->p[0], a->p[1], &ledger, false);
		a->p[2] = ledger.blocks;
		a->i[0] = ledger.nblocks;
		a->p[3] = ledger.records;
		a->i[1] = ledger.n;
		a->n[0] = sift_derived_part_id(a->p[0]);
	}
	else if (op == 64)
		sift_vacuum_delay_point();
	else if (op == 65)
		a->i[0] = sift_extend_zeroed_to(a->p[0], a->n[0]);
	else if (op == 66)
		a->p[0] = palloc_aligned(sizeof(PGIOAlignedBlock) * (Size) a->i[0], PG_IO_ALIGN_SIZE, 0);
	else if (op == 67)
		sift_log_pages(a->p[0], a->p[1], a->p[2], (int) a->i[0]);
	else if (op == 68)
		sift_test_check_disk_full(a->n[0]);
	else if (op == 69)
	{
		SMgrRelation smgr = RelationGetSmgr((Relation) a->p[0]);
		if (a->n[3] == 0)
		{
			sift_extension_lock(a->p[0]);
			a->n[2] = smgrnblocks(smgr, MAIN_FORKNUM);
		}
		else if (a->n[3] == 1)
			smgrzeroextend(smgr, MAIN_FORKNUM, a->n[0], a->n[1], false);
		else if (a->n[3] == 2)
			a->n[2] = sift_extend_zeroed_locked_to(a->p[0], smgrnblocks(smgr, MAIN_FORKNUM), a->n[0]);
		else
		{
			smgr->smgr_targblock = InvalidBlockNumber;
			for (int i = 0; i <= MAX_FORKNUM; i++)
				smgr->smgr_cached_nblocks[i] = InvalidBlockNumber;
			a->n[2] = smgrnblocks(smgr, MAIN_FORKNUM);
		}
	}
	else if (op == 70)
		a->p[1] = a->n[0] == 0 ? (void *) smgr_bulk_start_rel(a->p[0], MAIN_FORKNUM) : (void *) smgr_bulk_get_buf(a->p[0]);
	else if (op == 71)
	{
		smgr_bulk_write(a->p[0], a->n[0], a->p[1], true); /* STOR[STOR-WAL-01] */
		sift_progress_build_pages(1);
	}
	else if (op == 72)
		smgr_bulk_finish(a->p[0]);
	else if (op == 73)
		sift_extension_prepare(a->p[0]);
	else if (op == 75)
		((SiftPagesFill) a->p[0]) (a->p[1], (int) a->i[0], a->p[2], (int) a->i[1], a->p[3]);
	else if (op == 76)
		a->n[0] = ((SiftBlkAlloc) a->p[0]) (a->p[1], a->p[2]);
	else if (op == 77)
		((SiftChainFill) a->p[0]) (a->p[1], (int) a->i[0], (int) a->i[1], a->n[0], a->p[2]);
	else if (op == 78)
		a->n[1] = ((SiftChainPageFn) a->p[0]) (a->p[1], a->n[0], a->p[2], a->p[3]);
	else if (op == 79)
	{
		static const int ft[4] = {READ_STREAM_DEFAULT, READ_STREAM_FULL | READ_STREAM_SEQUENTIAL, READ_STREAM_FULL | READ_STREAM_MAINTENANCE | READ_STREAM_SEQUENTIAL, READ_STREAM_FULL};
		BufferAccessStrategy bas = sift_maint_ring != NULL ? sift_maint_ring : a->n[1] == 1 ? GetAccessStrategyWithSize(BAS_BULKREAD, SIFT_IOS_RING_KB) : a->n[1] == 2 ? GetAccessStrategy(BAS_VACUUM) : NULL;
		a->p[2] = bas;
		if (IO_STREAM_ON)
			a->p[3] = read_stream_begin_relation(ft[a->n[0] & 3] | SIFT_READ_STREAM_BATCHING, bas, a->p[0], MAIN_FORKNUM, ios_stream_cb, a->p[1], sizeof(SiftIoBufMeta));
	}
	else if (op == 80)
	{
		if (a->p[0] != NULL)
		{
			void	   *pb = NULL;
			Buffer		b = read_stream_next_buffer(a->p[0], &pb);
			a->i[0] = b;
			if (BufferIsValid(b) && pb != NULL)
				*(SiftIoBufMeta *) a->p[3] = *(SiftIoBufMeta *) pb;
		}
		else
			a->i[0] = ReadBufferExtended(a->p[1], MAIN_FORKNUM, a->n[0], a->b[0] ? RBM_ZERO_AND_LOCK : RBM_NORMAL, a->b[1] ? sift_maint_ring : a->p[2]);
	}
	else if (op == 85)
		a->b[0] = sift_horizon_read_guard(a->p[0]);
	else if (op == 86)
		a->b[0] = ((SiftF2PartitionFn) a->p[0]) (a->p[1], a->p[2], a->p[3], a->p[4], (int) a->i[0], a->p[5]);
	else if (op == 87)
	{
		ScopeCowDeadAcc cow = {0};
		a->i[0] = sift_derived_inspect_parts(a->p[0], a->p[1], a->b[0] ? scope_cow_dead_visit : NULL, &cow);
		a->u[0] = cow.dead_bytes;
	}
	else if (op == 88)
	{
		if (a->n[0] == 0)
			sift_derived_inspect_parts(a->p[0], a->p[1], emit_part_row, a->p[2]);
		else if (a->n[0] == 1)
			emit_part_row(a->p[0], a->u[0], a->p[1], a->p[2]);
		else
		{
			part_row_begin(a->p[0], "buffer");
			part_row_set(a->p[0], PC_PART_ID, Int64GetDatum((int64) a->u[0]));
			part_row_set(a->p[0], PC_PART_GEN, Int64GetDatum(0));
			part_row_set(a->p[0], PC_LEVEL, Int16GetDatum(0));
			part_row_emit(a->p[0]);
		}
	}
	else if (op == 89)
		a->b[0] = sift_f2_l0_crowded(a->p[0]);
	else if (op == 90)
		a->n[1] = sift_l0_slab_rows(a->p[0], a->u[0], a->n[0]);
	else if (op == 91)
	{
		int			n = 0;
		a->p[1] = sift_pend_del_read_live(a->p[0], a->u[0], a->n[0], &n);
		a->i[0] = n;
	}
	else if (op == 92)
		a->p[1] = sift_pdel_idx_build(a->p[0], (int) a->i[0]);
	else if (op == 93)
	{
		int			n = 0, np = 0;
		BlockNumber *pages = NULL;
		pfree(sift_pend_del_read(a->p[0], a->u[0], a->n[0], &n, &pages, &np));
		pfree(pages);
		a->i[0] = np;
	}
	else if (op == 94)
		a->b[0] = sift_f2_fold_due(a->p[0], *(const SiftColDeltaAnchor *) a->p[1], a->u[0]);
	else if (op == 95)
	{
		int			cnt = 0;
		if (a->b[1])
		{
			SiftCompactCut cut = sift_col_is_index(a->p[0]) ? sift_f2_rel_cut(sift_f2_rel(a->p[0])) : sift_f2_store_cut(sift_f2_store_open(a->p[0]));
			SiftCompactChain ch = {.l0_crowded = a->b[0], .rel = a->p[0], .part_id = a->u[0]};
			(void) sift_compact_plan_chained_cut(a->p[1], (int) a->i[0], UINT64_MAX, &cut, &ch, &cnt);
			a->b[3] = cnt > 0;
		}
		if (a->b[2])
		{
			(void) sift_compact_candidates(a->p[1], (int) a->i[0], &cnt);
			a->n[0] = cnt > 0 ? 1 : 0;
		}
	}
	else if (op == 96)
	{
		SiftPart   *part = sift_part_open_desc(a->p[0], a->p[1], a->n[0]);
		a->p[2] = part;
		a->p[3] = (void *) part->secdir;
		a->i[0] = (int32) part->hdr.nsec;
		a->u[0] = part->hdr.stream_bytes;
		a->n[1] = part->hdr.ngranules;
	}
	else if (op == 97)
		a->n[1] = sift_dv_dirty_granules(a->p[0], a->p[1], a->p[2], a->n[0], a->p[3]);
	else if (op == 98)
		a->p[2] = a->b[0] ? (void *) sift_part_read_section(a->p[0], a->p[1], SEC_TID_INDEX, &a->u[0]) : (void *) sift_part_granule_dir(a->p[0], a->p[1]);
	else if (op == 99)
	{
		bool		cur = true;
		a->u[1] = sift_part_open(a->p[0], a->n[0], a->u[0], 0)->hdr.stream_bytes;
		a->b[0] = sift_f2_scope_current_nowait(a->p[0], (uint16) a->n[1], &cur) && !cur;
	}
	else if (op == 100)
	{
		StatusRow  *r = a->p[0];
		const CF2StatusFill *f = a->p[1];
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
	}
	else if (op == 101)
	{
		Relation	rel = a->p[0];
		Oid			heapoid = a->b[0] ? rel->rd_index->indrelid : RelationGetRelid(rel);
		if (a->b[0])
			sift_check_maintain(RelationGetRelid(rel));
		else
			sift_inspect_maintain_table_acl(rel);
		if (!sift_f2_maintenance_busy(rel) && sift_f2_maint_lock_try(rel) && !(a->b[1] = ConditionalLockRelationOid(heapoid, ShareUpdateExclusiveLock)))
			sift_f2_maint_lock_release(rel);
	}
	else if (op == 102)
	{
		if (a->b[0])
		{
			IndexVacuumInfo info = {.index = a->p[0]};
			SiftMaintStep step = SIFT_MSTEP_DONE;
			(void) sift_f2_vacuum_run_step(&info, NULL, a->b[1] ? SIFT_F2_VACUUM_MERGE_ALL : SIFT_F2_VACUUM_MAINTAIN, &step);
			a->n[0] = (uint32) step;
		}
		else
			sift_tbl_f2_vacuum(a->p[0], &(VacuumParams) {.options = VACOPT_VACUUM | (a->b[1] ? VACOPT_FREEZE | VACOPT_DISABLE_PAGE_SKIPPING : 0), .freeze_min_age = a->b[1] ? 0 : -1, .freeze_table_age = a->b[1] ? 0 : -1, .multixact_freeze_min_age = a->b[1] ? 0 : -1, .multixact_freeze_table_age = a->b[1] ? 0 : -1, .SIFT_VACPARAM_LOG_MIN_DURATION = -1, .index_cleanup = VACOPTVALUE_ENABLED, .truncate = VACOPTVALUE_ENABLED}, GetAccessStrategy(BAS_VACUUM), true);
	}
	else if (op == 103)
		a->p[0] = a->b[0] ? index_open(sift_rel_must_exist(a->n[0]), AccessShareLock) : relation_open(sift_rel_must_exist(a->n[0]), AccessShareLock);
	else if (op == 105)
	{
		SiftGranuleDesc gd;
		char	   *rec = sift_part_read_granule(a->p[0], a->p[1], 0, &gd);
		SiftGranuleView v = sift_granule_open_part(a->p[0], a->p[1], rec, gd.data_len, &gd);
		for (int i = 0; i < (int) v.hdr->nchunks; i++)
		{
			SiftChunk	ch;
			sift_chunk_open(&v, i, &ch);
			((uint64 *) a->p[2])[sift_rs_f2_codec_class(ch.ref->enc)]++;
		}
	}
	else if (op == 106)
		a->n[0] = ((SiftBlockLoadFn) a->p[0]) (a->p[1], a->p[2], SIFT_WIDE_BLOCK_SIZE);
	else if (op == 107)
		a->p[1] = quote_qualified_identifier(get_namespace_name(RelationGetNamespace((Relation) a->p[0])), RelationGetRelationName((Relation) a->p[0]));
	else if (op == 108)
	{
		a->b[0] = sift_col_options_key_order_auto(a->p[0]);
		a->b[1] = sift_col_paths_redecide(a->p[0]);
		a->b[2] = sift_f2_scoped(a->p[0]);
	}
	else if (op == 109)
		a->n[0] = (uint32) sift_col_rel(a->p[0])->nscope;
}

SiftStatus
sift_core_f2_pg_op(uint32 op, SiftCoreF2PgArgs *a, SiftErrBuf *err)
{
	SiftStatus	st;
	if (op == 111)
		return sift_host_mcxt_register_cb(a->p[0], pm_unref_cb, a->p[1], err);
	if (op == 72 && a->b[0])
	{
		SIFT_PG_TRY_QUIET();
		{
			smgr_bulk_finish(a->p[0]);
		}
		SIFT_PG_CATCH_QUIET();
		{
			FlushErrorState();
		}
		SIFT_PG_END_TRY_QUIET();
		return SIFT_STATUS_OK;
	}
	SIFT_HOST_TRY(err, st)
	{
		if (op < 50)
			cf2_op_lo(op, a);
		else
			cf2_op_hi(op, a);
	}
	SIFT_HOST_CATCH();
	return st;
}
static void
cf2_phase_visit(uint32 group, uint32 id)
{
#ifdef SIFT_TESTING
	if (group == 0)
	{
		static const SiftResourceId f[] = {
			sift_resource_id(core_fsm_reclaim, fsm_queue_summarize_visits, count), sift_resource_id(core_fsm_reclaim, fsm_xlog_release_own_visits, count), sift_resource_id(core_fsm_directory, reclaim_head_visits, count), sift_resource_id(core_fsm_directory, fsm_reclaim_batch_visits, count), sift_resource_id(core_fsm_directory, queue_head_record_visits, count), sift_resource_id(core_manifest_retire, fsm_stage_batch_visits, count), sift_resource_id(core_manifest_retire, fence_batch_visits, count), sift_resource_id(core_manifest_retire, fsm_attach_batches_visits, count), sift_resource_id(core_fsm_reclaim, orphan_runs_visits, count), sift_resource_id(core_fsm_reclaim, release_orphans_visits, count), sift_resource_id(col_tail_rehome, fsm_rehome_cut_visits, count), sift_resource_id(core_fsm_reclaim, note_page_visits, count),
			sift_resource_id(core_fsm_directory, read_tree_visits, count), sift_resource_id(core_fsm_directory, fsm_queue_load_visits, count), sift_resource_id(core_fsm_directory, fsm_queue_select_visits, count), sift_resource_id(core_fsm_reclaim, queue_summary_visits, count), sift_resource_id(core_fsm_reclaim, fsm_quarantine_refresh_visits, count), sift_resource_id(core_fsm_directory, repair_path_visits, count), sift_resource_id(core_fsm_directory, write_tree_visits, count), sift_resource_id(core_fsm_reclaim, fsm_coalesce_classes_visits, count), sift_resource_id(core_fsm_reclaim, fsm_coalesce_classes_visits, count),
		};
		if (id >= 1 && id <= lengthof(f))
			sift_phase_visit(f[id - 1]);
		if (id == 9)
			sift_phase_visit(sift_resource_id(core_fsm_reclaim, add_orphans_visits, count));
		if (id == 20 || id == 21)
			sift_phase_visit(sift_resource_id(core_fsm_reclaim, coalesce_visits, count));
		if (id == 21)
			sift_phase_visit(sift_resource_id(core_fsm_reclaim, cut_into_classes_visits, count));
	}
	else if (group == 1)
	{
		static const SiftResourceId m[] = {
			sift_resource_id(core_manifest_inspect, mf_read_image_visits, count), sift_resource_id(core_manifest_inspect, mf_read_page_visits, count), sift_resource_id(core_manifest_publish, mf_publish_visits, count), sift_resource_id(core_manifest_retire, discard_staged_visits, count), sift_resource_id(core_manifest_retire, mf_retire_init_visits, count), sift_resource_id(core_manifest_retire, mf_prepare_retire_visits, count), sift_resource_id(core_manifest_publish, edit_parts_visits, count), sift_resource_id(core_manifest_publish, manifest_batch_begin_visits, count), sift_resource_id(core_manifest_publish, batch_current_visits, count), sift_resource_id(core_manifest_publish, retire_list_visits, count), sift_resource_id(core_manifest_publish, manifest_batch_end_visits, count), sift_resource_id(core_manifest_inspect, manifest_check_visits, count), sift_resource_id(core_manifest_ownership, walk_root_visits, count),
			sift_resource_id(core_manifest_ownership, walk_node_visits, count), sift_resource_id(core_manifest_inspect, check_owner_slots_visits, count), sift_resource_id(core_manifest_stream, source_delta_visits, count), sift_resource_id(core_manifest_stream, source_edit_visits, count), sift_resource_id(core_manifest_stream, source_next_visits, count), sift_resource_id(core_manifest_ownership, append_edit_visits, count), sift_resource_id(core_manifest_publish, mf_batch_owners_visits, count), sift_resource_id(core_manifest_ownership, prepare_owners_visits, count), sift_resource_id(core_manifest_ownership, sort_edits_visits, count), sift_resource_id(core_manifest_ownership, apply_page_visits, count), sift_resource_id(core_manifest_ownership, rewrite_node_visits, count), sift_resource_id(col_derived_inputs, ensure_inputs_visits, count),
		};
		if (id >= 1 && id <= lengthof(m))
			sift_phase_visit(m[id - 1]);
		if (id == 22)
		{
			sift_phase_visit(sift_resource_id(core_manifest_ownership, flush_run_visits, count));
			sift_phase_visit(sift_resource_id(core_manifest_ownership, merge_pair_visits, count));
			sift_phase_visit(sift_resource_id(core_manifest_ownership, advance_visits, count));
		}
	}
	else if (group == 2)
	{
		static const SiftResourceId r[] = {sift_resource_id(core_fsm_reclaim, repack_lists_visits, count), sift_resource_id(core_fsm_reclaim, plan_slab_move_visits, count), sift_resource_id(core_fsm_reclaim, finish_run_visits, count), sift_resource_id(core_fsm_reclaim, fsm_sort_begin_visits, count), sift_resource_id(core_fsm_reclaim, split_runs_visits, count), sift_resource_id(core_fsm_reclaim, fsm_queue_summarize_visits, count), sift_resource_id(core_fsm_reclaim, fsm_repack_lists_newlog_try_visits, count), sift_resource_id(core_fsm_reclaim, fsm_repack_write_try_visits, count)};
		if (id < lengthof(r))
			sift_phase_visit(r[id]);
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
void
sift_core_f2_pg_query(uint32 op, SiftCoreF2PgArgs *a)
{
	if (op == 0)
		cf2_phase_visit(a->n[0], a->n[1]);
	else if (op == 1)
		a->p[1] = MemoryContextSwitchTo(a->p[0]);
	else if (op == 2)
		a->p[0] = BufferGetPage((Buffer) a->i[0]);
	else if (op == 3)
	{
		Relation	rel = a->p[0];
		bool		has_rel = rel != NULL && rel->rd_rel != NULL;
		a->p[1] = rel != NULL ? &rel->rd_locator : NULL;
		a->p[2] = has_rel ? (void *) RelationGetRelationName(rel) : (void *) "";
		a->n[0] = !has_rel ? 0U
			: ((rel->rd_rel->relkind == RELKIND_INDEX ? 1U : 0U) | (RelationNeedsWAL(rel) ? 2U : 0U)
			   | ((rel->rd_rel->relkind == RELKIND_INDEX && sift_am_oid_is_derived(rel->rd_rel->relam)) ? 4U : 0U)
			   | ((rel->rd_createSubid != InvalidSubTransactionId || rel->rd_newRelfilelocatorSubid != InvalidSubTransactionId) ? 8U : 0U)
			   | ((!RecoveryInProgress() && rel->rd_createSubid == InvalidSubTransactionId && rel->rd_firstRelfilelocatorSubid == InvalidSubTransactionId && (rel->rd_rel->relkind != RELKIND_INDEX || (rel->rd_index != NULL && rel->rd_index->indisready))) ? 16U : 0U)
			   | ((rel->rd_createSubid != InvalidSubTransactionId || (rel->rd_index != NULL && !rel->rd_index->indisready)) ? 32U : 0U)
			   | (RelationUsesLocalBuffers(rel) ? 64U : 0U) | ((sift_maint_file_is_new(rel) || (rel->rd_rel->relkind == RELKIND_INDEX && rel->rd_index != NULL && !sift_index_ready(rel))) ? 128U : 0U)
			   | (rel->rd_rel->relispartition ? 256U : 0U) | ((rel->rd_rel->relkind == RELKIND_RELATION || rel->rd_rel->relkind == RELKIND_MATVIEW) ? 512U : 0U)
			   | (rel->rd_rel->relpersistence == RELPERSISTENCE_TEMP ? 1024U : 0U));
		a->n[1] = rel != NULL ? RelationGetRelid(rel) : InvalidOid;
		a->i[0] = has_rel ? (int64) rel->rd_rel->reltuples : 0;
		a->n[2] = (rel != NULL && rel->rd_index != NULL) ? rel->rd_index->indrelid : a->n[1];
	}
	else if (op == 4)
	{
		a->n[0] = ((!AmAutoVacuumWorkerProcess() && MyBgworkerEntry == NULL) ? 1U : 0U) | (((MyProc->statusFlags & PROC_IN_VACUUM) != 0) ? 2U : 0U)
			| (message_level_is_interesting(NOTICE) ? 4U : 0U) | (sift_async_maintenance ? 8U : 0U) | (SIFT_COL_DELTA_ENABLED() ? 16U : 0U)
			| (sift_standby_conflicts ? 32U : 0U) | (IsParallelWorker() ? 64U : 0U) | (sift_f24_ext_write_allowed() ? 128U : 0U);
		a->i[0] = sift_format_version;
		a->i[1] = sift_log_min_duration;
		a->n[1] = MyDatabaseId;
	}
	else if (op == 5)
	{
		if (a->n[0] == 0)
			HOLD_INTERRUPTS();
		else if (a->n[0] == 1)
			RESUME_INTERRUPTS();
		else if (a->n[0] == 2)
			SIFT_NOTE_BLOCK0_X((int) a->i[0]);
		else if (a->n[0] == 3)
			sift_struct_epoch_stats.reader_blocked++;
		else if (a->n[0] == 4)
			sift_struct_epoch_stats.replay_blocked++;
		else if (a->n[0] == 5)
			sift_struct_epoch_stats.meta_locks++;
		else if (a->n[0] == 6)
			sift_lru_hold(a->p[0]);
		else if (a->n[0] == 7)
			sift_lru_release(a->p[0]);
	}
	else if (op == 7)
	{
		a->u[0] = pgBufferUsage.shared_blks_hit + pgBufferUsage.shared_blks_read;
		a->u[1] = pgWalUsage.wal_bytes;
	}
	else if (op == 8)
	{
		Relation	rel = a->p[0];
		(void) pg_atomic_fetch_add_u64(sift_part_append_counter(&rel->rd_locator, a->n[0]), 1);
		(void) pg_atomic_fetch_add_u64(sift_part_cd_append_counter(&rel->rd_locator, a->n[0]), 1);
	}
	else if (op == 9)
		a->i[1] = a->i[0] == 0 ? sift_limit_or(fsm_release_batch, a->i[2]) : sift_limit_or(owner_run, a->i[2]);
	else if (op == 11)
	{
		int			lvl = a->n[0] == 0 ? DEBUG1 : a->n[0] == 1 ? LOG : a->n[0] == 2 ? LOG_SERVER_ONLY : a->n[0] == 3 ? INFO : NOTICE;
		ereport(lvl, (errmsg("%s", (const char *) a->p[0]), a->p[1] != NULL ? errdetail("%s", (const char *) a->p[1]) : 0, a->p[2] != NULL ? errhint("%s", (const char *) a->p[2]) : 0));
	}
	else if (op == 12)
	{
#ifdef SIFT_TESTING
		if (a->n[0] == 0)
			sift_shm_manifest_test_postwal_fault();
		else if (sift_test_phase_gate)
			elog(DEBUG1, "sift scope directory: guarded=%d", a->b[0]);
#endif
	}
}
