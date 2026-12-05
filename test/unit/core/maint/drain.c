/*
 * test/unit/core/maint/drain.c - the hold of core/maint/drain.c on a database whose workers must leave: a statement that runs inside another one (an event trigger, a DO block) takes and lets
 * go its own hold (HELD_MAX deep at most), an error lets go every hold, each hold let go kicks the queue unless maintenance is off (the workers of the database
 * that were put back wait for no one else without a launcher), and the jobs of a database that is gone are forgotten before its hold is let go (the launcher starts no worker for them in between).
 * A kick that fails while an error unwinds, or at exit, is dropped: the error goes on as it was, and every hold is let go before the kick (an error out of memory kicks nothing).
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
			fail_code;
static bool purged_while_held,
			exit_inner,
			kick_fails,
			available = true;
static void (*exit_cb) (int, Datum);
static sigjmp_buf exit_jmp;
static ErrorData copied;

static void
fail(int code)
{
	pgshim_sqlstate = code;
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
	return true;
}

void
sift_maint_db_release(SiftMaintShmem *m, Oid db)
{
	SIFT_CHECK(releases < holds);
	releases++;
}

bool
sift_maint_here_available(void)
{
	return available;
}

SiftMaintKick
sift_maint_kick(SiftMaintShmem *m, const SiftMaintHost *host)
{
	SIFT_CHECKF(kicks < releases, "a kick follows the release of a hold: %d kicks, %d releases", kicks, releases);
	if (kicks++ == 0)
		released_at_kick = releases;
	if (kick_fails)
		fail(ERRCODE_OUT_OF_MEMORY);
	return SIFT_KICK_NONE;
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
before_shmem_exit(pg_on_exit_callback function, Datum arg)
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

/* The error on the stack is pgshim_sqlstate: ereport and ReThrowError set it */
ErrorData *
CopyErrorData(void)
{
	copied = (ErrorData) {.elevel = ERROR,.sqlerrcode = pgshim_sqlstate,.message = "copied"};
	return &copied;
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

/* The statement runs another one inside it, as an event trigger does, until `nested` deep; the innermost one fails with fail_code, or exits (FATAL) with exit_inner */
static void
statement(PlannedStmt *p, const char *q, bool ro, ProcessUtilityContext c, ParamListInfo params, QueryEnvironment *env, DestReceiver *dest, QueryCompletion *qc)
{
	if (depth++ < nested)
		run_drop();
	else if (exit_inner)
	{
		exit_cb(1, (Datum) 0);
		siglongjmp(exit_jmp, 1);
	}
	else if (fail_code != 0)
		fail(fail_code);
	depth--;
}

static void
reset(int n, int code)
{
	holds = releases = kicks = released_at_kick = purges = depth = 0;
	purged_while_held = exit_inner = kick_fails = false;
	nested = n;
	fail_code = code;
}

/* Runs the statement under a PG_TRY: the code of the error that reached it, 0 when none did */
static int
run_caught(void)
{
	volatile int code = 0;

	PG_TRY();
	{
		run_drop();
	}
	PG_CATCH();
	{
		code = pgshim_sqlstate;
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
	code = run_caught();
	SIFT_CHECKF(code == ERRCODE_QUERY_CANCELED, "the error of the statement goes on: sqlstate %d", code);
	SIFT_CHECKF(holds == 3 && releases == 3 && kicks == 3 && nheld == 0, "every hold let go: %d holds, %d releases, %d kicks, %d held", holds, releases, kicks, nheld);
	SIFT_CHECKF(InterruptHoldoffCount == 0 && CurrentMemoryContext == (MemoryContext) 1, "holdoff %u and context given back", InterruptHoldoffCount);
}

/* An error out of memory lets go the hold and kicks nothing: the kick allocates */
static void
test_oom_skips_kick(void)
{
	int			code;

	reset(1, ERRCODE_OUT_OF_MEMORY);
	code = run_caught();
	SIFT_CHECKF(code == ERRCODE_OUT_OF_MEMORY, "the error out of memory goes on: sqlstate %d", code);
	SIFT_CHECKF(holds == 2 && releases == 2 && kicks == 0 && nheld == 0, "holds let go, no kick: %d releases, %d kicks", releases, kicks);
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
	SIFT_CHECKF(CurrentMemoryContext == (MemoryContext) 1, "the context is given back");
	SIFT_CHECKF(InterruptHoldoffCount == 0 && pgshim_sqlstate == 0, "holdoff %u, sqlstate %d after the exit", InterruptHoldoffCount, pgshim_sqlstate);
}

/* Past HELD_MAX nested statements the next one is refused, and the holds of the others are let go */
static void
test_too_deep(void)
{
	volatile bool failed = false;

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
	pgshim_error_hook = pg_re_throw;
	pgshim_keep();
	test_single();
	test_nested();
#ifndef __SANITIZE_THREAD__
	/* one thread; ThreadSanitizer does not find the jmp_buf of a PG_TRY that the ERROR goes to */
	test_nested_error();
	test_kick_fails_on_error();
	test_oom_skips_kick();
	test_exit_releases_all_first();
	test_too_deep();
#endif
	free(objects);
	return sift_check_summary();
}
