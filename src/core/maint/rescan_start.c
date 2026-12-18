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
#include "utils/snapmgr.h"

#include "core/maint/rescan_start.h"

void
sift_maint_rescan_database(SiftMaintShmem *m, Oid db)
{
	sift_maint_begin(m);
	sift_maint_db_mark_rescan(m, db);
	sift_maint_end(m);
}

void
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
