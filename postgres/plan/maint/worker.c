#include "postgres.h"
#include "agg/ffi.h"
#include "agg/expr/pg.h"
#include "postgres/pg_plan.h"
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
#include "core/f1/page.h"
#include "core/maint/ffi.h"
#include "core/pg.h"
#include "core/span.h"
#include "postgres/ffi.h"
#include "postgres/callbacks/plan.h"
static inline void sift_bytes_init(SiftBytes *b, MemoryContext cx) {
	memset(b, 0, sizeof(*b));
	b->cx = cx;
}
AP_PG_CALL(sift_ap_plan_resolver, (void *plan, void *out, SiftErrBuf *err),
    *(SiftAggResolver *) out = (SiftAggResolver) {.column = sift_agg_resolve_column, .ctx = plan})
AP_PG_CALL(sift_ap_pipe_sink, (void *pipe, void *batch, void *keys, void *args, SiftErrBuf *err),
    SiftAggPipe *p = pipe;
    p->sink(p->sink_arg, batch, keys, args))
AP_PG_CALL(sift_ap_quals_keys, (void *ops, void *quals, void *keys, void *count, bool *out, SiftErrBuf *err),
	*out = ((SiftZoneOps *) ops)->quals_keys(quals, keys, count))
AP_PG_CALL(sift_ap_zone_compile, (void *ops, void *heap, void *index_quals, void *json_quals, void *context, void **out, SiftErrBuf *err),
	*out = ((SiftZoneOps *) ops)->compile_quals(heap, index_quals, json_quals, context))
AP_PG_CALL(sift_ap_zone_bind, (void *ops, void *heap, void *quals, void *econtext, SiftErrBuf *err),
	((SiftZoneOps *) ops)->bind_quals(heap, quals, econtext))
AP_PG_CALL(sift_ap_key_members,
		   (void *ops, void *heap, void *index_rel, int ord, void *snap,
			uint32 key_type, void *keys, int nkeys, uint32 member_type,
			void *quals, int nquals, void *context, bool by_key,
			void *members, void *router, SiftErrBuf *err),
		   ((SiftScopeOps *) ops)->key_members(heap, index_rel, ord, snap,
											  key_type, keys, nkeys,
											  member_type, quals, nquals,
											  context, by_key, members,
											  router))
AP_PG_CALL(sift_ap_router_counts, (void *ops, void *router, void *kept, void *total, SiftErrBuf *err),
	((SiftScopeOps *) ops)->router_counts(router, kept, total))
AP_PG_CALL(sift_ap_range_prune, (void *ops, uint32 index_oid, void *quals, double *out, SiftErrBuf *err),
	*out = !ops || !((SiftStoreOps *) ops)->range_prune ? 1.0 : ((SiftStoreOps *) ops)->range_prune(index_oid, quals))
AP_PG_CALL(sift_ap_preagg_answered, (void *ops, uint32 relid, bool is_table, void *spec, void *quals, double *out, SiftErrBuf *err),
	*out = ((SiftPreaggOps *) ops)->answered(relid, is_table, spec, quals))
AP_PG_CALL(sift_ap_keeps_cubes, (void *ops, uint32 relid, bool is_table, bool *out, SiftErrBuf *err),
	*out = ops && ((SiftPreaggOps *) ops)->keeps_cubes && ((SiftPreaggOps *) ops)->keeps_cubes(relid, is_table))
AP_PG_CALL(sift_ap_probe_members, (void *ops, void *index_rel, void *summary, int ord, void *snap, void *keys, int nkeys, void *members, int nmembers, void *keep, bool *out, SiftErrBuf *err),
	*out = ((SiftScopeOps *) ops)->probe_members(index_rel, summary, ord, snap, keys, nkeys, members, nmembers, keep))
AP_PG_CALL(sift_ap_ensure_col, (void *ops, uint32 col, SiftErrBuf *err),
	if (((SiftCardStatsView *) ops)->ensure_col) ((SiftCardStatsView *) ops)->ensure_col(ops, col))
AP_PG_CALL(sift_ap_connection, (void *ops, void *heap, void *index_rel, int16 fk, uint32 parent, int16 key, void *parent_index, int *out, SiftErrBuf *err),
	*out = ((SiftConnOps *) ops)->conn(heap, index_rel, fk, parent, key, parent_index))
AP_PG_CALL(sift_ap_connection_proof, (void *ops, void *index_rel, int connection, void *stamp, void *clean, void **out, SiftErrBuf *err),
	*out = (void *) ((SiftConnOps *) ops)->proof(index_rel, connection, stamp, clean))
AP_PG_CALL(sift_ap_source_next, (void *ops, void *batch, bool *out, SiftErrBuf *err),
	*out = ((SiftAggSource *) ops)->next(ops, batch))
AP_PG_CALL(sift_ap_source_raise, (void *ops, int col, uint64 tag, SiftErrBuf *err),
	((SiftAggSource *) ops)->raise(ops, col, tag))
AP_PG_CALL(sift_ap_source_finish, (void *ops, SiftErrBuf *err),
	((SiftAggSource *) ops)->close(ops))
AP_PG_CALL(sift_ap_store_schema, (void *ops, uint32 relid, bool is_table, void *schema, bool *out, SiftErrBuf *err),
	*out = ((SiftStoreOps *) ops)->schema && ((SiftStoreOps *) ops)->schema(relid, is_table, schema))
AP_PG_CALL(sift_ap_scope_readable, (void *ops, void *rel, bool *out, SiftErrBuf *err),
	*out = ((SiftScopeOps *) ops)->readable && ((SiftScopeOps *) ops)->readable(rel))
AP_PG_CALL(sift_ap_scope_count, (void *ops, void *rel, int *out, SiftErrBuf *err),
	*out = ((SiftScopeOps *) ops)->nscopes(rel))
AP_PG_CALL(sift_ap_scope_topk, (void *ops, void *root, void *input_rel, void *output_rel, SiftErrBuf *err),
	if (ops && ((SiftScopeOps *) ops)->topk_paths) ((SiftScopeOps *) ops)->topk_paths(root, input_rel, output_rel))
AP_PG_CALL(sift_ap_scope_upper, (void *ops, void *root, void *input_rel, void *output_rel, void *extra, SiftErrBuf *err),
	if (ops && ((SiftScopeOps *) ops)->upper_paths) ((SiftScopeOps *) ops)->upper_paths(root, input_rel, output_rel, extra))
AP_PG_CALL(sift_ap_leading_attribute, (void *ops, uint32 relid, bool is_table, int *out, SiftErrBuf *err),
	*out = ((SiftOrderOps *) ops)->lead_att(relid, is_table))
AP_PG_CALL(sift_ap_resolve_column, (void *ops, void *expr, bool numeric, void *column, bool *out, SiftErrBuf *err),
	*out = ((SiftAggResolver *) ops)->column(((SiftAggResolver *) ops)->ctx, expr, numeric, column))
AP_PG_CALL(
	sift_ap_register_qual, (void *x0, void *x1, ApRegistration *out, SiftErrBuf *err), AggPlan *p = x0;
	SiftClause *cl = palloc(sizeof(SiftClause));
	SiftBytes canon;
	sift_bytes_init(&canon, CurrentMemoryContext);
	if (sift_agg_clause_make_params(CurrentMemoryContext, x1, &p->spec, cl, &canon)) {
		out->ok = 1;
		out->id = (uint64) (int64) sift_freg_add(p->freg, canon.buf, canon.len);
	} else {
		*out = (ApRegistration){0};
	})
AP_PG_CALL(sift_ap_scope_layout, (void * x0, void * x1, int x2, void * x3, bool *out, SiftErrBuf *err), *out=((const SiftScopeOps *) x0)->layout(x1, (int) x2, x3))
#define sift_rs_maint_vaccleanup_body_cb ((void (*)(void *arg)) sift_vtbl_runtime_host_pg[69])
#define sift_rs_maint_online_fallback_body ((void (*)(const SiftMaintOps *ops, Relation index, int elevel)) sift_vtbl_runtime_host_pg[59])
#define sift_rs_maint_rel_vac_wait_body ((void (*)(Oid relid)) sift_vtbl_runtime_host_pg[65])
SiftStatus sift_pg_maint_index_get_relation(int64 i_1, uint64 u_1, uint64 *u_2, uint64 *u_3, SiftErrBuf *err) { SIFT_LEAF_TRY(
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
	); }
SiftStatus sift_pg_maint_maint_rescan_database(SiftErrBuf *err) { SIFT_LEAF_TRY(
		Relation	pg_db = table_open(DatabaseRelationId, AccessShareLock);
		TableScanDesc scan = table_beginscan_catalog(pg_db, 0, NULL);
		HeapTuple	tup;
		while ((tup = heap_getnext(scan, ForwardScanDirection)) != NULL) {
			Form_pg_database d = (Form_pg_database) GETSTRUCT(tup);
			if (d->datallowconn && !d->datistemplate && !database_is_invalid_form(d))
				sift_maint_rescan_database(d->oid);
		}
		table_endscan(scan);
		table_close(pg_db, AccessShareLock);
	); }
SiftStatus sift_pg_maint_cast_node(void *p_0, uint64 *u_1, uint64 *u_2, SiftErrBuf *err) { SIFT_LEAF_TRY( {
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
	); }
SiftStatus sift_pg_maint_rs_maint_vaccleanup_body_cb(void *p_0, void *p_1, int64 i_1, int64 i_2, uint64 u_1, SiftErrBuf *err) { SIFT_LEAF_TRY( {
			PG_TRY();
			{
				if (i_1 == 0)
					sift_rs_maint_vaccleanup_body_cb(p_0);
				else if (i_1 == 1)
					sift_rs_maint_online_fallback_body(p_0, p_1, (int) i_2);
				else
					sift_rs_maint_rel_vac_wait_body((Oid) u_1);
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
	); }
