/*
 * host_pg/agg_plan_pg_catalog.c - Unified PG Catalog, Type/Operator, Syscache,
 * Constraints, Stats/Selectivity, Datum, Array, Numeric, Timestamp/Interval,
 * Range, and JSONB/JsonPath leaf primitives (called inside `sift_ap_op`'s
 * single `SIFT_HOST_TRY` boundary).
 */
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

#include "agg/agg.h"
#include "agg/int_bounds.h"
#include "agg/jsonb_check.h"
#include "agg/jsonpath.h"
#include "agg/stats.h"
#include "core/catalog.h"
#include "core/memtrack.h"
#include "core/opclass.h"
#include "core/subxact.h"
#include "host_pg/agg_plan_pg.h"

typedef struct ApSubxactCx
{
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

static void
ap_subxact_cb(void *arg)
{
	ApSubxactCx *c = (ApSubxactCx *) arg;

	if (c->kind == 0)
		c->out = eval_const_expressions(NULL, c->n);
	else if (c->kind == 1)
		c->out = (Node *) evaluate_expr((Expr *) c->n, exprType(c->n), exprTypmod(c->n), exprCollation(c->n));
	else
	{
		DirectFunctionCall2(c->fn, c->d1, c->d2);
		if (c->compute_nxt)
			c->nxt = DirectFunctionCall2(c->fn, c->d0, c->d2);
	}
}

static bool
ap_run_caught(ApSubxactCx *cx)
{
	ErrorData  *e;

	if (IsParallelWorker() || !IsTransactionState())
		return false;
	e = sift_run_in_subxact(ap_subxact_cb, cx, NULL, NULL, 0);
	if (e != NULL)
		FreeErrorData(e);
	return e == NULL;
}

static bool
ap_con_single(HeapTuple tup, TupleDesc td, AttrNumber col, bool is_oid, uint32 *out)
{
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

static bool
ap_scan_constraint(bool is_fk, Oid relid, AttrNumber att, Oid confrel, AttrNumber confatt, Oid eqop, Oid *opf, Oid *coll)
{
	Relation	cr = table_open(ConstraintRelationId, AccessShareLock);
	ScanKeyData ky;
	SysScanDesc sc;
	HeapTuple	tup;
	bool		found = false;

	ScanKeyInit(&ky, Anum_pg_constraint_conrelid, BTEqualStrategyNumber, F_OIDEQ, ObjectIdGetDatum(relid));
	sc = systable_beginscan(cr, ConstraintRelidTypidNameIndexId, true, NULL, 1, &ky);
	while (HeapTupleIsValid(tup = systable_getnext(sc)))
	{
		Form_pg_constraint con = (Form_pg_constraint) GETSTRUCT(tup);
		uint32		a1, a2, pfeq;

		if (!con->convalidated || con->condeferrable || !ap_con_single(tup, RelationGetDescr(cr), Anum_pg_constraint_conkey, false, &a1) || (int16) a1 != att)
			continue;
		if (!is_fk)
		{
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
					heap_attisnull(ixt, Anum_pg_index_indpred, NULL) && heap_attisnull(ixt, Anum_pg_index_indexprs, NULL))
				{
					*opf = get_opclass_family(((oidvector *) DatumGetPointer(SysCacheGetAttrNotNull(INDEXRELID, ixt, Anum_pg_index_indclass)))->values[0]);
					*coll = ((oidvector *) DatumGetPointer(SysCacheGetAttrNotNull(INDEXRELID, ixt, Anum_pg_index_indcollation)))->values[0];
					found = OidIsValid(*opf);
				}
			}
			ReleaseSysCache(ixt);
		}
		else if (con->contype == CONSTRAINT_FOREIGN && con->confrelid == confrel &&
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

static bool
ap_stat_nan(HeapTuple tp, int kind, Oid ty)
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

static int64
ap_datum_i64(Oid rty, Datum v)
{
	return rty == INT4RANGEOID || rty == DATERANGEOID ? (int64) DatumGetInt32(v) : DatumGetInt64(v);
}

static int32
ap_jpi_code(JsonPathItemType jt)
{
	return jt == jpiRoot ? 1 : jt == jpiKey ? 2 : jt == jpiAnyArray ? 3 : jt == jpiFilter ? 4 : jt == jpiNot ? 5 : jt == jpiAnd ? 6 : jt == jpiOr ? 7 : jt == jpiCurrent ? 8 : jt == jpiEqual ? 9 : jt == jpiNotEqual ? 10 : 0;
}

static void
ap_b_cat_type_op(uint32 op, SiftApArgs *a)
{
	uint64		sub = a->u[0];
	Oid			o1 = (Oid) a->u[1];
	Oid			o2 = (Oid) a->u[2];

	if (op == 100)
	{
		const Node *n = (const Node *) a->p[0];

		*a = (SiftApArgs) {.u = {exprType(n), exprCollation(n), exprInputCollation(n)}, .i = {exprTypmod(n)}};
		return;
	}
	if (op == 101)
	{
		if (sub == 0)
		{
			int16		len = 0;
			bool		bv = false;
			char		al = 'i';

			get_typlenbyvalalign(o1, &len, &bv, &al);
			*a = (SiftApArgs) {.u = {bv, (uint8) al, get_typcollation(o1)}, .i = {len, get_typavgwidth(o1, -1)}};
			return;
		}
		if (sub == 1)
		{
			*a = (SiftApArgs) {.u = {getBaseType(o1), get_element_type(o1), get_array_type(o1), type_is_rowtype(o1), get_base_element_type(o1), type_is_array(o1), type_is_collatable(o1), get_typbyval(o1)}, .i = {get_typlen(o1)}};
			return;
		}
		if (sub == 2)
		{
			Oid			opc = GetDefaultOpClass(o1, BTREE_AM_OID);
			Oid			proc = OidIsValid(opc) ? get_opfamily_proc(get_opclass_family(opc), o1, o1, BTEQUALIMAGE_PROC) : InvalidOid;

			a->u[0] = OidIsValid(proc) && DatumGetBool(OidFunctionCall1(proc, ObjectIdGetDatum(get_opclass_input_type(opc))));
			return;
		}
		if (sub == 3)
		{
			a->p[0] = (void *) sift_op_strategies(o1);
			return;
		}
		a->u[0] = sub == 4 ? (uint64) IsBinaryCoercible(o1, o2) : sub == 5 ? (uint64) get_collation_isdeterministic(o1) : sub == 6 ? (uint64) sift_default_btree_opclass(o1) : sub == 7 ? (uint64) sift_default_btree_opfamily(o1) : sub == 8 ? (uint64) GetDefaultOpClass(o1, o2) : sub == 9 ? (uint64) get_opclass_family(o1) : sub == 11 ? (uint64) get_array_type(o1) : (uint64) get_opclass_input_type(o1);
		return;
	}
	if (sub == 0)
	{
		Oid			sop = InvalidOid, eqop = InvalidOid;
		bool		h = false;

		get_sort_group_operators(o1, a->u[2] != 0, a->u[3] != 0, false, &sop, &eqop, NULL, &h);
		*a = (SiftApArgs) {.u = {sop, eqop, h}};
	}
	else if (sub == 1)
	{
		bool		rev = false;
		Oid			eq = get_equality_op_for_ordering_op(o1, &rev);

		*a = (SiftApArgs) {.u = {eq, rev}};
	}
	else if (sub == 2)
	{
		Oid			lh = InvalidOid, rh = InvalidOid;
		bool		ok = get_op_hash_functions(o1, &lh, &rh);

		*a = (SiftApArgs) {.u = {(uint64) op_hashjoinable(o1, o2) | ((uint64) op_mergejoinable(o1, o2) << 1) | ((uint64) ok << 2), lh, rh}};
	}
	else if (sub == 3)
	{
		Oid			lhs = InvalidOid, rhs = InvalidOid;
		bool		ok = get_compatible_hash_operators(o1, &lhs, &rhs);

		*a = (SiftApArgs) {.u = {ok, lhs, rhs}};
	}
	else if (sub == 4)
		*a = (SiftApArgs) {.p = {o1 ? (void *) get_opname(o1) : NULL}, .u = {o1 ? get_opcode(o1) : 0, o1 ? op_strict(o1) : 0, o1 ? get_commutator(o1) : 0, o1 ? get_negator(o1) : 0, o1 ? get_oprrest(o1) : 0, o1 ? (uint64) (uint8) op_volatile(o1) : 0}};
	else if (sub == 5)
		*a = (SiftApArgs) {.p = {o1 ? (void *) get_func_name(o1) : NULL}, .u = {o1 ? get_func_namespace(o1) : 0, o1 ? get_func_rettype(o1) : 0, o1 ? func_strict(o1) : 0, o1 ? (uint64) (uint8) func_volatile(o1) : 0, o1 ? (uint64) (uint8) func_parallel(o1) : 0}};
	else if (sub == 6)
	{
		Oid			t = o1;

		a->u[0] = LookupFuncName(list_make2(makeString("pg_catalog"), makeString((char *) a->p[0])), 1, &t, false);
	}
	else if (sub == 7)
		a->u[0] = OpernameGetOprid(a->u[3] != 0 ? list_make2(makeString("pg_catalog"), makeString((char *) a->p[0])) : list_make1(makeString((char *) a->p[0])), o1, o2);
	else
		a->u[0] = sub == 8 ? (uint64) (int64) get_op_opfamily_strategy(o1, o2) : sub == 9 ? (uint64) op_in_opfamily(o1, o2) : sub == 10 ? (uint64) get_opfamily_member(o1, o2, (Oid) a->u[3], (int16) a->i[0]) : sub == 11 ? (uint64) get_opfamily_proc(o1, o2, (Oid) a->u[3], (int16) a->i[0]) : (uint64) equality_ops_are_compatible(o1, o2);
}

static void
ap_b_rel_sys(uint32 op, SiftApArgs *a)
{
	uint64		sub = a->u[0];
	Oid			oid = (Oid) a->u[1];

	if (op == 103)
	{
		if (sub == 0)
		{
			Oid			tp = InvalidOid, cl = InvalidOid;
			int32		tm = -1;

			get_atttypetypmodcoll(oid, (AttrNumber) a->i[0], &tp, &tm, &cl);
			*a = (SiftApArgs) {.u = {tp, cl}, .i = {tm}};
		}
		else if (sub == 1)
		{
			TypeCacheEntry *tc = lookup_type_cache(oid, (int) a->i[0]);

			*a = (SiftApArgs) {.p = {tc, tc->rngelemtype}, .u = {tc->eq_opr, tc->lt_opr, tc->gt_opr, tc->btree_opf, tc->hash_proc, tc->rng_collation, tc->rngelemtype ? tc->rngelemtype->type_id : InvalidOid, tc->btree_opintype}};
		}
		else if (sub == 2)
		{
			Oid			opf = (Oid) a->u[4], coll = (Oid) a->u[5];
			bool		ok = ap_scan_constraint(a->i[0] != 0, oid, (AttrNumber) a->i[1], (Oid) a->u[2], (AttrNumber) a->i[2], (Oid) a->u[3], &opf, &coll);

			*a = (SiftApArgs) {.u = {ok, opf, coll}};
		}
		else if (sub == 3)
		{
			const RangeTblEntry *rte = (const RangeTblEntry *) a->p[0];
			VariableStatData *vd = (VariableStatData *) a->p[1];

			vd->statsTuple = SearchSysCache3(STATRELATTINH, ObjectIdGetDatum(rte->relid), Int16GetDatum((AttrNumber) a->i[0]), BoolGetDatum(rte->inh));
			vd->freefunc = HeapTupleIsValid(vd->statsTuple) ? ReleaseSysCache : NULL;
			vd->acl_ok = HeapTupleIsValid(vd->statsTuple) && rte->securityQuals == NIL &&
				(pg_class_aclcheck(rte->relid, GetUserId(), ACL_SELECT) == ACLCHECK_OK ||
				 pg_attribute_aclcheck(rte->relid, (AttrNumber) a->i[0], GetUserId(), ACL_SELECT) == ACLCHECK_OK);
		}
		else if (sub == 10)
			table_close((Relation) a->p[0], (LOCKMODE) a->i[0]);
		else if (sub == 11)
			relation_close((Relation) a->p[0], (LOCKMODE) a->i[0]);
		else if (sub == 12)
			index_close((Relation) a->p[0], (LOCKMODE) a->i[0]);
		else if (sub >= 13 && sub <= 20)
			a->p[0] = sub == 13 ? (void *) get_attname(oid, (AttrNumber) a->i[0], a->u[2] != 0) : sub == 14 ? (void *) get_rel_name(oid) : sub == 15 ? (void *) find_all_inheritors(oid, (LOCKMODE) a->i[0], NULL) : sub == 16 ? (void *) RelationGetIndexList((Relation) a->p[0]) : sub == 17 ? (void *) RelationGetIndexPredicate((Relation) a->p[0]) : sub == 18 ? (void *) table_open(oid, (LOCKMODE) a->i[0]) : sub == 19 ? (void *) (a->u[2] != 0 ? try_relation_open(oid, (LOCKMODE) a->i[0]) : relation_open(oid, (LOCKMODE) a->i[0])) : (void *) index_open(oid, (LOCKMODE) a->i[0]);
		else if (sub == 21)
			a->p[0] = expression_planner((Expr *) build_column_default((Relation) a->p[0], (AttrNumber) a->i[0]));
		else
			a->u[0] = sub == 4 ? (uint64) get_atttype(oid, (AttrNumber) a->i[0]) : sub == 5 ? (uint64) (uint8) get_rel_relkind(oid) : sub == 6 ? (uint64) get_rel_relam(oid) : sub == 7 ? (uint64) has_subclass(oid) : sub == 22 ? (uint64) (int64) get_attnum(oid, (const char *) a->p[0]) : (uint64) IndexGetRelation(oid, a->u[2] != 0);
		return;
	}
	{
		HeapTuple	tp = NULL;
		int			att = (int) a->i[0];

		if (sub == 0)
		{
			tp = SearchSysCache1(PROCOID, ObjectIdGetDatum(oid));
			Form_pg_proc pf = HeapTupleIsValid(tp) ? (Form_pg_proc) GETSTRUCT(tp) : NULL;

			*a = pf ? (SiftApArgs) {.u = {1, (pf->proisstrict ? 1ULL : 0ULL) | (pf->provolatile == PROVOLATILE_IMMUTABLE ? 2ULL : 0ULL) | (pf->prolang == SQLlanguageId ? 4ULL : 0ULL) | (pf->pronamespace == PG_CATALOG_NAMESPACE ? 8ULL : 0ULL) | (pf->proleakproof ? 16ULL : 0ULL) | (sift_agg_jsonb_srf_want_type(oid) != NULL ? 32ULL : 0ULL), pf->pronamespace, sift_catalog()->json_build_object_func, strcmp(NameStr(pf->proname), "generate_series") == 0}} : (SiftApArgs) {.u = {0, 0, 0, sift_catalog()->json_build_object_func}};
		}
		else if (sub == 1)
		{
			tp = SearchSysCache1(AGGFNOID, ObjectIdGetDatum(oid));
			if (HeapTupleIsValid(tp))
			{
				Form_pg_aggregate ag = (Form_pg_aggregate) GETSTRUCT(tp);
				QualCost	qc = {0, 0};

				if (a->p[0] != NULL)
					add_function_cost((PlannerInfo *) a->p[0], ag->aggtransfn, NULL, &qc);
				*a = (SiftApArgs) {.u = {1, ag->aggtranstype, ag->aggtranstype == INTERNALOID && ag->aggtransspace <= 0}, .d = {qc.per_tuple}};
			}
			else
				a->u[0] = 0;
		}
		else if (sub == 2)
		{
			tp = SearchSysCache1(RELOID, ObjectIdGetDatum(oid));
			*a = HeapTupleIsValid(tp) ? (SiftApArgs) {.u = {1, ((Form_pg_class) GETSTRUCT(tp))->relam, ((Form_pg_class) GETSTRUCT(tp))->reltablespace}, .d = {(double) ((Form_pg_class) GETSTRUCT(tp))->relpages, (double) ((Form_pg_class) GETSTRUCT(tp))->reltuples}} : (SiftApArgs) {0};
		}
		else if (sub == 3)
		{
			tp = SearchSysCache1(INDEXRELID, ObjectIdGetDatum(oid));
			if (HeapTupleIsValid(tp))
			{
				Form_pg_index ix = (Form_pg_index) GETSTRUCT(tp);

				*a = (SiftApArgs) {.u = {1, (ix->indisunique ? 1ULL : 0ULL) | (ix->indimmediate ? 2ULL : 0ULL) | (ix->indisvalid ? 4ULL : 0ULL) | (ix->indislive ? 8ULL : 0ULL) | (heap_attisnull(tp, Anum_pg_index_indpred, NULL) ? 16ULL : 0ULL) | (heap_attisnull(tp, Anum_pg_index_indexprs, NULL) ? 32ULL : 0ULL), ix->indrelid}, .i = {ix->indnkeyatts, ix->indnatts, ix->indnatts > 0 ? ix->indkey.values[0] : 0, (att >= 1 && att <= ix->indnatts) ? ix->indkey.values[att - 1] : 0}};
			}
			else
				a->u[0] = 0;
		}
		else if (sub == 4)
		{
			tp = SearchSysCache2(ATTNUM, ObjectIdGetDatum(oid), Int16GetDatum(att));
			a->u[0] = HeapTupleIsValid(tp) && ((Form_pg_attribute) GETSTRUCT(tp))->attnotnull && sift_att_notnull_validated(oid, (AttrNumber) att);
		}
		else if (sub == 5)
		{
			tp = SearchSysCache3(STATRELATTINH, ObjectIdGetDatum(oid), Int16GetDatum(att), BoolGetDatum(false));
			*a = HeapTupleIsValid(tp) ? (SiftApArgs) {.u = {1, a->u[2] != 0 ? (ap_stat_nan(tp, STATISTIC_KIND_MCV, (Oid) a->u[2]) || ap_stat_nan(tp, STATISTIC_KIND_HISTOGRAM, (Oid) a->u[2])) : 0}, .d = {(double) ((Form_pg_statistic) GETSTRUCT(tp))->stadistinct, (double) ((Form_pg_statistic) GETSTRUCT(tp))->stawidth}} : (SiftApArgs) {0};
		}
		else if (sub == 6)
		{
			int64		k = a->i[0];

			if (k == 0)
				a->p[0] = get_am_name(oid);
			else if (k == 1)
				a->u[0] = get_index_am_oid(pnstrdup((const char *) a->p[0], (Size) a->u[2]), true);
			else if (k == 2)
				a->p[0] = quote_qualified_identifier(get_namespace_name(get_rel_namespace(oid)), get_rel_name(oid));
			else if (k == 3)
				a->p[0] = (void *) quote_literal_cstr(pnstrdup((const char *) a->p[0], (Size) a->u[2]));
			else if (k == 4)
				a->u[0] = get_namespace_oid((const char *) a->p[0], true);
			else
				a->i[0] = get_attavgwidth(oid, (AttrNumber) a->u[2]);
		}
		if (HeapTupleIsValid(tp))
			ReleaseSysCache(tp);
	}
}

static void
ap_b_stats_datum(uint32 op, SiftApArgs *a)
{
	uint64		sub = a->u[0];

	if (op == 105)
	{
		if (sub == 0)
			a->d[0] = clauselist_selectivity((PlannerInfo *) a->p[0], (List *) a->p[1], (int) a->i[0], (JoinType) a->i[1], (SpecialJoinInfo *) a->p[2]);
		else if (sub == 1)
			a->d[0] = clause_selectivity((PlannerInfo *) a->p[0], (Node *) a->p[1], (int) a->i[0], (JoinType) a->i[1], (SpecialJoinInfo *) a->p[2]);
		else if (sub == 2)
			a->d[0] = clamp_row_est(a->d[0]);
		else if (sub == 3)
			a->d[0] = estimate_num_groups((PlannerInfo *) a->p[0], (List *) a->p[1], a->d[0], NULL, NULL);
		else if (sub == 4)
		{
			QualCost	qc = {0, 0};

			if (a->i[0] == 1)
				cost_qual_eval(&qc, (List *) a->p[0], (PlannerInfo *) a->p[1]);
			else
				cost_qual_eval_node(&qc, (Node *) a->p[0], (PlannerInfo *) a->p[1]);
			a->d[0] = qc.startup;
			a->d[1] = qc.per_tuple;
		}
		else if (sub == 5)
		{
			Cost		rnd = 0, seq = 0;

			get_tablespace_page_costs((Oid) a->u[1], &rnd, &seq);
			a->d[0] = rnd;
			a->d[1] = seq;
		}
		else if (sub == 6)
		{
			VariableStatData vd;
			AttStatsSlot sl;
			bool		isdef = true;
			double		nd;

			examine_variable((PlannerInfo *) a->p[0], (Node *) a->p[1], 0, &vd);
			nd = get_variable_numdistinct(&vd, &isdef);
			if (a->i[0] == 1 && HeapTupleIsValid(vd.statsTuple) && get_attstatsslot(&sl, vd.statsTuple, STATISTIC_KIND_DECHIST, InvalidOid, ATTSTATSSLOT_NUMBERS))
			{
				a->d[1] = sl.nnumbers > 0 ? sl.numbers[sl.nnumbers - 1] : a->d[1];
				free_attstatsslot(&sl);
			}
			else if (a->i[0] == 2 && HeapTupleIsValid(vd.statsTuple) && get_attstatsslot(&sl, vd.statsTuple, STATISTIC_KIND_CORRELATION, InvalidOid, ATTSTATSSLOT_NUMBERS))
			{
				a->d[1] = sl.nnumbers > 0 ? fabs(sl.numbers[0]) : 0.0;
				free_attstatsslot(&sl);
			}
			else if (a->i[0] == 3 && HeapTupleIsValid(vd.statsTuple))
			{
				bool		got = get_attstatsslot(&ap_mcv_slot, vd.statsTuple, STATISTIC_KIND_MCV, InvalidOid, ATTSTATSSLOT_NUMBERS);

				a->p[0] = got ? ap_mcv_slot.numbers : NULL;
				a->p[1] = got ? &ap_mcv_slot : NULL;
				a->i[0] = got ? ap_mcv_slot.nnumbers : 0;
				a->d[1] = ((Form_pg_statistic) GETSTRUCT(vd.statsTuple))->stanullfrac;
			}
			a->u[0] = HeapTupleIsValid(vd.statsTuple);
			a->u[1] = isdef;
			a->u[2] = vd.isunique;
			a->d[0] = nd;
			ReleaseVariableStats(vd);
		}
		else if (sub == 7 && a->p[0] != NULL)
			free_attstatsslot((AttStatsSlot *) a->p[0]);
		else if (sub == 8)
		{
			VariableStatData vd;
			Node	   *ot = NULL;
			bool		ol = false;
			bool		got = get_restriction_variable((PlannerInfo *) a->p[0], (List *) a->p[1], (int) a->i[0], &vd, &ot, &ol);

			a->u[0] = got;
			a->u[1] = got && HeapTupleIsValid(vd.statsTuple);
			if (got)
				ReleaseVariableStats(vd);
		}
		else if (sub == 9)
		{
			const OpExpr *oe = (const OpExpr *) a->p[1];
			VariableStatData vd;
			Node	   *ot = NULL;
			bool		ol = false, hit = false;
			AttStatsSlot sl;

			if (get_restriction_variable((PlannerInfo *) a->p[0], oe->args, (int) a->i[0], &vd, &ot, &ol) &&
				HeapTupleIsValid(vd.statsTuple) && IsA(ot, Const) && !((Const *) ot)->constisnull &&
				get_attstatsslot(&sl, vd.statsTuple, STATISTIC_KIND_MCV, InvalidOid, ATTSTATSSLOT_VALUES))
			{
				FmgrInfo	fi;

				fmgr_info(get_opcode(oe->opno), &fi);
				for (int i = 0; i < sl.nvalues && !hit; i++)
					hit = DatumGetBool(FunctionCall2Coll(&fi, oe->inputcollid, ol ? sl.values[i] : ((Const *) ot)->constvalue, ol ? ((Const *) ot)->constvalue : sl.values[i]));
				free_attstatsslot(&sl);
			}
			ReleaseVariableStats(vd);
			a->u[0] = hit;
		}
		else if (sub == 10)
		{
			const Var  *v = (const Var *) a->p[1];
			VariableStatData vd;
			bool		isdef = true;
			int64		lo = PG_INT64_MAX, hi = PG_INT64_MIN;
			int			ks[2] = {STATISTIC_KIND_MCV, STATISTIC_KIND_HISTOGRAM};

			examine_variable((PlannerInfo *) a->p[0], (Node *) v, 0, &vd);
			double		nd = get_variable_numdistinct(&vd, &isdef);

			for (int k = 0; HeapTupleIsValid(vd.statsTuple) && (!a->u[1] || vd.isunique) && k < 2; k++)
			{
				AttStatsSlot sl;

				if (!get_attstatsslot(&sl, vd.statsTuple, ks[k], InvalidOid, ATTSTATSSLOT_VALUES))
					continue;
				for (int i = 0; i < sl.nvalues; i++)
				{
					int64		x = v->vartype == INT2OID ? DatumGetInt16(sl.values[i]) : (v->vartype == INT4OID || v->vartype == DATEOID) ? DatumGetInt32(sl.values[i]) : DatumGetInt64(sl.values[i]);

					lo = Min(lo, x);
					hi = Max(hi, x);
				}
				free_attstatsslot(&sl);
			}
			ReleaseVariableStats(vd);
			*a = (SiftApArgs) {.u = {lo <= hi, isdef}, .i = {lo, hi}, .d = {nd}};
		}
		return;
	}
	if (sub == 0)
	{
		const Const *c = (const Const *) a->p[0];

		if (c == NULL || !IsA(c, Const))
			return;
		a->u[0] = c->constisnull;
		a->u[1] = c->consttype;
		if (c->constisnull)
			return;
		if (c->consttype == INT4OID || c->consttype == INT8OID || c->consttype == BOOLOID)
			a->u[2] = c->consttype == INT4OID ? (uint64) (int64) DatumGetInt32(c->constvalue) : c->consttype == INT8OID ? (uint64) DatumGetInt64(c->constvalue) : DatumGetBool(c->constvalue);
		else if (c->consttype == DATEOID)
		{
			a->u[2] = (uint64) (int64) DatumGetDateADT(c->constvalue);
			a->u[3] = !DATE_NOT_FINITE(DatumGetDateADT(c->constvalue));
		}
		else if (c->consttype == TIMESTAMPOID || c->consttype == TIMESTAMPTZOID)
		{
			a->u[2] = (uint64) DatumGetTimestamp(c->constvalue);
			a->u[3] = !TIMESTAMP_NOT_FINITE((Timestamp) a->u[2]);
			a->u[4] = a->u[3] ? (uint64) (int64) DatumGetDateADT(DirectFunctionCall1(timestamp_date, c->constvalue)) : 0;
		}
		else if (c->consttype == INTERVALOID)
		{
			const Interval *iv = DatumGetIntervalP(c->constvalue);
			Interval	z = {0};

			a->u[3] = !INTERVAL_NOT_FINITE(iv);
			a->u[4] = a->u[3] ? (uint64) (int64) DatumGetInt32(DirectFunctionCall2(interval_cmp, c->constvalue, IntervalPGetDatum(&z))) : 0;
			a->u[5] = ((uint64) (uint32) iv->month << 32) | (uint32) iv->day;
			a->u[6] = (uint64) iv->time;
		}
		else if (c->consttype == NUMERICOID)
			a->u[3] = !(numeric_is_nan(DatumGetNumeric(c->constvalue)) || numeric_is_inf(DatumGetNumeric(c->constvalue)));
		else if (c->consttype == TEXTOID && a->i[0] == 1)
			a->u[2] = (uint64) (uintptr_t) TextDatumGetCString(c->constvalue);
		else if (a->i[0] == 2)
		{
			a->u[2] = get_base_element_type(c->consttype);
			if (OidIsValid((Oid) a->u[2]))
				a->u[3] = ArrayGetNItems(ARR_NDIM(DatumGetArrayTypeP(c->constvalue)), ARR_DIMS(DatumGetArrayTypeP(c->constvalue))) > 0;
		}
	}
	else if (sub == 1)
		a->u[0] = (uint64) datumCopy((Datum) a->u[1], a->i[0] != 0, (int) a->i[1]);
	else if (sub == 2)
		a->u[0] = datumIsEqual((Datum) a->u[1], (Datum) a->u[2], a->i[0] != 0, (int) a->i[1]);
	else if (sub == 3)
		a->u[0] = datum_image_hash((Datum) a->u[1], a->i[0] != 0, (int) a->i[1]);
	else if (sub == 4)
		a->u[0] = datum_image_eq((Datum) a->u[1], (Datum) a->u[2], a->i[0] != 0, (int) a->i[1]);
	else if (sub == 5)
	{
		Datum		d = (Datum) a->u[1];
		int16		tl = (int16) a->i[1];

		if (a->i[0] != 0)
			a->u[0] = hash_bytes((const unsigned char *) &d, sizeof(Datum));
		else if (tl == -1)
		{
			struct varlena *v = PG_DETOAST_DATUM_PACKED(d);

			a->u[0] = hash_bytes((const unsigned char *) VARDATA_ANY(v), VARSIZE_ANY_EXHDR(v));
			if ((Pointer) v != DatumGetPointer(d))
				pfree(v);
		}
		else
			a->u[0] = tl == -2 ? hash_bytes((const unsigned char *) DatumGetCString(d), strlen(DatumGetCString(d))) : hash_bytes((const unsigned char *) DatumGetPointer(d), tl);
	}
	else if (sub == 6)
	{
		struct varlena *t = pg_detoast_datum_packed((struct varlena *) DatumGetPointer((Datum) a->u[1]));

		a->p[0] = VARDATA_ANY(t);
		a->p[1] = t;
		a->u[0] = (uint64) VARSIZE_ANY_EXHDR(t);
	}
	else if (sub == 7)
	{
		bytea	   *b = palloc(VARHDRSZ + (Size) a->u[1]);

		SET_VARSIZE(b, VARHDRSZ + (Size) a->u[1]);
		if (a->u[1] > 0)
			memcpy(VARDATA(b), a->p[0], (Size) a->u[1]);
		a->p[0] = makeConst(BYTEAOID, -1, InvalidOid, -1, PointerGetDatum(b), false, false);
	}
	else if (sub == 8)
		memcpy(a->p[0], DatumGetIntervalP((Datum) a->u[1]), sizeof(Interval));
	else if (sub == 9)
		a->d[0] = sift_f4_datum_wide((Datum) a->u[1]);
	else if (sub == 10)
		a->u[0] = (uint64) CStringGetTextDatum((const char *) a->p[0]);
	else if (sub == 11)
		a->p[0] = TextDatumGetCString((Datum) a->u[1]);
	else if (sub == 12)
		a->p[0] = cstring_to_text_with_len((const char *) a->p[0], (int) a->i[0]);
	else if (sub == 13)
		a->u[0] = (uint64) OidFunctionCall1Coll((Oid) a->u[1], (Oid) a->u[2], (Datum) a->u[3]);
	else if (sub == 14)
		a->u[0] = DatumGetBool(OidFunctionCall2Coll((Oid) a->u[1], (Oid) a->u[2], (Datum) a->u[3], (Datum) a->u[4]));
	else if (sub == 15)
		a->i[0] = DatumGetInt32(FunctionCall2Coll(&((TypeCacheEntry *) a->p[0])->rng_cmp_proc_finfo, ((TypeCacheEntry *) a->p[0])->rng_collation, (Datum) a->u[1], (Datum) a->u[2]));
	else if (sub == 16)
		a->u[0] = a->i[0] == 0 ? (uint64) datumGetSize((Datum) a->u[1], a->u[2] != 0, (int) a->i[1]) : a->i[0] == 1 ? (uint64) VARATT_IS_EXTERNAL_EXPANDED(DatumGetPointer((Datum) a->u[1])) : a->i[0] == 2 ? (uint64) TypeIsToastable((Oid) a->u[1]) : a->i[0] == 3 ? (uint64) sift_f4_datum(a->d[0]) : a->i[0] == 4 ? (uint64) Float8GetDatum(a->d[0]) : (uint64) NumericGetDatum(int64_to_numeric(a->i[1]));
	else if (sub == 17)
	{
		const char *nm = (const char *) a->p[0];
		int			ty = 0, off = 0;
		pg_tz	   *tz = NULL;
		DateTimeErrorExtra ex;

		a->p[0] = DecodeTimezoneAbbrev(0, downcase_truncate_identifier(nm, (int) strlen(nm), false), &ty, &off, &tz, &ex) != 0 ? NULL : (ty == TZ || ty == DTZ) ? pg_tzset_offset(-off) : ty == DYNTZ ? tz : pg_tzset(nm);
	}
	else if (sub == 18)
		a->d[0] = index_pages_fetched(a->d[0], (BlockNumber) a->d[1], a->d[2], (PlannerInfo *) a->p[0]);
}

static void
ap_b_arr_num_range(uint32 op, SiftApArgs *a)
{
	uint64		sub = a->u[0];

	if (op == 107)
	{
		if (sub == 0)
		{
			ArrayType  *ar = DatumGetArrayTypeP((Datum) a->u[1]);

			*a = (SiftApArgs) {.p = {ar}, .u = {ARR_ELEMTYPE(ar)}, .i = {ARR_NDIM(ar), ArrayGetNItems(ARR_NDIM(ar), ARR_DIMS(ar)), array_contains_nulls(ar)}};
		}
		else if (sub == 1)
		{
			int			n = 0;

			deconstruct_array((ArrayType *) a->p[0], (Oid) a->u[1], (int) a->i[0], a->i[1] != 0, (char) a->i[2], (Datum **) &a->p[0], (bool **) &a->p[1], &n);
			a->i[0] = n;
		}
		else if (sub == 2)
		{
			int			dims = (int) a->i[0], lbs = 1;

			a->p[0] = a->p[1] != NULL ? construct_md_array((Datum *) a->p[0], (bool *) a->p[1], 1, &dims, &lbs, (Oid) a->u[1], (int) a->i[1], (a->u[2] & 1) != 0, (char) (a->u[2] >> 8))
				: construct_array((Datum *) a->p[0], dims, (Oid) a->u[1], (int) a->i[1], (a->u[2] & 1) != 0, (char) (a->u[2] >> 8));
		}
		else if (sub == 3)
		{
			bool		ne = false;
			int64		iv = sift_numeric_int8((Numeric) a->p[0], &ne);

			a->u[0] = !ne && DatumGetBool(DirectFunctionCall2(numeric_eq, NumericGetDatum((Numeric) a->p[0]), NumericGetDatum(int64_to_numeric(iv))));
			a->i[0] = iv;
		}
		else if (sub == 4)
		{
			a->d[0] = (!numeric_is_nan((Numeric) a->p[0]) && !numeric_is_inf((Numeric) a->p[0])) ? DatumGetFloat8(DirectFunctionCall1(numeric_float8_no_overflow, NumericGetDatum((Numeric) a->p[0]))) : NAN;
			a->u[0] = isfinite(a->d[0]);
		}
		else if (sub == 5)
			a->i[0] = DatumGetInt32(DirectFunctionCall2(numeric_cmp, (Datum) a->u[1], a->u[2] != 0 ? (Datum) a->u[2] : DirectFunctionCall1(int8_numeric, Int64GetDatum(a->i[0]))));
		else if (sub == 6)
			a->p[0] = DatumGetCString(DirectFunctionCall1(numeric_out, (Datum) a->u[1]));
		else if (sub == 7)
			a->i[0] = DatumGetDateADT(DirectFunctionCall1(timestamptz_date, DirectFunctionCall2(timestamptz_trunc, (Datum) a->u[1], DirectFunctionCall1(date_timestamptz, DateADTGetDatum((DateADT) a->i[0])))));
		else if (sub == 8)
		{
			bool		ts = a->u[1] == 1;
			Datum		u = ((const Const *) a->p[0])->constvalue;
			Datum		t1 = DirectFunctionCall2(ts ? timestamp_trunc : timestamptz_trunc, u, DirectFunctionCall1(ts ? date_timestamp : date_timestamptz, DateADTGetDatum((int32) a->i[0])));
			Datum		t2 = DirectFunctionCall2(ts ? timestamp_trunc : timestamptz_trunc, u, DirectFunctionCall1(ts ? date_timestamp : date_timestamptz, DateADTGetDatum((int32) a->i[1])));

			*a = (SiftApArgs) {.u = {(uint64) DatumGetTimestamp(t1), (uint64) DatumGetTimestamp(t2), (uint64) DatumGetTimestamp(DirectFunctionCall2(ts ? timestamp_pl_interval : timestamptz_pl_interval, t1, ((const Const *) a->p[1])->constvalue))}};
		}
		else if (sub == 9)
		{
			ApSubxactCx cx = {.kind = (uint8_t) a->i[0], .n = (Node *) a->p[0], .out = (Node *) a->p[0]};

			a->u[0] = ap_run_caught(&cx);
			a->p[0] = cx.out;
		}
		else if (sub == 10)
		{
			const Const *c0 = (const Const *) a->p[0];
			const Const *c1 = (const Const *) a->p[1];
			const Const *c2 = (const Const *) a->p[2];
			bool		num = a->i[0] == 0;
			ApSubxactCx cx = {.kind = 2, .fn = num ? numeric_add : ((a->u[1] & 2) != 0 ? timestamp_pl_interval : timestamptz_pl_interval),
				.d0 = c0->constvalue, .d1 = c1->constvalue, .d2 = c2 != NULL ? c2->constvalue : DirectFunctionCall1(int8_numeric, Int64GetDatum(1)), .compute_nxt = (a->u[1] & 1) != 0};

			a->u[0] = ap_run_caught(&cx);
			if (a->u[0] && (a->u[1] & 1) != 0)
			{
				a->u[1] = num ? (uint64) (int64) DatumGetInt32(DirectFunctionCall2(numeric_cmp, cx.nxt, c1->constvalue)) : (uint64) timestamp_cmp_internal(DatumGetTimestamp(cx.nxt), DatumGetTimestamp(c1->constvalue));
				a->p[0] = makeConst(num ? NUMERICOID : c0->consttype, -1, InvalidOid, num ? -1 : sizeof(Timestamp), cx.nxt, false, !num);
				a->u[2] = num ? 0 : (uint64) DatumGetTimestamp(cx.nxt);
			}
		}
		else if (sub == 11)
		{
			int64		lo = 0, hi = 0;

			a->u[0] = agg_interval_day_bounds((Node *) a->p[0], NIL, NIL, &lo, &hi);
			a->i[0] = lo;
			a->i[1] = hi;
		}
		else if (sub == 12)
		{
			Datum		d = (Datum) a->u[1];
			const int	scale = (int) a->i[0];

			if (scale < 0)
				a->u[0] = numeric_is_nan(DatumGetNumeric(d));
			else if (a->u[2] == 1)
				a->u[0] = (uint64) sift_col_numeric_key(scale, d, SIFT_COL_ROUND_NEAREST);
			else if (numeric_is_nan(DatumGetNumeric(d)))
				a->u[0] = 4;
			else if (!sift_col_numeric_key_fits(scale, d))
				a->u[0] = DatumGetInt32(DirectFunctionCall2(numeric_cmp, d, NumericGetDatum(int64_to_numeric(0)))) > 0 ? 2 : 3;
			else
			{
				int64		lo = sift_col_numeric_key(scale, d, SIFT_COL_ROUND_DOWN);

				a->i[0] = lo;
				a->u[0] = lo == sift_col_numeric_key(scale, d, SIFT_COL_ROUND_UP) ? 0 : 1;
			}
		}
		return;
	}
	if (sub == 0)
		a->u[0] = RangeIsEmpty(DatumGetRangeTypeP((Datum) a->u[1]));
	else if (sub == 1)
	{
		RangeBound	lo = {(Datum) a->u[1], (a->u[3] & 1) != 0, (a->u[3] & 2) != 0, true};
		RangeBound	hi = {(Datum) a->u[2], (a->u[3] & 4) != 0, (a->u[3] & 8) != 0, false};

		a->u[0] = (uint64) RangeTypePGetDatum(range_serialize((TypeCacheEntry *) a->p[0], &lo, &hi, (a->u[3] & 16) != 0, NULL));
	}
	else if (sub == 2)
	{
		RangeBound	lo, hi;
		bool		em = false;

		range_deserialize(lookup_type_cache((Oid) a->u[1], TYPECACHE_RANGE_INFO), DatumGetRangeTypeP((Datum) a->u[2]), &lo, &hi, &em);
		*a = (SiftApArgs) {.u = {(uint64) em | ((uint64) lo.infinite << 1) | ((uint64) lo.inclusive << 2) | ((uint64) hi.infinite << 3) | ((uint64) hi.inclusive << 4), lo.infinite ? 0 : (uint64) ap_datum_i64((Oid) a->u[1], lo.val), hi.infinite ? 0 : (uint64) ap_datum_i64((Oid) a->u[1], hi.val)}};
	}
	else if (sub == 3)
	{
		TypeCacheEntry *tc = (TypeCacheEntry *) a->p[0];
		RangeBound	la, ua, lb, ub;
		bool		ea, eb;

		if (a->i[0] == 0)
		{
			range_deserialize(tc, (RangeType *) a->p[1], &la, &ua, &ea);
			range_deserialize(tc, (RangeType *) a->p[2], &lb, &ub, &eb);
			a->i[0] = range_cmp_bounds(tc, &la, &lb);
		}
		else
			a->u[0] = range_overlaps_internal(tc, (RangeType *) a->p[1], (RangeType *) a->p[2]);
	}
	else if (sub == 4)
	{
		const Const *c = (const Const *) a->p[0];
		TypeCacheEntry *rt = lookup_type_cache(c->consttype, TYPECACHE_RANGE_INFO);
		RangeBound	lo, hi;
		bool		em = false;

		if (c->constisnull || !rt->rngelemtype)
		{
			a->u[0] = 0;
			return;
		}
		range_deserialize(rt, DatumGetRangeTypeP(c->constvalue), &lo, &hi, &em);
		Oid			et = rt->rngelemtype->type_id;

		*a = (!em && !lo.infinite && !hi.infinite && (et == DATEOID || et == TIMESTAMPOID || et == TIMESTAMPTZOID))
			? (SiftApArgs) {.u = {1}, .d = {(et == DATEOID ? (double) DatumGetDateADT(lo.val) : floor((double) DatumGetTimestamp(lo.val) / (double) USECS_PER_DAY)) + !lo.inclusive, (et == DATEOID ? (double) DatumGetDateADT(hi.val) : floor((double) DatumGetTimestamp(hi.val) / (double) USECS_PER_DAY)) - !hi.inclusive}}
			: (SiftApArgs) {0};
	}
	else if (sub == 5)
		a->p[0] = DatumGetRangeTypeP((Datum) a->u[1]);
	else if (sub == 6)
	{
		bool		in_tx = IsTransactionState();
		TimestampTz ts = in_tx ? GetCurrentTransactionStartTimestamp() : 0;

		*a = (SiftApArgs) {.u = {a->u[1] != 0 ? has_subclass((Oid) a->u[1]) : 0, GetUserId(), in_tx && !TIMESTAMP_NOT_FINITE(ts), (uint64) ts}};
	}
}

static void
ap_b_jsonb_jp(SiftApArgs *a)
{
	uint64		sub = a->u[0];

	if (sub == 0)
	{
		Jsonb	   *j = DatumGetJsonbP((Datum) a->u[1]);
		JsonbValue	v;
		bool		sc = JsonbExtractScalar(&j->root, &v);

		if (sc && a->p[2] != NULL)
			*(JsonbValue *) a->p[2] = v;
		*a = (SiftApArgs) {.p = {&j->root, sc && v.type == jbvNumeric ? (void *) v.val.numeric : NULL}, .u = {(JsonContainerIsArray(&j->root) ? 1ULL : 0ULL) | (JsonContainerIsObject(&j->root) ? 2ULL : 0ULL) | (JsonContainerIsScalar(&j->root) ? 4ULL : 0ULL) | (sc ? 8ULL : 0ULL)}, .i = {(int32) JsonContainerSize(&j->root), sc ? (int32) v.type : JB_ROOT_IS_ARRAY(j) ? (int32) jbvArray : (int32) jbvObject}};
	}
	else if (sub == 1)
		a->p[0] = JsonbIteratorInit((JsonbContainer *) a->p[0]);
	else if (sub == 2)
	{
		JsonbIterator *it = (JsonbIterator *) a->p[0];
		JsonbValue	lv, *d = a->p[1] ? (JsonbValue *) a->p[1] : &lv;
		int32		tok = (int32) JsonbIteratorNext(&it, d, a->i[0] != 0);

		*a = (SiftApArgs) {.p = {it, d->type == jbvString ? (void *) d->val.string.val : d->type == jbvNumeric ? (void *) d->val.numeric : d->type == jbvBinary ? (void *) d->val.binary.data : NULL}, .u = {d->type == jbvBinary ? ((JsonContainerIsObject(d->val.binary.data) ? 1ULL : 0ULL) | (JsonContainerIsArray(d->val.binary.data) ? 2ULL : 0ULL)) : 0ULL}, .i = {tok, (int32) d->type, d->type == jbvString ? d->val.string.len : d->type == jbvBool ? d->val.boolean : d->type == jbvBinary ? d->val.binary.len : 0}};
	}
	else if (sub == 3)
	{
		JsonbValue	fv;
		JsonbValue *hit = getKeyJsonValueFromContainer((JsonbContainer *) a->p[0], (const char *) a->p[1], (int) a->i[0], &fv);

		*a = (SiftApArgs) {.p = {hit && fv.type == jbvString ? (void *) fv.val.string.val : hit && fv.type == jbvNumeric ? (void *) DatumGetCString(DirectFunctionCall1(numeric_out, NumericGetDatum(fv.val.numeric))) : hit && fv.type == jbvBinary ? (void *) JsonbToCString(NULL, fv.val.binary.data, fv.val.binary.len) : NULL}, .i = {hit ? (int32) fv.type : -1, hit && fv.type == jbvString ? fv.val.string.len : hit && fv.type == jbvBool ? fv.val.boolean : 0}};
	}
	else if (sub == 4)
		a->u[0] = (uint64) JsonbPGetDatum(JsonbValueToJsonb((JsonbValue *) a->p[0]));
	else if (sub == 5)
	{
		JsonbValue *o = sift_jsonb_push((SiftJsonbBuild *) a->p[0], (JsonbIteratorToken) a->i[0], (JsonbValue *) a->p[1]);

		*a = (SiftApArgs) {.p = {o}, .i = {o && o->type == jbvObject ? o->val.object.nPairs : 0}};
	}
	else if (sub == 6)
		a->u[0] = (uint64) jsonb_lit((const JsonbValue *) a->p[0], (Lit *) a->p[1]);
	else if (sub == 7)
		*a = (SiftApArgs) {.u = {sizeof(JsonbValue), sizeof(SiftJsonbBuild), sizeof(JsonPathItem)}};
	else if (sub == 8)
		*a = (SiftApArgs) {.p = {DatumGetJsonPathP((Datum) a->u[1])}, .u = {DatumGetJsonPathP((Datum) a->u[1])->header}};
	else if (sub == 9 || sub == 10 || sub == 11)
	{
		a->i[1] = sub == 10 ? ap_jpi_code(((JsonPathItem *) a->p[0])->type) : 0;
		a->u[0] = sub == 10 ? (uint64) jspGetNext((JsonPathItem *) a->p[0], (JsonPathItem *) a->p[1]) : 0;
		if (sub == 9)
			jspInit((JsonPathItem *) a->p[1], (JsonPath *) a->p[0]);
		else if (sub == 11)
			jspGetArg((JsonPathItem *) a->p[0], (JsonPathItem *) a->p[1]);
		a->i[0] = ap_jpi_code(((JsonPathItem *) a->p[1])->type);
	}
	else if (sub == 12)
	{
		jspGetLeftArg((JsonPathItem *) a->p[0], (JsonPathItem *) a->p[1]);
		jspGetRightArg((JsonPathItem *) a->p[0], (JsonPathItem *) a->p[2]);
		a->i[0] = ap_jpi_code(((JsonPathItem *) a->p[1])->type);
		a->i[1] = ap_jpi_code(((JsonPathItem *) a->p[2])->type);
	}
	else if (sub == 13)
	{
		int32		len = 0;

		a->p[0] = (void *) jspGetString((JsonPathItem *) a->p[0], &len);
		a->i[0] = len;
	}
	else if (sub == 14)
		a->p[0] = (void *) jsonpath_key((JsonPathItem *) a->p[0]);
	else if (sub == 15)
	{
		bool		ok = true;

		a->p[0] = unconstify(Jsonb *, jsonpath_vars((Node *) a->p[0], &ok));
		a->u[0] = ok;
	}
	else if (sub == 19)
	{
		Jsonb	   *jb = (Jsonb *) a->p[0];
		const char *ks = (const char *) a->p[1];
		JsonbValue	key = {.type = jbvString, .val.string = {.val = unconstify(char *, ks), .len = (int) strlen(ks)}};
		JsonbValue *v = JB_ROOT_IS_OBJECT(jb) ? findJsonbValueFromContainer(&jb->root, JB_FOBJECT, &key) : NULL;
		Jsonb	   *nj = v ? JsonbValueToJsonb(v) : NULL;

		a->p[0] = nj;
		a->u[0] = nj ? VARSIZE(nj) : 0;
	}
	else
		a->u[0] = sub == 16 ? (uint64) jspHasNext((JsonPathItem *) a->p[0]) : sub == 17 ? (uint64) (int64) jsonpath_cmp_op(((JsonPathItem *) a->p[0])->type) : (uint64) jsonpath_lit((JsonPathItem *) a->p[0], (const Jsonb *) a->p[1], (Lit *) a->p[2]);
}

static void
ap_b_compat_op(SiftApArgs *a)
{
	uint64		sub = a->u[0];
	void	   *p0 = a->p[0], *p1 = a->p[1], *p2 = a->p[2];

	if (sub == 0)
		pgstat_count_index_scan((Relation) p0);
	else if (sub == 1)
		a->p[0] = sift_index_beginscan((Relation) p0, (Relation) p1, (Snapshot) p2, (int) a->i[0]);
	else if (sub == 2)
		a->p[0] = sift_table_beginscan((Relation) p0, (Snapshot) p1, (int) a->i[0], (ScanKey) p2);
	else if (sub == 3)
		sift_index_scan_set_instrument((IndexScanDesc) p0, (PlanState *) p1);
	else if (sub == 4)
		sift_tupdesc_finalize((TupleDesc) p0);
	else if (sub == 8)
		a->p[0] = sift_op_strategies((Oid) a->u[1]);
	else if (sub == 9)
	{
		bool		err = false;

		a->i[0] = sift_numeric_int8((Numeric) p0, &err);
		a->u[0] = err;
	}
	else if (sub == 11)
		a->p[0] = sift_pg_catalog_opname((Oid) a->u[1], (Oid) a->u[2]);
	else if (sub == 12)
		sift_budget_check((Size) a->u[1], (int) a->i[0], (const char *) p0, (const char *) p1, (const char *) p2);
	else if (sub == 13)
		sift_stat_add((SiftStat) a->u[1], a->i[0]);
	else
		a->u[0] = sub == 5 ? (uint64) sift_rel_unique_bound((PlannerInfo *) p0, (RelOptInfo *) p1) : sub == 6 ? (uint64) sift_collate_is_c((Oid) a->u[1]) : sub == 7 ? (uint64) sift_ctype_is_c((Oid) a->u[1]) : sub == 10 ? (uint64) sift_att_notnull_validated((Oid) a->u[1], (AttrNumber) a->i[0]) : sub == 14 ? (uint64) sift_relid_is_sift_table((Oid) a->u[1]) : sub == 15 ? (uint64) IsParallelWorker() : (uint64) sift_merge_outer_presorted((const MergePath *) p0);
}

void
sift_ap_b_op(uint32 op, SiftApArgs *a)
{
	if (op <= 102)
		ap_b_cat_type_op(op, a);
	else if (op <= 104)
		ap_b_rel_sys(op, a);
	else if (op <= 106)
		ap_b_stats_datum(op, a);
	else if (op <= 108)
		ap_b_arr_num_range(op, a);
	else if (op == 109)
		ap_b_jsonb_jp(a);
	else if (op == 110)
		ap_b_compat_op(a);
}
