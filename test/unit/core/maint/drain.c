/*
 * test/unit/core/maint/drain.c - the hold of core/maint/drain.c on a database whose workers must leave: a statement that runs inside another one (an event trigger, a DO block) takes and lets
 * go its own hold (HELD_MAX deep at most), an error lets go every hold, each hold let go kicks the queue unless maintenance is off (the workers of the database
 * that were put back wait for no one else without a launcher), and the jobs of a database that is gone are forgotten before its hold is let go (the launcher starts no worker for them in between).
 * A kick that fails while an error unwinds, or at exit, is dropped: the error goes on as it was, and every hold is let go before the kick (an error out of memory, or one of a
 * statement that held no database, kicks nothing and copies nothing: it goes on as it is).
 */
#include "postgres.h"

#include "core/maint/drain.c"

#include "test/common/check.h"
#include "test/common/pgshim.h"

sigjmp_buf *PG_exception_stack;
ErrorContextCallback *error_context_stack;
Oid			MyDatabaseId = 5;
volatile uint32 InterruptHoldoffCount;
ProcessUtility_hook_type ProcessUtility_hook;
static Latch latch;
struct Latch *MyLatch = &latch;

static SiftMaintShmem table;
const SiftMaintHost sift_maint_server_host;
static int	holds,
			releases,
			kicks,
			released_at_kick,
			purges,
			nested,
			depth,
			fail_code,
			copies,
			rethrows,
			kick_bad,
			rethrow_bad,
			level_holdoff = -1;
static uint32 kick_holdoff,
			rethrow_holdoff,
			caught_holdoff;
static MemoryContext kick_cx,
			rethrow_cx,
			caught_cx;
static bool purged_while_held,
			exit_inner,
			kick_fails,
			table_full,
			available = true;
static void (*exit_cb) (int, Datum);
static sigjmp_buf exit_jmp;
static ErrorData copied;

#define STATEMENT_CONTEXT ((MemoryContext) 1)
#define ERROR_CONTEXT ((MemoryContext) 2)

/* As errfinish does: the error leaves interrupts held by no one and the context switched to ErrorContext */
static void
fail(int code)
{
	pgshim_sqlstate = code;
	InterruptHoldoffCount = 0;
	CurrentMemoryContext = ERROR_CONTEXT;
	siglongjmp(*PG_exception_stack, 1);
}

SiftMaintShmem *
sift_maint_table(void)
{
	return &table;
}

bool
sift_maint_db_hold(SiftMaintShmem *m, Oid db)
{
	holds++;
	return !table_full;
}

void
sift_maint_db_release(SiftMaintShmem *m, Oid db)
{
	SIFT_CHECK(releases < holds);
	releases++;
}

void
sift_maint_wake_here(void)
{
	if (!available)
		return;
	SIFT_CHECKF(kicks < releases, "a kick follows the release of a hold: %d kicks, %d releases", kicks, releases);
	if (kicks++ == 0)
		released_at_kick = releases;
	kick_holdoff = InterruptHoldoffCount;
	kick_cx = CurrentMemoryContext;
	if (level_holdoff >= 0)
		kick_bad += kick_holdoff != (uint32) level_holdoff + 1 || kick_cx != STATEMENT_CONTEXT;
	if (kick_fails)
		fail(ERRCODE_OUT_OF_MEMORY);
}

int
sift_maint_db_workers(SiftMaintShmem *m, Oid db)
{
	return 0;
}

void
sift_maint_db_purge(SiftMaintShmem *m, Oid db)
{
	purges++;
	purged_while_held = holds > releases;
}

void
sift_shm_manifest_invalidate_db(Oid db)
{
}

void
sift_shm_register_before_exit(pg_on_exit_callback function, Datum arg)
{
	exit_cb = function;
}

int
sift_backends_visit(SiftBackendVisit visit, void *arg)
{
	return 0;
}

TimestampTz
GetCurrentTimestamp(void)
{
	return 0;
}

void
pg_re_throw(void)
{
	siglongjmp(*PG_exception_stack, 1);
}

/* errfinish of an ERROR (ereport, ReThrowError): kept with the holdoff and context it ran with, it leaves them as fail does. level_holdoff >= 0 checks each one */
static void
errfinish_throw(void)
{
	rethrows++;
	rethrow_holdoff = InterruptHoldoffCount;
	rethrow_cx = CurrentMemoryContext;
	if (level_holdoff >= 0)
		rethrow_bad += rethrow_holdoff != (uint32) level_holdoff || rethrow_cx != STATEMENT_CONTEXT;
	InterruptHoldoffCount = 0;
	CurrentMemoryContext = ERROR_CONTEXT;
	siglongjmp(*PG_exception_stack, 1);
}

/* The error on the stack is pgshim_sqlstate: ereport and ReThrowError set it */
ErrorData *
CopyErrorData(void)
{
	SIFT_CHECKF(CurrentMemoryContext != ERROR_CONTEXT, "the error is copied out of ErrorContext");
	copies++;
	copied = (ErrorData) {.elevel = ERROR,.sqlerrcode = pgshim_sqlstate,.message = "copied"};
	return &copied;
}

int
geterrcode(void)
{
	return pgshim_sqlstate;
}

void
FlushErrorState(void)
{
	pgshim_sqlstate = 0;
}

static String ext_name = {.type = T_String,.sval = "pg_sift"};
static DropStmt drop_ext = {.type = T_DropStmt,.removeType = OBJECT_EXTENSION};
static PlannedStmt pstmt = {.type = T_PlannedStmt,.utilityStmt = (Node *) &drop_ext};

static void
run_drop(void)
{
	drain_utility(&pstmt, "DROP EXTENSION pg_sift", false, PROCESS_UTILITY_TOPLEVEL, NULL, NULL, NULL, NULL);
}

/* The statement runs another one inside it, as an event trigger does, until `nested` deep; the innermost one fails with fail_code, or exits (FATAL, no handler left) with exit_inner */
static void
statement(PlannedStmt *p, const char *q, bool ro, ProcessUtilityContext c, ParamListInfo params, QueryEnvironment *env, DestReceiver *dest, QueryCompletion *qc)
{
	if (depth++ < nested)
		run_drop();
	else if (exit_inner)
	{
		PG_exception_stack = NULL;
		exit_cb(1, (Datum) 0);
		SIFT_CHECKF(PG_exception_stack == NULL, "the exit gives back the empty stack of handlers");
		siglongjmp(exit_jmp, 1);
	}
	else if (fail_code != 0)
		fail(fail_code);
	depth--;
}

static void
reset(int n, int code)
{
	holds = releases = kicks = released_at_kick = purges = depth = copies = rethrows = kick_bad = rethrow_bad = 0;
	kick_holdoff = rethrow_holdoff = caught_holdoff = 0;
	kick_cx = rethrow_cx = caught_cx = NULL;
	level_holdoff = -1;
	purged_while_held = exit_inner = kick_fails = table_full = false;
	nested = n;
	fail_code = code;
}

/* Runs the statement under a PG_TRY: the code of the error that reached it, 0 when none did. The holdoff and context the error reached it with are kept, then given back */
static int
run_caught(void)
{
	volatile int code = 0;
	uint32		holdoff = InterruptHoldoffCount;

	PG_TRY();
	{
		run_drop();
	}
	PG_CATCH();
	{
		code = pgshim_sqlstate;
		caught_holdoff = InterruptHoldoffCount;
		caught_cx = CurrentMemoryContext;
		InterruptHoldoffCount = holdoff;
		MemoryContextSwitchTo(STATEMENT_CONTEXT);
		FlushErrorState();
	}
	PG_END_TRY();
	return code;
}

static void
test_single(void)
{
	reset(0, 0);
	run_drop();
	SIFT_CHECKF(holds == 1 && releases == 1 && kicks == 1 && purges == 1, "one hold, let go, kicked: %d holds, %d releases, %d kicks", holds, releases, kicks);
	SIFT_CHECKF(purged_while_held, "the jobs of the database are forgotten while it is still held");
	reset(0, 0);
	available = false;
	run_drop();
	available = true;
	SIFT_CHECKF(releases == 1 && kicks == 0, "no kick while maintenance is off: %d kicks", kicks);
}

static void
test_nested(void)
{
	reset(3, 0);
	run_drop();
	SIFT_CHECKF(holds == 4 && releases == 4 && kicks == 4, "every nested statement lets go its own hold: %d holds, %d releases, %d kicks", holds, releases, kicks);
	SIFT_CHECKF(purges == 4, "each statement forgets the jobs: %d purges", purges);
}

static void
test_nested_error(void)
{
	reset(2, ERRCODE_QUERY_CANCELED);
	SIFT_CHECK(run_caught() == ERRCODE_QUERY_CANCELED);
	SIFT_CHECKF(holds == 3 && releases == 3 && kicks == 3 && purges == 0, "an error lets go every hold and forgets no job: %d holds, %d releases, %d purges", holds, releases, purges);
	SIFT_CHECK(exit_cb != NULL);
	exit_cb(1, (Datum) 0);
	SIFT_CHECKF(releases == 3, "the exit lets go nothing twice: %d releases", releases);
}

/* A kick that fails while an error unwinds is dropped at each level: the error of the statement reaches the caller as it was, and every hold is let go */
static void
test_kick_fails_on_error(void)
{
	int			code;

	reset(2, ERRCODE_QUERY_CANCELED);
	kick_fails = true;
	level_holdoff = 1;
	InterruptHoldoffCount = 1;
	code = run_caught();
	InterruptHoldoffCount = 0;
	SIFT_CHECKF(code == ERRCODE_QUERY_CANCELED, "the error of the statement goes on: sqlstate %d", code);
	SIFT_CHECKF(holds == 3 && releases == 3 && kicks == 3 && nheld == 0, "every hold let go: %d holds, %d releases, %d kicks, %d held", holds, releases, kicks, nheld);
	SIFT_CHECKF(copies == 3 && rethrows == 3, "each level copies the error and throws it again: %d copies, %d rethrows", copies, rethrows);
	SIFT_CHECKF(kick_bad == 0 && kick_holdoff == 2 && kick_cx == STATEMENT_CONTEXT, "each kick runs with interrupts held, in the statement's context: %d off, last holdoff %u", kick_bad,
				kick_holdoff);
	SIFT_CHECKF(rethrow_bad == 0 && rethrow_holdoff == 1 && rethrow_cx == STATEMENT_CONTEXT, "each level throws again with its holdoff and context given back: %d off, last holdoff %u",
				rethrow_bad, rethrow_holdoff);
	SIFT_CHECKF(caught_holdoff == 0 && caught_cx == ERROR_CONTEXT, "the error reaches the caller as errfinish leaves it: holdoff %u", caught_holdoff);
}

/* An error out of memory lets go the hold and kicks nothing: the kick allocates */
static void
test_oom_skips_kick(void)
{
	int			code;

	reset(1, ERRCODE_OUT_OF_MEMORY);
	InterruptHoldoffCount = 1;
	code = run_caught();
	InterruptHoldoffCount = 0;
	SIFT_CHECKF(code == ERRCODE_OUT_OF_MEMORY, "the error out of memory goes on: sqlstate %d", code);
	SIFT_CHECKF(holds == 2 && releases == 2 && kicks == 0 && nheld == 0, "holds let go, no kick: %d releases, %d kicks", releases, kicks);
	SIFT_CHECKF(copies == 0 && rethrows == 0, "the error out of memory is not copied: %d copies, %d rethrows", copies, rethrows);
	SIFT_CHECKF(caught_holdoff == 0 && caught_cx == ERROR_CONTEXT, "the error goes on with its holdoff and ErrorContext untouched: holdoff %u", caught_holdoff);
}

/* The error of a statement that held no database (the table of holds was full) goes on as it is: no kick, no copy */
static void
test_unheld_error_rethrows(void)
{
	int			code;

	reset(1, ERRCODE_QUERY_CANCELED);
	table_full = true;
	InterruptHoldoffCount = 1;
	code = run_caught();
	InterruptHoldoffCount = 0;
	SIFT_CHECKF(code == ERRCODE_QUERY_CANCELED && nheld == 0, "the error goes on: sqlstate %d, %d held", code, nheld);
	SIFT_CHECKF(releases == 0 && kicks == 0 && copies == 0 && rethrows == 0, "nothing let go, kicked, copied or thrown again: %d releases, %d kicks, %d copies, %d rethrows", releases,
				kicks, copies, rethrows);
	SIFT_CHECKF(caught_holdoff == 0 && caught_cx == ERROR_CONTEXT, "the error goes on with its holdoff and ErrorContext untouched: holdoff %u", caught_holdoff);
}

/* A FATAL error leaves the holds to the exit: it lets go all of them before one kick, and drops the error of that kick */
static void
test_exit_releases_all_first(void)
{
	sigjmp_buf *stack = PG_exception_stack;

	reset(2, 0);
	exit_inner = kick_fails = true;
	if (sigsetjmp(exit_jmp, 0) == 0)
		run_drop();
	PG_exception_stack = stack;
	SIFT_CHECKF(holds == 3 && releases == 3 && nheld == 0, "the exit lets go every hold: %d holds, %d releases", holds, releases);
	SIFT_CHECKF(kicks == 1 && released_at_kick == 3, "one kick after every hold is let go: %d kicks, %d released before", kicks, released_at_kick);
	SIFT_CHECKF(CurrentMemoryContext == STATEMENT_CONTEXT, "the context is given back");
	SIFT_CHECKF(InterruptHoldoffCount == 0 && pgshim_sqlstate == 0, "holdoff %u, sqlstate %d after the exit", InterruptHoldoffCount, pgshim_sqlstate);
}

/* Past HELD_MAX nested statements the next one is refused, and the holds of the others are let go */
static void
test_too_deep(void)
{
	bool		failed;

	reset(HELD_MAX, 0);
	failed = run_caught() == ERRCODE_PROGRAM_LIMIT_EXCEEDED;
	SIFT_CHECKF(failed && holds == HELD_MAX && releases == HELD_MAX, "too deep: %d holds, %d releases", holds, releases);
}

int
main(void)
{
	List	   *objects = calloc(1, offsetof(List, initial_elements) + sizeof(ListCell));

	*objects = (List) {.type = T_List,.length = 1,.max_length = 1,.elements = objects->initial_elements};
	objects->elements[0].ptr_value = &ext_name;
	drop_ext.objects = objects;
	prev_utility = statement;
	pgshim_error_hook = errfinish_throw;
	pgshim_keep();
	test_single();
	test_nested();
#ifndef __SANITIZE_THREAD__
	/* one thread; ThreadSanitizer does not find the jmp_buf of a PG_TRY that the ERROR goes to */
	test_nested_error();
	test_kick_fails_on_error();
	test_oom_skips_kick();
	test_unheld_error_rethrows();
	test_exit_releases_all_first();
	test_too_deep();
#endif
	free(objects);
	return sift_check_summary();
}

/* Explicit unreached in-tree test doubles (not autostubbed) */
void sift_pacer_forget_db(Oid db) { pgshim_unreached("sift_pacer_forget_db"); }
