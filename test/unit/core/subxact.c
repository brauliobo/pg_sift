/*
 * test/unit/core/subxact.c - unit tests for sift_run_in_subxact() (core/subxact.h):
 *   - normal return commits (or rolls back with SIFT_SUBXACT_ROLLBACK) and restores CurrentMemoryContext & CurrentResourceOwner
 *   - ordinary errors roll back, restore context, owner, and InterruptHoldoffCount, and return ErrorData * in err_cx
 *   - ERRCODE_QUERY_CANCELED, ERRCODE_ADMIN_SHUTDOWN, QueryCancelPending, and ProcDiePending are never swallowed (unless SIFT_SUBXACT_CATCH_CANCEL is set for tests)
 */
#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "access/xact.h"
#include "miscadmin.h"
#include "utils/memutils.h"
#include "utils/resowner.h"

#include "test/common/check.h"
#include "test/common/pgshim.h"
#include "test/common/pgtry.h"

#include "core/subxact.h"

static char outer_cx_buf;
static char run_cx_buf;
static char err_cx_buf;
static char leaked_cx_buf;
static char outer_owner_buf;
static char sub_owner_buf;
static char leaked_owner_buf;

static MemoryContext outer_cx = (MemoryContext) &outer_cx_buf;
static MemoryContext run_cx = (MemoryContext) &run_cx_buf;
static MemoryContext err_cx = (MemoryContext) &err_cx_buf;
static MemoryContext leaked_cx = (MemoryContext) &leaked_cx_buf;
static ResourceOwner outer_owner = (ResourceOwner) &outer_owner_buf;
static ResourceOwner sub_owner = (ResourceOwner) &sub_owner_buf;
static ResourceOwner leaked_owner = (ResourceOwner) &leaked_owner_buf;

ResourceOwner CurrentResourceOwner;
volatile sig_atomic_t QueryCancelPending;
volatile sig_atomic_t ProcDiePending;

static int	subxact_depth;
static int	subxact_commits;
static int	subxact_rollbacks;
static int	process_interrupts_calls;

void
BeginInternalSubTransaction(const char *name)
{
	(void) name;
	subxact_depth++;
	CurrentResourceOwner = sub_owner;
}

void
ReleaseCurrentSubTransaction(void)
{
	SIFT_CHECK(subxact_depth > 0);
	subxact_depth--;
	subxact_commits++;
	CurrentResourceOwner = outer_owner;
}

void
RollbackAndReleaseCurrentSubTransaction(void)
{
	SIFT_CHECK(subxact_depth > 0);
	subxact_depth--;
	subxact_rollbacks++;
	CurrentResourceOwner = outer_owner;
}

static void
fake_process_interrupts(void)
{
	process_interrupts_calls++;
	if (InterruptHoldoffCount != 0 || CritSectionCount != 0)
		return;
	if (ProcDiePending)
	{
		ProcDiePending = false;
		InterruptPending = false;
		ereport(ERROR, (errcode(ERRCODE_ADMIN_SHUTDOWN), errmsg("terminating connection due to administrator command")));
	}
	if (QueryCancelPending && QueryCancelHoldoffCount == 0)
	{
		QueryCancelPending = false;
		InterruptPending = false;
		ereport(ERROR, (errcode(ERRCODE_QUERY_CANCELED), errmsg("canceling statement due to user request")));
	}
}

/* Link-time override for strong weak symbol in pgshim.c */
void
ProcessInterrupts(void)
{
	fake_process_interrupts();
}

static void
reset_state(void)
{
	subxact_depth = 0;
	subxact_commits = 0;
	subxact_rollbacks = 0;
	process_interrupts_calls = 0;
	QueryCancelPending = false;
	ProcDiePending = false;
	InterruptPending = false;
	InterruptHoldoffCount = 2;
	QueryCancelHoldoffCount = 0;
	CritSectionCount = 0;
	CurrentMemoryContext = outer_cx;
	CurrentResourceOwner = outer_owner;
}

static void
ok_fn(void *arg)
{
	bool	   *ran = arg;

	SIFT_CHECK(subxact_depth == 1);
	SIFT_CHECK(CurrentMemoryContext == run_cx);
	SIFT_CHECK(CurrentResourceOwner == sub_owner);
	CurrentMemoryContext = leaked_cx;
	CurrentResourceOwner = leaked_owner;
	*ran = true;
}

typedef struct ThrowSpec
{
	int			code;
	bool		set_cancel;
	bool		set_cancel_only;
	bool		set_die;
	int			hold_extra;
	bool		hold_cancel;
	bool		in_crit;
} ThrowSpec;

static void
throw_fn(void *arg)
{
	const ThrowSpec *s = arg;

	for (int i = 0; i < s->hold_extra; i++)
		HOLD_INTERRUPTS();
	if (s->hold_cancel)
		HOLD_CANCEL_INTERRUPTS();
	if (s->in_crit)
		START_CRIT_SECTION();
	CurrentMemoryContext = leaked_cx;
	CurrentResourceOwner = leaked_owner;
	if (s->set_cancel)
		QueryCancelPending = InterruptPending = true;
	if (s->set_cancel_only)
		QueryCancelPending = true;
	if (s->set_die)
		ProcDiePending = InterruptPending = true;
	ereport(ERROR, (errcode(s->code), errmsg("injected error")));
}

static void
run_rethrow_expect(void *arg)
{
	const ThrowSpec *s = arg;

	(void) sift_run_in_subxact(throw_fn, (void *) s, run_cx, err_cx, 0);
}

static void
test_commit_and_rollback(void)
{
	bool		ran = false;
	ErrorData  *e;

	reset_state();
	e = sift_run_in_subxact(ok_fn, &ran, run_cx, NULL, 0);
	SIFT_CHECK(e == NULL && ran);
	SIFT_CHECK(subxact_depth == 0 && subxact_commits == 1 && subxact_rollbacks == 0);
	SIFT_CHECK(CurrentMemoryContext == outer_cx);
	SIFT_CHECK(CurrentResourceOwner == outer_owner);

	ran = false;
	reset_state();
	e = sift_run_in_subxact(ok_fn, &ran, run_cx, NULL, SIFT_SUBXACT_ROLLBACK);
	SIFT_CHECK(e == NULL && ran);
	SIFT_CHECK(subxact_depth == 0 && subxact_commits == 0 && subxact_rollbacks == 1);
	SIFT_CHECK(CurrentMemoryContext == outer_cx);
	SIFT_CHECK(CurrentResourceOwner == outer_owner);
}

static void
test_ordinary_error_caught_and_restored(void)
{
	ThrowSpec	s = {.code = ERRCODE_DATA_CORRUPTED,.hold_extra = 1};
	ErrorData  *e;

	reset_state();
	e = sift_run_in_subxact(throw_fn, &s, run_cx, err_cx, 0);
	SIFT_CHECK(e != NULL && e->sqlerrcode == ERRCODE_DATA_CORRUPTED);
	SIFT_CHECK(subxact_depth == 0 && subxact_commits == 0 && subxact_rollbacks == 1);
	SIFT_CHECK(CurrentMemoryContext == outer_cx);
	SIFT_CHECK(CurrentResourceOwner == outer_owner);
	SIFT_CHECK(InterruptHoldoffCount == 2);
	FreeErrorData(e);
}

static void
test_cancels_and_shutdown_rethrow(void)
{
	static const struct
	{
		ThrowSpec	spec;
		int			want_code;
		const char *label;
	} cases[] = {
		{{.code = ERRCODE_QUERY_CANCELED}, ERRCODE_QUERY_CANCELED, "ERRCODE_QUERY_CANCELED"},
		{{.code = ERRCODE_ADMIN_SHUTDOWN}, ERRCODE_ADMIN_SHUTDOWN, "ERRCODE_ADMIN_SHUTDOWN"},
		{{.code = ERRCODE_CRASH_SHUTDOWN}, ERRCODE_CRASH_SHUTDOWN, "ERRCODE_CRASH_SHUTDOWN"},
		{{.code = ERRCODE_CANNOT_CONNECT_NOW}, ERRCODE_CANNOT_CONNECT_NOW, "ERRCODE_CANNOT_CONNECT_NOW"},
		{{.code = ERRCODE_OPERATOR_INTERVENTION}, ERRCODE_OPERATOR_INTERVENTION, "ERRCODE_OPERATOR_INTERVENTION"},
		{{.code = ERRCODE_OUT_OF_MEMORY}, ERRCODE_OUT_OF_MEMORY, "ERRCODE_OUT_OF_MEMORY"},
		{{.code = ERRCODE_DATA_CORRUPTED,.set_cancel = true}, ERRCODE_QUERY_CANCELED, "QueryCancelPending"},
		{{.code = ERRCODE_DATA_CORRUPTED,.set_die = true}, ERRCODE_ADMIN_SHUTDOWN, "ProcDiePending"},
		{{.code = ERRCODE_DATA_CORRUPTED,.set_cancel_only = true}, ERRCODE_DATA_CORRUPTED, "deferred cancel (InterruptPending == 0)"},
		{{.code = ERRCODE_DATA_CORRUPTED,.set_cancel = true,.hold_cancel = true}, ERRCODE_DATA_CORRUPTED, "deferred cancel (QueryCancelHoldoffCount > 0)"},
		{{.code = ERRCODE_DATA_CORRUPTED,.set_cancel = true,.in_crit = true}, ERRCODE_DATA_CORRUPTED, "deferred cancel (CritSectionCount > 0)"},
	};

	for (int i = 0; i < lengthof(cases); i++)
	{
		bool		ok;

		reset_state();
		InterruptHoldoffCount = 0;
		ok = pgshim_try(run_rethrow_expect, (void *) &cases[i].spec);
		SIFT_CHECKF(!ok, "%s must rethrow, not swallow", cases[i].label);
		SIFT_CHECKF(pgshim_sqlstate == cases[i].want_code, "%s: got sqlstate %d, want %d", cases[i].label, pgshim_sqlstate, cases[i].want_code);
		SIFT_CHECKF(subxact_depth == 0 && subxact_rollbacks == 1 && subxact_commits == 0, "%s: subxact not rolled back", cases[i].label);
		SIFT_CHECKF(CurrentMemoryContext == outer_cx, "%s: CurrentMemoryContext not restored", cases[i].label);
		SIFT_CHECKF(CurrentResourceOwner == outer_owner, "%s: CurrentResourceOwner not restored", cases[i].label);
	}
}

typedef struct RethrowArg
{
	ErrorData  *e;
} RethrowArg;

static void
call_subxact_rethrow(void *arg)
{
	RethrowArg *r = arg;

	sift_subxact_rethrow(r->e);
}

static void
test_catch_cancel_flag(void)
{
	static const int codes[] = {ERRCODE_QUERY_CANCELED, ERRCODE_OUT_OF_MEMORY};

	for (int i = 0; i < lengthof(codes); i++)
	{
		ThrowSpec	s = {.code = codes[i]};
		ErrorData  *e;

		reset_state();
		e = sift_run_in_subxact(throw_fn, &s, run_cx, err_cx, SIFT_SUBXACT_CATCH_CANCEL);
		SIFT_CHECK(e != NULL && e->sqlerrcode == codes[i]);
		SIFT_CHECK(subxact_depth == 0 && subxact_rollbacks == 1);
		SIFT_CHECK(CurrentMemoryContext == outer_cx);
		SIFT_CHECK(CurrentResourceOwner == outer_owner);
		SIFT_CHECK(sift_subxact_must_rethrow(e));
		FreeErrorData(e);
	}

	/* Deferred-cancel path via sift_subxact_rethrow() after SIFT_SUBXACT_CATCH_CANCEL */
	{
		ThrowSpec	s = {.code = ERRCODE_DATA_CORRUPTED,.set_cancel = true,.hold_cancel = true};
		ErrorData  *e;
		RethrowArg	r;
		bool		ok;

		reset_state();
		InterruptHoldoffCount = 0;
		e = sift_run_in_subxact(throw_fn, &s, run_cx, err_cx, SIFT_SUBXACT_CATCH_CANCEL);
		SIFT_CHECK(e != NULL && e->sqlerrcode == ERRCODE_DATA_CORRUPTED);
		SIFT_CHECK(sift_subxact_must_rethrow(e));
		r.e = e;
		ok = pgshim_try(call_subxact_rethrow, &r);
		SIFT_CHECK(!ok && pgshim_sqlstate == ERRCODE_DATA_CORRUPTED);
		FreeErrorData(e);
	}
}

int
main(void)
{
	pgshim_error_hook = pgtry_throw;
	test_commit_and_rollback();
	test_ordinary_error_caught_and_restored();
	test_cancels_and_shutdown_rethrow();
	test_catch_cancel_flag();
	pgshim_error_hook = NULL;
	return sift_check_summary();
}
