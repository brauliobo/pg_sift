#include "postgres/ffi.h"
#include "postgres/guard.h"

#ifndef __EXCEPTIONS
#error "a Rust panic passes through sift_guard: compile this file with -fexceptions"
#endif

typedef struct BackendState
{
	sigjmp_buf *jump;
	ErrorContextCallback *context;
	MemoryContext cx;
	ResourceOwner owner;
	SiftFfiFrame *top;
	uint32		interrupt_holdoff;
	uint32		cancel_holdoff;
	volatile bool returned;
} BackendState;

/* Also runs when a panic passes through sift_guard. */
static void restore_after_failure(BackendState *saved) {
	if (saved->returned)
		return;
	PG_exception_stack = saved->jump;
	error_context_stack = saved->context;
	CurrentMemoryContext = saved->cx;
	CurrentResourceOwner = saved->owner;
	sift_ffi_top = saved->top;
	InterruptHoldoffCount = saved->interrupt_holdoff;
	QueryCancelHoldoffCount = saved->cancel_holdoff;
}

static void capture_error(SiftCaught *out) {
	MemoryContext const entered = CurrentMemoryContext;
	MemoryContext volatile cx = NULL;
	memset(out, 0, sizeof(*out));
	out->sqlerrcode = geterrcode();
	PG_TRY();
	{
		cx = AllocSetContextCreate(sift_pg_backend_context(), "sift caught error", ALLOCSET_SMALL_SIZES);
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
	BackendState saved __attribute__((cleanup(restore_after_failure))) = {
		.jump = PG_exception_stack, .context = error_context_stack, .cx = CurrentMemoryContext,
		.owner = CurrentResourceOwner, .top = sift_ffi_top,
		.interrupt_holdoff = InterruptHoldoffCount, .cancel_holdoff = QueryCancelHoldoffCount,
	};
	sift_ffi_check_backend();
	PG_TRY();
	{
		body(arg);
		saved.returned = true;
	}
	PG_CATCH();
	{
		restore_after_failure(&saved);
		capture_error(out);
	}
	PG_END_TRY();
	return saved.returned;
}

typedef struct StatusRaise
{
	SiftStatus	st;
	const SiftErrBuf *err;
} StatusRaise;

static void raise_status(void *arg) {
	const StatusRaise *raise = arg;
	SiftFfiFrame frame = {.rel = sift_ffi_top != NULL ? sift_ffi_top->rel : NULL};
	sift_pg_raise_status(&frame, raise->st, raise->err);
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
