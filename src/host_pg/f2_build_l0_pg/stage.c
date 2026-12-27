#include "host_pg/f2_build_l0_pg/internal.h"

static bool bl_stage_cbs_reg, bl_layout_cbs_reg;
static BlockNumber
bl_next_blk(ReadStream *s pg_attribute_unused(), void *arg, void *pb pg_attribute_unused())
{
	return ((BlHrefCur *) arg)->bpos < ((BlHrefCur *) arg)->nblks
			   ? ((BlHrefCur *) arg)->blks[((BlHrefCur *) arg)->bpos++]
			   : InvalidBlockNumber;
}
static void
bl_stage_subxact_fn(SubXactEvent ev, SubTransactionId m, SubTransactionId p, void *a pg_attribute_unused())
{
	if (ev == SUBXACT_EVENT_ABORT_SUB || ev == SUBXACT_EVENT_COMMIT_SUB)
		SIFT_RS_CALL(NULL, sift_r3_stage_subxact_cb(ev == SUBXACT_EVENT_COMMIT_SUB, m, p, &_sift_eb));
}
static void bl_layout_xact_fn(XactEvent ev, void *a pg_attribute_unused()) { if (sift_xact_is_end(ev)) sift_r3_sf_layout_on_xact_end(); }
static void
bl_layout_subxact_fn(SubXactEvent ev, SubTransactionId m, SubTransactionId p, void *a pg_attribute_unused())
{
	if (ev == SUBXACT_EVENT_ABORT_SUB || ev == SUBXACT_EVENT_COMMIT_SUB)
		sift_r3_sf_layout_on_subxact(ev == SUBXACT_EVENT_COMMIT_SUB, m, p);
}
static void
bl_stage_xact_fn(XactEvent ev, void *a pg_attribute_unused()) {
	int			k = ev == XACT_EVENT_PRE_COMMIT || ev == XACT_EVENT_PRE_PREPARE ? 1 : (ev == XACT_EVENT_ABORT || ev == XACT_EVENT_PARALLEL_ABORT ? 2 : (ev == XACT_EVENT_COMMIT || ev == XACT_EVENT_PREPARE || ev == XACT_EVENT_PARALLEL_COMMIT ? 3 : 0));
	if (k > 0)
		SIFT_RS_CALL(NULL, sift_r3_stage_xact_cb(k, &_sift_eb));
}
static void
bl_op_l0_stage(uint32 op, SiftF2BlReq *r) {
	int32		k = r->i32s[0], s = r->i32s[1];
	Relation	rel = (Relation) r->p[0];
	if (op == 4) {
		if (k == 0) {
			if (s == 0) {
				Buffer		buf = (Buffer) r->i32s[2];
				Page		pg = BufferGetPage(buf);
				START_CRIT_SECTION();
				sift_rs_l0_apply_page(pg, r->p[1], BL_C(char, r->p[2]));
				MarkBufferDirty(buf);
				if (RelationNeedsWAL(rel)) {
					XLogBeginInsert();
					XLogRegisterData(BL_M(char, r->p[1]), (uint32) r->u32s[0]);
					XLogRegisterBuffer(0, buf, r->i32s[3] ? REGBUF_WILL_INIT : REGBUF_STANDARD);
					XLogRegisterBufData(0, BL_M(char, r->p[2]), r->u32s[1]);
					PageSetLSN(pg, XLogInsert(BL_RMGR_ID, BL_XLOG_L0_APPEND));
				}
				END_CRIT_SECTION();
			}
			else if (s == 2) {
				XLogReaderState *xr = BL_M(XLogReaderState, r->p[0]);
				Buffer		buf = InvalidBuffer;
				Size		bl = 0;
				r->i32s[3] = (r->i32s[2] ? XLogReadBufferForRedoExtended(xr, 0, RBM_ZERO_AND_LOCK, false, &buf) : XLogReadBufferForRedo(xr, 0, &buf)) == BLK_NEEDS_REDO;
				r->i32s[4] = (int) buf;
				r->p[1] = BufferIsValid(buf) ? BufferGetPage(buf) : NULL;
				r->p[2] = r->i32s[3] && !r->i32s[5] ? XLogRecGetBlockData(xr, 0, &bl) : NULL;
				r->u64s[0] = bl;
			}
			else
				s == 1
					? (void) (*r = (SiftF2BlReq){.u64s = {BL_M(XLogReaderState, r->p[0])->EndRecPtr},
												 .p = {r->p[0], XLogRecGetData(BL_M(XLogReaderState, r->p[0]))},
												 .u32s = {XLogRecGetDataLen(BL_M(XLogReaderState, r->p[0]))},
												 .i32s = {k, s,
														  XLogRecHasBlockRef(BL_M(XLogReaderState, r->p[0]), 0)}})
				: s == 3 ? (PageSetLSN(BufferGetPage((Buffer) r->i32s[2]), r->u64s[0]),
							MarkBufferDirty((Buffer) r->i32s[2]))
						 : appendStringInfoString(BL_M(StringInfoData, r->p[0]), BL_C(char, r->p[1]));
		}
		else if (k == 1) {
			if (s == 6) {
				ResourceOwner sv = CurrentResourceOwner;
				PG_TRY();
				{
					CurrentResourceOwner = TopTransactionResourceOwner;
					sift_spool_write(BL_M(SiftSpool, r->p[0]), r->p[1], (Size) r->u64s[0]);
				}
				PG_FINALLY();
				{
					CurrentResourceOwner = sv;
				}
				PG_END_TRY();
			}
			else
				s == 0	 ? (void) (r->i32s[2] = rel->rd_rel->relkind != RELKIND_INDEX ||
														get_rel_relam(rel->rd_index->indrelid) != HEAP_TABLE_AM_OID
													? SIFT_STAGE_VALUES
													: (!rel->rd_index->indisvalid ? SIFT_STAGE_HEAP_VALUES
																				  : SIFT_STAGE_HEAP_REFS))
				: s == 1 ? (void) (r->p[2] = (void *) sift_manifest_route(rel, r->p[1], BL_C(uint8, r->p[2])))
				: s == 2 ? (void) (r->i32s[2] = sift_manifest_route_check(rel, r->u64s[0], BL_C(uint8, r->p[1]),
																		  BL_C(uint8, r->p[2]),
																		  BL_M(SiftPartitionEntry, r->p[3])))
				: s == 3 ? sift_cdi_restore_updates(rel, BL_M(SiftTxnStage, r->p[1]))
				: s == 4 ? (void) (r->p[1] = bms_add_member(BL_M(Bitmapset, r->p[0]), r->i32s[2]))
				: s == 5 ? (void) (r->p[1] = sift_spool_pool(BL_M(SiftSpoolPool, r->p[0])))
				: s == 7
					? sift_manifest_lock_part(rel, &r->u64s[0], (const uint8 **) &r->p[1],
											  BL_M(SiftPartitionEntry, r->p[2]))
					: sift_part_tail_widen_l0_bounds(rel, BL_C(SiftPartitionEntry, r->p[1]),
													 BL_M(SiftPartTailView, r->p[2]), BL_C(SiftL0Bounds, r->p[3]));
		}
		else if (k == 2) {
			if (s == 0) {
				SIFT_INVARIANT(!RecoveryInProgress(), "sift: a micro-slab is flushed on a primary, a standby reads it in memory (col/f2/f2_slab_view.h)");
				SIFT_F2_GATE(SIFT_F2_GATE_SLAB_FLUSH);
				sift_col_meta_maybe_upgrade_24(rel);
				r->u64s[1] = sift_maint_step_bytes();
				r->i32s[3] = sift_maint_step_active();
				r->i32s[2] = sift_part_lock_mode_held(rel, r->u64s[0], SIFT_PART_CHANGE, ExclusiveLock) || sift_maint_step_spent(sift_f2_step_budget());
			}
			else if (s == 3) {
#ifdef SIFT_TESTING
				SiftCombQueue *q = &sift_part_stripes()[sift_part_shard_stripe(&rel->rd_locator, r->u64s[0], r->u32s[0] & SIFT_L0_GC_SHARD_MASK)];
				for (int i = 0; i < 5000; i++) {
					if (pg_atomic_read_u32(&q->test_gathering) != 0 && (!r->i32s[2] || pg_atomic_read_u32(&q->wait_head) != SIFT_COMB_NONE))
						break;
					CHECK_FOR_INTERRUPTS();
					pg_usleep(1000);
				}
#endif
			}
			else if (s == 5)
				ereport(FATAL, (errcode(ERRCODE_ADMIN_SHUTDOWN), errmsg("sift: the backend exits holding the entry of partition %llu (test)", (unsigned long long) r->u64s[0])));
			else
				s == 1	 ? sift_f2_pace_pay()
				: s == 2 ? (sift_pend_del_request_ready(rel, BL_C(SiftPartitionEntry, r->p[1])->part_id,
														BL_C(SiftPartitionEntry, r->p[1])->key_lo),
							sift_f2_maint_note_flushes(rel, BL_C(SiftPartitionEntry, r->p[1]), 1))
				: s == 4 ? sift_derived_request_for_base_part(
							   rel,
							   r->i32s[2] == 2 ? (SIFT_BASE_COMPRESSED | SIFT_BASE_REBUILT)
											   : (r->i32s[2] > 0 ? SIFT_BASE_COMPRESSED : SIFT_BASE_L0_PUBLISHED),
							   0)
				: s == 6 ? sift_f2_maint_request_settle(rel, r->u64s[0], BL_C(uint8, r->p[1]))
						 : (void) (r->i32s[2] == 0	 ? (SIFT_F2_GATE(SIFT_F2_GATE_HOT_FLUSH), 0)
								   : r->i32s[2] == 1 ? (SIFT_F2_GATE(SIFT_F2_GATE_HOT_FLUSH_PREPARE), 0)
								   : r->i32s[2] == 2 ? (SIFT_F2_GATE(SIFT_F2_GATE_L0_SHARD), 0)
													 : (SIFT_F2_GATE(SIFT_F2_GATE_HOT_SEAL), 0));
		}
		else if (k == 4) {
			const SiftL0PageIO *io = BL_C(SiftL0PageIO, r->p[0]);
			const SiftL0ScanVisitor *v = BL_C(SiftL0ScanVisitor, r->p[0]);
			if (s <= 5)
				s == 0	 ? ((void (*)(void *, uint64 *, int)) r->p[0])(r->p[1], BL_M(uint64, r->p[2]), r->i32s[2])
				: s == 1 ? (void) (r->i32s[2] = (int) BL_C(SiftHrefVis, r->p[0])
													->xid_status(BL_C(SiftHrefVis, r->p[0])->ctx, r->u32s[0]))
				: s == 2 ? (void) (r->i32s[2] = BL_C(SiftHrefVis, r->p[0])
													->pend_deleted(BL_C(SiftHrefVis, r->p[0])->ctx,
																   BL_C(SiftL0HeapRef, r->p[1])))
				: s == 3
					? (void) (r->i32s[2] = BL_C(SiftHrefHeap, r->p[0])
											   ->fetch(BL_C(SiftHrefHeap, r->p[0])->ctx,
													   BL_C(SiftL0HeapRef, r->p[1]), BL_M(SiftHrefTuple, r->p[2])))
				: s == 4 ? BL_C(SiftHrefHeap, r->p[0])
							   ->hit(BL_C(SiftHrefHeap, r->p[0])->ctx, BL_C(SiftL0HeapRef, r->p[1]), r->u32s[0],
									 r->u32s[1])
						 : ((SiftL0AnchorFn) r->p[0])(r->p[1], r->u32s[0],
													  (SiftL0Totals){.pages = r->u32s[1], .rows = r->u64s[0]});
			else if (s <= 12)
				s == 6	  ? (void) (r->u32s[0] = io->alloc(io->ctx))
				: s == 7  ? (void) (r->i32s[3] = io->alloc_pooled(io->ctx, BL_M(BlockNumber, r->p[1]), r->i32s[2]))
				: s == 8  ? io->record_begin(io->ctx)
				: s == 9  ? (void) (r->p[1] = io->record_page(io->ctx, r->u32s[0], (SiftPageType) r->u32s[1],
															  r->i32s[2] != 0))
				: s == 10 ? io->record_done(io->ctx)
				: s == 11
					? io->record_abort(io->ctx)
					: (void) (r->p[1] = (void *) io->read_lock(io->ctx, r->u32s[0], (SiftPageType) r->u32s[1]));
			else if (s <= 19)
				s == 13	  ? v->page(v->ctx, r->u32s[0], BL_C(char, r->p[1]))
				: s == 14 ? v->after_page(v->ctx, r->u32s[0])
				: s == 15 ? v->slab(v->ctx, r->u32s[0])
				: s == 16 ? v->refs(v->ctx, BL_C(SiftL0HeapRef, r->p[1]), r->u32s[0])
				: s == 17 ? v->batch(v->ctx, BL_C(SiftL0BatchHeader, r->p[1]))
				: s == 18 ? v->dels(v->ctx, BL_C(SiftPendDelRec, r->p[1]), (uint16) r->u32s[0])
						  : (void) (r->i32s[2] = v->stop(v->ctx));
			else
				BL_M(SiftTxnStage, r->p[1])->host_event(rel, BL_M(SiftTxnStage, r->p[1]), (SiftStageEvent) r->i32s[2], r->u32s[0], r->u32s[1]);
		}
		return;
	}
	if (k == 0) {
		if (s == 0) {
			BlHrefCur  *c = palloc0(sizeof(*c));
			Snapshot	sn = (Snapshot) r->p[1];
			*c = (BlHrefCur){.heap = table_open(rel->rd_index->indrelid, AccessShareLock),
							 .iinfo = BuildIndexInfo(rel),
							 .estate = CreateExecutorState(),
							 .values = palloc(rel->rd_index->indnatts * sizeof(Datum)),
							 .isnull = palloc(rel->rd_index->indnatts * sizeof(bool)),
							 .held = InvalidBuffer,
							 .pruned = r->i32s[3] != 0};
			c->snap = r->i32s[2] ? SnapshotAny : (sn ? sn : (InitNonVacuumableSnapshot(c->nonvac, GlobalVisTestFor(c->heap)), &c->nonvac));
			c->slot = table_slot_create(c->heap, NULL);
			c->is_heap = c->heap->rd_rel->relam == HEAP_TABLE_AM_OID;
			if (r->p[2])
				memcpy(c->want_att, r->p[2], sizeof(c->want_att));
			if (r->p[3])
				c->is_heap
					? (c->blks = BL_M(BlockNumber, r->p[3]), c->nblks = r->u32s[0],
					   (void) (c->stream = c->nblks >= 4
											   ? read_stream_begin_relation(READ_STREAM_DEFAULT, NULL, c->heap,
																			MAIN_FORKNUM, bl_next_blk, c, 0)
											   : NULL))
					: (void) (c->fetch = sift_table_index_fetch_begin(c->heap));
			r->p[4] = c;
			r->p[5] = c->values;
			r->p[6] = c->isnull;
		}
		else if (s == 1) {
			BlHrefCur  *c = BL_M(BlHrefCur, r->p[0]);
			ExecDropSingleTupleTableSlot(c->slot);
			if (BufferIsValid(c->held))
				ReleaseBuffer(c->held);
			if (c->stream)
				read_stream_end(c->stream);
			if (c->fetch)
				table_index_fetch_end(c->fetch);
			FreeExecutorState(c->estate);
			table_close(c->heap, AccessShareLock);
			pfree(c);
		}
		else if (s == 2) {
			BlHrefCur  *c = BL_M(BlHrefCur, r->p[0]);
			ItemPointerData tid = *BL_C(ItemPointerData, r->p[1]);
			bool		ag = false, ad = false, sf;
			if (r->i32s[2]) {
				r->i32s[3] = 0;
				if (table_tuple_fetch_row_version(c->heap, &tid, SnapshotAny, c->slot)) {
					HeapTuple	t = ExecFetchSlotHeapTuple(c->slot, false, &sf);
					r->i32s[3] = !HeapTupleHeaderXminInvalid(t->t_data) && TransactionIdIsCurrentTransactionId(HeapTupleHeaderGetRawXmin(t->t_data));
					if (sf)
						heap_freetuple(t);
				}
			}
			else if (c->is_heap) {
				bool		found;
				TransactionId xmin = InvalidTransactionId;
				if (!BufferIsValid(c->held) || BufferGetBlockNumber(c->held) != ItemPointerGetBlockNumber(&tid)) {
					if (c->stream)
						while (!BufferIsValid(c->held) || BufferGetBlockNumber(c->held) != ItemPointerGetBlockNumber(&tid)) {
							if (BufferIsValid(c->held))
								ReleaseBuffer(c->held);
							c->held = read_stream_next_buffer(c->stream, NULL);
							SIFT_INVARIANT(BufferIsValid(c->held), "the read stream of the heap blocks ended before the references did");
						}
					else
						c->held = ReleaseAndReadBuffer(c->held, c->heap, ItemPointerGetBlockNumber(&tid));
				}
				LockBuffer(c->held, BUFFER_LOCK_SHARE);
				found = heap_hot_search_buffer(&tid, c->heap, c->held, c->snap, &c->htup, &ad, true);
				if (found) {
					r->i32s[4] = HeapTupleHeaderXminFrozen(c->htup.t_data);
					r->u32s[0] = TransactionIdIsCurrentTransactionId(HeapTupleHeaderGetRawXmin(c->htup.t_data)) ? HeapTupleHeaderGetCmin(c->htup.t_data) : 0;
					xmin = HeapTupleHeaderGetXmin(c->htup.t_data);
				}
				LockBuffer(c->held, BUFFER_LOCK_UNLOCK);
				if (found) {
					if (IsMVCCSnapshot(c->snap))
						PredicateLockTID(c->heap, &c->htup.t_self, c->snap, xmin);
					ExecStoreBufferHeapTuple(&c->htup, c->slot, c->held);
				}
				r->i32s[3] = found;
			}
			else if ((r->i32s[3] = table_index_fetch_tuple(c->fetch, &tid, c->snap, c->slot, &ag, &ad))) {
				HeapTuple	h = ExecFetchSlotHeapTuple(c->slot, false, &sf);
				r->i32s[4] = HeapTupleHeaderXminFrozen(h->t_data);
				r->u32s[0] = TransactionIdIsCurrentTransactionId(HeapTupleHeaderGetRawXmin(h->t_data)) ? HeapTupleHeaderGetCmin(h->t_data) : 0;
				if (sf)
					heap_freetuple(h);
			}
		}
		else if (s == 3) {
			BlHrefCur  *c = BL_M(BlHrefCur, r->p[0]);
			ExprContext *ec = GetPerTupleExprContext(c->estate);
			ec->ecxt_scantuple = c->slot;
			if (!c->pruned)
				FormIndexDatum(c->iinfo, c->slot, c->estate, c->values, c->isnull);
			else {
				IndexInfo  *ii = c->iinfo;
				ListCell   *lc;
				if (ii->ii_Expressions != NIL && ii->ii_ExpressionsState == NIL)
					ii->ii_ExpressionsState = ExecPrepareExprList(ii->ii_Expressions, c->estate);
				lc = list_head(ii->ii_ExpressionsState);
				for (int i = 0; i < ii->ii_NumIndexAttrs; i++) {
					int			kc = ii->ii_IndexAttrNumbers[i];
					if (kc == 0) {
						ExprState  *es = (ExprState *) lfirst(lc);
						lc = lnext(ii->ii_ExpressionsState, lc);
						c->values[i] = c->want_att[i] ? ExecEvalExpr(es, ec, &c->isnull[i]) : (c->isnull[i] = true, (Datum) 0);
					}
					else
						c->values[i] = c->want_att[i] ? slot_getattr(c->slot, kc, &c->isnull[i]) : (c->isnull[i] = true, (Datum) 0);
				}
			}
		}
		else
			s == 4	 ? ResetExprContext(GetPerTupleExprContext(BL_M(BlHrefCur, r->p[0])->estate))
			: s == 5 ? (void) (r->i32s[2] ? sift_f2_maint_wake : sift_f2_maint_request)(
						   rel, SIFT_MK_SLAB_FLUSH, r->u64s[0], BL_C(uint8, r->p[1]))
			: s == 6 ? sift_blk_cover(rel, BL_C(BlockNumber, r->p[1]), r->i32s[2])
			: s == 8 ? sift_fsm_release_unpublished_blocks(rel, BL_C(BlockNumber, r->p[1]), BL_M(int, r->p[2]))
			: s == 9 ? ((void) sift_fsm_track_alloc(rel),
						(void) (r->i32s[3] =
									sift_lease_page_take(&rel->rd_locator, BL_M(BlockNumber, r->p[1]), r->i32s[2])))
					 : (void) (r->i32s[3] =
								   sift_blk_covered(rel, BL_C(BlockNumber, r->p[1]), r->i32s[2]) &&
								   sift_lease_take_try(SIFT_LEASE_GEN, &rel->rd_locator, r->i32s[2], &r->u64s[0]));
	}
	else if (k == 1) {
		if (s == 0) {
			FullTransactionId h = sift_horizon(rel);
			FullTransactionIdRetreat(&h);
			(void) sift_wal_snapshot_conflict(rel, InvalidBlockNumber, h);
		}
		else if (s == 2) {
			Buffer		b = r->i32s[2] == 0 ? sift_blk_new(rel, r->u32s[0]) : sift_blk_read(rel, r->u32s[0], r->i32s[2] == 1 ? SIFT_BUF_LOCK_SHARE : SIFT_BUF_LOCK_EXCLUSIVE);
			if (r->i32s[3] != 0)
				sift_page_expect(rel, BufferGetPage(b), r->u32s[0], (SiftPageType) r->u32s[2], 0, r->u32s[1]);
			r->i32s[4] = (int) b;
			r->p[1] = BufferGetPage(b);
		}
		else if (s == 3)
			r->i32s[2] == 0	  ? (void) (*BL_M(SiftXlog, r->p[1]) = sift_xlog_start(rel))
			: r->i32s[2] == 1 ? (void) (r->p[2] = sift_xlog_register(BL_M(SiftXlog, r->p[1]), (Buffer) r->i32s[3],
																	 r->i32s[4] ? GENERIC_XLOG_FULL_IMAGE : 0))
			: r->i32s[2] == 2 ? sift_xlog_done(BL_M(SiftXlog, r->p[1]))
			: r->i32s[2] == 3 ? sift_xlog_finish(BL_M(SiftXlog, r->p[1]))
			: r->i32s[2] == 4 ? sift_xlog_release(BL_M(SiftXlog, r->p[1]))
							  : sift_xlog_abort(BL_M(SiftXlog, r->p[1]));
		else
			s == 4	  ? sift_pacer_note_rel_write(RelationGetRelid(rel), r->u64s[0])
			: s == 9  ? (void) (r->u32s[0] = sift_pend_del_wait_reason(rel, false))
			: s == 10 ? sift_pend_del_request_ready(rel, r->u64s[0], BL_C(uint8, r->p[1]))
					  : sift_pend_del_request_ready_at(rel, BL_C(SiftPartitionEntry, r->p[1]),
													   BL_C(SiftPartTailView, r->p[2]), r->i32s[3] != 0);
	}
	else if (k == 2) {
		if (s == 4 || s == 5) {
			sift_xact_touch();
			if (s == 4 && !bl_stage_cbs_reg)
				(sift_xact_callback(bl_stage_xact_fn, NULL), sift_subxact_callback(bl_stage_subxact_fn, NULL), (void) (bl_stage_cbs_reg = true));
			else if (s == 5 && !bl_layout_cbs_reg)
				(sift_xact_callback(bl_layout_xact_fn, NULL), sift_subxact_callback(bl_layout_subxact_fn, NULL), (void) (bl_layout_cbs_reg = true));
			r->p[1] = (void *) &sift_route_stats;
		}
		else
			s == 0	 ? CheckForSerializableConflictIn(rel, NULL, r->u32s[0])
			: s == 1 ? (void) (r->p[1] = relation_open(r->u32s[0], RowExclusiveLock))
			: s == 2 ? PushActiveSnapshot(GetTransactionSnapshot())
			: s == 3 ? (void) (r->p[1] = try_relation_open(r->u32s[0], RowExclusiveLock))
			: s == 6 ? (void) (r->u32s[0] = RelidByRelfilenumber(r->u32s[1], r->u32s[2]))
			: s == 7 ? relation_close(rel, RowExclusiveLock)
					 : (void) (r->u32s[0] = GetTopTransactionId());
	}
	else if (k == 3) {
		if (s == 1) {
			const SiftF2Store *st = BL_C(SiftF2Store, r->p[2]);
			const SiftF2HostOps *h = st->host;
			r->i32s[2] == 0 ? (h->spill_wide_blobs ? h->spill_wide_blobs(rel, BL_M(SiftRowBuf, r->p[1])) : (void) 0)
			: r->i32s[2] == 1 ? (h->reset_shred_keys ? h->reset_shred_keys(rel, st) : (void) 0)
			: r->i32s[2] == 2 ? (h->on_stage_written ? h->on_stage_written(rel) : (void) 0)
							  : (void) (r->i32s[3] = h->host_kind);
		}
		else if (s == 2) {
			sift_phase_visit(sift_resource_id(col_derived_demand, flushed_rows_visits, count));
			for (int i = 0; i < r->i32s[3]; i++)
				sift_derived_queue_change(rel, r->i32s[2] ? SIFT_BASE_COMPRESSED : SIFT_BASE_L0_ROWS, BL_C(uint32, r->p[1])[i], BL_C(int, r->p[2])[i], false);
		}
		else
			s == 0	 ? sift_manifest_route_reset(&BL_M(SiftTxnStage, r->p[0])->routing)
			: s == 3 ? sift_f2_maint_note_flushes(rel, BL_C(SiftPartitionEntry, r->p[1]), r->i32s[2])
			: s == 4
				? (void) (*BL_M(SiftPartSpec, r->p[2]) =
							  sift_part_spec_clone_options(BL_C(SiftPartSpec, r->p[1]), (MemoryContext) r->p[0]))
			: s == 6	 ? (void) (sift_route_stats.deletes += r->u64s[0])
			: r->i32s[2] ? LockPage(rel, SIFT_F2_SPLIT_LOCK_BLKNO, ShareLock)
						 : UnlockPage(rel, SIFT_F2_SPLIT_LOCK_BLKNO, ShareLock);
	}
}


BL_OP_WRAP(sift_pg_f2_bl_op4, bl_op_l0_stage(4, r))
BL_OP_WRAP(sift_pg_f2_bl_op5, bl_op_l0_stage(5, r))
