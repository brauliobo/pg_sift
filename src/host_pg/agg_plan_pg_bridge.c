/*
 * host_pg/agg_plan_pg_bridge.c - Thin Sift-specific planner & plan-bridge leaves
 */
/* check-memory: allow-allocs planner allocations follow the PG planner context */
#include "postgres.h"

#include "catalog/pg_aggregate.h"
#include "catalog/pg_depend.h"
#include "commands/prepare.h"
#include "executor/nodeSubplan.h"
#include "funcapi.h"
#include "parser/parse_coerce.h"
#include "parser/parse_collate.h"
#include "parser/parse_expr.h"
#include "tcop/tcopprot.h"
#include "utils/fmgroids.h"
#include "utils/typcache.h"

#include "agg/join/shape.h"
#include "agg/expr/pg.h"
#include "agg/first/node.h"
#include "agg/par/pg.h"
#include "agg/plan/cte/int.h"
#include "agg/plan/host_cb.h"
#include "agg/plan/join.h"
#include "agg/plan/part.h"
#include "agg/refuse/int.h"
#include "agg/scope/ffi.h"
#include "agg/session.h"
#include "bm25/planner/int.h"
#include "col/scope/memo.h"
#include "core/catmemo.h"
#include "core/catname.h"
#include "core/int_key.h"
#include "host_pg/agg_plan_pg.h"
#include "host_pg/plan_bridge.h"

#define AP_C(T, x) ((const T *) (x))
#define AP_M(T, x) ((T *) (x))
#define AP_U2P(x) ((void *) (uintptr_t) (x))

extern SiftStatus sift_rs_pl_cte_call(uint16_t op, const uint64_t *a, uint32_t na, uint64_t *o, SiftErrBuf *err);
extern void sift_rs_union_ix_cache_inval_cb(void);
static bool ap_union_inval_reg = false;
static void ap_union_ix_inval_cb(Datum a pg_attribute_unused(), int cid pg_attribute_unused(), uint32 hv pg_attribute_unused()) { sift_rs_union_ix_cache_inval_cb(); }

typedef struct ApAdaptiveCx
{
	SIFT_PLANNER_SAVED;
	MemoryContext cx;
	MemoryContext caller;
	bool		(*runs_agg) (const PlannedStmt *);
} ApAdaptiveCx;

typedef struct ApUnnestMutCx
{
	AggPlan    *p;
	int			in_short;
} ApUnnestMutCx;

typedef struct ApNamedCte
{
	CteName		key;
	const CommonTableExpr *cte;
} ApNamedCte;

static uint64_t
ap_pl_cte_cb(uint16_t op, const uint64_t *a, uint32_t na, uint64_t *o)
{
	SIFT_RS_CALL(NULL, sift_rs_pl_cte_call(op, a, na, o, &_sift_eb));
	return o[0];
}

static Node *
ap_unnest_elem_mut(Node *n, ApUnnestMutCx *c)
{
	SiftAggCol	col;

	if (n == NULL)
		return NULL;
	if (!(c->in_short > 0 && agg_node_may_raise(n)) && (IsA(n, FuncExpr) || IsA(n, CoerceViaIO) || IsA(n, CaseExpr)) &&
		sift_agg_unnest_column(c->p, (const Expr *) n, &col) && col.src == SAGG_SRC_ELEM)
		return (Node *) makeVar(c->p->elem_rel->relid, (AttrNumber) (SIFT_AGG_ELEM_VATT + col.slot), col.typid, -1, exprCollation(n), 0);
	return sift_agg_short_mutator(n, (Node *(*) (Node *, void *)) ap_unnest_elem_mut, c, c->p->root, &c->in_short);
}

static int
ap_member_vatt_cb(void *arg, const Expr *e, Oid *typid)
{
	uint64_t	o[8] = {0};

	ap_pl_cte_cb(83, (const uint64_t[]) {SIFT_U64(arg), SIFT_U64(e)}, 2, o);
	if ((int32_t) o[0] != InvalidAttrNumber)
		*typid = (Oid) o[1];
	return (int) (int32_t) o[0];
}

static bool
ap_probe_once_stats_hook(PlannerInfo *r, RangeTblEntry *e, AttrNumber a, VariableStatData *v)
{
	uint64_t	o[8] = {0};

	return ap_pl_cte_cb(84, (const uint64_t[]) {SIFT_U64(r), SIFT_U64(e), (uint64_t) (int64_t) a, SIFT_U64(v)}, 4, o) != 0;
}

static bool
ap_resolve_datum_col_c(void *c, const Expr *e, bool n, SiftAggCol *o)
{
	uint64_t	out[8] = {0};

	return ap_pl_cte_cb(88, (const uint64_t[]) {SIFT_U64(c), SIFT_U64(e), n, SIFT_U64(o)}, 4, out) != 0;
}

/* op 300: Irreducible Unnest & AggPlan leaves (rest handled in Rust ap_host_d) */
static void
ap_d_unnest_plan(SiftApArgs *a)
{
	uint64		sub = a->u[0];

	if (sub == 3)
	{
		SiftAggDistinctOn d;

		*a = sift_agg_distinct_on(AP_C(Plan, a->p[0]), &d)
			? (SiftApArgs) {.p = {unconstify(AttrNumber *, d.key_att), unconstify(Oid *, d.key_eqop), unconstify(Oid *, d.key_coll)}, .u = {1}, .i = {d.nkey}}
			: (SiftApArgs) {0};
	}
	else if (sub == 7)
	{
		SiftAggRel	ar = sift_agg_plan_rel(AP_C(AggPlan, a->p[0]));

		a->i[0] = (int32) sift_agg_json_presence(&ar, AP_C(Expr, a->p[1]));
	}
	else if (sub == 11)
	{
		if (a->i[0] == 8)
		{
			AggPlan    *ap = AP_M(AggPlan, a->p[0]);
			double		in_r = a->d[2];

			a->d[0] = sift_agg_granule_rows(ap->root, ap->rel, &ap->spec, sift_agg_plan_bound_scan(ap));
			a->d[1] = sift_agg_plan_read_share(ap, in_r);
		}
		else
			*AP_M(SiftAggCol, a->p[1]) = sift_agg_xdim_key_col(AP_C(SiftAggXDim, a->p[0]), (int) a->i[1]);
	}
}

/* op 301: Irreducible pl_cte inline/struct leaves (rest handled in Rust ap_host_d) */
static uint64
ap_d_pl_cte_pred(SiftApArgs *a)
{
	void	   *p1 = a->p[0], *p2 = a->p[1], *p3 = a->p[2], *p4 = a->p[3];

	switch (a->u[0])
	{
		case 55: return sift_agg_ext_piped((const SiftAggExt *) p1);
		case 147: return SIFT_U64_PTR(sift_col_is_index((Relation) p1) ? sift_col_plan_rel((Relation) p1) : NULL);
		case 153: return ((ApAdaptiveCx *) p1)->runs_agg((const PlannedStmt *) p2);
		case 154: return ((get_relation_stats_hook_type) p1)((PlannerInfo *) p2, (RangeTblEntry *) p3, (AttrNumber) a->i[0], (VariableStatData *) p4);
		case 159: return (uint64) (uint32) (((AggPlan *) p1)->sch.leaves != NULL ? ((AggPlan *) p1)->sch.leaves->cols[((AggPlan *) p1)->sch.att_first[a->i[0]]].scale : ((AggPlan *) p1)->sch.atts[a->i[0] - 1].scale);
		case 165:
			{
				SiftAggElemRte ex;
				bool		ok = sift_agg_unnest_rte_function((const RangeTblFunction *) p1, (const Expr *) p2, &ex);

				a->u[1] = ex.fn == SAGG_E_EACH || ex.fn == SAGG_E_EACH_TEXT;
				return ok;
			}
		default: return 0;
	}
}

/* op 302: Irreducible pl_cte SiftAggRel column leaves */
static uint64
ap_d_pl_cte_cols(SiftApArgs *a)
{
	AggPlan    *p = AP_M(AggPlan, a->p[0]);
	SiftAggCol *co = AP_M(SiftAggCol, a->p[1]);
	const Expr *e = AP_C(Expr, a->p[2]);
	SiftAggRel	r = sift_agg_plan_rel(p);
	List	   *path = NIL;
	int			at = 0;
	bool		ok;
	const SiftColSchema *ls;

	r.numeric_paths = a->u[1] != 0;
	if (a->u[0] == 0 || a->u[0] == 2)
		return a->u[0] == 0 ? sift_agg_json_type_col(&r, (const Var *) e, co) : sift_agg_json_read(&r, e, co);
	if (a->u[0] == 4)
	{
		ok = sift_agg_json_map_member(&r, e, co, &path);
		a->u[1] = SIFT_U64_PTR(path);
		return ok;
	}
	if (a->u[0] == 5)
	{
		if ((ok = sift_agg_json_doc_att(&r, e, &at)))
		{
			a->u[1] = (uint64) (int64) at;
			a->u[2] = (uint64) (int64) sift_agg_unnest_group_of(&p->leaves, at, a->p[3] != NULL ? strVal((Node *) a->p[3]) : NULL);
		}
		return ok;
	}
	if (a->u[0] == 6)
	{
		ls = sift_agg_rel_leaves(&r);
		a->u[1] = ls != NULL && co->jleaf > 0 ? (uint64) ls->cols[co->jleaf - 1].store : 0;
		return ls != NULL && co->jleaf > 0 ? (uint64) (uint32) ls->cols[co->jleaf - 1].parent : (uint64) (uint32) -1;
	}
	if (a->u[0] == 7)
		return SIFT_U64_PTR(sift_agg_json_vars(&r, e, a->u[1] != 0, a->u[2] != 0, ap_member_vatt_cb, p));
	a->u[1] = co->typid;
	return (uint64) (int64) sift_agg_col_input_attno(co);
}

/* op 303: pl_cte host/CTE ScanMemo leaves */
static void
ap_d_pl_cte_host(SiftApArgs *a)
{
	uint64		sub = a->u[0];

	if (sub == 2 || sub == 3)
		{
			ApAdaptiveCx *ac = AP_M(ApAdaptiveCx, a->p[0]);
			bool		frc = sub == 2, sf = sift_agg_force;
			void	   *sv = frc ? sift_agg_arms_save() : NULL;
			PlannedStmt *volatile res = NULL;

			MemoryContextSwitchTo(ac->cx);
			if (frc)
				sift_agg_force = true;
			PG_TRY();
			{
				res = sift_hybrid_plan_base(SIFT_PLANNER_REPLAY(ac, (Query *) a->p[1]));
			}
			PG_FINALLY();
			{
				if (frc)
					sift_agg_force = sf;
				MemoryContextSwitchTo(ac->caller);
			}
			PG_END_TRY();
			if (frc)
				sift_agg_arms_restore(sv, NULL, 0, res->planTree->total_cost, ((const PlannedStmt *) a->p[2])->planTree->total_cost);
			a->p[0] = res;
		}
		else if (sub == 4)
		{
			ApAdaptiveCx *ac = AP_M(ApAdaptiveCx, a->p[0]);

			a->p[0] = ac->cx;
			a->p[1] = ac->caller;
		}
		else if (sub == 6)
		{
			ScanMemo   *m = AP_M(ScanMemo, a->p[0]);

			if (a->u[1] == 0 && m->ctes == NULL)
			{
				m->ctes = sift_cte_scan_memo_table("sift CTE dependencies", sizeof(CteKey), sizeof(CteRead));
				m->names = sift_cte_scan_memo_table("sift CTE names", sizeof(CteName), sizeof(ApNamedCte));
			}
			else if (a->u[1] == 2)
			{
				CteKey		k = {AP_C(Query, a->p[1]), AP_C(CommonTableExpr, a->p[2])};
				bool		ex;
				CteRead    *rd = hash_search(m->ctes, &k, HASH_ENTER, &ex);

				if (!ex)
					*rd = (CteRead) {.key = k, .copies = 1};
				a->u[0] = ex;
				a->p[0] = rd;
			}
		}
		else if (sub == 8)
			((ScanWalk *) a->p[0])->mark_cte((Query *) a->p[1], (CommonTableExpr *) a->p[2], (CteRead *) a->p[3], ((ScanWalk *) a->p[0])->rewrite);
		else if (sub == 9)
		{
			a->p[0] = (void *) get_relation_stats_hook;
			get_relation_stats_hook = a->u[1] != 0 ? ap_probe_once_stats_hook : (get_relation_stats_hook_type) a->p[1];
		}
		else if (sub == 13)
			*AP_M(SiftAggCol, a->p[1]) = sift_agg_member_col(&AP_M(AggPlan, a->p[0])->spec, (AttrNumber) a->i[0]);
		else if (sub == 15)
			a->p[0] = (void *) ap_resolve_datum_col_c;
		else if (sub == 16)
		{
			ApUnnestMutCx uc = {AP_M(AggPlan, a->p[0]), 0};

			a->p[0] = ap_unnest_elem_mut(AP_M(Node, a->p[1]), &uc);
		}
		else if (sub == 18)
		{
			if (a->u[1] == 2)
			{
				SiftStoreAtt *dst = AP_M(SiftStoreAtt, a->p[1]);

				dst[a->i[0]] = AP_C(SiftStoreAtt, a->p[2])[a->i[1]];
				dst[a->i[0]].attno = (AttrNumber) (a->i[0] + 1);
			}
#ifdef SIFT_TESTING
			else if (a->u[1] == 4 && sift_test_col_rel_inval)
				RelationCacheInvalidateEntry((Oid) a->u[2]);
			else if (a->u[1] == 5)
				sift_col_test_inval((Relation) a->p[1]);
#endif
		}
}

/* op 304: Scope-specific PG/Sift catalog & ScopePlan leaves */
static void
ap_d_scope_cat(SiftApArgs *a)
{
	uint64		sub = a->u[0];
	const uint64 *in = (const uint64 *) a->p[2];
	uint64		v0 = a->u[1], v1 = a->u[2];
	void	   *p0 = a->p[0], *p1 = a->p[1];

	if (sub == 1)
	{
		Relation	r = (Relation) p0;

		if (a->i[0] == 0)
		{
			const TupleConstr *cs = r->rd_att->constr;
			List	   *l = NIL;

			for (int i = 0; cs != NULL && i < cs->num_check; i++)
				if (cs->check[i].ccvalid && sift_check_enforced(&cs->check[i]))
					l = list_concat(l, make_ands_implicit((Expr *) stringToNode(cs->check[i].ccbin)));
			a->p[0] = l;
		}
		else if (a->i[0] == 1)
		{
			*a = (SiftApArgs) {.p = {r->rd_index ? r->rd_index->indkey.values : NULL}, .u = {r->rd_rel->relam, (uint8) r->rd_rel->relkind, (r->rd_index && r->rd_index->indisvalid && r->rd_index->indislive ? 1ULL : 0ULL) | (r->rd_indam && r->rd_indam->amgettuple ? 2ULL : 0ULL) | (r->rd_index ? ((uint64) (uint16) r->rd_index->indnkeyatts << 8) : 0ULL), r->rd_index ? r->rd_index->indrelid : 0}, .d = {(double) r->rd_rel->reltuples}};
		}
		else if (a->i[0] == 5)
		{
			HeapTuple	tp = SearchSysCache1(CONSTROID, ObjectIdGetDatum((Oid) v0));
			bool		ok = HeapTupleIsValid(tp) && ((Form_pg_constraint) GETSTRUCT(tp))->contype == CONSTRAINT_FOREIGN && ((Form_pg_constraint) GETSTRUCT(tp))->convalidated && !((Form_pg_constraint) GETSTRUCT(tp))->condeferrable && sift_pg_constraint_enforced((Form_pg_constraint) GETSTRUCT(tp));

			if (HeapTupleIsValid(tp))
				ReleaseSysCache(tp);
			a->u[0] = ok;
		}
		else
		{
			TypeCacheEntry *tc = lookup_type_cache((Oid) v0, (int) v1);

			*a = (SiftApArgs) {.p = {((int) v1 & TYPECACHE_EQ_OPR_FINFO) != 0 ? &tc->eq_opr_finfo : &tc->cmp_proc_finfo, &tc->hash_proc_finfo}, .u = {tc->btree_opf, (uint64) tc->eq_opr | ((uint64) tc->hash_proc << 32)}};
		}
		return;
	}
	if (sub == 2)
	{
		if (p0 == NULL || v1 == 102)
		{
			if (v1 == 101 && !ap_union_inval_reg)
			{
				sift_syscache_register(RELOID, ap_union_ix_inval_cb, (Datum) 0);
				sift_syscache_register(AMOID, ap_union_ix_inval_cb, (Datum) 0);
				sift_syscache_register(CLAOID, ap_union_ix_inval_cb, (Datum) 0);
				ap_union_inval_reg = true;
			}
			if (v1 == 101)
				a->p[0] = GetActiveSnapshot();
			else if (v1 == 102)
				a->u[0] = IsMVCCSnapshot((Snapshot) p0);
			else
				*a = (SiftApArgs) {.u = {sift_catalog()->scope_am, sift_catalog()->col_am, SharedInvalidMessageCounter, (uint64) GetCurrentCommandId(false) | (ActiveSnapshotSet() ? (UINT64_C(1) << 32) : 0) | (TransactionIdIsValid(GetTopTransactionIdIfAny()) ? (UINT64_C(1) << 33) : 0) | (IsolationIsSerializable() ? (UINT64_C(1) << 34) : 0)}};
			return;
		}
		{
			ScanKeyData key[2];
			SysScanDesc sc;
			HeapTuple	tp;
			List	   *res = AP_U2P(in[2]);

			ScanKeyInit(&key[0], Anum_pg_depend_refclassid, BTEqualStrategyNumber, F_OIDEQ, ObjectIdGetDatum((Oid) v1));
			ScanKeyInit(&key[1], Anum_pg_depend_refobjid, BTEqualStrategyNumber, F_OIDEQ, ObjectIdGetDatum((Oid) in[0]));
			sc = systable_beginscan((Relation) p0, DependReferenceIndexId, true, NULL, 2, key);
			while (HeapTupleIsValid(tp = systable_getnext(sc)))
				if (((Form_pg_depend) GETSTRUCT(tp))->classid == (Oid) in[1])
					res = list_append_unique_oid(res, ((Form_pg_depend) GETSTRUCT(tp))->objid);
			systable_endscan(sc);
			a->p[0] = res;
		}
		return;
	}
	if (sub == 3)
	{
		if (a->i[0] == 3)
		{
			FmgrInfo	fl;
			ErrorSaveContext es = {T_ErrorSaveContext};
			Datum		d = 0;

			fmgr_info(F_DATE_IN, &fl);
			a->u[0] = InputFunctionCallSafe(&fl, (char *) p0, InvalidOid, -1, (Node *) &es, &d) && !es.error_occurred;
			a->u[1] = (uint64) d;
		}
		else if (a->i[0] == 4)
		{
			Interval	iv2 = {.time = (TimeOffset) in[2], .day = (int32) in[1], .month = (int32) in[0]};
			Datum		d = DirectFunctionCall2(timestamp_pl_interval, TimestampGetDatum((Timestamp) v0), IntervalPGetDatum(&iv2));

			a->u[0] = (uint64) DatumGetTimestamp(d);
			a->u[1] = (uint64) DirectFunctionCall1(timestamp_date, d);
		}
		else
			a->u[0] = a->i[0] == 5 ? (uint64) sift_int_key((Oid) v0, (Datum) in[0]) : (uint64) DatumGetBool(DirectFunctionCall2(jsonb_eq, (Datum) in[0], (Datum) in[1]));
		return;
	}
	if (sub == 4)
	{
		const ScopePlan *p = (const ScopePlan *) p0;
		SiftStoreSchema sch;
		SiftAggRel	rel = {.relid = p->fact->relid, .reloid = p->spec.relid, .index = p->index, .ops = p->ops, .numeric_paths = true, .int_casts = p->ops->jsonb->int_casts};
		SiftAggCol	col = {0};
		List	   *keys = NIL;

		a->u[0] = 0;
		if (p->index != NULL)
			rel.colrel = sift_col_rel(p->irel);
		else if (p->ops->schema(p->spec.relid, true, &sch))
			rel.table = &sch;
		else
			return;
		if (!(in[0] == 0 ? sift_agg_json_read(&rel, (const Expr *) p1, &col) : (sift_agg_json_read(&rel, (const Expr *) p1, &col) || sift_agg_json_map_member(&rel, (const Expr *) p1, &col, &keys))))
			return;
		*a = (SiftApArgs) {.u = {1, (uint64) (uint32) col.attno | ((uint64) (uint32) col.jleaf << 32), (uint64) col.typid | ((uint64) (uint32) sift_agg_rel_leaves(&rel)->cols[col.jleaf - 1].store << 32), (keys != NIL && sift_agg_rel_leaves(&rel)->cols[col.jleaf - 1].parent >= 0) ? SIFT_U64_PTR(strVal(llast(keys))) : 0}};
		return;
	}
	if (sub == 6)
	{
		if (a->i[0] == 1)
		{
			const SiftRsRtiSpan sp = sift_scope_rti_pool_add((SiftScopeRtiPool *) p0, AP_U2P(in[0]));

			a->u[0] = sp.off;
			a->u[1] = sp.len;
		}
		else if (a->i[0] == 3)
		{
			SiftRefusalCandidate cd = {.indexoid = (Oid) v0, .amoid = (Oid) in[0], .cube_ordinal = -1, .coverage = -1.0, .linked_ratio = -1.0};

			if (in[1] == 0)
				sift_agg_arm_candidate_priced("sift_scope", &cd, ap_u64_f64(in[2]), ap_u64_f64(in[3]));
			else
				sift_agg_arm_candidate_refused("sift_scope", &cd, AGG_REFUSE_DERIVED_SHAPE, AP_U2P(in[2]), true);
		}
		else if (a->i[0] == 5)
		{
			const uint64 b = v1;

			a->u[0] = b == 2 ? (sift_agg_tlist_add(p0, AP_U2P(in[0]), NULL, false), 0) : b == 24 ? SIFT_U64_PTR(sift_rel_name((Oid) v0)) : b == 25 ? SIFT_U64_PTR(sift_func_name((Oid) v0)) : b == 26 ? (uint64) sift_rel_must_exist((Oid) v0) : SIFT_U64_PTR(RelationGetRelationName((Relation) p0));
		}
		else if (a->i[0] == 6)
		{
			const int	sc = (int) v1;

			a->u[0] = sc == 13 ? (uint64) agg_coll_det((Oid) v0) : sc == 14 ? (uint64) agg_node_colls_det(p0) : sc == 31 ? (uint64) sift_agg_guc_independent_io_type((Oid) v0) : sc == 54 ? (uint64) sift_scope_rel_has_placeholder(p0, (Index) v0) : SIFT_U64_PTR(sift_scope_base_expr_varnos(p0, p1));
		}
	}
}

/* op 305: Irreducible S1 AST/Qual/Jsonb/StarPlan/HybridPlan leaves */
typedef struct ApS1MutCtx
{
	uint32		entry;
	uint64		arg;
	int64		mode;
} ApS1MutCtx;

typedef struct ApS1QualSource
{
	SiftAggSource src;
	SiftAggSource *inner;
	void	   *rs;
} ApS1QualSource;

typedef struct ApHybPlanScratch
{
	SiftStoreSchema tsch;
	SiftAggSpec spec;
	PathKey    *pk;
	List	   *scan_tlist;
	List	   *group_exprs;
} ApHybPlanScratch;

extern void sift_ap_hyb_pathlist(PlannerInfo *r, RelOptInfo *rel, Index rti, RangeTblEntry *rte);
extern void sift_ap_hyb_upper_paths(PlannerInfo *r, UpperRelationKind s, RelOptInfo *in, RelOptInfo *out, void *ex);

static Node *
ap_s1_tree_mut(Node *n, ApS1MutCtx *c)
{
	S1Io		io = {.a = {SIFT_U64_PTR(n), c->arg}, .i = {c->mode}};

	if (n == NULL)
		return NULL;
	sift_ap_s1_call(c->entry, &io);
	return AP_U2P(io.out[0]);
}

static uint64
ap_s1_cb3(uint32 entry, uint64 a0, uint64 a1, uint64 a2, int64 i0)
{
	S1Io		io = {.a = {a0, a1, a2}, .i = {i0}};

	sift_ap_s1_call(entry, &io);
	return io.out[0];
}

static bool ap_s1_sq_next(SiftAggSource *s, SiftAggBatch *out) { return ap_s1_cb3(117, SIFT_U64_PTR(((ApS1QualSource *) s)->inner), SIFT_U64_PTR(((ApS1QualSource *) s)->rs), SIFT_U64_PTR(out), 0) != 0; }
static const SiftVec *ap_s1_sq_held_col(void *arg, const SiftAggInCol *col) { return AP_U2P(ap_s1_cb3(118, SIFT_U64_PTR(arg), 0, 0, col->attno)); }
static void ap_s1_sq_skip(SiftAggSource *s, const int64 *pk, const bool *pn) { if (((ApS1QualSource *) s)->inner->skip) ((ApS1QualSource *) s)->inner->skip(((ApS1QualSource *) s)->inner, pk, pn); }
static bool ap_s1_sq_fetch(SiftAggSource *s, uint64 tag, const AttrNumber *a, int n, Datum *v, bool *nu) { return ((ApS1QualSource *) s)->inner->fetch(((ApS1QualSource *) s)->inner, tag, a, n, v, nu); }
static void ap_s1_sq_close(SiftAggSource *s) { ((ApS1QualSource *) s)->inner->close(((ApS1QualSource *) s)->inner); }
static bool ap_s1_star_clause_cb(RestrictInfo *ri, void *arg) { return ap_s1_cb3(178, SIFT_U64_PTR(ri), SIFT_U64_PTR(arg), 0, 1) != 0; }
static bool ap_s1_star_compile_cb(AggPlan *p, const void *arg) { return ap_s1_cb3(178, SIFT_U64_PTR(p), SIFT_U64_PTR(arg), 0, 2) != 0; }
static void ap_s1_star_add_cb(AggPlan *p, const void *arg) { (void) ap_s1_cb3(178, SIFT_U64_PTR(p), SIFT_U64_PTR(arg), 0, 3); }

static inline bool
ap_hyb_num_stored(Relation ix, const SiftColDef *d)
{
	return d->type == SIFT_COLT_NUMERIC && !sift_col_def_is_wide(d) && sift_store_ops_require(RelationGetRelid(ix), false)->hybrid->numeric_keys;
}

void
sift_ap_hyb_pathlist(PlannerInfo *r, RelOptInfo *rel, Index rti pg_attribute_unused(), RangeTblEntry *rte)
{
	ApHybPlanScratch sc = {0};
	S1Io		io = {.a = {SIFT_U64_PTR(r), SIFT_U64_PTR(rel), SIFT_U64_PTR(rte), SIFT_U64_PTR(&sc)}};

	sift_ap_s1_call(210, &io);
}

void
sift_ap_hyb_upper_paths(PlannerInfo *r, UpperRelationKind s, RelOptInfo *in, RelOptInfo *out, void *ex)
{
	if (s == UPPERREL_GROUP_AGG && in->reloptkind == RELOPT_BASEREL)
	{
		ApHybPlanScratch sc = {0};
		S1Io		io = {.a = {SIFT_U64_PTR(r), SIFT_U64_PTR(in), SIFT_U64_PTR(out), SIFT_U64_PTR(ex), SIFT_U64_PTR(&sc)}};

		sift_ap_s1_call(211, &io);
	}
}

static void
ap_d_s1_plan(SiftApArgs *a)
{
	uint64		sub = a->u[0];
	void	   *p0 = a->p[0], *p1 = a->p[1], *p2 = a->p[2], *p3 = a->p[3];

	if (sub == 0)
	{
		ApS1MutCtx	mc = {(uint32) a->u[1], a->u[2], a->i[0]};

		a->p[0] = expression_tree_mutator((Node *) p0, ap_s1_tree_mut, &mc);
	}
	else if (sub == 1)
	{
		const Param *pr = (const Param *) p0;
		EState	   *es = (EState *) p1;

		if (!es || !es->es_param_exec_vals)
		{
			a->u[0] = a->i[0] ? 2 : 0;
			return;
		}
		if (es->es_param_exec_vals[pr->paramid].execPlan)
			ExecSetParamPlan(es->es_param_exec_vals[pr->paramid].execPlan, GetPerTupleExprContext(es));
		*a = (SiftApArgs) {.u = {1, (uint64) es->es_param_exec_vals[pr->paramid].value, es->es_param_exec_vals[pr->paramid].isnull}};
	}
	else if (sub == 2)
	{
		HeapTuple	tup = SearchSysCache1(AGGFNOID, ObjectIdGetDatum((Oid) a->u[1]));
		Form_pg_aggregate ag;

		SIFT_INVARIANT(HeapTupleIsValid(tup), "cache lookup failed for aggregate %u", (Oid) a->u[1]);
		ag = (Form_pg_aggregate) GETSTRUCT(tup);
		*a = (SiftApArgs) {.u = {ag->aggtransfn, ag->aggfinalfn, ag->aggcombinefn, ag->aggserialfn, ag->aggdeserialfn, ag->aggtranstype}};
		ReleaseSysCache(tup);
	}
	else if (sub == 3)
	{
		int			m = (int) a->i[0];
		MemoryContext cx = p0 ? (MemoryContext) p0 : CurrentMemoryContext;
		MemoryContext old = m < 2 ? MemoryContextSwitchTo(cx) : NULL;
		SiftAggInput sc = *(const SiftAggInput *) p2;
		SiftAggVexpr vx;
		bool		ok = m == 2 ? sift_agg_vexpr_quals(cx, (const List *) p1, (Index) a->u[1], (ParamListInfo) p3, &sc, &vx)
			: (sift_store_ops_any() && sift_agg_vexpr_quals(cx, (const List *) p1, SIFT_AGG_BQ_RELID, NULL, &sc, &vx) && sc.nmasks == 0 && !vx.zone);

		if (m < 2)
			MemoryContextSwitchTo(old);
		if (m == 0 || m == 2)
			a->u[0] = ok && (m == 2 || !p3 || vx.ninsets == 0);
		else if (ok)
		{
			*(SiftAggInput *) p2 = sc;
			a->p[0] = memcpy(MemoryContextAlloc(cx, sizeof(vx)), &vx, sizeof(vx));
		}
		else
			a->p[0] = NULL;
	}
	else if (sub == 4)
	{
		Relation	ix = (Relation) p0;

		if (!ix)
			a->u[0] = 0;
		else
			*a = (SiftApArgs) {.p = {ix->rd_index->indkey.values}, .u = {1, (uint64) IndexRelationGetNumberOfKeyAttributes(ix), ix->rd_indam->amsearcharray}};
	}
	else if (sub == 6)
	{
		SiftAggSource *inner = (SiftAggSource *) p1;
		ApS1QualSource *q = MemoryContextAllocZero((MemoryContext) p0, sizeof(ApS1QualSource));

		*q = (ApS1QualSource) {.src = {.next = ap_s1_sq_next, .skip = inner->skip ? ap_s1_sq_skip : NULL, .fetch = ap_s1_sq_fetch, .close = ap_s1_sq_close}, .inner = inner, .rs = p2};
		a->p[0] = &q->src;
		a->p[1] = (void *) ap_s1_sq_held_col;
	}
	else if (sub == 10)
	{
		if (a->i[0] == 8)
			a->u[0] = sift_agg_join_for_clauses((PlannerInfo *) p0, (Relids) p1, ap_s1_star_clause_cb, p2);
		else if (a->i[0] == 9)
			sift_agg_fact_paths((PlannerInfo *) p0, (RelOptInfo *) p1, (RelOptInfo *) p2, ap_s1_star_compile_cb, ap_s1_star_add_cb, p3);
		else if (a->i[0] == 10)
			a->u[0] = sift_agg_vexpr_filter((SiftVexprCtx *) p0, (const SiftAggVexpr *) p1, &(SiftAggBatch) {.n = (uint16) a->u[1], .col = (SiftVec *) p2, .mask = (const uint64 *) p3}, (uint64 *) a->p[4]);
		else if (a->i[0] == 12)
			a->p[0] = (void *) ((SiftAggBqCol) p1)(p2, &((const SiftAggInput *) p0)->col[a->u[1]]);
		else
		{
			SiftAggCol	col = sift_agg_vatt_is_json((AttrNumber) a->i[1]) ? sift_agg_spec_vatt_col((const SiftAggSpec *) p0, (AttrNumber) a->i[1], (Oid) a->u[1], 0) : sift_agg_elem_vatt_col((AttrNumber) a->i[1], (Oid) a->u[1]);

			if ((Oid) a->u[1] == NUMERICOID)
				col.scale = sift_agg_numeric_typmod_scale((int32) a->u[2]);
			*(SiftAggCol *) p1 = col;
		}
	}
	else if (sub == 11)
	{
		int64		k = a->i[0];
		ApHybPlanScratch *sc = (ApHybPlanScratch *) p3;

		if (k == 0)
		{
			ScoreRefs	sr = {(Index) a->u[1], NIL};

			score_walker((Node *) p0, &sr);
			a->u[0] = sr.found != NIL;
		}
		else if (k == 3)
		{
			Relation	cr = (Relation) p1;
			const SiftColDef *d = &sift_col_rel(cr)->schema->cols[sift_col_rel(cr)->first[(int) a->u[2] + 1]];

			a->u[0] = a->i[1] == 0
				? (1ULL | ((uint64) ((Oid) a->u[1] == NUMERICOID && ap_hyb_num_stored(cr, d)) << 2) | ((uint64) sift_col_def_array_image(d) << 3) | ((uint64) sift_col_def_arrlen_head(d) << 4))
				: (uint64) (ap_hyb_num_stored(cr, d) && (IsA(p2, Param) || (IsA(p2, Const) && sift_col_numeric_key_fits(d->scale, ((Const *) p2)->constvalue))));
		}
		else if (k == 6)
		{
			List	   *ls = (List *) a->p[4];
			bool		ok = sift_agg_compile_aggregate((PlannerInfo *) p0, (RelOptInfo *) p1, (RelOptInfo *) p2, list_nth(ls, 0), list_nth(ls, 1), a->i[1] ? &sc->tsch : NULL, list_nth(ls, 2), &sc->spec, &sc->scan_tlist, &sc->group_exprs);

			*a = (SiftApArgs) {.p = {ok ? &sc->spec : NULL, ok ? sc->scan_tlist : NULL, ok ? sc->group_exprs : NULL}, .u = {(uint64) ok | ((uint64) (ok && sift_agg_spec_reads_score(&sc->spec)) << 1)}};
		}
		else
			*a = (SiftApArgs) {.p = {&sc->tsch, &sc->spec, &sc->pk, &sc->scan_tlist, &sc->group_exprs}};
	}
}

/* op 306: Irreducible PlanBridge PG/Refuse/Memo/CTE/DateShift leaves */


static struct
{
	SiftScopeMemoSlot memo;
	Oid			index;
	char	   *text;
	SiftScopeSpecs *specs;
}			ap_specs_memo[8];
static SiftRing ap_specs_memo_ring;
static SiftScopeMemoRing ap_specs_ring = SIFT_SCOPE_MEMO_RING(ap_specs_memo);
static const SiftCacheKind ap_specs_kind = SIFT_SCOPE_MEMO_KIND("col_scope_specs", &ap_specs_ring);
static bool ap_specs_reg;

static struct
{
	SiftScopeMemoSlot memo;
	Oid			index;
	int			scope;
	uint64		gen;
	int			n;
	SiftScopeLeg legs[2];
}			ap_legs_memo[4];
static SiftCatMemo ap_legs_memo_ring;
static SiftScopeMemoRing ap_legs_ring = SIFT_SCOPE_MEMO_RING(ap_legs_memo);
static const SiftCacheKind ap_legs_kind = SIFT_SCOPE_MEMO_KIND("col_scope_legs", &ap_legs_ring);
static bool ap_legs_reg;

static void
ap_d_pb_plan_refuse(SiftApArgs *a)
{
	uint64		sub = a->u[0];
	uint64		k = a->u[1];

	if (sub == 0)
	{
		if (k == 0)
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
		else if (k == 1)
		{
			FunctionCallInfo fcinfo = a->p[0];
			char	   *sql = text_to_cstring(PG_GETARG_TEXT_PP(0));
			List	   *ts = pg_parse_query(sql);
			RawStmt    *raw = list_length(ts) == 1 ? linitial_node(RawStmt, ts) : NULL;

			if (!raw || !(IsA(raw->stmt, SelectStmt) || IsA(raw->stmt, ExecuteStmt)))
				ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("sift.explain_why takes one SELECT statement or the EXECUTE of a prepared one"), errhint("Pass the text of a single SELECT, without a second statement; the SELECT of an INSERT, CREATE TABLE AS or a DELETE is explained by itself.")));
			a->p[0] = raw;
			a->p[1] = sql;
		}
		else if (k == 2)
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
			*a = (SiftApArgs) {.p = {ps->raw_parse_tree, (void *) ps->query_string, cp->stmt_list, ps->param_types, pm, cp, est}, .i = {ps->num_params}};
		}
		else if (k == 3)
		{
			ReleaseCachedPlan(a->p[0], CurrentResourceOwner);
			FreeExecutorState(a->p[1]);
		}
		return;
	}
	if (sub == 1)
	{
		if (k == 2)
			ereport(NOTICE, (errmsg("Sift aggregate candidate declined [%s] — %.*s", (const char *) a->p[0], (int) a->u[2], (const char *) a->p[1]), errdetail("arm: %.*s", (int) a->u[3], (const char *) a->p[2]), errhint("%s", (const char *) a->p[3])));
		else if (k == 5)
		{
			sift_xact_callback((XactCallback) sift_ap_pb_cb(1), NULL);
			sift_subxact_callback((SubXactCallback) sift_ap_pb_cb(2), NULL);
			DefineCustomBoolVariable("sift.explain_refusals", "Reports as a notice why a query kept the normal plan instead of Custom Scan (SiftAgg): the first reason each candidate path gave up for.", NULL, &sift_refuse_notice, false, PGC_USERSET, 0, NULL, (GucBoolAssignHook) sift_ap_pb_cb(3), NULL);
			DefineCustomBoolVariable("sift.count_refusals", "Counts in sift.stats() why queries kept the normal plan (refused.<slug>, limit.<id>), without the notice of sift.explain_refusals.", NULL, &sift_refuse_count, false, PGC_SUSET, 0, NULL, (GucBoolAssignHook) sift_ap_pb_cb(4), NULL);
		}
		else
			ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("invalid scope option \"%s\": %s", (const char *) a->p[0], (const char *) a->p[1])));
		return;
	}
	if (sub == 2)
	{
		if (k == 99)
			a->p[0] = ap_specs_memo;
		else if (k == 98)
			sift_scope_memo_register(&ap_specs_reg, &ap_specs_kind);
		else if (k == 97)
			*a = (SiftApArgs) {.p = {ap_specs_memo}, .u = {SIFT_RING_SLOT(ap_specs_memo_ring, lengthof(ap_specs_memo))}};
		else if (k == 96)
			*a = (SiftApArgs) {.p = {ap_legs_memo}, .u = {sift_catmemo_begin(&ap_legs_memo_ring)}};
		else if (k == 95)
			a->u[0] = sift_catmemo_valid(&ap_legs_memo_ring, a->u[2]);
		else if (k == 94)
		{
			sift_scope_memo_register(&ap_legs_reg, &ap_legs_kind);
			*a = (SiftApArgs) {.p = {ap_legs_memo}, .u = {SIFT_CATMEMO_SLOT(ap_legs_memo_ring, lengthof(ap_legs_memo))}};
		}
		return;
	}
	if (sub == 3)
	{
		if (k == 0)
		{
#if PG_VERSION_NUM >= 190000
			a->p[0] = cte_prev_planner_hook ? cte_prev_planner_hook(a->p[0], a->p[1], (int) a->i[0], a->p[2], a->p[3]) : standard_planner(a->p[0], a->p[1], (int) a->i[0], a->p[2], a->p[3]);
#else
			a->p[0] = cte_prev_planner_hook ? cte_prev_planner_hook(a->p[0], a->p[1], (int) a->i[0], a->p[2]) : standard_planner(a->p[0], a->p[1], (int) a->i[0], a->p[2]);
#endif
		}
		else if (k == 1)
		{
			CteWalk    *w = a->p[1];
			ScanWalk	sc = {.memo = w->memo, .rewrite = w, .mark_cte = (void (*) (Query *, CommonTableExpr *, CteRead *, CteWalk *)) sift_ap_pb_cb(6)};

			sift_cte_reads_scannable_walker(a->p[0], &sc);
			a->p[0] = w->memo->with_queries;
		}
		else if (k == 3)
		{
#if PG_VERSION_NUM >= 190000
			a->p[0] = sift_agg_try_adaptive_key_plan(a->p[0], a->p[1], (int) a->i[0], a->p[2], (ExplainState *) (uintptr_t) a->u[2], a->p[3], a->p[4], a->p[5], a->p[6], a->p[7], cte_runs_agg_scan);
#else
			a->p[0] = sift_agg_try_adaptive_key_plan(a->p[0], a->p[1], (int) a->i[0], a->p[2], a->p[3], a->p[4], a->p[5], a->p[6], a->p[7], cte_runs_agg_scan);
#endif
		}
		return;
	}
	if (k == 1)
	{
		const PlannedStmt *ps = a->p[0];
		Oid			rid = (Oid) a->u[3];
		Index		sri = (Index) a->u[2];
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
	else if (k == 4)
	{
		SiftCardZone z = sift_card_zone(a->p[0], (uint32) a->u[2], (uint32) a->u[3]);

		*a = (SiftApArgs) {.u = {z.nnull, z.flags}, .i = {z.min, z.max}};
	}
	else
		((const SiftCardStatsView *) a->p[0])->ensure_col(a->p[0], (uint32) a->u[2]);
}

AP_PG_CALL(sift_ap_unnest_plan, (SiftApArgs *a, SiftErrBuf *err), ap_d_unnest_plan(a))
AP_PG_CALL(sift_ap_cte_predicate, (SiftApArgs *a, SiftErrBuf *err), a->u[0] = ap_d_pl_cte_pred(a))
AP_PG_CALL(sift_ap_cte_columns, (SiftApArgs *a, SiftErrBuf *err), a->u[0] = ap_d_pl_cte_cols(a))
AP_PG_CALL(sift_ap_cte_host, (SiftApArgs *a, SiftErrBuf *err), ap_d_pl_cte_host(a))
AP_PG_CALL(sift_ap_scope_catalog, (SiftApArgs *a, SiftErrBuf *err), ap_d_scope_cat(a))
AP_PG_CALL(sift_ap_star_plan, (SiftApArgs *a, SiftErrBuf *err), ap_d_s1_plan(a))
AP_PG_CALL(sift_ap_plan_hooks, (SiftApArgs *a, SiftErrBuf *err), ap_d_pb_plan_refuse(a))

#define AP_V0(expr) ((expr), (uint64) 0)

static uint64 ap_hybrid_plan(void *fn_ptr, void *v0, void *v1, int v2, void *v3) {
#if PG_VERSION_NUM >= 190000
			return SIFT_U64_PTR(fn_ptr != NULL ? ((void *(*) (void *, void *, int, void *)) fn_ptr)(v0, v1, (int) v2, v3) : (void *) sift_hybrid_plan_base((Query *) v0, (const char *) v1, (int) v2, (ParamListInfo) v3, NULL));
#else
			return SIFT_U64_PTR(fn_ptr != NULL ? ((void *(*) (void *, void *, int, void *)) fn_ptr)(v0, v1, (int) v2, v3) : (void *) sift_hybrid_plan_base((Query *) v0, (const char *) v1, (int) v2, (ParamListInfo) v3));
#endif
}
AP_PG_CALL(sift_ap_invoke_bool_u32_bool_ptr, (void * fn_ptr, uint32 v0, bool v1, void * v2, uint64 *out, SiftErrBuf *err), *out=((bool (*) (uint32, bool, void *)) fn_ptr)(v0, v1, v2))
AP_PG_CALL(sift_ap_invoke_void_ptr_ptr_ptr_bool_ptr_ptr_ptr_ptr_ptr_ptr, (void * fn_ptr, void * v0, void * v1, void * v2, bool v3, void * v4, void * v5, void * v6, void * v7, void * v8, void * v9, uint64 *out, SiftErrBuf *err), *out=AP_V0(((void (*) (void *, void *, void *, bool, void *, void *, void *, void *, void *, void *)) fn_ptr)(v0, v1, v2, v3, v4, v5, v6, v7, v8, v9)))
AP_PG_CALL(sift_ap_invoke_int_u32_int_ptr, (void * fn_ptr, uint32 v0, int v1, void * v2, uint64 *out, SiftErrBuf *err), *out=(uint64) (int64) ((int (*) (uint32, int, void *)) fn_ptr)(v0, v1, v2))
AP_PG_CALL(sift_ap_invoke_int_u32_bool_int_ptr, (void * fn_ptr, uint32 v0, bool v1, int v2, void * v3, uint64 *out, SiftErrBuf *err), *out=(uint64) (int64) ((int (*) (uint32, bool, int, void *)) fn_ptr)(v0, v1, v2, v3))
AP_PG_CALL(sift_ap_invoke_bool_u32_i32_ptr, (void * fn_ptr, uint32 v0, int32 v1, void * v2, uint64 *out, SiftErrBuf *err), *out=((bool (*) (uint32, int32, void *)) fn_ptr)(v0, v1, v2))
AP_PG_CALL(sift_ap_invoke_i64_ptr_bool, (void * fn_ptr, void * v0, bool v1, uint64 *out, SiftErrBuf *err), *out=(uint64) ((int64 (*) (void *, bool)) fn_ptr)(v0, v1))
AP_PG_CALL(sift_ap_invoke_ptr_ptr_ptr_f64_f64_f64_ptr_ptr_ptr, (void * fn_ptr, void * v0, void * v1, double v2, double v3, double v4, void * v5, void * v6, void * v7, uint64 *out, SiftErrBuf *err), *out=SIFT_U64_PTR(((void *(*) (void *, void *, double, double, double, void *, void *, void *)) fn_ptr)(v0, v1, v2, v3, v4, v5, v6, v7)))
AP_PG_CALL(sift_ap_invoke_void_ptr_ptr_ptr_ptr_f64_f64, (void * fn_ptr, void * v0, void * v1, void * v2, void * v3, double v4, double v5, uint64 *out, SiftErrBuf *err), *out=AP_V0(((void (*) (void *, void *, void *, void *, double, double)) fn_ptr)(v0, v1, v2, v3, v4, v5)))
AP_PG_CALL(sift_ap_invoke_void_ptr_ptr_f64_f64_f64_ptr_ptr_ptr, (void * fn_ptr, void * v0, void * v1, double v2, double v3, double v4, void * v5, void * v6, void * v7, uint64 *out, SiftErrBuf *err), *out=AP_V0(((void (*) (void *, void *, double, double, double, void *, void *, void *)) fn_ptr)(v0, v1, v2, v3, v4, v5, v6, v7)))
AP_PG_CALL(sift_ap_invoke_ptr_ptr_ptr_f64_f64_f64_int_ptr_ptr_ptr, (void * fn_ptr, void * v0, void * v1, double v2, double v3, double v4, int v5, void * v6, void * v7, void * v8, uint64 *out, SiftErrBuf *err), *out=SIFT_U64_PTR(((void *(*) (void *, void *, double, double, double, int, void *, void *, void *)) fn_ptr)(v0, v1, v2, v3, v4, v5, v6, v7, v8)))
AP_PG_CALL(sift_ap_invoke_ptr_ptr_ptr_ptr_int_ptr, (void * fn_ptr, void * v0, void * v1, void * v2, int v3, void * v4, uint64 *out, SiftErrBuf *err), *out=SIFT_U64_PTR(((void *(*) (void *, void *, void *, int, void *)) fn_ptr)(v0, v1, v2, v3, v4)))
AP_PG_CALL(sift_ap_invoke_hybrid_plan, (void * fn_ptr, void * v0, void * v1, int v2, void * v3, uint64 *out, SiftErrBuf *err), *out=ap_hybrid_plan(fn_ptr,v0,v1,v2,v3))
AP_PG_CALL(sift_ap_invoke_ptr_ptr_u64, (void * fn_ptr, void * v0, uint64 v1, uint64 *out, SiftErrBuf *err), *out=SIFT_U64_PTR(((void *(*) (void *, uint64)) fn_ptr)(v0, v1)))
AP_PG_CALL(sift_ap_invoke_bool_u64, (void * fn_ptr, uint64 v0, uint64 *out, SiftErrBuf *err), *out=((bool (*) (uint64)) fn_ptr)(v0))
AP_PG_CALL(sift_ap_invoke_ptr_ptr_u32, (void * fn_ptr, void * v0, uint32 v1, uint64 *out, SiftErrBuf *err), *out=SIFT_U64_PTR(((void *(*) (void *, uint32)) fn_ptr)(v0, v1)))
AP_PG_CALL(sift_ap_invoke_u64_ptr_bool, (void * fn_ptr, void * v0, bool v1, uint64 *out, SiftErrBuf *err), *out=((uint64 (*) (void *, bool)) fn_ptr)(v0, v1))
AP_PG_CALL(sift_ap_invoke_bool_ptr_bool_ptr_ptr, (void * fn_ptr, void * v0, bool v1, void * v2, void * v3, uint64 *out, SiftErrBuf *err), *out=((bool (*) (void *, bool, void *, void *)) fn_ptr)(v0, v1, v2, v3))
AP_PG_CALL(sift_ap_invoke_ptr_ptr_bool_ptr, (void * fn_ptr, void * v0, bool v1, void * v2, uint64 *out, SiftErrBuf *err), *out=SIFT_U64_PTR(((void *(*) (void *, bool, void *)) fn_ptr)(v0, v1, v2)))
AP_PG_CALL(sift_ap_invoke_bool_int_ptr_ptr_ptr, (void * fn_ptr, int v0, void * v1, void * v2, void * v3, uint64 *out, SiftErrBuf *err), *out=((bool (*) (int, void *, void *, void *)) fn_ptr)(v0, v1, v2, v3))
AP_PG_CALL(sift_ap_invoke_f64_f64_ptr_ptr_f64, (void * fn_ptr, double v0, void * v1, void * v2, double v3, uint64 *out, SiftErrBuf *err), *out=ap_f64_u64(((double (*) (double, void *, void *, double)) fn_ptr)(v0, v1, v2, v3)))
AP_PG_CALL(sift_ap_invoke_bool_ptr_int_ptr_int_ptr, (void * fn_ptr, void * v0, int v1, void * v2, int v3, void * v4, uint64 *out, SiftErrBuf *err), *out=((bool (*) (void *, int, void *, int, void *)) fn_ptr)(v0, v1, v2, v3, v4))
AP_PG_CALL(sift_ap_invoke_f64_ptr_ptr_u32_ptr, (void * fn_ptr, void * v0, void * v1, uint32 v2, void * v3, uint64 *out, SiftErrBuf *err), *out=ap_f64_u64(((double (*) (void *, void *, uint32, void *)) fn_ptr)(v0, v1, v2, v3)))
AP_PG_CALL(sift_ap_invoke_int_u32_int, (void * fn_ptr, uint32 v0, int v1, uint64 *out, SiftErrBuf *err), *out=(uint64) (int64) ((int (*) (uint32, int)) fn_ptr)(v0, v1))
AP_PG_CALL(sift_ap_invoke_void_ptr_bool, (void * fn_ptr, void * v0, bool v1, uint64 *out, SiftErrBuf *err), *out=AP_V0(((void (*) (void *, bool)) fn_ptr)(v0, v1)))
AP_PG_CALL(sift_ap_invoke_bool_ptr_int_ptr, (void * fn_ptr, void * v0, int v1, void * v2, uint64 *out, SiftErrBuf *err), *out=((bool (*) (void *, int, void *)) fn_ptr)(v0, v1, v2))
AP_PG_CALL(sift_ap_invoke_bool_ptr_int, (void * fn_ptr, void * v0, int v1, uint64 *out, SiftErrBuf *err), *out=((bool (*) (void *, int)) fn_ptr)(v0, v1))
AP_PG_CALL(sift_ap_invoke_ptr_ptr_ptr_int_ptr, (void * fn_ptr, void * v0, void * v1, int v2, void * v3, uint64 *out, SiftErrBuf *err), *out=SIFT_U64_PTR(((void *(*) (void *, void *, int, void *)) fn_ptr)(v0, v1, v2, v3)))
AP_PG_CALL(sift_ap_invoke_ptr_ptr_size_size, (void * fn_ptr, void * v0, size_t v1, size_t v2, uint64 *out, SiftErrBuf *err), *out=SIFT_U64_PTR(((void *(*) (void *, size_t, size_t)) fn_ptr)(v0, v1, v2)))
AP_PG_CALL(sift_ap_invoke_u32_u32_bool, (void * fn_ptr, uint32 v0, bool v1, uint64 *out, SiftErrBuf *err), *out=((uint32 (*) (uint32, bool)) fn_ptr)(v0, v1))
AP_PG_CALL(sift_ap_invoke_u64_ptr_u32_u64, (void * fn_ptr, void * v0, uint32 v1, uint64 v2, uint64 *out, SiftErrBuf *err), *out=((uint64 (*) (void *, uint32, uint64)) fn_ptr)(v0, v1, v2))
AP_PG_CALL(sift_ap_invoke_u64_ptr_u32_u64_u64, (void * fn_ptr, void * v0, uint32 v1, uint64 v2, uint64 v3, uint64 *out, SiftErrBuf *err), *out=((uint64 (*) (void *, uint32, uint64, uint64)) fn_ptr)(v0, v1, v2, v3))
AP_PG_CALL(sift_ap_invoke_i16_ptr_ptr_u32_i16, (void * fn_ptr, void * v0, void * v1, uint32 v2, int16 v3, uint64 *out, SiftErrBuf *err), *out=(uint64) (int64) ((int16 (*) (void *, void *, uint32, int16)) fn_ptr)(v0, v1, v2, v3))
AP_PG_CALL(sift_ap_invoke_void_ptr_ptr_i16_i16, (void * fn_ptr, void * v0, void * v1, int16 v2, int16 v3, uint64 *out, SiftErrBuf *err), *out=AP_V0(((void (*) (void *, void *, int16, int16)) fn_ptr)(v0, v1, v2, v3)))
AP_PG_CALL(sift_ap_invoke_f64_ptr_ptr_ptr_ptr_f64, (void * fn_ptr, void * v0, void * v1, void * v2, void * v3, double v4, uint64 *out, SiftErrBuf *err), *out=ap_f64_u64(((double (*) (void *, void *, void *, void *, double)) fn_ptr)(v0, v1, v2, v3, v4)))
AP_PG_CALL(sift_ap_invoke_int_ptr_int_ptr, (void * fn_ptr, void * v0, int v1, void * v2, uint64 *out, SiftErrBuf *err), *out=(uint64) (int64) ((int (*) (void *, int, void *)) fn_ptr)(v0, v1, v2))
AP_PG_CALL(sift_ap_invoke_f64_ptr_u32, (void * fn_ptr, void * v0, uint32 v1, uint64 *out, SiftErrBuf *err), *out=ap_f64_u64(((double (*) (void *, uint32)) fn_ptr)(v0, v1)))
AP_PG_CALL(sift_ap_invoke_bool_u32_bool_int_int, (void * fn_ptr, uint32 v0, bool v1, int v2, int v3, uint64 *out, SiftErrBuf *err), *out=((bool (*) (uint32, bool, int, int)) fn_ptr)(v0, v1, v2, v3))
AP_PG_CALL(sift_ap_invoke_bool_u32_bool_int_ptr, (void * fn_ptr, uint32 v0, bool v1, int v2, void * v3, uint64 *out, SiftErrBuf *err), *out=((bool (*) (uint32, bool, int, void *)) fn_ptr)(v0, v1, v2, v3))
AP_PG_CALL(sift_ap_invoke_ptr_u32_i16_bool, (void * fn_ptr, uint32 v0, int16 v1, bool v2, uint64 *out, SiftErrBuf *err), *out=SIFT_U64_PTR(((void *(*) (uint32, int16, bool)) fn_ptr)(v0, v1, v2)))
AP_PG_CALL(sift_ap_invoke_char_u32, (void * fn_ptr, uint32 v0, uint64 *out, SiftErrBuf *err), *out=(uint64) (uint8) ((char (*) (uint32)) fn_ptr)(v0))
AP_PG_CALL(sift_ap_invoke_u32_u32_u32, (void * fn_ptr, uint32 v0, uint32 v1, uint64 *out, SiftErrBuf *err), *out=((uint32 (*) (uint32, uint32)) fn_ptr)(v0, v1))
AP_PG_CALL(sift_ap_invoke_void_ptr_ptr_int_int, (void * fn_ptr, void * v0, void * v1, int v2, int v3, uint64 *out, SiftErrBuf *err), *out=AP_V0(((void (*) (void *, void *, int, int)) fn_ptr)(v0, v1, v2, v3)))
AP_PG_CALL(sift_ap_invoke_bool_ptr_ptr_bool_ptr_ptr, (void * fn_ptr, void * v0, void * v1, bool v2, void * v3, void * v4, uint64 *out, SiftErrBuf *err), *out=((bool (*) (void *, void *, bool, void *, void *)) fn_ptr)(v0, v1, v2, v3, v4))
AP_PG_CALL(sift_ap_invoke_bool_ptr_ptr_u32_ptr_bool_ptr_ptr_ptr, (void * fn_ptr, void * v0, void * v1, uint32 v2, void * v3, bool v4, void * v5, void * v6, void * v7, uint64 *out, SiftErrBuf *err), *out=((bool (*) (void *, void *, uint32, void *, bool, void *, void *, void *)) fn_ptr)(v0, v1, v2, v3, v4, v5, v6, v7))
AP_PG_CALL(sift_ap_invoke_bool_ptr_ptr_u32_ptr_ptr_ptr, (void * fn_ptr, void * v0, void * v1, uint32 v2, void * v3, void * v4, void * v5, uint64 *out, SiftErrBuf *err), *out=((bool (*) (void *, void *, uint32, void *, void *, void *)) fn_ptr)(v0, v1, v2, v3, v4, v5))
