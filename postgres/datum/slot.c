#include "postgres/ffi.h"
#include "executor/tuptable.h"

SiftStatus sift_pg_exec_drop_slot(TupleTableSlot *s, SiftErrBuf *err) { SIFT_LEAF_TRY(ExecDropSingleTupleTableSlot(s)); }
SiftStatus sift_pg_exec_clear_tuple(TupleTableSlot *s, SiftErrBuf *err) { SIFT_LEAF_TRY(ExecClearTuple(s)); }

SiftStatus sift_pg_minimal_slot(TupleDesc desc, TupleTableSlot **out, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(*out = MakeSingleTupleTableSlot(desc, &TTSOpsMinimalTuple));
}
