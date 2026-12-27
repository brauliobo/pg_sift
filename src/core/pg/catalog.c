#include "postgres.h"
#include "catalog/index.h"
#include "commands/defrem.h"
#include "catalog/heap.h"
#include "catalog/indexing.h"
#include "commands/trigger.h"
#include "commands/tablecmds.h"
#include "col/scope/ffi.h"
#include "core/compat.h"
#include "host_pg/ffi_pg.h"

SIFT_PG_LEAF(sift_entry_pg_catalog_update, (void *arg_p0, void *arg_p1, SiftErrBuf *err)) {
	CatalogTupleUpdate(arg_p0, &((HeapTuple) arg_p1)->t_self, arg_p1);
} SIFT_PG_END
SIFT_PG_LEAF(sift_entry_pg_catalog_insert, (void *arg_p0, void *arg_p1, SiftErrBuf *err)) {
	CatalogTupleInsert(arg_p0, arg_p1);
} SIFT_PG_END
SIFT_PG_LEAF(sift_entry_pg_catalog_delete, (void *arg_p0, void *arg_p1, SiftErrBuf *err)) {
	CatalogTupleDelete(arg_p0, arg_p1);
} SIFT_PG_END
SIFT_PG_LEAF(sift_entry_pg_record_dependency, (void *arg_p0, void *arg_p1, int32 arg_i320, SiftErrBuf *err)) {
	recordDependencyOn(arg_p0, arg_p1, (DependencyType) arg_i320);
} SIFT_PG_END
SIFT_PG_LEAF(sift_entry_pg_expression_dependency, (void *arg_p0, void *arg_p1, void *arg_p2, int32 arg_i320, SiftErrBuf *err)) {
	recordDependencyOnExpr(arg_p0, arg_p1, arg_p2, (DependencyType) arg_i320);
} SIFT_PG_END
SIFT_PG_LEAF(sift_entry_pg_delete_dependency, (uint32 arg_u320, uint32 arg_u321, int32 arg_i320, uint32 arg_u322, uint32 arg_u323, SiftErrBuf *err)) {
	deleteDependencyRecordsForSpecific(arg_u320, arg_u321, (DependencyType) arg_i320, arg_u322, arg_u323);
} SIFT_PG_END
SIFT_PG_LEAF(sift_entry_pg_create_trigger, (void **arg_p1, void *arg_p0, uint32 arg_u320, uint32 arg_u321, SiftErrBuf *err)) {
	*(ObjectAddress *) (*arg_p1) = CreateTriggerFiringOn(arg_p0, "", arg_u320, InvalidOid, InvalidOid, InvalidOid, arg_u321, InvalidOid, NULL, true, false, TRIGGER_FIRES_ALWAYS);
} SIFT_PG_END
SIFT_PG_LEAF(sift_entry_pg_delete_object, (void *arg_p0, bool arg_b0, SiftErrBuf *err)) {
	performDeletion(arg_p0, DROP_RESTRICT, PERFORM_DELETION_INTERNAL);
	if (arg_b0)
	{
		CommandCounterIncrement();
		sift_scope_journal_drop_unused();
	}
} SIFT_PG_END
SIFT_PG_LEAF(sift_entry_pg_define_index, (void **arg_p1, uint32 arg_u320, void *arg_p0, SiftErrBuf *err)) {
	*(ObjectAddress *) (*arg_p1) = sift_define_index(arg_u320, arg_p0);
} SIFT_PG_END
SIFT_PG_LEAF(sift_entry_pg_index_state, (uint32 arg_u320, int32 arg_i320, SiftErrBuf *err)) {
	index_set_state_flags(arg_u320, (IndexStateFlagsAction) arg_i320);
} SIFT_PG_END
SIFT_PG_LEAF(sift_entry_pg_create_heap, (uint32 *arg_u320, void *arg_p0, uint32 arg_u321, uint32 arg_u322, void *arg_p1, int32 arg_i320, SiftErrBuf *err)) {
	(*arg_u320) = heap_create_with_catalog(arg_p0, (*arg_u320), InvalidOid, InvalidOid, InvalidOid, InvalidOid,
										   arg_u321, arg_u322, arg_p1, NIL, RELKIND_MATVIEW, (char) arg_i320, false,
										   false, ONCOMMIT_NOOP, (Datum) 0, false, false, true, InvalidOid, NULL);
} SIFT_PG_END
SIFT_PG_LEAF(sift_entry_pg_owner, (uint32 arg_u320, uint32 arg_u321, SiftErrBuf *err)) {
	ATExecChangeOwner(arg_u320, arg_u321, false, AccessExclusiveLock);
} SIFT_PG_END
