/* What the Rust declarations of PostgreSQL (rust/crates/sift-pg-sys) cannot express, and the check of those declarations against the headers of this build. */
#include "../rust/crates/sift-pg-sys/bindings/headers.h"

#define SIZE(type, size) StaticAssertDecl(sizeof(type) == (size), "sizeof(" #type ") is not the one of sift-pg-sys: run scripts/build/pg-bindings.py");
#define AT(type, field, at) StaticAssertDecl(offsetof(type, field) == (at), #type "." #field " is not where sift-pg-sys has it: run scripts/build/pg-bindings.py");
#define VALUE(name, value) StaticAssertDecl((name) == (value), #name " is not the value of sift-pg-sys: run scripts/build/pg-bindings.py");
#if PG_VERSION_NUM >= 200000
#error "sift-pg-sys has no declarations of this PostgreSQL major: run scripts/build/pg-bindings.py"
#elif PG_VERSION_NUM >= 190000
#include "../rust/crates/sift-pg-sys/bindings/pg19_check.h"
#elif PG_VERSION_NUM >= 180000
#include "../rust/crates/sift-pg-sys/bindings/pg18_check.h"
#else
#include "../rust/crates/sift-pg-sys/bindings/pg17_check.h"
#endif

/* heap_datum_check came with a minor release, and the library must load in servers before it */
void sift_shim_datum_check(HeapTupleHeader tuple, TupleDesc desc)
{
#ifdef VersionedDatumOffsetNumber
	VALUE(VersionedDatumOffsetNumber, 0xfffc)
	if (HeapTupleHeaderIsVersionedDatum(tuple))
		heap_datum_check(tuple, desc);
#endif
}

void sift_shim_count_index_scan(Relation index)
{
	pgstat_count_index_scan(index);
}

IndexFetchTableData *sift_shim_index_fetch_begin(Relation table)
{
#if PG_VERSION_NUM >= 190000
	return table_index_fetch_begin(table, SO_NONE);
#else
	return table_index_fetch_begin(table);
#endif
}

void sift_shim_index_fetch_end(IndexFetchTableData *fetch)
{
	table_index_fetch_end(fetch);
}

bool sift_shim_index_fetch_tuple(IndexFetchTableData *fetch, ItemPointer tid, Snapshot snapshot, TupleTableSlot *slot, bool *again, bool *all_dead)
{
	return table_index_fetch_tuple(fetch, tid, snapshot, slot, again, all_dead);
}

TupleTableSlot *sift_shim_clear_slot(TupleTableSlot *slot)
{
	return ExecClearTuple(slot);
}

TupleTableSlot *sift_shim_copy_slot(TupleTableSlot *to, TupleTableSlot *from)
{
	return ExecCopySlot(to, from);
}

MinimalTuple sift_shim_copy_minimal(TupleTableSlot *slot)
{
	return ExecCopySlotMinimalTuple(slot);
}

bool sift_shim_qual(ExprState *qual, ExprContext *context)
{
	return ExecQual(qual, context);
}

Datum sift_shim_eval_expr(ExprState *state, ExprContext *context, bool *is_null)
{
	return ExecEvalExprSwitchContext(state, context, is_null);
}

void sift_shim_check_interrupts(void)
{
	CHECK_FOR_INTERRUPTS();
}

void sift_shim_table_relation_fetch_toast_slice(Relation toast, Oid value, int32 size, int32 offset, int32 length, struct varlena *slice)
{
	table_relation_fetch_toast_slice(toast, value, size, offset, length, slice);
}

TransactionId sift_shim_tuple_xmin(HeapTupleHeader tuple)
{
	return HeapTupleHeaderGetXmin(tuple);
}

TransactionId sift_shim_tuple_update_xid(HeapTupleHeader tuple)
{
	return HeapTupleHeaderGetUpdateXid(tuple);
}

bool sift_shim_xmax_is_locked_only(uint16 infomask)
{
	return HEAP_XMAX_IS_LOCKED_ONLY(infomask);
}

double sift_shim_index_build_scan(Relation table, Relation index, IndexInfo *info, bool progress,
								  IndexBuildCallback callback, void *state, TableScanDesc scan)
{
	return table_index_build_scan(table, index, info, true, progress, callback, state, scan);
}

void sift_shim_relation_estimate_size(Relation rel, BlockNumber *pages, double *tuples, double *allvisfrac)
{
	table_relation_estimate_size(rel, NULL, pages, tuples, allvisfrac);
}

ExprContext *sift_shim_per_tuple_context(EState *estate)
{
	return GetPerTupleExprContext(estate);
}

TransactionId sift_shim_tuple_raw_xmin(HeapTupleHeader tuple)
{
	return HeapTupleHeaderGetRawXmin(tuple);
}

bool sift_shim_tuple_xmin_frozen(HeapTupleHeader tuple)
{
	return HeapTupleHeaderXminFrozen(tuple);
}

bool sift_shim_tuple_is_heap_only(HeapTuple tuple)
{
	return HeapTupleIsHeapOnly(tuple);
}

TableScanDesc sift_shim_beginscan_tidrange(Relation rel, Snapshot snapshot, ItemPointer low, ItemPointer high)
{
#if PG_VERSION_NUM >= 190000
	return table_beginscan_tidrange(rel, snapshot, low, high, SO_NONE);
#else
	return table_beginscan_tidrange(rel, snapshot, low, high);
#endif
}

void sift_shim_rescan_tidrange(TableScanDesc scan, ItemPointer low, ItemPointer high)
{
	table_rescan_tidrange(scan, low, high);
}

bool sift_shim_getnextslot_tidrange(TableScanDesc scan, ScanDirection direction, TupleTableSlot *slot)
{
	return table_scan_getnextslot_tidrange(scan, direction, slot);
}

ssize_t sift_shim_file_read(File file, void *buffer, size_t amount, pgoff_t offset, uint32 wait)
{
	return FileRead(file, buffer, amount, offset, wait);
}

ssize_t sift_shim_file_write(File file, const void *buffer, size_t amount, pgoff_t offset, uint32 wait)
{
	return FileWrite(file, buffer, amount, offset, wait);
}

void sift_shim_tupdesc_finalize(TupleDesc desc)
{
#if PG_VERSION_NUM >= 190000
	TupleDescFinalize(desc);
#endif
}

int sift_shim_parallel_workers(Relation rel, int fallback)
{
	return RelationGetParallelWorkers(rel, fallback);
}
