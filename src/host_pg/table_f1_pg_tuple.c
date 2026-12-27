#include "postgres.h"
#include "access/detoast.h"
#include "access/heapam.h"
#include "access/multixact.h"
#include "access/reloptions.h"
#include "access/table.h"
#include "access/tsmapi.h"
#include "catalog/index.h"
#include "catalog/pg_am_d.h"
#include "catalog/pg_operator_d.h"
#include "catalog/pg_proc.h"
#include "catalog/pg_statistic.h"
#include "catalog/storage.h"
#include "catalog/storage_xlog.h"
#include "commands/vacuum.h"
#include "datatype/timestamp.h"
#include "executor/executor.h"
#include "funcapi.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"
#include "pgstat.h"
#include "rewrite/rewriteHandler.h"
#include "storage/condition_variable.h"
#include "storage/lmgr.h"
#include "storage/predicate.h"
#include "storage/procarray.h"
#include "storage/read_stream.h"
#include "tcop/utility.h"
#include "utils/acl.h"
#include "utils/builtins.h"
#include "utils/datum.h"
#include "utils/fmgroids.h"
#include "utils/guc.h"
#include "utils/inval.h"
#include "utils/lsyscache.h"
#include "utils/numeric.h"
#include "utils/snapmgr.h"
#include "utils/syscache.h"
#include "utils/tuplesort.h"
#include "utils/typcache.h"
#include "utils/varlena.h"
#include "col/api/rel.h"
#include "col/f1/am.h"
#include "col/f1/ffi.h"
#include "col/pg.h"
#include "core/cachebudget.h"
#include "core/catname.h"
#include "core/f1/lane.h"
#include "core/f1/store/int.h"
#include "core/ffi.h"
#include "core/maint/ffi.h"
#include "core/maint/maint.h"
#include "core/parbuild.h"
#include "core/reads.h"
#include "core/sql/sql.h"
#include "core/test_phase.h"
#include "core/worker.h"
#include "core/xlog.h"
#include "host_pg/ffi_pg.h"
#include "table/f1/ffi.h"
#include "table/f1/scan_int.h"


extern SiftStatus sift_table_pg_clear_slot(TupleTableSlot *in_slot, SiftErrBuf *err);

SiftStatus
sift_table_pg_clear_slot(TupleTableSlot *in_slot, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		ExecClearTuple(in_slot);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_store_virtual(TupleTableSlot *in_slot, SiftErrBuf *err);

SiftStatus
sift_table_pg_store_virtual(TupleTableSlot *in_slot, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		ExecStoreVirtualTuple(in_slot);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_drop_slot(TupleTableSlot *in_slot, SiftErrBuf *err);

SiftStatus
sift_table_pg_drop_slot(TupleTableSlot *in_slot, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		ExecDropSingleTupleTableSlot(in_slot);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_copy_tuple(HeapTuple in_tuple, HeapTuple *out_value, SiftErrBuf *err);

SiftStatus
sift_table_pg_copy_tuple(HeapTuple in_tuple, HeapTuple *out_value, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = heap_copytuple(in_tuple);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_expand_tuple(MinimalTuple minimaltuple, HeapTuple *out_value,
                                             SiftErrBuf *err);

SiftStatus
sift_table_pg_expand_tuple(MinimalTuple minimaltuple, HeapTuple *out_value, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = heap_tuple_from_minimal_tuple(minimaltuple);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_missing_attr(TupleDesc in_descriptor, int in_number, Datum *out_datum,
                                             bool *out_is_null, SiftErrBuf *err);

SiftStatus
sift_table_pg_missing_attr(TupleDesc in_descriptor, int in_number, Datum *out_datum, bool *out_is_null,
                           SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		TupleDesc d = in_descriptor;
		Form_pg_attribute att = TupleDescAttr(d, in_number - 1);
		bool isn = false;
		Datum v = getmissingattr(d, in_number, &isn);
		if (!isn)
			v = datumCopy(v, att->attbyval, att->attlen);
		*out_is_null = isn;
		*out_datum = v;
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_detoast(Datum in_datum, Datum *out_value, SiftErrBuf *err);

SiftStatus
sift_table_pg_detoast(Datum in_datum, Datum *out_value, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = PointerGetDatum(detoast_attr((struct varlena *)DatumGetPointer(in_datum)));
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_datum_bytes(TupleDesc in_descriptor, Datum in_datum, int in_number,
                                            char **out_data, Size *out_length, SiftErrBuf *err);

SiftStatus
sift_table_pg_datum_bytes(TupleDesc in_descriptor, Datum in_datum, int in_number, char **out_data,
                          Size *out_length, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		Datum d = in_datum;
		Form_pg_attribute att = TupleDescAttr(in_descriptor, in_number - 1);
		if (att->attlen > 0)
			*out_length = att->attlen;
		else
		{
			d = PointerGetDatum(PG_DETOAST_DATUM(d));
			*out_length = VARSIZE(DatumGetPointer(d));
		}
		*out_data = DatumGetPointer(d);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_data_size(TupleDesc in_descriptor, Datum *in_values, bool *in_nulls,
                                          Size *out_value, SiftErrBuf *err);

SiftStatus
sift_table_pg_data_size(TupleDesc in_descriptor, Datum *in_values, bool *in_nulls, Size *out_value,
                        SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = heap_compute_data_size(in_descriptor, in_values, in_nulls);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_fill_tuple(TupleDesc in_descriptor, Datum *in_values, bool *in_nulls,
                                           HeapTupleHeader heaptupleheader, uint8 in_flags, Size in_size,
                                           bool in_bool, SiftErrBuf *err);

SiftStatus
sift_table_pg_fill_tuple(TupleDesc in_descriptor, Datum *in_values, bool *in_nulls,
                         HeapTupleHeader heaptupleheader, uint8 in_flags, Size in_size, bool in_bool,
                         SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		HeapTupleHeader th = heaptupleheader;
		TupleDesc d = in_descriptor;
		HeapTupleHeaderSetNatts(th, d->natts);
		th->t_hoff = in_flags;
		heap_fill_tuple(d, in_values, in_nulls, (char *)th + in_flags, in_size, &th->t_infomask,
		                in_bool != 0 ? th->t_bits : NULL);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_element_type(Oid in_oid, Oid *out_value, SiftErrBuf *err);

SiftStatus
sift_table_pg_element_type(Oid in_oid, Oid *out_value, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = get_element_type(in_oid);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_base_type(Oid in_oid, Oid *out_value, SiftErrBuf *err);

SiftStatus
sift_table_pg_base_type(Oid in_oid, Oid *out_value, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = getBaseType(in_oid);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_is_domain(Oid in_oid, bool *out_value, SiftErrBuf *err);

SiftStatus
sift_table_pg_is_domain(Oid in_oid, bool *out_value, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = get_typtype(in_oid) == TYPTYPE_DOMAIN;
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_invalidate_relation(Relation in_relation, SiftErrBuf *err);

SiftStatus
sift_table_pg_invalidate_relation(Relation in_relation, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		CacheInvalidateRelcache(in_relation);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_paths_scan(Relation in_relation, Snapshot in_snapshot, Oid in_oid,
                                           SysScanDesc *out_value, SiftErrBuf *err);

SiftStatus
sift_table_pg_paths_scan(Relation in_relation, Snapshot in_snapshot, Oid in_oid, SysScanDesc *out_value,
                         SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		ScanKeyData key;
		ScanKeyInit(&key, 1, BTEqualStrategyNumber, F_OIDEQ, ObjectIdGetDatum(in_oid));
		*out_value = systable_beginscan(in_relation, InvalidOid, false, in_snapshot, 1, &key);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_paths_next(Relation in_relation, SysScanDesc sysscandesc, bool *out_ok,
                                           HeapTuple *out_tuple, char **out_name, char **out_path,
                                           SiftErrBuf *err);

SiftStatus
sift_table_pg_paths_next(Relation in_relation, SysScanDesc sysscandesc, bool *out_ok, HeapTuple *out_tuple,
                         char **out_name, char **out_path, SiftErrBuf *err)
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
			*out_name = NameStr(*DatumGetName(heap_getattr(tup, 2, d, &nl)));
			*out_path = TextDatumGetCString(heap_getattr(tup, 3, d, &nl));
		}
		*out_ok = HeapTupleIsValid(tup);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_paths_args(FunctionCallInfo in_fc, Oid *out_relid, char **out_column,
                                           char **out_path, SiftErrBuf *err);

SiftStatus
sift_table_pg_paths_args(FunctionCallInfo in_fc, Oid *out_relid, char **out_column, char **out_path,
                         SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		FunctionCallInfo fcinfo = in_fc;
		SIFT_ARG_REQUIRED(0, "sift.table_paths_check", "tbl");
		SIFT_ARG_REQUIRED(1, "sift.table_paths_check", "col");
		*out_column = NameStr(*PG_GETARG_NAME(1));
		*out_path = PG_ARGISNULL(2) ? NULL : text_to_cstring(PG_GETARG_TEXT_PP(2));
		*out_relid = PG_GETARG_OID(0);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_paths_check(Relation in_relation, const char *in_str, AttrNumber attrnumber,
                                            SiftErrBuf *err);

SiftStatus
sift_table_pg_paths_check(Relation in_relation, const char *in_str, AttrNumber attrnumber, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		sift_tbl_ops(in_relation)->paths_check(in_relation, attrnumber, in_str);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_hot_attrs(Relation in_relation, bool *out_ok, Bitmapset **out_attrs,
                                          SiftErrBuf *err);

SiftStatus
sift_table_pg_hot_attrs(Relation in_relation, bool *out_ok, Bitmapset **out_attrs, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		Relation rel = in_relation;
		Bitmapset *attrs = RelationGetIndexAttrBitmap(rel, INDEX_ATTR_BITMAP_HOT_BLOCKING);
		*out_attrs = attrs;
		*out_ok = !bms_is_empty(attrs) &&
		          bms_is_empty(RelationGetIndexAttrBitmap(rel, INDEX_ATTR_BITMAP_SUMMARIZED));
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_attr_equal(Relation in_relation, HeapTuple in_tuple,
                                           MinimalTuple minimaltuple, AttrNumber attrnumber, bool *out_value,
                                           SiftErrBuf *err);

SiftStatus
sift_table_pg_attr_equal(Relation in_relation, HeapTuple in_tuple, MinimalTuple minimaltuple,
                         AttrNumber attrnumber, bool *out_value, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		TupleDesc desc = RelationGetDescr(in_relation);
		MinimalTuple mt = minimaltuple;
		HeapTupleData nw = {.t_len = mt->t_len + MINIMAL_TUPLE_OFFSET,
		                    .t_data = (HeapTupleHeader)((char *)mt - MINIMAL_TUPLE_OFFSET)};
		AttrNumber an = attrnumber;
		bool on, nn;
		Form_pg_attribute att = TupleDescAttr(desc, an - 1);
		Datum ov = heap_getattr(in_tuple, an, desc, &on), fv = heap_getattr(&nw, an, desc, &nn);
		*out_value = on == nn && (on || datumIsEqual(ov, fv, att->attbyval, att->attlen));
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_init_srf(FunctionCallInfo in_fc, SiftErrBuf *err);

SiftStatus
sift_table_pg_init_srf(FunctionCallInfo in_fc, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		InitMaterializedSRF(in_fc, 0);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_put_values(FunctionCallInfo in_fc, Datum *in_values, bool *in_nulls,
                                           SiftErrBuf *err);

SiftStatus
sift_table_pg_put_values(FunctionCallInfo in_fc, Datum *in_values, bool *in_nulls, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		ReturnSetInfo *rsi = (ReturnSetInfo *)(in_fc)->resultinfo;
		tuplestore_putvalues(rsi->setResult, rsi->setDesc, in_values, in_nulls);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_result_row(FunctionCallInfo in_fc, Datum *in_values, bool *in_nulls,
                                           Datum *out_value, SiftErrBuf *err);

SiftStatus
sift_table_pg_result_row(FunctionCallInfo in_fc, Datum *in_values, bool *in_nulls, Datum *out_value,
                         SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = sift_result_row(in_fc, in_values, in_nulls);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_split_names(const char *in_str, bool *out_ok, List **out_names,
                                            SiftErrBuf *err);

SiftStatus
sift_table_pg_split_names(const char *in_str, bool *out_ok, List **out_names, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		List *names = NIL;
		bool ok = SplitIdentifierString(pstrdup(in_str), ',', &names);
		*out_names = names;
		*out_ok = ok;
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_less_operator(Oid in_oid, Oid *out_value, SiftErrBuf *err);

SiftStatus
sift_table_pg_less_operator(Oid in_oid, Oid *out_value, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = lookup_type_cache(in_oid, TYPECACHE_LT_OPR)->lt_opr;
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_quote_name(const char *in_str, const char **out_value, SiftErrBuf *err);

SiftStatus
sift_table_pg_quote_name(const char *in_str, const char **out_value, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = quote_identifier(in_str);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_virtual_sysattr(TupleTableSlot *in_slot, bool *in_nulls, int in_number,
                                                Datum *out_value, SiftErrBuf *err);

SiftStatus
sift_table_pg_virtual_sysattr(TupleTableSlot *in_slot, bool *in_nulls, int in_number, Datum *out_value,
                              SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = TTSOpsVirtual.getsysattr(in_slot, in_number, in_nulls);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_virtual_materialize(TupleTableSlot *in_slot, SiftErrBuf *err);

SiftStatus
sift_table_pg_virtual_materialize(TupleTableSlot *in_slot, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		TTSOpsVirtual.materialize(in_slot);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_virtual_copy(TupleTableSlot *in_slot, TupleTableSlot *in_slot2,
                                             SiftErrBuf *err);

SiftStatus
sift_table_pg_virtual_copy(TupleTableSlot *in_slot, TupleTableSlot *in_slot2, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		TTSOpsVirtual.copyslot(in_slot, in_slot2);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_virtual_heap(TupleTableSlot *in_slot, HeapTuple *out_value, SiftErrBuf *err);

SiftStatus
sift_table_pg_virtual_heap(TupleTableSlot *in_slot, HeapTuple *out_value, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = TTSOpsVirtual.copy_heap_tuple(in_slot);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_virtual_minimal(TupleTableSlot *in_slot, uint32 in_number,
                                                MinimalTuple *out_value, SiftErrBuf *err);

SiftStatus
sift_table_pg_virtual_minimal(TupleTableSlot *in_slot, uint32 in_number, MinimalTuple *out_value,
                              SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
#if PG_VERSION_NUM >= 180000
		*out_value = TTSOpsVirtual.copy_minimal_tuple(in_slot, in_number);
#else
		*out_value = TTSOpsVirtual.copy_minimal_tuple(in_slot);
#endif
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_virtual_clear(TupleTableSlot *in_slot, SiftErrBuf *err);

SiftStatus
sift_table_pg_virtual_clear(TupleTableSlot *in_slot, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		TTSOpsVirtual.clear(in_slot);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_relation_get(Oid in_oid, Relation *out_value, SiftErrBuf *err);

SiftStatus
sift_table_pg_relation_get(Oid in_oid, Relation *out_value, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = sift_relation_get(in_oid);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_relation_release(Relation in_relation, SiftErrBuf *err);

SiftStatus
sift_table_pg_relation_release(Relation in_relation, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		RelationClose(in_relation);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern void sift_table_pg_chunk_context(void *in_arg, MemoryContext *out_value);

void
sift_table_pg_chunk_context(void *in_arg, MemoryContext *out_value)
{
	*out_value = GetMemoryChunkContext(in_arg);
}

extern SiftStatus sift_table_pg_column_expr(Relation in_relation, int in_number, Var **out_variable,
                                            Expr **out_expression, SiftErrBuf *err);

SiftStatus
sift_table_pg_column_expr(Relation in_relation, int in_number, Var **out_variable, Expr **out_expression,
                          SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		Relation rel = in_relation;
		Form_pg_attribute att = TupleDescAttr(RelationGetDescr(rel), in_number - 1);
		*out_variable = att->attisdropped ? NULL
		                                  : makeVar(1, (AttrNumber)in_number, att->atttypid, att->atttypmod,
		                                            att->attcollation, 0);
		*out_expression = att->attgenerated == ATTRIBUTE_GENERATED_STORED
		                      ? expression_planner((Expr *)build_column_default(rel, att->attnum))
		                      : NULL;
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_wide_type(Oid in_oid, bool *out_value, SiftErrBuf *err);

static bool
sift_srcwide_type(Oid typid)
{
	return typid == NUMERICOID || typid == INTERVALOID || typid == UUIDOID || typid == BYTEAOID ||
		typid == INETOID || typid == CIDROID || typid == MACADDROID || typid == MACADDR8OID ||
		typid == TIMETZOID || typid == BITOID || typid == VARBITOID || type_is_array(typid) ||
		type_is_range(typid) || type_is_multirange(typid);
}

SiftStatus
sift_table_pg_wide_type(Oid in_oid, bool *out_value, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = sift_srcwide_type(in_oid);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_numeric_key(Datum in_datum, int in_number, int64 *out_value, SiftErrBuf *err);

SiftStatus
sift_table_pg_numeric_key(Datum in_datum, int in_number, int64 *out_value, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = sift_col_numeric_key(in_number, in_datum, SIFT_COL_ROUND_NEAREST);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_packed_data(Datum in_datum, char **out_data, Size *out_length,
                                            SiftErrBuf *err);

SiftStatus
sift_table_pg_packed_data(Datum in_datum, char **out_data, Size *out_length, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		struct varlena *tx = PG_DETOAST_DATUM_PACKED(in_datum);
		*out_length = VARSIZE_ANY_EXHDR(tx);
		*out_data = VARDATA_ANY(tx);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_packed_value(Datum in_datum, char **out_data, Size *out_length,
                                             SiftErrBuf *err);

SiftStatus
sift_table_pg_packed_value(Datum in_datum, char **out_data, Size *out_length, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		struct varlena *tx = PG_DETOAST_DATUM_PACKED(in_datum);
		*out_length = VARSIZE_ANY(tx);
		*out_data = (char *)tx;
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_finite_key(Datum in_datum, int in_number, bool *out_ok, int64 *out_key,
                                           SiftErrBuf *err);

SiftStatus
sift_table_pg_finite_key(Datum in_datum, int in_number, bool *out_ok, int64 *out_key, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		Numeric nm = DatumGetNumeric(in_datum);
		if (numeric_is_nan(nm) || numeric_is_inf(nm))
		{
			*out_ok = 0;
			goto done;
		}
		*out_key = (uint64)sift_col_numeric_key(in_number, in_datum, SIFT_COL_ROUND_NEAREST);
		{
			*out_ok = 1;
			goto done;
		}

	done:
		(void)0;
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_distinct_stats(Oid in_oid, int16 in_int16, bool *out_ok, double *out_distinct,
                                               SiftErrBuf *err);

SiftStatus
sift_table_pg_distinct_stats(Oid in_oid, int16 in_int16, bool *out_ok, double *out_distinct, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		HeapTuple tp = SearchSysCache3(STATRELATTINH, ObjectIdGetDatum(in_oid), Int16GetDatum(in_int16),
		                               BoolGetDatum(false));
		if (!HeapTupleIsValid(tp))
		{
			*out_ok = 0;
			goto done;
		}
		{
			double nd = ((Form_pg_statistic)GETSTRUCT(tp))->stadistinct;
			*out_distinct = nd;
		}
		ReleaseSysCache(tp);
		{
			*out_ok = 1;
			goto done;
		}
	done:
		(void)0;
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_bitmap_next(TableScanDesc in_scan, OffsetNumber *offsetnumber, bool *out_ok,
                                            BlockNumber *out_block, bool *out_lossy, bool *out_recheck,
                                            int *out_count, SiftErrBuf *err);

SiftStatus
sift_table_pg_bitmap_next(TableScanDesc in_scan, OffsetNumber *offsetnumber, bool *out_ok,
                          BlockNumber *out_block, bool *out_lossy, bool *out_recheck, int *out_count,
                          SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
#if PG_VERSION_NUM >= 180000
		TableScanDesc sc = in_scan;
		TBMIterateResult r;
		if (!tbm_iterate(&sc->st.rs_tbmiterator, &r))
		{
			*out_ok = 0;
			goto done;
		}
		CHECK_FOR_INTERRUPTS();
		*out_block = r.blockno;
		*out_lossy = r.lossy;
		*out_recheck = r.recheck;
		*out_count = r.lossy ? -1 : tbm_extract_page_tuple(&r, offsetnumber, MaxHeapTuplesPerPage);
		{
			*out_ok = 1;
			goto done;
		}
#else
		{
			*out_ok = 0;
			goto done;
		}
#endif
	done:
		(void)0;
	}
	SIFT_HOST_CATCH();
	return status;
}
