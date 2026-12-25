/*
 * src/host_pg/f1_pg_amscan.c - PostgreSQL AM scan hooks for Format 1.
 */
#pragma GCC diagnostic ignored "-Wmissing-prototypes"
#include "host_pg/col_f1_rs.h"
#include "core/cachebudget.h"
#include "core/bounds.h"
#include "access/relscan.h"
#include "access/visibilitymap.h"
#include "catalog/pg_operator_d.h"
#include "pgstat.h"
#include "storage/buffile.h"
#include "utils/datum.h"
#include "utils/tuplesort.h"
#include "utils/uuid.h"
#include "col/f1/amscan/int.h"
#include "col/f1/amscan/ord_merge.h"
#include "col/f1/amscan/ord_merge_int.h"
#include "col/f1/scan/gmem.h"
#include "core/int_key.h"
extern SiftStatus sift_rs_ordm_open_from(SiftOrdMerge *prev, SiftColSource *src, int leaf, int rows, bool desc, bool nulls_first, uint32 collid, const SiftOrdBound *b, MemoryContext cxt, SiftOrdMerge **out, SiftErrBuf *err);
extern SiftStatus sift_rs_ordm_skip(SiftOrdMerge *g, uint32 k, uint32 *out, SiftErrBuf *err);
extern SiftStatus sift_rs_ordm_pend_str(SiftOrdMerge *g, const SiftOrdPend *p, uint32 *len, const char **out, SiftErrBuf *err);
#define R3D_CALL(expr) SIFT_RS_CALL(NULL, expr)
static uint64 gbuf_cb_oldest(void *ctx pg_attribute_unused()) { return sift_rs_gbuf_oldest(); }
static bool gbuf_cb_evict(void *ctx pg_attribute_unused()) {
	void	   *p = sift_rs_gbuf_evict_pick();
	if (p == NULL)
		return false;
	sift_cache_free(p);
	return true;
}
static const SiftCacheKind r3_gbuf_kind = {"agg_cursors", gbuf_cb_oldest, gbuf_cb_evict, NULL};
void r3_d_gbuf_register(void) { sift_cache_register(&r3_gbuf_kind); }
SiftStatus r3_d_ordm_register_release_try(MemoryContext cxt, SiftOrdMerge *g, SiftErrBuf *err) {
	CF_TRY(err,
		g->release.func = sift_rs_ordm_release;
		g->release.arg = g;
		MemoryContextRegisterResetCallback(cxt, &g->release);
	);
}
bool r3_d_noskip_enabled(void) {
#ifdef SIFT_TESTING
	return sift_test_col_gorder_noskip;
#else
	return false;
#endif
}
void r3_d_gdead_stat_add(uint64 delta) {
#ifdef SIFT_TESTING
	sift_col_gdead_stat[2] += delta;
#else
	(void) delta;
#endif
}
SiftStatus r3_d_cgord_str_order_try(const char *a, uint32 alen, const char *b, uint32 blen, uint32 collid, int *out, SiftErrBuf *err) { CF_TRY(err, *out = sift_cgord_str_order(a, alen, b, blen, collid)); }
static void ord_key_put(Oid type, char *dst, int64 key) {
	switch (type) {
	case INT2OID: {
		int16 x = (int16) key;
		memcpy(dst, &x, sizeof(x));
		break;
	}
		case INT4OID:
		case DATEOID: {
			int32 x = (int32) key;
			memcpy(dst, &x, sizeof(x));
			break;
		}
		default: memcpy(dst, &key, sizeof(key));
	}
}
SiftStatus r3_d_ord_tuples_pg_try(void *scan_p, bool pair, Oid *out_type, Oid *out_gtype, void **out_ktup, void **out_ntup, size_t *out_koff, size_t *out_goff, size_t *out_goffn, SiftErrBuf *err) {
	CF_TRY(err,
		IndexScanDesc scan = (IndexScanDesc) scan_p;
		TupleDesc	desc = scan->xs_itupdesc;
		Form_pg_attribute att = TupleDescAttr(desc, pair ? 1 : 0);
		Datum		vals[INDEX_MAX_KEYS] = {0};
		bool		nulls[INDEX_MAX_KEYS];
		int64		probe = INT64CONST(0x0102030405060708), gprobe = INT64CONST(0x1112131415161718);
		Oid			otype = att->atttypid;
		Datum		d = otype == INT2OID ? Int16GetDatum((int16) probe) : otype == INT4OID || otype == DATEOID ? Int32GetDatum((int32) probe) : Int64GetDatum(probe);
		IndexTuple	ktup, ntup, chk;
		memset(nulls, true, sizeof(nulls));
		*out_type = otype;
		if (pair) {
			Form_pg_attribute gatt = TupleDescAttr(desc, 0);
			Oid			gtype = gatt->atttypid;
			Size		goffn, goff, koff;
			*out_gtype = gtype;
			nulls[0] = false;
			vals[0] = gtype == INT2OID ? Int16GetDatum((int16) gprobe) : gtype == INT4OID || gtype == DATEOID ? Int32GetDatum((int32) gprobe) : Int64GetDatum(gprobe);
			ntup = index_form_tuple(desc, vals, nulls);
			goffn = IndexInfoFindDataOffset(ntup->t_info);
			nulls[1] = false;
			vals[1] = d;
			ktup = index_form_tuple(desc, vals, nulls);
			goff = IndexInfoFindDataOffset(ktup->t_info);
			koff = att_align_nominal(goff + gatt->attlen, att->attalign);
			chk = palloc(IndexTupleSize(ktup));
			memcpy(chk, ktup, IndexTupleSize(ktup));
			memset((char *) chk + goff, 0, koff - goff + att->attlen);
			ord_key_put(gtype, (char *) chk + goff, gprobe);
			ord_key_put(otype, (char *) chk + koff, probe);
			SIFT_INVARIANT(memcmp(chk, ktup, IndexTupleSize(ktup)) == 0, "the index tuple of an ordered pair scan has its values elsewhere");
			pfree(chk);
			*out_ktup = ktup;
			*out_ntup = ntup;
			*out_koff = koff;
			*out_goff = goff;
			*out_goffn = goffn;
		}
		else {
			Size		koff;
			ntup = index_form_tuple(desc, vals, nulls);
			nulls[0] = false;
			vals[0] = d;
			ktup = index_form_tuple(desc, vals, nulls);
			koff = IndexInfoFindDataOffset(ktup->t_info);
			chk = palloc(IndexTupleSize(ktup));
			memcpy(chk, ktup, IndexTupleSize(ktup));
			memset((char *) chk + koff, 0, att->attlen);
			ord_key_put(otype, (char *) chk + koff, probe);
			SIFT_INVARIANT(memcmp(chk, ktup, IndexTupleSize(ktup)) == 0, "the index tuple of an ordered scan has its first value elsewhere");
			pfree(chk);
			*out_ktup = ktup;
			*out_ntup = ntup;
			*out_koff = koff;
			*out_goff = 0;
			*out_goffn = 0;
		}
	);
}
SiftStatus r3_d_ord_open_heap_first_pg_try(void *scan_p, ColScanOpaque *so, SiftErrBuf *err) {
	CF_TRY(err,
		IndexScanDesc scan = (IndexScanDesc) scan_p;
		if (so->heap == NULL)
			so->heap = table_open(scan->indexRelation->rd_index->indrelid, AccessShareLock);
		if (so->first == NULL) {
			int			n = sift_col_rel(scan->indexRelation)->natts + 1;
			so->first = MemoryContextAlloc(so->cxt, n * sizeof(int));
			memcpy(so->first, sift_col_rel(scan->indexRelation)->first, n * sizeof(int));
		}
	);
}
void sift_f1_amscan_ensure_fetch(ColScanOpaque *so);
void
sift_f1_amscan_ensure_fetch(ColScanOpaque *so) {
	if (so->fetch == NULL) {
		MemoryContext old = MemoryContextSwitchTo(so->cxt);
		so->fetch = sift_table_index_fetch_begin(so->heap);
		so->slot = table_slot_create(so->heap, NULL);
		MemoryContextSwitchTo(old);
	}
}
SiftStatus r3_d_ord_heap_key_pg_try(void *scan_p, ColScanOpaque *so, bool pair, Oid otype, Oid gtype, int64 gcur, const ItemPointerData *tid, int64 *key, bool *isnull, bool *out, SiftErrBuf *err) {
	CF_TRY(err,
		IndexScanDesc scan = (IndexScanDesc) scan_p;
		ItemPointerData fetch_tid = *tid;
		bool		call_again = false, all_dead = false;
		AttrNumber *atts = scan->indexRelation->rd_index->indkey.values;
		sift_f1_amscan_ensure_fetch(so);
		if (!table_index_fetch_tuple(so->fetch, &fetch_tid, scan->xs_snapshot, so->slot, &call_again, &all_dead))
			*out = false;
		else {
			bool		ok = true;
			if (pair) {
				bool		gnull = false;
				Datum		gv = slot_getattr(so->slot, atts[0], &gnull);
				if (gnull || sift_int_key(gtype, gv) != gcur)
					ok = false;
			}
			if (ok) {
				Datum		v = slot_getattr(so->slot, atts[pair ? 1 : 0], isnull);
				*key = *isnull ? 0 : sift_int_key(otype, v);
			}
			*out = ok;
		}
	);
}
size_t r3_d_ord_work_mem_kb(void) { return (size_t) work_mem; }
void r3_d_ord_spill_visit(void) { sift_phase_visit(sift_resource_id(col_ordered_spill, ord_spill_visits, count)); }
SiftStatus r3_d_ord_sort_begin_pg_try(MemoryContext cxt, bool desc, bool pair, size_t mem_kb, void **sort_out, void **sput_out, void **sget_out, SiftErrBuf *err) {
	CF_TRY(err,
		TupleDesc	desc_t = CreateTemplateTupleDesc(3);
		AttrNumber	att[3] = {1, 2, 3};
		Oid			op = desc ? 413 : Int8LessOperator;
		Oid			ops[3] = {op, op, op}, coll[3] = {InvalidOid, InvalidOid, InvalidOid};
		bool		nf[3] = {desc, desc, desc};
		int			skip = pair ? 0 : 1;
		MemoryContext old = MemoryContextSwitchTo(cxt);
		for (int i = 1; i <= 3; i++)
			TupleDescInitEntry(desc_t, i, "c", INT8OID, -1, 0);
		sift_tupdesc_finalize(desc_t);
		*sput_out = MakeSingleTupleTableSlot(desc_t, &TTSOpsVirtual);
		*sget_out = MakeSingleTupleTableSlot(desc_t, &TTSOpsMinimalTuple);
		*sort_out = tuplesort_begin_heap(desc_t, 3 - skip, att + skip, ops + skip, coll + skip, nf + skip, (int) mem_kb, NULL, TUPLESORT_NONE);
		MemoryContextSwitchTo(old);
	);
}
SiftStatus r3_d_ord_sort_put_pg_try(void *sort, void *sput, int64 g, int64 k, bool knull, uint64 tid, SiftErrBuf *err) {
	CF_TRY(err,
		TupleTableSlot *slot = (TupleTableSlot *) sput;
		ExecClearTuple(slot);
		slot->tts_values[0] = Int64GetDatum(g);
		slot->tts_values[1] = Int64GetDatum(k);
		slot->tts_values[2] = Int64GetDatum((int64) tid);
		slot->tts_isnull[0] = false;
		slot->tts_isnull[1] = knull;
		slot->tts_isnull[2] = false;
		ExecStoreVirtualTuple(slot);
		tuplesort_puttupleslot((Tuplesortstate *) sort, slot);
	);
}
SiftStatus r3_d_ord_sort_perform_pg_try(void *sort, SiftErrBuf *err) { CF_TRY(err, tuplesort_performsort((Tuplesortstate *) sort)); }
SiftStatus r3_d_ord_sort_next_pg_try(void *sort, void *sget, int64 *g, int64 *k, bool *knull, ItemPointerData *tid, bool *out, SiftErrBuf *err) {
	CF_TRY(err,
		TupleTableSlot *slot = (TupleTableSlot *) sget;
		if (!tuplesort_gettupleslot((Tuplesortstate *) sort, true, false, slot, NULL))
			*out = false;
		else {
			uint64		t;
			slot_getallattrs(slot);
			*g = DatumGetInt64(slot->tts_values[0]);
			*knull = slot->tts_isnull[1];
			*k = *knull ? 0 : DatumGetInt64(slot->tts_values[1]);
			t = (uint64) DatumGetInt64(slot->tts_values[2]);
			ItemPointerSet(tid, (BlockNumber) (t >> 16), (OffsetNumber) (t & 0xFFFF));
			*out = true;
		}
	);
}
void r3_d_ord_sort_end_pg(void *sort, void *sput, void *sget) {
	tuplesort_end((Tuplesortstate *) sort);
	ExecDropSingleTupleTableSlot((TupleTableSlot *) sput);
	ExecDropSingleTupleTableSlot((TupleTableSlot *) sget);
}
SiftStatus r3_d_ord_pair_key_pg_try(void *scan_p, Oid gtype, bool *has_key, bool *is_null, int64 *only, SiftErrBuf *err) {
	CF_TRY(err,
		IndexScanDesc scan = (IndexScanDesc) scan_p;
		*has_key = scan->numberOfKeys > 0;
		*is_null = false;
		*only = 0;
		if (scan->numberOfKeys > 0) {
			const ScanKeyData *sk = &scan->keyData[0];
			SIFT_INVARIANT(scan->numberOfKeys == 1 && sk->sk_attno == 1 && sk->sk_strategy == BTEqualStrategyNumber && !(sk->sk_flags & ~SK_ISNULL), "an ordered pair scan with a condition that is not g = value");
			if (sk->sk_flags & SK_ISNULL)
				*is_null = true;
			else
				*only = sift_int_key(gtype, sk->sk_argument);
		}
	);
}
SiftStatus r3_d_ord_check_open_pg_try(void *scan_p, bool ordpair, SiftErrBuf *err) {
	CF_TRY(err,
		IndexScanDesc scan = (IndexScanDesc) scan_p;
		SIFT_INVARIANT((scan->numberOfKeys == 0 || (ordpair && scan->numberOfKeys == 1)) && sift_col_ordered_type(TupleDescAttr(scan->xs_itupdesc, 0)->atttypid), "an ordered scan with an index condition or a column it cannot order");
	);
}
void r3_d_ord_fill_pg(void *scan_p, void *ktup, void *ntup, Oid otype, Oid gtype, size_t koff, size_t goff, size_t goffn, bool pair, int64 g, int64 key, bool isnull, const ItemPointerData *tid) {
	IndexScanDesc scan = (IndexScanDesc) scan_p;
	IndexTuple	t = (IndexTuple) (isnull ? ntup : ktup);
	if (!isnull)
		ord_key_put(otype, (char *) t + koff, key);
	if (pair)
		ord_key_put(gtype, (char *) t + (isnull ? goffn : goff), g);
	t->t_tid = *tid;
	scan->xs_heaptid = *tid;
	scan->xs_itup = t;
	scan->xs_recheck = false;
}
bool r3_d_ord_want_itup(const void *scan_p) { return ((const IndexScanDesc) scan_p)->xs_want_itup; }
void *r3_d_ord_index_rel(const void *scan_p) { return ((const IndexScanDesc) scan_p)->indexRelation; }
void *r3_d_ord_snapshot(const void *scan_p) { return ((const IndexScanDesc) scan_p)->xs_snapshot; }
ColScanOpaque *r3_d_scan_opaque(const void *scan_p) { return (ColScanOpaque *) ((const IndexScanDesc) scan_p)->opaque; }
SiftStatus r3_d_ambeginscan_pg_try(void *index_p, int nkeys, int norderbys, void **out, SiftErrBuf *err) {
	CF_TRY(err,
		Relation	index = (Relation) index_p;
		IndexScanDesc scan = RelationGetIndexScan(index, nkeys, norderbys);
		ColScanOpaque *so = palloc0(sizeof(ColScanOpaque));
		so->hdr.ops = &sift_col_f1_ops;
		so->cxt = AllocSetContextCreate(CurrentMemoryContext, "sift_col scan", ALLOCSET_DEFAULT_SIZES);
		so->scx = AllocSetContextCreate(CurrentMemoryContext, "sift_col scan source", ALLOCSET_DEFAULT_SIZES);
		so->batch = AllocSetContextCreate(so->cxt, "sift_col scan batch", ALLOCSET_DEFAULT_SIZES);
		scan->opaque = so;
		scan->xs_itupdesc = RelationGetDescr(index);
		so->project = sift_col_ioss_take(index, &so->ordered, &so->ordpair, &so->want);
		*out = scan;
	);
}
void r3_d_fetch_end_pg(ColScanOpaque *so) {
	if (so->slot)
		ExecDropSingleTupleTableSlot(so->slot);
	if (so->fetch)
		table_index_fetch_end(so->fetch);
	so->slot = NULL;
	so->fetch = NULL;
}
void r3_d_amrescan_copy_keys(void *scan_p, const void *keys) {
	IndexScanDesc scan = (IndexScanDesc) scan_p;
	if (keys && scan->numberOfKeys > 0)
		memcpy(scan->keyData, keys, scan->numberOfKeys * sizeof(ScanKeyData));
}
SiftStatus r3_d_amendscan_finish_pg_try(void *scan_p, ColScanOpaque *so, int64 dirty_rows, SiftErrBuf *err) {
	CF_TRY(err,
		IndexScanDesc scan = (IndexScanDesc) scan_p;
		MemoryContext scx = so->scx;
		MemoryContext cxt = so->cxt;
		if (so->heap)
			table_close(so->heap, NoLock);
		MemoryContextDelete(scx);
		MemoryContextDelete(cxt);
		sift_col_maint_tick(RelationGetRelid(scan->indexRelation), dirty_rows);
	);
}
static SiftColSource *am_scan_source(ColScanOpaque *so, IndexScanDesc scan, uint32 flags, const SiftKeyRange *keys) {
	if (so->src != NULL && (so->sflags != flags || so->ssnap != scan->xs_snapshot || !sift_col_current(so->src) || !sift_col_covers(so->src, keys))) {
		sift_col_close(so->src);
		so->src = NULL;
		MemoryContextReset(so->scx);
	}
	if (so->src == NULL) {
		so->src = sift_col_open(so->heap, scan->indexRelation, scan->xs_snapshot, so->scx, flags, NULL, keys);
		so->sflags = flags;
		so->ssnap = scan->xs_snapshot;
	}
	return so->src;
}
SiftStatus r3_d_scan_begin_pg_try(void *scan_p, bool lazy, SiftErrBuf *err) {
	CF_TRY(err,
		IndexScanDesc scan = (IndexScanDesc) scan_p;
		ColScanOpaque *so = scan->opaque;
		MemoryContext old = MemoryContextSwitchTo(so->cxt);
		SiftColRel *r = sift_col_rel(scan->indexRelation); /* check-memory: allow no lock or catalog read before last use */
		ColKeys		keys;
		const SiftKey *tids;
		bool		sat, rowkey;
		int			wl = -1;
		so->first = palloc((r->natts + 1) * sizeof(int));
		memcpy(so->first, r->first, (r->natts + 1) * sizeof(int));
		so->natts = r->natts;
		rowkey = r->track;
		so->defs = palloc(r->meta.ncols * sizeof(SiftColDef));
		memcpy(so->defs, r->meta.cols, r->meta.ncols * sizeof(SiftColDef));
		so->preds = palloc(Max(scan->numberOfKeys, 1) * sizeof(SiftColPred));
		keys = (ColKeys) {.defs = so->defs, .ndefs = r->meta.ncols, .first = so->first, .idesc = RelationGetDescr(scan->indexRelation)};
		if (so->heap == NULL)
			so->heap = table_open(scan->indexRelation->rd_index->indrelid, AccessShareLock);
#ifdef SIFT_TESTING
		sift_col_test_inval(scan->indexRelation);
#endif
		sat = scan_preds(scan, &keys, so->preds);
		so->npreds = sat ? sift_col_preds_keep(so->preds, scan->numberOfKeys) : 0;
		for (int i = 0; !scan->xs_want_itup && i < so->npreds; i++)
			if (sift_col_wbuf_lookup_ok(&so->defs[so->preds[i].col], &so->preds[i]) && (wl < 0 || so->preds[i].nvals < so->preds[wl].nvals))
				wl = i;
		so->log = NULL;
#ifdef SIFT_TESTING
		if (!sift_test_no_log_hide)
#endif
		if (rowkey && scan->xs_snapshot != NULL && scan->xs_snapshot->snapshot_type == SNAPSHOT_MVCC) {
			SiftTombLog *log = sift_col_log(scan->indexRelation);
			if (log != NULL && !sift_tomb_empty(log) && !sift_col_track_own(log))
				so->log = log;
		}
		so->src = am_scan_source(so, scan,
								 SIFT_COLO_NOCHECKS | SIFT_COLO_POINTS | (wl >= 0 ? SIFT_COLO_NOWBUF : 0) |
								 (scan->xs_want_itup ? 0 : SIFT_COLO_POINT_TIDS | (lazy ? SIFT_COLO_POINT_LAZY : 0)),
								 sat && sift_col_key_range(scan->indexRelation, so->preds, so->npreds, &so->keys) ? &so->keys : NULL);
		if (sat) {
			ItemPointerData *wt = NULL;
			uint32		nw = 0;
			if (wl >= 0)
				wt = sift_col_wbuf_lookup(so->src, &so->preds[wl], so->cxt, &nw);
			sift_col_begin(so->src, so->preds, so->npreds, 0, PG_UINT32_MAX);
			if ((tids = sift_col_point_tids(so->src, &so->ndtids)) != NULL) {
				so->dtids = palloc(so->ndtids * sizeof(ItemPointerData));
				for (uint32 i = 0; i < so->ndtids; i++)
					sift_key_to_tid(tids[i], &so->dtids[i]);
				keys.recheck = true;
			}
			if (wt != NULL) {
				so->dtids = so->dtids ? repalloc(so->dtids, (so->ndtids + nw) * sizeof(ItemPointerData)) : palloc(nw * sizeof(ItemPointerData));
				memcpy(so->dtids + so->ndtids, wt, nw * sizeof(ItemPointerData));
				so->ndtids += nw;
				keys.recheck = true;
			}
			if (sift_col_point_lazy(so->src)) {
				so->ltids = palloc(COL_LAZY_MAX * sizeof(ItemPointerData));
				keys.recheck = true;
			}
		}
		else
			so->unsat = true;
		for (int i = 0; i < so->npreds; i++)
			keys.recheck |= so->defs[so->preds[i].col].type == SIFT_COLT_NUMERIC;
		so->recheck = keys.recheck;
		so->started = true;
		MemoryContextSwitchTo(old);
		pgstat_count_index_scan(scan->indexRelation);
		sift_col_scan_note(scan->indexRelation, so->src);
		sift_count_search(scan);
	);
}
SiftStatus r3_d_tomb_hides_pg_try(ColScanOpaque *so, void *snap, const ItemPointerData *tid, bool *out, SiftErrBuf *err) {
	CF_TRY(err,
		int			n = 0;
		const SiftTomb *e = sift_tomb_find(so->log, sift_key_from_tid((ItemPointer) tid), &n);
		bool		hides = false;
		for (int i = 0; i < n; i++)
			if (e[i].kind != SIFT_TOMB_LOCK && sift_tomb_verdict((Snapshot) snap, &e[i]) == SIFT_TOMB_DELETES) {
#ifdef SIFT_TESTING
				sift_test_col_log_hidden_count++;
#endif
				hides = true;
				break;
			}
		*out = hides;
	);
}
SiftStatus r3_d_tbm_add_tuples_try(void *tbm, const ItemPointerData *tids, int ntids, bool recheck, SiftErrBuf *err) {
	CF_TRY(err, tbm_add_tuples((TIDBitmap *) tbm, (ItemPointerData *) tids, ntids, recheck));
}
bool r3_d_returns_str_pg(const void *desc, int a, int nleaves, bool json) {
	Oid			t = TupleDescAttr((TupleDesc) desc, a - 1)->atttypid;
	return !json && nleaves == 1 && (t == TEXTOID || t == VARCHAROID || t == UUIDOID);
}
SiftStatus r3_d_amcanreturn_pg_try(void *index_p, int attno, bool *out, SiftErrBuf *err) {
	CF_TRY(err,
		Relation	index = (Relation) index_p;
		bool		res = false;
		if (!sift_index_known_out(index)) {
			SiftColRel *r = sift_col_rel(index); /* check-memory: allow no lock or catalog read before last use */
			const SiftColDef *d = &r->meta.cols[r->first[attno]];
			if (r->nleaves[attno] == 1 && !r->name[attno] && !sift_col_def_has_path(d) && !(d->flags & SIFT_COLD_LOSSY)) {
				switch (d->type) {
					case SIFT_COLT_INT2: case SIFT_COLT_INT4: case SIFT_COLT_INT8:
					case SIFT_COLT_BOOL: case SIFT_COLT_DATE: case SIFT_COLT_TIMESTAMP:
					case SIFT_COLT_TIMESTAMPTZ: case SIFT_COLT_FLOAT4: case SIFT_COLT_FLOAT8:
						res = true;
						break;
					case SIFT_COLT_NUMERIC:
						res = d->store == SIFT_COLS_INT;
						break;
					case SIFT_COLT_TEXT: case SIFT_COLT_UUID:
						res = r->ret[attno] && d->store == SIFT_COLS_STR;
						break;
					default: break;
				}
			}
		}
		*out = res;
	);
}
SiftStatus r3_d_errctx_run_bitmap_try(void *scan_p, void *tbm, int64 *out, SiftErrBuf *err) {
	return sift_rs_col_getbitmap_inner((IndexScanDesc) scan_p, (TIDBitmap *) tbm, out, err);
}
SiftStatus r3_d_errctx_run_tuple_try(void *scan_p, int dir, bool *out, SiftErrBuf *err) {
	return sift_rs_col_gettuple_inner((IndexScanDesc) scan_p, dir, out, err);
}
IndexScanDesc sift_col_ambeginscan(Relation i, int nk, int no) {
	IndexScanDesc r = NULL;
	R3D_CALL(sift_rs_col_ambeginscan(i, nk, no, &r, &_sift_eb));
	return r;
}
void sift_col_amrescan(IndexScanDesc s, ScanKey k, int nk, ScanKey o, int no) { R3D_CALL(sift_rs_col_amrescan(s, k, nk, o, no, &_sift_eb)); }
void sift_col_amendscan(IndexScanDesc s) { R3D_CALL(sift_rs_col_amendscan(s, &_sift_eb)); }
bool sift_col_amcanreturn(Relation i, int a) {
	bool r = false;
	R3D_CALL(sift_rs_col_amcanreturn(i, a, &r, &_sift_eb));
	return r;
}
void sift_col_ammarkpos(IndexScanDesc s) { R3D_CALL(sift_rs_col_ammarkpos(s, &_sift_eb)); }
void sift_col_amrestrpos(IndexScanDesc s) { R3D_CALL(sift_rs_col_amrestrpos(s, &_sift_eb)); }
int64 sift_col_amgetbitmap(IndexScanDesc s, TIDBitmap *t) {
	SiftErrCtx ctx;
	int64 r = 0;
	sift_errctx_push(&ctx, RelationGetRelid(s->indexRelation));
	R3D_CALL(sift_rs_col_amgetbitmap(s, t, &r, &_sift_eb));
	sift_errctx_pop(&ctx);
	return r;
}
bool sift_col_amgettuple(IndexScanDesc s, ScanDirection d) {
	SiftErrCtx ctx;
	bool r = false;
	sift_errctx_push(&ctx, RelationGetRelid(s->indexRelation));
	R3D_CALL(sift_rs_col_amgettuple(s, (int) d, &r, &_sift_eb));
	sift_errctx_pop(&ctx);
	return r;
}
