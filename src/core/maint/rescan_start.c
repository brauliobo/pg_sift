/*
 * core/maint/rescan_start.c - the requests a restart lost with the queue in shared memory, found again: a database is marked for a rescan
 * (sift_maint_rescan_db), which enqueues what each of its relations owes. The launcher marks every database that takes connections when it
 * starts; without a launcher, the backend that makes the queue marks its own.
 */
#include "postgres.h"

#include "access/heapam.h"
#include "access/htup_details.h"
#include "access/table.h"
#include "access/tableam.h"
#include "access/xact.h"
#include "catalog/pg_database.h"
#include "commands/dbcommands.h"
#include "postmaster/bgworker.h"
#include "postmaster/interrupt.h"
#include "storage/ipc.h"
#include "tcop/tcopprot.h"
#include "utils/snapmgr.h"

#include "core/build_guard.h"
#include "core/maint/rescan_start.h"
#include "core/shm/dsmreg.h"

void
sift_maint_rescan_database(SiftMaintShmem *m, Oid db)
{
	sift_maint_begin(m);
	sift_maint_db_mark_rescan(m, db);
	sift_maint_end(m);
}

static void
sift_maint_rescan_every_database(SiftMaintShmem *m)
{
	Relation	pg_database;
	TableScanDesc scan;
	HeapTuple	tup;

	StartTransactionCommand();
	PushActiveSnapshot(GetTransactionSnapshot());
	pg_database = table_open(DatabaseRelationId, AccessShareLock);
	scan = table_beginscan_catalog(pg_database, 0, NULL);
	while ((tup = heap_getnext(scan, ForwardScanDirection)) != NULL)
	{
		Form_pg_database d = (Form_pg_database) GETSTRUCT(tup);

		if (d->datallowconn && !d->datistemplate && !database_is_invalid_form(d))
			sift_maint_rescan_database(m, d->oid);
	}
	table_endscan(scan);
	table_close(pg_database, AccessShareLock);
	PopActiveSnapshot();
	CommitTransactionCommand();
}

bool
sift_maint_spawn_dynamic(const char *fn, const char *name, const char *type, Oid db, const SiftMaintTicket *t)
{
	BackgroundWorker bw = {0};

	bw.bgw_flags = BGWORKER_SHMEM_ACCESS | BGWORKER_BACKEND_DATABASE_CONNECTION;
#ifdef BGWORKER_INTERRUPTIBLE
	bw.bgw_flags |= BGWORKER_INTERRUPTIBLE;
#endif
	bw.bgw_start_time = BgWorkerStart_RecoveryFinished;
	bw.bgw_restart_time = BGW_NEVER_RESTART;
	snprintf(bw.bgw_library_name, BGW_MAXLEN, "pg_sift");
	snprintf(bw.bgw_function_name, BGW_MAXLEN, "%s", fn);
	snprintf(bw.bgw_name, BGW_MAXLEN, "%s", name);
	strlcpy(bw.bgw_type, type, BGW_MAXLEN);
	bw.bgw_main_arg = ObjectIdGetDatum(db);
	if (t != NULL)
		memcpy(bw.bgw_extra, t, sizeof(*t));
	strlcpy(bw.bgw_extra + SIFT_BGW_BUILD_OFFSET, sift_dsm_code_id(), SIFT_DSM_CODE_ID_BYTES);
	return RegisterDynamicBackgroundWorker(&bw, NULL);
}

void
sift_maint_startup_rescan_main(Datum main_arg pg_attribute_unused())
{
	SiftMaintShmem *m;
	uint32		launcher;

	pqsignal(SIGTERM, die);
	pqsignal(SIGHUP, SignalHandlerForConfigReload);
	BackgroundWorkerUnblockSignals();
	sift_maint_check_worker_build();
	if ((m = sift_maint_table()) == NULL)
		proc_exit(0);
	BackgroundWorkerInitializeConnection(NULL, NULL, 0);
	sift_shm_exit_after_connect();
	sift_maint_rescan_every_database(m);
	if ((launcher = pg_atomic_read_u32(&m->launcher)) != 0)
		sift_maint_server_host.wake((int) launcher - 1);
	proc_exit(0);
}
