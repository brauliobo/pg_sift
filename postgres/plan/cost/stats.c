/* check-memory: allow-allocs leaf allocations follow PG planner/query context lifetime */
#include "postgres.h"
#include "access/nbtree.h"
#include "access/parallel.h"
#include "access/relation.h"
#include "access/table.h"
#include "access/tableam.h"
#include "pgstat.h"
#include "catalog/index.h"
#include "catalog/pg_aggregate.h"
#include "catalog/pg_constraint.h"
#include "catalog/pg_inherits.h"
#include "catalog/pg_language_d.h"
#include "catalog/pg_namespace_d.h"
#include "catalog/pg_operator.h"
#include "catalog/pg_proc.h"
#include "catalog/pg_statistic.h"
#include "commands/defrem.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"
#include "optimizer/paths.h"
#include "optimizer/plancat.h"
#include "parser/parse_coerce.h"
#include "parser/parse_func.h"
#include "parser/parse_oper.h"
#include "parser/scansup.h"
#include "rewrite/rewriteHandler.h"
#include "utils/acl.h"
#include "utils/datetime.h"
#include "utils/datum.h"
#include "utils/fmgroids.h"
#include "utils/rangetypes.h"
#include "utils/selfuncs.h"
#include "utils/spccache.h"
#include "utils/syscache.h"
#include "utils/timestamp.h"
#include "agg/ffi.h"
#include "core/runtime.h"
#include "core/cachebudget.h"
#include "core/ffi.h"
#include "postgres/pg_plan.h"
#include "postgres/callbacks/plan.h"
typedef struct ApSubxactCx {
	uint8_t		kind;
	Node	   *n;
	Node	   *out;
	PGFunction	fn;
	Datum		d0;
	Datum		d1;
	Datum		d2;
	Datum		nxt;
	bool		compute_nxt;
} ApSubxactCx;
static AttStatsSlot ap_mcv_slot;
static void ap_subxact_cb(void *arg) {
	ApSubxactCx *c = (ApSubxactCx *) arg;
	if (c->kind == 0)
		c->out = eval_const_expressions(NULL, c->n);
	else if (c->kind == 1)
		c->out = (Node *) evaluate_expr((Expr *) c->n, exprType(c->n), exprTypmod(c->n), exprCollation(c->n));
	else {
		DirectFunctionCall2(c->fn, c->d1, c->d2);
		if (c->compute_nxt)
			c->nxt = DirectFunctionCall2(c->fn, c->d0, c->d2);
	}
}
static bool ap_run_caught(ApSubxactCx *cx) {
	ErrorData  *e;
	if (IsParallelWorker() || !IsTransactionState())
		return false;
	e = sift_run_in_subxact(ap_subxact_cb, cx, NULL, NULL, 0);
	if (e != NULL)
		FreeErrorData(e);
	return e == NULL;
}
static bool ap_con_single(HeapTuple tup, TupleDesc td, AttrNumber col, bool is_oid, uint32 *out) {
	bool		isnull;
	Datum		d = heap_getattr(tup, col, td, &isnull);
	ArrayType  *arr;
	if (isnull)
		return false;
	arr = DatumGetArrayTypeP(d);
	if (ARR_NDIM(arr) != 1 || ARR_HASNULL(arr) || ARR_DIMS(arr)[0] != 1)
		return false;
	*out = is_oid ? ((Oid *) ARR_DATA_PTR(arr))[0] : (uint32) (uint16) ((int16 *) ARR_DATA_PTR(arr))[0];
	return true;
}
static bool ap_scan_constraint(bool is_fk, Oid relid, AttrNumber att, Oid confrel, AttrNumber confatt, Oid eqop, Oid *opf, Oid *coll)
{
	Relation	cr = table_open(ConstraintRelationId, AccessShareLock);
	ScanKeyData ky;
	SysScanDesc sc;
	HeapTuple	tup;
	bool		found = false;
	ScanKeyInit(&ky, Anum_pg_constraint_conrelid, BTEqualStrategyNumber, F_OIDEQ, ObjectIdGetDatum(relid));
	sc = systable_beginscan(cr, ConstraintRelidTypidNameIndexId, true, NULL, 1, &ky);
	while (HeapTupleIsValid(tup = systable_getnext(sc))) {
		Form_pg_constraint con = (Form_pg_constraint) GETSTRUCT(tup);
		uint32		a1, a2, pfeq;
		if (!con->convalidated || con->condeferrable || !ap_con_single(tup, RelationGetDescr(cr), Anum_pg_constraint_conkey, false, &a1) || (int16) a1 != att)
			continue;
		if (!is_fk) {
			HeapTuple	ixt;
			if ((con->contype != CONSTRAINT_PRIMARY && con->contype != CONSTRAINT_UNIQUE) || !OidIsValid(con->conindid))
				continue;
			ixt = SearchSysCache1(INDEXRELID, ObjectIdGetDatum(con->conindid));
			if (!HeapTupleIsValid(ixt))
				continue;
			{
				Form_pg_index ix = (Form_pg_index) GETSTRUCT(ixt);
				if (ix->indisunique && ix->indimmediate && ix->indisvalid && ix->indislive &&
					(!ix->indcheckxmin || TransactionIdPrecedes(HeapTupleHeaderGetXmin(ixt->t_data), TransactionXmin)) &&
					ix->indnkeyatts == 1 && ix->indkey.values[0] == att &&
					heap_attisnull(ixt, Anum_pg_index_indpred, NULL) && heap_attisnull(ixt, Anum_pg_index_indexprs, NULL)) {
					*opf = get_opclass_family(((oidvector *) DatumGetPointer(SysCacheGetAttrNotNull(INDEXRELID, ixt, Anum_pg_index_indclass)))->values[0]);
					*coll = ((oidvector *) DatumGetPointer(SysCacheGetAttrNotNull(INDEXRELID, ixt, Anum_pg_index_indcollation)))->values[0];
					found = OidIsValid(*opf);
				}
			}
			ReleaseSysCache(ixt);
		} else if (con->contype == CONSTRAINT_FOREIGN && con->confrelid == confrel &&
				 ap_con_single(tup, RelationGetDescr(cr), Anum_pg_constraint_confkey, false, &a2) && (int16) a2 == confatt &&
				 ap_con_single(tup, RelationGetDescr(cr), Anum_pg_constraint_conpfeqop, true, &pfeq) &&
				 (eqop == pfeq || equality_ops_are_compatible(eqop, pfeq)))
			found = true;
		if (found)
			break;
	}
	systable_endscan(sc);
	table_close(cr, AccessShareLock);
	return found;
}
static bool ap_stat_nan(HeapTuple tp, int kind, Oid ty)
{
	AttStatsSlot sl;
	bool		hit = false;
	if (!get_attstatsslot(&sl, tp, kind, InvalidOid, ATTSTATSSLOT_VALUES))
		return false;
	for (int i = 0; i < sl.nvalues && !hit; i++)
		hit = isnan(ty == FLOAT4OID ? sift_f4_datum_wide(sl.values[i]) : DatumGetFloat8(sl.values[i]));
	free_attstatsslot(&sl);
	return hit;
}
static int64 ap_datum_i64(Oid rty, Datum v) { return rty == INT4RANGEOID || rty == DATERANGEOID ? (int64) DatumGetInt32(v) : DatumGetInt64(v); }
static int32 ap_jpi_code(JsonPathItemType jt) {
	return jt == jpiRoot	   ? 1
		   : jt == jpiKey	   ? 2
		   : jt == jpiAnyArray ? 3
		   : jt == jpiFilter   ? 4
		   : jt == jpiNot	   ? 5
		   : jt == jpiAnd	   ? 6
		   : jt == jpiOr	   ? 7
		   : jt == jpiCurrent  ? 8
		   : jt == jpiEqual	   ? 9
		   : jt == jpiNotEqual ? 10
							   : 0;
}

/* `sift_ap_expression_info` and `sift_ap_lookup_procedure` live in `agg_plan_pg_ast/fast.c`. */

typedef struct ApTypeLayoutCache {
	Oid				oid;
	ApTypeLayout	val;
} ApTypeLayoutCache;
static ApTypeLayoutCache ap_type_layout_cache[256];

typedef struct ApEqImgCache {
	Oid		oid;
	uint8	val; /* 0 = unset, 1 = false, 2 = true */
} ApEqImgCache;
static ApEqImgCache ap_eq_img_cache[256];

SiftStatus sift_ap_type_layout(Oid oid, ApTypeLayout *out, SiftErrBuf *err) {
	SiftStatus st;
	if (oid != InvalidOid && oid < FirstNormalObjectId) {
		ApTypeLayoutCache *c = &ap_type_layout_cache[oid & 255];
		if (c->oid == oid) {
			*out = c->val;
			return SIFT_STATUS_OK;
		}
		SIFT_HOST_TRY(err, st) {
			int16 len;
			bool byval;
			char align;
			get_typlenbyvalalign(oid, &len, &byval, &align);
			c->val = (ApTypeLayout){byval, (uint8) align, get_typcollation(oid), len, get_typavgwidth(oid, -1)};
			c->oid = oid;
			*out = c->val;
		}
		SIFT_HOST_CATCH();
		return st;
	}
	SIFT_HOST_TRY(err, st) {
		int16 len;
		bool byval;
		char align;
		get_typlenbyvalalign(oid, &len, &byval, &align);
		*out = (ApTypeLayout){byval, (uint8) align, get_typcollation(oid), len, get_typavgwidth(oid, -1)};
	}
	SIFT_HOST_CATCH();
	return st;
}
AP_PG_CALL(sift_ap_type_base, (Oid oid, uint64 *out, SiftErrBuf *err), *out = getBaseType(oid))
AP_PG_CALL(sift_ap_type_element, (Oid oid, uint64 *out, SiftErrBuf *err), *out = get_element_type(oid))
AP_PG_CALL(sift_ap_type_array, (Oid oid, uint64 *out, SiftErrBuf *err), *out = get_array_type(oid))
AP_PG_CALL(sift_ap_type_row, (Oid oid, uint64 *out, SiftErrBuf *err), *out = type_is_rowtype(oid))
AP_PG_CALL(sift_ap_type_is_array, (Oid oid, uint64 *out, SiftErrBuf *err), *out = type_is_array(oid))
AP_PG_CALL(sift_ap_type_collatable, (Oid oid, uint64 *out, SiftErrBuf *err), *out = type_is_collatable(oid))
SiftStatus sift_ap_type_byval(Oid oid, uint64 *out, SiftErrBuf *err) {
	if (oid != InvalidOid && oid < FirstNormalObjectId) {
		ApTypeLayoutCache *c = &ap_type_layout_cache[oid & 255];
		if (c->oid == oid) {
			*out = c->val.byval;
			return SIFT_STATUS_OK;
		}
	}
	SiftStatus st;
	SIFT_HOST_TRY(err, st) { *out = get_typbyval(oid); }
	SIFT_HOST_CATCH();
	return st;
}
SiftStatus sift_ap_type_len(Oid oid, int64 *out, SiftErrBuf *err) {
	if (oid != InvalidOid && oid < FirstNormalObjectId) {
		ApTypeLayoutCache *c = &ap_type_layout_cache[oid & 255];
		if (c->oid == oid) {
			*out = c->val.len;
			return SIFT_STATUS_OK;
		}
	}
	SiftStatus st;
	SIFT_HOST_TRY(err, st) { *out = get_typlen(oid); }
	SIFT_HOST_CATCH();
	return st;
}
SiftStatus sift_ap_equal_image(Oid oid, uint64 *out, SiftErrBuf *err) {
	SiftStatus st;
	if (oid != InvalidOid && oid < FirstNormalObjectId) {
		ApEqImgCache *c = &ap_eq_img_cache[oid & 255];
		if (c->oid == oid && c->val != 0) {
			*out = (uint64) (c->val - 1);
			return SIFT_STATUS_OK;
		}
		SIFT_HOST_TRY(err, st) {
			Oid opc = GetDefaultOpClass(oid, BTREE_AM_OID);
			Oid proc = OidIsValid(opc) ? get_opfamily_proc(get_opclass_family(opc), oid, oid, BTEQUALIMAGE_PROC) : InvalidOid;
			bool ok = OidIsValid(proc) && DatumGetBool(OidFunctionCall1(proc, ObjectIdGetDatum(get_opclass_input_type(opc))));
			c->oid = oid;
			c->val = ok ? 2 : 1;
			*out = (uint64) ok;
		}
		SIFT_HOST_CATCH();
		return st;
	}
	SIFT_HOST_TRY(err, st) {
		Oid opc = GetDefaultOpClass(oid, BTREE_AM_OID);
		Oid proc = OidIsValid(opc) ? get_opfamily_proc(get_opclass_family(opc), oid, oid, BTEQUALIMAGE_PROC) : InvalidOid;
		*out = OidIsValid(proc) && DatumGetBool(OidFunctionCall1(proc, ObjectIdGetDatum(get_opclass_input_type(opc))));
	}
	SIFT_HOST_CATCH();
	return st;
}
AP_PG_CALL(sift_ap_binary_coercible, (Oid source, Oid target, uint64 *out, SiftErrBuf *err), *out = IsBinaryCoercible(source, target))
AP_PG_CALL(sift_ap_deterministic, (Oid oid, uint64 *out, SiftErrBuf *err), *out = get_collation_isdeterministic(oid))
AP_PG_CALL(sift_ap_btree_class, (Oid oid, uint64 *out, SiftErrBuf *err), *out = sift_default_btree_opclass(oid))
AP_PG_CALL(sift_ap_btree_family, (Oid oid, uint64 *out, SiftErrBuf *err), *out = sift_default_btree_opfamily(oid))
AP_PG_CALL(sift_ap_opclass_family, (Oid oid, uint64 *out, SiftErrBuf *err), *out = get_opclass_family(oid))
AP_PG_CALL(sift_ap_sort_operators,
		   (uint64 ty, uint64 ordering, uint64 equality, ApSortOperators *out, SiftErrBuf *err),
		   Oid sort = InvalidOid, eq = InvalidOid;
		   bool hashable;
		   get_sort_group_operators(ty, ordering != 0, equality != 0, false, &sort, &eq, NULL, &hashable);
		   *out = (ApSortOperators){sort, eq, hashable})
AP_PG_CALL(sift_ap_equality_operator, (uint64 ordering, ApEqualityOperator *out, SiftErrBuf *err), bool reverse;
		   Oid eq = get_equality_op_for_ordering_op(ordering, &reverse); *out = (ApEqualityOperator){eq, reverse})
AP_PG_CALL(sift_ap_join_support, (uint64 op, uint64 ty, ApJoinSupport *out, SiftErrBuf *err), Oid lhs = InvalidOid,
		   rhs = InvalidOid;
		   bool ok = get_op_hash_functions(op, &lhs, &rhs);
		   *out = (ApJoinSupport){(uint64) op_hashjoinable(op, ty) | ((uint64) op_mergejoinable(op, ty) << 1) |
									  ((uint64) ok << 2),
								  lhs, rhs})
AP_PG_CALL(sift_ap_hash_operators, (uint64 op, ApHashOperators *out, SiftErrBuf *err), Oid lhs = InvalidOid,
		   rhs = InvalidOid;
bool ok = get_compatible_hash_operators(op, &lhs, &rhs); *out = (ApHashOperators){ok, lhs, rhs}) static HeapTuple ap_proc_tuple(Oid oid) {
	HeapTuple	t = SearchSysCache1(PROCOID, ObjectIdGetDatum(oid));
	if (!HeapTupleIsValid(t))
		ereport(ERROR, (errcode(ERRCODE_UNDEFINED_FUNCTION), errmsg("cache lookup failed for function %u", oid)));
	return t;
}

typedef struct ApOpCache
{
	Oid			oid;
	char		name[NAMEDATALEN];
	uint64		function;
	uint64		strict;
	uint64		comm;
	uint64		neg;
	uint64		rest;
	uint64		vol;
} ApOpCache;
static ApOpCache ap_op_cache[256];

SiftStatus
sift_ap_operator_info(uint64 oid, ApOperatorInfo *out, SiftErrBuf *err)
{
	SiftStatus	st;
	Oid			op = (Oid) oid;

	if (op == InvalidOid)
	{
		*out = (ApOperatorInfo) {0};
		return SIFT_STATUS_OK;
	}
	if (op < FirstNormalObjectId)
	{
		ApOpCache  *c = &ap_op_cache[op & 255];

		if (c->oid == op)
		{
			size_t		len = strlen(c->name) + 1;
			char	   *nm = (char *) sift_host_alloc((HostMemCtx *) CurrentMemoryContext, NULL, len, 0, false, err);

			if (likely(nm != NULL))
			{
				memcpy(nm, c->name, len);
				*out = (ApOperatorInfo) {nm, c->function, c->strict, c->comm, c->neg, c->rest, c->vol};
				return SIFT_STATUS_OK;
			}
		}
	}
	SIFT_HOST_TRY(err, st)
	{
		HeapTuple	t = SearchSysCache1(OPEROID, ObjectIdGetDatum(oid));
		Form_pg_operator o;
		HeapTuple	proc;
		Form_pg_proc fn;

		*out = (ApOperatorInfo) {0};
		if (!HeapTupleIsValid(t))
			ereport(ERROR, (errcode(ERRCODE_UNDEFINED_FUNCTION), errmsg("cache lookup failed for operator %u", op)));
		o = (Form_pg_operator) GETSTRUCT(t);
		proc = ap_proc_tuple(o->oprcode);
		fn = (Form_pg_proc) GETSTRUCT(proc);
		*out = (ApOperatorInfo) {pstrdup(NameStr(o->oprname)), o->oprcode, fn->proisstrict, o->oprcom, o->oprnegate, o->oprrest, (uint8) fn->provolatile};
		if (op < FirstNormalObjectId)
		{
			ApOpCache  *c = &ap_op_cache[op & 255];

			strlcpy(c->name, NameStr(o->oprname), sizeof(c->name));
			c->function = o->oprcode;
			c->strict = fn->proisstrict;
			c->comm = o->oprcom;
			c->neg = o->oprnegate;
			c->rest = o->oprrest;
			c->vol = (uint8) fn->provolatile;
			c->oid = op;
		}
		ReleaseSysCache(proc);
		ReleaseSysCache(t);
	}
	SIFT_HOST_CATCH();
	return st;
}
AP_PG_CALL(sift_ap_function_info, (uint64 oid, ApFunctionInfo *out, SiftErrBuf *err),
	*out = (ApFunctionInfo) {0};
	if (oid) {
		HeapTuple proc = ap_proc_tuple(oid);
		Form_pg_proc fn = (Form_pg_proc) GETSTRUCT(proc);
		*out = (ApFunctionInfo) {pstrdup(NameStr(fn->proname)), fn->pronamespace, fn->prorettype,
			fn->proisstrict, (uint8) fn->provolatile, (uint8) fn->proparallel};
		ReleaseSysCache(proc);
	})
AP_PG_CALL(sift_ap_lookup_function, (uint64 ty, char *name, uint64 *out, SiftErrBuf *err),
	Oid t = ty; *out = LookupFuncName(list_make2(makeString("pg_catalog"), makeString(name)), 1, &t, false))
AP_PG_CALL(sift_ap_lookup_operator, (uint64 lhs, uint64 rhs, uint64 catalog, char *name, uint64 *out, SiftErrBuf *err),
	*out = OpernameGetOprid(catalog ? list_make2(makeString("pg_catalog"), makeString(name)) : list_make1(makeString(name)), lhs, rhs))
AP_PG_CALL(sift_ap_operator_strategy, (uint64 left, uint64 right, uint64 *out, SiftErrBuf *err), *out = (int64) get_op_opfamily_strategy(left, right))
AP_PG_CALL(sift_ap_in_family, (uint64 left, uint64 right, uint64 *out, SiftErrBuf *err), *out = op_in_opfamily(left, right))
AP_PG_CALL(sift_ap_compatible_equality, (uint64 left, uint64 right, uint64 *out, SiftErrBuf *err), *out = equality_ops_are_compatible(left, right))
AP_PG_CALL(sift_ap_family_member, (uint64 family, uint64 lhs, uint64 rhs, int64 number, uint64 *out, SiftErrBuf *err), *out = get_opfamily_member(family, lhs, rhs, (int16) number))
AP_PG_CALL(sift_ap_family_proc, (uint64 family, uint64 lhs, uint64 rhs, int64 number, uint64 *out, SiftErrBuf *err), *out = get_opfamily_proc(family, lhs, rhs, (int16) number))
AP_PG_CALL(sift_ap_attribute_layout, (uint64 oid, int64 attno, ApAttrType *out, SiftErrBuf *err), Oid type, coll;
		   int32 mod;
		   get_atttypetypmodcoll(oid, attno, &type, &mod, &coll);
		   *out = (ApAttrType){type, coll, mod})
AP_PG_CALL(sift_ap_type_cache, (uint64 oid, int64 flags, ApTypeCache *out, SiftErrBuf *err),
	TypeCacheEntry *tc = lookup_type_cache(oid, flags);
	*out = (ApTypeCache) {tc, tc->rngelemtype, tc->eq_opr, tc->lt_opr, tc->gt_opr, tc->btree_opf, tc->hash_proc, tc->rng_collation, tc->rngelemtype ? tc->rngelemtype->type_id : InvalidOid, tc->btree_opintype})
AP_PG_CALL(sift_ap_constraint_info,
		   (int64 foreign_key, uint64 oid, int64 attno, uint64 ref_oid, int64 ref_attno, uint64 op, uint64 family, uint64 collation, ApConstraint *out, SiftErrBuf *err),
		   Oid opf = family, coll = collation;
		   bool ok = ap_scan_constraint(foreign_key, oid, attno, ref_oid, ref_attno, op, &opf, &coll);
		   *out = (ApConstraint){ok, opf, coll})
AP_PG_CALL(sift_ap_attribute_statistics, (void *entry, void *data, int64 attno, SiftErrBuf *err),
	const RangeTblEntry *rte = (const RangeTblEntry *) entry;
		VariableStatData *vd = (VariableStatData *) data;
		vd->statsTuple = SearchSysCache3(STATRELATTINH, ObjectIdGetDatum(rte->relid), Int16GetDatum((AttrNumber) attno), BoolGetDatum(rte->inh));
		vd->freefunc = HeapTupleIsValid(vd->statsTuple) ? ReleaseSysCache : NULL;
		vd->acl_ok = HeapTupleIsValid(vd->statsTuple) && rte->securityQuals == NIL &&
			(pg_class_aclcheck(rte->relid, GetUserId(), ACL_SELECT) == ACLCHECK_OK ||
			 pg_attribute_aclcheck(rte->relid, (AttrNumber) attno, GetUserId(), ACL_SELECT) == ACLCHECK_OK))
AP_PG_CALL(sift_ap_attribute_type, (uint64 oid, int64 attno, uint64 *out, SiftErrBuf *err), *out=get_atttype(oid,attno))
AP_PG_CALL(sift_ap_relation_kind, (uint64 oid, uint64 *out, SiftErrBuf *err), *out=(uint8)get_rel_relkind(oid))
AP_PG_CALL(sift_ap_relation_am, (uint64 oid, uint64 *out, SiftErrBuf *err), *out=get_rel_relam(oid))
AP_PG_CALL(sift_ap_has_subclass, (uint64 oid, uint64 *out, SiftErrBuf *err), *out=has_subclass(oid))
AP_PG_CALL(sift_ap_index_relation, (uint64 oid, uint64 missing_ok, uint64 *out, SiftErrBuf *err), *out=IndexGetRelation(oid,missing_ok))
AP_PG_CALL(sift_ap_table_close, (void *rel, int64 lock, SiftErrBuf *err), table_close(rel,lock))
AP_PG_CALL(sift_ap_table_open, (uint64 oid, int64 lock, void **out, SiftErrBuf *err), *out=table_open(oid,lock))
AP_PG_CALL(sift_ap_relation_close, (void *rel, int64 lock, SiftErrBuf *err), relation_close(rel,lock))
AP_PG_CALL(sift_ap_relation_open, (uint64 oid, int64 lock, uint64 optional, void **out, SiftErrBuf *err),
	*out=optional ? try_relation_open(oid,lock) : relation_open(oid,lock))
AP_PG_CALL(sift_ap_index_close, (void *rel, int64 lock, SiftErrBuf *err),
	index_close(rel,lock))
AP_PG_CALL(sift_ap_index_open, (uint64 oid, int64 lock, void **out, SiftErrBuf *err),
	*out=index_open(oid,lock))
AP_PG_CALL(sift_ap_attribute_name, (uint64 oid, int64 attno, uint64 missing_ok, void **out, SiftErrBuf *err),
	*out=get_attname(oid,attno,missing_ok))
AP_PG_CALL(sift_ap_relation_name, (uint64 oid, void **out, SiftErrBuf *err),
	*out=get_rel_name(oid))
AP_PG_CALL(sift_ap_inheritors, (uint64 oid, int64 lock, void **out, SiftErrBuf *err),
	*out=find_all_inheritors(oid,lock,NULL))
AP_PG_CALL(sift_ap_relation_indexes, (void *rel, void **out, SiftErrBuf *err),
	*out=RelationGetIndexList(rel))
AP_PG_CALL(sift_ap_index_predicate, (void *rel, void **out, SiftErrBuf *err),
	*out=RelationGetIndexPredicate(rel))
AP_PG_CALL(sift_ap_column_default, (void *rel, int64 attno, void **out, SiftErrBuf *err),
	*out=expression_planner((Expr *)build_column_default(rel,attno)))
AP_PG_CALL(sift_ap_attribute_number, (uint64 oid, void *name, uint64 *out, SiftErrBuf *err),
	*out=(int64)get_attnum(oid,name))

AP_PG_CALL(sift_ap_lookup_aggregate, (uint64 oid, void *root, ApAggregate *out, SiftErrBuf *err),
	HeapTuple tp = SearchSysCache1(AGGFNOID, ObjectIdGetDatum(oid));
	if (HeapTupleIsValid(tp)) {
		Form_pg_aggregate ag = (Form_pg_aggregate) GETSTRUCT(tp);
		QualCost	qc = {0, 0};
		if (root != NULL)
			add_function_cost((PlannerInfo *) root, ag->aggtransfn, NULL, &qc);
		*out = (ApAggregate){1, ag->aggtranstype, ag->aggtranstype == INTERNALOID && ag->aggtransspace <= 0, qc.per_tuple};
	} else
		*out = (ApAggregate){0};
	if (HeapTupleIsValid(tp)) ReleaseSysCache(tp))
AP_PG_CALL(sift_ap_lookup_class, (uint64 oid, ApClass *out, SiftErrBuf *err),
		   HeapTuple tp = SearchSysCache1(RELOID, ObjectIdGetDatum(oid));
		   *out = HeapTupleIsValid(tp) ? (ApClass){1, ((Form_pg_class) GETSTRUCT(tp))->relam,
												   ((Form_pg_class) GETSTRUCT(tp))->reltablespace,
												   (double) ((Form_pg_class) GETSTRUCT(tp))->relpages,
												   (double) ((Form_pg_class) GETSTRUCT(tp))->reltuples}
									   : (ApClass){0};
		   if (HeapTupleIsValid(tp)) ReleaseSysCache(tp))
AP_PG_CALL(sift_ap_lookup_index, (uint64 oid, int64 att, ApIndex *out, SiftErrBuf *err),
	HeapTuple tp = SearchSysCache1(INDEXRELID, ObjectIdGetDatum(oid));
	if (HeapTupleIsValid(tp)) {
		Form_pg_index ix = (Form_pg_index) GETSTRUCT(tp);
		*out = (ApIndex){1,
						 (ix->indisunique ? 1ULL : 0ULL) | (ix->indimmediate ? 2ULL : 0ULL) |
							 (ix->indisvalid ? 4ULL : 0ULL) | (ix->indislive ? 8ULL : 0ULL) |
							 (heap_attisnull(tp, Anum_pg_index_indpred, NULL) ? 16ULL : 0ULL) |
							 (heap_attisnull(tp, Anum_pg_index_indexprs, NULL) ? 32ULL : 0ULL),
						 ix->indrelid,
						 ix->indnkeyatts,
						 ix->indnatts,
						 ix->indnatts > 0 ? ix->indkey.values[0] : 0,
						 (att >= 1 && att <= ix->indnatts) ? ix->indkey.values[att - 1] : 0};
	} else
		*out = (ApIndex){0};
	if (HeapTupleIsValid(tp)) ReleaseSysCache(tp))
AP_PG_CALL(sift_ap_lookup_not_null, (uint64 oid, int64 att, uint64 *out, SiftErrBuf *err),
	HeapTuple tp = SearchSysCache2(ATTNUM, ObjectIdGetDatum(oid), Int16GetDatum(att));
	*out = HeapTupleIsValid(tp) && ((Form_pg_attribute) GETSTRUCT(tp))->attnotnull && sift_att_notnull_validated(oid, (AttrNumber) att);
	if (HeapTupleIsValid(tp)) ReleaseSysCache(tp))
AP_PG_CALL(sift_ap_lookup_column_stats, (uint64 oid, int64 att, uint64 ty, ApColumnStats *out, SiftErrBuf *err),
		   HeapTuple tp = SearchSysCache3(STATRELATTINH, ObjectIdGetDatum(oid), Int16GetDatum(att),
										  BoolGetDatum(false));
		   *out = HeapTupleIsValid(tp)
					  ? (ApColumnStats){1,
										ty != 0 ? (ap_stat_nan(tp, STATISTIC_KIND_MCV, (Oid) ty) ||
												   ap_stat_nan(tp, STATISTIC_KIND_HISTOGRAM, (Oid) ty))
												: 0,
										(double) ((Form_pg_statistic) GETSTRUCT(tp))->stadistinct,
										(double) ((Form_pg_statistic) GETSTRUCT(tp))->stawidth}
					  : (ApColumnStats){0};
		   if (HeapTupleIsValid(tp)) ReleaseSysCache(tp))
AP_PG_CALL(sift_ap_index_am, (void *name, uint64 len, uint64 *out, SiftErrBuf *err), *out=get_index_am_oid(pnstrdup(name,len), true))
AP_PG_CALL(sift_ap_qualified_name, (uint64 oid, void **out, SiftErrBuf *err), *out=quote_qualified_identifier(get_namespace_name(get_rel_namespace(oid)),get_rel_name(oid)))
AP_PG_CALL(sift_ap_literal, (void *value, uint64 len, void **out, SiftErrBuf *err), *out=quote_literal_cstr(pnstrdup(value,len)))
AP_PG_CALL(sift_ap_namespace, (void *name, uint64 *out, SiftErrBuf *err), *out=get_namespace_oid(name,true))
AP_PG_CALL(sift_ap_average_width, (uint64 oid, uint64 att, int64 *out, SiftErrBuf *err), *out=get_attavgwidth(oid,att))
AP_PG_CALL(sift_ap_clauselist_selectivity, (void *root, void *clauses, int64 rel, int64 join_type, void *join_info, double *out, SiftErrBuf *err), *out=clauselist_selectivity(root,clauses,rel,join_type,join_info))
AP_PG_CALL(sift_ap_clause_selectivity, (void *root, void *clauses, int64 rel, int64 join_type, void *join_info, double *out, SiftErrBuf *err), *out=clause_selectivity(root,clauses,rel,join_type,join_info))
AP_PG_CALL(sift_ap_clamp_rows, (double rows, double *out, SiftErrBuf *err), *out=clamp_row_est(rows))
AP_PG_CALL(sift_ap_estimate_groups, (void *root, void *expressions, double rows, double *out, SiftErrBuf *err), *out=estimate_num_groups(root,expressions,rows,NULL,NULL))
AP_PG_CALL(sift_ap_qual_cost, (void *qual, void *root, int64 is_list, ApQualCost *out, SiftErrBuf *err),
		   QualCost qc = {0, 0};
		   if (is_list)
			cost_qual_eval(&qc, qual, root);
			else
			cost_qual_eval_node(&qc, qual, root);
		   *out = (ApQualCost){qc.startup, qc.per_tuple})
AP_PG_CALL(sift_ap_page_costs, (uint64 oid, ApPageCosts *out, SiftErrBuf *err), get_tablespace_page_costs(oid,&out->random,&out->sequential))
AP_PG_CALL(sift_ap_free_stats_slot, (void *slot, SiftErrBuf *err), if (slot) free_attstatsslot((AttStatsSlot *)slot))
AP_PG_CALL(sift_ap_variable_stats, (void *root, void *node, int64 kind, double initial, ApVariableStats *out, SiftErrBuf *err),
	*out=(ApVariableStats){.value=initial};
	VariableStatData vd;
	AttStatsSlot sl;
	bool		isdef = true;
	double		nd;
	examine_variable((PlannerInfo *) root, (Node *) node, 0, &vd);
	nd = get_variable_numdistinct(&vd, &isdef);
	if (kind == 1 && HeapTupleIsValid(vd.statsTuple) && get_attstatsslot(&sl, vd.statsTuple, STATISTIC_KIND_DECHIST, InvalidOid, ATTSTATSSLOT_NUMBERS)) {
		out->value = sl.nnumbers > 0 ? sl.numbers[sl.nnumbers - 1] : initial;
		free_attstatsslot(&sl);
	} else if (kind == 2 && HeapTupleIsValid(vd.statsTuple) && get_attstatsslot(&sl, vd.statsTuple, STATISTIC_KIND_CORRELATION, InvalidOid, ATTSTATSSLOT_NUMBERS)) {
		out->value = sl.nnumbers > 0 ? fabs(sl.numbers[0]) : 0.0;
		free_attstatsslot(&sl);
	} else if (kind == 3 && HeapTupleIsValid(vd.statsTuple)) {
		bool		got = get_attstatsslot(&ap_mcv_slot, vd.statsTuple, STATISTIC_KIND_MCV, InvalidOid, ATTSTATSSLOT_NUMBERS);
		out->numbers = got ? ap_mcv_slot.numbers : NULL;
		out->slot = got ? &ap_mcv_slot : NULL;
		out->count = got ? ap_mcv_slot.nnumbers : 0;
		out->value = ((Form_pg_statistic) GETSTRUCT(vd.statsTuple))->stanullfrac;
	}
	out->found = HeapTupleIsValid(vd.statsTuple);
	out->default_estimate = isdef;
	out->unique = vd.isunique;
	out->distinct_count = nd;
	ReleaseVariableStats(vd))
AP_PG_CALL(sift_ap_restriction_stats, (void *root, void *node, int64 rel, ApRestrictionStats *out, SiftErrBuf *err),
	VariableStatData vd;
	Node	   *ot = NULL;
	bool		ol = false;
	bool		got = get_restriction_variable((PlannerInfo *) root, (List *) node, (int) rel, &vd, &ot, &ol);
	out->found = got;
	out->has_stats = got && HeapTupleIsValid(vd.statsTuple);
	if (got)
		ReleaseVariableStats(vd))
AP_PG_CALL(sift_ap_mcv_hit, (void *root, void *node, int64 rel, uint64 *out, SiftErrBuf *err),
	const OpExpr *oe = (const OpExpr *) node;
	VariableStatData vd;
	Node	   *ot = NULL;
	bool		ol = false, hit = false;
	AttStatsSlot sl;
	if (get_restriction_variable((PlannerInfo *) root, oe->args, (int) rel, &vd, &ot, &ol) &&
		HeapTupleIsValid(vd.statsTuple) && IsA(ot, Const) && !((Const *) ot)->constisnull &&
		get_attstatsslot(&sl, vd.statsTuple, STATISTIC_KIND_MCV, InvalidOid, ATTSTATSSLOT_VALUES)) {
		FmgrInfo	fi;
		fmgr_info(get_opcode(oe->opno), &fi);
		for (int i = 0; i < sl.nvalues && !hit; i++)
			hit = DatumGetBool(FunctionCall2Coll(&fi, oe->inputcollid, ol ? sl.values[i] : ((Const *) ot)->constvalue, ol ? ((Const *) ot)->constvalue : sl.values[i]));
		free_attstatsslot(&sl);
	}
	ReleaseVariableStats(vd);
	*out = hit)
AP_PG_CALL(sift_ap_variable_range, (void *root, void *node, uint64 unique_only, ApVariableRange *out, SiftErrBuf *err),
	const Var  *v = (const Var *) node;
	VariableStatData vd;
	bool		isdef = true;
	int64		lo = PG_INT64_MAX, hi = PG_INT64_MIN;
	int			ks[2] = {STATISTIC_KIND_MCV, STATISTIC_KIND_HISTOGRAM};
	examine_variable((PlannerInfo *) root, (Node *) v, 0, &vd);
	double		nd = get_variable_numdistinct(&vd, &isdef);
	for (int k = 0; HeapTupleIsValid(vd.statsTuple) && (!unique_only || (vd.rel != NULL && (vd.isunique || (nd >= vd.rel->tuples && !isdef)))) && k < 2; k++) {
		AttStatsSlot sl;
		if (!get_attstatsslot(&sl, vd.statsTuple, ks[k], InvalidOid, ATTSTATSSLOT_VALUES))
			continue;
		for (int i = 0; i < sl.nvalues; i++) {
			int64		x = v->vartype == INT2OID ? DatumGetInt16(sl.values[i]) : (v->vartype == INT4OID || v->vartype == DATEOID) ? DatumGetInt32(sl.values[i]) : DatumGetInt64(sl.values[i]);
			lo = Min(lo, x);
			hi = Max(hi, x);
		}
		free_attstatsslot(&sl);
	}
	ReleaseVariableStats(vd);
	*out=(ApVariableRange){lo<=hi,isdef,lo,hi,nd})
AP_PG_CALL(sift_ap_constant_value, (void *node, int64 mode, ApConstant *out, SiftErrBuf *err),
	*out=(ApConstant){0}; do {
	const Const *c = (const Const *) node;
	if (c == NULL || !IsA(c, Const))
		break;
	out->is_null = c->constisnull;
	out->ty = c->consttype;
	if (c->constisnull)
		break;
	if (c->consttype == INT4OID || c->consttype == INT8OID || c->consttype == BOOLOID)
		out->value = c->consttype == INT4OID ? (uint64) (int64) DatumGetInt32(c->constvalue) : c->consttype == INT8OID ? (uint64) DatumGetInt64(c->constvalue) : DatumGetBool(c->constvalue);
	else if (c->consttype == DATEOID) {
		out->value = (uint64) (int64) DatumGetDateADT(c->constvalue);
		out->finite = !DATE_NOT_FINITE(DatumGetDateADT(c->constvalue));
	} else if (c->consttype == TIMESTAMPOID || c->consttype == TIMESTAMPTZOID) {
		out->value = (uint64) DatumGetTimestamp(c->constvalue);
		out->finite = !TIMESTAMP_NOT_FINITE((Timestamp) out->value);
		out->date_or_sign = out->finite ? (uint64) (int64) DatumGetDateADT(DirectFunctionCall1(timestamp_date, c->constvalue)) : 0;
	} else if (c->consttype == INTERVALOID) {
		const Interval *iv = DatumGetIntervalP(c->constvalue);
		Interval	z = {0};
		out->finite = !INTERVAL_NOT_FINITE(iv);
		out->date_or_sign = out->finite ? (uint64) (int64) DatumGetInt32(DirectFunctionCall2(interval_cmp, c->constvalue, IntervalPGetDatum(&z))) : 0;
		out->months_days = ((uint64) (uint32) iv->month << 32) | (uint32) iv->day;
		out->time = (uint64) iv->time;
	} else if (c->consttype == NUMERICOID)
		out->finite = !(numeric_is_nan(DatumGetNumeric(c->constvalue)) || numeric_is_inf(DatumGetNumeric(c->constvalue)));
	else if (c->consttype == TEXTOID && mode == 1)
		out->value = (uint64) (uintptr_t) TextDatumGetCString(c->constvalue);
	else if (mode == 2) {
		out->value = get_base_element_type(c->consttype);
		if (OidIsValid((Oid) out->value))
			out->finite = ArrayGetNItems(ARR_NDIM(DatumGetArrayTypeP(c->constvalue)), ARR_DIMS(DatumGetArrayTypeP(c->constvalue))) > 0;
	}
	} while (0))
AP_PG_CALL(sift_ap_copy_datum, (uint64 value, int64 byval, int64 len, uint64 *out, SiftErrBuf *err), *out = (uint64) datumCopy((Datum) value, byval != 0, (int) len))
AP_PG_CALL(sift_ap_datum_equal, (uint64 lhs, uint64 rhs, int64 byval, int64 len, uint64 *out, SiftErrBuf *err), *out = datumIsEqual((Datum) lhs, (Datum) rhs, byval != 0, (int) len))
AP_PG_CALL(sift_ap_image_hash, (uint64 value, int64 byval, int64 len, uint64 *out, SiftErrBuf *err), *out = datum_image_hash((Datum) value, byval != 0, (int) len))
AP_PG_CALL(sift_ap_image_equal, (uint64 lhs, uint64 rhs, int64 byval, int64 len, uint64 *out, SiftErrBuf *err), *out = datum_image_eq((Datum) lhs, (Datum) rhs, byval != 0, (int) len))
AP_PG_CALL(sift_ap_datum_hash, (uint64 value, int64 byval, int64 len, uint64 *out, SiftErrBuf *err),
	Datum		d = (Datum) value;
	int16		tl = (int16) len;
	if (byval != 0)
		*out = hash_bytes((const unsigned char *) &d, sizeof(Datum));
	else if (tl == -1) {
		struct varlena *v = PG_DETOAST_DATUM_PACKED(d);
		*out = hash_bytes((const unsigned char *) VARDATA_ANY(v), VARSIZE_ANY_EXHDR(v));
		if ((Pointer) v != DatumGetPointer(d))
			pfree(v);
	} else
		*out = tl == -2 ? hash_bytes((const unsigned char *) DatumGetCString(d), strlen(DatumGetCString(d))) : hash_bytes((const unsigned char *) DatumGetPointer(d), tl))
AP_PG_CALL(sift_ap_packed_bytes, (uint64 value, ApPacked *out, SiftErrBuf *err),
	struct varlena *t = pg_detoast_datum_packed((struct varlena *) DatumGetPointer((Datum) value));
	out->data = VARDATA_ANY(t);
	out->packed = t;
	out->len = (uint64) VARSIZE_ANY_EXHDR(t))
AP_PG_CALL(sift_ap_bytea_const, (uint64 len, void *data, void **out, SiftErrBuf *err),
	bytea	   *b = palloc(VARHDRSZ + (Size) len);
	SET_VARSIZE(b, VARHDRSZ + (Size) len);
	if (len > 0)
		memcpy(VARDATA(b), data, (Size) len);
	*out = makeConst(BYTEAOID, -1, InvalidOid, -1, PointerGetDatum(b), false, false))
AP_PG_CALL(sift_ap_copy_interval, (uint64 value, void *dest, SiftErrBuf *err), memcpy(dest, DatumGetIntervalP((Datum) value), sizeof(Interval)))
AP_PG_CALL(sift_ap_widen, (uint64 value, double *out, SiftErrBuf *err), *out = sift_f4_datum_wide((Datum) value))
AP_PG_CALL(sift_ap_text_datum, (void *value, uint64 *out, SiftErrBuf *err), *out = (uint64) CStringGetTextDatum((const char *) value))
AP_PG_CALL(sift_ap_text_cstring, (uint64 value, void **out, SiftErrBuf *err), *out = TextDatumGetCString((Datum) value))
AP_PG_CALL(sift_ap_text_with_len, (void *value, int64 len, void **out, SiftErrBuf *err), *out = cstring_to_text_with_len((const char *) value, (int) len))
AP_PG_CALL(sift_ap_call_unary, (uint64 fn_oid, uint64 coll, uint64 value, uint64 *out, SiftErrBuf *err), *out = (uint64) OidFunctionCall1Coll((Oid) fn_oid, (Oid) coll, (Datum) value))
AP_PG_CALL(sift_ap_call_binary_bool, (uint64 fn_oid, uint64 coll, uint64 lhs, uint64 rhs, uint64 *out, SiftErrBuf *err), *out = DatumGetBool(OidFunctionCall2Coll((Oid) fn_oid, (Oid) coll, (Datum) lhs, (Datum) rhs)))
AP_PG_CALL(sift_ap_compare_range, (void *cache, uint64 lhs, uint64 rhs, int64 *out, SiftErrBuf *err),
	*out = DatumGetInt32(FunctionCall2Coll(&((TypeCacheEntry *) cache)->rng_cmp_proc_finfo, ((TypeCacheEntry *) cache)->rng_collation, (Datum) lhs, (Datum) rhs)))
AP_PG_CALL(sift_ap_timezone, (void *name, void **out, SiftErrBuf *err),
	const char *nm = (const char *) name;
	int			ty = 0, off = 0;
	pg_tz	   *tz = NULL;
	DateTimeErrorExtra ex;
	*out = DecodeTimezoneAbbrev(0, downcase_truncate_identifier(nm, (int) strlen(nm), false), &ty, &off, &tz, &ex) != 0 ? NULL : (ty == TZ || ty == DTZ) ? pg_tzset_offset(-off) : ty == DYNTZ ? tz : pg_tzset(nm))
AP_PG_CALL(sift_ap_pages_fetched, (double tuples, double pages, double index_pages, void *root, double *out, SiftErrBuf *err), *out = index_pages_fetched(tuples, (BlockNumber) pages, index_pages, (PlannerInfo *) root))
AP_PG_CALL(sift_ap_datum_size, (uint64 value, uint64 byval, int64 len, uint64 *out, SiftErrBuf *err), *out=datumGetSize(value,byval,len))
AP_PG_CALL(sift_ap_expanded, (uint64 value, uint64 *out, SiftErrBuf *err), *out=VARATT_IS_EXTERNAL_EXPANDED(DatumGetPointer(value)))
AP_PG_CALL(sift_ap_float4, (double value, uint64 *out, SiftErrBuf *err), *out=sift_f4_datum(value))
AP_PG_CALL(sift_ap_float8, (double value, uint64 *out, SiftErrBuf *err), *out=Float8GetDatum(value))
AP_PG_CALL(sift_ap_numeric, (int64 value, uint64 *out, SiftErrBuf *err), *out=NumericGetDatum(int64_to_numeric(value)))
AP_PG_CALL(sift_ap_array_info, (uint64 value, ApArrayInfo *out, SiftErrBuf *err),
	ArrayType *ar=DatumGetArrayTypeP(value); *out=(ApArrayInfo){ar,ARR_ELEMTYPE(ar),ARR_NDIM(ar),ArrayGetNItems(ARR_NDIM(ar),ARR_DIMS(ar)),array_contains_nulls(ar)})
AP_PG_CALL(sift_ap_array_values,
		   (void *array, uint64 ty, int64 len, int64 byval, int64 align, ApArrayValues *out, SiftErrBuf *err),
		   int n;
		   Datum * values;
		   bool *nulls;
		   deconstruct_array(array, ty, len, byval, align, &values, &nulls, &n);
		   *out = (ApArrayValues){values, nulls, n})
AP_PG_CALL(sift_ap_construct_array, (void *values, void *nulls, uint64 ty, uint64 layout, int64 count, int64 len, void **out, SiftErrBuf *err),
	int			dims = (int) count, lbs = 1;
	*out = nulls != NULL ? construct_md_array((Datum *) values, (bool *) nulls, 1, &dims, &lbs, (Oid) ty, (int) len, (layout & 1) != 0, (char) (layout >> 8))
		: construct_array((Datum *) values, dims, (Oid) ty, (int) len, (layout & 1) != 0, (char) (layout >> 8)))
AP_PG_CALL(sift_ap_exact_integer, (void *value, ApInteger *out, SiftErrBuf *err),
	bool		ne = false;
	int64		iv = sift_numeric_int8((Numeric) value, &ne);
	out->exact = !ne && DatumGetBool(DirectFunctionCall2(numeric_eq, NumericGetDatum((Numeric) value), NumericGetDatum(int64_to_numeric(iv))));
	out->integer = iv)
AP_PG_CALL(sift_ap_finite_double, (void *value, ApDouble *out, SiftErrBuf *err),
	out->value = (!numeric_is_nan((Numeric) value) && !numeric_is_inf((Numeric) value)) ? DatumGetFloat8(DirectFunctionCall1(numeric_float8_no_overflow, NumericGetDatum((Numeric) value))) : NAN;
	out->finite = isfinite(out->value))
AP_PG_CALL(sift_ap_numeric_compare, (uint64 lhs, uint64 rhs, int64 integer, int64 *out, SiftErrBuf *err),
	*out = DatumGetInt32(DirectFunctionCall2(numeric_cmp, (Datum) lhs, rhs != 0 ? (Datum) rhs : DirectFunctionCall1(int8_numeric, Int64GetDatum(integer)))))
AP_PG_CALL(sift_ap_numeric_out, (uint64 value, void **out, SiftErrBuf *err), *out = DatumGetCString(DirectFunctionCall1(numeric_out, (Datum) value)))
AP_PG_CALL(sift_ap_truncate_date, (uint64 unit, int64 date, int64 *out, SiftErrBuf *err),
	*out = DatumGetDateADT(DirectFunctionCall1(timestamptz_date, DirectFunctionCall2(timestamptz_trunc, (Datum) unit, DirectFunctionCall1(date_timestamptz, DateADTGetDatum((DateADT) date))))))
AP_PG_CALL(sift_ap_timestamp_bounds, (uint64 kind, void *unit, void *step, int64 start, int64 end, ApTimestampBounds *out, SiftErrBuf *err),
	bool		ts = kind == 1;
	Datum		u = ((const Const *) unit)->constvalue;
	Datum		t1 = DirectFunctionCall2(ts ? timestamp_trunc : timestamptz_trunc, u, DirectFunctionCall1(ts ? date_timestamp : date_timestamptz, DateADTGetDatum((int32) start)));
	Datum		t2 = DirectFunctionCall2(ts ? timestamp_trunc : timestamptz_trunc, u, DirectFunctionCall1(ts ? date_timestamp : date_timestamptz, DateADTGetDatum((int32) end)));
	*out = (ApTimestampBounds){(uint64) DatumGetTimestamp(t1), (uint64) DatumGetTimestamp(t2), (uint64) DatumGetTimestamp(DirectFunctionCall2(ts ? timestamp_pl_interval : timestamptz_pl_interval, t1, ((const Const *) step)->constvalue))})
AP_PG_CALL(sift_ap_evaluate_node, (int64 kind, void *node, ApEvaluation *out, SiftErrBuf *err),
	ApSubxactCx cx = {.kind = (uint8_t) kind, .n = (Node *) node, .out = (Node *) node};
	out->ok = ap_run_caught(&cx);
	out->node = cx.out)
AP_PG_CALL(sift_ap_evaluate_step, (uint64 flags, int64 temporal, void *start, void *end, void *step, ApStep *out, SiftErrBuf *err),
	*out=(ApStep){.node=start,.comparison=flags};
	const Const *c0 = (const Const *) start;
	const Const *c1 = (const Const *) end;
	const Const *c2 = (const Const *) step;
	bool		num = temporal == 0;
	ApSubxactCx cx = {.kind = 2, .fn = num ? numeric_add : ((flags & 2) != 0 ? timestamp_pl_interval : timestamptz_pl_interval),
		.d0 = c0->constvalue, .d1 = c1->constvalue, .d2 = c2 != NULL ? c2->constvalue : DirectFunctionCall1(int8_numeric, Int64GetDatum(1)), .compute_nxt = (flags & 1) != 0};
	out->ok = ap_run_caught(&cx);
	if (out->ok && (flags & 1) != 0) {
		out->comparison = num ? (uint64) (int64) DatumGetInt32(DirectFunctionCall2(numeric_cmp, cx.nxt, c1->constvalue)) : (uint64) timestamp_cmp_internal(DatumGetTimestamp(cx.nxt), DatumGetTimestamp(c1->constvalue));
		out->node = makeConst(num ? NUMERICOID : c0->consttype, -1, InvalidOid, num ? -1 : sizeof(Timestamp), cx.nxt, false, !num);
		out->next = num ? 0 : (uint64) DatumGetTimestamp(cx.nxt);
	})
AP_PG_CALL(sift_ap_interval_bounds, (void *node, ApIntervalBounds *out, SiftErrBuf *err),
	int64		lo = 0, hi = 0;
	out->ok = agg_interval_day_bounds((Node *) node, NIL, NIL, &lo, &hi);
	out->lo = lo;
	out->hi = hi)
AP_PG_CALL(
	sift_ap_numeric_key, (uint64 value, uint64 nearest, int64 digits, ApNumericKey *out, SiftErrBuf *err),
	out->lo = digits;
	Datum d = (Datum) value;
	const int scale = (int) digits;
	if (scale < 0)
		out->key = numeric_is_nan(DatumGetNumeric(d));
	else if (nearest == 1)
		out->key = (uint64) sift_col_numeric_key(scale, d, SIFT_COL_ROUND_NEAREST);
	else if (numeric_is_nan(DatumGetNumeric(d)))
		out->key = 4;
	else if (!sift_col_numeric_key_fits(scale, d))
		out->key = DatumGetInt32(DirectFunctionCall2(numeric_cmp, d, NumericGetDatum(int64_to_numeric(0)))) > 0 ? 2
																												: 3;
	else {
		int64		lo = sift_col_numeric_key(scale, d, SIFT_COL_ROUND_DOWN);
		out->lo = lo;
		out->key = lo == sift_col_numeric_key(scale, d, SIFT_COL_ROUND_UP) ? 0 : 1;
	})
AP_PG_CALL(sift_ap_range_empty, (uint64 value, uint64 *out, SiftErrBuf *err), *out = RangeIsEmpty(DatumGetRangeTypeP((Datum) value)))
AP_PG_CALL(sift_ap_make_range, (void *cache, uint64 lower, uint64 upper, uint64 flags, uint64 *out, SiftErrBuf *err),
	RangeBound	lo = {(Datum) lower, (flags & 1) != 0, (flags & 2) != 0, true};
	RangeBound	hi = {(Datum) upper, (flags & 4) != 0, (flags & 8) != 0, false};
	*out = (uint64) RangeTypePGetDatum(range_serialize((TypeCacheEntry *) cache, &lo, &hi, (flags & 16) != 0, NULL)))
AP_PG_CALL(sift_ap_range_bounds, (uint64 ty, uint64 value, ApRangeBounds *out, SiftErrBuf *err), RangeBound lo, hi;
		   bool em = false;
		   range_deserialize(lookup_type_cache((Oid) ty, TYPECACHE_RANGE_INFO), DatumGetRangeTypeP((Datum) value),
							 &lo, &hi, &em);
		   *out = (ApRangeBounds){(uint64) em | ((uint64) lo.infinite << 1) | ((uint64) lo.inclusive << 2) |
									  ((uint64) hi.infinite << 3) | ((uint64) hi.inclusive << 4),
								  lo.infinite ? 0 : (uint64) ap_datum_i64((Oid) ty, lo.val),
								  hi.infinite ? 0 : (uint64) ap_datum_i64((Oid) ty, hi.val)})
AP_PG_CALL(sift_ap_range_dates, (void *node, ApRangeDates *out, SiftErrBuf *err),
	const Const *c = (const Const *) node;
	TypeCacheEntry *rt = lookup_type_cache(c->consttype, TYPECACHE_RANGE_INFO);
	RangeBound	lo, hi;
	bool		em = false;
	*out=(ApRangeDates){0}; if (!c->constisnull && rt->rngelemtype) {
	range_deserialize(rt, DatumGetRangeTypeP(c->constvalue), &lo, &hi, &em);
	Oid			et = rt->rngelemtype->type_id;
	*out =
		(!em && !lo.infinite && !hi.infinite && (et == DATEOID || et == TIMESTAMPOID || et == TIMESTAMPTZOID))
			? (ApRangeDates){1,
							 (et == DATEOID ? (double) DatumGetDateADT(lo.val)
											: floor((double) DatumGetTimestamp(lo.val) / (double) USECS_PER_DAY)) +
								 !lo.inclusive,
							 (et == DATEOID ? (double) DatumGetDateADT(hi.val)
											: floor((double) DatumGetTimestamp(hi.val) / (double) USECS_PER_DAY)) -
								 !hi.inclusive}
			: (ApRangeDates){0};
	})
AP_PG_CALL(sift_ap_range_value, (uint64 value, void **out, SiftErrBuf *err), *out = DatumGetRangeTypeP((Datum) value))
AP_PG_CALL(sift_ap_transaction_info, (uint64 oid, ApTransaction *out, SiftErrBuf *err),
	bool		in_tx = IsTransactionState();
	TimestampTz ts = in_tx ? GetCurrentTransactionStartTimestamp() : 0;
	*out = (ApTransaction) {oid != 0 ? has_subclass((Oid) oid) : 0, GetUserId(), in_tx && !TIMESTAMP_NOT_FINITE(ts), (uint64) ts})
AP_PG_CALL(sift_ap_range_compare, (void *cache, void *lhs, void *rhs, int64 *out, SiftErrBuf *err), RangeBound la,
		   ua, lb, ub;
		   bool ea, eb;
		   range_deserialize(cache, lhs, &la, &ua, &ea);
		   range_deserialize(cache, rhs, &lb, &ub, &eb);
		   *out = range_cmp_bounds(cache, &la, &lb))
AP_PG_CALL(sift_ap_range_overlap, (void *cache, void *lhs, void *rhs, uint64 *out, SiftErrBuf *err), *out=range_overlaps_internal(cache,lhs,rhs))
StaticAssertDecl(sizeof(JsonPathItem) <= 8 * sizeof(uint64) && _Alignof(JsonPathItem) <= _Alignof(uint64), "JsonPathItem storage");
AP_PG_CALL(sift_ap_json_root, (uint64 datum, void *scalar, ApJsonRoot *out, SiftErrBuf *err),
		   Jsonb *j = DatumGetJsonbP((Datum) datum);
		   JsonbValue v;
		   bool sc = JsonbExtractScalar(&j->root, &v);
		   if (sc && scalar != NULL)
			* (JsonbValue *) scalar = v;
		   *out = (ApJsonRoot){&j->root, sc && v.type == jbvNumeric ? (void *) v.val.numeric : NULL,
							   (JsonContainerIsArray(&j->root) ? 1ULL : 0ULL) |
								   (JsonContainerIsObject(&j->root) ? 2ULL : 0ULL) |
								   (JsonContainerIsScalar(&j->root) ? 4ULL : 0ULL) | (sc ? 8ULL : 0ULL),
							   (int32) JsonContainerSize(&j->root),
							   sc					 ? (int32) v.type
							   : JB_ROOT_IS_ARRAY(j) ? (int32) jbvArray
													 : (int32) jbvObject})
AP_PG_CALL(sift_ap_json_next, (void *iterator, void *value, int64 skip, ApJsonNext *out, SiftErrBuf *err),
		   JsonbIterator *it = (JsonbIterator *) iterator;
		   JsonbValue lv, *d = value ? (JsonbValue *) value : &lv;
		   int32 tok = (int32) JsonbIteratorNext(&it, d, skip != 0);
		   *out = (ApJsonNext){it,
							   d->type == jbvString	   ? (void *) d->val.string.val
							   : d->type == jbvNumeric ? (void *) d->val.numeric
							   : d->type == jbvBinary  ? (void *) d->val.binary.data
													   : NULL,
							   d->type == jbvBinary ? ((JsonContainerIsObject(d->val.binary.data) ? 1ULL : 0ULL) |
													   (JsonContainerIsArray(d->val.binary.data) ? 2ULL : 0ULL))
													: 0ULL,
							   tok, (int32) d->type,
							   d->type == jbvString	  ? d->val.string.len
							   : d->type == jbvBool	  ? d->val.boolean
							   : d->type == jbvBinary ? d->val.binary.len
													  : 0})
AP_PG_CALL(sift_ap_json_key, (void *json, void *key, int64 len, ApJsonKey *out, SiftErrBuf *err), JsonbValue fv;
		   JsonbValue *hit = getKeyJsonValueFromContainer((JsonbContainer *) json, (const char *) key, (int) len,
														  &fv);
		   *out = (ApJsonKey){
			   hit && fv.type == jbvString ? (void *) fv.val.string.val
			   : hit && fv.type == jbvNumeric
				   ? (void *) DatumGetCString(DirectFunctionCall1(numeric_out, NumericGetDatum(fv.val.numeric)))
			   : hit && fv.type == jbvBinary ? (void *) JsonbToCString(NULL, fv.val.binary.data, fv.val.binary.len)
											 : NULL,
			   hit ? (int32) fv.type : -1,
			   hit && fv.type == jbvString ? fv.val.string.len
			   : hit && fv.type == jbvBool ? fv.val.boolean
										   : 0})
AP_PG_CALL(sift_ap_json_push, (void *build, int64 token, void *value, ApJsonPush *out, SiftErrBuf *err),
	JsonbValue *o = sift_jsonb_push((SiftJsonbBuild *) build, (JsonbIteratorToken) token, (JsonbValue *) value);
	*out=(ApJsonPush){o, o && o->type == jbvObject ? o->val.object.nPairs : 0})
AP_PG_CALL(sift_ap_json_sizes, (ApJsonSizes *out, SiftErrBuf *err),
	*out=(ApJsonSizes){sizeof(JsonbValue), sizeof(SiftJsonbBuild), sizeof(JsonPathItem)})
AP_PG_CALL(sift_ap_json_path, (uint64 datum, ApJsonPath *out, SiftErrBuf *err),
	JsonPath *path=DatumGetJsonPathP(datum); *out=(ApJsonPath){path,path->header})
AP_PG_CALL(sift_ap_json_find, (void *json, void *name, ApJsonFind *out, SiftErrBuf *err),
	Jsonb	   *jb = (Jsonb *) json;
	const char *ks = (const char *) name;
	JsonbValue	key = {.type = jbvString, .val.string = {.val = unconstify(char *, ks), .len = (int) strlen(ks)}};
	JsonbValue *v = JB_ROOT_IS_OBJECT(jb) ? findJsonbValueFromContainer(&jb->root, JB_FOBJECT, &key) : NULL;
	Jsonb	   *nj = v ? JsonbValueToJsonb(v) : NULL;
	out->value = nj;
	out->size = nj ? VARSIZE(nj) : 0)
AP_PG_CALL(sift_ap_json_iter, (void *root, void **out, SiftErrBuf *err), *out=JsonbIteratorInit(root))
AP_PG_CALL(sift_ap_json_datum, (void *value, uint64 *out, SiftErrBuf *err), *out=JsonbPGetDatum(JsonbValueToJsonb(value)))
AP_PG_CALL(sift_ap_json_literal, (void *value, void *lit, uint64 *out, SiftErrBuf *err), *out=jsonb_lit(value,lit))
AP_PG_CALL(sift_ap_path_init, (void *path, void *item, int64 *out, SiftErrBuf *err),
	jspInit(item,path); *out=ap_jpi_code(((JsonPathItem *)item)->type))
AP_PG_CALL(sift_ap_path_next, (void *item, void *next, ApPathNext *out, SiftErrBuf *err),
		   out->current = ap_jpi_code(((JsonPathItem *) item)->type);
		   out->found = jspGetNext(item, next); out->kind = ap_jpi_code(((JsonPathItem *) next)->type))
AP_PG_CALL(sift_ap_path_arg, (void *item, void *arg, int64 *out, SiftErrBuf *err),
	jspGetArg(item,arg); *out=ap_jpi_code(((JsonPathItem *)arg)->type))
AP_PG_CALL(sift_ap_path_args, (void *item, void *lhs, void *rhs, ApPathArgs *out, SiftErrBuf *err),
		   jspGetLeftArg(item, lhs);
		   jspGetRightArg(item, rhs);
		   out->lhs = ap_jpi_code(((JsonPathItem *) lhs)->type);
		   out->rhs = ap_jpi_code(((JsonPathItem *) rhs)->type))
AP_PG_CALL(sift_ap_path_string, (void *item, ApPathString *out, SiftErrBuf *err), int32 len = 0;
		   out->data = jspGetString(item, &len); out->len = len)
AP_PG_CALL(sift_ap_path_key, (void *item, void **out, SiftErrBuf *err), *out=(void *)jsonpath_key(item))
AP_PG_CALL(sift_ap_path_vars, (void *node, ApPathVars *out, SiftErrBuf *err), bool ok = true;
		   out->vars = unconstify(Jsonb *, jsonpath_vars(node, &ok)); out->ok = ok)
AP_PG_CALL(sift_ap_path_has_next, (void *item, uint64 *out, SiftErrBuf *err), *out=jspHasNext((JsonPathItem *) item))
AP_PG_CALL(sift_ap_path_compare, (void *item, uint64 *out, SiftErrBuf *err), *out=(int64)jsonpath_cmp_op(((JsonPathItem *)item)->type))
AP_PG_CALL(sift_ap_path_literal, (void *item, void *vars, void *lit, uint64 *out, SiftErrBuf *err), *out=jsonpath_lit(item,vars,lit))
AP_PG_CALL(sift_ap_pgstat_count_index_scan, (Relation rel, SiftErrBuf *err), pgstat_count_index_scan(rel))
AP_PG_CALL(sift_ap_index_beginscan, (Relation hp, Relation ix, Snapshot snap, int nkeys, IndexScanDesc *out, SiftErrBuf *err), *out = sift_index_beginscan(hp, ix, snap, nkeys))
AP_PG_CALL(sift_ap_table_beginscan, (Relation hp, Snapshot snap, int nkeys, ScanKey keys, TableScanDesc *out, SiftErrBuf *err), *out = sift_table_beginscan(hp, snap, nkeys, keys))
void sift_ap_index_scan_set_instrument(IndexScanDesc sc, PlanState * ps)
{
	sift_index_scan_set_instrument(sc, ps);
}
AP_PG_CALL(sift_ap_rel_unique_bound, (PlannerInfo *root, RelOptInfo * rel, bool *out, SiftErrBuf *err), *out = sift_rel_unique_bound(root, rel))
AP_PG_CALL(sift_ap_collate_is_c, (Oid coll, bool *out, SiftErrBuf *err), *out = sift_collate_is_c(coll))
AP_PG_CALL(sift_ap_ctype_is_c, (Oid coll, bool *out, SiftErrBuf *err), *out = sift_ctype_is_c(coll))
AP_PG_CALL(sift_ap_btree_strategies, (Oid opno, List **out, SiftErrBuf *err), *out = sift_op_strategies(opno))
AP_PG_CALL(sift_ap_numeric_int8, (Numeric num, bool *failed, int64 *out, SiftErrBuf *err), *out = sift_numeric_int8(num, failed))
AP_PG_CALL(sift_ap_att_notnull_validated, (Oid relid, AttrNumber att, bool *out, SiftErrBuf *err), *out = sift_att_notnull_validated(relid, att))
AP_PG_CALL(sift_ap_pg_catalog_opname, (Oid opno, Oid opfuncid, char **out, SiftErrBuf *err), *out = sift_pg_catalog_opname(opno, opfuncid))
AP_PG_CALL(sift_ap_budget_check, (Size bytes, int limit_kb, const char * what, const char * setting, const char * hint, SiftErrBuf *err), sift_budget_check(bytes, limit_kb, what, setting, hint))
void sift_ap_stat_add(SiftStat stat, int64 n)
{
	sift_stat_add(stat, n);
}
AP_PG_CALL(sift_ap_relid_is_sift_table, (Oid relid, bool *out, SiftErrBuf *err), *out = sift_relid_is_sift_table(relid)) uint64 sift_ap_merge_outer_presorted(const MergePath * m) { return sift_merge_outer_presorted(m); }
