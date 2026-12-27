#include "postgres.h"
#include "access/amapi.h"
#include "access/detoast.h"
#include "access/genam.h"
#include "access/heapam.h"
#include "access/table.h"
#include "access/xact.h"
#include "access/xlog_internal.h"
#include "catalog/index.h"
#include "catalog/namespace.h"
#include "catalog/pg_constraint.h"
#include "catalog/pg_inherits.h"
#include "commands/defrem.h"
#include "commands/event_trigger.h"
#include "commands/tablecmds.h"
#include "commands/trigger.h"
#include "executor/spi.h"
#include "funcapi.h"
#include "pgstat.h"
#include "replication/decode.h"
#include "replication/slot.h"
#include "replication/snapbuild.h"
#include "storage/dsm.h"
#include "storage/lmgr.h"
#include "storage/shm_toc.h"
#include "tcop/pquery.h"
#include "tcop/utility.h"
#include "utils/builtins.h"
#include "utils/fmgroids.h"
#include "utils/fmgrprotos.h"
#include "utils/guc.h"
#include "utils/inval.h"
#include "utils/lsyscache.h"
#include "utils/portal.h"
#include "utils/regproc.h"
#include "utils/syscache.h"
#include "col/api/rel.h"
#include "col/pg.h"
#include "core/catalog.h"
#include "core/catname.h"
#include "core/damage.h"
#include "core/derived.h"
#include "core/inspect.h"
#include "core/meta_peek.h"
#include "core/owner_sql.h"
#include "core/restrict.h"
#include "core/xid_cache.h"
#include "host_pg/ffi_pg.h"
#include "table/dispatch.h"
#include "table/f1/table.h"
#include "table/fetch_price.h"
#include "table/rmgr_id.h"
#include "nodes/pg_list.h"
#include "table/wal.h"


extern SiftStatus sift_table_pg_drop_bases(Relation in_relation, List *in_list, bool in_bool,
                                           List **out_value, SiftErrBuf *err);

SiftStatus
sift_table_pg_drop_bases(Relation in_relation, List *in_list, bool in_bool, List **out_value, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = sift_derived_drop_bases(in_relation, in_list,
		                                     in_bool != 0 && (in_relation)->rd_rel->relpersistence !=
		                                                         RELPERSISTENCE_TEMP);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_request_base(Relation in_relation, SiftErrBuf *err);

SiftStatus
sift_table_pg_request_base(Relation in_relation, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		sift_derived_request_for_base_part(in_relation, SIFT_BASE_COMPRESSED | SIFT_BASE_REBUILT, 0);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_wants_restart(Relation in_relation, bool *out_value, SiftErrBuf *err);

SiftStatus
sift_table_pg_wants_restart(Relation in_relation, bool *out_value, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = ((in_relation)->rd_index->indisvalid && sift_derived_wants_restart(in_relation));
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_request_refresh(Relation in_relation, SiftErrBuf *err);

SiftStatus
sift_table_pg_request_refresh(Relation in_relation, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		sift_derived_request(in_relation);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_refresh_index(Relation in_relation, Relation in_relation2, SiftErrBuf *err);

SiftStatus
sift_table_pg_refresh_index(Relation in_relation, Relation in_relation2, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		if ((in_relation)->rd_index->indisvalid && sift_am_oid_is_derived((in_relation)->rd_rel->relam))
			sift_derived_refresh_now(in_relation2, in_relation);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_alter_options(Relation in_relation, Relation in_relation2, uint64 in_amount,
                                              SiftErrBuf *err);

SiftStatus
sift_table_pg_alter_options(Relation in_relation, Relation in_relation2, uint64 in_amount, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		sift_derived_alter_options(in_relation, in_relation2, (in_amount & 1) != 0, (in_amount & 2) != 0);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_localize_base(Relation in_relation, SiftErrBuf *err);

SiftStatus
sift_table_pg_localize_base(Relation in_relation, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		sift_derived_localize_base(in_relation);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_set_options(Node *in_node, Relation in_relation, List *in_list, Oid in_oid,
                                            bool *out_value, SiftErrBuf *err);

SiftStatus
sift_table_pg_set_options(Node *in_node, Relation in_relation, List *in_list, Oid in_oid, bool *out_value,
                          SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		check_stack_depth();
		EventTriggerAlterTableStart(in_node);
		EventTriggerAlterTableRelid(in_oid);
		sift_derived_set_options(in_relation, in_list);
		foreach_node(AlterTableCmd, c, in_list)
		    EventTriggerCollectAlterTableSubcmd((Node *)c, InvalidObjectAddress);
		EventTriggerAlterTableEnd();
		*out_value = ((in_relation)->rd_rel->relkind == RELKIND_PARTITIONED_INDEX);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_sync_parent(Relation in_relation, SiftErrBuf *err);

SiftStatus
sift_table_pg_sync_parent(Relation in_relation, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		sift_derived_sync_parent_depend(in_relation);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_renamed_base(Relation in_relation, Oid in_oid, SiftErrBuf *err);

SiftStatus
sift_table_pg_renamed_base(Relation in_relation, Oid in_oid, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		sift_derived_renamed_base(in_relation, in_oid);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_sync_partitions(Oid in_oid, SiftErrBuf *err);

SiftStatus
sift_table_pg_sync_partitions(Oid in_oid, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		sift_derived_sync_index_partitions(in_oid);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_partition_ddl(Node *node, SiftErrBuf *err);

SiftStatus
sift_table_pg_partition_ddl(Node *node, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		sift_derived_partition_ddl(node);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_check_lookup_type(const char *in_str, Oid in_oid, SiftErrBuf *err);

SiftStatus
sift_table_pg_check_lookup_type(const char *in_str, Oid in_oid, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		sift_list_lookup_check_type(in_oid, in_str);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_validate_compression(const char *in_str, SiftErrBuf *err);

SiftStatus
sift_table_pg_validate_compression(const char *in_str, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		sift_col_validate_compression(in_str);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_maintenance_option(DefElem *defelem, bool *out_ok, char **out_name,
                                                   char **out_value, SiftErrBuf *err);

SiftStatus
sift_table_pg_maintenance_option(DefElem *defelem, bool *out_ok, char **out_name, char **out_value,
                                 SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		DefElem *o = defelem;
		*out_name = o->defname;
		*out_value = o->arg ? defGetString(o) : NULL;
		*out_ok = sift_maintenance_option(o->defname);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_copy_alter(AlterTableStmt *altertablestmt, List *in_list,
                                           AlterTableStmt **out_value, SiftErrBuf *err);

SiftStatus
sift_table_pg_copy_alter(AlterTableStmt *altertablestmt, List *in_list, AlterTableStmt **out_value,
                         SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		AlterTableStmt *as = makeNode(AlterTableStmt);
		*as = *castNode(AlterTableStmt, altertablestmt);
		as->cmds = in_list;
		*out_value = as;
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_def_bool(DefElem *defelem, bool *out_value, SiftErrBuf *err);

SiftStatus
sift_table_pg_def_bool(DefElem *defelem, bool *out_value, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = defGetBoolean(defelem);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_def_int(DefElem *defelem, int32 *out_value, SiftErrBuf *err);

SiftStatus
sift_table_pg_def_int(DefElem *defelem, int32 *out_value, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = defGetInt32(defelem);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern void sift_table_pg_event_trigger(FunctionCallInfo in_fc, bool *out_ok, Node **out_tree,
                                        const char **out_event);

void
sift_table_pg_event_trigger(FunctionCallInfo in_fc, bool *out_ok, Node **out_tree, const char **out_event)
{
	EventTriggerData *ev = CALLED_AS_EVENT_TRIGGER(in_fc) ? (EventTriggerData *)(in_fc)->context : NULL;
	*out_tree = ev ? ev->parsetree : NULL;
	*out_event = ev ? (void *)ev->event : NULL;
	*out_ok = ev != NULL;
}

extern SiftStatus sift_table_pg_alter_lock(AlterTableStmt *altertablestmt, LOCKMODE *out_value,
                                           SiftErrBuf *err);

SiftStatus
sift_table_pg_alter_lock(AlterTableStmt *altertablestmt, LOCKMODE *out_value, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = AlterTableGetLockLevel((altertablestmt)->cmds);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_option_check(const SiftTableFormatOps *in_ops, Relation in_relation,
                                             const char *in_str, const char *in_str2, const char **in_char,
                                             bool *out_value, SiftErrBuf *err);

SiftStatus
sift_table_pg_option_check(const SiftTableFormatOps *in_ops, Relation in_relation, const char *in_str,
                           const char *in_str2, const char **in_char, bool *out_value, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = (in_ops)->option_check_set(in_relation, in_str, in_str2, in_char);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_option_known(const SiftTableFormatOps *in_ops, const char *in_str,
                                             bool *out_value, SiftErrBuf *err);

SiftStatus
sift_table_pg_option_known(const SiftTableFormatOps *in_ops, const char *in_str, bool *out_value,
                           SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = (in_ops)->option_known(in_str);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_option_default(const SiftTableFormatOps *in_ops, const char *in_str,
                                               const char **in_char, const char **out_value, SiftErrBuf *err);

SiftStatus
sift_table_pg_option_default(const SiftTableFormatOps *in_ops, const char *in_str, const char **in_char,
                             const char **out_value, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = (in_ops)->option_default(in_str, in_char);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_paths_changed(const SiftTableFormatOps *in_ops, Relation in_relation,
                                              SiftErrBuf *err);

SiftStatus
sift_table_pg_paths_changed(const SiftTableFormatOps *in_ops, Relation in_relation, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		if ((in_ops)->paths_changed)
			(in_ops)->paths_changed(in_relation);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_dropping(const SiftTableFormatOps *in_ops, Oid in_oid, SiftErrBuf *err);

SiftStatus
sift_table_pg_dropping(const SiftTableFormatOps *in_ops, Oid in_oid, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		if ((in_ops)->dropping)
			(in_ops)->dropping(in_oid);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_check(const SiftTableFormatOps *in_ops, SiftCheck *in_check,
                                      Relation in_relation, SiftErrBuf *err);

SiftStatus
sift_table_pg_check(const SiftTableFormatOps *in_ops, SiftCheck *in_check, Relation in_relation,
                    SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		(in_ops)->check(in_check, in_relation);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_ddl_before(const SiftTableFormatOps *in_ops, Relation in_relation, Node *node,
                                           SiftErrBuf *err);

SiftStatus
sift_table_pg_ddl_before(const SiftTableFormatOps *in_ops, Relation in_relation, Node *node, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		if ((in_ops)->ddl_before)
			(in_ops)->ddl_before(in_relation, castNode(AlterTableStmt, node));
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_ddl_after(const SiftTableFormatOps *in_ops, Relation in_relation, Node *node,
                                          SiftErrBuf *err);

SiftStatus
sift_table_pg_ddl_after(const SiftTableFormatOps *in_ops, Relation in_relation, Node *node, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		if ((in_ops)->ddl_after)
			(in_ops)->ddl_after(in_relation, node);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern void sift_table_pg_option_flags(const SiftTableFormatOps *in_ops, uint32 *out_value);

void
sift_table_pg_option_flags(const SiftTableFormatOps *in_ops, uint32 *out_value)
{
	*out_value = ((in_ops)->option_known != NULL) | ((uint64)((in_ops)->option_check_set != NULL) << 1);
}

extern SiftStatus sift_table_pg_require_acl(Oid in_oid, AclMode in_mask, SiftErrBuf *err);

SiftStatus
sift_table_pg_require_acl(Oid in_oid, AclMode in_mask, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		sift_require_acl(in_oid, in_mask);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_require_writable(const char *in_str, SiftErrBuf *err);

SiftStatus
sift_table_pg_require_writable(const char *in_str, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		sift_require_writable(in_str);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_require_table(Relation in_relation, SiftErrBuf *err);

SiftStatus
sift_table_pg_require_table(Relation in_relation, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		sift_tbl_require(in_relation);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_check_publication(Relation in_relation, SiftErrBuf *err);

SiftStatus
sift_table_pg_check_publication(Relation in_relation, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		sift_tbl_check_publication(in_relation);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_acl_error(const char *in_str, Oid in_oid, char in_kind, AclResult aclresult,
                                          SiftErrBuf *err);

SiftStatus
sift_table_pg_acl_error(const char *in_str, Oid in_oid, char in_kind, AclResult aclresult, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		aclcheck_error(aclresult, get_relkind_objtype(in_kind), in_str ? in_str : sift_rel_name(in_oid));
	}
	SIFT_HOST_CATCH();
	return status;
}

extern void sift_store_invalidate(Oid oid);
extern SiftStatus sift_table_pg_invalidate_class(Oid in_oid, SiftErrBuf *err);

SiftStatus
sift_table_pg_invalidate_class(Oid in_oid, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		sift_store_invalidate(in_oid);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_config_scan(Relation in_relation, Oid in_oid, bool in_bool,
                                            SysScanDesc *out_value, SiftErrBuf *err);

SiftStatus
sift_table_pg_config_scan(Relation in_relation, Oid in_oid, bool in_bool, SysScanDesc *out_value,
                          SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		Relation cfg = in_relation;
		List *ix = RelationGetIndexList(cfg);
		Oid idx = ix != NIL ? linitial_oid(ix) : InvalidOid;
		ScanKeyData k;
		list_free(ix);
		SIFT_INVARIANT(in_bool != 0 || OidIsValid(idx), "sift.table_option_values has no index");
		ScanKeyInit(&k, 1, BTEqualStrategyNumber, F_OIDEQ, ObjectIdGetDatum(in_oid));
		*out_value = systable_beginscan(cfg, idx, OidIsValid(idx), NULL, 1, &k);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_config_next(Relation in_relation, SysScanDesc sysscandesc,
                                            HeapTuple *out_tuple, char **out_name, char **out_value,
                                            SiftErrBuf *err);

SiftStatus
sift_table_pg_config_next(Relation in_relation, SysScanDesc sysscandesc, HeapTuple *out_tuple,
                          char **out_name, char **out_value, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		HeapTuple tup = systable_getnext(sysscandesc);
		TupleDesc d = RelationGetDescr(in_relation);
		*out_tuple = tup;
		if (HeapTupleIsValid(tup))
		{
			bool nl;
			*out_name = TextDatumGetCString(heap_getattr(tup, 2, d, &nl));
			*out_value = TextDatumGetCString(heap_getattr(tup, 3, d, &nl));
		}
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_end_scan(SysScanDesc sysscandesc, SiftErrBuf *err);

SiftStatus
sift_table_pg_end_scan(SysScanDesc sysscandesc, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		systable_endscan(sysscandesc);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_delete_tuple(Relation in_relation, HeapTuple in_tuple, SiftErrBuf *err);

SiftStatus
sift_table_pg_delete_tuple(Relation in_relation, HeapTuple in_tuple, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		sift_cat_delete(in_relation, &(in_tuple)->t_self);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_insert_option(Relation in_relation, const char *in_str, const char *in_str2,
                                              Oid in_oid, SiftErrBuf *err);

SiftStatus
sift_table_pg_insert_option(Relation in_relation, const char *in_str, const char *in_str2, Oid in_oid,
                            SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		Datum v[3] = {ObjectIdGetDatum(in_oid), CStringGetTextDatum(in_str), CStringGetTextDatum(in_str2)};
		bool nl[3] = {false, false, false};
		sift_cat_insert(in_relation, heap_form_tuple(RelationGetDescr(in_relation), v, nl));
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_slot_attrs(TupleTableSlot *in_slot, int *out_natts, Datum **out_values,
                                           bool **out_nulls, TupleDesc *out_desc, SiftErrBuf *err);

SiftStatus
sift_table_pg_slot_attrs(TupleTableSlot *in_slot, int *out_natts, Datum **out_values, bool **out_nulls,
                         TupleDesc *out_desc, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		TupleTableSlot *sl = in_slot;
		slot_getallattrs(sl);
		*out_values = sl->tts_values;
		*out_nulls = sl->tts_isnull;
		*out_desc = sl->tts_tupleDescriptor;
		*out_natts = sl->tts_tupleDescriptor->natts;
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_detoast_external(Datum in_datum, Datum *out_value, SiftErrBuf *err);

SiftStatus
sift_table_pg_detoast_external(Datum in_datum, Datum *out_value, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = PointerGetDatum(detoast_external_attr((struct varlena *)DatumGetPointer(in_datum)));
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_minimal_tuple(Relation in_relation, TupleTableSlot *in_slot, Datum *in_values,
                                              bool *out_ok, MinimalTuple *out_tuple, SiftErrBuf *err);

SiftStatus
sift_table_pg_minimal_tuple(Relation in_relation, TupleTableSlot *in_slot, Datum *in_values, bool *out_ok,
                            MinimalTuple *out_tuple, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		bool sf = false;
		TupleTableSlot *sl = in_slot;
		if (in_values != NULL)
		{
			TupleDesc d = RelationGetDescr(in_relation);
			TupleTableSlot *ex = MakeSingleTupleTableSlot(d, &TTSOpsVirtual);
			memcpy(ex->tts_values, in_values, d->natts * sizeof(Datum));
			memcpy(ex->tts_isnull, sl->tts_isnull, d->natts * sizeof(bool));
			ExecStoreVirtualTuple(ex);
			*out_tuple = ExecFetchSlotMinimalTuple(ex, &sf);
			ExecDropSingleTupleTableSlot(ex);
		}
		else
			*out_tuple = ExecFetchSlotMinimalTuple(sl, &sf);
		*out_ok = sf;
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_form_tuple(TupleDesc in_descriptor, Datum *in_values, bool *in_nulls,
                                           HeapTuple *out_value, SiftErrBuf *err);

SiftStatus
sift_table_pg_form_tuple(TupleDesc in_descriptor, Datum *in_values, bool *in_nulls, HeapTuple *out_value,
                         SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = heap_form_tuple(in_descriptor, in_values, in_nulls);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_deform_tuple(TupleDesc in_descriptor, HeapTuple in_tuple, Datum *in_values,
                                             bool *in_nulls, SiftErrBuf *err);

SiftStatus
sift_table_pg_deform_tuple(TupleDesc in_descriptor, HeapTuple in_tuple, Datum *in_values, bool *in_nulls,
                           SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		heap_deform_tuple(in_tuple, in_descriptor, in_values, in_nulls);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_identity_attrs(Relation in_relation, Bitmapset **out_value, SiftErrBuf *err);

SiftStatus
sift_table_pg_identity_attrs(Relation in_relation, Bitmapset **out_value, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = RelationGetIndexAttrBitmap(in_relation, INDEX_ATTR_BITMAP_IDENTITY_KEY);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_parse_integer(const char *in_str, int in_number, bool *out_ok, int *out_value,
                                              const char **out_hint, SiftErrBuf *err);

SiftStatus
sift_table_pg_parse_integer(const char *in_str, int in_number, bool *out_ok, int *out_value,
                            const char **out_hint, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		int x = 0;
		const char *hm = NULL;
		int fl = in_number == 1 ? GUC_UNIT_KB : in_number == 2 ? GUC_UNIT_MB : 0;
		bool ok = parse_int(in_str, &x, fl, &hm);
		*out_value = x;
		*out_hint = (void *)hm;
		*out_ok = ok;
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_names_array(Datum *in_values, int in_number, Datum *out_value,
                                            SiftErrBuf *err);

SiftStatus
sift_table_pg_names_array(Datum *in_values, int in_number, Datum *out_value, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = PointerGetDatum(construct_array_builtin(in_values, in_number, TEXTOID));
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_text_datum(const char *in_str, Datum *out_value, SiftErrBuf *err);

SiftStatus
sift_table_pg_text_datum(const char *in_str, Datum *out_value, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = CStringGetTextDatum(in_str);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_primary_key(Relation in_relation, AttrNumber *out_attnum, int *out_natts,
                                            SiftErrBuf *err);

SiftStatus
sift_table_pg_primary_key(Relation in_relation, AttrNumber *out_attnum, int *out_natts, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		Relation rel = in_relation;
		list_free(RelationGetIndexList(rel));
		*out_attnum = 0;
		if (OidIsValid(rel->rd_pkindex))
		{
			Relation idx = index_open(rel->rd_pkindex, AccessShareLock);
			*out_attnum = idx->rd_index->indkey.values[0];
			index_close(idx, AccessShareLock);
		}
		*out_natts = RelationGetDescr(rel)->natts;
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_option_names(FunctionCallInfo in_fc, Relation in_relation, Datum **out_names,
                                             int *out_count, SiftErrBuf *err);

SiftStatus
sift_table_pg_option_names(FunctionCallInfo in_fc, Relation in_relation, Datum **out_names, int *out_count,
                           SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		Datum *ns;
		int n;
		InitMaterializedSRF(in_fc, 0);
		deconstruct_array_builtin(DatumGetArrayTypeP(sift_tbl_ops(in_relation)->option_names()), TEXTOID, &ns,
		                          NULL, &n);
		*out_names = ns;
		*out_count = n;
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_option_name(Datum *in_values, int in_number, Datum *out_datum,
                                            char **out_name, SiftErrBuf *err);

SiftStatus
sift_table_pg_option_name(Datum *in_values, int in_number, Datum *out_datum, char **out_name, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		Datum d = (in_values)[in_number];
		*out_name = TextDatumGetCString(d);
		*out_datum = d;
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_option_text(const char *in_str, text **out_value, SiftErrBuf *err);

SiftStatus
sift_table_pg_option_text(const char *in_str, text **out_value, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = cstring_to_text(in_str);
	}
	SIFT_HOST_CATCH();
	return status;
}
