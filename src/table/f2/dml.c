/*
 * table/f2/dml.c - INSERT, COPY, ON CONFLICT, DELETE and UPDATE of a sift_table.
 *
 * Nothing refuses a statement: a row is cells and a key, staged in memory by the transaction (col/f2/l0/stage.h) and written as parts when the stage is full, when the transaction
 * is about to commit or when the backend reads the table. A statement that aborts leaves nothing on disk. The address of a row is made here, from a block of virtual blocks reserved
 * in the metapage; an UPDATE is the delete of the old version and the insert of a new one at a new address, except the one that changes a few columns of a wide row of a published part:
 * that is a column delta (table/f2/col_delta/col_delta.h) and the row keeps its address.
 */
#include "postgres.h"

#include "access/htup_details.h"
#include "access/xact.h"
#include "executor/executor.h"
#include "miscadmin.h"
#include "nodes/bitmapset.h"
#include "pgstat.h"
#include "utils/datum.h"
#include "utils/memutils.h"
#include "utils/rel.h"
#include "utils/reltrigger.h"
#include "utils/snapmgr.h"

#include "col/f2/l0/slab.h"
#include "core/dispatch.h"
#include "core/f2/gate.h"
#include "core/f2/vm_xlog.h"
#include "core/shm/budget.h"
#include "core/shm/manifest.h"
#include "table/f2/col_delta/col_delta.h"
#include "table/f2/gcache.h"
#include "table/f2/row/state.h"
#include "table/f2/slot.h"
#include "table/f2/tbl.h"
#include "table/f2/vm/vm.h"
#include "core/shm/lease.h"

/* ---- addresses ---- */

StaticAssertDecl(SIFT_BATCH_VBLOCK_ROWS == SIFT_TBL_ROWS_PER_VBLOCK, "the batch policy counts the rows of a virtual block as the table does");

typedef struct TidTouched
{
	Oid			relid;
	SubTransactionId subid;
} TidTouched;

static TidTouched *tid_touched;
static int tid_ntouched;
static int tid_captouched;
static uint64 tid_xact_epoch = 1;
static uint64 tid_last_epoch;
static Oid tid_last_rel;
static SubTransactionId tid_last_sub = InvalidSubTransactionId;
static bool tid_cb_registered;

static void
tid_reset(void)
{
	tid_touched = NULL;
	tid_ntouched = 0;
	tid_captouched = 0;
	tid_xact_epoch++;
	tid_last_sub = InvalidSubTransactionId;
}

static void
tid_xact_end(XactEvent event, void *arg pg_attribute_unused())
{
	if (event == XACT_EVENT_ABORT || event == XACT_EVENT_PARALLEL_ABORT)
		for (int i = 0; i < tid_ntouched; i++)
			sift_tbl_vm_orphan_note_ensured(tid_touched[i].relid);
	if (event != XACT_EVENT_PRE_COMMIT && event != XACT_EVENT_PARALLEL_PRE_COMMIT)
		tid_reset();
}

/* The shared counts are detached before an exiting backend aborts its transaction */
static void
tid_exit(int code pg_attribute_unused(), Datum arg pg_attribute_unused())
{
	for (int i = 0; i < tid_ntouched; i++)
		sift_tbl_vm_orphan_note_ensured(tid_touched[i].relid);
	tid_reset();
}

static void
tid_subxact_end(SubXactEvent event, SubTransactionId mySubid, SubTransactionId parentSubid, void *arg pg_attribute_unused())
{
	if (event != SUBXACT_EVENT_ABORT_SUB && event != SUBXACT_EVENT_COMMIT_SUB)
		return;
	for (int i = 0; i < tid_ntouched; i++)
		if (tid_touched[i].subid >= mySubid)
		{
			if (event == SUBXACT_EVENT_ABORT_SUB)
				sift_tbl_vm_orphan_note_ensured(tid_touched[i].relid);
			tid_touched[i].subid = parentSubid;
		}
	tid_last_sub = InvalidSubTransactionId;
}

bool
sift_tbl_tid_written(Oid relid)
{
	for (int i = 0; i < tid_ntouched; i++)
		if (tid_touched[i].relid == relid)
			return true;
	return false;
}

static void
tid_touch(Relation rel)
{
	SubTransactionId sub = GetCurrentSubTransactionId();
	Oid			relid = RelationGetRelid(rel);

	if (rel->rd_rel->relpersistence == RELPERSISTENCE_TEMP || !sift_vm_rmgr_active())
		return;
	if (tid_last_epoch == tid_xact_epoch && tid_last_sub == sub && tid_last_rel == relid)
		return;
	if (!tid_cb_registered)
	{
		sift_xact_callback(tid_xact_end, NULL);
		sift_subxact_callback(tid_subxact_end, NULL);
		sift_shm_register_before_exit(tid_exit, (Datum) 0);
		tid_cb_registered = true;
	}
	tid_last_epoch = tid_xact_epoch;
	tid_last_rel = relid;
	tid_last_sub = sub;
	for (int i = 0; i < tid_ntouched; i++)
		if (tid_touched[i].relid == relid)
		{
			if (sub > tid_touched[i].subid)
				tid_touched[i].subid = sub;
			return;
		}
	if (tid_ntouched == tid_captouched)
	{
		tid_captouched = Max(tid_captouched * 2, 16);
		tid_touched = tid_touched != NULL ? repalloc(tid_touched, sizeof(TidTouched) * tid_captouched) :
			MemoryContextAlloc(TopTransactionContext, sizeof(TidTouched) * tid_captouched);
	}
	sift_tbl_vm_orphan_ensure(relid);
	tid_touched[tid_ntouched++] = (TidTouched) {.relid = relid,.subid = sub};
}

static uint64
vblock_chunk(void *arg, uint64 want, uint64 *got)
{
	Relation	rel = arg;
	Buffer		buf = sift_col_meta_lock(rel, BUFFER_LOCK_EXCLUSIVE);
	uint64		left = (uint64) MaxBlockNumber - Min(SIFT_COL_META(BufferGetPage(buf))->next_vblock, MaxBlockNumber);
	SiftXlog	x;
	Page		p0;
	SiftColMetaPageData *m;
	uint64		first;

	SIFT_NOTE_BLOCK0_X(SIFT_B0_VBLOCK);
	if (left == 0)
	{
		UnlockReleaseBuffer(buf);
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("sift_table \"%s\" has used all its virtual blocks", RelationGetRelationName(rel)),
						errdetail("A virtual block is never used twice and a table has at most %u of them.", MaxBlockNumber),
						errhint("Copy the rows into a new table.")));
	}
	x = sift_xlog_start(rel);
	p0 = sift_xlog_register(&x, buf, 0);
	m = SIFT_COL_META(p0);
	first = m->next_vblock;
	*got = Min(want, left);
	m->next_vblock += *got;
	sift_meta_seal(p0, m->common.struct_size);
	sift_xlog_done(&x);
	return first;
}

static void
tid_refill(Relation rel, SiftTblTidPool *p, uint64 vblocks, uint64 min)
{
	uint64		got = 0;
	uint64		resv_token = 0;
	BlockNumber recycled = sift_tbl_vm_recycle_pop(rel, vblocks, min, &got, &resv_token);

	if (recycled != InvalidBlockNumber && got >= min)
	{
		PG_TRY();
		{
			if (sift_tbl_vm_active(rel))
			{
				SiftVmClearRange r = {.lo = recycled,.hi = recycled + (BlockNumber) got - 1};

				sift_tbl_vm_clear_ranges(rel, &r, 1);
			}
			p->next_vblock = recycled;
			p->end_vblock = (uint64) recycled + got;
			p->next_off = FirstOffsetNumber;
			/* Publish active TID lease BEFORE clearing checkout reservation so VACUUM never re-pushes this run */
			sift_tbl_vm_lease_set(rel, p->next_vblock);
		}
		PG_FINALLY();
		{
			sift_tbl_vm_recycle_confirm(&rel->rd_locator, resv_token);
		}
		PG_END_TRY();
		return;
	}
	if (resv_token != 0)
		sift_tbl_vm_recycle_confirm(&rel->rd_locator, resv_token);
	p->next_vblock = sift_lease_take(SIFT_LEASE_VBLOCK, &rel->rd_locator, vblocks, min, vblock_chunk, rel, &got);
	p->end_vblock = p->next_vblock + got;
	p->next_off = FirstOffsetNumber;
	sift_tbl_vm_lease_set(rel, p->next_vblock);
}

void
sift_tbl_f2_tid_next(Relation rel, SiftF2Store *store, ItemPointer tid)
{
	SiftTblTidPool *p = &sift_tbl_extra(store)->pool;

	tid_touch(rel);
	if (sift_tbl_vm_idle_leases > 0)
		sift_tbl_vm_lease_wake(rel, store);
	if (p->next_vblock >= p->end_vblock)
	{
		sift_tbl_vm_lease_open(rel);
		if (p->ensure_nrows > 0 && p->ensure_epoch == tid_xact_epoch)
		{
			uint64		needed = sift_batch_vblocks(p->ensure_nrows, 1);

			p->ensure_nrows = 0;
			tid_refill(rel, p, Max(needed, Min(SIFT_TBL_VBLOCK_BULK_RESERVE, needed * 2)), needed);
		}
		else
		{
			p->ensure_nrows = 0;
			/* STOR[STOR-TBL-11]: adaptive vblock TID reserve (1->4->16->64->256->1024 vblocks; tightens SEC_TID_INDEX delta width) */
			p->refill_vblocks = Min(Max(p->refill_vblocks * 4, SIFT_TBL_VBLOCK_FIRST_RESERVE), SIFT_TBL_VBLOCK_RESERVE);
			tid_refill(rel, p, p->refill_vblocks, 1);
		}
	}
	if (p->ensure_nrows > 0)
		p->ensure_nrows--;
	ItemPointerSet(tid, (BlockNumber) p->next_vblock, p->next_off);
	if (++p->next_off > SIFT_TBL_ROWS_PER_VBLOCK)
	{
		p->next_vblock++;
		p->next_off = FirstOffsetNumber;
	}
}

void
sift_tbl_f2_tid_ensure(Relation rel, SiftF2Store *store, uint64 nrows)
{
	SiftTblTidPool *p = &sift_tbl_extra(store)->pool;
	uint64		left;

	tid_touch(rel);
	if (sift_tbl_vm_idle_leases > 0)
		sift_tbl_vm_lease_wake(rel, store);
	left = p->end_vblock > p->next_vblock ? (p->end_vblock - p->next_vblock) * SIFT_TBL_ROWS_PER_VBLOCK - (p->next_off - FirstOffsetNumber) : 0;
	p->ensure_nrows = 0;
	if (left == 0 && nrows > 0)
	{
		uint64		needed = sift_batch_vblocks(nrows, 1);

		sift_tbl_vm_lease_open(rel);
		tid_refill(rel, p, Max(needed, Min(SIFT_TBL_VBLOCK_BULK_RESERVE, needed * 2)), needed);
	}
	else if (left < nrows)
	{
		p->ensure_nrows = nrows;
		p->ensure_epoch = tid_xact_epoch;
	}
}

void
sift_tbl_f2_tid_reset(SiftF2Store *store)
{
	sift_tbl_extra(store)->pool = (SiftTblTidPool) {0};
}

/* ---- logical replication ---- */

static void
log_published(Relation rel, SiftTblOp op, TupleTableSlot *newslot, TupleTableSlot *oldslot)
{
	bool		free_new = false;
	MinimalTuple newrow = newslot != NULL ? sift_tbl_detoast_slot_tuple(rel, newslot, &free_new) : NULL;
	HeapTuple	old = oldslot != NULL ? sift_tbl_slot_old_key(rel, oldslot) : NULL;

	sift_tbl_log_key(rel, op, newrow, old);
	if (free_new)
		pfree(newrow);
	if (old != NULL)
		heap_freetuple(old);
}

static void
log_change(Relation rel, SiftTblOp op, TupleTableSlot *newslot, TupleTableSlot *oldslot)
{
	if (sift_tbl_check_publication(rel))
		log_published(rel, op, newslot, oldslot);
}

/* ---- staging a row ---- */

static uint64
stage_version(Relation rel, SiftF2Store *store, TupleTableSlot *slot, TransactionId xmin, CommandId cmin, uint8 *key)
{
	SiftCell   *cells = palloc(sizeof(SiftCell) * Max(store->ncols, 1));
	SiftCell  **elem = store->has_groups ? palloc(sizeof(SiftCell *) * store->ncols) : NULL;
	ItemPointerData tid;
	uint64		packed;

	slot_getallattrs(slot);
	sift_tbl_f2_tid_next(rel, store, &tid);
	packed = sift_tbl_tid_pack(&tid);
	PG_TRY();
	{
		sift_f2_store_pack_row(rel, store, store->row_cx, &tid, slot->tts_values, slot->tts_isnull, true, cells, elem, key);
		sift_stage_add(rel, sift_stage_get(rel, &store->spec), key, packed, sift_stage_by(xmin, cmin), cells, (const SiftCell *const *) elem);
	}
	PG_FINALLY();
	{
		MemoryContextReset(store->row_cx);
	}
	PG_END_TRY();
	pfree(cells);
	if (elem != NULL)
		pfree(elem);
	slot->tts_tid = tid;
	slot->tts_tableOid = RelationGetRelid(rel);
	return packed;
}

static uint64
stage_row(Relation rel, SiftF2Store *store, TupleTableSlot *slot, CommandId cid, bool frozen)
{
	uint8		key[SIFT_BOUND_BYTES];

	return stage_version(rel, store, slot, frozen ? FrozenTransactionId : GetCurrentTransactionId(), frozen ? 0 : cid, key);
}

/*
 * The check of a unique index of another transaction reads a row before the commit only where it can find it: in a part, or announced in the row lock table (f2_spec.h) so that it waits for
 * the inserter. A server without that table (pg_sift not preloaded) or with no room in it has the stage written instead, and so has an exclusion constraint, whose check reads the values.
 */
void
sift_tbl_f2_publish_staged(Relation rel, SiftF2Store *store, uint64 tid, SiftStageBy by, uint32 token)
{
	const SiftTblF2Extra *x = sift_tbl_extra(store);
	bool		ok = true;

	if (token != 0)
		ok = sift_tbl_rowlock_set_staged(rel, tid, token);
	else if (x->has_unique)
		ok = sift_tbl_rowlock_set_staged_range(rel, tid, tid, by.xid, by.sub);
	if (!ok || x->has_exclusion)
		sift_stage_flush(rel);
}

static void
publish_staged(Relation rel, SiftF2Store *store, uint64 tid, uint32 token)
{
	sift_tbl_f2_publish_staged(rel, store, tid, sift_stage_by(GetCurrentTransactionId(), 0), token);
}

static void
key_of_slot(SiftF2Store *store, TupleTableSlot *slot, uint64 tid, uint8 *key)
{
	const SiftPartSpec *spec = &store->spec;
	int			nkeys = Min(sift_spec_int_keys(spec), SIFT_BOUND_COMPS);
	SiftCell   *cells = palloc(Max(store->ncols, 1) * sizeof(SiftCell));

	for (int k = 0; k < nkeys; k++)
	{
		int			leaf = spec->sort_cols[k];
		int			a = store->leaf_attno[leaf];
		bool		isnull;
		Datum		d = sift_f2_slot_getattr_single(slot, a, &isnull);

		cells[leaf].isnull = isnull;
		if (!isnull)
			sift_f2_cell_of_datum(store, TupleDescAttr(slot->tts_tupleDescriptor, a - 1), d, CurrentMemoryContext, false, &cells[leaf]);
	}
	sift_row_key(spec, cells, tid, key);
	pfree(cells);
}

void
sift_tbl_f2_tuple_insert(Relation rel, TupleTableSlot *slot, CommandId cid, SiftTamOptions options, struct BulkInsertStateData *bistate pg_attribute_unused())
{
	SiftF2Store *store = sift_f2_store_open(rel);

	CheckForSerializableConflictIn(rel, NULL, InvalidBlockNumber);
	publish_staged(rel, store, stage_row(rel, store, slot, cid, (options & TABLE_INSERT_FROZEN) != 0), 0);
	log_change(rel, SIFT_TBL_OP_INSERT, slot, NULL);
	pgstat_count_heap_insert(rel, 1);
}

static bool
has_row_triggers(Relation rel)
{
	const TriggerDesc *t = rel->trigdesc;

	return t != NULL && (t->trig_insert_before_row || t->trig_insert_after_row || t->trig_insert_instead_row);
}

/* The rows of a bulk insert that the stage holds are announced; those it wrote are in a part already, and so are the rows announced before that it wrote since */
static void
publish_batch(Relation rel, TupleTableSlot **slots, int nslots)
{
	if (sift_stage_rows(rel) == 0)
	{
		sift_tbl_rowlock_staged_written(rel);
		return;
	}
	for (int from = 0, to; from < nslots; from = to)
	{
		BlockNumber blk = ItemPointerGetBlockNumber(&slots[from]->tts_tid);

		for (to = from + 1; to < nslots && ItemPointerGetBlockNumber(&slots[to]->tts_tid) == blk; to++)
			;
		if (!sift_tbl_rowlock_set_staged_range(rel, sift_tbl_tid_pack(&slots[from]->tts_tid), sift_tbl_tid_pack(&slots[to - 1]->tts_tid),
											   GetCurrentTransactionId(), GetCurrentSubTransactionId()))
		{
			sift_stage_flush(rel);
			sift_tbl_rowlock_staged_written(rel);
			break;
		}
	}
}

void
sift_tbl_f2_multi_insert(Relation rel, TupleTableSlot **slots, int nslots, CommandId cid, SiftTamOptions options, struct BulkInsertStateData *bistate pg_attribute_unused())
{
	SiftF2Store *store = sift_f2_store_open(rel);
	bool		published = sift_tbl_check_publication(rel);
	bool		frozen = (options & TABLE_INSERT_FROZEN) != 0;

	CheckForSerializableConflictIn(rel, NULL, InvalidBlockNumber);
	if (sift_batch_route(nslots, published, has_row_triggers(rel)) == SIFT_BATCH_DIRECT)
	{
		sift_tbl_f2_bulk_insert(rel, store, slots, nslots, cid, frozen);
		if (sift_tbl_extra(store)->has_exclusion)
			sift_stage_flush(rel);
		if (sift_tbl_extra(store)->has_unique)
			publish_batch(rel, slots, nslots);
	}
	else
		for (int i = 0; i < nslots; i++)
		{
			publish_staged(rel, store, stage_row(rel, store, slots[i], cid, frozen), 0);
			if (published)
				log_published(rel, SIFT_TBL_OP_INSERT, slots[i], NULL);
			CHECK_FOR_INTERRUPTS();
		}
	pgstat_count_heap_insert(rel, nslots);
}

/* The stage goes with the bulk load: what it held is written first, the deletes of the transaction too, which a stage made again would not know */
static void
write_and_drop_stage(Relation rel)
{
	sift_stage_flush_with_deletes(rel);
	sift_stage_discard(rel);
}

void
sift_tbl_f2_finish_bulk_insert(Relation rel, SiftTamOptions options pg_attribute_unused())
{
	write_and_drop_stage(rel);
	if (sift_tbl_extra(sift_f2_store_open(rel))->has_unique)
		sift_tbl_rowlock_staged_written(rel);
}

void
sift_tbl_f2_tuple_insert_speculative(Relation rel, TupleTableSlot *slot, CommandId cid, SiftTamOptions options pg_attribute_unused(), struct BulkInsertStateData *bistate pg_attribute_unused(),
									 uint32 specToken)
{
	SiftF2Store *store = sift_f2_store_open(rel);
	uint64		tid;

	CheckForSerializableConflictIn(rel, NULL, InvalidBlockNumber);
	tid = stage_row(rel, store, slot, cid, false);
	publish_staged(rel, store, tid, specToken);
	pgstat_count_heap_insert(rel, 1);
}

void
sift_tbl_f2_tuple_complete_speculative(Relation rel, TupleTableSlot *slot, uint32 specToken pg_attribute_unused(), bool succeeded)
{
	SiftF2Store *store = sift_f2_store_open(rel);
	uint64		tid = sift_tbl_tid_pack(&slot->tts_tid);
	uint8		key[SIFT_BOUND_BYTES];

	bool		need_flush = sift_tbl_rowlock_spec_done(rel, tid, succeeded);

	if (!succeeded)
	{
		SiftTxnStage *st = sift_stage_get(rel, &store->spec);

		if (rel->rd_rel->relpersistence != RELPERSISTENCE_TEMP && sift_vm_rmgr_active())
			sift_tbl_vm_orphan_note(RelationGetRelid(rel));
		if (!sift_stage_cancel_insert(st, tid))
		{
			key_of_slot(store, slot, tid, key);
			sift_stage_delete_spec_abort(st, key, tid);
		}
		pgstat_count_heap_delete(rel);
		return;
	}
	if (need_flush)
	{
		sift_stage_flush(rel);
		sift_tbl_rowlock_staged_flushed(rel, tid);
	}
	log_change(rel, SIFT_TBL_OP_INSERT, slot, NULL);
}

/* ---- the row as it is ---- */

static bool
crosscheck_fails(Relation rel, ItemPointer tid, Snapshot crosscheck)
{
	TupleTableSlot *slot;
	bool		seen;

	if (!IsMVCCSnapshot(crosscheck))
		return false;
	slot = MakeSingleTupleTableSlot(RelationGetDescr(rel), &TTSOpsVirtual);
	seen = sift_tbl_f2_tuple_fetch_row_version(rel, tid, crosscheck, slot);
	ExecDropSingleTupleTableSlot(slot);
	return !seen;
}

static SiftTblRowScope
sift_tbl_f2_row_scope_enter(const char *name)
{
	MemoryContext cx = AllocSetContextCreateInternal(CurrentMemoryContext, name, ALLOCSET_SMALL_SIZES);

	return (SiftTblRowScope) {MemoryContextSwitchTo(cx), cx};
}

static void
sift_tbl_f2_row_scope_leave(SiftTblRowScope scope)
{
	MemoryContextSwitchTo(scope.caller);
	MemoryContextDelete(scope.cx);
}

bool
sift_tbl_f2_fetch_row_scoped(Relation rel, ItemPointer tid, Snapshot snapshot, TupleTableSlot *slot)
{
	SiftTblRowScope scope = sift_tbl_f2_row_scope_enter("sift f2 fetch row");
	bool		found = sift_tbl_f2_tuple_fetch_row_version(rel, tid, snapshot, slot);

	sift_tbl_f2_row_scope_leave(scope);
	return found;
}

static TM_Result
delete_row(Relation rel, ItemPointer tid, CommandId cid, Snapshot snapshot, Snapshot crosscheck, bool wait, TM_FailureData *tmfd, bool changingPart)
{
	SiftF2Store *store = sift_f2_store_open(rel);
	uint64		packed = sift_tbl_tid_pack(tid);
	SiftF2Loc	loc;
	bool		waited;
	TM_Result	res = sift_tbl_f2_lock_for_modify(rel, packed, LockTupleExclusive, wait, snapshot, cid, tmfd, NULL, &waited, &loc);
	TupleTableSlot *old = NULL;
	bool		published;
	uint8		key[SIFT_BOUND_BYTES];

	if (res != TM_Ok)
		return res;
	if (crosscheck != InvalidSnapshot && crosscheck_fails(rel, tid, crosscheck))
	{
		tmfd->ctid = *tid;
		sift_f2_gbuf_unhold(loc.gb);
		return TM_Updated;
	}
	published = sift_tbl_check_publication(rel);
	if (published || sift_spec_int_keys(&store->spec) > 0)
	{
		old = MakeSingleTupleTableSlot(RelationGetDescr(rel), sift_f2_slot_ops());
		if (!sift_tbl_f2_store_locked_row(rel, store, &loc, old))
		{
			sift_f2_gbuf_unhold(loc.gb);
			ExecDropSingleTupleTableSlot(old);
			return TM_Deleted;
		}
		key_of_slot(store, old, packed, key);
	}
	else
		sift_row_key(&store->spec, NULL, packed, key);
	sift_f2_gbuf_unhold(loc.gb);
	sift_tbl_vm_clear(rel, ItemPointerGetBlockNumber(tid));
	sift_tbl_f2_conflict_in(rel, packed);
	if (changingPart)
		sift_stage_delete_update(sift_stage_get(rel, &store->spec), key, packed, SIFT_MOVED_PARTITIONS_TID, sift_stage_by(GetCurrentTransactionId(), cid));
	else
		sift_stage_delete(sift_stage_get(rel, &store->spec), key, packed, sift_stage_by(GetCurrentTransactionId(), cid));
	sift_tbl_f2_record_delete(rel, packed, cid, changingPart);
	if (published)
		log_published(rel, SIFT_TBL_OP_DELETE, NULL, old);
	if (old != NULL)
		ExecDropSingleTupleTableSlot(old);
	pgstat_count_heap_delete(rel);
	return TM_Ok;
}

TM_Result
sift_tbl_f2_tuple_delete(Relation rel, ItemPointer tid, CommandId cid, Snapshot snapshot, Snapshot crosscheck, bool wait, TM_FailureData *tmfd, bool changingPart)
{
	SiftTblRowScope scope = sift_tbl_f2_row_scope_enter("sift f2 delete row");
	TM_Result	res = delete_row(rel, tid, cid, snapshot, crosscheck, wait, tmfd, changingPart);

	sift_tbl_f2_row_scope_leave(scope);
	return res;
}

bool
sift_tbl_f2_attr_equal(Form_pg_attribute att, Datum a, bool anull, Datum b, bool bnull)
{
	if (anull || bnull)
		return anull == bnull;
	if (att->attlen == -1)
		return datumIsEqual(PointerGetDatum(PG_DETOAST_DATUM(a)), PointerGetDatum(PG_DETOAST_DATUM(b)), false, -1);
	return datumIsEqual(a, b, att->attbyval, att->attlen);
}

/* The columns of the unique and primary keys are as they were: the update takes a lock that a foreign key check on the row does not conflict with */
static bool
key_intact(Relation rel, SiftF2Store *store, TupleTableSlot *old, TupleTableSlot *new)
{
	int			a = -1;

	while ((a = bms_next_member(sift_tbl_extra(store)->key_attrs, a)) >= 0)
	{
		int			attno = a + FirstLowInvalidHeapAttributeNumber;
		bool		oldnull,
					newnull;
		Datum		oldval,
					newval;

		if (attno <= 0)
			continue;
		oldval = sift_f2_slot_getattr_single(old, attno, &oldnull);
		newval = sift_f2_slot_getattr_single(new, attno, &newnull);
		if (!sift_tbl_f2_attr_equal(TupleDescAttr(RelationGetDescr(rel), attno - 1), oldval, oldnull, newval, newnull))
			return false;
	}
	return true;
}

static TM_Result
update_row(Relation rel, ItemPointer otid, TupleTableSlot *slot, CommandId cid, Snapshot snapshot, Snapshot crosscheck, bool wait, TM_FailureData *tmfd,
		   LockTupleMode *lockmode, TU_UpdateIndexes *update_indexes)
{
	SiftF2Store *store = sift_f2_store_open(rel);
	uint64		old_packed = sift_tbl_tid_pack(otid),
				new_packed;
	SiftF2Loc	loc;
	SiftF2GranuleBuf *init_gb;
	TupleTableSlot *old;
	TM_Result	res;
	bool		waited;
	uint8		old_key[SIFT_BOUND_BYTES];
	SiftColDeltaPlan patch;

	old = MakeSingleTupleTableSlot(RelationGetDescr(rel), sift_f2_slot_ops());
	if (!bms_is_empty(sift_tbl_extra(store)->key_attrs))
	{
		if (!sift_f2_locate_cached_read(rel, store, old_packed, &loc))
		{
			ExecDropSingleTupleTableSlot(old);
			return TM_Deleted;
		}
		loc.gb = sift_f2_gbuf_hold(loc.gb);
		/* A change to an index key always makes a new TID; the key is compared as the row reads now, through a column delta written before its index */
		if (!sift_tbl_f2_store_locked_row(rel, store, &loc, old))
		{
			sift_f2_gbuf_unhold(loc.gb);
			ExecDropSingleTupleTableSlot(old);
			return TM_Deleted;
		}
		init_gb = loc.gb;
		*lockmode = key_intact(rel, store, old, slot) ? LockTupleNoKeyExclusive : LockTupleExclusive;
		res = sift_tbl_f2_lock_for_modify(rel, old_packed, *lockmode, wait, snapshot, cid, tmfd, &loc, &waited, &loc);
		sift_f2_gbuf_unhold(init_gb);
	}
	else
	{
		*lockmode = LockTupleNoKeyExclusive;
		res = sift_tbl_f2_lock_for_modify(rel, old_packed, *lockmode, wait, snapshot, cid, tmfd, NULL, &waited, &loc);
	}
	if (res != TM_Ok)
	{
		ExecDropSingleTupleTableSlot(old);
		return res;
	}
	if (crosscheck != InvalidSnapshot && crosscheck_fails(rel, otid, crosscheck))
	{
		tmfd->ctid = *otid;
		sift_f2_gbuf_unhold(loc.gb);
		ExecDropSingleTupleTableSlot(old);
		return TM_Updated;
	}
	if ((loc.gb->pin->desc.ext_flags & SIFT_PART_EXT_SLAB) != 0)
	{
		sift_f2_gbuf_unhold(loc.gb);
		sift_l0_slab_flush(rel, loc.entry.part_id, loc.entry.key_lo, &store->spec);
		if (!sift_f2_locate_cached_read(rel, store, old_packed, &loc))
		{
			ExecDropSingleTupleTableSlot(old);
			return TM_Deleted;
		}
		loc.gb = sift_f2_gbuf_hold(loc.gb);
	}
	SIFT_F2_GATE(SIFT_F2_GATE_LOCKED_FETCH);
	if (!sift_tbl_f2_store_locked_row(rel, store, &loc, old))
	{
		sift_f2_gbuf_unhold(loc.gb);
		ExecDropSingleTupleTableSlot(old);
		return TM_Deleted;
	}
	sift_col_delta_plan(rel, store, &loc, old, slot, &patch);
	sift_f2_gbuf_unhold(loc.gb);
	sift_tbl_vm_clear(rel, ItemPointerGetBlockNumber(otid));
	sift_tbl_f2_conflict_in(rel, old_packed);
	if (patch.reason == SIFT_CD_OK)
	{
		sift_col_delta_stage_plan(rel, &patch, cid);
		sift_tbl_rowlock_mark_col_delta(rel, old_packed, cid);
		slot->tts_tid = *otid;
		slot->tts_tableOid = RelationGetRelid(rel);
		sift_f2_slot_mark_written(slot, cid);
		*update_indexes = patch.summarizing ? TU_Summarizing : TU_None;
	}
	else
	{
		key_of_slot(store, old, old_packed, old_key);
		new_packed = stage_row(rel, store, slot, cid, false);
		sift_stage_delete_update(sift_stage_get(rel, &store->spec), old_key, old_packed, new_packed, sift_stage_by(GetCurrentTransactionId(), cid));
		sift_tbl_f2_record_update(rel, old_packed, new_packed, GetCurrentTransactionId(), cid);
		publish_staged(rel, store, new_packed, 0);
		if (sift_tbl_rowlock_is_escalated(rel) && sift_stage_peek(rel)->bulk_rows == 0)
			sift_tbl_f2_stage_bulk(rel, store);
		*update_indexes = TU_All;
	}
	log_change(rel, SIFT_TBL_OP_UPDATE, slot, old);
	ExecDropSingleTupleTableSlot(old);
	pgstat_count_heap_update(rel, patch.reason == SIFT_CD_OK, false);
	return TM_Ok;
}

TM_Result
sift_tbl_f2_tuple_update(Relation rel, ItemPointer otid, TupleTableSlot *slot, CommandId cid, Snapshot snapshot, Snapshot crosscheck, bool wait, TM_FailureData *tmfd,
						 LockTupleMode *lockmode, TU_UpdateIndexes *update_indexes)
{
	SiftTblRowScope scope = sift_tbl_f2_row_scope_enter("sift f2 update row");
	TM_Result	res = update_row(rel, otid, slot, cid, snapshot, crosscheck, wait, tmfd, lockmode, update_indexes);

	sift_tbl_f2_row_scope_leave(scope);
	return res;
}

/* ---- a rewrite ---- */

void
sift_tbl_f2_bulk_begin(SiftTblF2Bulk *b, Relation rel)
{
	b->rel = rel;
	b->store = sift_f2_store_open(rel);
	b->stage = sift_tbl_f2_stage_bulk(rel, b->store);
	b->nrows = 0;
}

void
sift_tbl_f2_bulk_add(SiftTblF2Bulk *b, TupleTableSlot *slot, TransactionId xmin, CommandId cmin, ItemPointer tid, uint8 *key)
{
	stage_version(b->rel, b->store, slot, xmin, cmin, key);
	*tid = slot->tts_tid;
	b->nrows++;
	CHECK_FOR_INTERRUPTS();
}

void
sift_tbl_f2_bulk_end(SiftTblF2Bulk *b)
{
	write_and_drop_stage(b->rel);
}
