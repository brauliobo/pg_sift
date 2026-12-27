#pragma GCC diagnostic ignored "-Wmissing-prototypes"
#include "host_pg/col_f1_rs.h"
#include "core/sift_rs_ffi.h"
#include "catalog/pg_operator_d.h"
#include "storage/predicate.h"
#include "utils/relfilenumbermap.h"
#include "utils/rls.h"
#include "utils/tuplesort.h"
#include "agg/star/ffi.h"
#include "col/am/ffi.h"
#include "col/f1/ffi.h"
#include "col/f1/scan/int.h"
#include "col/f1/store_ops.h"
#include "col/ffi.h"
#include "core/maint/maint.h"
#include "core/ffi.h"
#include "core/shm/budget.h"
#include "core/shm/ffi.h"

#define ARENA_NAME "sift_col_wbuf_arena_4"
extern SiftStatus sift_rs_b3_rollup_counters_sql(FunctionCallInfo fcinfo, Datum *out, SiftErrBuf *eb);
extern SiftStatus sift_rs_b3_rollup_queue_sql(FunctionCallInfo fcinfo, SiftErrBuf *eb);
extern SiftStatus sift_rs_b3_arena_status_sql(FunctionCallInfo fcinfo, Datum *out, SiftErrBuf *eb);

SiftStatus sift_pg_f1_sort_datum_put(uint64 len, void *rec, void *ts, SiftErrBuf *err) {
	CF_TRY(err, bytea	   *d = palloc(VARHDRSZ + (Size) len);
	SET_VARSIZE(d, VARHDRSZ + (Size) len), memcpy(VARDATA(d), rec, (Size) len), tuplesort_putdatum(ts, PointerGetDatum(d), false), pfree(d));
}
SiftStatus sift_pg_f1_tuplesort_performsort(void *ts, SiftErrBuf *err) { CF_TRY(err, tuplesort_performsort(ts)); }
SiftStatus sift_pg_f1_tuplesort_getdatum(void *ts, uint64 *out_result, void **out_ptr, uint64 *out_value, SiftErrBuf *err) {
	CF_TRY(err, Datum		d;
	bool		isnull;
	if (tuplesort_getdatum(ts, true, true, &d, &isnull, NULL)) {
		bytea *rec = (bytea *) DatumGetPointer(d);
	Size		l = VARSIZE_ANY_EXHDR(rec);
	uint8	   *copy = palloc(Max(l, 1));
	*out_result = (memcpy(copy, VARDATA_ANY(rec), l), pfree(rec), (*out_ptr = copy, *out_value = l, 1));
	});
}
SiftStatus sift_pg_f1_tuplesort_rescan(void *ts, SiftErrBuf *err) { CF_TRY(err, tuplesort_rescan(ts)); }
SiftStatus sift_pg_f1_tuplesort_end(void *ts, SiftErrBuf *err) { CF_TRY(err, tuplesort_end(ts)); }
SiftStatus sift_pg_f1_cbatch_create(void *cx, void *schema, void **out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = (void *) sift_cbatch_create(cx, schema)); }
SiftStatus sift_pg_f1_cbatch_reset(void *ptr, uint64 sb, SiftErrBuf *err) { CF_TRY(err, sift_cbatch_reset(ptr, (uint32) sb)); }
SiftStatus sift_pg_f1_cbatch_add(void *ptr, void *row, SiftErrBuf *err) { CF_TRY(err, sift_cbatch_add(ptr, row)); }
SiftStatus sift_pg_f1_cbatch_mark_dead(void *ptr, void *keys, int64 num, SiftErrBuf *err) { CF_TRY(err, sift_cbatch_mark_dead(ptr, keys, (int) num)); }
SiftStatus sift_pg_f1_cache_commit(uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = sift_cache_commit()); }
SiftStatus sift_pg_f1_generation_context_create(void **out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = (void *) GenerationContextCreate(CurrentMemoryContext, "sift col write buffer records", 8192, 65536, 1048576)); }
SiftStatus sift_pg_f1_test_gate(SiftErrBuf *err) { CF_TRY(err, SIFT_TEST_GATE(sift_test_rebuild_gate, 11)); }
SiftStatus sift_pg_f1_check_pending_slots(void *idx, void *records, uint64 length, SiftErrBuf *err) {
	SiftStatus status; SIFT_HOST_TRY(err, status) {
#ifdef USE_ASSERT_CHECKING
		{
			Relation	heap = relation_open(((Relation) idx)->rd_index->indrelid, AccessShareLock);
			Buffer		buf = InvalidBuffer;
			for (const char *cur = records, *end = cur + (Size) length; cur < end;) {
				ItemPointerData tid;
				uint32		len;
				memcpy(&tid, cur, sizeof(tid)), memcpy(&len, cur + sizeof(tid), sizeof(len));
				len &= ~(0x80000000u | 0x40000000u);
				if (!BufferIsValid(buf) || BufferGetBlockNumber(buf) != ItemPointerGetBlockNumber(&tid)) {
					if (BufferIsValid(buf))
					UnlockReleaseBuffer(buf);
					buf = ReadBuffer(heap, ItemPointerGetBlockNumber(&tid));
					LockBuffer(buf, BUFFER_LOCK_SHARE);
				}
				Assert(ItemIdIsUsed(PageGetItemId(BufferGetPage(buf), ItemPointerGetOffsetNumber(&tid))));
				cur += sizeof(ItemPointerData) + sizeof(uint32) + len;
			}
			if (BufferIsValid(buf))
			UnlockReleaseBuffer(buf);
			relation_close(heap, NoLock);
		}
#endif
	}
	SIFT_HOST_CATCH();
	return status;
}
SiftStatus sift_pg_f1_relid_by_number(uint64 spc, uint64 relnum, uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = RelidByRelfilenumber((Oid) spc, (RelFileNumber) relnum)); }
SiftStatus sift_pg_f1_arena_relation(uint64 indexoid, uint64 relnum, uint64 *out_result, SiftErrBuf *err) {
	CF_TRY(err, HeapTuple	tup = SearchSysCache1(RELOID, ObjectIdGetDatum((Oid) indexoid));
	Form_pg_class cls = HeapTupleIsValid(tup) ? (Form_pg_class) GETSTRUCT(tup) : NULL;
	bool		open = cls && cls->relpersistence != RELPERSISTENCE_TEMP && cls->relfilenode == (RelFileNumber) relnum;
	Relation	index;
	if (HeapTupleIsValid(tup))
	ReleaseSysCache(tup);
	*out_result = (!open || !(index = try_relation_open((Oid) indexoid, AccessShareLock))) ? 0 : (index->rd_locator.relNumber != (RelFileNumber) relnum) ? (relation_close(index, AccessShareLock), 0) : (uint64) (uintptr_t) index);
}
SiftStatus sift_pg_f1_arena_try_open(uint64 indexoid, SiftErrBuf *err) {
	CF_TRY(err, Relation	index = try_relation_open((Oid) indexoid, RowExclusiveLock);
	if (index != NULL) {
		Oid			heapoid = index->rd_index->indrelid;
		if (ConditionalLockRelationOid(heapoid, RowExclusiveLock)) {
			sift_col_maint_after_seal(index);
			UnlockRelationOid(heapoid, RowExclusiveLock);
		}
		relation_close(index, RowExclusiveLock);
	});
}
SiftStatus sift_pg_f1_arena_failure(SiftErrBuf *err) {
	CF_TRY(err, char		why[200];
	strlcpy(why, sift_dsm_why(), sizeof(why));
	if (sift_shm_first(ARENA_NAME "_seg", why))
	ereport(LOG, (errmsg("sift: the pool of the write buffer references takes no more memory: %s", why))));
}
void sift_pg_f1_reltuples(void *rel, double *out_value) { *out_value = ((const Relation) rel)->rd_rel->reltuples; }
void sift_pg_f1_reader_attname(void *desc, int64 attno, void **out_result) { *out_result = (void *) NameStr(TupleDescAttr((TupleDesc) desc, (int) attno - 1)->attname); }
void sift_pg_f1_a_inval_counter(uint64 *out_result) { *out_result = SharedInvalidMessageCounter; }
void sift_pg_f1_agg_in_vec(void *ptr, int64 num, uint64 value) {
	SiftF1Src  *s = ptr;
	int			i = (int) num;
	s->vec[i] = sift_agg_in_vec(&s->in.col[i], s->data[i], s->valid[i], s->has_nan[i] ? s->nan[i] : NULL, (uint16) value, s->typlen[i], s->typbyval[i]);
}
void sift_pg_f1_es_snapshot(void *estate, void **out_ptr, void **out_ptr2) { *out_ptr = ((const EState *) estate)->es_query_cxt, *out_ptr2 = ((const EState *) estate)->es_snapshot; }
void sift_pg_f1_str_val(void *path, void **out_result) { *out_result = (void *) strVal(llast(path)); }
void sift_pg_f1_constvalue(void *c_ptr, uint64 *out_result) { *out_result = (uint64) ((const Const *) c_ptr)->constvalue; }
void sift_pg_f1_a_f1_idx_reader_ptr(void **out_result) { *out_result = (void *) (&sift_f1_idx_reader); }
void sift_pg_f1_a_f1_tbl_reader_ptr(void **out_result) { *out_result = (void *) (&sift_f1_tbl_reader); }
void sift_pg_f1_reader_col_rel(void *ptr, int64 attno, uint64 *out_result) { *out_result = (uint64) (int64) sift_col_rel(ptr)->first[(AttrNumber) attno]; }
void sift_pg_f1_ecxt_estate(void *ptr, void *econtext) {
	((struct SiftStoreQuals *) ptr)->estate = ((ExprContext *) econtext)->ecxt_estate;
}
void sift_pg_f1_estate(void *ptr2, uint64 *out_result, void **out_ptr, void **out_ptr3) {
	*out_ptr = ((const struct SiftStoreQuals *) ptr2)->clauses, *out_ptr3 = ((const struct SiftStoreQuals *) ptr2)->estate;
	*out_result = 0;
}
void sift_pg_f1_varattno(void *ptr, uint64 *out_result) { *out_result = ptr && IsA(ptr, Var) ? (uint64) (int64) ((const Var *) ptr)->varattno : 0; }
void sift_pg_f1_col_jitter(void) {
	SIFT_COL_JITTER();
}
void sift_pg_f1_bits_count(void *bits, uint64 nw, uint64 *out_result) { *out_result = sift_colk->bits_count(bits, (uint32) nw); }
void sift_pg_f1_bits_to_idx(void *bits, uint64 nw, uint64 base, void *idx, uint64 *out_result) { *out_result = sift_colk->bits_to_idx(bits, (uint32) nw, (uint32) base, idx); }
void sift_pg_f1_bits_to_flags(void *nulls, uint64 value, void *dst) { sift_colk->bits_to_flags(nulls, (uint32) value, dst); }
void sift_pg_f1_get_memory_chunk_context(void *ptr, void **out_result) { *out_result = (void *) GetMemoryChunkContext(ptr); }
void sift_pg_f1_reader_rd_locator(void *loc, void *src, uint64 *out_result, void **out_loc) {
	*out_loc = loc;
	*out_result = (*(RelFileLocator *) *out_loc = ((const SiftColSource *) src)->index->rd_locator, 0);
}
void sift_pg_f1_reader_parent(void *cx, void **out_result) { *out_result = (void *) ((MemoryContext) cx)->parent; }
void sift_pg_f1_sr_ahead(void *seg, void *ptr) { sift_sr_ahead(&((SiftColSegment *) seg)->sr, sift_rs_cursor_ahead, ptr, sift_cseg_units_len(seg)); }
void sift_pg_f1_dv_oldest(void *src, uint32 *out_result) { *out_result = ((const SiftTombLog *) src)->dv_oldest; }
void sift_pg_f1_reader_xmin(void *src, uint64 *out_result, int64 *out_num) { *out_result = (*out_num = ((const Snapshot) src)->snapshot_type, ((const Snapshot) src)->xmin); }
void sift_pg_f1_cgord_free_cap(bool is_str, uint64 *out_result) { *out_result = SIFT_CGORD_FREE_CAP(is_str); }
void sift_pg_f1_cgord_mem_cap(bool non_c_str, uint64 rows, uint64 *out_result) { *out_result = SIFT_CGORD_MEM_CAP(non_c_str, rows); }
void sift_pg_f1_write_buffer_limit(void *ptr, uint64 *out_result) { *out_result = (uint64) sift_col_options(ptr)->write_buffer_limit; }
void sift_pg_f1_relation_locator(void *loc, void *ptr, uint64 *out_result, void **out_loc) {
	*out_loc = loc;
	*out_result = (*(RelFileLocator *) *out_loc = ((Relation) ptr)->rd_locator, 0);
}
void sift_pg_f1_reltablespace(void *ptr, uint64 *out_result) { *out_result = ((Relation) ptr)->rd_rel->reltablespace; }
void sift_pg_f1_relation_needs_wal(void *ptr, uint64 *out_result) { *out_result = RelationNeedsWAL(((Relation) ptr)); }
void sift_pg_f1_relation_uses_local_buffers(void *ptr, uint64 *out_result) { *out_result = RelationUsesLocalBuffers(((Relation) ptr)); }
void sift_pg_f1_set_buffer_hint(void *ptr, void *ptr2) { sift_col_rel(ptr)->f1->hint = *(const SiftCWbufHint *) ptr2; }
void sift_pg_f1_lane_room(int64 buf, uint64 *out_result) { *out_result = SiftLaneRoom(BufferGetPage((Buffer) buf)); }
void sift_pg_f1_page_get_lsn(void *page, uint64 *out_result) { *out_result = PageGetLSN((Page) page); }
void sift_pg_f1_is_orclause(void *ptr, uint64 *out_result) { *out_result = ptr && is_orclause(ptr); }
void sift_pg_f1_args(void *ptr, void **out_result) { *out_result = (void *) ((const BoolExpr *) ptr)->args; }
SiftStatus sift_pg_f1_buffer_schema(void *index, void **schema, SiftErrBuf *err) { CF_TRY(err, *schema = (void *) sift_col_rel(index)->schema); }
void sift_pg_f1_collate_is_c(uint64 collid, uint64 *out_result) { *out_result = sift_collate_is_c((Oid) collid); }
PG_FUNCTION_INFO_V1(sift_col_rollup_refresh);
Datum sift_col_rollup_refresh(PG_FUNCTION_ARGS) {
	int			n = 0;
	CF_CALL(NULL, sift_rs_col_rollup_refresh(PG_GETARG_OID(0), &n, &_sift_eb));
	PG_RETURN_INT32(n);
}
PG_FUNCTION_INFO_V1(sift_col_rollup_counters);
Datum sift_col_rollup_counters(PG_FUNCTION_ARGS) {
	Datum		out = (Datum) 0;
	SIFT_RS_CALL(NULL, sift_rs_b3_rollup_counters_sql(fcinfo, &out, &_sift_eb));
	return out;
}
PG_FUNCTION_INFO_V1(sift_col_rollup_queue);
Datum sift_col_rollup_queue(PG_FUNCTION_ARGS) {
	SIFT_RS_CALL(NULL, sift_rs_b3_rollup_queue_sql(fcinfo, &_sift_eb));
	return (Datum) 0;
}
PG_FUNCTION_INFO_V1(sift_col_arena_status);
Datum sift_col_arena_status(PG_FUNCTION_ARGS) {
	Datum		out = (Datum) 0;
	SIFT_RS_CALL(NULL, sift_rs_b3_arena_status_sql(fcinfo, &out, &_sift_eb));
	return out;
}
