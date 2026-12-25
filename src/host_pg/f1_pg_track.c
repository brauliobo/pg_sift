/*
 * src/host_pg/f1_pg_track.c - PostgreSQL change-tracking hooks for Format 1.
 */
#pragma GCC diagnostic ignored "-Wmissing-prototypes"
#include "host_pg/col_f1_rs.h"
#include "core/f1/tomb/dv.h"
#include "utils/timestamp.h"
#include "access/visibilitymap.h"
#include "access/xlog.h"
#include "catalog/pg_inherits.h"
#include "commands/trigger.h"
#include "partitioning/partdesc.h"
#include "utils/partcache.h"
#include "agg/stats.h"
#include "col/am/track.h"
#include "col/f1/build.h"
#include "col/track_hear.h"
#include "core/catmemo.h"
#include "core/maint/maint.h"
#include "core/maint/sched.h"
#include "core/test_phase.h"
typedef struct DvCutInitC {
	uint32		flush_at;
	uint32		xid;
	uint32		cid;
	int			cut_leaf;
	int16		cut_att;
	bool		cut_name;
	uint8		_pad;
	const void *cut_def_ptr;
} DvCutInitC;
typedef struct TrackSegInfoC {
	uint64		gen;
	uint64		ndocs;
	uint8		kind;
	uint8		format;
	uint16		flags;
	bool		has_xstamp;
	uint8		_pad0[3];
	uint32		xstamp;
	uint32		_pad1;
	const void *entry_ptr;
} TrackSegInfoC;
typedef struct DvRouteArg {
	int cut_leaf;
	bool has_val, has_null;
	int64 lo, hi;
} DvRouteArg;
PG_FUNCTION_INFO_V1(sift_col_stamps);
#ifdef SIFT_TESTING
bool		sift_test_no_track = false;
bool		sift_test_no_chain_root = false;
int			sift_test_col_track_gate = 0;
int			sift_test_col_track_decided_gate = 0;
#endif
SiftStatus sift_r3_trk_current_xid(uint32 *out, SiftErrBuf *eb) {
	CF_TRY(eb, *out = GetCurrentTransactionId());
}
SiftStatus sift_r3_trk_stmt_cid(uint32 *out, SiftErrBuf *eb) { CF_TRY(eb, *out = sift_col_stmt_cid()); }
bool sift_r3_trk_xid_is_current(uint32 xid) { return TransactionIdIsCurrentTransactionId(xid); }
SiftStatus sift_r3_trk_xid_state(uint32 xid, int *out, SiftErrBuf *eb) { CF_TRY(eb, *out = (int) sift_xid_state(xid)); }
bool sift_r3_trk_recovery_in_progress(void) { return RecoveryInProgress(); }
bool sift_r3_trk_is_heap_am(void *rel) { return ((Relation) rel)->rd_rel->relam == HEAP_TABLE_AM_OID; }
bool sift_r3_trk_rel_is_temp(void *rel) { return ((Relation) rel)->rd_rel->relpersistence == RELPERSISTENCE_TEMP; }
SiftStatus sift_r3_trk_rel_nblocks(void *rel, uint32 *out, SiftErrBuf *eb) { CF_TRY(eb, *out = RelationGetNumberOfBlocks((Relation) rel)); }
bool sift_r3_trk_index_is_valid(void *index) { return ((Relation) index)->rd_index->indisvalid; }
bool sift_r3_trk_index_ready(void *index) { return sift_index_ready((Relation) index); }
SiftStatus sift_r3_trk_index_get_relation(Oid indexoid, Oid *out, SiftErrBuf *eb) { CF_TRY(eb, *out = IndexGetRelation(indexoid, false)); }
int64 sift_r3_trk_now_us(void) { return (int64) GetCurrentTimestamp(); }
int32 sift_r3_trk_naptime_ms(void) { return (int32) sift_maintenance_naptime; }
bool sift_r3_trk_async_maint_ok(void *index) {
	Relation idx = (Relation) index;
	return sift_async_maintenance && IsUnderPostmaster && !IsParallelWorker() && !RecoveryInProgress() &&
		idx->rd_rel->relpersistence != RELPERSISTENCE_TEMP && sift_col_track_on(idx);
}
SiftStatus sift_r3_trk_track_deaf(void *heap, const char **out_why, SiftErrBuf *eb) {
	CF_TRY(eb, *out_why = sift_col_track_deaf((Relation) heap));
}
SiftStatus sift_r3_trk_check_rowkey_valid(void *heap, void *index, bool *out_ok, SiftErrBuf *eb) {
	CF_TRY(eb,
		SiftColRel *r = sift_col_rel((Relation) index); /* check-memory: allow no lock or catalog read before last use */
		if (!r->rowkey) {
			*out_ok = true;
		} else {
			AttrNumber hatt = ((Relation) index)->rd_index->indkey.values[r->rowkey_attno - 1];
			*out_ok = sift_col_row_key_notnull((Relation) heap, hatt) && OidIsValid(sift_col_row_key_unique((Relation) heap, hatt));
		}
	);
}
SiftStatus sift_r3_trk_log_get(void *index, bool header_only, void **out_log, SiftTombChan *out_chan, SiftErrBuf *eb) {
	CF_TRY(eb,
		SiftTombLog *log = header_only ? sift_col_log_header((Relation) index) : sift_col_log((Relation) index);
		*out_log = log;
		if (log != NULL)
			*out_chan = log->chan;
		else
			memset(out_chan, 0, sizeof(*out_chan));
	);
}
SiftStatus sift_r3_trk_log_create(void *index, SiftErrBuf *eb) { CF_TRY(eb, sift_col_log_create((Relation) index)); }
SiftStatus sift_r3_trk_log_set_chan(void *index, void *log, const SiftTombChan *chan, SiftErrBuf *eb) { CF_TRY(eb, sift_tomb_set_chan((Relation) index, (SiftTombLog *) log, chan)); }
void sift_r3_trk_log_read_chan(const void *log, SiftTombChan *out_chan) {
	*out_chan = ((const SiftTombLog *) log)->chan;
}
SiftStatus sift_r3_trk_hear_channel(void *heap, void *index, Hear *out_h, SiftErrBuf *eb) {
	CF_TRY(eb,
		Relation idx = (Relation) index;
		sift_col_hear_read(RelationGetRelid((Relation) heap), idx, sift_col_hear_find(idx, sift_col_track_ctid(idx)), out_h);
	);
}
SiftStatus sift_r3_trk_baseline(void *index, void *heap_p, void *log_p, SiftErrBuf *eb) {
	CF_TRY(eb,
		Relation idx = (Relation) index, heap = (Relation) heap_p;
		SiftTombLog *log = (SiftTombLog *) log_p;
		SnapshotData dirty;
		BlockNumber nblocks = RelationGetNumberOfBlocks(heap);
		TransactionId xid = GetCurrentTransactionId();
		CommandId cid = GetCurrentCommandId(true);
		Buffer vmbuf = InvalidBuffer;
		SIFT_TEST_GATE(sift_test_cleanup_gate, 11);
		InitDirtySnapshot(dirty);
		for (BlockNumber blk = 0; blk < nblocks; blk++) {
			Buffer buf;
			Page page;
			OffsetNumber roots[MaxHeapTuplesPerPage];
			bool gone[MaxHeapTuplesPerPage];
			int n = 0;
			CHECK_FOR_INTERRUPTS();
			if (VM_ALL_VISIBLE(heap, blk, &vmbuf))
				continue;
			buf = ReadBuffer(heap, blk);
			LockBuffer(buf, BUFFER_LOCK_SHARE);
			page = BufferGetPage(buf);
			for (OffsetNumber off = FirstOffsetNumber, max = PageGetMaxOffsetNumber(page); off <= max; off++) {
				ItemId lp = PageGetItemId(page, off);
				ItemPointerData tid;
				HeapTupleData tuple;
				bool all_dead;
				if (!ItemIdIsUsed(lp) || (ItemIdIsNormal(lp) && HeapTupleHeaderIsHeapOnly((HeapTupleHeader) PageGetItem(page, lp))))
					continue;
				ItemPointerSet(&tid, blk, off);
				roots[n] = off;
				gone[n++] = ItemIdIsDead(lp) || !heap_hot_search_buffer(&tid, heap, buf, &dirty, &tuple, &all_dead, true);
			}
			UnlockReleaseBuffer(buf);
			for (int i = 0; i < n; i++)
				if (gone[i]) {
					ItemPointerData tid;
					ItemPointerSet(&tid, blk, roots[i]);
					sift_tomb_append(idx, log, sift_key_from_tid(&tid), xid, cid, SIFT_TOMB_DELETE, 0, 0);
				}
		}
		if (BufferIsValid(vmbuf))
			ReleaseBuffer(vmbuf);
	);
}
SiftStatus sift_r3_trk_repack_witness(void *heap_p, void *index_p, uint32 *witness, SiftErrBuf *eb) {
	CF_TRY(eb,
		Relation heap = (Relation) heap_p, index = (Relation) index_p;
		Oid oheap = sift_col_repack_origin(heap), oindex = sift_col_repack_origin(index);
		Relation orig;
		Hear h[2];
		if (OidIsValid(oheap) && OidIsValid(oindex) && (orig = try_relation_open(oindex, AccessShareLock)) != NULL) {
			if (orig->rd_rel->relkind == RELKIND_INDEX && orig->rd_rel->relam == index->rd_rel->relam && orig->rd_index->indrelid == oheap) {
				sift_col_hear_read(oheap, orig, sift_col_hear_find(orig, sift_col_track_ctid(orig)), h);
				if (h[0].ok && h[1].ok) {
					witness[0] = h[0].witness;
					witness[1] = h[1].witness;
				}
			}
			relation_close(orig, AccessShareLock);
		}
	);
}
SiftStatus sift_r3_trk_can_reuse_origin(void *heap_p, void *index_p, bool *out_ok, SiftErrBuf *eb) {
	CF_TRY(eb,
		Relation heap = (Relation) heap_p, index = (Relation) index_p;
		SiftSwapOrigin orig;
		*out_ok = sift_col_swap_origin_evidence(heap, index, sift_col_track_ctid(index), &orig) &&
			orig.in_service && orig.whole && !orig.tracks_addresses && orig.ctid == sift_col_track_ctid(index) && orig.per_event_shape;
	);
}
SiftStatus sift_r3_trk_install_triggers(void *heap_p, void *index_p, bool concurrent, bool *out_made, SiftErrBuf *eb) {
	CF_TRY(eb,
		Relation heap = (Relation) heap_p, index = (Relation) index_p;
		bool may = sift_col_hear_may_make(heap, index, concurrent);
#ifdef SIFT_TESTING
		sift_test_hold(sift_test_col_track_decided_gate);
#endif
		if (!may) {
			ereport(NOTICE, (errmsg("sift_col index \"%s\": its track_changes triggers were not made, so its log is not complete", sift_col_final_name(index)),
							 errdetail("Another statement holds the table, or a table above it, and a REINDEX does not wait for it. The maintenance worker makes missing triggers; ALTER INDEX makes any other."),
							 errhint("ALTER INDEX %s SET (track_changes = 'off'), then SET (track_changes = %s)", sift_col_index_ref(index), quote_literal_cstr(sift_col_options_row_key(index)))));
			*out_made = false;
		}
		else {
			if (concurrent)
				foreach_oid(tbl, sift_col_hear_tables(RelationGetRelid(heap), sift_col_track_ctid(index)))
					sift_col_drain_writers(tbl, ShareRowExclusiveLock);
			sift_col_hear_drop_all(index);
			sift_col_hear_create(heap, index);
			CommandCounterIncrement();
			if (concurrent) {
				Oid ric_origin = sift_col_ric_origin(index);
				if (OidIsValid(ric_origin))
					sift_col_hear_defer_swap(ric_origin, index);
			}
			*out_made = true;
		}
	);
}
SiftStatus sift_r3_trk_notice_concurrent_incomplete(void *index_p, SiftErrBuf *eb) {
	CF_TRY(eb,
		Relation index = (Relation) index_p;
		ereport(NOTICE, (errmsg("sift_col index \"%s\": track_changes log is not complete after a concurrent build", sift_col_final_name(index)),
						 errhint("The next VACUUM completes the log; REINDEX INDEX %s without CONCURRENTLY does it now.", sift_col_index_ref(index))));
	);
}
SiftStatus sift_r3_trk_notice_ctid_queue(void *index_p, SiftErrBuf *eb) {
	CF_TRY(eb,
		Relation index = (Relation) index_p;
		ereport(NOTICE, (errmsg("sift_col index \"%s\": track_changes = ctid queues about 42 bytes a changed row", sift_col_final_name(index)),
						 errhint("Before a huge UPDATE or DELETE: ALTER INDEX %s SET (track_changes = 'off'), then 'ctid' again.", sift_col_index_ref(index))));
	);
}
SiftStatus sift_r3_trk_request_rearm(void *index_p, SiftErrBuf *eb) {
	CF_TRY(eb,
		Relation index = (Relation) index_p;
		if (sift_r3_trk_async_maint_ok(index)) {
			SiftMaintReq req = {.db = MyDatabaseId, .rel = RelationGetRelid(index), .kind = SIFT_MK_TRACK_SEAL, .tier = SIFT_MAINT_TIER_DEFAULT};
			SiftMaintEnq enq = sift_maint_enqueue_here(&req);
			if (enq != SIFT_ENQ_UNAVAILABLE) {
				if (enq != SIFT_ENQ_COALESCED)
					sift_stat_add(SIFT_STAT_MAINT_ASKS, 1);
			} else if (sift_maint_register_worker(index, SIFT_WK_COL_TRACK))
				sift_stat_add(SIFT_STAT_MAINT_ASKS, 1);
		}
	);
}
SiftStatus sift_r3_trk_rearm_if_missing(void *index_p, void *heap_p, bool *out_needed, SiftErrBuf *eb) {
	CF_TRY(eb,
		Relation index = (Relation) index_p, heap = (Relation) heap_p;
		if (!sift_index_ready(index) || !index->rd_index->indisvalid) {
			*out_needed = false;
		} else {
			List *trigs = sift_col_hear_find(index, sift_col_track_ctid(index));
			HearPlan plan = sift_col_hear_plan(heap, index, trigs);
			*out_needed = !plan.bad && plan.make != NIL && plan.enable == NIL;
			list_free_deep(trigs);
		}
	);
}
SiftStatus sift_r3_trk_rearmable(void *index_p, void *heap_p, bool *out_ok, SiftErrBuf *eb) {
	CF_TRY(eb,
		Relation index = (Relation) index_p, heap = (Relation) heap_p;
		List *trigs = sift_col_hear_find(index, sift_col_track_ctid(index));
		HearPlan plan = sift_col_hear_plan(heap, index, trigs);
		if (trigs == NIL) {
			bool rk_ok = false;
			const char *why = NULL;
			SiftColRel *r = sift_col_rel(index); /* check-memory: allow no lock or catalog read before last use */
			if (sift_index_ready(index) && sift_col_track_on(index)) {
				if (!r->rowkey)
					rk_ok = true;
				else {
					AttrNumber hatt = index->rd_index->indkey.values[r->rowkey_attno - 1];
					rk_ok = sift_col_row_key_notnull(heap, hatt) && OidIsValid(sift_col_row_key_unique(heap, hatt));
				}
				why = rk_ok ? sift_col_track_deaf(heap) : "";
			}
			*out_ok = rk_ok && why == NULL;
		} else
			*out_ok = !plan.bad && !sift_col_hear_plan_empty(&plan);
	);
}
SiftStatus sift_r3_trk_rearm_apply(void *index_p, void *heap_p, bool *out_ok, SiftErrBuf *eb) {
	CF_TRY(eb,
		Relation index = (Relation) index_p, heap = (Relation) heap_p;
		HearPlan plan = sift_col_hear_plan(heap, index, sift_col_hear_find(index, sift_col_track_ctid(index)));
		*out_ok = sift_col_hear_apply(heap, index, &plan);
	);
}
SiftStatus sift_r3_trk_rechain_rel(Oid relid, SiftErrBuf *eb) {
	CF_TRY(eb,
		foreach_oid(tbl, find_all_inheritors(relid, NoLock, NULL)) {
			Relation heap = try_relation_open(tbl, AccessShareLock);
			if (heap == NULL)
				continue;
			if (heap->rd_rel->relkind == RELKIND_RELATION)
				foreach_oid(ioid, RelationGetIndexList(heap)) {
					Relation index = index_open(ioid, RowExclusiveLock);
					if (index->rd_rel->relkind == RELKIND_INDEX && sift_col_is_index(index) && !sift_index_quarantined(index) &&
						sift_col_format_major(index) == SIFT_FORMAT_MAJOR && sift_col_track_on(index)) {
						SiftTombLog *log = sift_col_log(index);
						List *trigs = sift_col_hear_find(index, sift_col_track_ctid(index));
						uint32 witness[2];
						bool vouched = log != NULL && log->chan.flags == SIFT_TOMB_CURRENT &&
							sift_col_hear_all_ok(trigs, 0, &witness[0]) && sift_col_hear_all_ok(trigs, 1, &witness[1]) &&
							witness[0] == log->chan.witness[0] && witness[1] == log->chan.witness[1];
						HearPlan plan = sift_col_hear_plan(heap, index, trigs);
						bool heard = sift_col_track_deaf(heap) == NULL && !plan.bad && sift_col_hear_apply(heap, index, &plan);
						SiftTombChan chan = {0};
						if (vouched) {
							if (heard) {
								trigs = sift_col_hear_find(index, sift_col_track_ctid(index));
								chan = log->chan;
								chan.witness[0] = sift_col_hear_witness(trigs, 0);
								chan.witness[1] = sift_col_hear_witness(trigs, 1);
							}
							sift_tomb_set_chan(index, log, &chan);
						}
					}
					index_close(index, NoLock);
				}
			relation_close(heap, NoLock);
		}
	);
}
SiftStatus sift_r3_trk_reconcile_remove(void *index_p, SiftErrBuf *eb) {
	CF_TRY(eb,
		Relation index = (Relation) index_p;
		SiftTombLog *log = RelationGetNumberOfBlocks(index) != 0 ? sift_col_log(index) : NULL;
		sift_col_hear_remove(index);
		if (log != NULL && log->chan.flags != 0)
			sift_tomb_set_chan(index, log, &(SiftTombChan) {0});
	);
}
SiftStatus sift_r3_trk_open_heap_briefly(void *index, int lockmode, const char *what, void **out_heap, SiftErrBuf *eb) {
	CF_TRY(eb, *out_heap = sift_col_open_heap_briefly((Relation) index, (LOCKMODE) lockmode, what));
}
SiftStatus sift_r3_trk_table_close(void *rel, int lockmode, SiftErrBuf *eb) { CF_TRY(eb, table_close((Relation) rel, (LOCKMODE) lockmode)); }
SiftStatus sift_r3_trk_index_open(Oid oid, int lockmode, void **out_idx, SiftErrBuf *eb) { CF_TRY(eb, *out_idx = index_open(oid, (LOCKMODE) lockmode)); }
SiftStatus sift_r3_trk_index_close(void *rel, int lockmode, SiftErrBuf *eb) { CF_TRY(eb, index_close((Relation) rel, (LOCKMODE) lockmode)); }
SiftStatus sift_r3_trk_hear_has_any(void *index, bool *out_has, SiftErrBuf *eb) { CF_TRY(eb, *out_has = sift_col_hear_find((Relation) index, false) != NIL); }
static SiftCatMemo track_memo_ring;
uint64 sift_r3_trk_catmemo_begin(void *ring) {
	(void) ring;
	return sift_catmemo_begin(&track_memo_ring);
}
bool sift_r3_trk_catmemo_valid(void *ring, uint64 gen) {
	(void) ring;
	return sift_catmemo_valid(&track_memo_ring, gen);
}
int sift_r3_trk_catmemo_slot(void *ring, int n) {
	(void) ring;
	(void) n;
	return (int) SIFT_CATMEMO_SLOT(track_memo_ring, 8);
}
SiftStatus sift_r3_trk_snap_check(Oid indexoid, Oid heapoid, void *snap_p, uint32 base_xid, bool own, bool *out_ok, SiftErrBuf *eb) {
	CF_TRY(eb,
		Snapshot snap = (Snapshot) snap_p;
		if (sift_col_ends_rows(heapoid))
			*out_ok = false;
		else if (snap->snapshot_type == SNAPSHOT_MVCC && own && sift_col_track_made_before(indexoid, snap))
			*out_ok = true;
		else
			*out_ok = snap->snapshot_type == SNAPSHOT_MVCC && !own && !XidInMVCCSnapshot(base_xid, snap) && sift_xid_state(base_xid) == SIFT_XID_COMMITTED;
	);
}
SiftStatus sift_r3_trk_test_hold_gate(int gate_kind, SiftErrBuf *eb) {
	CF_TRY(eb,
#ifdef SIFT_TESTING
		if (gate_kind == 0)
			sift_test_hold(sift_test_col_track_gate);
		else
			sift_test_hold(sift_test_col_track_decided_gate);
#else
		(void) gate_kind;
#endif
	);
}
SiftStatus sift_r3_trk_check_err(void *heap_p, bool is_ctid, const char *why, SiftErrBuf *eb) {
	CF_TRY(eb,
		Relation heap = (Relation) heap_p;
		if (is_ctid)
			ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("track_changes: table \"%s\" is not a heap table", RelationGetRelationName(heap)),
							errdetail("track_changes = 'ctid' tombstones the heap address of a row version."),
							errhint("WITH (track_changes = 'off') builds the index without it: reads of the index check the heap.")));
		else
			ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("track_changes: table \"%s\" cannot be tracked", RelationGetRelationName(heap)),
							errdetail("%s.", why),
							errhint("WITH (track_changes = 'off') builds the index without it: reads of the index check the heap.")));
	);
}
static bool dv_noted_keys(int leaf, const void *arg, int64 *lo, int64 *hi, bool *null) {
	const DvRouteArg *d = arg;
	if (leaf != d->cut_leaf || !(d->has_val || d->has_null))
		return false;
	*null = !d->has_val;
	*lo = d->has_val ? d->lo : PG_INT64_MIN;
	*hi = d->has_val && !d->has_null ? d->hi : PG_INT64_MAX;
	return true;
}
SiftStatus sift_r3_dv_init(void *index_p, void *old_rel_p, DvCutInitC *out, SiftErrBuf *eb) {
	CF_TRY(eb,
		Relation index = (Relation) index_p, old_rel = (Relation) old_rel_p;
		SiftColRel *rel = sift_col_rel(index); /* check-memory: allow no lock or catalog read before last use */
		memset(out, 0, sizeof(*out));
		out->flush_at = (uint32) Max(Min(sift_mem_budget_bytes(SIFT_BUDGET_WORK_MEM, 1, 1) / 4, (Size) 4 * 1024 * 1024) / sizeof(uint64), 64);
		out->xid = GetCurrentTransactionId();
		out->cid = sift_col_stmt_cid();
		out->cut_leaf = sift_col_int_cut_leaf(rel);
		if (out->cut_leaf >= 0) {
			const SiftColDef *def = &rel->schema->cols[out->cut_leaf];
			out->cut_def_ptr = def;
			out->cut_name = rel->name[def->attno];
			out->cut_att = sift_col_index_attno_in(index, def->attno, old_rel);
			if (out->cut_att == InvalidAttrNumber)
				out->cut_leaf = -1;
		}
	);
}
SiftStatus sift_r3_dv_slot_cut_val(void *slot_p, int16 upto, int16 cut_att, const void *cut_def, bool cut_name, bool *out_isnull, int64 *out_val, SiftErrBuf *eb) {
	CF_TRY(eb,
		TupleTableSlot *old = (TupleTableSlot *) slot_p;
		bool isnull = false;
		Datum key;
		SiftColValue v;
		slot_getsomeattrs(old, Max(upto, cut_att));
		key = slot_getattr(old, cut_att, &isnull);
		*out_isnull = isnull;
		if (!isnull) {
			sift_col_datum_values((const SiftColDef *) cut_def, key, cut_name, &v);
			*out_val = v.v.i;
		}
	);
}
SiftStatus sift_r3_dv_dir_read(void *index_p, int cut_leaf, bool has_val, bool has_null, int64 lo, int64 hi, void **out_snap, bool *out_partial, TrackSegInfoC **out_segs, int *out_nsegs, SiftErrBuf *eb) {
	CF_TRY(eb,
		Relation index = (Relation) index_p;
		DvRouteArg ra = {cut_leaf, has_val, has_null, lo, hi};
		SiftKeyRange range;
		SiftDirSnapshot *snap = (cut_leaf >= 0 && sift_col_key_range_by(index, dv_noted_keys, &ra, &range)) ? sift_dir_read_range(index, &range) : sift_dir_read(index);
		TrackSegInfoC *arr = snap->nsegs > 0 ? palloc((size_t) snap->nsegs * sizeof(TrackSegInfoC)) : NULL;
		for (int i = 0; i < snap->nsegs; i++) {
			const SiftSegEntry *e = &snap->segs[i];
			arr[i] = (TrackSegInfoC) {.gen = e->gen, .ndocs = e->ndocs, .kind = e->kind, .format = e->format, .flags = e->flags, .entry_ptr = e};
		}
		*out_snap = snap;
		*out_partial = snap->partial;
		*out_segs = arr;
		*out_nsegs = snap->nsegs;
	);
}
void sift_r3_dv_dir_free(void *snap, TrackSegInfoC *segs) {
	if (segs != NULL)
		pfree(segs);
	if (snap != NULL)
		sift_dir_free((SiftDirSnapshot *) snap);
}
SiftStatus sift_r3_dv_append_many(void *index, void *log, const SiftTomb *ents, int n, SiftErrBuf *eb) { CF_TRY(eb, sift_tomb_append_many((Relation) index, (SiftTombLog *) log, ents, n)); }
SiftStatus sift_r3_dv_lock_tomb(void *index, bool lock, SiftErrBuf *eb) {
	CF_TRY(eb,
		if (lock)
			LockPage((Relation) index, SIFT_TOMB_LOCK_BLKNO, ShareLock);
		else
			UnlockPage((Relation) index, SIFT_TOMB_LOCK_BLKNO, ShareLock);
	);
}
SiftStatus sift_r3_dv_stamp_format(void *index_p, void *log_p, uint8 fmt, SiftErrBuf *eb) {
	CF_TRY(eb,
		Relation index = (Relation) index_p;
		SiftTombLog *log = (SiftTombLog *) log_p;
		const SiftSegEntry *e;
		sift_dir_reload(index, log->dir, log->cxt);
		if ((e = sift_tomb_find_seg(*log->dir)) != NULL && e->format < fmt) {
			sift_tomb_set_format(index, fmt);
			CacheInvalidateRelcache(index);
		}
	);
}
SiftStatus sift_r3_dv_encode_into(SiftTomb **slots, uint32 *nslots, uint32 *capslots, void *mcxt, uint64 gen, uint32 u, uint32 xid, uint32 cid, const uint32 *rows, uint32 nrows, SiftErrBuf *eb) {
	CF_TRY(eb, (void) sift_dv_encode(slots, nslots, capslots, (MemoryContext) mcxt, gen, u, xid, cid, rows, nrows));
}
SiftStatus sift_r3_dv_addr_idx_make(const uint64 *keys, uint32 n, void *mcxt, void **out, SiftErrBuf *eb) {
	CF_TRY(eb,
		MemoryContext old = MemoryContextSwitchTo((MemoryContext) mcxt);
		*out = sift_addr_idx_make((const SiftKey *) keys, n);
		MemoryContextSwitchTo(old);
	);
}
SiftStatus sift_r3_dv_mem_begin(SiftMemTracker *mt, void *mcxt, SiftErrBuf *eb) {
	CF_TRY(eb, sift_mem_init_sub(mt, "col_dead_keys", (MemoryContext) mcxt, false, sift_mem_budget_bytes(SIFT_BUDGET_WORK_MEM, 1, 1)));
}
SiftStatus sift_r3_dv_mem_check(SiftMemTracker *mt, SiftErrBuf *eb) { CF_TRY(eb, sift_mem_assert_within(mt)); }
SiftStatus sift_r3_dv_test_phase_wait(SiftErrBuf *eb) {
	CF_TRY(eb,
#ifdef SIFT_TESTING
		sift_test_phase_wait(SIFT_TEST_PHASE_COL_DELETE);
#endif
	);
}
static SiftChainRoots r3_rowmemo_hot;
static void r3_rowmemo_reset(XactEvent event, void *arg) {
	if (event == XACT_EVENT_COMMIT || event == XACT_EVENT_ABORT || event == XACT_EVENT_PREPARE)
		r3_rowmemo_hot.roots_read = false;
}
static void r3_rowmemo_inval(Datum arg, int cacheid, uint32 hashvalue) {
	sift_rs_col_rows_memo_inval(cacheid == INDEXRELID, hashvalue);
}
SiftStatus sift_r3_rows_register_hooks(SiftErrBuf *eb) {
	CF_TRY(eb,
		sift_xact_touch();
		sift_xact_callback(r3_rowmemo_reset, NULL);
		sift_syscache_register(RELOID, r3_rowmemo_inval, (Datum) 0);
		sift_syscache_register(INDEXRELID, r3_rowmemo_inval, (Datum) 0);
	);
}
bool sift_r3_rows_test_no_track(void) {
#ifdef SIFT_TESTING
	return sift_test_no_track;
#else
	return false;
#endif
}
bool sift_r3_rows_test_no_supersede(void) {
#ifdef SIFT_TESTING
	return sift_test_no_supersede;
#else
	return false;
#endif
}
SiftStatus sift_r3_rows_trigger_index(Oid tg_oid, Oid *out_idx, uint32 *h0, uint32 *h1, bool *out_live, SiftErrBuf *eb) {
	CF_TRY(eb,
		sift_xact_touch();
		*out_idx = sift_col_track_trigger_index(tg_oid);
		*h0 = GetSysCacheHashValue1(RELOID, ObjectIdGetDatum(*out_idx));
		*h1 = GetSysCacheHashValue1(INDEXRELID, ObjectIdGetDatum(*out_idx));
		*out_live = sift_col_track_index_live(*out_idx);
	);
}
SiftStatus sift_r3_rows_orphan_fired(SiftErrBuf *eb) { CF_TRY(eb, sift_col_track_orphan_fired()); }
SiftStatus sift_r3_rows_index_live(Oid indexoid, bool *out_live, SiftErrBuf *eb) { CF_TRY(eb, *out_live = sift_col_track_index_live(indexoid)); }
bool sift_r3_rows_quarantine_skips(void *index) { return sift_quarantine_skips((Relation) index, SIFT_SKIP_WRITE); }
SiftStatus sift_r3_rows_finish_row_trigger(void *index_p, void *tg_rel_p, void *tg_tuple_p, bool hot, bool is_ho, uint32 blk, uint16 off, SiftErrBuf *eb) {
	CF_TRY(eb,
		Relation index = (Relation) index_p, tg_rel = (Relation) tg_rel_p;
		HeapTuple tg_tuple = (HeapTuple) tg_tuple_p;
		if (!hot) {
			ItemPointerData tid;
			ItemPointerSet(&tid, blk, off);
			if (is_ho
#ifdef SIFT_TESTING
				&& !sift_test_no_chain_root
#endif
				)
				ItemPointerSetOffsetNumber(&tid, sift_chain_root(&r3_rowmemo_hot, tg_rel, &tid));
			sift_col_tomb_hold_tid(index, &tid);
		}
		if ((!hot || RelationGetIndexPredicate(index) == NIL) && sift_conn_journal_on(index))
			sift_conn_ended_row(index, tg_rel, tg_tuple, hot);
	);
}
static bool r3_update_may_move_rows(Relation rel, const Bitmapset *updated) {
	PartitionKey key;
	PartitionDesc desc;
	if (rel->rd_rel->relkind != RELKIND_PARTITIONED_TABLE)
		return false;
	key = RelationGetPartitionKey(rel);
	for (int i = 0; i < key->partnatts; i++)
		if (get_partition_col_attnum(key, i) == 0 || bms_is_member(get_partition_col_attnum(key, i) - FirstLowInvalidHeapAttributeNumber, updated))
			return true;
	desc = RelationGetPartitionDesc(rel, true);
	for (int i = 0; i < desc->nparts; i++)
		if (!desc->is_leaf[i])
			return true;
	return false;
}
SiftStatus sift_r3_rows_stmt_superseded(void *index_p, void *heap_p, void *old_rel_p, void *updated_p, bool fired_by_update, bool *out_sup, SiftErrBuf *eb) {
	CF_TRY(eb,
		Relation index = (Relation) index_p, heap = (Relation) heap_p, old_rel = (Relation) old_rel_p;
		const Bitmapset *updated = (const Bitmapset *) updated_p;
		AttrNumber oatt = sift_col_row_key_attno(index, old_rel);
		*out_sup = fired_by_update && updated != NULL && !bms_is_member(oatt - FirstLowInvalidHeapAttributeNumber, updated) &&
			(heap->trigdesc == NULL || !heap->trigdesc->trig_update_before_row) && RelationGetIndexPredicate(index) == NIL &&
			sift_col_updates_supersede() && !r3_update_may_move_rows(old_rel, updated);
	);
}
SiftStatus sift_r3_rows_track_old_keys(void *index, void *heap, void *old_rel, void *old_rows, bool tombstone, SiftErrBuf *eb) {
	CF_TRY(eb, sift_col_track_old_keys((Relation) index, (Relation) heap, (Relation) old_rel, (Tuplestorestate *) old_rows, tombstone));
}
SiftStatus sift_r3_rows_table_open(Oid oid, int lockmode, void **out_rel, SiftErrBuf *eb) { CF_TRY(eb, *out_rel = table_open(oid, (LOCKMODE) lockmode)); }
SiftStatus sift_r3_rows_trigger_protocol_err(SiftErrBuf *eb) {
	CF_TRY(eb,
		ereport(ERROR, (errcode(ERRCODE_E_R_I_E_TRIGGER_PROTOCOL_VIOLATED),
						errmsg("sift.col_track_old_rows is the trigger of an index option: AFTER UPDATE or DELETE, FOR EACH STATEMENT with an old table, or FOR EACH ROW")));
	);
}
SiftColDead *sift_col_dead_begin(Relation index, SiftTombLog *log, Relation old_rel) {
	CF_RET(NULL, void *, NULL, sift_rs_col_dead_begin(index, log, old_rel,&_cf_o, &_sift_eb));
}
void sift_col_dead_note_row(SiftColDead *d, TupleTableSlot *old, AttrNumber upto) {
	CF_CALL(NULL, sift_rs_col_dead_note_row(d, old, upto, &_sift_eb));
}
void sift_col_dead_add(SiftColDead *d, uint64 key) {
	CF_CALL(NULL, sift_rs_col_dead_add(d, key, &_sift_eb));
}
void sift_col_dead_end(SiftColDead *d) {
	CF_CALL(NULL, sift_rs_col_dead_end(d, &_sift_eb));
}
void sift_col_track_check(Relation heap, Relation index) { SIFT_RS_CALL(NULL, (sift_rs_col_track_check(heap, index, &_sift_eb))); }
void sift_col_track_install(Relation heap, Relation index, bool concurrent) { SIFT_RS_CALL(NULL, (sift_rs_col_track_install(heap, index, concurrent, &_sift_eb))); }
bool sift_col_track_rebaseline(Relation index, Relation heap) {
	bool r = false;
	Assert(CheckRelationLockedByMe(heap, ShareUpdateExclusiveLock, true));
	SIFT_RS_CALL(NULL, (sift_rs_col_track_rebaseline(index, heap, &r, &_sift_eb)));
	return r;
}
bool sift_col_track_rearmable(Relation index, Relation heap) {
	CF_RET(NULL, bool, false, sift_rs_col_track_rearmable(index, heap,&_cf_o, &_sift_eb));
}
void sift_col_track_ask(Relation index, Relation heap) { SIFT_RS_CALL(NULL, (sift_rs_col_track_ask(index, heap, &_sift_eb))); }
Datum sift_col_stamps(PG_FUNCTION_ARGS) {
	ReturnSetInfo *rsinfo = (ReturnSetInfo *) fcinfo->resultinfo;
	Relation index;
	SiftDirSnapshot *snap;
	InitMaterializedSRF(fcinfo, 0);
	index = sift_col_open_inspect(PG_GETARG_OID(0), NULL);
	snap = sift_dir_read(index);
	for (int i = 0; i < snap->nsegs; i++) {
		const SiftSegEntry *e = &snap->segs[i];
		TransactionId x = InvalidTransactionId;
		if (e->kind != SIFT_SEG_IMMUTABLE)
			continue;
		{
			bool has_x = sift_seg_xstamp(e, &x);
			Datum v[3] = {Int64GetDatum(e->gen), Int64GetDatum(e->ndocs), TransactionIdGetDatum(x)};
			bool nulls[3] = {false, false, !has_x};
			tuplestore_putvalues(rsinfo->setResult, rsinfo->setDesc, v, nulls);
		}
	}
	index_close(index, NoLock);
	return (Datum) 0;
}
