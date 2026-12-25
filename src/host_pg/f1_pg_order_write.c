#pragma GCC diagnostic ignored "-Wmissing-prototypes"
/*
 * src/host_pg/f1_pg_order_write.c - PostgreSQL order and segment-writer hooks for Format 1.
 */
#include "host_pg/col_f1_rs.h"
#include "catalog/pg_operator_d.h"
#include "utils/tuplesort.h"
#include "col/f1/build.h"
#include "col/f1/order/bound.h"
#include "col/f1/order/sort.h"
#include "col/f1/rowfile.h"
#include "col/f1/rowpack.h"
#include "core/spill_gate.h"
#include "col/f1/seg_write/int.h"
#ifdef SIFT_TESTING
int64		sift_test_cut_sort_rows = 0;
int64		sift_test_cut_sort_disk_kb = 0;
int64		sift_test_cut_sort_cut = 0;
int64		sift_test_cut_probes = 0;
bool		sift_test_col_loose_inputs = false;
bool		sift_test_col_merge_eager = false;
#endif
typedef struct SortKeys {
	int64		key[SIFT_COL_CUT_MAX + 1];
	bool		isnull[SIFT_COL_CUT_MAX + 1];
	uint32		ver[2];
} SortKeys;
typedef struct SortPgBundle {
	MemoryContext cx;
	int			nleaf;
	int			work_kb;
	AttrNumber	att[SIFT_COL_CUT_MAX + 1];
	TupleDesc	desc;
	Tuplesortstate *ts;
	TupleTableSlot *put;
	TupleTableSlot *get;
} SortPgBundle;
SiftStatus sift_r3_ord_add_scoped_rows(SiftColBatch *dst, const void *refs, Size stride, uint32 n, SiftErrBuf *err) {
	CF_TRY(err, sift_cbatch_add_scoped_rows(dst, (const SiftColRowRef *) refs, stride, n, -1, 0, NULL));
}
SiftStatus sift_r3_ord_colw_add(SiftColSegWriter *w, const SiftColBatch *b, SiftErrBuf *err) {
	CF_TRY(err, sift_colw_add(w, b));
}
SiftStatus sift_r3_ord_batch_add_from(SiftColBatch *dst, const SiftColBatch *src, uint32 r, SiftErrBuf *err) {
	CF_TRY(err, sift_cbatch_add_from(dst, src, r));
}
SiftStatus sift_r3_ord_first_unit(const OrderCtx *ctx, SiftColSegment *seg, const BoundKey *lo, uint32 *out, SiftErrBuf *err) {
	CF_TRY(err, *out = sift_colk_first_unit(ctx, seg, lo));
}
SiftStatus sift_r3_ord_unit_head(const OrderCtx *ctx, SiftColSegment *seg, uint32 u, BoundKey *bk, SiftErrBuf *err) {
	CF_TRY(err, sift_colk_unit_head(ctx, seg, u, bk));
}
SiftStatus sift_r3_ord_slice_bounds(const OrderCtx *ctx, SiftColSegment *const *seg, int nseg, uint64 *n_out, BoundKey **out, SiftErrBuf *err) {
	CF_TRY(err, *out = sift_colk_slice_bounds(ctx, seg, nseg, n_out));
}
SiftStatus sift_r3_ord_index_cut(Relation index, int *cut_out, int *ncut_out, SiftErrBuf *err) {
	CF_TRY(err,
		const SiftColRel *r = sift_col_rel(index); /* check-memory: allow no lock or catalog read before last use */
		*ncut_out = r->f1->ncut;
		memcpy(cut_out, r->f1->cut, (Size) r->f1->ncut * sizeof(int));
	);
}
static void
r3_ts_start(SortPgBundle *b) {
	MemoryContext old = MemoryContextSwitchTo(b->cx);
	Oid			ops[SIFT_COL_CUT_MAX + 1],
				coll[SIFT_COL_CUT_MAX + 1] = {InvalidOid};
	bool		nulls[SIFT_COL_CUT_MAX + 1] = {false};
	for (int i = 0; i <= b->nleaf; i++)
		ops[i] = Int8LessOperator;
	b->ts = tuplesort_begin_heap(b->desc, b->nleaf + 1, b->att, ops, coll, nulls, b->work_kb, NULL, TUPLESORT_NONE);
	MemoryContextSwitchTo(old);
}
SiftStatus
sift_r3_sort_pg_begin(MemoryContext cx, int nleaf, int work_kb, void **out, SiftErrBuf *err) {
	CF_TRY(err,
		SortPgBundle *b = MemoryContextAllocZero(cx, sizeof(SortPgBundle));
		TupleDesc	desc = CreateTemplateTupleDesc(nleaf + 2);
		for (int i = 0; i <= nleaf; i++) {
			TupleDescInitEntry(desc, i + 1, "k", INT8OID, -1, 0);
			b->att[i] = i + 1;
		}
		TupleDescInitEntry(desc, nleaf + 2, "row", BYTEAOID, -1, 0);
		sift_tupdesc_finalize(desc);
		b->cx = cx;
		b->nleaf = nleaf;
		b->work_kb = work_kb;
		b->desc = desc;
		b->put = MakeSingleTupleTableSlot(desc, &TTSOpsVirtual);
		b->get = MakeSingleTupleTableSlot(desc, &TTSOpsMinimalTuple);
		r3_ts_start(b);
		*out = b;
	);
}
SiftStatus sift_r3_sort_pg_ts_begin(void *pg_ts, SiftErrBuf *err) {
	CF_TRY(err, r3_ts_start((SortPgBundle *) pg_ts));
}
SiftStatus
sift_r3_sort_pg_ts_end(void *pg_ts, bool count_stats, SiftErrBuf *err) {
	SiftStatus	st;
	SortPgBundle *b = pg_ts;
	SIFT_HOST_TRY(err, st) {
		if (b->ts != NULL) {
#ifdef SIFT_TESTING
			if (count_stats) {
				TuplesortInstrumentation stats;
				tuplesort_get_stats(b->ts, &stats);
				if (stats.spaceType == SORT_SPACE_TYPE_DISK)
					sift_test_cut_sort_disk_kb += stats.spaceUsed;
			}
#else
			(void) count_stats;
#endif
			tuplesort_end(b->ts);
			b->ts = NULL;
		}
	}
	SIFT_HOST_CATCH();
	return st;
}
static void
r3_pack_row(const SiftColSchema *schema, const SiftColRow *row, const SortKeys *k, StringInfo buf) {
	resetStringInfo(buf);
	appendStringInfoSpaces(buf, VARHDRSZ);
	appendBinaryStringInfo(buf, (const char *) k->ver, sizeof(k->ver));
	sift_colrow_pack(buf, schema, row);
	SET_VARSIZE(buf->data, buf->len);
}
SiftStatus
sift_r3_sort_pg_put_tuple(void *pg_ts, const SiftColSchema *schema, const SiftColRow *row, const SortKeys *k, StringInfo buf, SiftErrBuf *err) {
	SiftStatus	st;
	SortPgBundle *b = pg_ts;
	SIFT_HOST_TRY(err, st) {
		ExecClearTuple(b->put);
		for (int i = 0; i <= b->nleaf; i++) {
			b->put->tts_isnull[i] = k->isnull[i];
			b->put->tts_values[i] = Int64GetDatum(k->key[i]);
		}
		r3_pack_row(schema, row, k, buf);
		b->put->tts_isnull[b->nleaf + 1] = false;
		b->put->tts_values[b->nleaf + 1] = PointerGetDatum(buf->data);
		ExecStoreVirtualTuple(b->put);
		tuplesort_puttupleslot(b->ts, b->put);
	}
	SIFT_HOST_CATCH();
	return st;
}
SiftStatus
sift_r3_sort_pg_pack_len(const SiftColSchema *schema, const SiftColRow *row, const SortKeys *k, StringInfo buf, uint32 *len_out, SiftErrBuf *err) {
	CF_TRY(err,
		r3_pack_row(schema, row, k, buf);
		*len_out = (uint32) buf->len;
	);
}
SiftStatus
sift_r3_sort_pg_perform(void *pg_ts, uint64 rows, SiftErrBuf *err) {
	SiftStatus	st;
	SortPgBundle *b = pg_ts;
	SIFT_HOST_TRY(err, st) {
		tuplesort_performsort(b->ts);
		if (rows > 0) {
#ifdef SIFT_TESTING
			TuplesortInstrumentation stats;
			tuplesort_get_stats(b->ts, &stats);
			sift_test_cut_sort_rows += rows;
			if (stats.spaceType == SORT_SPACE_TYPE_DISK) {
				sift_test_cut_sort_disk_kb += stats.spaceUsed;
				SIFT_SPILL_GATE(SIFT_TEST_PHASE_COL_SORT_SPILL);
			}
#endif
			elog(DEBUG1, "sift_col merge: %llu rows sorted", (unsigned long long) rows);
		}
	}
	SIFT_HOST_CATCH();
	return st;
}
SiftStatus
sift_r3_sort_pg_next(void *pg_ts, const SiftColSchema *schema, MemoryContext rcx, SiftColRow *in_row, SiftColBatch *b, bool *got_out, SiftErrBuf *err) {
	SiftStatus	st;
	SortPgBundle *pg = pg_ts;
	SIFT_HOST_TRY(err, st) {
		if (pg->ts == NULL || !tuplesort_gettupleslot(pg->ts, true, false, pg->get, NULL)) {
			*got_out = false;
		}
		else {
			bool		isnull;
			bytea	   *p = DatumGetByteaPP(slot_getattr(pg->get, pg->nleaf + 2, &isnull));
			const char *q = VARDATA_ANY(p);
			uint32		ver[2];
			MemoryContext old;
			memcpy(ver, q, sizeof(ver));
			old = MemoryContextSwitchTo(rcx);
			(void) sift_colrow_unpack(q + sizeof(ver), schema, in_row);
			MemoryContextSwitchTo(old);
			sift_cbatch_add_ver(b, in_row, ver[0], ver[1]);
			MemoryContextReset(rcx);
			*got_out = true;
		}
	}
	SIFT_HOST_CATCH();
	return st;
}
SiftStatus
sift_r3_sort_pg_drop(void *pg_ts, SiftErrBuf *err) {
	SiftStatus	st;
	SortPgBundle *pg = pg_ts;
	SIFT_HOST_TRY(err, st) {
		ExecDropSingleTupleTableSlot(pg->put);
		ExecDropSingleTupleTableSlot(pg->get);
	}
	SIFT_HOST_CATCH();
	return st;
}
SiftStatus
sift_r3_sort_spill_gate(uint64 rows, int nranges, SiftErrBuf *err) {
	CF_TRY(err,
		SIFT_SPILL_GATE(SIFT_TEST_PHASE_COL_SORT_SPILL);
		elog(DEBUG1, "sift_col merge: %llu rows in %d key ranges", (unsigned long long) rows, nranges);
	);
}
void
sift_r3_sort_read_keys(const SiftColSchema *schema, const int *leaf, int nleaf, const SiftColRow *row, SortKeys *k) {
	(void) schema;
	for (int i = 0; i < nleaf; i++) {
		const SiftColValue *v = &row->val[leaf[i]];
		k->isnull[i] = v->isnull || v->overflow;
		k->key[i] = k->isnull[i] ? 0 : v->v.i;
	}
	k->isnull[nleaf] = false;
	k->key[nleaf] = (int64) sift_key_from_tid((ItemPointer) &row->tid);
}
SiftStatus
sift_r3_sort_row_init(MemoryContext cx, int ncols, SiftColRow *row, SiftErrBuf *err) {
	CF_TRY(err,
		row->val = MemoryContextAllocZero(cx, (Size) ncols * sizeof(SiftColValue));
		row->elem = MemoryContextAllocZero(cx, (Size) (ncols + 1) * sizeof(SiftColValue *));
	);
}
void
sift_r3_sort_row_scope_patch(const SiftColSchema *schema, SiftColRow *row, int scope_leaf, int64 key, const bool *kept) {
	for (int id = 0; id < schema->ncols; id++) {
		if (schema->cols[id].parent >= 0)
			continue;
		if (id == scope_leaf) {
			memset(&row->val[id], 0, sizeof(SiftColValue));
			row->val[id].tag = SIFT_COLTAG_UNKNOWN;
			row->val[id].v.i = key;
		}
		else if (kept != NULL && !kept[id] && schema->cols[id].kind != SIFT_COLK_GROUP && schema->cols[id].store != SIFT_COLS_VAR) {
			memset(&row->val[id], 0, sizeof(SiftColValue));
			row->val[id].tag = SIFT_COLTAG_UNKNOWN;
			row->val[id].isnull = true;
		}
	}
}
int sift_colk_write(SiftColSegWriter *w, SiftColBatch *const *in, int nin, const SiftColSchema *schema, const int *leaf, int nleaf, uint32 unit_rows, MemoryContext cx, uint32 unit_base) {
	CF_RET(NULL, int, 0, sift_rs_colk_write(w, in, nin, schema, leaf, nleaf, unit_rows, cx, unit_base,&_cf_o, &_sift_eb));
}
bool sift_colk_recorded(Relation index, const SiftSegEntry *sel, int n) {
	CF_RET(index, bool, false, sift_rs_colk_recorded(index, sel, n,&_cf_o, &_sift_eb));
}
SiftStatus
sift_r3_mcxt_create(MemoryContext parent, const char *name, bool small, MemoryContext *out, SiftErrBuf *err) {
	SiftStatus	st;
	if (small)
		return sift_host_pg_mcxt_create_small(parent, name, out, err);
	SIFT_HOST_TRY(err, st) {
		*out = AllocSetContextCreateInternal(parent, name, ALLOCSET_DEFAULT_SIZES);
	}
	SIFT_HOST_CATCH();
	return st;
}
SiftStatus
sift_r3_own(MemoryContext cx, void *ptr, void (*drop_fn)(void *), SiftErrBuf *err) {
	CF_TRY(err, (void) sift_rs_own(cx, ptr, drop_fn));
}
SiftStatus
sift_r3_si_init(MemoryContext cx, StringInfo si, SiftErrBuf *err) {
	CF_TRY(err,
		MemoryContext old = MemoryContextSwitchTo(cx);
		initStringInfo(si);
		MemoryContextSwitchTo(old);
	);
}
SiftStatus
sift_r3_mem_init_sub(SiftMemTracker *t, const char *name, MemoryContext cx, Size budget, SiftErrBuf *err) {
	CF_TRY(err, sift_mem_init_sub(t, name, cx, false, budget));
}
SiftStatus
sift_r3_mem_rebase(SiftMemTracker *t, SiftErrBuf *err) {
	CF_TRY(err, sift_mem_rebase(t));
}
int
sift_r3_mem_pressure(SiftMemTracker *t, bool exact) {
	return (int) sift_mem_pressure(t, exact);
}
SiftStatus
sift_r3_mem_assert_within(SiftMemTracker *t, SiftErrBuf *err) {
	CF_TRY(err, sift_mem_assert_within(t));
}
SiftStatus
sift_r3_sw_begin(SiftWriteTarget *wt, uint64 gen, SiftStreamWriter **out, SiftErrBuf *err) {
	CF_TRY(err, *out = sift_sw_begin(wt, gen));
}
SiftStatus
sift_r3_sw_write(SiftStreamWriter *sw, const void *data, Size len, SiftErrBuf *err) {
	CF_TRY(err, sift_sw_write(sw, data, len));
}
SiftStatus
sift_r3_sw_write_file(SiftStreamWriter *sw, BufFile *file, uint64 len, SiftErrBuf *err) {
	CF_TRY(err, sift_sw_write_file(sw, file, len));
}
SiftStatus
sift_r3_sw_finish(SiftStreamWriter *sw, int *n_out, SiftExtent **ext_out, SiftErrBuf *err) {
	CF_TRY(err, *ext_out = sift_sw_finish(sw, n_out));
}
SiftStatus
sift_r3_live_write(SiftWriteTarget *wt, uint64 gen, uint32 nsb_span, uint64 rows, BlockNumber *first_out, uint32 *npages_out, SiftErrBuf *err) {
	CF_TRY(err, sift_live_write(wt, gen, nsb_span, rows, first_out, npages_out));
}
SiftStatus
sift_r3_wt_write_seghdr(SiftWriteTarget *wt, const SiftSegHeaderData *h, const SiftExtent *ext, uint32 n, const void *extra, uint32 extralen, BlockNumber *blk_out, SiftErrBuf *err) {
	CF_TRY(err, *blk_out = sift_wt_write_seghdr(wt, h, ext, n, extra, extralen));
}
SiftStatus
sift_r3_fill_batch(SiftColFill *fill, SiftColBatch *batch, SiftErrBuf *err) {
	CF_TRY(err, fill->batch(fill, batch));
}
SiftStatus
sift_r3_fill_stamp(const SiftColFill *fill, int idx, SiftConnStamp *out, SiftErrBuf *err) {
	CF_TRY(err, *out = fill->stamp(fill, idx));
}
SiftStatus
sift_r3_fill_scope_journals(const SiftColFill *fill, int scope, int *out, SiftErrBuf *err) {
	CF_TRY(err, *out = fill->scope_journals(fill, scope));
}
SiftStatus
sift_r3_fill_scope_stamp(const SiftColFill *fill, int scope, int journal, SiftConnStamp *out, SiftErrBuf *err) {
	CF_TRY(err, *out = fill->scope_stamp(fill, scope, journal));
}
SiftStatus
sift_r3_first_unit_cb(SiftColFirstUnitFn fn, void *arg, const SiftColBatch *batch, SiftErrBuf *err) {
	CF_TRY(err, fn(arg, batch));
}
SiftColSegWriter *sift_colw_begin(SiftWriteTarget *wt, uint64 gen, const SiftColSchema *schema, const SiftCcPolicy *pol, int format, MemoryContext parent, Size budget) { CF_RET(NULL, SiftColSegWriter *, NULL, sift_rs_colw_begin(wt, gen, schema, pol, format, parent, budget,&_cf_o, &_sift_eb)); }
void sift_colw_set_preagg(SiftColSegWriter *w, const SiftCPaggSpec *spec) { CF_CALL(NULL, sift_rs_colw_set_preagg(w, spec, &_sift_eb)); }
void sift_colw_set_keyed(SiftColSegWriter *w, uint32 aim_rows, const int *cut, int ncut) { CF_CALL(NULL, sift_rs_colw_set_keyed(w, aim_rows, cut, ncut, &_sift_eb)); }
void sift_colw_set_fill(SiftColSegWriter *w, SiftColFill *fill) { CF_CALL(NULL, sift_rs_colw_set_fill(w, fill, &_sift_eb)); }
void sift_colw_add(SiftColSegWriter *w, const SiftColBatch *b) { CF_CALL(NULL, sift_rs_colw_add(w, b, &_sift_eb)); }
void sift_colw_finish(SiftColSegWriter *w, SiftSegEntry *entry) { CF_CALL(NULL, sift_rs_colw_finish(w, entry, &_sift_eb)); }
