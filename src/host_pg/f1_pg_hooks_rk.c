/*
 * src/host_pg/f1_pg_hooks_rk.c - PostgreSQL Format 1 row-key hooks.
 */
#pragma GCC diagnostic ignored "-Wmissing-prototypes"
#include "host_pg/col_f1_rs.h"
#include "access/relscan.h"
#include "catalog/pg_attribute.h"
#include "catalog/pg_index.h"
#include "utils/typcache.h"
#include "col/f1/conn/conn.h"
#include "col/track_hear.h"
#include "core/steps.h"
#ifdef SIFT_TESTING
bool		sift_test_no_supersede = false;
bool		sift_test_tombs_at_once = false;
bool		sift_test_supersede_scan = false;
#endif
typedef struct SupPrepC {
	bool		skip;
	bool		is_heap_am;
	uint8		_pad0[2];
	Oid			heap_oid;
	int			attno;
	int16		hatt;
	uint16		_pad1;
	Oid			key_typid;
	uint32		xid;
	uint32		cid;
	Oid			uoid;
} SupPrepC;
typedef struct TombFlushArg {
	Relation index;
	const SiftTomb *ents;
	int n;
} TombFlushArg;
static void r3_append_held(void *arg) {
	TombFlushArg *f = arg;
	sift_tomb_append_many(f->index, sift_col_log_appender(f->index), f->ents, f->n);
}
SiftStatus sift_r3_sup_is_speculative(void *heap_p, uint32 blk, uint16 off, bool *out_spec, SiftErrBuf *eb) {
	CF_TRY(eb,
		Buffer buf = ReadBuffer((Relation) heap_p, blk);
		Page page;
		ItemId lp;
		bool spec = false;
		LockBuffer(buf, BUFFER_LOCK_SHARE);
		page = BufferGetPage(buf);
		lp = PageGetItemId(page, off);
		if (ItemIdIsNormal(lp))
			spec = HeapTupleHeaderIsSpeculative((HeapTupleHeader) PageGetItem(page, lp));
		UnlockReleaseBuffer(buf);
		*out_spec = spec;
	);
}
SiftStatus sift_r3_sup_flush_ents(Oid index_oid, uint32 relnumber, const SiftTomb *ents, int n, SiftErrBuf *eb) {
	CF_TRY(eb,
		Relation idx = try_relation_open(index_oid, RowExclusiveLock);
		if (idx != NULL) {
			if (idx->rd_locator.relNumber == relnumber) {
				TombFlushArg f = {idx, ents, n};
				sift_quarantine_run(idx, SIFT_SKIP_WRITE, r3_append_held, &f);
			}
			relation_close(idx, NoLock);
		}
	);
}
void sift_r3_sup_index_info(void *index_p, bool *out_known_out, Oid *out_oid, uint32 *out_rn) {
	Relation index = (Relation) index_p;
	*out_known_out = sift_index_known_out(index);
	*out_oid = RelationGetRelid(index);
	*out_rn = index->rd_locator.relNumber;
}
SiftStatus sift_r3_sup_batch_hook(SiftErrBuf *eb) {
	CF_TRY(eb, sift_col_batch_hook());
}
SiftStatus sift_r3_sup_ensure_appender(void *index, SiftErrBuf *eb) {
	CF_TRY(eb, (void) sift_col_log_appender((Relation) index));
}
bool sift_r3_sup_test_tombs_at_once(void) {
#ifdef SIFT_TESTING
	return sift_test_tombs_at_once;
#else
	return false;
#endif
}
SiftStatus sift_r3_sup_cur_xid_cid(uint32 *out_xid, uint32 *out_cid, SiftErrBuf *eb) {
	CF_TRY(eb,
		*out_xid = GetCurrentTransactionId();
		*out_cid = sift_col_stmt_cid();
	);
}
SiftStatus sift_r3_sup_prep(void *index_p, void *heap_p, const bool *isnull, uint32 new_blk, uint16 new_off, bool speculative_stmt, SupPrepC *out, SiftErrBuf *eb) {
	CF_TRY(eb,
		Relation index = (Relation) index_p, heap = (Relation) heap_p;
		int attno = sift_col_rel(index)->rowkey_attno;
		AttrNumber hatt = index->rd_index->indkey.values[attno - 1];
		ItemPointerData newtid;
		ItemPointerSet(&newtid, new_blk, new_off);
		memset(out, 0, sizeof(*out));
#ifdef SIFT_TESTING
		if (sift_test_no_supersede) {
			out->skip = true;
		} else
#endif
			if (isnull[attno - 1] || !sift_col_row_key_notnull(heap, hatt) || (speculative_stmt && sift_col_is_speculative(heap, &newtid)))
			out->skip = true;
		else {
			Form_pg_attribute att = TupleDescAttr(RelationGetDescr(heap), hatt - 1);
			out->is_heap_am = heap->rd_rel->relam == HEAP_TABLE_AM_OID;
			out->heap_oid = RelationGetRelid(heap);
			out->attno = attno;
			out->hatt = hatt;
			out->key_typid = att->atttypid;
			out->xid = GetCurrentTransactionId();
			out->cid = sift_col_stmt_cid();
			out->uoid = sift_col_row_key_unique(heap, hatt);
#ifdef SIFT_TESTING
			if (sift_test_supersede_scan)
				out->uoid = InvalidOid;
#endif
		}
	);
}
SiftStatus sift_r3_sup_conn_record(void *index, Oid keytype, const Datum *values, int attno, uint16 flags, SiftTomb *out_rec, bool *out_ok, SiftErrBuf *eb) {
	CF_TRY(eb, *out_ok = sift_conn_record((Relation) index, keytype, values[attno - 1], flags, out_rec));
}
static bool r3_find_replaced(IndexFetchTableData *fetch, ItemPointer tid, TupleTableSlot *slot, ItemPointer newtid) {
	ItemPointerData member = *tid;
	bool again = false;
	while (table_index_fetch_tuple(fetch, &member, SnapshotAny, slot, &again, NULL)) {
		HeapTupleHeader hdr = ExecFetchSlotHeapTuple(slot, false, NULL)->t_data;
		if (ItemPointerEquals(&hdr->t_ctid, newtid) && !(hdr->t_infomask & HEAP_XMAX_INVALID) && !HEAP_XMAX_IS_LOCKED_ONLY(hdr->t_infomask) &&
			HeapTupleHeaderGetUpdateXid(hdr) == GetCurrentTransactionId())
			return true;
		if (!again)
			break;
	}
	return false;
}
static bool r3_tomb_replaced(Relation index, TupleTableSlot *slot, AttrNumber hatt, Form_pg_attribute att, TypeCacheEntry *tc, Datum key, ItemPointer entry, uint64 succ, bool *out_found, uint32 *out_blk, uint16 *out_off) {
	bool isnull;
	Datum old = slot_getattr(slot, hatt, &isnull);
	if (isnull || !DatumGetBool(FunctionCall2Coll(&tc->eq_opr_finfo, att->attcollation, old, key)))
		return false;
	SiftTomb rec = {.key = sift_key_from_tid(entry), .xid = GetCurrentTransactionId(), .cid = sift_col_stmt_cid(), .succ = succ, .kind = SIFT_TOMB_UPDATE};
	sift_col_tomb_hold_rec(index, &rec);
	*out_found = true;
	*out_blk = ItemPointerGetBlockNumber(entry);
	*out_off = ItemPointerGetOffsetNumber(entry);
	return true;
}
SiftStatus sift_r3_sup_probe(void *index_p, void *heap_p, Oid uoid, bool is_heap_am, int attno, int16 hatt, const Datum *values, uint32 new_blk, uint16 new_off, uint64 succ, bool *out_found, uint32 *out_old_blk, uint16 *out_old_off, SiftErrBuf *eb) {
	CF_TRY(eb,
		Relation index = (Relation) index_p, heap = (Relation) heap_p;
		Datum key = values[attno - 1];
		Form_pg_attribute att = TupleDescAttr(RelationGetDescr(heap), hatt - 1);
		TypeCacheEntry *tc = lookup_type_cache(att->atttypid, TYPECACHE_EQ_OPR_FINFO);
		ItemPointerData newtid;
		ItemPointerSet(&newtid, new_blk, new_off);
		Snapshot snap = SnapshotAny;
		SnapshotData probe;
		bool reg_snap = false;
		*out_found = false;
		*out_old_blk = 0;
		*out_old_off = 0;
		if (!(OidIsValid(uoid) && is_heap_am)) {
			probe = *GetLatestSnapshot();
			probe.copied = false;
			probe.regd_count = 0;
			probe.active_count = 0;
			probe.curcid = sift_col_stmt_cid();
			snap = RegisterSnapshot(&probe);
			reg_snap = true;
		}
		if (OidIsValid(uoid)) {
			Relation uidx = index_open(uoid, AccessShareLock);
			Oid intype = uidx->rd_opcintype[0];
			ScanKeyData skey;
			IndexScanDesc scan;
			TupleTableSlot *slot = table_slot_create(heap, NULL);
			ScanKeyEntryInitialize(&skey, 0, 1, BTEqualStrategyNumber, InvalidOid, uidx->rd_indcollation[0], get_opcode(get_opfamily_member(uidx->rd_opfamily[0], intype, intype, BTEqualStrategyNumber)), key);
			scan = sift_index_beginscan(heap, uidx, snap, 1);
			index_rescan(scan, &skey, 1, NULL, 0);
			for (ItemPointer t; (t = index_getnext_tid(scan, ForwardScanDirection)) != NULL;) {
				ItemPointerData entry = *t;
				if (ItemPointerEquals(&entry, &newtid))
					continue;
				if ((snap == SnapshotAny ? r3_find_replaced(scan->xs_heapfetch, &entry, slot, &newtid) : index_fetch_heap(scan, slot)) &&
					r3_tomb_replaced(index, slot, hatt, att, tc, key, &entry, succ, out_found, out_old_blk, out_old_off))
					break;
			}
			index_endscan(scan);
			ExecDropSingleTupleTableSlot(slot);
			index_close(uidx, NoLock);
		}
		else {
			ScanKeyData skey;
			IndexScanDesc scan;
			ItemPointerData *cand = NULL;
			int ncand = 0, capcand = 0;
			ScanKeyInit(&skey, attno, BTEqualStrategyNumber, tc->eq_opr_finfo.fn_oid, key);
			scan = sift_index_beginscan(heap, index, snap, 1);
			index_rescan(scan, &skey, 1, NULL, 0);
			for (ItemPointer t; (t = index_getnext_tid(scan, ForwardScanDirection)) != NULL;) {
				if (ncand == capcand) {
					capcand = Max(8, 2 * capcand);
					SIFT_REGROW(cand, capcand * sizeof(ItemPointerData));
				}
				cand[ncand++] = *t;
			}
			index_endscan(scan);
			if (ncand > 0) {
				TupleTableSlot *slot = table_slot_create(heap, NULL);
				IndexFetchTableData *fetch = sift_table_index_fetch_begin(heap);
				for (int i = 0; i < ncand; i++) {
					ItemPointerData t = cand[i];
					bool again = false, dead = false;
					if (!ItemPointerEquals(&t, &newtid) && table_index_fetch_tuple(fetch, &t, snap, slot, &again, &dead))
						r3_tomb_replaced(index, slot, hatt, att, tc, key, &cand[i], succ, out_found, out_old_blk, out_old_off);
				}
				table_index_fetch_end(fetch);
				ExecDropSingleTupleTableSlot(slot);
				pfree(cand);
			}
		}
		if (reg_snap)
			UnregisterSnapshot(snap);
	);
}
const char *sift_r3_rk_opt_row_key(void *index) { return sift_col_options_row_key((Relation) index); }
const char *sift_r3_rk_opt_point_tid(void *index) { return sift_col_options_point_tid_columns((Relation) index); }
int sift_r3_rk_format_minor(void) { return sift_col_format_minor; }
SiftStatus sift_r3_rk_unique_key_att(Oid index_oid, int16 *out_att, bool *out_primary, SiftErrBuf *eb) {
	CF_TRY(eb,
		HeapTuple tp = SearchSysCache1(INDEXRELID, ObjectIdGetDatum(index_oid));
		*out_att = InvalidAttrNumber;
		*out_primary = false;
		if (HeapTupleIsValid(tp)) {
			Form_pg_index ix = (Form_pg_index) GETSTRUCT(tp);
			if (ix->indisvalid && ix->indisunique && ix->indimmediate && ix->indnkeyatts == 1 && ix->indnatts == 1 &&
				ix->indkey.values[0] > 0 && heap_attisnull(tp, Anum_pg_index_indpred, NULL))
				*out_att = ix->indkey.values[0];
			*out_primary = ix->indisprimary;
			ReleaseSysCache(tp);
		}
	);
}
SiftStatus sift_r3_rk_unique_on(void *heap_p, int16 att, bool primary_only, int16 *out_pk, Oid *out_oid, SiftErrBuf *eb) {
	CF_TRY(eb,
		List *oids = RelationGetIndexList((Relation) heap_p);
		Oid found = InvalidOid;
		SIFT_LINEAR_WALK(walk, list_length(oids));
		foreach_oid(ioid, oids) {
			bool primary = false;
			AttrNumber key = sift_col_unique_key_att(ioid, &primary);
			SIFT_WALK_STEP(walk);
			if (key == InvalidAttrNumber || (primary_only && !primary))
				continue;
			if (primary)
				*out_pk = key;
			if (!OidIsValid(found) && (att == InvalidAttrNumber || key == att))
				found = ioid;
		}
		list_free(oids);
		*out_oid = found;
	);
}
SiftStatus sift_r3_rk_notnull(void *heap_p, int16 att, bool *out_ok, SiftErrBuf *eb) {
	CF_TRY(eb,
		Relation heap = (Relation) heap_p;
		TupleDesc desc = RelationGetDescr(heap);
		*out_ok = att > 0 && att <= desc->natts && !TupleDescAttr(desc, att - 1)->attisdropped &&
			TupleDescAttr(desc, att - 1)->attnotnull && sift_att_notnull_validated(RelationGetRelid(heap), att);
	);
}
SiftStatus sift_r3_rk_rel_meta(void *rel_p, Oid *out_oid, char *out_rk, Oid *out_nsp, const char **out_name, const char **out_nspname, SiftErrBuf *eb) {
	CF_TRY(eb,
		Relation rel = (Relation) rel_p;
		*out_oid = RelationGetRelid(rel);
		*out_rk = rel->rd_rel->relkind;
		*out_nsp = RelationGetNamespace(rel);
		*out_name = RelationGetRelationName(rel);
		*out_nspname = sift_namespace_name(RelationGetNamespace(rel));
	);
}
SiftStatus sift_r3_rk_rel_is_table_in_nsp(Oid oid, Oid nsp, bool *out_yes, SiftErrBuf *eb) { CF_TRY(eb, *out_yes = get_rel_relkind(oid) == RELKIND_RELATION && get_rel_namespace(oid) == nsp); }
bool sift_r3_rk_index_holds_att(void *index_p, int16 att) {
	Relation index = (Relation) index_p;
	for (int i = 0; i < IndexRelationGetNumberOfKeyAttributes(index); i++)
		if (index->rd_index->indkey.values[i] == att)
			return true;
	return false;
}
SiftStatus sift_r3_rk_track_deaf(void *heap, const char **out_why, SiftErrBuf *eb) { CF_TRY(eb, *out_why = sift_col_track_deaf((Relation) heap)); }
SiftStatus sift_r3_rk_check_column(void *heap_p, void *index_p, const char *name, bool build, bool repack, SiftErrBuf *eb) {
	CF_TRY(eb,
		Relation heap = (Relation) heap_p, index = (Relation) index_p;
		AttrNumber att = get_attnum(RelationGetRelid(heap), name);
		bool covered = false;
		if (att == InvalidAttrNumber)
			ereport(ERROR, (errcode(ERRCODE_UNDEFINED_COLUMN), errmsg("track_changes: table \"%s\" has no column \"%s\"", RelationGetRelationName(heap), name)));
		for (int i = 0; i < IndexRelationGetNumberOfKeyAttributes(index); i++)
			covered |= index->rd_index->indkey.values[i] == att;
		if (!covered)
			ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("track_changes: column \"%s\" is not a plain column of the index", name), errhint("Name a column the index holds, or add it to the column list of the index.")));
		if (!repack) {
			if (!sift_col_row_key_notnull(heap, att))
				ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("track_changes: column \"%s\" can be NULL", name), errhint("A row is found by its key: declare the column NOT NULL, or use its primary key.")));
			if (!OidIsValid(sift_col_row_key_unique(heap, att))) {
				if (build)
					ereport(NOTICE, (errmsg("sift_col index \"%s\": track_changes column \"%s\" has no unique index of its own yet", RelationGetRelationName(index), name),
									 errdetail("Reads check the heap until the table has a UNIQUE or PRIMARY KEY constraint on the column alone, and a row written before that is not in the log, so the log stays incomplete after it."),
									 errhint("REINDEX INDEX %s gives it a baseline once the constraint exists.", sift_col_index_ref(index))));
				else
					ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("track_changes: column \"%s\" has no unique index of its own", name),
									errdetail("The index replaces the older entries of a key when the row is updated, which is exact only when no two live rows share the key."),
									errhint("Create a UNIQUE or PRIMARY KEY constraint on the column alone: not deferrable, not partial, not on an expression, not on several columns.")));
			}
		}
	);
}
SiftStatus sift_r3_rk_open_heap_check(void *index_p, SiftErrBuf *eb) {
	CF_TRY(eb,
		Relation index = (Relation) index_p;
		Relation heap = sift_col_open_heap_briefly(index, AccessShareLock, "check its track_changes column");
		SIFT_RS_CALL(NULL, (sift_rs_col_row_key_check_column(heap, index, pstrdup(sift_col_options_row_key(index)), false, &_sift_eb)));
		table_close(heap, NoLock);
	);
}
SiftStatus sift_r3_rk_set_auto_key(void *heap_p, void *index_p, int16 pk, const char **out_rk, SiftErrBuf *eb) {
	CF_TRY(eb,
		Relation heap = (Relation) heap_p, index = (Relation) index_p;
		sift_col_set_option(index, "track_changes", get_attname(RelationGetRelid(heap), pk, false));
		*out_rk = sift_col_options_row_key(index);
	);
}
SiftStatus sift_r3_rk_notice_minor_off(void *index_p, SiftErrBuf *eb) {
	CF_TRY(eb,
		Relation index = (Relation) index_p;
		ereport(NOTICE, (errmsg("sift_col index \"%s\" does not track changes: sift.col_format_minor is below 15", RelationGetRelationName(index)),
						 errhint("Raise sift.col_format_minor to 15 or more to track changes, or write WITH (track_changes = 'off').")));
		sift_col_set_option(index, "track_changes", "off");
	);
}
SiftStatus sift_r3_rk_add_point_tid(void *index_p, const char *rk, SiftErrBuf *eb) {
	CF_TRY(eb,
		Relation index = (Relation) index_p;
		const char *tid = sift_col_options_point_tid_columns(index);
		if (!sift_col_list_has(tid, rk)) {
			StringInfoData v;
			initStringInfo(&v);
			if (tid[0] == '\0' || strcmp(tid, "auto") == 0)
				appendStringInfo(&v, "auto: %s", rk);
			else if (strcmp(tid, "off") == 0)
				appendStringInfoString(&v, rk);
			else
				appendStringInfo(&v, "%s, %s", tid, rk);
			sift_col_set_option(index, "point_tid_columns", v.data);
		}
	);
}
SiftStatus sift_r3_rk_index_attno_in(void *index_p, int att, void *rel_p, int16 *out_att, SiftErrBuf *eb) {
	CF_TRY(eb,
		Relation index = (Relation) index_p, rel = (Relation) rel_p;
		Oid heapoid = index->rd_index->indrelid;
		AttrNumber hatt = index->rd_index->indkey.values[att - 1];
		*out_att = (RelationGetRelid(rel) == heapoid || hatt == 0) ? hatt : get_attnum(RelationGetRelid(rel), get_attname(heapoid, hatt, false));
	);
}
SiftStatus sift_r3_rk_row_key_attno(void *index_p, void *rel_p, int16 *out_att, SiftErrBuf *eb) {
	CF_TRY(eb, *out_att = sift_col_index_attno_in((Relation) index_p, sift_col_rel((Relation) index_p)->rowkey_attno, (Relation) rel_p));
}
static void r3_dead_share_xact_cb(XactEvent event, void *arg) {
	(void) event;
	(void) arg;
	sift_rs_dead_share_reset();
}
SiftStatus sift_r3_rk_register_dead_share_reset(SiftErrBuf *eb) {
	CF_TRY(eb,
		sift_xact_touch();
		sift_xact_callback(r3_dead_share_xact_cb, NULL);
	);
}
#define R3_DEAD_KEYS_CHUNK 8192
typedef struct R3DeadKeys {
	Relation index, heap, old_rel;
	Tuplestorestate *old_rows;
	CommandId cid;
	SubTransactionId sub;
	bool tombstone;
} R3DeadKeys;
static bool r3_own_entry(const SiftTombLog *log, uint64 key) {
	int n;
	const SiftTomb *e = sift_tomb_find(log, key, &n);
	for (int i = 0; i < n; i++)
		if (TransactionIdIsCurrentTransactionId(e[i].xid))
			return true;
	return false;
}
static bool r3_other_tracker(Relation index, Relation heap, AttrNumber hatt) {
	foreach_oid(oid, RelationGetIndexList(heap)) {
		if (oid == RelationGetRelid(index))
			continue;
		Relation other = sift_col_peer_open(oid);
		bool same = sift_index_ready(other) && sift_col_is_index(other) && sift_col_row_key_on(other) &&
			get_attnum(RelationGetRelid(heap), sift_col_options_row_key(other)) == hatt;
		sift_col_peer_close(other);
		if (same)
			return true;
	}
	return false;
}
static void r3_dead_keys_write(void *arg) {
	const R3DeadKeys *dk = arg;
	Relation index = dk->index, heap = dk->heap, old_rel = dk->old_rel;
	Tuplestorestate *old_rows = dk->old_rows;
	AttrNumber hatt = index->rd_index->indkey.values[sift_col_rel(index)->rowkey_attno - 1];
	AttrNumber oatt = sift_col_row_key_attno(index, old_rel);
	const bool journal = sift_conn_journal_on(index), write = dk->tombstone || journal;
	Oid uoid = write ? sift_col_row_key_unique(heap, hatt) : InvalidOid;
	SiftTombLog *log = NULL;
	SiftColDead *dead = NULL;
	if (!sift_col_row_key_notnull(heap, hatt) || (write && !OidIsValid(uoid))) {
		if ((log = sift_col_log(index)) != NULL && log->chan.flags != 0)
			sift_tomb_set_chan(index, log, &(SiftTombChan){0});
		return;
	}
	if (!write)
		return;
	if (dk->tombstone) {
		if ((log = sift_col_log(index)) == NULL) {
			sift_col_log_create(index);
			log = sift_col_log(index);
		}
		if (journal) {
			Oid typid = TupleDescAttr(RelationGetDescr(old_rel), oatt - 1)->atttypid;
			TupleTableSlot *old = MakeSingleTupleTableSlot(RelationGetDescr(old_rel), &TTSOpsMinimalTuple);
			SiftTomb *recs = palloc(R3_DEAD_KEYS_CHUNK * sizeof(SiftTomb));
			int n = 0;
			tuplestore_rescan(old_rows);
			while (tuplestore_gettupleslot(old_rows, true, false, old)) {
				bool isnull;
				Datum key = slot_getattr(old, oatt, &isnull);
				if (!isnull && sift_conn_record(index, typid, key, 0, &recs[n]) && ++n == R3_DEAD_KEYS_CHUNK) {
					sift_tomb_append_many(index, log, recs, n);
					n = 0;
				}
			}
			if (n > 0)
				sift_tomb_append_many(index, log, recs, n);
			pfree(recs);
			ExecDropSingleTupleTableSlot(old);
		}
		dead = sift_col_dead_begin(index, log, old_rel);
	}
	const uint64 *shared_keys = NULL;
	int nshared = 0;
	if (dead != NULL && sift_rs_dead_share_get(RelationGetRelid(heap), uoid, old_rows, dk->cid, dk->sub, &shared_keys, &nshared)) {
		for (int i = 0; i < nshared; i++)
			if (!r3_own_entry(log, shared_keys[i]))
				sift_col_dead_add(dead, shared_keys[i]);
		sift_col_dead_end(dead);
		return;
	}
	bool keep = dead != NULL && r3_other_tracker(index, heap, hatt);
	if (keep)
		SIFT_RS_CALL(NULL, (sift_rs_dead_share_begin(&_sift_eb)));
	Relation uidx = index_open(uoid, AccessShareLock);
	Oid intype = uidx->rd_opcintype[0], eq = get_opcode(get_opfamily_member(uidx->rd_opfamily[0], intype, intype, BTEqualStrategyNumber));
	Snapshot snap = SnapshotAny;
	SnapshotData dirty;
	InitDirtySnapshot(dirty);
	if (dead == NULL) {
		snap = RegisterSnapshot(GetLatestSnapshot());
		snap->curcid = dk->cid;
	}
	IndexScanDesc scan = sift_index_beginscan(heap, uidx, snap, 1);
	IndexFetchTableData *fetch = dead != NULL ? sift_table_index_fetch_begin(heap) : NULL;
	TupleTableSlot *old = MakeSingleTupleTableSlot(RelationGetDescr(old_rel), &TTSOpsMinimalTuple), *seen = table_slot_create(heap, NULL);
	MemoryContext chunk_cxt = AllocSetContextCreate(CurrentMemoryContext, "sift dead keys", ALLOCSET_DEFAULT_SIZES);
	bool more = true;
	tuplestore_rescan(old_rows);
	while (more) {
		ArrayBuildState *keys = NULL;
		int nkeys = 0;
		while (nkeys < R3_DEAD_KEYS_CHUNK) {
			bool isnull;
			Datum key;
			if (!(more = tuplestore_gettupleslot(old_rows, true, false, old)))
				break;
			if (dead != NULL)
				sift_col_dead_note_row(dead, old, oatt);
			key = slot_getattr(old, oatt, &isnull);
			if (isnull)
				continue;
			keys = accumArrayResult(keys, key, false, intype, chunk_cxt);
			nkeys++;
		}
		if (nkeys > 0) {
			ScanKeyData sk;
			Datum arr = makeArrayResult(keys, chunk_cxt);
			ScanKeyEntryInitialize(&sk, SK_SEARCHARRAY, 1, BTEqualStrategyNumber, intype, uidx->rd_indcollation[0], eq, arr);
			index_rescan(scan, &sk, 1, NULL, 0);
			if (dead == NULL) {
				Oid typid = TupleDescAttr(seen->tts_tupleDescriptor, hatt - 1)->atttypid;
				while (index_getnext_slot(scan, ForwardScanDirection, seen)) {
					bool ft;
					HeapTuple tup = ExecFetchSlotHeapTuple(seen, false, &ft);
					HeapTupleHeader hdr = tup->t_data;
					if (HeapTupleHeaderIsHotUpdated(hdr) && TransactionIdIsCurrentTransactionId(HeapTupleHeaderGetUpdateXid(hdr)) && HeapTupleHeaderGetCmax(hdr) == dk->cid) {
						SiftTomb rec;
						bool isnull;
						Datum key = slot_getattr(seen, hatt, &isnull);
						if (sift_conn_record(index, typid, key, SIFT_TOMB_KEY_WITNESS, &rec))
							sift_col_tomb_hold_rec(index, &rec);
					}
					if (ft)
						heap_freetuple(tup);
				}
				MemoryContextReset(chunk_cxt);
				continue;
			}
			for (ItemPointer t; (t = index_getnext_tid(scan, ForwardScanDirection)) != NULL;) {
				ItemPointerData tid = *t;
				bool again = false, all_dead;
				if (table_index_fetch_tuple(fetch, &tid, &dirty, seen, &again, &all_dead))
					continue;
				uint64 k = sift_key_from_tid(t);
				if (!r3_own_entry(log, k))
					sift_col_dead_add(dead, k);
				if (keep && !sift_rs_dead_share_push(k))
					keep = false;
			}
		}
		MemoryContextReset(chunk_cxt);
	}
	if (keep)
		sift_rs_dead_share_finish(true, RelationGetRelid(heap), uoid, old_rows, dk->cid, dk->sub);
	else if (dead != NULL)
		sift_rs_dead_share_reset();
	if (dead != NULL)
		sift_col_dead_end(dead);
	MemoryContextDelete(chunk_cxt);
	ExecDropSingleTupleTableSlot(seen);
	ExecDropSingleTupleTableSlot(old);
	if (fetch != NULL)
		table_index_fetch_end(fetch);
	index_endscan(scan);
	if (snap != SnapshotAny)
		UnregisterSnapshot(snap);
	index_close(uidx, NoLock);
}
SiftStatus sift_r3_rk_track_old_keys_exec(void *index, void *heap, void *old_rel, void *old_rows, bool tombstone, SiftErrBuf *eb) {
	CF_TRY(eb,
		R3DeadKeys dk = {(Relation) index, (Relation) heap, (Relation) old_rel, (Tuplestorestate *) old_rows, sift_col_stmt_cid(), GetCurrentSubTransactionId(), tombstone};
		sift_quarantine_run((Relation) index, SIFT_SKIP_WRITE, r3_dead_keys_write, &dk);
	);
}
bool sift_col_is_speculative(Relation heap, ItemPointer newtid) {
	CF_RET(NULL, bool, false, sift_rs_col_is_speculative(heap, ItemPointerGetBlockNumber(newtid), ItemPointerGetOffsetNumber(newtid),&_cf_o, &_sift_eb));
}
void sift_col_tombs_flush(void) { SIFT_RS_CALL(NULL, (sift_rs_col_tombs_flush(&_sift_eb))); }
void sift_col_tomb_hold_rec(Relation index, const SiftTomb *rec) { SIFT_RS_CALL(NULL, (sift_rs_col_tomb_hold_rec(index, rec, &_sift_eb))); }
void sift_col_tomb_hold_tid(Relation index, ItemPointer tid) { SIFT_RS_CALL(NULL, (sift_rs_col_tomb_hold_tid(index, ItemPointerGetBlockNumber(tid), ItemPointerGetOffsetNumber(tid), &_sift_eb))); }
void sift_col_supersede(Relation index, Relation heap, const Datum *values, const bool *isnull, ItemPointer newtid, bool speculative_stmt) {
	CF_CALL(NULL, sift_rs_col_supersede(index, heap, values, isnull, ItemPointerGetBlockNumber(newtid), ItemPointerGetOffsetNumber(newtid), speculative_stmt, &_sift_eb));
}
bool sift_col_row_key_on(Relation index) { return sift_rs_col_row_key_on(index); }
bool sift_col_track_on(Relation index) { return sift_rs_col_track_on(index); }
AttrNumber sift_col_unique_key_att(Oid index, bool *primary) {
	CF_RET(NULL, int16, 0, sift_rs_col_unique_key_att(index, primary,&_cf_o, &_sift_eb));
}
bool sift_col_row_key_notnull(Relation heap, AttrNumber att) {
	CF_RET(NULL, bool, false, sift_rs_col_row_key_notnull(heap, att,&_cf_o, &_sift_eb));
}
Oid sift_col_row_key_unique(Relation heap, AttrNumber att) {
	CF_RET(NULL, Oid, InvalidOid, sift_rs_col_row_key_unique(heap, att,&_cf_o, &_sift_eb));
}
Oid sift_col_primary_key(Relation heap, AttrNumber *pk) {
	CF_RET(NULL, Oid, InvalidOid, sift_rs_col_primary_key(heap, pk, &_cf_o, &_sift_eb));
}
Oid sift_col_repack_origin(Relation rel) {
	CF_RET(NULL, Oid, InvalidOid, sift_rs_col_repack_origin(rel,&_cf_o, &_sift_eb));
}
void sift_col_row_key_check(Relation index) { SIFT_RS_CALL(NULL, (sift_rs_col_row_key_check(index, &_sift_eb))); }
const char *sift_col_row_key_why(Relation heap, Relation index, AttrNumber *pk) { CF_RET(NULL, const char *, NULL, sift_rs_col_row_key_why(heap, index, pk,&_cf_o, &_sift_eb)); }
void sift_col_row_key_prepare(Relation heap, Relation index) { SIFT_RS_CALL(NULL, (sift_rs_col_row_key_prepare(heap, index, &_sift_eb))); }
AttrNumber sift_col_index_attno_in(Relation index, int att, Relation rel) {
	CF_RET(NULL, int16, 0, sift_rs_col_index_attno_in(index, att, rel,&_cf_o, &_sift_eb));
}
AttrNumber sift_col_row_key_attno(Relation index, Relation rel) {
	CF_RET(NULL, int16, 0, sift_rs_col_row_key_attno(index, rel,&_cf_o, &_sift_eb));
}
void sift_col_track_old_keys(Relation index, Relation heap, Relation old_rel, Tuplestorestate *old_rows, bool tombstone) {
	CF_CALL(NULL, sift_rs_col_track_old_keys(index, heap, old_rel, old_rows, tombstone, &_sift_eb));
}
