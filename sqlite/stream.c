#include "store_int.h"

#include <unistd.h>

SQLITE_EXTENSION_INIT3

static void
fault_check(SqStore *st)
{
	if (st->fault_mode && st->fault_after-- == 0)
	{
		if (st->fault_mode == 2)
			_exit(86);
		st->fault_mode = 0;
		elog(ERROR, "sift: injected fault while writing chunks");
	}
}

static void
put_chunk(SqStore *st, int64_t row, const char *bytes, size_t len)
{
	sqlite3_stmt *q = prep(st, &st->put, "INSERT INTO %z VALUES(?1, ?2)", "chunks");
	int			rc;

	fault_check(st);
	sqlite3_bind_int64(q, 1, row);
	sqlite3_bind_blob(q, 2, bytes, len, SQLITE_STATIC);
	rc = sqlite3_step(q);
	sqlite3_reset(q);
	sqlite3_clear_bindings(q);
	CHECK(st, rc);
}

/* put_chunk for the Rust half (NewRows of rust/crates/sift-sqlite/src/sys/merge.rs), which no error may jump over */
void
sq_put_chunk(SqStore *st, int64_t row, const char *bytes, size_t len, SqFailure *failure)
{
	SQ_TRY();
	put_chunk(st, row, bytes, len);
	SQ_CATCH();
	sq_failure_keep(failure);
	SQ_END();
}

void
sq_store_set_fault(SqStore *st, int mode, int64_t after_chunks)
{
	st->fault_mode = mode;
	st->fault_after = after_chunks;
}
