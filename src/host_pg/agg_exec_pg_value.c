/* check-memory: allow-allocs statement-scoped leaf primitives only */
#include "postgres.h"
#include "access/detoast.h"
#include "access/hash.h"
#include "access/table.h"
#include "catalog/index.h"
#include "catalog/pg_aggregate.h"
#include "catalog/pg_authid.h"
#include "catalog/pg_inherits.h"
#include "catalog/pg_proc.h"
#include "datatype/timestamp.h"
#include "executor/instrument.h"
#include "executor/nodeIndexscan.h"
#include "funcapi.h"
#include "libpq/pqformat.h"
#include "optimizer/optimizer.h"
#include "optimizer/pathnode.h"
#include "parser/parse_oper.h"
#include "parser/parsetree.h"
#include "rewrite/rewriteManip.h"
#include "storage/lmgr.h"
#include "utils/acl.h"
#include "utils/datum.h"
#include "utils/fmgroids.h"
#include "utils/ruleutils.h"
#include "utils/selfuncs.h"
#include "storage/proc.h"
#include "utils/sortsupport.h"
#include "utils/syscache.h"
#include "utils/timestamp.h"
#include "utils/typcache.h"
#include "utils/uuid.h"
#include "agg/ffi.h"
#include "agg/cost/ffi.h"
#include "agg/exec/int.h"
#include "agg/expr/pg.h"
#include "agg/first/ffi.h"
#include "agg/fuse/ffi.h"
#include "agg/group/ffi.h"
#include "agg/join/ffi.h"
#include "agg/order/ffi.h"
#include "agg/osa/ffi.h"
#include "agg/plan/ffi.h"
#include "agg/qual/ffi.h"
#include "agg/scope/ffi.h"
#include "agg/star/ffi.h"
#include "agg/two/ffi.h"
#include "agg/win/ffi.h"
#include "col/am/ffi.h"
#include "core/ffi.h"
#include "col/hll.h"
#include "core/maint/pacer.h"
#include "core/shm/ffi.h"
#include "host_pg/plan_bridge.h"
static SiftCatMemo proc_memo_ring = SIFT_CATMEMO_SYSCACHES(PROCOID);

extern SiftStatus sift_ca_numeric(const uint16 *arg0, int32 index0, uint64 *value0, uint32 oid0, uint32 oid1,
								  uint32 oid2, uint32 oid3, SiftErrBuf *err);
SiftStatus
sift_ca_numeric(const uint16 *arg0, int32 index0, uint64 *value0, uint32 oid0, uint32 oid1, uint32 oid2,
				uint32 oid3, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		const uint32 header[] = {oid0, oid1, oid2, oid3};
		char buf[(4 + 21) * sizeof(uint16)];
		StringInfoData w = {.data = buf, .maxlen = sizeof(buf)};
		for (int i = 0; i < 4 + index0; i++)
			pq_writeint16(&w, i < 4 ? (int16)header[i] : (int16)((const uint16 *)arg0)[index0 - 1 - (i - 4)]);
		(*value0) = (uint64)DirectFunctionCall3(numeric_recv, PointerGetDatum(&w),
												ObjectIdGetDatum(InvalidOid), Int32GetDatum(-1));
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ca_raw_size(uint64 *value0, SiftErrBuf *err);
SiftStatus
sift_ca_raw_size(uint64 *value0, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		(*value0) = (uint64)toast_raw_datum_size((Datum)(*value0));
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ca_image_hash(bool flag0, int32 index0, uint64 *value0, uint32 oid1, SiftErrBuf *err);
SiftStatus
sift_ca_image_hash(bool flag0, int32 index0, uint64 *value0, uint32 oid1, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		(*value0) = (uint64)hash_combine(murmurhash32(oid1),
										 datum_image_hash((Datum)(*value0), flag0, (int16)index0));
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ca_image_eq(bool flag0, int32 index0, uint64 *value0, uint64 value1, SiftErrBuf *err);
SiftStatus
sift_ca_image_eq(bool flag0, int32 index0, uint64 *value0, uint64 value1, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		(*value0) = (uint64)datum_image_eq((Datum)(*value0), (Datum)value1, flag0, (int16)index0);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ca_text(void **arg0, uint64 value0, uint32 *oid0, SiftErrBuf *err);
SiftStatus
sift_ca_text(void **arg0, uint64 value0, uint32 *oid0, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		const text *t = pg_detoast_datum_packed((struct varlena *)DatumGetPointer((Datum)value0));
		((*arg0) = VARDATA_ANY(t), (*oid0) = VARSIZE_ANY_EXHDR(t));
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ca_serialize(bool flag0, void **arg0, int32 index0, uint64 *value0, uint32 *oid0,
									SiftErrBuf *err);
SiftStatus
sift_ca_serialize(bool flag0, void **arg0, int32 index0, uint64 *value0, uint32 *oid0, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		bool n = false;
		uint32 len =
			(*oid0) == 2 ? (uint32)datumEstimateSpace((Datum)(*value0), false, flag0, (int16)index0) : 0;
		char *buf = (*oid0) == 2 ? palloc(len) : NULL;
		char *at =
			(*oid0) == 0
				? (char *)sift_hbytes_room((SiftHugeBytes *)(*arg0),
										   datumEstimateSpace((Datum)(*value0), false, flag0, (int16)index0))
			: (*oid0) == 2 ? buf
						   : (char *)(*arg0);
		if ((*oid0) != 1)
			datumSerialize((Datum)(*value0), false, flag0, (int16)index0, &at);
		(*oid0) == 0
			? (void)(((SiftHugeBytes *)(*arg0))->len = (Size)(at - (char *)((SiftHugeBytes *)(*arg0))->buf))
		: (*oid0) == 2 ? (void)(((*arg0) = buf, (*oid0) = len))
					   : (void)((*value0) = (uint64)datumRestore(&at, &n), (*arg0) = at);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ca_type(bool *flag0, bool *flag1, bool *flag2, FmgrInfo *arg0, void *arg1,
							   int32 *index0, uint64 *value0, uint32 *oid0, uint32 *oid1, uint32 *oid2,
							   uint32 *oid3, SiftErrBuf *err);
SiftStatus
sift_ca_type(bool *flag0, bool *flag1, bool *flag2, FmgrInfo *arg0, void *arg1, int32 *index0, uint64 *value0,
			 uint32 *oid0, uint32 *oid1, uint32 *oid2, uint32 *oid3, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		TypeCacheEntry *te =
			lookup_type_cache((*oid0), TYPECACHE_HASH_PROC_FINFO | TYPECACHE_EQ_OPR_FINFO |
										   TYPECACHE_CMP_PROC_FINFO | TYPECACHE_LT_OPR | TYPECACHE_GT_OPR);
		if (arg0)
			fmgr_info_copy(&((FmgrInfo *)arg0)[0], &te->hash_proc_finfo, (MemoryContext)arg1),
				fmgr_info_copy(&((FmgrInfo *)arg0)[1], &te->eq_opr_finfo, (MemoryContext)arg1),
				OidIsValid(te->cmp_proc)
					? fmgr_info_copy(&((FmgrInfo *)arg0)[2], &te->cmp_proc_finfo, (MemoryContext)arg1)
					: (void)0;
		((*value0) = sizeof(FmgrInfo), (*oid0) = 0, (*oid1) = te->eq_opr, (*oid2) = te->lt_opr,
		 (*oid3) = te->gt_opr, (*index0) = te->typlen, (*flag0) = OidIsValid(te->eq_opr),
		 (*flag1) = OidIsValid(te->hash_proc), (*flag2) = te->typbyval);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ca_sort_support(void *arg0, void **arg1, uint32 oid1, uint32 oid2, SiftErrBuf *err);
SiftStatus
sift_ca_sort_support(void *arg0, void **arg1, uint32 oid1, uint32 oid2, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		SortSupportData *ss = MemoryContextAllocZero((MemoryContext)arg0, sizeof(SortSupportData));
		*ss = (SortSupportData){.ssup_cxt = (MemoryContext)arg0, .ssup_collation = oid1};
		PrepareSortSupportFromOrderingOp(oid2, ss);
		(*arg1) = ss;
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ca_tell(int64 *num0, BufFile *arg0, int32 *index0);
SiftStatus
sift_ca_tell(int64 *num0, BufFile *arg0, int32 *index0)
{
	int fn = 0;
	off_t off = 0;
	BufFileTell((BufFile *)arg0, &fn, &off);
	((*index0) = fn, (*num0) = (int64)off);
	return SIFT_STATUS_OK;
}

extern SiftStatus sift_ca_compare(void *arg0, int32 *index0, uint64 value0, uint64 value1, SiftErrBuf *err);
SiftStatus
sift_ca_compare(void *arg0, int32 *index0, uint64 value0, uint64 value1, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		(void)((*index0) =
				   ApplySortComparator((Datum)value0, false, (Datum)value1, false, (SortSupport)arg0));
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ca_read(bool flag0, BufFile *arg0, void *arg1, uint64 *value0, SiftErrBuf *err);
SiftStatus
sift_ca_read(bool flag0, BufFile *arg0, void *arg1, uint64 *value0, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		(void)((*value0) = BufFileReadMaybeEOF((BufFile *)arg0, arg1, (size_t)(*value0), flag0));
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ca_seek(int64 num0, BufFile *arg0, SiftErrBuf *err);
SiftStatus
sift_ca_seek(int64 num0, BufFile *arg0, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		if (BufFileSeekBlock((BufFile *)arg0, num0) != 0)
			ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg("could not seek a spill file of the groups"),
							errhint("Check the free space of the temporary tablespace.")));
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ca_indexes(void *arg0, void **arg1, SiftErrBuf *err);
SiftStatus
sift_ca_indexes(void *arg0, void **arg1, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		(void)((*arg1) = RelationGetIndexList((Relation)arg0));
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ca_desc_equal(bool *flag0, void *arg0, void *arg1, SiftErrBuf *err);
SiftStatus
sift_ca_desc_equal(bool *flag0, void *arg0, void *arg1, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		(void)((*flag0) = equalTupleDescs((TupleDesc)arg0, (TupleDesc)arg1));
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ca_generation(uint64 *value0);
SiftStatus
sift_ca_generation(uint64 *value0)
{
	(void)((*value0) = sift_catmemo_gen(&proc_memo_ring));
	return SIFT_STATUS_OK;
}

extern SiftStatus sift_ca_catalogs(int32 *index0, int32 *index1, int32 *index2, int32 *index3, uint32 *oid0,
								   uint32 *oid1, uint32 *oid2, uint32 *oid3, uint32 *oid4);
SiftStatus
sift_ca_catalogs(int32 *index0, int32 *index1, int32 *index2, int32 *index3, uint32 *oid0, uint32 *oid1,
				 uint32 *oid2, uint32 *oid3, uint32 *oid4)
{
	(void)(((*index0) = RELOID, (*index1) = PROCOID, (*index2) = OPEROID, (*index3) = TYPEOID, (*oid0) = 0,
			(*oid1) = 0, (*oid2) = 0, (*oid3) = GetUserId(), (*oid4) = COLLOID));
	return SIFT_STATUS_OK;
}

extern SiftStatus sift_ca_covers(bool *flag0, void *arg0, uint32 oid1, SiftErrBuf *err);
SiftStatus
sift_ca_covers(bool *flag0, void *arg0, uint32 oid1, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		if (ConditionalLockRelationOid(oid1, AccessShareLock))
		{
			Relation ix = try_index_open(oid1, NoLock);
			ix ? index_close(ix, ((*flag0) = sift_jrnl_covers_rows((Relation)arg0, ix)) ? NoLock
																						: AccessShareLock)
			   : UnlockRelationOid(oid1, AccessShareLock);
		}
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ca_relation(bool *flag0, void **arg0, void **arg1, void **arg2, void **arg3,
								   uint32 *oid0, uint32 *oid1, uint32 *oid2, uint32 *oid3, SiftErrBuf *err);
SiftStatus
sift_ca_relation(bool *flag0, void **arg0, void **arg1, void **arg2, void **arg3, uint32 *oid0, uint32 *oid1,
				 uint32 *oid2, uint32 *oid3, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		Relation h = (Relation)(*arg0);
		Oid rid = RelationGetRelid(h);
		(*arg1) ? (void)(*(RelFileLocator *)(*arg1) = h->rd_locator) : (void)0,
			(*arg2) ? (void)(*(TupleDesc *)(*arg2) = CreateTupleDescCopyConstr(RelationGetDescr(h)))
					: (void)0,
			((*arg0) = NULL, (*arg1) = NULL, (*arg2) = NULL, (*arg3) = RelationGetDescr(h), (*oid0) = 0,
			 (*oid1) = rid, (*oid2) = GetSysCacheHashValue1(RELOID, ObjectIdGetDatum(rid)),
			 (*oid3) = GetUserId(), (*flag0) = agg_relid_has_rls(rid));
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ca_locator(bool *flag0, void **arg0, const SiftConnStamp *arg1, void *arg2,
								  uint32 oid0, uint32 oid1, uint32 *oid2, SiftErrBuf *err);
SiftStatus
sift_ca_locator(bool *flag0, void **arg0, const SiftConnStamp *arg1, void *arg2, uint32 oid0, uint32 oid1,
				uint32 *oid2, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		Relation ix = index_open(oid1, NoLock);
		oid0 == 3 ? (void)(*(RelFileLocator *)(*arg0) = ix->rd_locator) : (void)0,
			(*oid2) = oid0 == 3 ? GetSysCacheHashValue1(RELOID, ObjectIdGetDatum(oid1)) : 0,
			(*flag0) = oid0 == 4 ? sift_jrnl_unchanged((Relation)(*arg0), ix, (const SiftConnStamp *)arg1,
													   (Snapshot)arg2)
								 : oid0 == 5 && sift_jrnl_take((Relation)(*arg0), ix, (Snapshot)arg2,
															   (SiftConnStamp *)arg1) == SIFT_CONN_OK,
			index_close(ix, NoLock);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ca_procedure(bool *flag0, bool *flag1, bool *flag2, bool *flag3, bool flag4,
									void **arg0, void **arg1, List *arg2, List *arg3, int32 *index0,
									uint32 *oid0, uint32 *oid1, uint32 *oid2, uint32 oid3, uint32 oid4,
									bool input_b2, SiftErrBuf *err);
SiftStatus
sift_ca_procedure(bool *flag0, bool *flag1, bool *flag2, bool *flag3, bool flag4, void **arg0, void **arg1,
				  List *arg2, List *arg3, int32 *index0, uint32 *oid0, uint32 *oid1, uint32 *oid2,
				  uint32 oid3, uint32 oid4, bool input_b2, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		HeapTuple t = SearchSysCache1(PROCOID, ObjectIdGetDatum((*oid1)));
		if (!HeapTupleIsValid(t))
			ereport(ERROR, (errcode(ERRCODE_UNDEFINED_FUNCTION), errmsg("function %u does not exist", *oid1)));
		Form_pg_proc p = (Form_pg_proc)GETSTRUCT(t);
		char *src = TextDatumGetCString(SysCacheGetAttrNotNull(PROCOID, t, Anum_pg_proc_prosrc));
		bool r =
			(*flag2) && agg_builtin_call_raises_queries(NameStr(p->proname), src, (List *)(*arg0), oid3, oid4,
														(Node *)(*arg1), (List *)arg2, (List *)arg3, flag4);
		((*arg0) = input_b2 ? NULL : pstrdup(NameStr(p->proname)), (*arg1) = input_b2 ? NULL : src,
		 (*oid0) = 0, (*oid1) = 0, (*oid2) = p->prorettype, (*index0) = (int32)p->provolatile,
		 (*flag0) = p->proretset,
		 (*flag1) = p->provolatile == PROVOLATILE_VOLATILE && agg_volatile_call_quiet(src, NIL),
		 (*flag2) = false, (*flag3) = r),
			(*arg1) ? (void)0 : pfree(src), ReleaseSysCache(t);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ca_index(bool *flag0, bool *flag1, bool *flag2, bool *flag3, void *arg0, int32 *index0,
								int32 *index1, int32 *index2, uint32 *oid0, uint32 *oid1, uint32 *oid2,
								bool input_b4, uint32 input_w1, SiftErrBuf *err);
SiftStatus
sift_ca_index(bool *flag0, bool *flag1, bool *flag2, bool *flag3, void *arg0, int32 *index0, int32 *index1,
			  int32 *index2, uint32 *oid0, uint32 *oid1, uint32 *oid2, bool input_b4,
			  uint32 input_w1, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		{
			HeapTuple ct = SearchSysCache1(RELOID, ObjectIdGetDatum((*oid1))), it;
			bool ne, np;
			Oid am;
			if (!HeapTupleIsValid(ct))
				goto done;
			am = ((Form_pg_class)GETSTRUCT(ct))->relam, ReleaseSysCache(ct),
			it = SearchSysCache1(INDEXRELID, ObjectIdGetDatum((*oid1)));
			if (!HeapTupleIsValid(it))
				goto done;
			(void)SysCacheGetAttr(INDEXRELID, it, Anum_pg_index_indexprs, &ne),
				(void)SysCacheGetAttr(INDEXRELID, it, Anum_pg_index_indpred, &np);
			if (arg0)
			{
				oidvector *ic = (oidvector *)DatumGetPointer(
					SysCacheGetAttrNotNull(INDEXRELID, it, Anum_pg_index_indclass));
				*index2 = Min(ic->dim1, *index2);
				memcpy(arg0, ic->values, (size_t)*index2 * sizeof(Oid));
			}
			((*oid0) = 0, (*oid1) = 0, (*oid2) = am, (*index0) = ((Form_pg_index)GETSTRUCT(it))->indnkeyatts,
			 (*index1) = ((Form_pg_index)GETSTRUCT(it))->indnatts, (*flag0) = true,
			 (*flag1) = !ne, (*flag2) = !np, (*flag3) = input_b4 && sift_agg_rel_owned(input_w1, false)),
				ReleaseSysCache(it);
		}
	done:
		(void)0;
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ca_attribute(bool *flag0, int32 index0, uint32 oid1, SiftErrBuf *err);
SiftStatus
sift_ca_attribute(bool *flag0, int32 index0, uint32 oid1, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		HeapTuple at = SearchSysCache2(ATTNUM, ObjectIdGetDatum(oid1), Int16GetDatum(index0));
		Form_pg_attribute fa = HeapTupleIsValid(at) ? (Form_pg_attribute)GETSTRUCT(at) : NULL;
		(*flag0) =
			!fa || fa->attisdropped || !OidIsValid(fa->atttypid) || agg_type_user_compared(fa->atttypid),
		fa ? ReleaseSysCache(at) : (void)0;
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ca_column(bool *flag0, bool *flag1, bool *flag2, void **arg0, void **arg1, void **arg2,
								 int32 index0, uint32 *oid0, uint32 *oid1, uint32 *oid2, uint32 *oid3,
								 uint32 *oid4, uint32 input_w2, uint32 input_w3, uint32 input_w4,
								 uint32 input_w5, SiftErrBuf *err);
SiftStatus
sift_ca_column(bool *flag0, bool *flag1, bool *flag2, void **arg0, void **arg1, void **arg2, int32 index0,
			   uint32 *oid0, uint32 *oid1, uint32 *oid2, uint32 *oid3, uint32 *oid4, uint32 input_w2,
			   uint32 input_w3, uint32 input_w4, uint32 input_w5, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		Oid h = (*oid1), opf, opc, lhs, rhs;
		AttrNumber att = (AttrNumber)index0;
		SiftCmpStrategy cmp = 0;
		if ((*oid0) == 0)
		{
			if (!(*flag0))
			{
				Relation ix = index_open(h, AccessShareLock);
				h = ix->rd_index->indrelid, att = ix->rd_index->indkey.values[att - 1],
				index_close(ix, AccessShareLock);
			}
			(*arg0) = att > 0 ? get_attname(h, att, false) : NULL,
			(*arg1) = (*arg0) && (*flag1) ? (void *)quote_identifier((const char *)(*arg0)) : NULL;
		}
		else
			OidIsValid((*oid2)) ? get_ordering_op_properties((*oid2), &opf, &opc, &cmp) : (void)0,
				((*arg0) = OidIsValid(input_w3) ? generate_collation_name(input_w3)
						   : OidIsValid(h)		? get_rel_name(h)
												: NULL,
				 (*arg1) = OidIsValid(input_w4) ? get_func_name(input_w4) : NULL,
				 (*arg2) = OidIsValid(input_w2) ? get_opname(input_w2) : NULL, (*oid0) = 0,
				 (*oid1) = OidIsValid(input_w2) ? get_opcode(input_w2) : InvalidOid,
				 (*oid2) = OidIsValid(input_w4) ? get_func_namespace(input_w4) : InvalidOid, (*oid3) = 0,
				 (*oid4) = OidIsValid(input_w5) ? IndexGetRelation(input_w5, false) : InvalidOid,
				 (*flag0) = OidIsValid(input_w2) && cmp == SIFT_CMP_GT,
				 (*flag1) = OidIsValid(h) && get_op_hash_functions(h, &lhs, &rhs),
				 (*flag2) = OidIsValid(input_w3) && get_collation_isdeterministic(input_w3));
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ca_budgets(bool *flag0, bool *flag1, bool *flag2, bool *flag3, bool *flag4,
								  double *cost0, double *cost1, double *cost2, double *cost3, int32 *index0,
								  int32 *index1, uint64 *value0, uint64 *value1, uint64 *value2,
								  uint64 *value3, uint64 *value4, uint64 *value5);
SiftStatus
sift_ca_budgets(bool *flag0, bool *flag1, bool *flag2, bool *flag3, bool *flag4, double *cost0, double *cost1,
				double *cost2, double *cost3, int32 *index0, int32 *index1, uint64 *value0, uint64 *value1,
				uint64 *value2, uint64 *value3, uint64 *value4, uint64 *value5)
{
	((*value0) = sift_hash_budget(), (*value1) = sift_work_budget(), (*value2) = get_hash_memory_limit(),
	 (*value3) = sift_stat_v[SIFT_STAT_DICT_SHARED_HITS],
	 (*value4) = sift_stat_v[SIFT_STAT_DICT_SHARED_MISSES], (*value5) = (uint64)GetCurrentTimestamp(),
	 (*index0) = work_mem, (*index1) = BLCKSZ, (*cost0) = cpu_operator_cost, (*cost1) = cpu_tuple_cost,
	 (*cost2) = seq_page_cost, (*cost3) = random_page_cost, (*flag0) = sift_enable_agg,
	 (*flag1) = sift_enable_dim_cache, (*flag2) = parallel_leader_participation,
	 (*flag3) = IsParallelWorker(), (*flag4) = sift_agg_defer_route_init);
	return SIFT_STATUS_OK;
}

extern SiftStatus sift_ca_pacer(bool *flag0, bool flag1, int64 *num0, SiftErrBuf *err);
SiftStatus
sift_ca_pacer(bool *flag0, bool flag1, int64 *num0, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		TimestampTz t0 = 0;
		(*flag0) = flag1 ? (sift_pacer_record_foreground(GetCurrentTimestamp() - (TimestampTz)(*num0)), true)
						 : sift_pacer_fg_sample_begin(&t0),
		(*num0) = (int64)t0;
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ca_stats(const int64 *arg0);
SiftStatus
sift_ca_stats(const int64 *arg0)
{
	static const SiftStat ids[13] = {SIFT_STAT_GROUP_SPILLS,	 SIFT_STAT_SCANS,
									 SIFT_STAT_WORKERS,			 SIFT_STAT_UNITS,
									 SIFT_STAT_UNITS_PREAGG,	 SIFT_STAT_UNITS_PRUNED_ZONE,
									 SIFT_STAT_UNITS_PRUNED_SET, SIFT_STAT_UNITS_PRUNED_SEARCH,
									 SIFT_STAT_ROWS_DECODED,	 SIFT_STAT_ROWS_VETTED,
									 SIFT_STAT_ROWS_DIRTY,		 SIFT_STAT_LOOKUP_HITS,
									 SIFT_STAT_LOOKUP_MISSES};
	for (int i = 0; i < 13; i++)
		sift_stat_add(ids[i], ((const int64 *)arg0)[i]);
	return SIFT_STATUS_OK;
}

extern SiftStatus sift_ca_phase(int32 index0, SiftErrBuf *err);
SiftStatus
sift_ca_phase(int32 index0, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		sift_phase_visit(
			index0 == 0	  ? sift_resource_id(agg_parallel_distinct, agg_group_scan_sink_visits, count)
			: index0 == 1 ? sift_resource_id(agg_group_spill_replay, index_page_read_visits, count)
						  : sift_resource_id(agg_group_spill_replay, index_page_write_visits, count));
	}
	SIFT_HOST_CATCH();
	return status;
}
