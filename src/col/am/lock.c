/*
 * col/am/lock.c - the lock a CREATE INDEX of a sift_col index takes first
 *
 * The build installs the triggers of the change log of its index when it has read the table (col/f1/track/track.c), which takes ShareRowExclusiveLock on the table, and CREATE INDEX holds ShareLock
 * on it all the while: two builds of indexes of one table that run at the same time (a parallel restore) each wait for the other's ShareLock. The event trigger before the statement takes the
 * stronger lock, that conflicts with itself, before the statement takes its own, so the second build waits for the first at the start and holds nothing.
 */
#include "postgres.h"
#include "commands/event_trigger.h"
#include "catalog/namespace.h"
#include "commands/tablecmds.h"
#include "fmgr.h"
#include "lib/stringinfo.h"
#include "nodes/parsenodes.h"
#include "storage/lmgr.h"
#include "storage/lockdefs.h"
#include "storage/proc.h"
#include "storage/procarray.h"
#include "col/am.h"
#include "core/sift.h"

PG_FUNCTION_INFO_V1(sift_col_build_lock);

/*
 * The transactions that hold a lock of the table that conflicts with mode are waited for before the build asks for mode: a request that waits for a long writer queues every writer that comes
 * after it, and a request after the wait waits only for those that began since. It is what PostgreSQL does between the transactions of CREATE INDEX CONCURRENTLY (WaitForLockers): nothing
 * is held and nothing queues while the old writers finish.
 */
void
sift_col_drain_writers(Oid relid, LOCKMODE mode)
{
	LOCKTAG		tag;
	int			count = 0;
	VirtualTransactionId *conflicts;

	SET_LOCKTAG_RELATION(tag, MyDatabaseId, relid);
	conflicts = GetLockConflicts(&tag, mode, &count);
	if (count > 0)
	{
		StringInfoData buf;
		int			shown = 0;

		initStringInfo(&buf);
		for (int i = 0; i < count && shown < 8; i++)
		{
			PGPROC	   *proc = conflicts[i].procNumber != INVALID_PROC_NUMBER ? ProcNumberGetProc(conflicts[i].procNumber) : NULL;
			int			pid = proc != NULL ? proc->pid : 0;

			if (shown > 0)
				appendStringInfoString(&buf, ", ");
			appendStringInfo(&buf, "PID %d (vxid %d/%u)", pid, conflicts[i].procNumber, conflicts[i].localTransactionId);
			shown++;
		}
		if (count > shown)
			appendStringInfo(&buf, ", and %d more", count - shown);
		ereport(WARNING, (errmsg("waiting for %d active writer(s) on %s: %s", count, sift_rel_label(relid), buf.data)));
		pfree(buf.data);
	}
	pfree(conflicts);
	WaitForLockers(tag, mode, false);
}

Datum
sift_col_build_lock(PG_FUNCTION_ARGS)
{
	Node	   *stmt;

	if (!CALLED_AS_EVENT_TRIGGER(fcinfo))
		ereport(ERROR, (errcode(ERRCODE_E_R_I_E_EVENT_TRIGGER_PROTOCOL_VIOLATED), errmsg("not fired by the event trigger manager")));
	stmt = ((EventTriggerData *) fcinfo->context)->parsetree;
	if (IsA(stmt, IndexStmt) && !((IndexStmt *) stmt)->concurrent && strcmp(((IndexStmt *) stmt)->accessMethod, "sift_col") == 0)
		(void) RangeVarGetRelidExtended(((IndexStmt *) stmt)->relation, ShareRowExclusiveLock, RVR_MISSING_OK, RangeVarCallbackOwnsRelation, NULL);
	PG_RETURN_NULL();
}
