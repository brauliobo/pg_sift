/*
 * core/maint/drain.c - see maint_drain.h. A worker stays attached to its database through its naps, and the servers before 19 end only the autovacuum workers of a database that is dropped or
 * copied, so the statement would fail with "being accessed by other users" for as long as a worker naps. The hook holds the database (the launcher starts no worker for it), ends the workers of sift
 * that are attached to it with SIGTERM and waits for them to leave, then runs the statement. DROP EXTENSION pg_sift drains the database the same way: a worker that napped on through it would
 * read the catalogs of an extension that is gone. ALTER DATABASE ... RENAME TO and ... SET TABLESPACE count the other sessions of the database too, so they drain it as well. The jobs queued for the
 * database are forgotten once a statement that ends it ran (a database that is copied, renamed or moved keeps them), and so are the slots of its relations in the registry of the manifests
 * and the lease table (core/shm/manifest.h, core/shm/lease.h): a dropped database runs no hook for each of its relations. They are forgotten while the database is still held, so that the
 * launcher starts no worker for them in between. A statement that runs inside another (an event trigger, a DO block) takes and lets go a hold of its own.
 */
#include "core/maint/sched.h"
#include "core/maint/drain.h"

#include <signal.h>

#include "catalog/namespace.h"
#include "catalog/pg_database.h"
#include "commands/dbcommands.h"
#include "commands/defrem.h"
#include "commands/extension.h"
#include "miscadmin.h"
#include "nodes/parsenodes.h"
#include "pgstat.h"
#include "postmaster/bgworker.h"
#include "storage/ipc.h"
#include "storage/latch.h"
#include "tcop/utility.h"
#include "utils/backend_status.h"
#include "utils/timestamp.h"

#include "core/maint/pacer.h"
#include "core/shm/manifest.h"
#include "core/sift.h"
#include "core/waits.h"

#define SIFT_EXTENSION	"pg_sift"
#define DRAIN_WAIT_US	(5 * USECS_PER_SEC)
#define DRAIN_POLL_MS	10
#define HELD_MAX		8

static ProcessUtility_hook_type prev_utility;
static Oid	held[HELD_MAX];		/* the database each statement that runs holds (InvalidOid: the table was full), the innermost last: let go at its end, or all at exit by a FATAL error that ran no PG_CATCH */
static int	nheld;
static bool exit_hook_set = false;

static bool
drops_sift(DropStmt *stmt)
{
	if (stmt->removeType == OBJECT_EXTENSION)
		foreach_node(String, name, stmt->objects)
			if (strcmp(strVal(name), SIFT_EXTENSION) == 0)
				return true;
	return false;
}

/* The schema of the extension holds the names that its functions and the library look up: it keeps its name */
static void
refuse_schema_rename(Node *stmt)
{
	RenameStmt *rename;
	Oid			ext,
				nsp;

	if (!IsA(stmt, RenameStmt) || (rename = castNode(RenameStmt, stmt))->renameType != OBJECT_SCHEMA)
		return;
	ext = get_extension_oid(SIFT_EXTENSION, true);
	nsp = get_namespace_oid(rename->subname, true);
	if (OidIsValid(ext) && OidIsValid(nsp) && get_extension_schema(ext) == nsp)
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("cannot rename schema \"%s\": it holds the objects of extension \"%s\"", rename->subname, SIFT_EXTENSION),
						errdetail("The functions and the library of the extension look their objects up by the name of the schema.")));
}

static bool
moves_database(AlterDatabaseStmt *stmt)
{
	foreach_node(DefElem, opt, stmt->options)
		if (strcmp(opt->defname, "tablespace") == 0)
			return true;
	return false;
}

/* The database whose workers must leave before the statement runs: the one dropped, copied, renamed or moved, the one that loses the extension */
static Oid
target_db(Node *stmt)
{
	const char *name = NULL;

	if (IsA(stmt, DropStmt))
		return drops_sift(castNode(DropStmt, stmt)) ? MyDatabaseId : InvalidOid;
	if (IsA(stmt, DropdbStmt))
		name = castNode(DropdbStmt, stmt)->dbname;
	else if (IsA(stmt, CreatedbStmt))
	{
		name = "template1";
		foreach_node(DefElem, opt, castNode(CreatedbStmt, stmt)->options)
			if (strcmp(opt->defname, "template") == 0 && opt->arg != NULL)
				name = defGetString(opt);
	}
	else if (IsA(stmt, RenameStmt) && castNode(RenameStmt, stmt)->renameType == OBJECT_DATABASE)
		name = castNode(RenameStmt, stmt)->subname;
	else if (IsA(stmt, AlterDatabaseStmt) && moves_database(castNode(AlterDatabaseStmt, stmt)))
		name = castNode(AlterDatabaseStmt, stmt)->dbname;
	return name == NULL ? InvalidOid : get_database_oid(name, true);
}

/* The jobs queued for a database that is gone, or that has no extension any more, are forgotten; a copy, a rename and a move keep the database and its jobs */
static bool
ends_database_jobs(Node *stmt)
{
	return IsA(stmt, DropStmt) || IsA(stmt, DropdbStmt);
}

/* The workers of sift that are attached to db now: each gets SIGTERM */
static bool
terminate_worker(const SiftBackendActivity *be, void *arg)
{
	const char *type;

	if (be->type != B_BG_WORKER || be->db != *(const Oid *) arg || (type = GetBackgroundWorkerTypeByPid(be->pid)) == NULL || strncmp(type, "sift ", 5) != 0)
		return false;
	(void) kill(be->pid, SIGTERM);
	return true;
}

static int
terminate_workers(Oid db)
{
	return sift_backends_visit(terminate_worker, &db);
}

static void
drain(SiftMaintShmem *m, Oid db)
{
	TimestampTz until = GetCurrentTimestamp() + DRAIN_WAIT_US;

	while (terminate_workers(db) + sift_maint_db_workers(m, db) > 0 && GetCurrentTimestamp() < until)
	{
		(void) WaitLatch(MyLatch, WL_LATCH_SET | WL_TIMEOUT | WL_EXIT_ON_PM_DEATH, DRAIN_POLL_MS, sift_wait_event(SIFT_WAIT_NAP));
		ResetLatch(MyLatch);
		CHECK_FOR_INTERRUPTS();
	}
}

/* Lets go the hold of the innermost statement; true when it held a database. Throws nothing, so an error unwinding or the exit lets go every hold before anything else runs */
static bool
release_hold(void)
{
	Oid			db = held[--nheld];

	if (OidIsValid(db))
		sift_maint_db_release(sift_maint_table(), db);
	return OidIsValid(db);
}

/* The workers of the databases that waited for the hold start now, unless maintenance is off */
static void
kick_if_available(void)
{
	SiftMaintShmem *m = sift_maint_table();

	if (m != NULL && sift_maint_here_available())
		(void) sift_maint_kick(m, &sift_maint_server_host);
}

/* The kick of an error unwinding or of the exit: its own error is dropped, and the launcher starts the waiting workers at its next nap */
static void
kick_quiet(void)
{
	HOLD_INTERRUPTS();
	SIFT_PG_TRY_QUIET();
	{
		kick_if_available();
	}
	SIFT_PG_CATCH_QUIET();
	{
		FlushErrorState();
	}
	SIFT_PG_END_TRY_QUIET();
	RESUME_INTERRUPTS();
}

static void
release_all(int code pg_attribute_unused(), Datum arg pg_attribute_unused())
{
	bool		released = false;

	while (nheld > 0)
		released |= release_hold();
	if (released)
		kick_quiet();
}

static void
hold(SiftMaintShmem *m, Oid db)
{
	if (nheld == HELD_MAX)
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("more than %d nested statements drop, copy or move a database", HELD_MAX),
						errhint("Run the statement outside the event trigger or function that runs it.")));
	if (!exit_hook_set)
		before_shmem_exit(release_all, (Datum) 0);
	exit_hook_set = true;
	held[nheld++] = sift_maint_db_hold(m, db) ? db : InvalidOid;
}

static void
drain_utility(PlannedStmt *pstmt, const char *queryString, bool readOnlyTree, ProcessUtilityContext context, ParamListInfo params, QueryEnvironment *queryEnv, DestReceiver *dest,
			  QueryCompletion *qc)
{
	Oid			db = target_db(pstmt->utilityStmt);
	SiftMaintShmem *m = OidIsValid(db) ? sift_maint_table() : NULL;
	MemoryContext cx;
	uint32		holdoff;

	refuse_schema_rename(pstmt->utilityStmt);
	if (m == NULL)
	{
		(prev_utility ? prev_utility : standard_ProcessUtility) (pstmt, queryString, readOnlyTree, context, params, queryEnv, dest, qc);
		return;
	}
	hold(m, db);
	cx = CurrentMemoryContext;
	holdoff = InterruptHoldoffCount;
	PG_TRY();
	{
		drain(m, db);
		(prev_utility ? prev_utility : standard_ProcessUtility) (pstmt, queryString, readOnlyTree, context, params, queryEnv, dest, qc);
		if (ends_database_jobs(pstmt->utilityStmt))
		{
			sift_maint_db_purge(m, db);
			sift_shm_manifest_invalidate_db(db);
			if (IsA(pstmt->utilityStmt, DropdbStmt))
				sift_pacer_forget_db(db);
		}
	}
	PG_CATCH();
	{
		bool		held_db = release_hold();
		ErrorData  *err;

		if (!held_db || geterrcode() == ERRCODE_OUT_OF_MEMORY)
			PG_RE_THROW();
		InterruptHoldoffCount = holdoff;
		MemoryContextSwitchTo(cx);
		err = CopyErrorData();
		FlushErrorState();
		kick_quiet();
		ReThrowError(err);
	}
	PG_END_TRY();
	if (release_hold())
		kick_if_available();
}

void
sift_maint_drain_install(void)
{
	prev_utility = ProcessUtility_hook;
	ProcessUtility_hook = drain_utility;
}
