#include "postgres/ffi.h"
#include "postgres/guard.h"

#ifndef __EXCEPTIONS
#error "a Rust panic passes through sift_guard: compile this file with -fexceptions"
#endif

bool		sift_in_destructor = false;

typedef struct BackendState
{
	sigjmp_buf *jump;
	ErrorContextCallback *context;
	MemoryContext cx;
	ResourceOwner owner;
	SiftFfiFrame *top;
	uint32		interrupt_holdoff;
	uint32		cancel_holdoff;
	bool		in_destructor;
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
	sift_in_destructor = saved->in_destructor;
}

SiftStatus sift_guard(void (*body) (void *), void *arg, SiftErrBuf *err) {
	SiftStatus volatile st = SIFT_STATUS_OK;
	BackendState saved __attribute__((cleanup(restore_after_failure))) = {
		.jump = PG_exception_stack, .context = error_context_stack, .cx = CurrentMemoryContext,
		.owner = CurrentResourceOwner, .top = sift_ffi_top,
		.interrupt_holdoff = InterruptHoldoffCount, .cancel_holdoff = QueryCancelHoldoffCount,
		.in_destructor = sift_in_destructor,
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
		st = sift_pg_capture_error(err);
	}
	PG_END_TRY();
	return st;
}

typedef struct StatusRaise
{
	Relation	rel;
	SiftStatus	st;
	SiftErrBuf	err;
} StatusRaise;

static void raise_status(void *arg) {
	const StatusRaise *raise = arg;
	SiftFfiFrame frame = {.rel = raise->rel};
	sift_pg_raise_status(&frame, raise->st, &raise->err);
}

SiftStatus sift_status_report(Relation rel, SiftStatus st, SiftErrBuf *err) {
	StatusRaise raise = {.rel = rel, .st = st, .err = *err};
	if (rel == NULL && sift_ffi_top != NULL)
		raise.rel = sift_ffi_top->rel;
	return sift_guard(raise_status, &raise, err);
}
