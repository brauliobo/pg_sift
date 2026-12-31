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
