#include "postgres/reset.h"

typedef struct ResetCall
{
	MemoryContextCallback cb;
	MemoryContextCallbackFunction release;
	void	   *arg;
} ResetCall;

#if defined(SIFT_HOST_SQLITE) || defined(SIFT_HOST_MARIADB) || defined(SIFT_RS_SHIM_HOST_PG)
static void release_on_reset(void *arg) {
	const ResetCall *call = arg;
	call->release(call->arg);
}
#else
#include "postgres/ffi.h"
#include "postgres/guard.h"
#include "access/xact.h"
#include "miscadmin.h"
#include "storage/ipc.h"

/* Takes the error in err, and keeps it for the next guard when live. */
extern void sift_rs_release_failed(SiftStatus st, const SiftErrBuf *err, bool live);

static void warn_of_release(const SiftErrBuf *err) {
	const ErrorData *e = err->report;
	ereport(WARNING, (errcode(e != NULL ? e->sqlerrcode : ERRCODE_WARNING), errmsg("sift: the cleanup of a memory context failed"),
					  errdetail("%s", e != NULL ? e->message : err->msg)));
}

static void take_error(void *arg) {
	sift_pg_capture_error(arg);
}

/* An error can be on its way to a handler that raises it again, and catching another one would lose it. The context of errors
   is also in use after a notice: then there is no error to take, and the failed attempt empties the context. */
static bool take_pending_error(SiftErrBuf *pending) {
	if (MemoryContextIsEmpty(ErrorContext) || proc_exit_inprogress)
		return false;
	return sift_guard(take_error, pending, NULL) == SIFT_STATUS_OK;
}

static void put_back(const SiftErrBuf *pending) {
	ErrorData  *report = pending->report;
	MemoryContext const entered = CurrentMemoryContext;
	uint32 const held = InterruptHoldoffCount;
	uint32 const cancel_held = QueryCancelHoldoffCount;
	PG_TRY();
	{
		sift_pg_raise_status(NULL, (SiftStatus) pending->status, pending);
	}
	PG_CATCH();
	{
		MemoryContextSwitchTo(entered);
		InterruptHoldoffCount = held;
		QueryCancelHoldoffCount = cancel_held;
	}
	PG_END_TRY();
	if (report != NULL)
		MemoryContextDelete(report->assoc_context);
}

static void release_on_reset(void *arg) {
	const ResetCall *call = arg;
	/* the context that is being reset cannot own the report */
	SiftFfiFrame frame = {.prev = sift_ffi_top, .caller_cx = sift_pg_backend_context()};
	SiftErrBuf	pending;
	SiftErrBuf	err;
	SiftStatus	st;
	bool		taken;
	HOLD_INTERRUPTS();
	sift_ffi_top = &frame;
	taken = take_pending_error(&pending);
	st = sift_guard(call->release, call->arg, &err);
	sift_ffi_top = frame.prev;
	if (st != SIFT_STATUS_OK) {
		warn_of_release(&err);
		sift_rs_release_failed(st, &err, IsTransactionState());
	}
	if (taken)
		put_back(&pending);
	RESUME_INTERRUPTS();
}
#endif

#ifdef SIFT_TESTING
int			sift_test_fail_on_reset;
#endif
void sift_on_reset(MemoryContext cx, MemoryContextCallbackFunction release, void *arg) {
#ifdef SIFT_TESTING
	if (sift_test_fail_on_reset > 0 && --sift_test_fail_on_reset == 0)
		ereport(ERROR, (errcode(ERRCODE_OUT_OF_MEMORY), errmsg("out of memory")));
#endif
	ResetCall  *call = MemoryContextAlloc(cx, sizeof(*call));
	*call = (ResetCall) {.cb = {.func = release_on_reset, .arg = call}, .release = release, .arg = arg};
	MemoryContextRegisterResetCallback(cx, &call->cb);
}

static void sift_rs_owned_cb(void *arg)
{
	SiftRsOwned *slot = (SiftRsOwned *) arg;
	void	   *p = slot->ptr;
	if (p != NULL) {
		slot->ptr = NULL;
		slot->drop_fn(p);
	}
}
SiftRsOwned * sift_rs_own(MemoryContext cx, void *ptr, void (*drop_fn) (void *))
{
	SiftRsOwned *slot = (SiftRsOwned *) MemoryContextAlloc(cx, sizeof(SiftRsOwned));
	slot->ptr = ptr;
	slot->drop_fn = drop_fn;
	sift_on_reset(cx, sift_rs_owned_cb, slot);
	return slot;
}
void sift_rs_owned_drop(SiftRsOwned *slot) {
	if (slot != NULL)
		sift_rs_owned_cb(slot);
}
