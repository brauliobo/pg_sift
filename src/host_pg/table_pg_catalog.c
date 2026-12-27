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


extern SiftStatus sift_table_pg_rel_namespace(Oid in_oid, Oid *out_value, SiftErrBuf *err);

SiftStatus
sift_table_pg_rel_namespace(Oid in_oid, Oid *out_value, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = get_rel_namespace(in_oid);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_rel_kind(Oid in_oid, uint8 *out_value, SiftErrBuf *err);

SiftStatus
sift_table_pg_rel_kind(Oid in_oid, uint8 *out_value, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = (uint8)get_rel_relkind(in_oid);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_rel_am(Oid in_oid, Oid *out_value, SiftErrBuf *err);

SiftStatus
sift_table_pg_rel_am(Oid in_oid, Oid *out_value, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = get_rel_relam(in_oid);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_try_index_relation(Oid in_oid, Oid *out_value, SiftErrBuf *err);

SiftStatus
sift_table_pg_try_index_relation(Oid in_oid, Oid *out_value, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = IndexGetRelation(in_oid, true);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_index_relation(Oid in_oid, Oid *out_value, SiftErrBuf *err);

SiftStatus
sift_table_pg_index_relation(Oid in_oid, Oid *out_value, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = IndexGetRelation(in_oid, false);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_has_subclass(Oid in_oid, bool *out_value, SiftErrBuf *err);

SiftStatus
sift_table_pg_has_subclass(Oid in_oid, bool *out_value, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = has_subclass(in_oid);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_is_sift_table(Oid in_oid, bool *out_value, SiftErrBuf *err);

SiftStatus
sift_table_pg_is_sift_table(Oid in_oid, bool *out_value, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = sift_relid_is_sift_table(in_oid);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_table_am(Oid in_oid, Oid *out_value, SiftErrBuf *err);

SiftStatus
sift_table_pg_table_am(Oid in_oid, Oid *out_value, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = sift_relid_relam(in_oid);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_namespace_oid(const char *in_str, Oid *out_value, SiftErrBuf *err);

SiftStatus
sift_table_pg_namespace_oid(const char *in_str, Oid *out_value, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = get_namespace_oid(in_str, true);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_relname_oid(const char *in_str, Oid in_oid, Oid *out_value, SiftErrBuf *err);

SiftStatus
sift_table_pg_relname_oid(const char *in_str, Oid in_oid, Oid *out_value, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = get_relname_relid(in_str, in_oid);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_table_am_oid(const char *in_str, Oid *out_value, SiftErrBuf *err);

SiftStatus
sift_table_pg_table_am_oid(const char *in_str, Oid *out_value, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = get_table_am_oid(in_str, true);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_index_am_oid(const char *in_str, Oid *out_value, SiftErrBuf *err);

SiftStatus
sift_table_pg_index_am_oid(const char *in_str, Oid *out_value, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = get_index_am_oid(in_str, true);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_relation_exists(Oid in_oid, bool *out_value, SiftErrBuf *err);

SiftStatus
sift_table_pg_relation_exists(Oid in_oid, bool *out_value, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = SearchSysCacheExists1(RELOID, ObjectIdGetDatum(in_oid));
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_col_am(Oid *out_value, SiftErrBuf *err);

SiftStatus
sift_table_pg_col_am(Oid *out_value, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = sift_catalog()->col_am;
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_scope_am(Oid *out_value, SiftErrBuf *err);

SiftStatus
sift_table_pg_scope_am(Oid *out_value, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = sift_catalog()->scope_am;
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_owner_check(Oid in_oid, Oid in_oid2, Oid in_oid2b, bool *out_value,
                                            SiftErrBuf *err);

SiftStatus
sift_table_pg_owner_check(Oid in_oid, Oid in_oid2, Oid in_oid2b, bool *out_value, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = object_ownercheck(in_oid2, in_oid, in_oid2b ? in_oid2b : GetUserId());
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_attnum(const char *in_str, Oid in_oid, AttrNumber *out_value,
                                       SiftErrBuf *err);

SiftStatus
sift_table_pg_attnum(const char *in_str, Oid in_oid, AttrNumber *out_value, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = get_attnum(in_oid, in_str);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_index_list(Relation in_relation, List **out_value, SiftErrBuf *err);

SiftStatus
sift_table_pg_index_list(Relation in_relation, List **out_value, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = RelationGetIndexList(in_relation);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_require_relation(Oid in_oid, Oid *out_value, SiftErrBuf *err);

SiftStatus
sift_table_pg_require_relation(Oid in_oid, Oid *out_value, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = sift_rel_must_exist(in_oid);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_meta_status(Relation in_relation, int *out_value, SiftErrBuf *err);

SiftStatus
sift_table_pg_meta_status(Relation in_relation, int *out_value, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = sift_meta_peek_format(in_relation).status;
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_acl_mask(Oid in_oid, AclMode in_mask, AclMode *out_value, SiftErrBuf *err);

SiftStatus
sift_table_pg_acl_mask(Oid in_oid, AclMode in_mask, AclMode *out_value, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = pg_class_aclmask(in_oid, GetUserId(), in_mask, ACLMASK_ANY);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_format_ops(Relation in_relation, const SiftTableFormatOps **out_value,
                                           SiftErrBuf *err);

SiftStatus
sift_table_pg_format_ops(Relation in_relation, const SiftTableFormatOps **out_value, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = sift_tbl_ops(in_relation);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_lock_relation(Oid in_oid, LOCKMODE in_mode, SiftErrBuf *err);

SiftStatus
sift_table_pg_lock_relation(Oid in_oid, LOCKMODE in_mode, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		LockRelationOid(in_oid, in_mode);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_inheritors(Oid in_oid, LOCKMODE in_mode, List **out_value, SiftErrBuf *err);

SiftStatus
sift_table_pg_inheritors(Oid in_oid, LOCKMODE in_mode, List **out_value, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = find_all_inheritors(in_oid, in_mode, NULL);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_children(Oid in_oid, LOCKMODE in_mode, List **out_value, SiftErrBuf *err);

SiftStatus
sift_table_pg_children(Oid in_oid, LOCKMODE in_mode, List **out_value, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = find_inheritance_children(in_oid, in_mode);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_append(List *in_list, void *in_arg, List **out_value, SiftErrBuf *err);

SiftStatus
sift_table_pg_append(List *in_list, void *in_arg, List **out_value, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = lappend(in_list, in_arg);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_append_oid(List *in_list, Oid in_oid, List **out_value, SiftErrBuf *err);

SiftStatus
sift_table_pg_append_oid(List *in_list, Oid in_oid, List **out_value, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = lappend_oid(in_list, in_oid);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_command_increment(SiftErrBuf *err);

SiftStatus
sift_table_pg_command_increment(SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		CommandCounterIncrement();
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_range_oid(RangeVar *rangevar, Oid *out_value, SiftErrBuf *err);

SiftStatus
sift_table_pg_range_oid(RangeVar *rangevar, Oid *out_value, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = RangeVarGetRelid(rangevar, NoLock, true);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_owned_relation(RangeVar *rangevar, LOCKMODE in_mode, Oid *out_value,
                                               SiftErrBuf *err);

SiftStatus
sift_table_pg_owned_relation(RangeVar *rangevar, LOCKMODE in_mode, Oid *out_value, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value =
		    RangeVarGetRelidExtended(rangevar, in_mode, RVR_MISSING_OK, RangeVarCallbackOwnsRelation, NULL);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_make_range(List *in_list, RangeVar **out_value, SiftErrBuf *err);

SiftStatus
sift_table_pg_make_range(List *in_list, RangeVar **out_value, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = makeRangeVarFromNameList(in_list);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_qualified_name(const char *in_str, Node *node, List **out_value,
                                               SiftErrBuf *err);

SiftStatus
sift_table_pg_qualified_name(const char *in_str, Node *node, List **out_value, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = stringToQualifiedNameList(in_str, node);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_open_verifiable(Oid in_oid, Relation *out_value, SiftErrBuf *err);

SiftStatus
sift_table_pg_open_verifiable(Oid in_oid, Relation *out_value, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = sift_tbl_open_verifiable(in_oid);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_open_relation(Oid in_oid, LOCKMODE in_mode, Relation *out_value,
                                              SiftErrBuf *err);

SiftStatus
sift_table_pg_open_relation(Oid in_oid, LOCKMODE in_mode, Relation *out_value, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = relation_open(in_oid, in_mode);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_open_table(Oid in_oid, LOCKMODE in_mode, Relation *out_value,
                                           SiftErrBuf *err);

SiftStatus
sift_table_pg_open_table(Oid in_oid, LOCKMODE in_mode, Relation *out_value, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = table_open(in_oid, in_mode);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_open_index(Oid in_oid, LOCKMODE in_mode, Relation *out_value,
                                           SiftErrBuf *err);

SiftStatus
sift_table_pg_open_index(Oid in_oid, LOCKMODE in_mode, Relation *out_value, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = index_open(in_oid, in_mode);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_try_open_table(Oid in_oid, LOCKMODE in_mode, Relation *out_value,
                                               SiftErrBuf *err);

SiftStatus
sift_table_pg_try_open_table(Oid in_oid, LOCKMODE in_mode, Relation *out_value, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = try_table_open(in_oid, in_mode);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_try_open_index(Oid in_oid, LOCKMODE in_mode, Relation *out_value,
                                               SiftErrBuf *err);

SiftStatus
sift_table_pg_try_open_index(Oid in_oid, LOCKMODE in_mode, Relation *out_value, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = try_index_open(in_oid, in_mode);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_close_relation(Relation in_relation, LOCKMODE in_mode, SiftErrBuf *err);

SiftStatus
sift_table_pg_close_relation(Relation in_relation, LOCKMODE in_mode, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		relation_close(in_relation, in_mode);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_close_table(Relation in_relation, LOCKMODE in_mode, SiftErrBuf *err);

SiftStatus
sift_table_pg_close_table(Relation in_relation, LOCKMODE in_mode, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		table_close(in_relation, in_mode);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_close_index(Relation in_relation, LOCKMODE in_mode, SiftErrBuf *err);

SiftStatus
sift_table_pg_close_index(Relation in_relation, LOCKMODE in_mode, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		index_close(in_relation, in_mode);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_has_extension(bool *out_value, SiftErrBuf *err);

SiftStatus
sift_table_pg_has_extension(bool *out_value, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = sift_db_has_extension();
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_read_trigger(FunctionCallInfo in_fc, bool in_bool, Oid *out_old_id,
                                             Oid *out_new_id, bool *out_updated, HeapTuple *out_tuple,
                                             SiftErrBuf *err);

SiftStatus
sift_table_pg_read_trigger(FunctionCallInfo in_fc, bool in_bool, Oid *out_old_id, Oid *out_new_id,
                           bool *out_updated, HeapTuple *out_tuple, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		TriggerData *td = (TriggerData *)(in_fc)->context;
		TupleDesc d = td->tg_relation->rd_att;
		bool nl, is_upd = TRIGGER_FIRED_BY_UPDATE(td->tg_event);
		Oid old_id, new_id = InvalidOid;
		sift_check_catalog_trigger(in_fc,
		                           in_bool == 0 ? "sift.table_paths_trg" : "sift.table_option_values_trg",
		                           in_bool == 0 ? "sift.table_paths" : "sift.table_option_values");
		old_id = DatumGetObjectId(heap_getattr(td->tg_trigtuple, 1, d, &nl));
		if (nl)
			old_id = InvalidOid;
		if (is_upd)
		{
			new_id = DatumGetObjectId(heap_getattr(td->tg_newtuple, 1, d, &nl));
			if (nl)
				new_id = InvalidOid;
		}
		*out_new_id = new_id;
		*out_updated = is_upd;
		*out_tuple = is_upd ? td->tg_newtuple : td->tg_trigtuple;
		*out_old_id = old_id;
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_removable(GlobalVisState *globalvisstate, TransactionId in_xid,
                                          bool *out_value, SiftErrBuf *err);

SiftStatus
sift_table_pg_removable(GlobalVisState *globalvisstate, TransactionId in_xid, bool *out_value,
                        SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		TransactionId xm = in_xid;
		*out_value = !TransactionIdIsInProgress(xm) &&
		             (!TransactionIdIsNormal(xm) || TransactionIdDidCommit(xm)) &&
		             sift_vis_removable_xid(globalvisstate, xm);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_pack_context(MemoryContext *out_value, SiftErrBuf *err);

SiftStatus
sift_table_pg_pack_context(MemoryContext *out_value, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = sift_mem_allocset_create(CurrentMemoryContext, "sift row pack parts");
	}
	SIFT_HOST_CATCH();
	return status;
}

extern void sift_table_pg_index_delete_info(Relation in_relation, TM_IndexDeleteOp *tm_indexdeleteop,
                                            GlobalVisState **out_visibility, int *out_count);

void
sift_table_pg_index_delete_info(Relation in_relation, TM_IndexDeleteOp *tm_indexdeleteop,
                                GlobalVisState **out_visibility, int *out_count)
{
	*out_visibility = GlobalVisTestFor(in_relation);
	*out_count = (tm_indexdeleteop)->ndeltids;
}

extern SiftStatus sift_table_pg_reindex_ready(Oid in_oid, TransactionId in_xid, bool *out_value,
                                              SiftErrBuf *err);

SiftStatus
sift_table_pg_reindex_ready(Oid in_oid, TransactionId in_xid, bool *out_value, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		HeapTuple t = SearchSysCache1(INDEXRELID, ObjectIdGetDatum(in_oid));
		bool ok = HeapTupleIsValid(t) && ((Form_pg_index)GETSTRUCT(t))->indisvalid &&
		          ((Form_pg_index)GETSTRUCT(t))->indisready &&
		          TransactionIdEquals(HeapTupleHeaderGetXmin(t->t_data), in_xid);
		if (HeapTupleIsValid(t))
			ReleaseSysCache(t);
		*out_value = ok;
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_constraint_attr(const char *in_str, Oid in_oid, AttrNumber *out_value,
                                                SiftErrBuf *err);

SiftStatus
sift_table_pg_constraint_attr(const char *in_str, Oid in_oid, AttrNumber *out_value, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		AttrNumber att = InvalidAttrNumber;
#ifdef CONSTRAINT_NOTNULL
		Oid co = get_relation_constraint_oid(in_oid, in_str, true);
		HeapTuple tp = OidIsValid(co) ? SearchSysCache1(CONSTROID, ObjectIdGetDatum(co)) : NULL;
		if (HeapTupleIsValid(tp))
		{
			if (((Form_pg_constraint)GETSTRUCT(tp))->contype == CONSTRAINT_NOTNULL)
			{
				bool nl;
				Datum v = SysCacheGetAttr(CONSTROID, tp, Anum_pg_constraint_conkey, &nl);
				if (!nl && ARR_NDIM(DatumGetArrayTypeP(v)) == 1 && ARR_DIMS(DatumGetArrayTypeP(v))[0] == 1)
					att = ((int16 *)ARR_DATA_PTR(DatumGetArrayTypeP(v)))[0];
			}
			ReleaseSysCache(tp);
		}
#endif
		*out_value = att;
	}
	SIFT_HOST_CATCH();
	return status;
}
