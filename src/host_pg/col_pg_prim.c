/*
 * host_pg/col_pg_prim.c - Shared thin PostgreSQL C-API leaf primitives for col & f1 Rust modules.
 */
#pragma GCC diagnostic ignored "-Wmissing-prototypes"
#include "host_pg/col_f1_rs.h"
#include "datatype/timestamp.h"
#include "utils/timestamp.h"
#include "core/f1/store/store.h"
#include "core/maint/maint.h"
#include "executor/instrument.h"
#include "storage/buffile.h"
SiftStatus sift_cpg_mcxt_create(MemoryContext parent, const char *name, bool small, MemoryContext *out, SiftErrBuf *err) {
	CF_TRY(err, *out = small ? AllocSetContextCreateInternal(parent ? parent : CurrentMemoryContext, name, ALLOCSET_SMALL_SIZES) : sift_mem_allocset_create(parent ? parent : CurrentMemoryContext, name));
}
MemoryContext sift_cpg_mcxt_switch(MemoryContext cx) {
	return MemoryContextSwitchTo(cx);
}
MemoryContext sift_cpg_mcxt_current(void) {
	return CurrentMemoryContext;
}
Size sift_cpg_mcxt_mem_alloc(MemoryContext cx) {
	return MemoryContextMemAllocated(cx, false);
}
Size sift_cpg_mcxt_mem_alloc_rec(MemoryContext cx, bool recurse) {
	return MemoryContextMemAllocated(cx, recurse);
}
SiftStatus sift_cpg_mem_assert(const char *tag, MemoryContext cx, Size budget, SiftErrBuf *err) {
	CF_TRY(err,
		SiftMemTracker mt;
		sift_mem_init_sub(&mt, tag, cx, false, budget);
		sift_mem_assert_within(&mt);
	);
}
SiftStatus sift_cpg_ereport_msg(int elevel, const char *msg, const char *detail, const char *hint, SiftErrBuf *err) {
	CF_TRY(err, ereport(elevel, (errmsg("%s", msg), detail != NULL ? errdetail_internal("%s", detail) : 0, hint != NULL ? errhint("%s", hint) : 0)));
}
SiftStatus sift_cpg_store_new_gen(Relation index, uint64 *out, SiftErrBuf *err) {
	CF_TRY(err, *out = sift_store_new_gen(index));
}
SiftStatus sift_cpg_store_imm_extents(Relation index, const SiftSegEntry *e, int *next_out, SiftExtent **out, SiftErrBuf *err) {
	CF_TRY(err, *out = sift_store_immutable_extents(index, e, next_out));
}
SiftStatus sift_cpg_wt_release(SiftWriteTarget *wt, SiftExtent *rel, int nrel, SiftErrBuf *err) {
	CF_TRY(err, sift_wt_release(wt, rel, nrel));
}
int64 sift_cpg_shared_blks_read(void) {
	return pgBufferUsage.shared_blks_read;
}
SiftStatus sift_cpg_palloc(MemoryContext cx, Size sz, bool zero, void **out, SiftErrBuf *err) {
	CF_TRY(err, *out = zero ? MemoryContextAllocZero(cx ? cx : CurrentMemoryContext, Max(sz, 1)) : MemoryContextAlloc(cx ? cx : CurrentMemoryContext, Max(sz, 1)));
}
void sift_cpg_pfree(void *p) {
	if (p != NULL)
		pfree(p);
}
SiftStatus sift_cpg_strinfo_init(StringInfo s, SiftErrBuf *err) {
	CF_TRY(err, initStringInfo(s));
}
SiftStatus sift_cpg_strinfo_enlarge(StringInfo s, int needed, SiftErrBuf *err) {
	CF_TRY(err, enlargeStringInfo(s, needed));
}
SiftStatus sift_cpg_buffile_create(bool interxact, BufFile **out, SiftErrBuf *err) {
	CF_TRY(err, *out = BufFileCreateTemp(interxact));
}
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
SiftStatus sift_cpg_buffile_seek(BufFile *f, int fileno, int64 off, int whence, int *rc_out, SiftErrBuf *err) {
	CF_TRY(err, *rc_out = BufFileSeek(f, fileno, (off_t)off, whence));
}
SiftStatus sift_cpg_buffile_read_exact(BufFile *f, void *dst, Size len, SiftErrBuf *err) {
	CF_TRY(err, BufFileReadExact(f, dst, len));
}
SiftStatus sift_cpg_buffile_read_maybe_eof(BufFile *f, void *dst, Size len, bool eof_ok, Size *got_out, SiftErrBuf *err) {
	CF_TRY(err, *got_out = BufFileReadMaybeEOF(f, dst, len, eof_ok));
}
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
	);
}
void sift_cpg_mcxt_disarm_drop(void *slot) {
	if (slot != NULL)
		((CpgDropCb *)slot)->ptr = NULL;
}
Oid sift_cpg_rel_oid(Relation rel) {
	return RelationGetRelid(rel);
}
const char *sift_cpg_rel_name(Relation rel) {
	return RelationGetRelationName(rel);
}
SiftStatus sift_cpg_check_interrupts(SiftErrBuf *err) {
	CF_TRY(err, CHECK_FOR_INTERRUPTS());
}
SiftStatus sift_cpg_lock_page(Relation rel, BlockNumber blk, LOCKMODE mode, SiftErrBuf *err) {
	CF_TRY(err, LockPage(rel, blk, mode));
}
void sift_cpg_unlock_page(Relation rel, BlockNumber blk, LOCKMODE mode) {
	UnlockPage(rel, blk, mode);
}
SiftStatus sift_cpg_srf_init(FunctionCallInfo fcinfo, ReturnSetInfo **out, SiftErrBuf *err) {
	CF_TRY(err,
		InitMaterializedSRF(fcinfo, 0);
		*out = (ReturnSetInfo *)fcinfo->resultinfo;
	);
}
SiftStatus sift_cpg_srf_put(ReturnSetInfo *rsi, const Datum *vals, const bool *nulls, SiftErrBuf *err) {
	CF_TRY(err, tuplestore_putvalues(rsi->setResult, rsi->setDesc, (Datum *)vals, (bool *)nulls));
}
SiftStatus sift_cpg_cstr_to_text(const char *s, int len, Datum *out, SiftErrBuf *err) {
	CF_TRY(err, *out = PointerGetDatum(cstring_to_text_with_len(s, len)));
}
SiftStatus sift_cpg_tuple_form_datum(FunctionCallInfo fcinfo, const Datum *vals, const bool *nulls, Datum *out, SiftErrBuf *err) {
	SiftStatus st = SIFT_STATUS_OK;
	SIFT_HOST_TRY(err, st) {
		TupleDesc td;
		SIFT_INVARIANT(get_call_result_type(fcinfo, NULL, &td) == TYPEFUNC_COMPOSITE, "return type must be a row type");
		*out = HeapTupleGetDatum(heap_form_tuple(td, (Datum *)vals, (bool *)nulls));
	}
	SIFT_HOST_CATCH();
	return st;
}
SiftStatus sift_cpg_tid_datum(uint32 blk, uint16 off, Datum *out, SiftErrBuf *err) {
	CF_TRY(err,
		ItemPointer tid = palloc(sizeof(ItemPointerData));
		ItemPointerSet(tid, blk, off);
		*out = ItemPointerGetDatum(tid);
	);
}
SiftStatus sift_cpg_int4_array_datum(const int32 *vals, int n, Datum *out, SiftErrBuf *err) {
	CF_TRY(err,
		Datum *d = n > 0 ? palloc(n * sizeof(Datum)) : NULL;
		for (int i = 0; i < n; i++)
			d[i] = Int32GetDatum(vals[i]);
		*out = PointerGetDatum(construct_array_builtin(d, n, INT4OID));
		if (d != NULL)
			pfree(d);
	);
}
Datum sift_cpg_f8_datum(double v) {
	return Float8GetDatum(v);
}
bool sift_cpg_arg_isnull(FunctionCallInfo fcinfo, int i) {
	return PG_ARGISNULL(i);
}
Oid sift_cpg_arg_oid(FunctionCallInfo fcinfo, int i) {
	return PG_GETARG_OID(i);
}
int32 sift_cpg_arg_i32(FunctionCallInfo fcinfo, int i) {
	return PG_GETARG_INT32(i);
}
int64 sift_cpg_arg_i64(FunctionCallInfo fcinfo, int i) {
	return PG_GETARG_INT64(i);
}
bool sift_cpg_arg_bool(FunctionCallInfo fcinfo, int i) {
	return PG_GETARG_BOOL(i);
}
double sift_cpg_arg_f64(FunctionCallInfo fcinfo, int i) {
	return PG_GETARG_FLOAT8(i);
}
SiftStatus sift_cpg_arg_cstr(FunctionCallInfo fcinfo, int i, char **out, SiftErrBuf *err) {
	CF_TRY(err, *out = text_to_cstring(PG_GETARG_TEXT_PP(i)));
}
SiftStatus sift_cpg_arg_text(FunctionCallInfo fcinfo, int i, const char **ptr_out, uint32 *len_out, SiftErrBuf *err) {
	CF_TRY(err,
		text *t = PG_GETARG_TEXT_PP(i);
		*ptr_out = VARDATA_ANY(t);
		*len_out = (uint32)VARSIZE_ANY_EXHDR(t);
	);
}
SiftStatus sift_cpg_get_attname(Oid relid, AttrNumber att, char **out, SiftErrBuf *err) {
	CF_TRY(err, *out = get_attname(relid, att, false));
}
SiftStatus sift_cpg_rel_open(Oid oid, LOCKMODE mode, Relation *out, SiftErrBuf *err) {
	CF_TRY(err, *out = relation_open(oid, mode));
}
void sift_cpg_rel_close(Relation rel, LOCKMODE mode) {
	relation_close(rel, mode);
}
SiftStatus sift_cpg_table_open(Oid oid, LOCKMODE mode, Relation *out, SiftErrBuf *err) {
	CF_TRY(err, *out = table_open(oid, mode));
}
void sift_cpg_table_close(Relation rel, LOCKMODE mode) {
	table_close(rel, mode);
}
SiftStatus sift_cpg_index_open(Oid oid, LOCKMODE mode, Relation *out, SiftErrBuf *err) {
	CF_TRY(err, *out = index_open(oid, mode));
}
void sift_cpg_index_close(Relation rel, LOCKMODE mode) {
	index_close(rel, mode);
}
SiftStatus sift_cpg_rel_must_exist(Oid oid, Oid *out, SiftErrBuf *err) {
	CF_TRY(err, *out = sift_rel_must_exist(oid));
}
SiftStatus sift_cpg_col_open_index(Oid oid, LOCKMODE mode, Relation *out, SiftErrBuf *err) {
	CF_TRY(err, *out = sift_col_open_index(oid, mode));
}
Oid sift_cpg_rel_indrelid(Relation rel) {
	return rel->rd_index->indrelid;
}
char sift_cpg_rel_kind(Relation rel) {
	return rel->rd_rel->relkind;
}
SiftStatus sift_cpg_rel_nblocks(Relation rel, BlockNumber *out, SiftErrBuf *err) {
	CF_TRY(err, *out = RelationGetNumberOfBlocks(rel));
}
SiftStatus sift_cpg_maint_lock(Relation rel, bool wait, bool *out, SiftErrBuf *err) {
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		bool got = sift_maint_lock(rel, wait);
		if (out)
			*out = got;
	}
	SIFT_HOST_CATCH();
	return st;
}
SiftStatus sift_cpg_maint_unlock(Relation rel, SiftErrBuf *err) {
	CF_TRY(err, sift_maint_unlock(rel));
}
SiftStatus sift_cpg_active_snap(Snapshot *out, SiftErrBuf *err) {
	CF_TRY(err, *out = GetActiveSnapshot());
}
SiftStatus sift_cpg_xact_snap(Snapshot *out, SiftErrBuf *err) {
	CF_TRY(err, *out = GetTransactionSnapshot());
}
TimestampTz sift_cpg_now_ts(void) {
	return GetCurrentTimestamp();
}
SiftStatus sift_cpg_cur_xid(TransactionId *out, SiftErrBuf *err) {
	CF_TRY(err, *out = GetCurrentTransactionId());
}
SiftStatus sift_cpg_cur_cid(bool used, CommandId *out, SiftErrBuf *err) {
	CF_TRY(err, *out = GetCurrentCommandId(used));
}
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
	);
}
void sift_cpg_dir_free(SiftDirSnapshot *snap) {
	if (snap != NULL)
		sift_dir_free(snap);
}
SiftStatus sift_cpg_result_row(FunctionCallInfo fcinfo, const Datum *vals, const bool *nulls, Datum *out, SiftErrBuf *err) {
	CF_TRY(err, *out = sift_result_row(fcinfo, (Datum *)vals, (bool *)nulls));
}
TransactionId sift_cpg_arg_xid(FunctionCallInfo fcinfo, int i) {
	return PG_GETARG_TRANSACTIONID(i);
}
void sift_cpg_arg_tid(FunctionCallInfo fcinfo, int i, uint32 *blk, uint16 *off) {
	ItemPointer tid = PG_GETARG_ITEMPOINTER(i);
	*blk = ItemPointerGetBlockNumber(tid);
	*off = ItemPointerGetOffsetNumber(tid);
}
Oid sift_cpg_arg_type(FunctionCallInfo fcinfo, int i) {
	return get_fn_expr_argtype(fcinfo->flinfo, i);
}
int sift_cpg_nargs(FunctionCallInfo fcinfo) {
	return PG_NARGS();
}
void *sift_cpg_fn_extra(FunctionCallInfo fcinfo) {
	return fcinfo->flinfo->fn_extra;
}
void sift_cpg_set_fn_extra(FunctionCallInfo fcinfo, void *p) {
	fcinfo->flinfo->fn_extra = p;
}
MemoryContext sift_cpg_fn_mcxt(FunctionCallInfo fcinfo) {
	return fcinfo->flinfo->fn_mcxt;
}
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
	);
}
Oid sift_cpg_get_atttype(Oid relid, AttrNumber att) {
	return get_atttype(relid, att);
}
AttrNumber sift_cpg_get_attnum(Oid relid, const char *name) {
	return get_attnum(relid, name);
}
SiftStatus sift_cpg_slot_create(Relation heap, TupleTableSlot **out, SiftErrBuf *err) {
	CF_TRY(err, *out = table_slot_create(heap, NULL));
}
void sift_cpg_slot_drop(TupleTableSlot *slot) {
	if (slot != NULL)
		ExecDropSingleTupleTableSlot(slot);
}
Size sift_cpg_mem_budget(int kind, int npart, int div) {
	return sift_mem_budget_bytes((SiftBudgetClass)kind, npart, div);
}
SiftStatus sift_cpg_wt_begin(Relation index, int mode, SiftWriteTarget **out, SiftErrBuf *err) {
	CF_TRY(err, *out = sift_wt_begin(index, (SiftWriteMode)mode));
}
void sift_cpg_wt_expect(SiftWriteTarget *wt, uint64 bytes) {
	sift_wt_expect(wt, bytes);
}
SiftStatus sift_cpg_wt_finish(SiftWriteTarget *wt, SiftErrBuf *err) {
	CF_TRY(err, sift_wt_finish(wt));
}
SiftStatus sift_cpg_log_maint(Relation index, const char *what, TimestampTz start, int64 rows, int64 bytes, SiftErrBuf *err) {
	CF_TRY(err, sift_log_maint(index, what, start, rows, bytes));
}
int sift_cpg_xid_state(TransactionId xid) {
	return (int)sift_xid_state(xid);
}
const SiftSegEntry *sift_cpg_tomb_find_seg(const SiftDirSnapshot *snap) {
	return sift_tomb_find_seg(snap);
}
SiftStatus sift_cpg_tomb_append(Relation rel, SiftTombLog *log, uint64 key, TransactionId xid, CommandId cid, uint8 kind, uint16 flags, uint32 val, SiftErrBuf *err) {
	CF_TRY(err, sift_tomb_append(rel, log, key, xid, cid, kind, flags, val));
}
SiftStatus sift_cpg_tomb_set_chan(Relation rel, SiftTombLog *log, const SiftTombChan *ch, SiftErrBuf *err) {
	CF_TRY(err, sift_tomb_set_chan(rel, log, ch));
}
