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
#include "col/ffi.h"
#include "col/f1/ffi.h"
#include "col/pg.h"
#include "core/cachebudget.h"
#include "core/runtime.h"
#include "core/f1/lane.h"
#include "core/ffi.h"
#include "core/maint/ffi.h"
#include "core/scan_types.h"
#include "core/span.h"
#include "postgres/ffi.h"
#include "table/f1/ffi.h"
#include "col/f1/portable.h"
#include "access/relscan.h"
#include "catalog/indexing.h"
#include "catalog/partition.h"
#include "catalog/pg_trigger.h"
#include "common/hashfn.h"
#include "nodes/parsenodes.h"
#include "parser/parsetree.h"
#include "storage/lwlock.h"
#include "tcop/pquery.h"
#include "utils/array.h"
#include "col/col.h"
#include "col/hll.h"
#include "core/sift.h"

SiftStatus sift_table_pg_store_virtual(TupleTableSlot *in_slot, SiftErrBuf *err) { SIFT_LEAF_TRY(ExecStoreVirtualTuple(in_slot)); }

SiftStatus sift_table_pg_copy_tuple(HeapTuple in_tuple, HeapTuple *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(*out_value = heap_copytuple(in_tuple)); }

SiftStatus sift_table_pg_expand_tuple(MinimalTuple minimaltuple, HeapTuple *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(*out_value = heap_tuple_from_minimal_tuple(minimaltuple)); }

SiftStatus sift_table_pg_missing_attr(TupleDesc in_descriptor, int in_number, Datum *out_datum, bool *out_is_null, SiftErrBuf *err) { SIFT_LEAF_TRY(
		TupleDesc d = in_descriptor;
		Form_pg_attribute att = TupleDescAttr(d, in_number - 1);
		bool isn = false;
		Datum v = getmissingattr(d, in_number, &isn);
		if (!isn)
			v = datumCopy(v, att->attbyval, att->attlen);
		*out_is_null = isn;
		*out_datum = v;
	); }

SiftStatus sift_table_pg_detoast(Datum in_datum, Datum *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(*out_value = PointerGetDatum(detoast_attr((struct varlena *)DatumGetPointer(in_datum)))); }

SiftStatus sift_table_pg_datum_bytes(TupleDesc in_descriptor, Datum in_datum, int in_number, char **out_data, Size *out_length, SiftErrBuf *err) { SIFT_LEAF_TRY(
		Datum d = in_datum;
		Form_pg_attribute att = TupleDescAttr(in_descriptor, in_number - 1);
		if (att->attlen > 0)
			*out_length = att->attlen;
		else {
			d = PointerGetDatum(PG_DETOAST_DATUM(d));
			*out_length = VARSIZE(DatumGetPointer(d));
		}
		*out_data = DatumGetPointer(d);
	); }

SiftStatus sift_table_pg_data_size(TupleDesc in_descriptor, Datum *in_values, bool *in_nulls, Size *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(*out_value = heap_compute_data_size(in_descriptor, in_values, in_nulls)); }

SiftStatus sift_table_pg_fill_tuple(TupleDesc in_descriptor, Datum *in_values, bool *in_nulls, HeapTupleHeader heaptupleheader, uint8 in_flags, Size in_size, bool in_bool, SiftErrBuf *err) { SIFT_LEAF_TRY(
		HeapTupleHeader th = heaptupleheader;
		TupleDesc d = in_descriptor;
		HeapTupleHeaderSetNatts(th, d->natts);
		th->t_hoff = in_flags;
		heap_fill_tuple(d, in_values, in_nulls, (char *)th + in_flags, in_size, &th->t_infomask,
		                in_bool != 0 ? th->t_bits : NULL);
	); }

SiftStatus sift_table_pg_element_type(Oid in_oid, Oid *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(*out_value = get_element_type(in_oid)); }

SiftStatus sift_table_pg_base_type(Oid in_oid, Oid *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(*out_value = getBaseType(in_oid)); }

SiftStatus sift_table_pg_is_domain(Oid in_oid, bool *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(*out_value = get_typtype(in_oid) == TYPTYPE_DOMAIN); }

SiftStatus sift_table_pg_invalidate_relation(Relation in_relation, SiftErrBuf *err) { SIFT_LEAF_TRY(CacheInvalidateRelcache(in_relation)); }

SiftStatus sift_table_pg_paths_scan(Relation in_relation, Snapshot in_snapshot, Oid in_oid, SysScanDesc *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(
		ScanKeyData key;
		ScanKeyInit(&key, 1, BTEqualStrategyNumber, F_OIDEQ, ObjectIdGetDatum(in_oid));
		*out_value = systable_beginscan(in_relation, InvalidOid, false, in_snapshot, 1, &key);
	); }

SiftStatus sift_table_pg_paths_next(Relation in_relation, SysScanDesc sysscandesc, bool *out_ok, HeapTuple *out_tuple, char **out_name, char **out_path, SiftErrBuf *err) { SIFT_LEAF_TRY(
		HeapTuple tup = systable_getnext(sysscandesc);
		TupleDesc d = RelationGetDescr(in_relation);
		*out_tuple = tup;
		if (HeapTupleIsValid(tup)) {
			bool nl;
			*out_name = NameStr(*DatumGetName(heap_getattr(tup, 2, d, &nl)));
			*out_path = TextDatumGetCString(heap_getattr(tup, 3, d, &nl));
		}
		*out_ok = HeapTupleIsValid(tup);
	); }

SiftStatus sift_table_pg_paths_args(FunctionCallInfo in_fc, Oid *out_relid, char **out_column, char **out_path, SiftErrBuf *err) { SIFT_LEAF_TRY(
		FunctionCallInfo fcinfo = in_fc;
		SIFT_ARG_REQUIRED(0, "sift.table_paths_check", "tbl");
		SIFT_ARG_REQUIRED(1, "sift.table_paths_check", "col");
		*out_column = NameStr(*PG_GETARG_NAME(1));
		*out_path = PG_ARGISNULL(2) ? NULL : text_to_cstring(PG_GETARG_TEXT_PP(2));
		*out_relid = PG_GETARG_OID(0);
	); }

SiftStatus sift_table_pg_paths_check(Relation in_relation, const char *in_str, AttrNumber attrnumber, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_tbl_ops(in_relation)->paths_check(in_relation, attrnumber, in_str)); }

SiftStatus sift_table_pg_hot_attrs(Relation in_relation, bool *out_ok, Bitmapset **out_attrs, SiftErrBuf *err) { SIFT_LEAF_TRY(
		Relation rel = in_relation;
		Bitmapset *attrs = RelationGetIndexAttrBitmap(rel, INDEX_ATTR_BITMAP_HOT_BLOCKING);
		*out_attrs = attrs;
		*out_ok = !bms_is_empty(attrs) &&
		          bms_is_empty(RelationGetIndexAttrBitmap(rel, INDEX_ATTR_BITMAP_SUMMARIZED));
	); }

SiftStatus sift_table_pg_attr_equal(Relation in_relation, HeapTuple in_tuple, MinimalTuple minimaltuple, AttrNumber attrnumber, bool *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(
		TupleDesc desc = RelationGetDescr(in_relation);
		MinimalTuple mt = minimaltuple;
		HeapTupleData nw = {.t_len = mt->t_len + MINIMAL_TUPLE_OFFSET,
		                    .t_data = (HeapTupleHeader)((char *)mt - MINIMAL_TUPLE_OFFSET)};
		AttrNumber an = attrnumber;
		bool on, nn;
		Form_pg_attribute att = TupleDescAttr(desc, an - 1);
		Datum ov = heap_getattr(in_tuple, an, desc, &on), fv = heap_getattr(&nw, an, desc, &nn);
		*out_value = on == nn && (on || datumIsEqual(ov, fv, att->attbyval, att->attlen));
	); }

SiftStatus sift_table_pg_init_srf(FunctionCallInfo in_fc, SiftErrBuf *err) { SIFT_LEAF_TRY(InitMaterializedSRF(in_fc, 0)); }

SiftStatus sift_table_pg_put_values(FunctionCallInfo in_fc, Datum *in_values, bool *in_nulls, SiftErrBuf *err) { SIFT_LEAF_TRY(
		ReturnSetInfo *rsi = (ReturnSetInfo *)(in_fc)->resultinfo;
		tuplestore_putvalues(rsi->setResult, rsi->setDesc, in_values, in_nulls);
	); }

SiftStatus sift_table_pg_result_row(FunctionCallInfo in_fc, Datum *in_values, bool *in_nulls, Datum *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(*out_value = sift_result_row(in_fc, in_values, in_nulls)); }

SiftStatus sift_table_pg_split_names(const char *in_str, bool *out_ok, List **out_names, SiftErrBuf *err) { SIFT_LEAF_TRY(
		List *names = NIL;
		bool ok = SplitIdentifierString(pstrdup(in_str), ',', &names);
		*out_names = names;
		*out_ok = ok;
	); }

SiftStatus sift_table_pg_less_operator(Oid in_oid, Oid *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(*out_value = lookup_type_cache(in_oid, TYPECACHE_LT_OPR)->lt_opr); }

SiftStatus sift_table_pg_quote_name(const char *in_str, const char **out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(*out_value = quote_identifier(in_str)); }

SiftStatus sift_table_pg_virtual_sysattr(TupleTableSlot *in_slot, bool *in_nulls, int in_number, Datum *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(*out_value = TTSOpsVirtual.getsysattr(in_slot, in_number, in_nulls)); }

SiftStatus sift_table_pg_virtual_materialize(TupleTableSlot *in_slot, SiftErrBuf *err) { SIFT_LEAF_TRY(TTSOpsVirtual.materialize(in_slot)); }

SiftStatus sift_table_pg_virtual_copy(TupleTableSlot *in_slot, TupleTableSlot *in_slot2, SiftErrBuf *err) { SIFT_LEAF_TRY(TTSOpsVirtual.copyslot(in_slot, in_slot2)); }

SiftStatus sift_table_pg_virtual_heap(TupleTableSlot *in_slot, HeapTuple *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(*out_value = TTSOpsVirtual.copy_heap_tuple(in_slot)); }

SiftStatus sift_table_pg_virtual_minimal(TupleTableSlot *in_slot, uint32 in_number, MinimalTuple *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(
#if PG_VERSION_NUM >= 180000
		*out_value = TTSOpsVirtual.copy_minimal_tuple(in_slot, in_number);
#else
		*out_value = TTSOpsVirtual.copy_minimal_tuple(in_slot);
#endif
	); }

SiftStatus sift_table_pg_virtual_clear(TupleTableSlot *in_slot, SiftErrBuf *err) { SIFT_LEAF_TRY(TTSOpsVirtual.clear(in_slot)); }

SiftStatus sift_table_pg_relation_get(Oid in_oid, Relation *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(*out_value = sift_relation_get(in_oid)); }

SiftStatus sift_table_pg_relation_release(Relation in_relation, SiftErrBuf *err) { SIFT_LEAF_TRY(RelationClose(in_relation)); }

void sift_table_pg_chunk_context(void *in_arg, MemoryContext *out_value) { *out_value = GetMemoryChunkContext(in_arg); }

SiftStatus sift_table_pg_column_expr(Relation in_relation, int in_number, Var **out_variable, Expr **out_expression, SiftErrBuf *err) { SIFT_LEAF_TRY(
		Relation rel = in_relation;
		Form_pg_attribute att = TupleDescAttr(RelationGetDescr(rel), in_number - 1);
		*out_variable = att->attisdropped ? NULL
		                                  : makeVar(1, (AttrNumber)in_number, att->atttypid, att->atttypmod,
		                                            att->attcollation, 0);
		*out_expression = att->attgenerated == ATTRIBUTE_GENERATED_STORED
		                      ? expression_planner((Expr *)build_column_default(rel, att->attnum))
		                      : NULL;
	); }

static bool sift_srcwide_type(Oid typid) {
	return typid == NUMERICOID || typid == INTERVALOID || typid == UUIDOID || typid == BYTEAOID ||
		typid == INETOID || typid == CIDROID || typid == MACADDROID || typid == MACADDR8OID ||
		typid == TIMETZOID || typid == BITOID || typid == VARBITOID || type_is_array(typid) ||
		type_is_range(typid) || type_is_multirange(typid);
}
SiftStatus sift_table_pg_wide_type(Oid in_oid, bool *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(*out_value = sift_srcwide_type(in_oid)); }

SiftStatus sift_table_pg_numeric_key(Datum in_datum, int in_number, int64 *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(*out_value = sift_col_numeric_key(in_number, in_datum, SIFT_COL_ROUND_NEAREST)); }

SiftStatus sift_table_pg_packed_data(Datum in_datum, char **out_data, Size *out_length, SiftErrBuf *err) { SIFT_LEAF_TRY(
		struct varlena *tx = PG_DETOAST_DATUM_PACKED(in_datum);
		*out_length = VARSIZE_ANY_EXHDR(tx);
		*out_data = VARDATA_ANY(tx);
	); }

SiftStatus sift_table_pg_packed_value(Datum in_datum, char **out_data, Size *out_length, SiftErrBuf *err) { SIFT_LEAF_TRY(
		struct varlena *tx = PG_DETOAST_DATUM_PACKED(in_datum);
		*out_length = VARSIZE_ANY(tx);
		*out_data = (char *)tx;
	); }

SiftStatus sift_table_pg_finite_key(Datum in_datum, int in_number, bool *out_ok, int64 *out_key, SiftErrBuf *err) { SIFT_LEAF_TRY(
		Numeric nm = DatumGetNumeric(in_datum);
		if (numeric_is_nan(nm) || numeric_is_inf(nm)) {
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
	); }

SiftStatus sift_table_pg_distinct_stats(Oid in_oid, int16 in_int16, bool *out_ok, double *out_distinct, SiftErrBuf *err) { SIFT_LEAF_TRY(
		HeapTuple tp = SearchSysCache3(STATRELATTINH, ObjectIdGetDatum(in_oid), Int16GetDatum(in_int16),
		                               BoolGetDatum(false));
		if (!HeapTupleIsValid(tp)) {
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
	); }

SiftStatus sift_table_pg_bitmap_next(TableScanDesc in_scan, OffsetNumber *offsetnumber, bool *out_ok, BlockNumber *out_block, bool *out_lossy, bool *out_recheck, int *out_count, SiftErrBuf *err) { SIFT_LEAF_TRY(
#if PG_VERSION_NUM >= 180000
		TableScanDesc sc = in_scan;
		TBMIterateResult r;
		if (!tbm_iterate(&sc->st.rs_tbmiterator, &r)) {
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
	); }

typedef void (*TableLinkFn)(Page, Page, Page, void *);
typedef bool (*TableFinalFn)(void *, TransactionId, CommandId);

SiftStatus sift_table_pg_dir_copy(const SiftDirSnapshot *siftdirsnapshot, SiftDirSnapshot **out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(*out_value = sift_dir_copy(siftdirsnapshot)); }

SiftStatus sift_table_pg_dir_update(Relation in_relation, const SiftDirChange *siftdirchange, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_dir_update(in_relation, siftdirchange)); }

SiftStatus sift_table_pg_lane_grow(Relation in_relation, TableLinkFn tablelinkfn, void *in_arg, BlockNumber in_block, uint64 in_amount, int in_number, Buffer in_buffer, Buffer *out_buffer, bool *out_created, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		bool cr = false;
		Buffer b = sift_lane_grow(in_relation, in_amount, in_block, in_number, in_buffer, TBL_PAGE_INIT,
		                          PG_UINT32_MAX, tablelinkfn, in_arg, &cr);
		*out_created = cr;
		*out_buffer = b;
	); }

SiftStatus sift_table_pg_lane_tail(Relation in_relation, BlockNumber in_block, uint64 in_amount, Buffer *out_buffer, int *out_lane, SiftErrBuf *err) { SIFT_LEAF_TRY(
		BlockNumber tail = in_block;
		int lane = 0;
		Buffer b = sift_lane_lock_tail(in_relation, in_amount, &tail, 1, &lane);
		*out_lane = lane;
		*out_buffer = b;
	); }

SiftStatus sift_table_pg_read_locked(Relation in_relation, BlockNumber in_block, int in_number, Buffer *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(*out_value = sift_lane_read_locked(in_relation, in_block, in_number)); }

SiftStatus sift_table_pg_tomb_append(Relation in_relation, SiftTombLog *tomblog, uint64 in_amount, TransactionId in_xid, CommandId commandid, uint16 in_uint16, uint64 in_amount2, SiftTombKind tombkind, SiftErrBuf *err) {
	SIFT_LEAF_TRY(sift_tomb_append(in_relation, tomblog, in_amount, in_xid, commandid, tombkind, in_uint16, in_amount2));
}

SiftStatus sift_table_pg_tomb_edit(const SiftTombAppend *sifttombappend, const SiftTomb *sifttomb, SiftPageEdit *pageedit, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_tomb_edit(sifttombappend, sifttomb, pageedit)); }

SiftStatus sift_table_pg_tomb_init(SiftTombLog *tomblog, MemoryContext in_parent, SiftDirSnapshot **dirsnapshot, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_tomb_init(tomblog, in_parent, dirsnapshot)); }

SiftStatus sift_table_pg_tomb_segment(Relation in_relation, SiftSegEntry *segentry, uint8 in_flags, SiftSegKind segkind, SiftErrBuf *err) { SIFT_LEAF_TRY(*segentry = sift_tomb_new_segment(in_relation, segkind, in_flags)); }

SiftStatus sift_table_pg_tomb_prepare(Relation in_relation, SiftTombLog *tomblog, SiftTombAppend *tombappend, const SiftTomb *sifttomb, SiftErrBuf *err) {
	SIFT_LEAF_TRY(*tombappend = sift_tomb_prepare_update(in_relation, tomblog, sifttomb));
}

SiftStatus sift_table_pg_tomb_release(Relation in_relation, const SiftTombAppend *sifttombappend, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_tomb_release_update(in_relation, sifttombappend)); }

SiftStatus sift_table_pg_maint_lock(Relation in_relation, bool in_bool, bool *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(*out_value = sift_maint_lock(in_relation, in_bool != 0)); }

void sift_table_pg_maint_unlock(Relation in_relation) { sift_maint_unlock(in_relation); }

SiftStatus
sift_table_pg_maint_replace(Relation in_relation, SiftWriteTarget *writetarget, const uint64 *in_uint64,
                            const SiftSegEntry *siftsegentry, SiftExtent *extent, const char *in_str,
                            int in_number, TimestampTz timestamptz, uint64 in_amount, int in_number2,
                            SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		sift_maint_replace(in_relation, writetarget, in_uint64, in_number2, siftsegentry, extent, in_number,
		                   in_str, timestamptz, in_amount);
	); }

SiftStatus sift_table_pg_request_worker(Relation in_relation, SiftWorkerKind workerkind, bool *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(*out_value = sift_maint_request_worker(in_relation, workerkind)); }

SiftStatus sift_table_pg_worker_connect(ErrorContextCallback *errorcontextcallback, Datum in_datum, Oid *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(*out_value = sift_maint_worker_connect(in_datum, errorcontextcallback)); }

SiftStatus sift_table_pg_free_stats(Relation in_relation, SiftFreeStats *freestats, SiftErrBuf *err) { SIFT_LEAF_TRY(*freestats = sift_store_free_stats(in_relation)); }

SiftStatus sift_table_pg_init_meta(SiftWriteTarget *writetarget, const SiftOptions *siftoptions, const char *in_str, uint32 in_number, SiftErrBuf *err) {
	SIFT_LEAF_TRY(sift_store_init_meta(writetarget, siftoptions, in_number, in_str));
}

SiftStatus sift_table_pg_net_refresh(Relation in_relation, SiftTblRel *tblrel, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_tbl_net_refresh(in_relation, tblrel)); }

SiftStatus sift_table_pg_parallel_enter(bool in_bool, SiftParLeader **out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(*out_value = sift_par_enter(in_bool != 0)); }

SiftStatus sift_table_pg_parallel_setup(SiftParLeader *parleader, const char *in_str, Size in_size, Size in_size2, int in_number, bool *out_value, SiftErrBuf *err) {
	SIFT_LEAF_TRY(*out_value = sift_par_setup(parleader, in_str, in_number, in_size, in_size2, NULL));
}

SiftStatus sift_table_pg_parallel_launch(SiftParLeader *parleader, const char *in_str, Relation in_relation, int in_number, bool *out_value, SiftErrBuf *err) {
	SIFT_LEAF_TRY(*out_value = sift_par_launch(parleader, in_str, in_relation, in_number, NULL));
}

SiftStatus sift_table_pg_launch_workers(SiftParLeader *parleader, int *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(*out_value = sift_par_launch_workers(parleader)); }

SiftStatus sift_table_pg_parallel_wait(SiftParLeader *parleader, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_par_wait(parleader)); }

SiftStatus sift_table_pg_parallel_end(SiftParLeader *parleader, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_par_end(parleader)); }

SiftStatus sift_table_pg_worker_begin(SiftParWorker *parworker, shm_toc *in_shm_toc, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_par_worker_begin(parworker, in_shm_toc)); }

SiftStatus sift_table_pg_worker_end(SiftParWorker *parworker, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_par_worker_end(parworker)); }

void sift_table_pg_err_segment(SiftErrCtx *in_errctx, uint64 in_amount) { sift_errctx_segment(in_errctx, in_amount); }

SiftStatus sift_table_pg_lane_extents(Relation in_relation, const SiftSegEntry *siftsegentry, SiftExtent **out_extents, int *out_count, SiftErrBuf *err) { SIFT_LEAF_TRY(
		int next = 0;
		SiftExtent *ext = sift_lane_extents(in_relation, siftsegentry, &next);
		*out_count = next;
		*out_extents = ext;
	); }

SiftStatus sift_table_pg_check_inspect(Oid in_oid, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_check_inspect(in_oid)); }

SiftStatus sift_table_pg_tomb_rewrite(Relation in_relation, SiftTombLog *tomblog, SiftTombKeep tombkeep, void *in_arg, SiftErrBuf *err) { SIFT_LEAF_TRY((void)sift_tomb_rewrite(in_relation, tomblog, tombkeep, in_arg)); }

SiftStatus sift_table_pg_recycle(Relation in_relation, SiftRelocatePage relocatepage, bool in_bool, uint64 in_amount, int in_number, SiftErrBuf *err) { SIFT_LEAF_TRY(
		(void)sift_recycle(in_relation);
		(void)sift_maint_orphan_sweep(in_relation);
		if (in_bool)
			sift_maint_space_budget(in_relation, relocatepage, in_number, in_amount);
	); }

SiftStatus sift_table_pg_filter_mask(uint64 *in_uint64, SiftTidTest tidtest, void *in_arg, BlockNumber in_block, int *out_value, SiftErrBuf *err) {
	SIFT_LEAF_TRY(*out_value = sift_vis_filter_mask(in_block, in_uint64, tidtest, in_arg));
}

SiftStatus sift_table_pg_load_vblock(Relation in_relation, SiftTblSeg *tblseg, Page in_page, BlockNumber in_block, int in_number, bool *out_ok, uint64 *out_generation, SiftErrBuf *err) { SIFT_LEAF_TRY(
		uint64 gen = 0;
		bool held = false,
		     ok = sift_tbl_load_vblock_in(in_relation, tblseg, in_number, in_block, in_page, &gen, &held);
		*out_generation = gen;
		*out_ok = ok;
	); }

SiftStatus sift_table_pg_lock_segment(Relation in_relation, const SiftTblSeg *sifttblseg, uint32 in_number, Buffer *out_value, SiftErrBuf *err) {
	SIFT_LEAF_TRY(*out_value = sift_tbl_lock_page(in_relation, sifttblseg, in_number));
}

SiftStatus sift_table_pg_schema_create(MemoryContext in_parent, const SiftColDef *siftcoldef, int in_number, SiftColSchema **out_value, SiftErrBuf *err) {
	SIFT_LEAF_TRY(*out_value = sift_cschema_create(in_parent, siftcoldef, in_number));
}

SiftStatus sift_table_pg_batch_add(SiftColBatch *colbatch, const SiftColRow *siftcolrow, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_cbatch_add(colbatch, siftcolrow)); }

SiftStatus sift_table_pg_batch_version(SiftColBatch *colbatch, const SiftColRow *siftcolrow, TransactionId in_xid, CommandId commandid, SiftErrBuf *err) {
	SIFT_LEAF_TRY(sift_cbatch_add_ver(colbatch, siftcolrow, in_xid, commandid));
}

SiftStatus sift_table_pg_write_begin(Relation in_relation, SiftWriteMode writemode, SiftWriteTarget **out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(*out_value = sift_wt_begin(in_relation, writemode)); }

void sift_table_pg_write_expect(SiftWriteTarget *writetarget, uint64 in_amount) { sift_wt_expect(writetarget, in_amount); }

SiftStatus sift_table_pg_write_finish(SiftWriteTarget *writetarget, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_wt_finish(writetarget)); }

SiftStatus sift_table_pg_segment_dirty(SiftColSegment *colsegment, uint32 in_number, bool *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(*out_value = sift_cseg_dirty(colsegment, in_number)); }

void sift_table_pg_unit_sb(SiftColSegment *colsegment, uint32 in_number, uint32 *out_value) { *out_value = sift_cseg_unit_sb(colsegment, in_number); }

SiftStatus
sift_table_pg_merge_segments(Relation in_relation, const SiftColSchema *siftcolschema,
                             const SiftCcPolicy *siftccpolicy, const SiftCPaggSpec *siftcpaggspec,
                             const SiftSegEntry *siftsegentry, TableFinalFn tablefinalfn, void *in_arg,
                             int in_number, int in_number2, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		sift_col_merge_segments(in_relation, siftcolschema, siftccpolicy, siftcpaggspec, siftsegentry,
		                        in_number, in_number2, tablefinalfn, in_arg);
	); }

SiftStatus sift_table_pg_shred_create(MemoryContext in_parent, TupleDesc in_descriptor, const char *in_str, int in_number, SiftColShredAdapter **out_value, SiftErrBuf *err) {
	SIFT_LEAF_TRY(*out_value = sift_col_shred_create_for(in_parent, in_descriptor, in_number, in_str));
}

SiftStatus sift_table_pg_cube_damage(const SiftColSchema *siftcolschema, const uint8 *in_uint8, MemoryContext in_parent, void *testdamage, uint32 in_number, SiftErrBuf *err) { SIFT_LEAF_TRY(
#ifdef SIFT_TESTING
		sift_test_cube_damage(siftcolschema, NULL, in_uint8, in_number, NULL, 0, in_parent,
							  (SiftTestDamage *) testdamage);
#endif
	); }

SiftStatus sift_table_pg_batch_create(MemoryContext in_parent, const SiftColSchema *siftcolschema, SiftColBatch **out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(*out_value = sift_cbatch_create(in_parent, siftcolschema)); }

SiftStatus
sift_table_pg_zone_preds(SiftSrcZoneTests *srczonetests, MemoryContext in_parent, const int *in_int,
                         const SiftSrcConst *siftsrcconst, const SiftSrcPrune *siftsrcprune,
                         SiftColPred *colpred, int in_number, int *out_value, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		*out_value = sift_srczone_preds(srczonetests, in_parent, in_int, siftsrcconst, siftsrcprune,
		                                in_number, colpred);
	); }

SiftStatus sift_table_pg_shred_row(SiftColShredAdapter *colshredadapter, const Datum *in_datum, const bool *in_bool, SiftColRow *colrow, const int *in_int, SiftErrBuf *err) {
	SIFT_LEAF_TRY(sift_col_shred_row(colshredadapter, in_datum, in_bool, colrow, in_int, CurrentMemoryContext));
}

SiftStatus
sift_table_pg_lock_page(Relation in_relation, BlockNumber in_block, LOCKMODE in_mode, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(LockPage(in_relation, in_block, in_mode));
}

SiftStatus sift_table_pg_unlock_page(Relation in_relation, BlockNumber in_block, LOCKMODE in_mode, SiftErrBuf *err) { SIFT_LEAF_TRY(UnlockPage(in_relation, in_block, in_mode)); }

SiftStatus
sift_table_pg_try_lock_page(Relation in_relation, BlockNumber in_block, LOCKMODE in_mode, bool *out_value,
                            SiftErrBuf *err)
{
	SIFT_LEAF_TRY(*out_value = ConditionalLockPage(in_relation, in_block, in_mode));
}

SiftStatus
sift_table_pg_lock_tuple(Relation in_relation, ItemPointer in_tid, LOCKMODE in_mode, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(LockTuple(in_relation, in_tid, in_mode));
}

SiftStatus sift_table_pg_unlock_tuple(Relation in_relation, ItemPointer in_tid, LOCKMODE in_mode, SiftErrBuf *err) { SIFT_LEAF_TRY(UnlockTuple(in_relation, in_tid, in_mode)); }

SiftStatus
sift_table_pg_wait_xact(Relation in_relation, ItemPointer in_tid, TransactionId in_xid, XLTW_Oper xltw_oper,
                        SiftErrBuf *err)
{
	SIFT_LEAF_TRY(XactLockTableWait(in_xid, in_relation, in_tid, xltw_oper));
}

SiftStatus
sift_table_pg_try_lock_relation(Oid in_oid, LOCKMODE in_mode, bool *out_value, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(*out_value = ConditionalLockRelationOid(in_oid, in_mode));
}

SiftStatus sift_table_pg_predicate_lock(Relation in_relation, Snapshot in_snapshot, SiftErrBuf *err) { SIFT_LEAF_TRY(PredicateLockRelation(in_relation, in_snapshot)); }

SiftStatus sift_table_pg_check_conflict(Relation in_relation, ItemPointer in_tid, BlockNumber in_block, SiftErrBuf *err) { SIFT_LEAF_TRY(CheckForSerializableConflictIn(in_relation, in_tid, in_block)); }

SiftStatus sift_table_pg_current_xid(TransactionId *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(*out_value = GetCurrentTransactionId()); }

SiftStatus sift_table_pg_oldest_xid(Relation in_relation, TransactionId *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(*out_value = GetOldestNonRemovableTransactionId(in_relation)); }

SiftStatus sift_table_pg_start_transaction(SiftErrBuf *err) { SIFT_LEAF_TRY(StartTransactionCommand()); }

SiftStatus sift_table_pg_commit_transaction(SiftErrBuf *err) { SIFT_LEAF_TRY(CommitTransactionCommand()); }

SiftStatus sift_table_pg_set_config(const char *in_str, const char *in_str2, SiftErrBuf *err) { SIFT_LEAF_TRY(SetConfigOption(in_str, in_str2, PGC_SUSET, PGC_S_OVERRIDE)); }

SiftStatus sift_table_pg_count_insert(Relation in_relation, PgStat_Counter pgstat_counter, SiftErrBuf *err) { SIFT_LEAF_TRY(pgstat_count_heap_insert(in_relation, pgstat_counter)); }

SiftStatus sift_table_pg_count_delete(Relation in_relation, SiftErrBuf *err) { SIFT_LEAF_TRY(pgstat_count_heap_delete(in_relation)); }

SiftStatus sift_table_pg_count_update(Relation in_relation, bool in_bool, bool in_bool2, SiftErrBuf *err) { SIFT_LEAF_TRY(pgstat_count_heap_update(in_relation, in_bool != 0, in_bool2 != 0)); }

SiftStatus sift_table_pg_transaction_snapshot(Snapshot *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(*out_value = GetTransactionSnapshot()); }

SiftStatus sift_table_pg_register_snapshot(Snapshot in_snapshot, Snapshot *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(*out_value = RegisterSnapshot(in_snapshot)); }

SiftStatus sift_table_pg_unregister_snapshot(Snapshot in_snapshot, SiftErrBuf *err) { SIFT_LEAF_TRY(UnregisterSnapshot(in_snapshot)); }

void sift_table_pg_cv_init(ConditionVariable *in_condition) { ConditionVariableInit(in_condition); }

void sift_table_pg_cv_prepare(ConditionVariable *in_condition) { ConditionVariablePrepareToSleep(in_condition); }

SiftStatus sift_table_pg_cv_sleep(ConditionVariable *in_condition, uint32 in_number, SiftErrBuf *err) { SIFT_LEAF_TRY(ConditionVariableSleep(in_condition, in_number)); }

void sift_table_pg_cv_cancel(void) { ConditionVariableCancelSleep(); }

void sift_table_pg_cv_broadcast(ConditionVariable *in_condition) { ConditionVariableBroadcast(in_condition); }

SiftStatus sift_table_pg_alloc_context(MemoryContext in_parent, bool in_bool, MemoryContext *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(
		MemoryContext parent = in_parent ? in_parent : CurrentMemoryContext;
		*out_value = (in_bool != 0 ? AllocSetContextCreate(parent, "sift_table f1", ALLOCSET_DEFAULT_SIZES)
		                           : AllocSetContextCreate(parent, "sift_table f1", ALLOCSET_SMALL_SIZES));
	); }

SiftStatus sift_table_pg_window_context(MemoryContext in_parent, MemoryContext *out_value, SiftErrBuf *err) {
	SIFT_LEAF_TRY(*out_value = sift_mem_allocset_create(in_parent ? in_parent : CurrentMemoryContext, "sift_table f1 window"));
}

SiftStatus sift_table_pg_vacuum_delay(SiftErrBuf *err) { SIFT_LEAF_TRY(sift_vacuum_delay_point()); }

SiftStatus sift_table_pg_update_relstats(Relation in_relation, BlockNumber in_block, double in_count, TransactionId in_xid, MultiXactId multixactid, bool in_bool, SiftErrBuf *err) { SIFT_LEAF_TRY(
		bool fz = false, mz = false;
		sift_vac_update_relstats(in_relation, in_block, in_count, 0, 0, in_bool != 0, in_xid, multixactid,
		                         &fz, &mz, false);
	); }

SiftStatus sift_table_pg_report_vacuum(Relation in_relation, double in_count, double in_count2, TimestampTz timestamptz, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_pgstat_report_vacuum(in_relation, in_count, in_count2, timestamptz)); }

SiftStatus sift_table_pg_phase_wait(int in_number, SiftErrBuf *err) { SIFT_LEAF_TRY(
#ifdef SIFT_TESTING
		sift_test_phase_wait_id((SiftTestPhase)in_number);
#endif
	); }

SiftStatus sift_table_pg_test_gate(int in_number, SiftErrBuf *err) { SIFT_LEAF_TRY(
#ifdef SIFT_TESTING
		sift_tbl_gate(in_number);
#endif
	); }

SiftStatus sift_table_pg_maintenance_lock(Relation in_relation, bool in_bool, TransactionId in_xid, bool *out_ok, uint64 *out_horizon, SiftErrBuf *err) { SIFT_LEAF_TRY(
		FullTransactionId h = FullTransactionIdFromAllowableAt(ReadNextFullTransactionId(), in_xid);
		*out_horizon = U64FromFullTransactionId(h);
		*out_ok = sift_maint_lock(in_relation, in_bool != 0);
	); }

SiftStatus sift_table_pg_snapshot_conflict(Relation in_relation, uint64 in_amount, SiftErrBuf *err) { SIFT_LEAF_TRY(
		FullTransactionId h = FullTransactionIdFromU64(in_amount);
		FullTransactionIdRetreat(&h);
		(void)sift_wal_snapshot_conflict(in_relation, InvalidBlockNumber, h);
	); }

SiftStatus sift_table_pg_cache_context(MemoryContext *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(*out_value = sift_cache_create_context("sift cache table")); }

SiftStatus sift_table_pg_check_write(const char *in_str, SiftErrBuf *err) { SIFT_LEAF_TRY(
		PreventCommandIfReadOnly(in_str);
		PreventCommandDuringRecovery(in_str);
	); }

SiftStatus sift_table_pg_check_acl(Oid in_oid, AclMode in_mask, AclResult *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(*out_value = pg_class_aclcheck(in_oid, GetUserId(), in_mask)); }

SiftStatus sift_table_pg_missing_relation(Oid in_oid, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_rel_missing(in_oid)); }

SiftStatus sift_table_pg_report_message(const char *in_str, const char *in_str2, const char *in_str2b, int in_number, SiftErrBuf *err) { SIFT_LEAF_TRY(
		ereport(in_number, (errmsg("%s", in_str), in_str2 ? errdetail("%s", in_str2) : 0,
		                    in_str2b ? errhint("%s", in_str2b) : 0));
	); }

void sift_table_pg_vacuum_costs(void) { VacuumUpdateCosts(); }

SiftStatus sift_table_pg_worker_nap(int in_number, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_worker_nap(in_number)); }

SiftStatus sift_table_pg_log_maintenance(Relation in_relation, const char *in_str, TimestampTz timestamptz, int64 in_amount, int64 in_amount2, SiftErrBuf *err) {
	SIFT_LEAF_TRY(sift_log_maint(in_relation, in_str, timestamptz, in_amount2, in_amount));
}

SiftStatus sift_table_pg_flush_reads(Relation in_relation, SiftMetaPageData *metapagedata, SiftMetaReads *metareads, SiftErrBuf *err) { SIFT_LEAF_TRY(
		sift_scans_note(in_relation, metapagedata);
		sift_reads_flush(in_relation, NULL, NULL, metareads);
	); }

SiftStatus sift_table_pg_count_scan(Relation in_relation, SiftErrBuf *err) { SIFT_LEAF_TRY(pgstat_count_heap_scan(in_relation)); }

SiftStatus sift_table_pg_tuple_stats(Relation in_relation, Oid in_oid, double *out_dead, double *out_tuples, SiftErrBuf *err) { SIFT_LEAF_TRY(
		PgStat_StatTabEntry *tab = pgstat_fetch_stat_tabentry(in_oid);
		double dead = tab ? Max((double)tab->dead_tuples, 0.0) : 0.0, rt = (in_relation)->rd_rel->reltuples;
		*out_dead = dead;
		*out_tuples = rt;
	); }

SiftStatus sift_table_pg_vacuum_deferred(uint64 in_amount, int in_number, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_vacuum_say_deferred(in_number, in_amount)); }

SiftStatus sift_table_pg_tomb_entries(Relation in_relation, const SiftDirSnapshot *siftdirsnapshot, uint64 *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(*out_value = sift_tomb_entries(in_relation, siftdirsnapshot)); }

static inline const char * sift_hll_spec_parse(const char *opt, const SiftColSchema *s, const char *const *names, bool *leaf) {
	return sift_cpagg_leaf_list(opt, s, names, leaf, sift_hll_leaf_ok, "not an int2, int4, int8, date, timestamp, timestamptz, text, varchar or uuid column");
}

SIFT_PG_LEAF(sift_root_pg_column, (int32 arg_i320, void **arg_p1, int32 *arg_i322, void **arg_p0, void **arg_p2,
								   int32 arg_i323, int32 arg_i324, void **arg_p4, void *arg_p3, uint32 *arg_u320,
								   uint64 *arg_u640, uint64 *arg_u641, SiftErrBuf *err))
{
	int32 k = arg_i320;
	if (k == 0 || k == 1) {
		SiftColRel *rel = (*arg_p1);
		if (k == 0) {
			rel->f1 = palloc0(sizeof(SiftColF1Rel));
			(*arg_i322) = sift_conn_leaves((*arg_p0), (*arg_p2), arg_i323, arg_i324, rel->f1->conn_found, &rel->f1->nconn);
		}
		else {
			rel->f1->policy = palloc(rel->schema->ncols * sizeof(SiftCcPolicy));
			sift_col_parse_compression((*arg_p0), (*arg_p2), rel->schema->ncols, rel->f1->policy);
		}
	}
	else if (k == 2)
		(*arg_p4) = (void *) sift_hll_spec_parse((*arg_p0), (*arg_p1), (*arg_p2), arg_p3);
	else if (k == 3) {
		const char *p = (*arg_p0);
		(*arg_p1) = sift_ident_take(&p, ",");
		(*arg_p0) = (void *) p;
	}
	else if (k == 4 || k == 5)
		(k == 4 ? (sift_col_alter_reconcile((*arg_p0)), sift_list_lookup_format1((*arg_p0))) : sift_conn_route_check_parents((*arg_p0), (*arg_p1), SIFT_FORMAT_MAJOR));
	else if (k == 6) {
		SiftColIndexMeta *m = palloc(sizeof(SiftColIndexMeta));
		*m = *sift_col_index_defs((*arg_p0));
		m->cols = sift_col_rel_private((*arg_p0), CurrentMemoryContext)->meta.cols;
		(*arg_p1) = m;
		(*arg_p2) = &m->stats;
		(*arg_u320) = m->heapoid;
	}
	else if (k == 7) {
		SiftColIndexStats *ms = (*arg_p2);
		BlockNumber rp = RelationGetNumberOfBlocks((*arg_p0));
		BlockNumber vis = 0;
		BlockNumber cln = 0;
		ms->heap_pages = rp;
		sift_vis_count((*arg_p0), rp, &vis, &cln);
		ms->allvisible_frac = rp > 0 ? (double) vis / rp : 0;
		ms->clean_frac = rp > 0 ? (double) cln / ((rp + SIFT_SB_PAGES - 1) / SIFT_SB_PAGES) : 0;
	}
	else
		sift_cwbuf_summary((*arg_p0), (*arg_p1), &(*arg_u640), &(*arg_u641));
}
SIFT_PG_END
SIFT_PG_LEAF(sift_root_pg_command, (int32 arg_i320, uint32 *arg_u320, bool *arg_b0, SiftErrBuf *err)) {
	int32 k = arg_i320;
	if (k < 5)
		(*arg_u320) = k == 0   ? GetCurrentCommandId(true)
					  : k == 1 ? GetCurrentTransactionId()
					  : k == 2 ? GetCurrentSubTransactionId()
					  : k == 3 ? ReadNextTransactionId()
							   : GetOldestNonRemovableTransactionId(NULL);
	else
		(*arg_b0) = TransactionIdIsCurrentTransactionId((*arg_u320));
} SIFT_PG_END
SIFT_PG_LEAF(sift_root_pg_query, (int32 arg_i320, void *arg_p0, void **arg_p1, void **arg_p2, void **arg_p3, void **arg_p4, bool *arg_b0, bool *arg_b1, uint32 *arg_u320, int32 *arg_i322, SiftErrBuf *err)) {
	int32 k = arg_i320;
	if (k == 0) {
		QueryDesc  *qd = arg_p0;
		PlannedStmt *ps = qd->plannedstmt;
		(*arg_p1) = qd->estate;
		(*arg_p2) = ps->planTree;
		(*arg_p3) = ps->subplans;
		(*arg_p4) = ps;
		(*arg_b0) = ps->commandType != CMD_SELECT || ps->hasModifyingCTE;
		(*arg_b1) = ps->commandType == CMD_DELETE || ps->hasModifyingCTE;
	}
	else if (k == 1) {
		ModifyTable *mt = (arg_p0 != NULL && IsA(arg_p0, ModifyTable)) ? (ModifyTable *) arg_p0 : NULL;
		(*arg_b0) = mt != NULL && mt->onConflictAction != ONCONFLICT_NONE;
		(*arg_b1) = mt != NULL && (mt->operation == CMD_UPDATE || mt->operation == CMD_MERGE || mt->onConflictAction == ONCONFLICT_UPDATE);
		(*arg_u320) = mt != NULL && mt->operation == CMD_INSERT && mt->onConflictAction == ONCONFLICT_UPDATE ? rt_fetch(mt->nominalRelation, ((PlannedStmt *) (*arg_p1))->rtable)->relid : InvalidOid;
	}
	else if (k == 2) {
		PlannedStmt *ps = arg_p0;
		int			n = sift_result_rel_count(ps);
		Oid		   *arr = n > 0 ? palloc(n * sizeof(Oid)) : NULL;
		int			i = 0;
		if (n > 0)
			sift_result_rel_collect(ps, arr, i);
		(*arg_p1) = arr;
		(*arg_i322) = n;
	}
	else if (k == 3) {
		(*arg_b0) = IsTransactionState() && ActivePortal != NULL;
		(*arg_b1) = (*arg_b0) && list_length(ActivePortal->stmts) == 1 && !(error_context_stack != NULL && error_context_stack->previous != NULL);
		(*arg_u320) = InvalidOid;
		if ((*arg_b1)) {
			PlannedStmt *ps = linitial_node(PlannedStmt, ActivePortal->stmts);
			if (ps->utilityStmt != NULL && IsA(ps->utilityStmt, CopyStmt) && ((CopyStmt *) ps->utilityStmt)->is_from)
				(*arg_u320) = RangeVarGetRelid(((CopyStmt *) ps->utilityStmt)->relation, NoLock, true);
		}
	}
	else {
		Relation	tr = NULL;
		SysScanDesc sc = sift_host_oid_scan_begin(TriggerRelationId, TriggerRelidNameIndexId, Anum_pg_trigger_tgrelid, (*arg_u320), &tr);
		HeapTuple	tp;
		bool		found = false;
		while (!found && HeapTupleIsValid(tp = systable_getnext(sc))) {
			int16		t = ((Form_pg_trigger) GETSTRUCT(tp))->tgtype;
			found = TRIGGER_FOR_BEFORE(t) && !TRIGGER_FOR_ROW(t) && TRIGGER_FOR_INSERT(t);
		}
		systable_endscan(sc);
		table_close(tr, AccessShareLock);
		(*arg_b0) = found;
	}
} SIFT_PG_END
SIFT_PG_LEAF(sift_root_pg_owner, (int32 arg_i320, void *arg_p0, void **arg_p1, int64 *arg_i640, bool *arg_b0, bool arg_b1, uint64 arg_u640, void **arg_p2, void **arg_p3, void **arg_p4, int32 arg_i322, int64 arg_i641, SiftErrBuf *err)) {
	int32 k = arg_i320;
	ResourceOwner saved = CurrentResourceOwner;
	if (arg_p0 != NULL)
		CurrentResourceOwner = arg_p0;
	if (k == 0)
		(*arg_p1) = tuplesort_begin_datum(INT8OID, Int8LessOperator, InvalidOid, false, (int) (sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 3) / 1024), NULL, TUPLESORT_NONE);
	else if (k == 1)
		tuplesort_putdatum((*arg_p1), Int64GetDatum((*arg_i640)), false);
	else if (k == 2)
		((*arg_b0) ? tuplesort_rescan : arg_b1 ? tuplesort_end : tuplesort_performsort)((*arg_p1));
	else if (k == 3) {
		Datum		d = 0;
		bool		isn = false;
		(*arg_b0) = tuplesort_getdatum((*arg_p1), true, false, &d, &isn, NULL);
		(*arg_i640) = DatumGetInt64(d);
	}
	else if (k == 4) {
		AttrNumber	att[] = {1, 2, 3};
		Oid			ops[] = {Int8LessOperator, Int4LessOperator, Int8LessOperator};
		Oid			coll[] = {InvalidOid, InvalidOid, InvalidOid};
		bool		nf[] = {false, false, false};
		Oid			tps[] = {INT8OID, INT4OID, INT8OID, BYTEAOID};
		TupleDesc	desc = CreateTemplateTupleDesc(4);
		bytea	   *img = palloc(VARHDRSZ + (Size) arg_u640);
		for (int i = 0; i < 4; i++)
			TupleDescInitEntry(desc, i + 1, "c", tps[i], -1, 0);
		sift_tupdesc_finalize(desc);
		SET_VARSIZE(img, VARHDRSZ + (Size) arg_u640);
		(*arg_p2) = MakeSingleTupleTableSlot(desc, &TTSOpsVirtual);
		(*arg_p3) = MakeSingleTupleTableSlot(desc, &TTSOpsMinimalTuple);
		(*arg_p4) = img;
		(*arg_p1) = tuplesort_begin_heap(desc, 3, att, ops, coll, nf, (int) (sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 3) / 1024), NULL, (*arg_b0) ? TUPLESORT_RANDOMACCESS : TUPLESORT_NONE);
	}
	else if (k == 5) {
		TupleTableSlot *put = (*arg_p2);
		memcpy(VARDATA((bytea *) (*arg_p3)), (*arg_p4), (Size) arg_u640);
		ExecClearTuple(put);
		put->tts_values[0] = Int64GetDatum((*arg_i640));
		put->tts_values[1] = Int32GetDatum(arg_i322);
		put->tts_values[2] = Int64GetDatum(arg_i641);
		put->tts_values[3] = PointerGetDatum((*arg_p3));
		memset(put->tts_isnull, false, 4);
		ExecStoreVirtualTuple(put);
		tuplesort_puttupleslot((*arg_p1), put);
	}
	else {
		bool		isn = false;
		(*arg_b0) = tuplesort_gettupleslot((*arg_p1), true, false, (*arg_p2), NULL);
		if ((*arg_b0))
			memcpy((*arg_p3), VARDATA_ANY(DatumGetByteaPP(slot_getattr((*arg_p2), 4, &isn))), (Size) arg_u640);
	}
	CurrentResourceOwner = saved;
} SIFT_PG_END
