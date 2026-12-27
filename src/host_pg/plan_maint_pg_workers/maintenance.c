#include "postgres.h"
#include "datatype/timestamp.h"
#include "executor/instrument.h"
#include "storage/lock.h"
#include "storage/proc.h"
#include "utils/timestamp.h"
#include <sched.h>
#include <signal.h>
#include <sys/resource.h>
#include <unistd.h>
#include "access/heapam.h"
#include "access/multixact.h"
#include "catalog/namespace.h"
#include "catalog/pg_database.h"
#include "commands/dbcommands.h"
#include "commands/defrem.h"
#include "commands/extension.h"
#include "commands/vacuum.h"
#include "funcapi.h"
#include "postmaster/autovacuum.h"
#include "postmaster/interrupt.h"
#include "replication/walsender.h"
#include "replication/walsender_private.h"
#include "storage/procarray.h"
#include "tcop/utility.h"
#include "utils/guc_tables.h"
#include "core/ffi.h"
#include "core/cachebudget.h"
#include "core/runtime.h"
#include "core/scan_types.h"
#include "core/f1/live/live.h"
#include "core/maint/ffi.h"
#include "core/maint/int.h"
#include "core/pg.h"
#include "core/quarantine/ffi.h"
#include "core/sql/inspect_ops.h"
#include "core/test_phase.h"
#include "core/visibility/visibility.h"
#include "host_pg/ffi_pg.h"
#include "host_pg/typed_leaves.h"

extern void sift_rs_maint_vaccleanup_body_cb(void *arg);
extern void sift_rs_maint_online_fallback_body(const SiftMaintOps *ops, Relation index, int elevel);
extern void sift_rs_maint_rel_vac_wait_body(SiftMaintShmem *m, Oid relid);

SiftStatus sift_pg_maint_index_get_relation(int64 i_1, uint64 u_1, uint64 *u_2, uint64 *u_3, SiftErrBuf *err) {
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		Oid			heap = IndexGetRelation((Oid) u_1, true);
		LOCKMODE	mode = (LOCKMODE) i_1;
		(*u_2) = 0;
		SIFT_POINT("sift-maint-f2-before-table-lock");
		if (OidIsValid(heap) && !ConditionalLockRelationOid(heap, mode))
			goto done;
		SIFT_POINT("sift-maint-f2-after-table-lock");
		if (ConditionalLockRelationOid((Oid) u_1, mode)) {
			if (IndexGetRelation((Oid) u_1, true) == heap) {
				(*u_2) = 1;
				(*u_3) = heap;
				goto done;
			}
			UnlockRelationOid((Oid) u_1, mode);
		}
		if (OidIsValid(heap))
			UnlockRelationOid(heap, mode);
		done: ;
	}
	SIFT_HOST_CATCH();
	return status;
}
SiftStatus sift_pg_maint_maint_rescan_database(void *p_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		Relation	pg_db = table_open(DatabaseRelationId, AccessShareLock);
		TableScanDesc scan = table_beginscan_catalog(pg_db, 0, NULL);
		HeapTuple	tup;
		while ((tup = heap_getnext(scan, ForwardScanDirection)) != NULL) {
			Form_pg_database d = (Form_pg_database) GETSTRUCT(tup);
			if (d->datallowconn && !d->datistemplate && !database_is_invalid_form(d))
				sift_maint_rescan_database(p_0, d->oid);
		}
		table_endscan(scan);
		table_close(pg_db, AccessShareLock);
	);
}
SiftStatus sift_pg_maint_sift_pacer_tier(void *p_0, int64 i_1, SiftErrBuf *err) { SIFT_LEAF_TRY(((void (*) (SiftPacerTier)) p_0) ((SiftPacerTier) i_1)); }
SiftStatus sift_pg_maint_cast_node(void *p_0, uint64 *u_1, uint64 *u_2, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		{
			Node	   *stmt = ((PlannedStmt *) p_0)->utilityStmt;
			const char *name = NULL;
			(*u_1) = 0;
			(*u_2) = InvalidOid;
			if (IsA(stmt, RenameStmt) && castNode(RenameStmt, stmt)->renameType == OBJECT_SCHEMA) {
				RenameStmt *rn = castNode(RenameStmt, stmt);
				Oid			ext = get_extension_oid("pg_sift", true), nsp = get_namespace_oid(rn->subname, true);
				if (OidIsValid(ext) && OidIsValid(nsp) && get_extension_schema(ext) == nsp)
					ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("cannot rename schema \"%s\": it holds the objects of extension \"pg_sift\"", rn->subname), errdetail("The functions and the library of the extension look their objects up by the name of the schema.")));
			} else if (IsA(stmt, TransactionStmt) && castNode(TransactionStmt, stmt)->kind == TRANS_STMT_COMMIT_PREPARED)
				(*u_1) = 1;
			else if (IsA(stmt, DropStmt)) {
				DropStmt   *ds = castNode(DropStmt, stmt);
				if (ds->removeType == OBJECT_EXTENSION)
					foreach_node(String, sn, ds->objects)
						if (strcmp(strVal(sn), "pg_sift") == 0)
							(*u_2) = MyDatabaseId;
				(*u_1) = 2;
			} else if (IsA(stmt, DropdbStmt)) {
				name = castNode(DropdbStmt, stmt)->dbname;
				(*u_1) = 3;
			} else if (IsA(stmt, CreatedbStmt)) {
				name = "template1";
				foreach_node(DefElem, opt, castNode(CreatedbStmt, stmt)->options)
					if (strcmp(opt->defname, "template") == 0 && opt->arg != NULL)
						name = defGetString(opt);
			} else if (IsA(stmt, RenameStmt) && castNode(RenameStmt, stmt)->renameType == OBJECT_DATABASE)
				name = castNode(RenameStmt, stmt)->subname;
			else if (IsA(stmt, AlterDatabaseStmt))
				foreach_node(DefElem, opt, castNode(AlterDatabaseStmt, stmt)->options)
					if (strcmp(opt->defname, "tablespace") == 0) {
						name = castNode(AlterDatabaseStmt, stmt)->dbname;
						break;
					}
			if (name != NULL)
				(*u_2) = get_database_oid(name, true);
		}
	);
}
SiftStatus sift_pg_maint_rs_maint_vaccleanup_body_cb(void *p_0, void *p_1, int64 i_1, int64 i_2, uint64 u_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		{
			PG_TRY();
			{
				if (i_1 == 0)
					sift_rs_maint_vaccleanup_body_cb(p_0);
				else if (i_1 == 1)
					sift_rs_maint_online_fallback_body(p_0, p_1, (int) i_2);
				else
					sift_rs_maint_rel_vac_wait_body(p_0, (Oid) u_1);
			}
			PG_CATCH();
			{
				if (i_1 == 1)
					sift_maint_online_fallback(false);
				else
					sift_maint_rel_vacuum_end((Oid) u_1, false, false);
				PG_RE_THROW();
			}
			PG_END_TRY();
		}
	);
}
