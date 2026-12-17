#include "postgres.h"

#include "access/genam.h"
#include "access/xact.h"
#include "mb/pg_wchar.h"
#include "miscadmin.h"
#include "utils/builtins.h"
#include "utils/rel.h"
#include "utils/timestamp.h"

#include "core/errctx.h"
#include "core/sift.h"
#include "core/f1/store/store.h"
#include "core/maint/int.h"
#include "core/meta_peek.h"
#include "core/quarantine/quarantine.h"
#include "core/subxact.h"
#include "core/visibility/visibility.h"
#include "core/worker.h"

typedef struct FailureNote
{
	const ErrorData *err;
	bool		p0_drain;
	TimestampTz next_retry;
} FailureNote;

/* Counts the failure for the backoff and keeps what sift.workers shows of it */
static bool
stamp_failure(SiftMetaPageData *meta, void *arg)
{
	FailureNote *fn = arg;
	const ErrorData *err = fn->err;
	uint32		failures = meta->flags & SIFT_META_FAILURES_MASK;
	TimestampTz now = GetCurrentTimestamp();

	meta->flags = (meta->flags & ~SIFT_META_FAILURES_MASK) | Min(failures + 1, SIFT_META_FAILURES_MASK);
	meta->failures_total = Min(meta->failures_total + 1, PG_UINT32_MAX - 1);
	meta->maint_requested_at = meta->maint_failed_at = now;
	meta->maint_errcode = err->sqlerrcode;
	memset(meta->maint_errmsg, 0, sizeof(meta->maint_errmsg));
	memcpy(meta->maint_errmsg, err->message, pg_mbcliplen(err->message, strlen(err->message), sizeof(meta->maint_errmsg) - 1));
	fn->next_retry = sift_maint_f1_retry_at(meta, fn->p0_drain);
	return true;
}

/* The WARNING of a maintenance step that failed and is retried: kind is "sift" or "sift_col", index the open index for the hint (NULL: it is gone) */
static void
sift_maint_warn_failure(const char *kind, const char *name, Relation index, ErrorData *err)
{
	ereport(WARNING,
			(errcode(err->sqlerrcode),
			 errmsg("%s index \"%s\": maintenance failed: %s", kind, name, err->message),
			 errdetail("It is retried later, after a growing delay."),
			 index ? errhint("Inspect SELECT * FROM sift.health(%s); or retry with SELECT sift.merge(%s);",
							 quote_literal_cstr(sift_index_ident(index)), quote_literal_cstr(sift_index_ident(index))) : 0));
}

/* What a worker that failed says, from a transaction of its own (the one that failed is gone), with the index open for the hint of the warning; the index may be gone as well */
static void
warn_worker_failure(const char *kind, Oid indexoid, const char *name, ErrorData *err, bool damaged)
{
	Relation	index;

	SetCurrentStatementStartTimestamp();
	StartTransactionCommand();
	index = sift_try_open_index(indexoid, AccessShareLock);
	if (damaged)
		ereport(WARNING,
				(errcode(ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE),
				 errmsg("%s index \"%s\" is quarantined; maintenance stopped", kind, name),
				 index ? errhint("Queries and maintenance run without it. Rebuild online: REINDEX INDEX CONCURRENTLY %s;", sift_index_ident(index)) : 0));
	else
		sift_maint_warn_failure(kind, name, index, err);
	if (index != NULL)
		index_close(index, AccessShareLock);
	CommitTransactionCommand();
}

/* A background worker whose transaction failed (sift_col steps run outside a subtransaction): its own transaction keeps the failure like run_step does */
static void
sift_maint_record_failure(Oid indexoid, ErrorData *err)
{
	Relation	index;

	SetCurrentStatementStartTimestamp();
	StartTransactionCommand();
	index = sift_try_open_index(indexoid, RowExclusiveLock);
	if (index != NULL)
	{
		if (sift_meta_peek_format(index).major == SIFT_FORMAT_MAJOR)
		{
			FailureNote fn = {.err = err, .p0_drain = sift_maint_f1_has_sealed(index)};

			sift_meta_update(index, stamp_failure, &fn);
			if (err->sqlerrcode != ERRCODE_CONFIGURATION_LIMIT_EXCEEDED)
				sift_maint_schedule_f1_retry(index, fn.next_retry);
		}
		index_close(index, RowExclusiveLock);
	}
	CommitTransactionCommand();
}

/*
 * A worker whose transaction failed (called from its PG_CATCH, in the memory context it was running in): the error is kept where sift.workers and the backoff of the requests find it,
 * warned as a failed BM25 step is, and the worker goes on or ends as its caller says. Cancellation and shutdown go on as they were.
 */
void
sift_maint_worker_failed(const char *kind, Oid indexoid, const char *name, MemoryContext cx)
{
	ErrorData  *err;
	bool		damaged;

	MemoryContextSwitchTo(cx);
	err = CopyErrorData();
	FlushErrorState();
	AbortCurrentTransaction();
	if (ERRCODE_TO_CATEGORY(err->sqlerrcode) == ERRCODE_OPERATOR_INTERVENTION)
		sift_error_rethrow(err);
	damaged = sift_damage_caught(err);
	warn_worker_failure(kind, indexoid, name, err, damaged);
	if (!damaged)
		sift_maint_record_failure(indexoid, err);
	FreeErrorData(err);
}

typedef struct RunStepCtx
{
	Relation	index;
	SiftWriteTarget *wt;
	StepFn		fn;
	const void *arg;
} RunStepCtx;

static void
run_step_cb(void *arg)
{
	RunStepCtx *ctx = arg;

	SIFT_TEST_GATE(sift_test_step_gate && MyBackendType == B_BG_WORKER, 17);
	ctx->fn(ctx->index, ctx->wt, ctx->arg);
}

/*
 * Runs fn in a subtransaction, so an ERROR rolls back every buffer lock and pin it held and leaves
 * the blocks fn took in wt unreferenced, which are then returned to the free list. propagate: the
 * ERROR goes on to the caller (an explicit sift.promote() or sift.merge()); otherwise it is logged
 * as a WARNING, counted for the backoff and the step reports SIFT_STEP_FAILED. Cancellation and shutdown
 * always go on. Frees recycled extents first, so the step finds contiguous space.
 */
SiftStepResult
run_step(Relation index, bool propagate, StepFn fn, const void *arg)
{
	SiftWriteTarget *wt;
	RunStepCtx	ctx;
	ErrorData  *err = NULL;

	sift_recycle(index);
	wt = sift_wt_begin(index, SIFT_WRITE_SHARED);
	ctx = (RunStepCtx) {.index = index,.wt = wt,.fn = fn,.arg = arg};
	err = sift_run_in_subxact(run_step_cb, &ctx, NULL, NULL, SIFT_SUBXACT_CATCH_CANCEL);
	if (err == NULL)
		return SIFT_STEP_DONE;
	sift_wt_abort(wt);
	if (propagate || sift_subxact_must_rethrow(err))
		sift_subxact_rethrow(err);
	if (sift_damage_caught(err))
	{
		sift_quarantine_stopped(index, SIFT_SKIP_VACUUM);
		FreeErrorData(err);
		return SIFT_STEP_FAILED;
	}
	sift_maint_warn_failure("sift", RelationGetRelationName(index), index, err);
	{
		FailureNote fn = {.err = err, .p0_drain = sift_maint_f1_has_sealed(index)};

		sift_meta_update(index, stamp_failure, &fn);
		if (err->sqlerrcode != ERRCODE_CONFIGURATION_LIMIT_EXCEEDED)
			sift_maint_schedule_f1_retry(index, fn.next_retry);
	}
	FreeErrorData(err);
	return SIFT_STEP_FAILED;
}
