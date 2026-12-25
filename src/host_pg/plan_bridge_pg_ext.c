/*
 * host_pg/plan_bridge_pg_ext.c - Flat SIFT_HOST_TRY PG syscache, stats, datum,
 * explain_why/refusal, scope-memo, and Sift-call leaf primitives for Rust
 * `flip6_planner::pb`.
 */
/* check-memory: allow-allocs planner leaf primitives follow query AST nodes, not table rows */
#include "postgres.h"

#include <math.h>

#include "access/htup_details.h"
#include "access/table.h"
#include "catalog/index.h"
#include "catalog/namespace.h"
#include "catalog/pg_aggregate.h"
#include "catalog/pg_index.h"
#include "catalog/pg_inherits.h"
#include "catalog/pg_statistic.h"
#include "catalog/pg_type_d.h"
#include "commands/defrem.h"
#include "commands/prepare.h"
#include "funcapi.h"
#include "nodes/makefuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/cost.h"
#include "optimizer/optimizer.h"
#include "optimizer/pathnode.h"
#include "optimizer/paths.h"
#include "optimizer/plancat.h"
#include "parser/parse_coerce.h"
#include "parser/parse_collate.h"
#include "parser/parse_expr.h"
#include "parser/parse_oper.h"
#include "parser/parsetree.h"
#include "tcop/tcopprot.h"
#include "utils/array.h"
#include "utils/builtins.h"
#include "utils/date.h"
#include "utils/fmgroids.h"
#include "utils/fmgrprotos.h"
#include "utils/guc.h"
#include "utils/lsyscache.h"
#include "utils/memutils.h"
#include "utils/selfuncs.h"
#include "utils/syscache.h"
#include "utils/timestamp.h"

#include "agg/acc.h"
#include "agg/agg.h"
#include "agg/argext/sql.h"
#include "agg/col_scan.h"
#include "agg/cost/card.h"
#include "agg/cost/card_est.h"
#include "agg/cost/cost.h"
#include "agg/cost/derived_preagg.h"
#include "agg/distinct/distinct.h"
#include "agg/expr/pg.h"
#include "agg/fuse/keys.h"
#include "agg/ht/ht.h"
#include "agg/hybrid/int.h"
#include "agg/int_bounds.h"
#include "agg/jsonpath.h"
#include "agg/node_hash.h"
#include "agg/par/pg.h"
#include "agg/plan/host_cb.h"
#include "agg/plan/int.h"
#include "agg/plan/part.h"
#include "agg/plan/qual.h"
#include "agg/plan/shared_reduce_int.h"
#include "agg/plan_id.h"
#include "agg/qual/bqual.h"
#include "agg/refuse/int.h"
#include "agg/safety.h"
#include "agg/scope/route.h"
#include "agg/scope/scope.h"
#include "agg/sip_scan.h"
#include "agg/source_rel.h"
#include "agg/stats.h"
#include "agg/text_qual.h"
#include "agg/unique_key.h"
#include "bm25/planner/int.h"
#include "col/am.h"
#include "col/am/preds.h"
#include "col/scope/memo.h"
#include "col/scope/scope.h"
#include "core/cachebudget.h"
#include "core/catalog.h"
#include "core/catmemo.h"
#include "core/compat.h"
#include "core/compat_plan.h"
#include "core/float4.h"
#include "core/int_key.h"
#include "core/ring.h"
#include "core/sql/api.h"
#include "core/store/ops.h"
#include "core/visibility/visibility.h"
#include "host_pg/plan_bridge.h"
#include "table/dispatch.h"

typedef struct SiftPbLeafArgs
{
	void	   *p[8];
	uint64		u[8];
	int64		i[4];
	double		d[6];
} SiftPbLeafArgs;

typedef struct DateShiftCx
{
	AggPlan    *p;
	bool		(*has_var) (const AggPlan *, const Expr *);
	void		(*add_var) (AggPlan *, Expr *);
} DateShiftCx;

struct SiftFilterReg
{
	SiftRsOwned *own;
	SiftRsFilterReg *rs;
};

extern SiftStatus sift_rs_pb_cb(uint32 cb, SiftPbLeafArgs *a, SiftErrBuf *err);
extern void sift_pb_forget_cx_cb(void *arg);
extern void sift_pb_forget_arms_xact(XactEvent ev, void *arg);
extern void sift_pb_forget_arms_subxact(SubXactEvent ev, SubTransactionId s, SubTransactionId p, void *arg);
extern void sift_pb_assign_notice(bool v, void *e);
extern void sift_pb_assign_count(bool v, void *e);
extern List *sift_plan_extra_children(const Plan *p);
extern void sift_shared_reduce_build_ext(uint64 a, uint64 b, uint64 c, int d, const uint64 *u, int nu, const int32 *i, int ni, uint64 *o);
extern void sift_pb_leaf_op_ext(uint32 op, SiftPbLeafArgs *a);
extern void sift_pb_leaf_op_sift(uint32 op, SiftPbLeafArgs *a);
extern void sift_pb_leaf_op_cte(uint32 op, SiftPbLeafArgs *a);
extern void sift_pb_leaf_op_jstar(uint32 op, SiftPbLeafArgs *a);
extern void sift_pb_leaf_op_scope(uint32 op, SiftPbLeafArgs *a);

SIFT_PT_EXT_CB(pb_date_shift_ext_cb)
{
	SiftPbLeafArgs _a = {.p = {ctx, (void *) in_u64, (void *) in_i32, NULL, out}, .u = {op, a, b, c}, .i = {d, n_u64, n_i32}};

	SIFT_RS_CALL(NULL, sift_rs_pb_cb(6, &_a, &_sift_eb));
}

static struct
{
	SiftScopeMemoSlot memo;
	Oid			index;
	char	   *text;
	SiftScopeSpecs *specs;
}			specs_memo[8];
static SiftRing specs_memo_ring;
static SiftScopeMemoRing specs_ring = SIFT_SCOPE_MEMO_RING(specs_memo);
static const SiftCacheKind specs_kind = SIFT_SCOPE_MEMO_KIND("col_scope_specs", &specs_ring);
static bool specs_reg;

static struct LegsMemo
{
	SiftScopeMemoSlot memo;
	Oid			index;
	int			scope;
	uint64		gen;
	int			n;
	SiftScopeLeg legs[2];
}			legs_memo[4];
static SiftCatMemo legs_memo_ring;
static SiftScopeMemoRing legs_ring = SIFT_SCOPE_MEMO_RING(legs_memo);
static const SiftCacheKind legs_kind = SIFT_SCOPE_MEMO_KIND("col_scope_legs", &legs_ring);
static bool legs_reg;

static const Oid why_t51[] = {TEXTOID, BOOLOID, TEXTOID, TEXTOID, FLOAT8OID, FLOAT8OID};
static const Oid why_t60[] = {TEXTOID, BOOLOID, TEXTOID, TEXTOID, TEXTOID, FLOAT8OID, FLOAT8OID};
static const Oid why_t[] = {TEXTOID, BOOLOID, TEXTOID, TEXTOID, TEXTOID, FLOAT8OID, FLOAT8OID, TEXTOID};
static AttStatsSlot pb_mcv_slot;
static SiftAggCol pb_ds_bc, pb_ds_sc;

static bool
pb_stat_nan(HeapTuple tp, int kind, Oid ty)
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

static void
op_syscache(SiftPbLeafArgs *a)
{
	HeapTuple	tp = NULL;
	Oid			oid = (Oid) a->u[1];
	int			att = (int) a->i[0];

	if (a->u[0] == 7)
	{
		tp = SearchSysCache1(AGGFNOID, ObjectIdGetDatum(oid));
		SIFT_INVARIANT(HeapTupleIsValid(tp), "cache lookup failed for aggregate %u", oid);
		Form_pg_aggregate ag = (Form_pg_aggregate) GETSTRUCT(tp);
		QualCost	qc = {0, 0};

		add_function_cost(a->p[0], ag->aggtransfn, NULL, &qc);
		*a = (SiftPbLeafArgs) {.u = {ag->aggtranstype == INTERNALOID && ag->aggtransspace <= 0}, .d = {qc.per_tuple}};
	}
	else if (a->u[0] == 0)
	{
		tp = SearchSysCache1(RELOID, ObjectIdGetDatum(oid));
		*a = HeapTupleIsValid(tp) ? (SiftPbLeafArgs) {.u = {1, ((Form_pg_class) GETSTRUCT(tp))->relam, ((Form_pg_class) GETSTRUCT(tp))->reltablespace}, .d = {(double) ((Form_pg_class) GETSTRUCT(tp))->relpages, (double) ((Form_pg_class) GETSTRUCT(tp))->reltuples}} : (SiftPbLeafArgs) {0};
	}
	else if (a->u[0] == 1)
	{
		tp = SearchSysCache1(INDEXRELID, ObjectIdGetDatum(oid));
		if (HeapTupleIsValid(tp))
		{
			Form_pg_index idx = (Form_pg_index) GETSTRUCT(tp);

			a->u[0] = idx->indisunique && idx->indimmediate && idx->indnkeyatts > 0 && att == idx->indnkeyatts && heap_attisnull(tp, Anum_pg_index_indpred, NULL);
		}
		else
			a->u[0] = 0;
	}
	else if (a->u[0] == 2)
	{
		tp = SearchSysCache2(ATTNUM, ObjectIdGetDatum(oid), Int16GetDatum(att));
		a->u[0] = HeapTupleIsValid(tp) && ((Form_pg_attribute) GETSTRUCT(tp))->attnotnull && sift_att_notnull_validated(oid, (AttrNumber) att);
	}
	else if (a->u[0] == 3)
	{
		tp = SearchSysCache1(INDEXRELID, ObjectIdGetDatum(oid));
		a->u[0] = HeapTupleIsValid(tp) && ((Form_pg_index) GETSTRUCT(tp))->indisunique && ((Form_pg_index) GETSTRUCT(tp))->indisvalid && ((Form_pg_index) GETSTRUCT(tp))->indnkeyatts == 1 && ((Form_pg_index) GETSTRUCT(tp))->indkey.values[0] == att && heap_attisnull(tp, Anum_pg_index_indpred, NULL) && heap_attisnull(tp, Anum_pg_index_indexprs, NULL);
	}
	else if (a->u[0] == 4 || a->u[0] == 5)
	{
		Oid			tbl = a->u[0] == 5 ? IndexGetRelation(((const IndexOptInfo *) a->p[0])->indexoid, false) : a->u[2] ? oid : InvalidOid;
		AttrNumber	ca = a->u[0] == 5 ? (att >= 0 && att < ((const IndexOptInfo *) a->p[0])->ncolumns && type_is_array(exprType((Node *) ((TargetEntry *) list_nth(((const IndexOptInfo *) a->p[0])->indextlist, att))->expr)) ? ((const IndexOptInfo *) a->p[0])->indexkeys[att] : 0) : (AttrNumber) att;

		if (a->u[0] == 4 && !a->u[2] && HeapTupleIsValid(tp = SearchSysCache1(INDEXRELID, ObjectIdGetDatum(oid))))
		{
			tbl = ((Form_pg_index) GETSTRUCT(tp))->indrelid;
			ca = att >= 1 && att <= ((Form_pg_index) GETSTRUCT(tp))->indnatts ? ((Form_pg_index) GETSTRUCT(tp))->indkey.values[att - 1] : 0;
			ReleaseSysCache(tp);
		}
		tp = OidIsValid(tbl) && ca > 0 ? SearchSysCache3(STATRELATTINH, ObjectIdGetDatum(tbl), Int16GetDatum(ca), BoolGetDatum(false)) : NULL;
		*a = HeapTupleIsValid(tp) ? (SiftPbLeafArgs) {.u = {1}, .d = {(double) ((Form_pg_statistic) GETSTRUCT(tp))->stadistinct, (double) ((Form_pg_statistic) GETSTRUCT(tp))->stawidth}} : (SiftPbLeafArgs) {0};
	}
	else
	{
		tp = SearchSysCache3(STATRELATTINH, ObjectIdGetDatum(oid), Int16GetDatum(att), BoolGetDatum(false));
		a->u[0] = HeapTupleIsValid(tp) && (pb_stat_nan(tp, STATISTIC_KIND_MCV, (Oid) a->u[2]) || pb_stat_nan(tp, STATISTIC_KIND_HISTOGRAM, (Oid) a->u[2]));
	}
	if (HeapTupleIsValid(tp))
		ReleaseSysCache(tp);
}

static void
op_stats_datum(uint32 op, SiftPbLeafArgs *a)
{
	if (op == 1005)
	{
		VariableStatData vd;
		bool		isdef = true;
		double		nd = 0.0;

		if (a->u[0] == 0)
		{
			const OpExpr *oe = a->p[1];
			Node	   *ot = NULL;
			bool		ol = false, hit = false;
			AttStatsSlot sl;

			if (get_restriction_variable(a->p[0], oe->args, (int) a->u[1], &vd, &ot, &ol) && HeapTupleIsValid(vd.statsTuple) && IsA(ot, Const) && !((Const *) ot)->constisnull && get_attstatsslot(&sl, vd.statsTuple, STATISTIC_KIND_MCV, InvalidOid, ATTSTATSSLOT_VALUES))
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
		else if (a->u[0] == 1)
		{
			Node	   *ot = NULL;
			bool		ol = false, got = get_restriction_variable(a->p[0], a->p[1], 0, &vd, &ot, &ol);

			*a = (SiftPbLeafArgs) {.u = {got, got && HeapTupleIsValid(vd.statsTuple)}};
			if (got)
				ReleaseVariableStats(vd);
		}
		else if (a->u[0] == 2 || a->u[0] == 3)
		{
			Var			v = {.xpr.type = T_Var, .varno = (Index) a->u[1], .varattno = (AttrNumber) a->i[0]};

			examine_variable(a->p[0], a->u[0] == 2 ? (Node *) &v : a->p[1], 0, &vd);
			nd = get_variable_numdistinct(&vd, &isdef);
			ReleaseVariableStats(vd);
			*a = (SiftPbLeafArgs) {.u = {isdef}, .d = {nd}};
		}
		else if (a->u[0] == 4)
		{
			const Var  *v = a->p[1];
			int64		lo = PG_INT64_MAX, hi = PG_INT64_MIN;
			int			ks[2] = {STATISTIC_KIND_MCV, STATISTIC_KIND_HISTOGRAM};

			examine_variable(a->p[0], a->p[1], 0, &vd);
			nd = get_variable_numdistinct(&vd, &isdef);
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
			*a = (SiftPbLeafArgs) {.u = {lo <= hi, isdef}, .i = {lo, hi}, .d = {nd}};
		}
		else if (a->u[0] == 5)
		{
			AttStatsSlot sl;
			double		cor = 0.0;

			examine_variable(a->p[0], a->p[1], 0, &vd);
			if (HeapTupleIsValid(vd.statsTuple) && get_attstatsslot(&sl, vd.statsTuple, STATISTIC_KIND_CORRELATION, InvalidOid, ATTSTATSSLOT_NUMBERS))
			{
				cor = sl.nnumbers > 0 ? fabs(sl.numbers[0]) : 0.0;
				free_attstatsslot(&sl);
			}
			ReleaseVariableStats(vd);
			a->d[0] = cor;
		}
		else if (a->u[0] == 6)
		{
			Var			v = {.xpr.type = T_Var, .varno = ((const RelOptInfo *) a->p[1])->relid, .varattno = (AttrNumber) a->i[0]};

			examine_variable(a->p[0], (Node *) &v, 0, &vd);
			if (!HeapTupleIsValid(vd.statsTuple))
				a->u[0] = 0;
			else
			{
				nd = get_variable_numdistinct(&vd, &isdef);
				double		nf = ((Form_pg_statistic) GETSTRUCT(vd.statsTuple))->stanullfrac;
				bool		got = get_attstatsslot(&pb_mcv_slot, vd.statsTuple, STATISTIC_KIND_MCV, InvalidOid, ATTSTATSSLOT_NUMBERS);

				*a = (SiftPbLeafArgs) {.p = {got ? pb_mcv_slot.numbers : NULL, got ? &pb_mcv_slot : NULL}, .u = {1}, .i = {got ? pb_mcv_slot.nnumbers : 0}, .d = {nd, nf}};
			}
			ReleaseVariableStats(vd);
		}
		else if (a->p[0])
			free_attstatsslot(a->p[0]);
		return;
	}
	const Const *c = a->p[0];

	if (a->u[0] == 0)
	{
		text	   *t = DatumGetTextPP(c->constvalue);
		uint32		ln = (uint32) VARSIZE_ANY_EXHDR(t);

		a->p[0] = memcpy(palloc(Max(ln, 1)), VARDATA_ANY(t), ln);
		a->u[0] = ln;
	}
	else if (a->u[0] == 1 || a->u[0] == 4)
	{
		double		v = DatumGetFloat8(DirectFunctionCall1(numeric_float8_no_overflow, c->constvalue));

		*a = (SiftPbLeafArgs) {.u = {isfinite(v)}, .d = {v}};
	}
	else if (a->u[0] == 3)
	{
		ArrayType  *ar = DatumGetArrayTypeP(c->constvalue);

		a->u[0] = (uint64) Max(ArrayGetNItems(ARR_NDIM(ar), ARR_DIMS(ar)), 0);
	}
	else if (a->u[0] == 5)
		a->p[0] = TextDatumGetCString(c->constvalue);
	else if (a->u[0] == 6)
	{
		const Const *o = a->p[1];

		*a = (!c->constisnull && !o->constisnull && c->consttype == INTERVALOID && (o->consttype == TIMESTAMPOID || o->consttype == TIMESTAMPTZOID)) ? (SiftPbLeafArgs) {.u = {1}, .i = {DatumGetIntervalP(c->constvalue)->month, DatumGetIntervalP(c->constvalue)->day, DatumGetIntervalP(c->constvalue)->time, DatumGetTimestamp(o->constvalue)}} : (SiftPbLeafArgs) {0};
	}
	else
	{
		const Const *ac = a->u[0] == 7 ? a->p[1] : c;
		ArrayType  *ar = ac->constisnull ? NULL : DatumGetArrayTypeP(ac->constvalue);
		Oid			et = ar ? ARR_ELEMTYPE(ar) : InvalidOid;
		int16		ln;
		bool		bv, *nl;
		char		al;
		Datum	   *el;
		int			n, on = (int) (a->u[0] == 7 ? a->u[1] : 0);

		if (!ar || (a->u[0] == 7 && et != exprType(a->p[0]) && !sift_int_pair(exprType(a->p[0]), et)) || (et != INT2OID && et != INT4OID && et != INT8OID && et != DATEOID && et != TIMESTAMPOID && et != TIMESTAMPTZOID))
		{
			a->u[0] = 0;
			return;
		}
		get_typlenbyvalalign(et, &ln, &bv, &al);
		deconstruct_array(ar, et, ln, bv, al, &el, &nl, &n);
		uint64	   *buf = a->u[0] == 7 ? NULL : palloc(Max(n, 1) * sizeof(uint64));

		for (int i = 0; i < n; i++)
		{
			if (nl[i])
				continue;
			int64		v = et == INT2OID ? DatumGetInt16(el[i]) : (et == INT4OID || et == DATEOID) ? DatumGetInt32(el[i]) : DatumGetInt64(el[i]);

			if (a->u[0] == 7)
			{
				if (on >= SIFT_FUSE_MAX_SPANS)
				{
					a->u[0] = 0;
					return;
				}
				((int64 *) a->p[2])[on] = v;
				((int64 *) a->p[3])[on++] = v + 1;
			}
			else
				buf[on++] = (uint64) v;
		}
		*a = (SiftPbLeafArgs) {.p = {buf}, .u = {1, (uint64) on}};
	}
}

static void
op_misc_pg(uint32 op, SiftPbLeafArgs *a)
{
	if (op == 1006)
	{
		if (a->u[0] == 0 || a->u[0] == 2)
		{
			Relation	r = table_open((Oid) a->u[1], AccessShareLock);
			bool		ok = a->u[0] == 0 || (a->i[0] > 0 && a->i[0] <= RelationGetDescr(r)->natts && TupleDescAttr(RelationGetDescr(r), a->i[0] - 1)->attnotnull && sift_att_notnull_validated((Oid) a->u[1], (AttrNumber) a->i[0]));

			*a = (SiftPbLeafArgs) {.p = {r, ok ? RelationGetIndexList(r) : NIL}, .u = {a->u[0] == 0 ? r->rd_rel->relam : (uint64) ok}};
		}
		else
		{
			if (a->u[0] == 3)
				list_free(a->p[1]);
			table_close(a->p[0], AccessShareLock);
		}
	}
	else if (op == 1011)
	{
		if (a->u[0] == 0)
			a->u[0] = rel_secured(a->p[0], a->p[1]);
		else if (a->u[0] == 1)
			a->u[0] = score_exprs(a->p[0], a->p[1]) != NIL;
		else if (a->u[0] == 2)
			a->i[0] = compute_parallel_worker(a->p[0], -1, Max(((IndexOptInfo *) a->p[1])->pages, ((RelOptInfo *) a->p[0])->pages), (int) a->i[0]);
		else
		{
			CustomPath *par = makeNode(CustomPath);

			*par = *(const CustomPath *) a->p[1];
			par->path.parallel_aware = par->path.parallel_safe = true;
			par->path.parallel_workers = (int) a->i[0];
			par->path.rows = a->d[0];
			par->path.startup_cost = a->d[1];
			par->path.total_cost = a->d[2];
			add_partial_path(a->p[0], (Path *) par);
		}
	}
	else if (op == 1015)
	{
		if (a->u[0] == 0)
		{
			Oid			on = OpernameGetOprid(list_make1(makeString("+")), DATEOID, INT4OID);
			OpExpr	   *oe = (OpExpr *) make_opclause(on, DATEOID, false, a->p[0], a->p[1], InvalidOid, InvalidOid);

			oe->opfuncid = get_opcode(on);
			a->p[0] = oe;
		}
		else if (a->u[0] == 1)
		{
			AggPlan    *p = ((DateShiftCx *) a->p[0])->p;
			uint64	   *o = a->p[4];

			o[0] = (uint64) (uintptr_t) p->root->parse;
			o[1] = (uint64) (uintptr_t) (p->rel ? p->rel->baserestrictinfo : NIL);
			o[2] = (uint64) (uintptr_t) (p->out && p->out->reltarget ? p->out->reltarget->exprs : NIL);
			o[3] = p->root->parent_root != NULL;
		}
		else if (a->u[0] == 2)
			*(uint64 *) a->p[4] = agg_date_in_range((Node *) (uintptr_t) a->u[1], ((const int32 *) a->p[2])[0], ((const int32 *) a->p[2])[1], false, (Node *) (uintptr_t) a->u[2], (List *) (uintptr_t) a->u[3]);
		else if (a->u[0] == 3)
			*(uint64 *) a->p[4] = (uint64) (uintptr_t) agg_append_and_quals((List *) (uintptr_t) a->u[1], (Node *) (uintptr_t) a->u[2]);
		else if (a->u[0] == 4)
		{
			DateShiftCx *cx = a->p[0];
			bool		ok = sift_agg_read_of(cx->p, a->p[1], false, &pb_ds_bc) && pb_ds_bc.derive == 0 && pb_ds_bc.typid == DATEOID && (!a->p[2] || sift_agg_read_of(cx->p, a->p[2], false, &pb_ds_sc));

			*a = ok ? (SiftPbLeafArgs) {.p = {&cx->p->spec, &pb_ds_bc, a->p[2] ? &pb_ds_sc : NULL}, .u = {1, (uint64) cx->has_var(cx->p, a->p[1]) | ((uint64) (a->p[2] && cx->has_var(cx->p, a->p[2])) << 1)}} : (SiftPbLeafArgs) {0};
		}
		else if (a->u[0] == 5)
		{
			if (a->u[1] & 1)
				((DateShiftCx *) a->p[0])->add_var(((DateShiftCx *) a->p[0])->p, a->p[1]);
			if (a->u[1] & 2)
				((DateShiftCx *) a->p[0])->add_var(((DateShiftCx *) a->p[0])->p, a->p[2]);
		}
		else
		{
			DateShiftCx cx = {.p = a->p[0], .has_var = a->p[3], .add_var = a->p[4]};

			a->u[0] = sift_pt_run(8, &cx, pb_date_shift_ext_cb, SIFT_U64S(SIFT_U64(a->p[1]), SIFT_U64(a->p[2]))) != 0;
		}
	}
	else if (op == 1016)
		sift_shared_reduce_build_ext(a->u[1], a->u[2], a->u[3], (int) a->i[0], a->p[1], (int) a->i[1], a->p[2], (int) a->i[2], a->p[4]);
	else if (op == 1017)
	{
		SiftFilterReg *r = MemoryContextAllocZero(a->p[0], sizeof(*r));

		r->rs = a->p[1];
		r->own = sift_rs_own(a->p[0], a->p[1], (void (*) (void *)) a->p[2]);
		a->p[0] = r;
	}
	else if (op == 1018)
		((const SiftCardStatsView *) a->p[0])->ensure_col(a->p[0], (uint32) a->u[0]);
	else if (op == 1019)
	{
		sift_xact_callback(sift_pb_forget_arms_xact, NULL);
		sift_subxact_callback(sift_pb_forget_arms_subxact, NULL);
		DefineCustomBoolVariable("sift.explain_refusals", "Reports as a notice why a query kept the normal plan instead of Custom Scan (SiftAgg): the first reason each candidate path gave up for.", NULL, &sift_refuse_notice, false, PGC_USERSET, 0, NULL, sift_pb_assign_notice, NULL);
		DefineCustomBoolVariable("sift.count_refusals", "Counts in sift.stats() why queries kept the normal plan (refused.<slug>, limit.<id>), without the notice of sift.explain_refusals.", NULL, &sift_refuse_count, false, PGC_SUSET, 0, NULL, sift_pb_assign_count, NULL);
	}
	else if (op == 1020)
	{
		const PlannedStmt *ps = a->p[0];
		Oid			rid = (Oid) a->u[1];
		Index		sri = (Index) a->u[0];
		PlannerGlobal glob = {.type = T_PlannerGlobal};
		Query		parse = {.type = T_Query, .rtable = ps->rtable};
		PlannerInfo pr = {.type = T_PlannerInfo, .glob = &glob, .parse = &parse, .simple_rel_array_size = (int) sri + 1};
		HeapTuple	tp = SearchSysCache1(RELOID, ObjectIdGetDatum(rid));
		Form_pg_class rd = HeapTupleIsValid(tp) ? (Form_pg_class) GETSTRUCT(tp) : NULL;
		double		rt = rd ? Max((double) rd->reltuples, 0.0) : 0.0;
		RelOptInfo	ro = {.type = T_RelOptInfo, .reloptkind = RELOPT_BASEREL, .relid = sri, .relids = bms_make_singleton((int) sri), .rtekind = RTE_RELATION, .tuples = rt, .rows = rt, .pages = (BlockNumber) Max(rd ? rd->relpages : 1, 1)};
		RangeTblEntry **rtes = palloc0(sizeof(*rtes) * pr.simple_rel_array_size);
		RelOptInfo **rels = palloc0(sizeof(*rels) * pr.simple_rel_array_size);

		if (HeapTupleIsValid(tp))
			ReleaseSysCache(tp);
		rtes[sri] = rt_fetch(sri, ps->rtable);
		rels[sri] = &ro;
		pr.simple_rte_array = rtes;
		pr.simple_rel_array = rels;
		a->d[0] = rd ? clauselist_selectivity(&pr, a->p[1], (int) sri, JOIN_INNER, NULL) : 1.0;
		a->d[1] = rt;
		bms_free(ro.relids);
		pfree(rels);
		pfree(rtes);
	}
}

static void
op_plan_refuse(uint32 op, SiftPbLeafArgs *a)
{
	if (op == 1008)
	{
		if (a->u[0] == 0)
		{
			int			nest = NewGUCNestLevel();
			PlannedStmt *ag = NULL;

			PG_TRY();
			{
				(void) set_config_option("enable_seqscan", "off", PGC_USERSET, PGC_S_SESSION, GUC_ACTION_SAVE, true, 0, false);
				foreach_ptr(PlannedStmt, p2, pg_plan_queries(pg_analyze_and_rewrite_fixedparams(copyObject(a->p[0]), a->p[1], a->p[2], (int) a->i[0], NULL), a->p[1], CURSOR_OPT_PARALLEL_OK, a->p[3]))
					if (p2->commandType == CMD_SELECT)
						ag = p2;
			}
			PG_FINALLY();
			{
				AtEOXact_GUC(false, nest);
			}
			PG_END_TRY();
			a->p[0] = ag;
		}
		else if (a->u[0] == 1)
		{
			FunctionCallInfo fcinfo = a->p[0];
			ReturnSetInfo *rsi = (ReturnSetInfo *) fcinfo->resultinfo;
			char	   *sql = text_to_cstring(PG_GETARG_TEXT_PP(0));
			List	   *ts = pg_parse_query(sql);
			RawStmt    *raw = list_length(ts) == 1 ? linitial_node(RawStmt, ts) : NULL;

			if (!raw || !(IsA(raw->stmt, SelectStmt) || IsA(raw->stmt, ExecuteStmt)))
				ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("sift.explain_why takes one SELECT statement or the EXECUTE of a prepared one"), errhint("Pass the text of a single SELECT, without a second statement; the SELECT of an INSERT, CREATE TABLE AS or a DELETE is explained by itself.")));
			InitMaterializedSRF(fcinfo, 0);
			int			na = rsi->setDesc->natts;

			sift_api_check_desc(rsi->setDesc, na == 6 ? why_t51 : na == 7 ? why_t60 : why_t, na == 6 ? 6 : na == 7 ? 7 : 8, na == 6 ? 6 : na == 7 ? 7 : 8);
			*a = (SiftPbLeafArgs) {.p = {raw, sql, raw->stmt, rsi->setResult, rsi->setDesc, CurrentMemoryContext}};
		}
		else if (a->u[0] == 2)
		{
			const ExecuteStmt *es = a->p[0];
			PreparedStatement *en = FetchPreparedStatement(es->name, true);
			CachedPlanSource *ps = en->plansource;
			ParseState *pst = make_parsestate(NULL);
			EState	   *est = CreateExecutorState();
			ParamListInfo pm = makeParamList(ps->num_params);
			int			nest, i = 0;
			CachedPlan *cp;

			if (ps->commandTag != CMDTAG_SELECT)
				ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("sift.explain_why takes the EXECUTE of a prepared SELECT"), errhint("The prepared statement \"%s\" is not a SELECT.", es->name)));
			pst->p_sourcetext = a->p[1];
			if (ps->num_params > 0 || es->params != NIL)
			{
				List	   *ex = copyObject(es->params);

				if (list_length(ex) != ps->num_params)
					ereport(ERROR, (errcode(ERRCODE_SYNTAX_ERROR), errmsg("wrong number of parameters for prepared statement \"%s\"", en->stmt_name), errdetail("Expected %d parameters but got %d.", ps->num_params, list_length(ex))));
				foreach_ptr(Node, nd, ex)
				{
					Node	   *e = transformExpr(pst, nd, EXPR_KIND_EXECUTE_PARAMETER);
					Oid			gt = exprType(e);
					bool		nl = false;

					e = coerce_to_target_type(pst, e, gt, ps->param_types[i], -1, COERCION_ASSIGNMENT, COERCE_IMPLICIT_CAST, -1);
					if (!e)
						ereport(ERROR, (errcode(ERRCODE_DATATYPE_MISMATCH), errmsg("parameter $%d of type %s cannot be coerced to the expected type %s", i + 1, format_type_be(gt), format_type_be(ps->param_types[i])), parser_errposition(pst, exprLocation(nd))));
					assign_expr_collations(pst, e);
					pm->params[i] = (ParamExternData) {.value = ExecEvalExprSwitchContext(ExecPrepareExpr((Expr *) e, est), GetPerTupleExprContext(est), &nl), .isnull = nl, .pflags = PARAM_FLAG_CONST, .ptype = ps->param_types[i]};
					i++;
				}
			}
			nest = NewGUCNestLevel();
			PG_TRY();
			{
				(void) set_config_option("plan_cache_mode", "force_custom_plan", PGC_USERSET, PGC_S_SESSION, GUC_ACTION_SAVE, true, 0, false);
				sift_explain_refusals = true;
				cp = GetCachedPlan(ps, pm, CurrentResourceOwner, NULL);
			}
			PG_FINALLY();
			{
				AtEOXact_GUC(false, nest);
			}
			PG_END_TRY();
			*a = (SiftPbLeafArgs) {.p = {ps->raw_parse_tree, (void *) ps->query_string, cp->stmt_list, ps->param_types, pm, cp, est}, .i = {ps->num_params}};
		}
		else if (a->u[0] == 3)
		{
			ReleaseCachedPlan(a->p[0], CurrentResourceOwner);
			FreeExecutorState(a->p[1]);
		}
		else
			a->p[0] = pg_plan_queries(pg_analyze_and_rewrite_fixedparams(a->p[0], a->p[1], NULL, 0, NULL), a->p[1], CURSOR_OPT_PARALLEL_OK, NULL);
		return;
	}
	switch (a->u[0])
	{
		case 0:
			sift_xact_touch();
			if (CurrentMemoryContext != a->p[0])
			{
				MemoryContextCallback *cb = MemoryContextAlloc(CurrentMemoryContext, sizeof(*cb));

				*cb = (MemoryContextCallback) {.func = sift_pb_forget_cx_cb, .arg = CurrentMemoryContext};
				MemoryContextRegisterResetCallback(CurrentMemoryContext, cb);
			}
			a->p[0] = CurrentMemoryContext;
			return;
		case 1:
			{
				int			cc = (int) a->i[0], ic = (int) a->i[1];
				Datum		v[8] = {PointerGetDatum(cstring_to_text_with_len(a->p[2], (int) a->u[2])), BoolGetDatum(a->u[1] != 0), a->p[3] ? CStringGetTextDatum(a->p[3]) : 0, a->p[4] ? PointerGetDatum(cstring_to_text_with_len(a->p[4], (int) a->u[3])) : 0, cc > 4 && a->p[5] ? CStringGetTextDatum(a->p[5]) : 0, 0, 0, 0};
				bool		n[8] = {false, false, !a->p[3], !a->p[4], !(cc > 4 && a->p[5]), true, true, true};

				if (a->d[0] > 0.0 && isfinite(a->d[0]))
					v[cc] = Float8GetDatum(a->d[0]), n[cc] = false;
				if (a->d[1] >= 0.0)
					v[cc + 1] = Float8GetDatum(a->d[1]), n[cc + 1] = false;
				if (ic >= 0 && a->p[6])
					v[ic] = CStringGetTextDatum(a->p[6]), n[ic] = false;
				tuplestore_putvalues(a->p[0], a->p[1], v, n);
				return;
			}
		case 2:
			{
				MemoryContext old = MemoryContextSwitchTo(a->p[0]);
				SiftRefusalNote *nt = palloc0(sizeof(*nt));
				Oid			coid = (Oid) a->u[3], cam = (Oid) a->u[4];

				*nt = (SiftRefusalNote) {.arm = pnstrdup(a->p[2], (Size) a->u[1]), .slug = a->p[3], .reason = pnstrdup(a->p[4], (Size) a->u[2]), .candidate = a->p[5] ? pstrdup(a->p[5]) : NULL, .candidate_oid = coid, .cube_ordinal = (int) a->i[0], .scan_cost = a->d[0], .normal_cost = a->d[1], .coverage = a->d[2], .linked_ratio = a->d[3]};
				if (OidIsValid(coid) && get_rel_name(coid))
					nt->candidate_name = pstrdup(get_rel_name(coid));
				if (OidIsValid(cam) && get_am_name(cam))
					nt->candidate_am = pstrdup(get_am_name(cam));
				a->p[0] = lappend(a->p[1], nt);
				MemoryContextSwitchTo(old);
				return;
			}
		case 3:
			ereport(NOTICE, (errmsg("Sift aggregate candidate declined [%s] — %.*s", (const char *) a->p[0], (int) a->u[1], (const char *) a->p[1]), errdetail("arm: %.*s", (int) a->u[2], (const char *) a->p[2]), errhint("%s", (const char *) a->p[3])));
			return;
		case 4:
			sift_stats_refusal((AggRefusal) a->i[0], -1);
			return;
		case 5:
			sift_xact_touch();
			return;
		case 6:
			a->p[0] = sift_plan_extra_children(a->p[0]);
			return;
		case 7:
			a->u[0] = sift_agg_scope_planned(a->p[0]);
			return;
		case 8:
			a->u[0] = sift_agg_scope_scan_planned(a->p[0]);
			return;
		case 9:
			ExecCheckPermissions(((const PlannedStmt *) a->p[0])->rtable, ((const PlannedStmt *) a->p[0])->permInfos, true);
			a->p[0] = (void *) sift_agg_scope_placed(a->p[0]);
			return;
		case 10:
			a->u[0] = (uint64) tuplestore_tuple_count(a->p[0]);
			return;
		case 11:
			a->u[0] = sift_agg_scope_planned(a->p[0]);
			a->p[0] = (void *) sift_agg_scope_unread(a->p[0]);
			return;
		case 12:
			{
				ReturnSetInfo *rsi = (ReturnSetInfo *) ((FunctionCallInfo) a->p[0])->resultinfo;

				InitMaterializedSRF(a->p[0], 0);
				sift_api_check_desc(rsi->setDesc, (const Oid[4]) {TEXTOID, TEXTOID, TEXTOID, TEXTOID}, 3, 4);
				a->p[0] = rsi->setResult;
				a->p[1] = rsi->setDesc;
				return;
			}
		case 13:
			tuplestore_putvalues(a->p[0], a->p[1], (Datum[4]) {CStringGetTextDatum(a->p[2]), CStringGetTextDatum(a->u[1] ? "limit" : "semantic"), CStringGetTextDatum(a->p[3]), CStringGetTextDatum(a->p[4])}, (bool[4]) {false, false, false, false});
			return;
		case 14:
			*a = (SiftPbLeafArgs) {.p = {(void *) ((const SiftRefusalNote *) a->p[0])->slug}, .u = {((const SiftRefusalNote *) a->p[0])->candidate_oid}};
			return;
	}
}

static void
op_scope_memo(SiftPbLeafArgs *a)
{
	switch (a->u[0])
	{
		case 0:
			a->p[0] = palloc0(sizeof(SiftScopeSpecs));
			return;
		case 1:
			{
				SiftScopeSpecs *all = a->p[0];
				const SiftRsScopeSpecView *vw = a->p[1];
				SiftScopeSpec *sp = palloc0(sizeof(*sp));

				sp->key_name = pstrdup(vw->key_name);
				sp->fk = pstrdup(vw->fk);
				sp->rel = (SiftScopeRel) {.schema = vw->rel.schema ? pstrdup(vw->rel.schema) : NULL, .name = pstrdup(vw->rel.name), .a = pstrdup(vw->rel.a), .b = pstrdup(vw->rel.b), .index_name = vw->rel.index_name ? pstrdup(vw->rel.index_name) : NULL};
				if (vw->has_joined)
				{
					sp->joined = palloc0(sizeof(SiftScopeRel));
					*sp->joined = (SiftScopeRel) {.schema = vw->joined.schema ? pstrdup(vw->joined.schema) : NULL, .name = pstrdup(vw->joined.name), .a = pstrdup(vw->joined.a), .b = pstrdup(vw->joined.b), .index_name = vw->joined.index_name ? pstrdup(vw->joined.index_name) : NULL};
				}
				if (vw->has_via)
				{
					sp->via = palloc0(sizeof(SiftScopeRel));
					*sp->via = (SiftScopeRel) {.schema = vw->via.schema ? pstrdup(vw->via.schema) : NULL, .name = pstrdup(vw->via.name), .a = pstrdup(vw->via.a), .b = pstrdup(vw->via.b), .index_name = vw->via.index_name ? pstrdup(vw->via.index_name) : NULL};
				}
				sp->cols = a->p[2];
				sp->max_multiplicity = vw->max_multiplicity;
				sp->text = pstrdup(vw->raw_text);
				all->s[all->n++] = sp;
				return;
			}
		case 2:
			a->p[0] = (void *) sift_scope_am_pairs(a->p[0]);
			return;
		case 3:
			a->p[0] = psprintf("_scope: %s -> %s", (const char *) a->p[0], (const char *) a->p[1]);
			return;
		case 4:
			a->p[0] = (void *) sift_col_options_scope(a->p[0]);
			return;
		case 5:
			a->p[0] = (void *) sift_table_scope_option(a->p[0]);
			return;
		case 6:
			for (int i = 0; i < (int) lengthof(specs_memo); i++)
				if (specs_memo[i].memo.cx && specs_memo[i].index == (Oid) a->u[1] && strcmp(specs_memo[i].text, a->p[0]) == 0)
				{
					specs_memo[i].memo.used = sift_cache_tick();
					a->p[0] = specs_memo[i].specs;
					return;
				}
			a->p[0] = NULL;
			return;
		case 7:
			sift_scope_memo_register(&specs_reg, &specs_kind);
			a->p[0] = sift_cache_create_context_in(CurrentMemoryContext, "sift cache scope specs");
			return;
		case 8:
			{
				uint32		slot = SIFT_RING_SLOT(specs_memo_ring, lengthof(specs_memo));

				if (sift_scope_memo_publish(&specs_memo[slot].memo, a->p[0]))
				{
					specs_memo[slot].index = (Oid) a->u[1];
					specs_memo[slot].text = a->p[1];
					specs_memo[slot].specs = a->p[2];
				}
				else
				{
					specs_memo[slot].index = InvalidOid;
					specs_memo[slot].text = NULL;
					specs_memo[slot].specs = NULL;
				}
				a->u[0] = slot;
				return;
			}
		case 9:
			{
				uint64		g = sift_catmemo_begin(&legs_memo_ring);

				for (int i = 0; i < (int) lengthof(legs_memo); i++)
					if (legs_memo[i].memo.cx && legs_memo[i].gen == g && legs_memo[i].index == (Oid) a->u[1] && legs_memo[i].scope == (int) a->i[0])
					{
						legs_memo[i].memo.used = sift_cache_tick();
						memcpy(a->p[0], legs_memo[i].legs, sizeof(legs_memo[i].legs));
						*a = (SiftPbLeafArgs) {.u = {1, g}, .i = {legs_memo[i].n}};
						return;
					}
				*a = (SiftPbLeafArgs) {.u = {0, g}};
				return;
			}
		case 10:
			{
				memset(a->p[1], 0, 2 * sizeof(SiftScopeLeg));
				int			n = sift_scope_legs_find(a->p[0], (int) a->i[0], a->p[1]);

				*a = (SiftPbLeafArgs) {.u = {sift_catmemo_valid(&legs_memo_ring, a->u[1])}, .i = {n}};
				return;
			}
		case 11:
			{
				sift_scope_memo_register(&legs_reg, &legs_kind);
				uint32		slot = SIFT_CATMEMO_SLOT(legs_memo_ring, lengthof(legs_memo));
				MemoryContext cx = sift_cache_create_context_in(CurrentMemoryContext, "sift cache scope legs");
				MemoryContext old = MemoryContextSwitchTo(cx);
				SiftScopeLeg cp[2];

				memcpy(cp, a->p[0], sizeof(cp));
				for (int i = 0; i < (int) a->i[1]; i++)
				{
					cp[i].pred = copyObject(cp[i].pred);
					cp[i].via_pred = copyObject(cp[i].via_pred);
				}
				MemoryContextSwitchTo(old);
				if (sift_scope_memo_publish(&legs_memo[slot].memo, cx))
				{
					legs_memo[slot].index = (Oid) a->u[1];
					legs_memo[slot].scope = (int) a->i[0];
					legs_memo[slot].gen = a->u[2];
					legs_memo[slot].n = (int) a->i[1];
					memcpy(legs_memo[slot].legs, cp, sizeof(cp));
				}
				else
				{
					memset(legs_memo[slot].legs, 0, sizeof(legs_memo[slot].legs));
					legs_memo[slot].index = InvalidOid;
					legs_memo[slot].n = 0;
				}
				return;
			}
		case 12:
			{
				SiftScopeMemoSlot *sl = a->p[0];
				MemoryContext cx = a->p[1];

				if (sift_cache_limit_bytes() == 0 || !sift_cache_room(MemoryContextMemAllocated(cx, true)))
				{
					sift_cache_adopt_in(cx, TopTransactionContext);
					if (sl->cx)
						sift_cache_delete_context(sl->cx);
					sl->cx = NULL;
					a->u[0] = 0;
					return;
				}
				sift_cache_adopt(cx);
				if (sl->cx)
					sift_cache_delete_context(sl->cx);
				sl->cx = cx;
				sl->used = sift_cache_tick();
				if (!sift_cache_commit())
				{
					sift_cache_adopt_in(cx, TopTransactionContext);
					sl->cx = NULL;
					a->u[0] = 0;
					return;
				}
				a->u[0] = 1;
				return;
			}
		case 13:
			sift_cache_delete_context(a->p[0]);
			memset(a->p[1], 0, (Size) a->u[1]);
			return;
		case 14:
			sift_cache_register(a->p[0]);
			return;
	}
}

void
sift_pb_leaf_op_ext(uint32 op, SiftPbLeafArgs *a)
{
	if (op == 1003)
		op_syscache(a);
	else if (op == 1005 || op == 1007)
		op_stats_datum(op, a);
	else if (op == 1008 || op == 1009)
		op_plan_refuse(op, a);
	else if (op == 1010)
		op_scope_memo(a);
	else if (op == 1012 || op == 1025)
		sift_pb_leaf_op_sift(op, a);
	else if (op == 1021 || op == 1022)
		sift_pb_leaf_op_cte(op, a);
	else if (op == 1023 || op == 1024)
		sift_pb_leaf_op_jstar(op, a);
	else if (op == 1026 || op == 1027)
		sift_pb_leaf_op_scope(op, a);
	else
		op_misc_pg(op, a);
}
