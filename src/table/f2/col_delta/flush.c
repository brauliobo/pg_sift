/*
 * table/f2/col_delta/flush.c - the write of the column deltas a transaction staged (col_delta.h, SiftColDeltaStage): the records of each partition are encoded as one run on the parts the
 * manifest names, then appended to the chain of the partition under its lock, and the events of the stage (a subtransaction that ends, a flush, the end of the transaction).
 */
#include "postgres.h"
#include "core/retry.h"

#include "access/htup_details.h"
#include "access/transam.h"
#include "access/xact.h"
#include "executor/executor.h"
#include "fmgr.h"
#include "miscadmin.h"
#include "nodes/execnodes.h"
#include "storage/lmgr.h"
#include "utils/memutils.h"
#include "utils/rel.h"

#include "col/f2/col_delta/idx.h"
#include "col/f2/meta.h"
#include "col/f2/l0/stage_int.h"
#include "core/crash_point.h"
#include "core/errctx.h"
#include "core/f2/gate.h"
#include "core/f2/manifest/int.h"
#include "core/horizon.h"
#include "core/limits.h"
#include "core/bounds.h"
#include "core/memtrack.h"
#include "core/part_lock.h"
#include "col/f2/vacuum/run.h"
#include "core/u64set.h"
#include "core/f2/col_delta/batch_enc.h"
#include "table/f2/col_delta/col_delta.h"
#include "table/f2/col_delta/dir.h"
#include "table/f2/col_delta/io.h"
#include "table/f2/gcache.h"
#include "table/f2/lock/rowlock.h"
#include "table/f2/row/state.h"
#include "table/f2/slot.h"
#include "table/f2/tbl.h"
#include "core/cmp.h"

static void
gens_of(SiftU64Set *gens, const SiftPartDesc *parts, int nparts)
{
	sift_u64set_init(gens, nparts);
	for (int p = 0; p < nparts; p++)
		(void) sift_u64set_add(gens, parts[p].part_gen);
}

static uint64
rec_part_gen(const uint8 *rec)
{
	SiftColDeltaEntryHdr h;

	memcpy(&h, rec, sizeof(h));
	return h.part_gen;
}

/* The record goes to the partition that holds its row now: the books of the stage follow it */
static void
rehome(SiftColDeltaStage *cd, SiftStageColDelta *it, const SiftPartitionEntry *to, uint32 bytes)
{
	sift_col_delta_stage_book(cd, it, -(int64) bytes, -1);
	it->part_id = to->part_id;
	it->manifest_gen = to->manifest_gen;
	memcpy(it->key_lo, to->key_lo, SIFT_BOUND_BYTES);
	sift_col_delta_stage_book(cd, it, bytes, 1);
}

/* A row whose part a compaction replaced since the record was staged is where its address says now, and in the partition it lies in now when a merge took its partition away; one whose part a TTL drop
 * took is gone, and its record with it. The stage is the one being flushed and still holds the row: the lookup leaves it alone (a lookup that flushes a stage holding its address would flush this one
 * again). Returns the records that left for another partition: the run is not the run of the partition any more */
static int
relocate_stale(Relation rel, SiftF2Store *store, SiftTxnStage *st, SiftColDeltaStage *cd, const int *ord, int lo, int hi, const SiftPartDesc *parts, int nparts, uint64 manifest_gen)
{
	SiftU64Set	gens;
	int			moved = 0;

	gens_of(&gens, parts, nparts);
	for (int k = lo; k < hi; k++)
	{
		SiftStageColDelta *it = &cd->items[ord[k]];
		SiftColDeltaEntryHdr h;
		SiftF2Loc	loc;
		bool		found;

		CHECK_FOR_INTERRUPTS();
		memcpy(&h, it->rec, sizeof(h));
		if (sift_u64set_has(&gens, h.part_gen))
		{
			it->manifest_gen = manifest_gen;
			continue;
		}
		found = rel->rd_rel->relkind == RELKIND_INDEX ?
			sift_cdi_locate_published(rel, store, st, it->anchor_tid, &loc, NULL, NULL) :
			sift_f2_locate_published(rel, store, sift_col_delta_hdr_tid(&h), &loc);
		if (!found)
		{
			sift_col_delta_stage_release(cd, ord[k]);
			continue;
		}
		h.part_gen = loc.gb->pin->part_gen;
		h.granule_id = loc.gb->granule_id;
		h.row_ordinal = loc.row;
		memcpy(it->rec, &h, sizeof(h));
		if (loc.entry.part_id != it->part_id)
		{
			rehome(cd, it, &loc.entry, h.rec_bytes);
			moved++;
		}
		else
			it->manifest_gen = loc.entry.manifest_gen;
		sift_f2_gbuf_unref(loc.gb);
	}
	sift_u64set_free(&gens);
	return moved;
}

static uint32
append_locked(Relation rel, const SiftPartitionEntry *e, SiftColDeltaBatch *b, FullTransactionId next, SiftColDeltaAnchor *out)
{
	SiftColDeltaAnchor a = sift_manifest_read_col_delta(rel, e);
	uint32		remaining;
	uint32		max_pages = (uint32) sift_limit(col_delta_max_pages, SIFT_COL_DELTA_MAX_PAGES);

	if (rel->rd_rel->relkind == RELKIND_INDEX)
	{
		uint32		pinned_cap = sift_col_delta_index_max_pages(e->total_bytes, max_pages);

		if (pinned_cap < max_pages)
		{
			FullTransactionId my_xid = GetTopFullTransactionIdIfAny();
			FullTransactionId target = FullTransactionIdIsValid(my_xid) ? my_xid : ReadNextFullTransactionId();

			if (FullTransactionIdPrecedes(sift_horizon(rel), target))
				max_pages = pinned_cap;
		}
	}
	MemoryContext old_cx = CurrentMemoryContext;
	uint32		holdoff;
	SiftColDeltaDiskChain *d;
	SiftColDeltaWriter w;

	holdoff = InterruptHoldoffCount;
	d = palloc0(sizeof(*d));
	*d = (SiftColDeltaDiskChain) {.rel = rel,.entry = e};
	w = sift_col_delta_disk_writer(d);
	PG_TRY();
	{
		remaining = sift_col_delta_chain_append(&w, &a, b, next, max_pages);
	}
	PG_CATCH();
	{
		ErrorData  *edata;

		sift_xlog_catch_release(&d->new_pages.x, holdoff, InvalidBuffer);
		MemoryContextSwitchTo(old_cx);
		edata = CopyErrorData();
		FlushErrorState();
		HOLD_INTERRUPTS();
		sift_col_delta_disk_abort(d);
		RESUME_INTERRUPTS();
		sift_fsm_note_orphans(&rel->rd_locator);
		pfree(d);
		sift_error_rethrow(edata);
	}
	PG_END_TRY();
	pfree(d);
	*out = a;
	return remaining;
}

typedef struct FallbackTid
{
	uint64		orig;
	uint64		cur;
	bool		used;
} FallbackTid;

typedef struct FallbackTidMap
{
	FallbackTid *slots;
	uint32		mask;
	uint32		n;
} FallbackTidMap;

static inline uint32
fallback_slot(uint64 orig, uint32 mask)
{
	return (uint32) ((orig * UINT64CONST(0x9E3779B97F4A7C15)) >> 32) & mask;
}

static uint64
fallback_cur_tid(const FallbackTidMap *m, uint64 orig)
{
	if (m->n > 0)
		for (uint32 i = fallback_slot(orig, m->mask); m->slots[i].used; i = (i + 1) & m->mask)
			if (m->slots[i].orig == orig)
				return m->slots[i].cur;
	return orig;
}

static void
fallback_set_tid(FallbackTidMap *m, uint64 orig, uint64 cur)
{
	if ((uint64) (m->n + 1) * 2 > (m->slots == NULL ? 0 : (uint64) m->mask + 1))
	{
		FallbackTid *old = m->slots;
		uint32		nold = old == NULL ? 0 : m->mask + 1;
		uint32		nnew = Max(nold * 2, 32);

		/* check-memory: allow open-addressing map bounded by fallback items in one transaction */
		m->slots = palloc0(sizeof(FallbackTid) * (Size) nnew);
		m->mask = nnew - 1;
		for (uint32 i = 0; i < nold; i++)
			if (old[i].used)
			{
				uint32		at = fallback_slot(old[i].orig, m->mask);

				while (m->slots[at].used)
					at = (at + 1) & m->mask;
				m->slots[at] = old[i];
			}
		if (old != NULL)
			pfree(old);
	}
	for (uint32 at = fallback_slot(orig, m->mask);; at = (at + 1) & m->mask)
	{
		if (!m->slots[at].used)
		{
			m->slots[at] = (FallbackTid) {orig, cur, true};
			m->n++;
			return;
		}
		if (m->slots[at].orig == orig)
		{
			m->slots[at].cur = cur;
			return;
		}
	}
}

static void
fallback_key(SiftF2Store *store, TupleTableSlot *slot, uint64 tid, uint8 *key)
{
	const SiftPartSpec *spec = &store->spec;
	int			nkeys = Min(sift_spec_int_keys(spec), SIFT_BOUND_COMPS);

	if (nkeys == 0)
	{
		sift_row_key(spec, NULL, tid, key);
		return;
	}
	SiftCell   *cells = palloc(Max(store->ncols, 1) * sizeof(SiftCell));

	for (int k = 0; k < nkeys; k++)
	{
		int			leaf = spec->sort_cols[k];
		int			a = store->leaf_attno[leaf];

		cells[leaf].isnull = slot->tts_isnull[a - 1];
		if (!cells[leaf].isnull)
			sift_f2_cell_of_datum(store, TupleDescAttr(slot->tts_tupleDescriptor, a - 1),
								  slot->tts_values[a - 1], CurrentMemoryContext, false, &cells[leaf]);
	}
	sift_row_key(spec, cells, tid, key);
	pfree(cells);
}

/*
 * Replays the staged records of a table as an update by delete and reinsert of each row when the chain reached SIFT_COL_DELTA_MAX_PAGES concurrently, under the (sub)transaction, the command
 * and the subtransaction of the record: a rollback to a savepoint drops what the subtransaction staged and no more. A row is read where it is now, a micro-slab included (an earlier record of
 * the run moved it there), and a row the transaction deleted since keeps its delete. That delete is of the subtransaction of the record or of an ancestor, which ends with it: a statement writes the
 * column deltas of the rows it reads before it reads them (scan and index fetch begin), so a savepoint opened after the record finds it written.
 */
static void
table_fallback(Relation rel, SiftF2Store *store, const SiftColDeltaStage *cd, const int *ord, int lo, int hi)
{
	SiftTxnStage *st = sift_stage_get(rel, &store->spec);
	TupleDesc	desc = RelationGetDescr(rel);
	TupleTableSlot *f2slot = MakeSingleTupleTableSlot(desc, sift_f2_slot_ops());
	TupleTableSlot *vslot = MakeSingleTupleTableSlot(desc, &TTSOpsVirtual);
	EState	   *estate = CreateExecutorState();
	ResultRelInfo *rri = makeNode(ResultRelInfo);
	MemoryContext rowcx = AllocSetContextCreate(CurrentMemoryContext, "sift col_delta fallback row", ALLOCSET_SMALL_SIZES);
	SiftCell   *cells = palloc(sizeof(SiftCell) * Max(store->ncols, 1));
	SiftCell  **elem = store->has_groups ? palloc(sizeof(SiftCell *) * store->ncols) : NULL;
	FallbackTidMap remapped = {0};

	InitResultRelInfo(rri, rel, 1, NULL, 0);
	ExecOpenIndices(rri, false);
	for (int k = lo; k < hi; k++)
	{
		const SiftStageColDelta *it = &cd->items[ord[k]];
		SiftColDeltaEntryHdr h;
		uint64		orig_tid,
					cur_tid,
					new_tid;
		SiftStageBy by;
		SiftF2Loc	loc;
		MemoryContext old;
		const uint8 *p,
				   *end;
		uint8		old_key[SIFT_BOUND_BYTES],
					new_key[SIFT_BOUND_BYTES];
		ItemPointerData new_ip;

		if (it->rec == NULL)
			continue;
		CHECK_FOR_INTERRUPTS();
		memcpy(&h, it->rec, sizeof(h));
		by = (SiftStageBy) {.xid = h.xmin,.cid = h.cid,.sub = it->subxid};
		orig_tid = sift_col_delta_hdr_tid(&h);
		cur_tid = fallback_cur_tid(&remapped, orig_tid);
		if (!sift_f2_locate_cached_read(rel, store, cur_tid, &loc))
			continue;
		loc.gb = sift_f2_gbuf_hold(loc.gb);
		if (TransactionIdIsCurrentTransactionId(sift_row_state_at(rel, cur_tid, &loc).xmax))
		{
			SIFT_INVARIANT(sift_stage_delete_sub(st, cur_tid) <= it->subxid, "a staged column delta is older than the delete of its row by a later savepoint");
			sift_f2_gbuf_unhold(loc.gb);
			continue;
		}
		old = MemoryContextSwitchTo(rowcx);
		if (!sift_tbl_f2_store_locked_row(rel, store, &loc, f2slot))
		{
			MemoryContextSwitchTo(old);
			sift_f2_gbuf_unhold(loc.gb);
			continue;
		}
		slot_getallattrs(f2slot);
		sift_f2_gbuf_unhold(loc.gb);
		ExecClearTuple(vslot);
		memcpy(vslot->tts_values, f2slot->tts_values, sizeof(Datum) * desc->natts);
		memcpy(vslot->tts_isnull, f2slot->tts_isnull, sizeof(bool) * desc->natts);
		ExecStoreVirtualTuple(vslot);
		fallback_key(store, vslot, cur_tid, old_key);
		p = it->rec + sizeof(h);
		end = it->rec + h.rec_bytes;
		for (int c = 0; c < h.ncols; c++)
		{
			SiftColDeltaPatch patch;
			int			a;

			p = sift_col_delta_decode_col(p, end, &patch);
			SIFT_INVARIANT(p != NULL, "invalid staged column delta record in fallback");
			a = patch.attnum;
			if (a >= 1 && a <= desc->natts)
			{
				if ((patch.flags & SIFT_CDCOL_IS_NULL) != 0)
				{
					vslot->tts_isnull[a - 1] = true;
					vslot->tts_values[a - 1] = (Datum) 0;
				}
				else
				{
					int			leaf = store->att_first[a];
					uint8		scale = leaf >= 0 ? store->scales[leaf] : 0;

					vslot->tts_isnull[a - 1] = false;
					vslot->tts_values[a - 1] = sift_f2_slot_patch_datum(store, TupleDescAttr(desc, a - 1),
																		SIFT_CDCOL_KIND(patch.flags), scale, &patch, rowcx);
				}
			}
		}
		sift_tbl_f2_tid_next(rel, store, &new_ip);
		new_tid = sift_tbl_tid_pack(&new_ip);
		sift_f2_store_pack_row(rel, store, rowcx, &new_ip, vslot->tts_values, vslot->tts_isnull, true, cells, elem, new_key);
		sift_stage_add(rel, st, new_key, new_tid, by, cells, (const SiftCell *const *) elem);
		sift_stage_delete_update(st, old_key, cur_tid, new_tid, by);
		sift_tbl_f2_record_update(rel, cur_tid, new_tid, by.xid, by.cid);
		sift_tbl_f2_publish_staged(rel, store, new_tid, by, 0);
		vslot->tts_tid = new_ip;
		vslot->tts_tableOid = RelationGetRelid(rel);
		if (rri->ri_NumIndices > 0)
			list_free(sift_exec_insert_index_tuples(rri, vslot, estate, false, false, NULL, NIL, false));
		MemoryContextSwitchTo(old);
		fallback_set_tid(&remapped, orig_tid, new_tid);
		ExecClearTuple(f2slot);
		ExecClearTuple(vslot);
		MemoryContextReset(rowcx);
	}
	for (int i = 0; i < rri->ri_NumIndices; i++)
		if (sift_stage_has_pending(rri->ri_IndexRelationDescs[i]))
			sift_stage_flush_with_deletes(rri->ri_IndexRelationDescs[i]);
	ExecCloseIndices(rri);
	FreeExecutorState(estate);
	ExecDropSingleTupleTableSlot(f2slot);
	ExecDropSingleTupleTableSlot(vslot);
	MemoryContextDelete(rowcx);
	pfree(cells);
	if (elem != NULL)
		pfree(elem);
	if (remapped.slots != NULL)
		pfree(remapped.slots);
}

static SiftColDeltaBatch
run_batch(const SiftColDeltaStage *cd, const int *ord, int lo, int hi, FullTransactionId next)
{
	SiftColDeltaBatch b = {0};
	SiftColDeltaRun run;
	uint8		out[SIFT_COL_DELTA_RUN_OUT_BYTES];

	sift_col_delta_run_init(&run);
	for (int k = lo; k <= hi; k++)
	{
		const uint8 *rec = k < hi ? cd->items[ord[k]].rec : NULL;
		uint32		n;

		if (k < hi && rec == NULL)
			continue;
		n = sift_col_delta_run_feed(&run, rec, out);
		for (uint32 at = 0; at < n; at += ((const SiftColDeltaEntryHdr *) (out + at))->rec_bytes)
			sift_col_delta_batch_add(&b, next, out + at);
	}
	return b;
}

/* The records of a run leave the stage once the chain holds them: a flush that fails leaves them for the one that follows or for the abort of their subtransaction */
static void
release_run(SiftColDeltaStage *cd, const int *ord, int lo, int hi)
{
	for (int k = lo; k < hi; k++)
		if (cd->items[ord[k]].rec != NULL)
			sift_col_delta_stage_release(cd, ord[k]);
}

#define SIFT_COL_DELTA_REGROUPS 8	/* merges of partitions that one flush meets before it gives up: each is a merge another session committed while it ran */

#ifdef SIFT_TESTING
static uint64 sift_col_delta_reencodes = 0;
static uint64 sift_col_delta_partlist_reads = 0;
#endif

/* Every record of the run names a part the partition has under its lock: the run encoded on an older list of the partition is the run of this one */
static bool
run_still_placed(Relation rel, const SiftPartitionEntry *locked, const SiftColDeltaStage *cd, const int *ord, int lo, int hi)
{
	int			nparts = 0;
	SiftPartDesc *parts = sift_manifest_read_parts(rel, locked, &nparts);
	SiftU64Set	gens;
	bool		placed = true;

#ifdef SIFT_TESTING
	sift_col_delta_partlist_reads++;
#endif
	gens_of(&gens, parts, nparts);
	for (int k = lo; k < hi && placed; k++)
		placed = cd->items[ord[k]].rec == NULL || sift_u64set_has(&gens, rec_part_gen(cd->items[ord[k]].rec));
	sift_u64set_free(&gens);
	if (parts != NULL)
		pfree(parts);
	return placed;
}

/* The partition of the run under its lock is the one the run was encoded for: the same manifest generation, or every part the run names still a part of it */
static bool
run_stable(Relation rel, const SiftPartitionEntry *e, const SiftColDeltaStage *cd, const int *ord, int lo, int hi, SiftPartitionEntry *locked)
{
	return sift_manifest_find_entry(rel, e->part_id, e->key_lo, locked) && (locked->manifest_gen == e->manifest_gen || run_still_placed(rel, locked, cd, ord, lo, hi));
}

/*
 * The run appended in place to the newest page of the chain of a stable partition, under the page lock of the partition in ShareLock: the writers of one partition take turns on the content lock
 * of that page and none queues behind another for the page lock. False, and nothing written, when the run needs more (a new page, a new chain, new flags of the anchor), which the page lock in
 * ExclusiveLock does. *out: the resulting anchor
 */
static bool
append_shared(Relation rel, SiftColDeltaStage *cd, const int *ord, int lo, int hi, const SiftPartitionEntry *e, SiftColDeltaBatch *b, FullTransactionId next, SiftColDeltaAnchor *out, bool *stable_out)
{
	SiftPartitionEntry locked;
	bool		done = false;
	bool		stable = false;

	sift_part_lock_acquire(rel, e->part_id, SIFT_PART_CHANGE, ShareLock, false);
	if (b->nentries > 0 && (stable = run_stable(rel, e, cd, ord, lo, hi, &locked)))
	{
		SiftColDeltaAnchor a = sift_manifest_read_col_delta(rel, &locked);

		done = sift_col_delta_disk_append_in_place(&(SiftColDeltaDiskChain) {.rel = rel,.entry = &locked}, &a, b, next);
		*out = a;
	}
	else if (b->nentries == 0)
		stable = true;
	if (done)
	{
		release_run(cd, ord, lo, hi);
		SIFT_CRASH_POINT(f2_col_delta_post_append_pre_commit);
		SIFT_F2_GATE(SIFT_F2_GATE_COL_DELTA);
	}
	sift_part_lock_release(rel, e->part_id, SIFT_PART_CHANGE, ShareLock);
	*stable_out = stable;
	return done;
}

static SiftPartDesc *
read_parts(Relation rel, uint64 part_id, const uint8 *key_lo, SiftPartitionEntry *entry, int *nparts)
{
	SiftStructRead read;
	SiftPartDesc *volatile parts = NULL;

#ifdef SIFT_TESTING
	sift_col_delta_partlist_reads++;
#endif
	sift_struct_read_begin(rel, &read);
	PG_TRY();
	{
		if (sift_manifest_find_entry(rel, part_id, key_lo, entry))
			parts = sift_manifest_read_parts(rel, entry, nparts);
	}
	PG_FINALLY();
	{
		sift_struct_read_end(&read);
	}
	PG_END_TRY();
	return parts;
}

/* The records of ord[lo..hi), all of one partition, into its chain. Returns 0, or the records that a merge of the partitions since they were staged sent to the partition that holds their rows
 * now: nothing is written then, and the stage is grouped again. The lookups of the rows and the encoding of the run are made before the lock of the partition, on the parts the manifest has then;
 * under the lock every part the run names must still be a part of the partition, or a compaction, a split or a merge rewrote them and the work is made again (a part another writer added, or the
 * chain it appended to, moves the manifest generation of the partition and leaves the run as it is) */
static int
flush_part(Relation rel, SiftF2Store *store, SiftTxnStage *st, SiftColDeltaStage *cd, const int *ord, int lo, int hi, FullTransactionId next)
{
	uint64		part_id = cd->items[ord[lo]].part_id;
	const uint8 *key_lo = cd->items[ord[lo]].key_lo;
	uint64		part_bytes = 0;
	SiftColDeltaAnchor anchor = {0};
	int			moved = 0;

	sift_phase_visit(sift_resource_id(col_stage_update, flush_part_visits, count));
	SIFT_RETRY_LOOP(attempt, SIFT_RETRY_TRIES)
	{
		SiftPartitionEntry e,
					locked;
		SiftColDeltaBatch b = {0};
		bool		stable;

		bool		placed_fast = false;

		if (attempt == 0 && sift_manifest_find_entry(rel, part_id, key_lo, &e) && e.manifest_gen != 0)
		{
			placed_fast = true;
			for (int k = lo; k < hi && placed_fast; k++)
				if (cd->items[ord[k]].rec != NULL && cd->items[ord[k]].manifest_gen != e.manifest_gen)
					placed_fast = false;
		}
		if (placed_fast)
			moved = 0;
		else
		{
			int			nparts = 0;
			SiftPartDesc *parts = read_parts(rel, part_id, key_lo, &e, &nparts);
			bool		have_parts = parts != NULL;

			moved = relocate_stale(rel, store, st, cd, ord, lo, hi, parts, nparts, e.manifest_gen);
			if (parts != NULL)
				pfree(parts);
			if (moved != 0 || !have_parts)
				break;
		}
		b = run_batch(cd, ord, lo, hi, next);
		SIFT_F2_GATE(SIFT_F2_GATE_COL_DELTA_RUN);
		part_bytes = e.total_bytes;
		if (append_shared(rel, cd, ord, lo, hi, &e, &b, next, &anchor, &stable))
		{
			sift_col_delta_batch_free(&b);
			break;
		}
		if (stable)
		{
			sift_part_lock_acquire(rel, part_id, SIFT_PART_CHANGE, ExclusiveLock, false);
			stable = run_stable(rel, &e, cd, ord, lo, hi, &locked);
			if (stable)
			{
				uint32		remaining = b.nentries == 0 ? 0 : append_locked(rel, &locked, &b, next, &anchor);

				if (remaining > 0)
				{
					int			split = hi;

					while (remaining > 0)
						if (cd->items[ord[--split]].rec != NULL)
							remaining--;
					release_run(cd, ord, lo, split);
					lo = split;
					sift_part_lock_release(rel, part_id, SIFT_PART_CHANGE, ExclusiveLock);
					sift_col_delta_batch_free(&b);
					if (rel->rd_rel->relkind == RELKIND_INDEX)
						sift_cdi_fallback(rel, cd, ord, lo, hi);
					else
						table_fallback(rel, store, cd, ord, lo, hi);
					release_run(cd, ord, lo, hi);
					return 0;
				}
				release_run(cd, ord, lo, hi);
				SIFT_CRASH_POINT(f2_col_delta_post_append_pre_commit);
				SIFT_F2_GATE(SIFT_F2_GATE_COL_DELTA);
			}
			sift_part_lock_release(rel, part_id, SIFT_PART_CHANGE, ExclusiveLock);
		}
		sift_col_delta_batch_free(&b);
		if (stable)
			break;
#ifdef SIFT_TESTING
		sift_col_delta_reencodes++;
#endif
	}
	if (sift_f2_fold_due(rel, anchor, part_bytes))
	{
		bool		high = anchor.npages >= SIFT_COL_DELTA_FOLD_MAX_PAGES;

		(void) sift_f2_maint_request_tier(rel, high ? SIFT_MK_COMPACT_PART : SIFT_MK_COMPACT_L2,
										 high ? SIFT_TIER_P1 : SIFT_TIER_P2, part_id, key_lo);
	}
	return moved;
}

static BlockNumber *
staged_delta_pages(const SiftColDeltaStage *cd, const int *ord, int nlive, int *npages)
{
	BlockNumber *pages;

	*npages = 0;
	if (nlive == 0 || !IsolationIsSerializable())
		return NULL;
	pages = palloc(nlive * sizeof(BlockNumber));
	for (int i = 0; i < nlive; i++)
	{
		SiftColDeltaEntryHdr h;

		memcpy(&h, cd->items[ord[i]].rec, sizeof(h));
		pages[i] = h.tid_blk;
	}
	qsort(pages, nlive, sizeof(BlockNumber), sift_cmp_u32);
	for (int i = 0; i < nlive; i++)
		if (*npages == 0 || pages[*npages - 1] != pages[i])
			pages[(*npages)++] = pages[i];
	return pages;
}

static void
flush_stage(Relation rel, SiftTxnStage *st, SiftColDeltaStage *cd, bool pressure)
{
	MemoryContext scratch = sift_mem_allocset_create(TopTransactionContext, "sift column delta flush");
	MemoryContext caller = MemoryContextSwitchTo(scratch);

	cd->flushing = true;
	PG_TRY();
	{
		SiftF2Store *store = sift_f2_store_open(rel);
		FullTransactionId next = ReadNextFullTransactionId();
		int nlive, npages;
		int *ord = sift_col_delta_stage_by_part(cd, pressure, &nlive);
		BlockNumber *pages = staged_delta_pages(cd, ord, nlive, &npages);
		int regroups = 0;

		for (int lo = 0, hi; lo < nlive; lo = hi)
		{
			uint64 part_id = cd->items[ord[lo]].part_id;

			CHECK_FOR_INTERRUPTS();
			for (hi = lo; hi < nlive && cd->items[ord[hi]].part_id == part_id; hi++)
				;
			if (flush_part(rel, store, st, cd, ord, lo, hi, next) == 0)
				continue;
			if (++regroups > SIFT_COL_DELTA_REGROUPS)
				ereport(ERROR, (errcode(ERRCODE_T_R_SERIALIZATION_FAILURE), errmsg("sift: the partitions of \"%s\" were merged %d times while a transaction flushed its column deltas",
																				  RelationGetRelationName(rel), regroups)));
			sift_stage_conflict_in(rel, pages, npages);
			pfree(ord);
			ord = sift_col_delta_stage_by_part(cd, pressure, &nlive);
			pages = staged_delta_pages(cd, ord, nlive, &npages);
			hi = 0;
		}
		SIFT_INVARIANT(pressure || cd->bytes == 0, "a full column delta flush left staged records");
		sift_col_delta_stage_compact(cd);
		sift_stage_conflict_in(rel, pages, npages);
	}
	PG_CATCH();
	{
		ErrorData  *edata;

		cd->flushing = false;
		MemoryContextSwitchTo(caller);
		edata = CopyErrorData();
		FlushErrorState();
		sift_mem_delete_release(scratch);
		sift_error_rethrow(edata);
	}
	PG_END_TRY();
	cd->flushing = false;
	MemoryContextSwitchTo(caller);
	sift_mem_delete_release(scratch);
}

static void
delta_stage(void *txn, uint64 partition, const uint8 *key, uint64 manifest_gen, const uint8 *record, uint64 anchor)
{
	sift_phase_visit(sift_resource_id(col_preagg_overlay, stage_visits, count));
	SiftTxnStage *st = txn;
	SiftStageColDelta *item;

	if (st->host_stage == NULL)
	{
		st->host_stage = MemoryContextAllocZero(TopTransactionContext, sizeof(SiftColDeltaStage));
		st->host_event = sift_col_delta_stage_event;
		st->host_holds_in = sift_col_delta_stage_holds_in;
	}
	item = sift_col_delta_stage_add(st->host_stage, partition, key, GetCurrentSubTransactionId(), record);
	item->manifest_gen = manifest_gen;
	item->anchor_tid = anchor;
	st->host_pending++;
	sift_stage_host_staged(st, ((const SiftColDeltaStage *) st->host_stage)->bytes);
}

static void
delta_subxact(void *txn, SubTransactionId sub, SubTransactionId parent, bool commit)
{
	sift_phase_visit(sift_resource_id(col_delta_snapshot, subxact_visits, count));
	SiftTxnStage *st = txn;
	SiftColDeltaStage *cd = st->host_stage;

	if (commit)
		sift_col_delta_stage_promote_sub(cd, sub, parent);
	else
	{
		sift_col_delta_stage_drop_sub(cd, sub);
		if (cd->bytes == 0)
			st->host_pending = 0;
		sift_stage_host_dropped(st, cd->bytes);
	}
}

static void
delta_finish(void *txn)
{
	SiftTxnStage *st = txn;

	sift_col_delta_stage_free(st->host_stage);
	st->host_stage = NULL;
}

static void
delta_flush(Relation rel, void *txn, bool pressure, bool at_end)
{
	sift_phase_visit(sift_resource_id(col_preagg_overlay, flush_visits, count));
	SiftTxnStage *st = txn;
	SiftColDeltaStage *cd = st->host_stage;

	if (cd->flushing)
		return;
	if (at_end)
	{
		sift_col_delta_stage_normalize_top(cd, GetTopTransactionId());
		(void) sift_col_delta_stage_coalesce(cd);
	}
	flush_stage(rel, st, cd, pressure);
	st->host_pending = cd->n;
	sift_stage_host_dropped(st, cd->bytes);
}

const SiftDeltaWriterOps sift_delta_writer = {
	.stage = delta_stage,
	.flush = delta_flush,
	.subxact = delta_subxact,
	.finish = delta_finish
};

void
sift_col_delta_stage_event(Relation rel, SiftTxnStage *st, SiftStageEvent ev, SubTransactionId sub, SubTransactionId parent)
{
	switch (ev)
	{
		case SIFT_STAGE_SUB_ABORT:
		case SIFT_STAGE_SUB_COMMIT:
			sift_delta_writer.subxact(st, sub, parent, ev == SIFT_STAGE_SUB_COMMIT);
			break;
		case SIFT_STAGE_FREE:
			sift_delta_writer.finish(st);
			break;
		case SIFT_STAGE_FLUSH_AT_END:
		case SIFT_STAGE_PRESSURE:
		case SIFT_STAGE_FLUSH:
			sift_delta_writer.flush(rel, st, ev == SIFT_STAGE_PRESSURE, ev == SIFT_STAGE_FLUSH_AT_END);
			break;
	}
}

#ifdef SIFT_TESTING
PG_FUNCTION_INFO_V1(sift_test_col_delta_reencodes);

/* The runs of column deltas this backend encoded again since the last call, because the parts they named left their partition while the lock was not held */
Datum
sift_test_col_delta_reencodes(PG_FUNCTION_ARGS)
{
	int64		n = (int64) sift_col_delta_reencodes;

	sift_col_delta_reencodes = 0;
	PG_RETURN_INT64(n);
}

PG_FUNCTION_INFO_V1(sift_test_col_delta_partlist_reads);

/* The partition part-list reads this backend made while placing column deltas since the last call */
Datum
sift_test_col_delta_partlist_reads(PG_FUNCTION_ARGS)
{
	int64		n = (int64) sift_col_delta_partlist_reads;

	sift_col_delta_partlist_reads = 0;
	PG_RETURN_INT64(n);
}
#endif
