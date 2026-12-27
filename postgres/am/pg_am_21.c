#include "table/f1/ffi.h"
#include "datatype/timestamp.h"
#include "utils/timestamp.h"
#include "core/f1/page.h"
#include "core/ffi.h"
#include "executor/instrument.h"
#include "storage/buffile.h"
#include "postgres/ffi.h"
#include "core/span.h"
#include "catalog/pg_operator_d.h"
#include "storage/predicate.h"
#include "utils/relfilenumbermap.h"
#include "utils/rls.h"
#include "utils/tuplesort.h"
#include "agg/star/ffi.h"
#include "col/ffi.h"
#include "col/f1/ffi.h"
#include "core/runtime.h"
#include "core/pg.h"
#include "core/store/ops.h"

/*
 * host_pg/col_pg_prim.c - Shared thin PostgreSQL C-API leaf primitives for col & f1 Rust modules.
 */
SiftStatus sift_cpg_mcxt_create(MemoryContext parent, const char *name, bool small, MemoryContext *out, SiftErrBuf *err) {
	CF_TRY(err, *out = small ? AllocSetContextCreateInternal(parent ? parent : CurrentMemoryContext, name, ALLOCSET_SMALL_SIZES) : sift_mem_allocset_create(parent ? parent : CurrentMemoryContext, name));
}
Size sift_cpg_mcxt_mem_alloc(MemoryContext cx) { return MemoryContextMemAllocated(cx, false); }
SiftStatus sift_cpg_mem_assert(const char *tag, MemoryContext cx, Size budget, SiftErrBuf *err) {
	CF_TRY(err,
		SiftMemTracker mt;
		sift_mem_init_sub(&mt, tag, cx, false, budget);
		sift_mem_assert_within(&mt);
	); }
SiftStatus sift_cpg_ereport_msg(int elevel, const char *msg, const char *detail, const char *hint, SiftErrBuf *err) {
	CF_TRY(err, ereport(elevel, (errmsg("%s", msg), detail != NULL ? errdetail_internal("%s", detail) : 0, hint != NULL ? errhint("%s", hint) : 0)));
}
SiftStatus sift_cpg_store_new_gen(Relation index, uint64 *out, SiftErrBuf *err) { CF_TRY(err, *out = sift_store_new_gen(index)); }
SiftStatus sift_cpg_store_imm_extents(Relation index, const SiftSegEntry *e, int *next_out, SiftExtent **out, SiftErrBuf *err) { CF_TRY(err, *out = sift_store_immutable_extents(index, e, next_out)); }
SiftStatus sift_cpg_wt_release(SiftWriteTarget *wt, SiftExtent *rel, int nrel, SiftErrBuf *err) { CF_TRY(err, sift_wt_release(wt, rel, nrel)); }
int64 sift_cpg_shared_blks_read(void) { return pgBufferUsage.shared_blks_read; }
SiftStatus sift_cpg_palloc(MemoryContext cx, Size sz, bool zero, void **out, SiftErrBuf *err) {
	CF_TRY(err, *out = zero ? MemoryContextAllocZero(cx ? cx : CurrentMemoryContext, Max(sz, 1)) : MemoryContextAlloc(cx ? cx : CurrentMemoryContext, Max(sz, 1)));
}
SiftStatus sift_cpg_strinfo_init(StringInfo s, SiftErrBuf *err) { CF_TRY(err, initStringInfo(s)); }
SiftStatus sift_cpg_strinfo_enlarge(StringInfo s, int needed, SiftErrBuf *err) { CF_TRY(err, enlargeStringInfo(s, needed)); }
SiftStatus sift_cpg_buffile_create(bool interxact, BufFile **out, SiftErrBuf *err) { CF_TRY(err, *out = BufFileCreateTemp(interxact)); }
SiftStatus sift_cpg_buffile_close(BufFile *f, SiftErrBuf *err) {
	if (f == NULL)
		return SIFT_STATUS_OK;
	CF_TRY(err, BufFileClose(f));
}
void sift_cpg_buffile_tell(BufFile *f, int *fileno, int64 *off) {
	off_t o = 0;
	BufFileTell(f, fileno, &o);
	*off = (int64)o;
}
SiftStatus sift_cpg_buffile_seek(BufFile *f, int fileno, int64 off, int whence, int *rc_out, SiftErrBuf *err) { CF_TRY(err, *rc_out = BufFileSeek(f, fileno, (off_t)off, whence)); }
SiftStatus sift_cpg_buffile_read_exact(BufFile *f, void *dst, Size len, SiftErrBuf *err) { CF_TRY(err, BufFileReadExact(f, dst, len)); }
SiftStatus sift_cpg_buffile_read_maybe_eof(BufFile *f, void *dst, Size len, bool eof_ok, Size *got_out, SiftErrBuf *err) { CF_TRY(err, *got_out = BufFileReadMaybeEOF(f, dst, len, eof_ok)); }
typedef struct CpgDropCb {
	MemoryContextCallback cb;
	void *ptr;
	void (*drop_fn)(void *);
} CpgDropCb;
static void cpg_drop_tramp(void *arg) {
	CpgDropCb *d = (CpgDropCb *)arg;
	if (d->ptr != NULL) {
		void *p = d->ptr;
		d->ptr = NULL;
		d->drop_fn(p);
	}
}
SiftStatus sift_cpg_mcxt_register_drop(MemoryContext cx, void *ptr, void (*drop_fn)(void *), void **slot_out, SiftErrBuf *err) {
	CF_TRY(err,
		CpgDropCb *d = MemoryContextAlloc(cx ? cx : CurrentMemoryContext, sizeof(CpgDropCb));
		d->ptr = ptr;
		d->drop_fn = drop_fn;
		d->cb.func = cpg_drop_tramp;
		d->cb.arg = d;
		MemoryContextRegisterResetCallback(cx ? cx : CurrentMemoryContext, &d->cb);
		if (slot_out != NULL)
			*slot_out = d;
	); }
void sift_cpg_mcxt_disarm_drop(void *slot) {
	if (slot != NULL)
		((CpgDropCb *)slot)->ptr = NULL;
}
Oid sift_cpg_rel_oid(Relation rel) { return RelationGetRelid(rel); }
const char *sift_cpg_rel_name(Relation rel) { return RelationGetRelationName(rel); }
SiftStatus sift_cpg_check_interrupts(SiftErrBuf *err) { CF_TRY(err, CHECK_FOR_INTERRUPTS()); }
SiftStatus sift_cpg_lock_page(Relation rel, BlockNumber blk, LOCKMODE mode, SiftErrBuf *err) {
	CF_TRY(err, LockPage(rel, blk, mode));
}
SiftStatus sift_cpg_srf_init(FunctionCallInfo fcinfo, ReturnSetInfo **out, SiftErrBuf *err) {
	CF_TRY(err,
		InitMaterializedSRF(fcinfo, 0);
		*out = (ReturnSetInfo *)fcinfo->resultinfo;
	); }
SiftStatus sift_cpg_srf_put(ReturnSetInfo *rsi, const Datum *vals, const bool *nulls, SiftErrBuf *err) { CF_TRY(err, tuplestore_putvalues(rsi->setResult, rsi->setDesc, (Datum *)vals, (bool *)nulls)); }
SiftStatus sift_cpg_cstr_to_text(const char *s, int len, Datum *out, SiftErrBuf *err) { CF_TRY(err, *out = PointerGetDatum(cstring_to_text_with_len(s, len))); }
SiftStatus sift_cpg_tuple_form_datum(FunctionCallInfo fcinfo, const Datum *vals, const bool *nulls, Datum *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		TupleDesc td;
		SIFT_INVARIANT(get_call_result_type(fcinfo, NULL, &td) == TYPEFUNC_COMPOSITE, "return type must be a row type");
		*out = HeapTupleGetDatum(heap_form_tuple(td, (Datum *)vals, (bool *)nulls));
	); }
SiftStatus sift_cpg_tid_datum(uint32 blk, uint16 off, Datum *out, SiftErrBuf *err) {
	CF_TRY(err,
		ItemPointer tid = palloc(sizeof(ItemPointerData));
		ItemPointerSet(tid, blk, off);
		*out = ItemPointerGetDatum(tid);
	); }
SiftStatus sift_cpg_int4_array_datum(const int32 *vals, int n, Datum *out, SiftErrBuf *err) {
	CF_TRY(err,
		Datum *d = n > 0 ? palloc(n * sizeof(Datum)) : NULL;
		for (int i = 0; i < n; i++)
			d[i] = Int32GetDatum(vals[i]);
		*out = PointerGetDatum(construct_array_builtin(d, n, INT4OID));
		if (d != NULL)
			pfree(d);
	); }
Datum sift_cpg_f8_datum(double v) { return Float8GetDatum(v); }
bool sift_cpg_arg_isnull(FunctionCallInfo fcinfo, int i) { return PG_ARGISNULL(i); }
Oid sift_cpg_arg_oid(FunctionCallInfo fcinfo, int i) { return PG_GETARG_OID(i); }
int32 sift_cpg_arg_i32(FunctionCallInfo fcinfo, int i) { return PG_GETARG_INT32(i); }
int64 sift_cpg_arg_i64(FunctionCallInfo fcinfo, int i) { return PG_GETARG_INT64(i); }
bool sift_cpg_arg_bool(FunctionCallInfo fcinfo, int i) { return PG_GETARG_BOOL(i); }
double sift_cpg_arg_f64(FunctionCallInfo fcinfo, int i) { return PG_GETARG_FLOAT8(i); }
SiftStatus sift_cpg_arg_cstr(FunctionCallInfo fcinfo, int i, char **out, SiftErrBuf *err) { CF_TRY(err, *out = text_to_cstring(PG_GETARG_TEXT_PP(i))); }
SiftStatus sift_cpg_arg_text(FunctionCallInfo fcinfo, int i, const char **ptr_out, uint32 *len_out, SiftErrBuf *err) {
	CF_TRY(err,
		text *t = PG_GETARG_TEXT_PP(i);
		*ptr_out = VARDATA_ANY(t);
		*len_out = (uint32)VARSIZE_ANY_EXHDR(t);
	); }
SiftStatus sift_cpg_get_attname(Oid relid, AttrNumber att, char **out, SiftErrBuf *err) { CF_TRY(err, *out = get_attname(relid, att, false)); }
SiftStatus sift_cpg_rel_open(Oid oid, LOCKMODE mode, Relation *out, SiftErrBuf *err) {
	CF_TRY(err, *out = relation_open(oid, mode));
}
SiftStatus sift_cpg_table_open(Oid oid, LOCKMODE mode, Relation *out, SiftErrBuf *err) {
	CF_TRY(err, *out = table_open(oid, mode));
}
SiftStatus sift_cpg_index_open(Oid oid, LOCKMODE mode, Relation *out, SiftErrBuf *err) {
	CF_TRY(err, *out = index_open(oid, mode));
}
SiftStatus sift_cpg_rel_must_exist(Oid oid, Oid *out, SiftErrBuf *err) { CF_TRY(err, *out = sift_rel_must_exist(oid)); }
SiftStatus sift_cpg_col_open_index(Oid oid, LOCKMODE mode, Relation *out, SiftErrBuf *err) {
	CF_TRY(err, *out = sift_col_open_index(oid, mode));
}
Oid sift_cpg_rel_indrelid(Relation rel) { return rel->rd_index->indrelid; }
char sift_cpg_rel_kind(Relation rel) { return rel->rd_rel->relkind; }
SiftStatus sift_cpg_rel_nblocks(Relation rel, BlockNumber *out, SiftErrBuf *err) { CF_TRY(err, *out = RelationGetNumberOfBlocks(rel)); }
SiftStatus sift_cpg_maint_lock(Relation rel, bool wait, bool *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		bool got = sift_maint_lock(rel, wait);
		if (out)
			*out = got;
	); }
SiftStatus sift_cpg_maint_unlock(Relation rel, SiftErrBuf *err) { CF_TRY(err, sift_maint_unlock(rel)); }
SiftStatus sift_cpg_active_snap(Snapshot *out, SiftErrBuf *err) { CF_TRY(err, *out = GetActiveSnapshot()); }
SiftStatus sift_cpg_xact_snap(Snapshot *out, SiftErrBuf *err) { CF_TRY(err, *out = GetTransactionSnapshot()); }
SiftStatus sift_cpg_cur_xid(TransactionId *out, SiftErrBuf *err) { CF_TRY(err, *out = GetCurrentTransactionId()); }
SiftStatus sift_cpg_cur_cid(bool used, CommandId *out, SiftErrBuf *err) { CF_TRY(err, *out = GetCurrentCommandId(used)); }
SiftStatus sift_cpg_dir_read(Relation rel, SiftDirSnapshot **snap_out, SiftSegEntry **segs_out, int *nsegs_out, uint64 *ver_out, SiftMetaPageData **meta_out, SiftErrBuf *err) {
	CF_TRY(err,
		SiftDirSnapshot *s = sift_dir_read(rel);
		if (snap_out != NULL)
			*snap_out = s;
		if (segs_out != NULL)
			*segs_out = s->segs;
		if (nsegs_out != NULL)
			*nsegs_out = s->nsegs;
		if (ver_out != NULL)
			*ver_out = s->version;
		if (meta_out != NULL)
			*meta_out = &s->meta;
	); }
void sift_cpg_dir_free(SiftDirSnapshot *snap) {
	if (snap != NULL)
		sift_dir_free(snap);
}
SiftStatus sift_cpg_result_row(FunctionCallInfo fcinfo, const Datum *vals, const bool *nulls, Datum *out, SiftErrBuf *err) { CF_TRY(err, *out = sift_result_row(fcinfo, (Datum *)vals, (bool *)nulls)); }
TransactionId sift_cpg_arg_xid(FunctionCallInfo fcinfo, int i) { return PG_GETARG_TRANSACTIONID(i); }
void sift_cpg_arg_tid(FunctionCallInfo fcinfo, int i, uint32 *blk, uint16 *off) {
	ItemPointer tid = PG_GETARG_ITEMPOINTER(i);
	*blk = ItemPointerGetBlockNumber(tid);
	*off = ItemPointerGetOffsetNumber(tid);
}
Oid sift_cpg_arg_type(FunctionCallInfo fcinfo, int i) { return get_fn_expr_argtype(fcinfo->flinfo, i); }
int sift_cpg_nargs(FunctionCallInfo fcinfo) { return PG_NARGS(); }
void *sift_cpg_fn_extra(FunctionCallInfo fcinfo) { return fcinfo->flinfo->fn_extra; }
void sift_cpg_set_fn_extra(FunctionCallInfo fcinfo, void *p) { fcinfo->flinfo->fn_extra = p; }
MemoryContext sift_cpg_fn_mcxt(FunctionCallInfo fcinfo) { return fcinfo->flinfo->fn_mcxt; }
SiftStatus sift_cpg_arg_i64_array(FunctionCallInfo fcinfo, int i, Datum **vals_out, bool **nulls_out, int *n_out, SiftErrBuf *err) {
	CF_TRY(err, deconstruct_array(PG_GETARG_ARRAYTYPE_P(i), INT8OID, sizeof(int64), FLOAT8PASSBYVAL, TYPALIGN_DOUBLE, vals_out, nulls_out, n_out));
}
SiftStatus sift_cpg_int8_array_datum(const int64 *vals, int n, Datum *out, SiftErrBuf *err) {
	CF_TRY(err,
		Datum *d = n > 0 ? palloc(n * sizeof(Datum)) : NULL;
		for (int i = 0; i < n; i++)
			d[i] = Int64GetDatum(vals[i]);
		*out = PointerGetDatum(construct_array_builtin(d, n, INT8OID));
		if (d != NULL)
			pfree(d);
	); }
Oid sift_cpg_get_atttype(Oid relid, AttrNumber att) { return get_atttype(relid, att); }
AttrNumber sift_cpg_get_attnum(Oid relid, const char *name) { return get_attnum(relid, name); }
SiftStatus sift_cpg_slot_create(Relation heap, TupleTableSlot **out, SiftErrBuf *err) { CF_TRY(err, *out = table_slot_create(heap, NULL)); }
void sift_cpg_slot_drop(TupleTableSlot *slot) {
	if (slot != NULL)
		ExecDropSingleTupleTableSlot(slot);
}
Size sift_cpg_mem_budget(int kind, int npart, int div) { return sift_mem_budget_bytes((SiftBudgetClass)kind, npart, div); }
SiftStatus sift_cpg_wt_begin(Relation index, int mode, SiftWriteTarget **out, SiftErrBuf *err) { CF_TRY(err, *out = sift_wt_begin(index, (SiftWriteMode)mode)); }
void sift_cpg_wt_expect(SiftWriteTarget *wt, uint64 bytes) { sift_wt_expect(wt, bytes); }
SiftStatus sift_cpg_wt_finish(SiftWriteTarget *wt, SiftErrBuf *err) { CF_TRY(err, sift_wt_finish(wt)); }
SiftStatus sift_cpg_log_maint(Relation index, const char *what, TimestampTz start, int64 rows, int64 bytes, SiftErrBuf *err) { CF_TRY(err, sift_log_maint(index, what, start, rows, bytes)); }
int sift_cpg_xid_state(TransactionId xid) { return (int)sift_xid_state(xid); }
const SiftSegEntry *sift_cpg_tomb_find_seg(const SiftDirSnapshot *snap) { return sift_tomb_find_seg(snap); }
SiftStatus sift_cpg_tomb_append(Relation rel, SiftTombLog *log, uint64 key, TransactionId xid, CommandId cid, uint8 kind, uint16 flags, uint32 val, SiftErrBuf *err) {
	CF_TRY(err, sift_tomb_append(rel, log, key, xid, cid, kind, flags, val));
}
SiftStatus sift_cpg_tomb_set_chan(Relation rel, SiftTombLog *log, const SiftTombChan *ch, SiftErrBuf *err) { CF_TRY(err, sift_tomb_set_chan(rel, log, ch)); }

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
void sift_pg_f1_ecxt_estate(void *ptr, void *econtext) { ((struct SiftStoreQuals *) ptr)->estate = ((ExprContext *) econtext)->ecxt_estate; }
void sift_pg_f1_estate(void *ptr2, uint64 *out_result, void **out_ptr, void **out_ptr3) {
	*out_ptr = ((const struct SiftStoreQuals *) ptr2)->clauses, *out_ptr3 = ((const struct SiftStoreQuals *) ptr2)->estate;
	*out_result = 0;
}
void sift_pg_f1_varattno(void *ptr, uint64 *out_result) { *out_result = ptr && IsA(ptr, Var) ? (uint64) (int64) ((const Var *) ptr)->varattno : 0; }
void sift_pg_f1_col_jitter(void) { SIFT_COL_JITTER(); }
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
