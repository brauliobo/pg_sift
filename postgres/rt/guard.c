#include "postgres/ffi.h"
#include "postgres/guard.h"

#ifndef __EXCEPTIONS
#error "a Rust panic passes through sift_guard: compile this file with -fexceptions"
#endif

typedef struct ErrorHandlers
{
	sigjmp_buf *jump;
	ErrorContextCallback *context;
} ErrorHandlers;

static void restore_handlers(ErrorHandlers *saved) {
	PG_exception_stack = saved->jump;
	error_context_stack = saved->context;
}

static void capture_error(SiftCaught *out) {
	MemoryContext const entered = CurrentMemoryContext;
	MemoryContext volatile cx = NULL;
	memset(out, 0, sizeof(*out));
	out->sqlerrcode = geterrcode();
	PG_TRY();
	{
		cx = AllocSetContextCreate(TopMemoryContext, "sift caught error", ALLOCSET_SMALL_SIZES);
		MemoryContextSwitchTo(cx);
		out->data = CopyErrorData();
		out->cx = cx;
		out->cursorpos = out->data->cursorpos;
		out->internalpos = out->data->internalpos;
		out->message = out->data->message;
		out->detail = out->data->detail;
		out->hint = out->data->hint;
		out->context = out->data->context;
	}
	PG_CATCH();
	{
		out->data = NULL;
		out->message = "out of memory while keeping an error";
	}
	PG_END_TRY();
	MemoryContextSwitchTo(entered);
	FlushErrorState();
	if (out->data == NULL && cx != NULL)
		MemoryContextDelete(cx);
}

bool sift_guard(void (*body) (void *), void *arg, SiftCaught *out) {
	ErrorHandlers saved __attribute__((cleanup(restore_handlers))) = {PG_exception_stack, error_context_stack};
	MemoryContext const cx = CurrentMemoryContext;
	ResourceOwner const owner = CurrentResourceOwner;
	SiftFfiFrame *const top = sift_ffi_top;
	uint32 const interrupt_holdoff = InterruptHoldoffCount;
	uint32 const cancel_holdoff = QueryCancelHoldoffCount;
	volatile bool returned = true;
	sift_ffi_check_backend();
	PG_TRY();
	{
		body(arg);
	}
	PG_CATCH();
	{
		returned = false;
		CurrentResourceOwner = owner;
		sift_ffi_top = top;
		MemoryContextSwitchTo(cx);
		capture_error(out);
		InterruptHoldoffCount = interrupt_holdoff;
		QueryCancelHoldoffCount = cancel_holdoff;
	}
	PG_END_TRY();
	return returned;
}

typedef struct StatusRaise
{
	SiftStatus	st;
	const SiftErrBuf *err;
} StatusRaise;

static void raise_status(void *arg) {
	const StatusRaise *raise = arg;
	sift_pg_raise_status(sift_ffi_top, raise->st, raise->err);
}

void sift_status_to_caught(SiftStatus st, const SiftErrBuf *err, SiftCaught *out) {
	StatusRaise raise = {.st = st, .err = err};
	(void) sift_guard(raise_status, &raise, out);
}

void sift_caught_set(SiftCaught *caught, SiftErrorField field, const char *text, size_t len) {
	ErrorData  *const data = caught->data;
	const char *before = "";
	size_t		kept;
	char	   *copy;
	if (data == NULL)
		return;
	if (field == SIFT_ERROR_CONTEXT && data->context != NULL)
		before = data->context;
	kept = strlen(before);
	copy = MemoryContextAllocExtended(caught->cx, kept + len + 2, MCXT_ALLOC_HUGE | MCXT_ALLOC_NO_OOM);
	if (copy == NULL)
		return;
	memcpy(copy, before, kept);
	if (kept > 0)
		copy[kept++] = '\n';
	memcpy(copy + kept, text, len);
	copy[kept + len] = '\0';
	switch (field) {
		case SIFT_ERROR_DETAIL:
			caught->detail = data->detail = copy;
			break;
		case SIFT_ERROR_HINT:
			caught->hint = data->hint = copy;
			break;
		case SIFT_ERROR_CONTEXT:
			caught->context = data->context = copy;
			break;
	}
}

/* The strings move to ErrorContext, so the context of the caught error is gone before the jump. */
void sift_rethrow(const SiftCaught *caught) {
	ErrorData	e = {.elevel = ERROR, .sqlerrcode = caught->sqlerrcode, .message = (char *) caught->message};
	if (caught->data != NULL) {
		char	  **const strings[] = {&e.message, &e.detail, &e.detail_log, &e.hint, &e.context, &e.backtrace, &e.schema_name,
			&e.table_name, &e.column_name, &e.datatype_name, &e.constraint_name, &e.internalquery};
		MemoryContextSetParent(caught->cx, ErrorContext);
		e = *caught->data;
		for (int i = 0; i < (int) lengthof(strings); i++)
			*strings[i] = (char *) sift_error_keep(*strings[i]);
		MemoryContextDelete(caught->cx);
	}
	sift_error_rethrow(&e);
}
