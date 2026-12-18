/*
 * core/build_guard.c - see build_guard.h
 *
 * sift.session_build is a setting, not a field of each shared struct, so that it reaches every parallel worker the same way (the parallel contexts of pg_sift, and the
 * executor's, whose shared memory the custom scans and the table and index access methods lay out): PostgreSQL restores a leader's settings in its worker before the worker
 * runs any of its code. A leader whose build predates the setting sends none, and its worker finds the empty default: another build too.
 */
#include "postgres.h"

#include "access/parallel.h"
#include "executor/executor.h"
#include "utils/guc.h"

#include "core/build_guard.h"

static char *session_build = "";
static ExecutorStart_hook_type prev_executor_start;

static void
refuse(const char *other)
{
	ereport(ERROR,
			(errcode(ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE),
			 errmsg("pg_sift build %s of this worker differs from build %s of the process that started it", sift_library_build(), other[0] ? other : "(unknown)"),
			 errdetail("The file of the pg_sift library was replaced while the server was running."),
			 errhint("Restart PostgreSQL after installing or upgrading pg_sift.")));
}

void
sift_parallel_check_build(void)
{
	if (IsParallelWorker() && strcmp(session_build, sift_library_build()) != 0)
		refuse(session_build);
}

void
sift_bgw_stamp_build(BackgroundWorker *bw)
{
	strlcpy(bw->bgw_extra + SIFT_BGW_BUILD_OFFSET, sift_library_build(), SIFT_DSM_CODE_ID_BYTES);
}

void
sift_bgw_check_build(void)
{
	const char *build = MyBgworkerEntry->bgw_extra + SIFT_BGW_BUILD_OFFSET;

	if (strncmp(build, sift_library_build(), SIFT_DSM_CODE_ID_BYTES) != 0)
		refuse(pnstrdup(build, SIFT_DSM_CODE_ID_BYTES - 1));
}

/* The executor of a parallel worker builds the plan's nodes, which read what their leader shared, after ExecutorStart */
static void
guard_executor_start(QueryDesc *queryDesc, int eflags)
{
	sift_parallel_check_build();
	if (prev_executor_start)
		prev_executor_start(queryDesc, eflags);
	else
		standard_ExecutorStart(queryDesc, eflags);
}

/* Only pg_sift sets it: a leader in _PG_init, a worker when it restores its leader's settings */
static bool
session_build_check(char **newval, void **extra, GucSource source)
{
	if (source == PGC_S_DEFAULT || source == PGC_S_OVERRIDE)
		return true;
	GUC_check_errdetail("pg_sift sets it to the build the session loaded.");
	return false;
}

void
sift_build_guard_init(void)
{
	DefineCustomStringVariable("sift.session_build",
							   "The build of pg_sift this session loaded; its parallel workers must run the same one.",
							   NULL, &session_build, "", PGC_SUSET,
							   GUC_NO_SHOW_ALL | GUC_NOT_IN_SAMPLE | GUC_NO_RESET | GUC_NO_RESET_ALL | GUC_DISALLOW_IN_FILE | GUC_DISALLOW_IN_AUTO_FILE,
							   session_build_check, NULL, NULL);
	SetConfigOption("sift.session_build", sift_library_build(), PGC_SUSET, PGC_S_OVERRIDE);
	prev_executor_start = ExecutorStart_hook;
	ExecutorStart_hook = guard_executor_start;
}
