#include "postgres.h"
#include "access/heapam.h"
#include "access/nbtree.h"
#include "access/parallel.h"
#include "catalog/pg_aggregate.h"
#include "catalog/pg_statistic.h"
#include "nodes/nodeFuncs.h"
#include "parser/parse_agg.h"
#include "utils/lsyscache.h"
#include "utils/syscache.h"
#include "utils/typcache.h"
#include "agg/ffi.h"
#include "agg/plan/ffi.h"
#include "core/compat.h"
#include "core/ffi.h"
#include "core/scan_types.h"
#include "host_pg/ffi_pg.h"

typedef struct PwtScopeUsage {
	BufferUsage buffer;
	WalUsage	wal;
} PwtScopeUsage;

extern void sift_pwt_log(int level, const char *message);

void
sift_pwt_log(int level, const char *message)
{
	elog(level, "%s", message);
}

extern void sift_pwt_error(int code, const char *message, const char *detail, const char *hint);

void
sift_pwt_error(int code, const char *message, const char *detail, const char *hint)
{
	ereport(ERROR,
			(errcode(code == 1 ? ERRCODE_IO_ERROR :
					 code == 2 ? ERRCODE_CONNECTION_FAILURE :
					 code == 3 ? ERRCODE_NUMERIC_VALUE_OUT_OF_RANGE : ERRCODE_PROGRAM_LIMIT_EXCEEDED),
			 errmsg("%s", message),
			 detail ? errdetail("%s", detail) : 0,
			 hint ? errhint("%s", hint) : 0));
}

extern void sift_pwt_invariant(const char *message);

void
sift_pwt_invariant(const char *message)
{
	SIFT_INVARIANT(false, "%s", message);
}

extern void sift_pwt_chunk(ParallelContext *ctx, Size bytes);

void
sift_pwt_chunk(ParallelContext *ctx, Size bytes)
{
	shm_toc_estimate_chunk(&ctx->estimator, bytes);
}

extern void sift_pwt_keys(ParallelContext *ctx, int count);

void
sift_pwt_keys(ParallelContext *ctx, int count)
{
	shm_toc_estimate_keys(&ctx->estimator, count);
}

extern Size sift_pwt_usage_size(void);

Size
sift_pwt_usage_size(void)
{
	return sizeof(PwtScopeUsage);
}

extern void sift_pwt_end(PwtScopeUsage *usage);

void
sift_pwt_end(PwtScopeUsage *usage)
{
	InstrEndParallelQuery(&usage[ParallelWorkerNumber].buffer, &usage[ParallelWorkerNumber].wal);
}

extern void sift_pwt_accum(PwtScopeUsage *usage, Size worker);

void
sift_pwt_accum(PwtScopeUsage *usage, Size worker)
{
	InstrAccumParallelQuery(&usage[worker].buffer, &usage[worker].wal);
}

extern void sift_pwt_type(Oid oid, int flags, FmgrInfo *info, MemoryContext ctx, bool equality, uint64 *r);

void
sift_pwt_type(Oid oid, int flags, FmgrInfo *info, MemoryContext ctx, bool equality, uint64 *r)
{
	TypeCacheEntry *te = lookup_type_cache(oid, flags);

	r[0] = te->cmp_proc;
	r[1] = te->eq_opr;
	r[2] = te->lt_opr;
	r[3] = te->gt_opr;
	r[4] = SIFT_U64_PTR(&te->cmp_proc_finfo);
	r[5] = SIFT_U64_PTR(&te->hash_proc_finfo);
	if (info)
		fmgr_info_copy(info, equality ? &te->eq_opr_finfo : &te->cmp_proc_finfo, ctx);
}

extern Datum sift_pwt_bytes(const void *data, Size len);

Datum
sift_pwt_bytes(const void *data, Size len)
{
	bytea *b = palloc(VARHDRSZ + len);

	SET_VARSIZE(b, VARHDRSZ + len);
	if (len > 0)
		memcpy(VARDATA(b), data, len);
	return PointerGetDatum(b);
}

extern void sift_pwt_unpack(Datum value, uint64 *r);

void
sift_pwt_unpack(Datum value, uint64 *r)
{
	const bytea *b = DatumGetByteaPP(value);

	r[0] = SIFT_U64_PTR(VARDATA_ANY(b));
	r[1] = VARSIZE_ANY_EXHDR(b);
}

extern void sift_pwt_copy(TupleTableSlot *slot, TupleTableSlot *source);

void
sift_pwt_copy(TupleTableSlot *slot, TupleTableSlot *source)
{
	ExecCopySlot(slot, source);
}

extern MinimalTuple sift_pwt_minimal(TupleTableSlot *slot);

MinimalTuple
sift_pwt_minimal(TupleTableSlot *slot)
{
	return ExecCopySlotMinimalTuple(slot);
}

extern void sift_pwt_attribute(TupleTableSlot *slot, int att, uint64 *r);

void
sift_pwt_attribute(TupleTableSlot *slot, int att, uint64 *r)
{
	bool isnull = false;

	r[0] = slot_getattr(slot, att, &isnull);
	r[1] = isnull;
}

extern void sift_pwt_deform(TupleTableSlot *slot);

void
sift_pwt_deform(TupleTableSlot *slot)
{
	slot_getallattrs(slot);
}

extern bool sift_pwt_fetch(Relation heap, TupleTableSlot *slot, uint64 address, Snapshot snap);

bool
sift_pwt_fetch(Relation heap, TupleTableSlot *slot, uint64 address, Snapshot snap)
{
	ItemPointerData tid;

	sift_f2_tid_set(&tid, address);
	return table_tuple_fetch_row_version(heap, &tid, snap, slot);
}

extern bool sift_pwt_index_fetch(IndexFetchTableData *scan, TupleTableSlot *slot, uint64 address, Snapshot snap);

bool
sift_pwt_index_fetch(IndexFetchTableData *scan, TupleTableSlot *slot, uint64 address, Snapshot snap)
{
	ItemPointerData tid;
	bool again = false, dead = false;

	sift_f2_tid_set(&tid, address);
	return table_index_fetch_tuple(scan, &tid, snap, slot, &again, &dead);
}

extern void sift_pwt_release(TupleTableSlot *slot, Buffer *buffer);

void
sift_pwt_release(TupleTableSlot *slot, Buffer *buffer)
{
	if (BufferIsValid(*buffer))
	{
		ExecClearTuple(slot);
		ReleaseBuffer(*buffer);
		*buffer = InvalidBuffer;
	}
}

extern bool sift_pwt_buffer_fetch(Relation heap, TupleTableSlot *slot, uint64 address, Snapshot snap, Buffer *buffer, BlockNumber *current);

bool
sift_pwt_buffer_fetch(Relation heap, TupleTableSlot *slot, uint64 address, Snapshot snap, Buffer *buffer, BlockNumber *current)
{
	ItemPointerData tid;
	BlockNumber block;
	OffsetNumber off;
	Page page;
	HeapTuple tuple = &((BufferHeapTupleTableSlot *) slot)->base.tupdata;
	bool visible = false;

	sift_f2_tid_set(&tid, address);
	block = ItemPointerGetBlockNumber(&tid);
	off = ItemPointerGetOffsetNumber(&tid);
	if (block != *current)
	{
		ExecClearTuple(slot);
		*buffer = ReleaseAndReadBuffer(*buffer, heap, block);
		*current = block;
	}
	LockBuffer(*buffer, BUFFER_LOCK_SHARE);
	page = BufferGetPage(*buffer);
	if (off >= FirstOffsetNumber && off <= PageGetMaxOffsetNumber(page) && ItemIdIsNormal(PageGetItemId(page, off)))
	{
		ItemId item = PageGetItemId(page, off);

		tuple->t_self = tid;
		tuple->t_tableOid = RelationGetRelid(heap);
		tuple->t_data = (HeapTupleHeader) PageGetItem(page, item);
		tuple->t_len = ItemIdGetLength(item);
		visible = HeapTupleSatisfiesVisibility(tuple, snap, *buffer);
	}
	LockBuffer(*buffer, BUFFER_LOCK_UNLOCK);
	if (visible)
		ExecStoreBufferHeapTuple(tuple, slot, *buffer);
	return visible;
}

extern void sift_pwt_statistic(Oid relid, int att, uint64 *r);

void
sift_pwt_statistic(Oid relid, int att, uint64 *r)
{
	HeapTuple tuple = SearchSysCache3(STATRELATTINH, ObjectIdGetDatum(relid), Int16GetDatum((AttrNumber) att), BoolGetDatum(false));

	r[0] = HeapTupleIsValid(tuple);
	if (HeapTupleIsValid(tuple))
	{
		double nd = ((Form_pg_statistic) GETSTRUCT(tuple))->stadistinct;

		memcpy(r + 1, &nd, sizeof(nd));
		ReleaseSysCache(tuple);
	}
}

extern int sift_pwt_index_att(Oid indexid, int att);

int
sift_pwt_index_att(Oid indexid, int att)
{
	HeapTuple tuple = SearchSysCache1(INDEXRELID, ObjectIdGetDatum(indexid));
	int result = 0;

	if (HeapTupleIsValid(tuple))
	{
		Form_pg_index index = (Form_pg_index) GETSTRUCT(tuple);

		if (att >= 1 && att <= index->indnatts)
			result = index->indkey.values[att - 1];
		ReleaseSysCache(tuple);
	}
	return result;
}

extern bool sift_pwt_combinable(Aggref *agg);

bool
sift_pwt_combinable(Aggref *agg)
{
	HeapTuple tuple = SearchSysCache1(AGGFNOID, ObjectIdGetDatum(agg->aggfnoid));
	Form_pg_aggregate form;
	Oid args[FUNC_MAX_ARGS], trans;
	bool ok;

	SIFT_INVARIANT(HeapTupleIsValid(tuple), "cache lookup failed for aggregate %u", agg->aggfnoid);
	form = (Form_pg_aggregate) GETSTRUCT(tuple);
	trans = resolve_aggregate_transtype(agg->aggfnoid, form->aggtranstype, args, get_aggregate_argtypes(agg, args));
	ok = OidIsValid(form->aggcombinefn) &&
		(trans != INTERNALOID || (OidIsValid(form->aggserialfn) && OidIsValid(form->aggdeserialfn)));
	ReleaseSysCache(tuple);
	return ok;
}

extern void sift_pwt_search(ScanKey key, int att, ArrayType *array);

void
sift_pwt_search(ScanKey key, int att, ArrayType *array)
{
	*key = (ScanKeyData) {
		.sk_flags = SK_SEARCHARRAY,
		.sk_attno = (AttrNumber) att,
		.sk_strategy = BTEqualStrategyNumber,
		.sk_argument = PointerGetDatum(array)
	};
}

extern void sift_pwt_key_read(IndexRuntimeKeyInfo *keys, int idx, uint64 *r);

void
sift_pwt_key_read(IndexRuntimeKeyInfo *keys, int idx, uint64 *r)
{
	ScanKey key = keys[idx].scan_key;
	int16 len;
	bool byval;

	get_typlenbyval(exprType((Node *) keys[idx].key_expr->expr), &len, &byval);
	r[0] = key->sk_argument;
	r[1] = (key->sk_flags & SK_ISNULL) != 0;
	r[2] = byval;
	r[3] = (uint64) (int64) len;
}

extern void sift_pwt_key_set(IndexRuntimeKeyInfo *keys, int idx, Datum value, bool isnull);

void
sift_pwt_key_set(IndexRuntimeKeyInfo *keys, int idx, Datum value, bool isnull)
{
	ScanKey key = keys[idx].scan_key;

	key->sk_argument = value;
	if (isnull)
		key->sk_flags |= SK_ISNULL;
	else
		key->sk_flags &= ~SK_ISNULL;
}

extern void sift_pwt_rescan(CustomScanState *state);

void
sift_pwt_rescan(CustomScanState *state)
{
	sift_cscan_rescan(state);
}

extern void sift_pwt_progress(Relation rel, uint64 limit);

void
sift_pwt_progress(Relation rel, uint64 limit)
{
	SiftPhaseInputs inputs = sift_phase_inputs();

	inputs.limit_rows = sift_bound_value(limit);
	inputs.offset_rows = sift_bound_value(0);
	sift_progress_enter(rel, SIFT_PHASE_agg_topn_f2_expand, &inputs);
}

extern void sift_pwt_finalize(TupleDesc desc);

void
sift_pwt_finalize(TupleDesc desc)
{
	sift_tupdesc_finalize(desc);
}
