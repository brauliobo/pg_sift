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

#include "agg/ffi.h"
#include "agg/expr/pg.h"
#include "agg/par/ffi.h"
#include "agg/star/ffi.h"
#include "agg/planning.h"
#include "bm25/ffi.h"
#include "col/pg.h"
#include "core/scan_types.h"
#include "core/runtime.h"
#include "core/ffi.h"
#include "postgres/pg_plan.h"
#include "postgres/pg_exec_group.h"
#include "postgres/callbacks/plan.h"

static inline bool
agg_node_colls_det(const Node *n)
{
	if (!IsA(n, List) && !IsA(n, CaseWhen) && !IsA(n, TargetEntry) && !agg_coll_det(exprCollation(n)))
		return false;
	switch (nodeTag(n)) {
		case T_OpExpr:
		case T_DistinctExpr:
		case T_NullIfExpr:
			return agg_coll_det(((const OpExpr *) n)->inputcollid);
		case T_FuncExpr:
			return agg_coll_det(((const FuncExpr *) n)->inputcollid);
		case T_ScalarArrayOpExpr:
			return agg_coll_det(((const ScalarArrayOpExpr *) n)->inputcollid);
		case T_CaseExpr:
			return agg_coll_det(((const CaseExpr *) n)->casecollid);
		default:
			return true;
	}
}




#define AP_C(T, x) ((const T *) (x))
#define AP_M(T, x) ((T *) (x))
#define AP_U2P(x) ((void *) (uintptr_t) (x))
extern SiftStatus sift_rs_cte_resolve_datum(void *cx, const void *expr, bool numeric, void *column, bool *out, SiftErrBuf *err);
#define sift_rs_union_ix_cache_inval_cb ((void (*)(void)) sift_vtbl_agg_plan_host_pg[362])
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
static Node * ap_unnest_elem_mut(Node *n, ApUnnestMutCx *c) {
	SiftAggCol	col;

	if (n == NULL)
		return NULL;
	if (!(c->in_short > 0 && agg_node_may_raise(n)) && (IsA(n, FuncExpr) || IsA(n, CoerceViaIO) || IsA(n, CaseExpr)) &&
		sift_agg_unnest_column(c->p, (const Expr *) n, &col) && col.src == SAGG_SRC_ELEM)
		return (Node *) makeVar(c->p->elem_rel->relid, (AttrNumber) (SIFT_AGG_ELEM_VATT + col.slot), col.typid, -1, exprCollation(n), 0);
	return sift_agg_short_mutator(n, (Node *(*) (Node *, void *)) ap_unnest_elem_mut, c, c->p->root, &c->in_short);
}
static bool ap_resolve_datum_col_c(void *c, const Expr *e, bool n, SiftAggCol *o) {
	bool resolved;
	SIFT_RS_CALL(NULL, sift_rs_cte_resolve_datum(c, e, n, o, &resolved, &_sift_eb));
	return resolved;
}

static uint32
ap_cte_column_scale(const AggPlan *plan, int att)
{
	if (plan->sch.leaves != NULL)
		return (uint32) plan->sch.leaves->cols[plan->sch.att_first[att]].scale;
	return (uint32) plan->sch.atts[att - 1].scale;
}

/* Replans a CTE query; with `plain`, Sift's arms are forced and priced against it. */
static PlannedStmt *
ap_cte_plan(ApAdaptiveCx *ac, Query *query, const PlannedStmt *plain)
{
	bool		force = sift_agg_force;
	void	   *saved = plain ? sift_agg_arms_save() : NULL;
	PlannedStmt *volatile res = NULL;

	MemoryContextSwitchTo(ac->cx);
	if (plain)
		sift_agg_force = true;
	PG_TRY();
	{
		res = sift_hybrid_plan_base(SIFT_PLANNER_REPLAY(ac, query));
	}
	PG_FINALLY();
	{
		if (plain)
			sift_agg_force = force;
		MemoryContextSwitchTo(ac->caller);
	}
	PG_END_TRY();
	if (plain)
		sift_agg_arms_restore(saved, NULL, 0, res->planTree->total_cost, plain->planTree->total_cost);
	return res;
}

static void
ap_cte_memo_tables(ScanMemo *m)
{
	m->ctes = sift_cte_scan_memo_table("sift CTE dependencies", sizeof(CteKey), sizeof(CteRead));
	m->names = sift_cte_scan_memo_table("sift CTE names", sizeof(CteName), sizeof(ApNamedCte));
}

static ApCteRead
ap_cte_read_enter(ScanMemo *m, const Query *owner, const CommonTableExpr *cte)
{
	CteKey		k = {owner, cte};
	bool		found;
	CteRead    *read = hash_search(m->ctes, &k, HASH_ENTER, &found);

	if (!found)
		*read = (CteRead) {.key = k, .copies = 1};
	return (ApCteRead) {.read = read, .found = found};
}

static void
ap_cte_test_inval(Oid relid, Relation index)
{
#ifdef SIFT_TESTING
	if (index)
		sift_col_test_inval(index);
	else if (sift_test_col_rel_inval)
		RelationCacheInvalidateEntry(relid);
#endif
}

/* op 304: Scope-specific PG/Sift catalog leaves */
static void
ap_d_scope_cat(ApScopeCatalog *a)
{
	uint64		sub = a->action;
	const uint64 *in = (const uint64 *) a->context;
	uint64		x0 = a->lookup, x1 = a->flags;
	void	   *p0 = a->object, *p1 = a->descriptor;

	if (sub == 1) {
		Relation	r = (Relation) p0;

		if (a->kind == 0) {
			const TupleConstr *cs = r->rd_att->constr;
			List	   *l = NIL;

			for (int i = 0; cs != NULL && i < cs->num_check; i++)
				if (cs->check[i].ccvalid && sift_check_enforced(&cs->check[i]))
					l = list_concat(l, make_ands_implicit((Expr *) stringToNode(cs->check[i].ccbin)));
			a->object = l;
		} else if (a->kind == 1) {
			*a = (ApScopeCatalog){
				.object = r->rd_index ? r->rd_index->indkey.values : NULL,
				.action = r->rd_rel->relam, .lookup = (uint8) r->rd_rel->relkind, .flags = (r->rd_index && r->rd_index->indisvalid && r->rd_index->indislive ? 1ULL : 0ULL) |
						  (r->rd_indam && r->rd_indam->amgettuple ? 2ULL : 0ULL) |
						  (r->rd_index ? ((uint64) (uint16) r->rd_index->indnkeyatts << 8) : 0ULL), .type_id = r->rd_index ? r->rd_index->indrelid : 0,
				.rows = (double) r->rd_rel->reltuples};
		} else if (a->kind == 5) {
			HeapTuple	tp = SearchSysCache1(CONSTROID, ObjectIdGetDatum((Oid) x0));
			bool ok = HeapTupleIsValid(tp) && ((Form_pg_constraint) GETSTRUCT(tp))->contype == CONSTRAINT_FOREIGN &&
					  ((Form_pg_constraint) GETSTRUCT(tp))->convalidated &&
					  !((Form_pg_constraint) GETSTRUCT(tp))->condeferrable &&
					  sift_pg_constraint_enforced((Form_pg_constraint) GETSTRUCT(tp));

			if (HeapTupleIsValid(tp))
				ReleaseSysCache(tp);
			a->action = ok;
		} else {
			TypeCacheEntry *tc = lookup_type_cache((Oid) x0, (int) x1);

			*a = (ApScopeCatalog) {
				.object = ((int) x1 & TYPECACHE_EQ_OPR_FINFO) != 0 ? &tc->eq_opr_finfo : &tc->cmp_proc_finfo,
				.descriptor = &tc->hash_proc_finfo,
				.action = tc->btree_opf,
				.lookup = (uint64) tc->eq_opr | ((uint64) tc->hash_proc << 32)
			};
		}
		return;
	}
	if (sub == 2) {
		if (p0 == NULL || x1 == 102) {
			if (x1 == 101 && !ap_union_inval_reg) {
				sift_syscache_register(RELOID, ap_union_ix_inval_cb, (Datum) 0);
				sift_syscache_register(AMOID, ap_union_ix_inval_cb, (Datum) 0);
				sift_syscache_register(CLAOID, ap_union_ix_inval_cb, (Datum) 0);
				ap_union_inval_reg = true;
			}
			if (x1 == 101)
				a->object = ActiveSnapshotSet() ? GetActiveSnapshot() : NULL;
			else if (x1 == 102)
				a->action = IsMVCCSnapshot((Snapshot) p0);
			else
				*a = (ApScopeCatalog){
					.action = sift_catalog()->scope_am, .lookup = sift_catalog()->col_am, .flags = SharedInvalidMessageCounter, .type_id = (uint64) GetCurrentCommandId(false) | (ActiveSnapshotSet() ? (UINT64_C(1) << 32) : 0) |
							  (TransactionIdIsValid(GetTopTransactionIdIfAny()) ? (UINT64_C(1) << 33) : 0) |
							  (IsolationIsSerializable() ? (UINT64_C(1) << 34) : 0)};
			return;
		}
		{
			ScanKeyData key[2];
			SysScanDesc sc;
			HeapTuple	tp;
			List	   *res = AP_U2P(in[2]);

			ScanKeyInit(&key[0], Anum_pg_depend_refclassid, BTEqualStrategyNumber, F_OIDEQ, ObjectIdGetDatum((Oid) x1));
			ScanKeyInit(&key[1], Anum_pg_depend_refobjid, BTEqualStrategyNumber, F_OIDEQ, ObjectIdGetDatum((Oid) in[0]));
			sc = systable_beginscan((Relation) p0, DependReferenceIndexId, true, NULL, 2, key);
			while (HeapTupleIsValid(tp = systable_getnext(sc)))
				if (((Form_pg_depend) GETSTRUCT(tp))->classid == (Oid) in[1])
					res = list_append_unique_oid(res, ((Form_pg_depend) GETSTRUCT(tp))->objid);
			systable_endscan(sc);
			a->object = res;
		}
		return;
	}
	if (sub == 3) {
		a->action = a->kind == 5 ? (uint64) sift_int_key((Oid) x0, (Datum) in[0]) : (uint64) DatumGetBool(DirectFunctionCall2(jsonb_eq, (Datum) in[0], (Datum) in[1]));
		return;
	}
	if (sub == 6) {
		if (a->kind == 1) {
			const SiftRsRtiSpan sp = sift_scope_rti_pool_add((SiftScopeRtiPool *) p0, AP_U2P(in[0]));

			a->action = sp.off;
			a->lookup = sp.len;
		} else if (a->kind == 3) {
			SiftRefusalCandidate cd = {.indexoid = (Oid) x0, .amoid = (Oid) in[0], .cube_ordinal = -1, .coverage = -1.0, .linked_ratio = -1.0};

			if (in[1] == 0)
				sift_agg_arm_candidate_priced("sift_scope", &cd, ap_u64_f64(in[2]), ap_u64_f64(in[3]));
			else
				sift_agg_arm_candidate_refused("sift_scope", &cd, AGG_REFUSE_DERIVED_SHAPE, AP_U2P(in[2]), true);
		} else if (a->kind == 5) {
			const uint64 b = x1;

			a->action = b == 2	? (sift_agg_tlist_add(p0, AP_U2P(in[0]), NULL, false), 0)
					  : b == 24 ? SIFT_U64_PTR(sift_rel_name((Oid) x0))
					  : b == 25 ? SIFT_U64_PTR(sift_func_name((Oid) x0))
					  : b == 26 ? (uint64) sift_rel_must_exist((Oid) x0)
								: SIFT_U64_PTR(RelationGetRelationName((Relation) p0));
		} else if (a->kind == 6) {
			const int	sc = (int) x1;

			a->action = sc == 13	 ? (uint64) agg_coll_det((Oid) x0)
					  : sc == 14 ? (uint64) agg_node_colls_det(p0)
					  : sc == 31 ? (uint64) sift_agg_guc_independent_io_type((Oid) x0)
					  : sc == 54 ? (uint64) sift_scope_rel_has_placeholder(p0, (Index) x0)
								 : SIFT_U64_PTR(sift_scope_base_expr_varnos(p0, p1));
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
	S1Io		io = {.subject = SIFT_U64_PTR(n), .input = c->arg, .mode = c->mode};

	if (n == NULL)
		return NULL;
	sift_ap_s1_call(c->entry, &io);
	return AP_U2P(io.out[0]);
}

static uint64
ap_s1_cb3(uint32 entry, uint64 a0, uint64 a1, uint64 a2, int64 i0)
{
	S1Io		io = {.subject = a0, .input = a1, .context = a2, .mode = i0};

	sift_ap_s1_call(entry, &io);
	return io.out[0];
}

static bool ap_s1_sq_next(SiftAggSource *s, SiftAggBatch *out) { return ap_s1_cb3(117, SIFT_U64_PTR(((ApS1QualSource *) s)->inner), SIFT_U64_PTR(((ApS1QualSource *) s)->rs), SIFT_U64_PTR(out), 0) != 0; }
static void ap_s1_sq_skip(SiftAggSource *s, const int64 *pk, const bool *pn) { if (((ApS1QualSource *) s)->inner->skip) ((ApS1QualSource *) s)->inner->skip(((ApS1QualSource *) s)->inner, pk, pn); }
static bool ap_s1_sq_fetch(SiftAggSource *s, uint64 tag, const AttrNumber *a, int n, Datum *v, bool *nu) { return ((ApS1QualSource *) s)->inner->fetch(((ApS1QualSource *) s)->inner, tag, a, n, v, nu); }
static void ap_s1_sq_close(SiftAggSource *s) { ((ApS1QualSource *) s)->inner->close(((ApS1QualSource *) s)->inner); }

static inline bool
ap_hyb_num_stored(Relation ix, const SiftColDef *d)
{
	return d->type == SIFT_COLT_NUMERIC && !sift_col_def_is_wide(d) && sift_store_ops_require(RelationGetRelid(ix), false)->hybrid->numeric_keys;
}

void
sift_ap_hyb_pathlist(PlannerInfo *r, RelOptInfo *rel, Index rti pg_attribute_unused(), RangeTblEntry *rte)
{
	ApHybPlanScratch sc = {0};
	S1Io		io = {.subject = SIFT_U64_PTR(r), .input = SIFT_U64_PTR(rel), .context = SIFT_U64_PTR(rte), .target = SIFT_U64_PTR(&sc)};

	sift_ap_s1_call(210, &io);
}

void
sift_ap_hyb_upper_paths(PlannerInfo *r, UpperRelationKind s, RelOptInfo *in, RelOptInfo *out, void *ex)
{
	if (s == UPPERREL_GROUP_AGG && in != NULL && in->reloptkind == RELOPT_BASEREL) {
		ApHybPlanScratch sc = {0};
		S1Io		io = {.subject = SIFT_U64_PTR(r), .input = SIFT_U64_PTR(in), .context = SIFT_U64_PTR(out), .target = SIFT_U64_PTR(ex), .data = SIFT_U64_PTR(&sc)};

		sift_ap_s1_call(211, &io);
	}
}

static pg_noinline void
ap_s1_compile_quals(ApStarPlan *a)
{
	void	   *p0 = a->plan, *p1 = a->input, *p2 = a->expression, *p3 = a->target;
	int			m = (int) a->kind;
	MemoryContext cx = p0 ? (MemoryContext) p0 : CurrentMemoryContext;
	MemoryContext old = m < 2 ? MemoryContextSwitchTo(cx) : NULL;
	SiftAggInput sc = *(const SiftAggInput *) p2;
	SiftAggVexpr vx;
	bool		ok = m == 2 ? sift_agg_vexpr_quals(cx, (const List *) p1, (Index) a->value, (ParamListInfo) p3, &sc, &vx)
		: (sift_store_ops_any() && sift_agg_vexpr_quals(cx, (const List *) p1, SIFT_AGG_BQ_RELID, NULL, &sc, &vx) && sc.nmasks == 0 && !vx.zone);

	if (m < 2)
		MemoryContextSwitchTo(old);
	if (m == 0 || m == 2)
		a->action = ok && (m == 2 || !p3 || vx.ninsets == 0);
	else if (ok) {
		*(SiftAggInput *) p2 = sc;
		a->plan = memcpy(MemoryContextAlloc(cx, sizeof(vx)), &vx, sizeof(vx));
	} else
		a->plan = NULL;
}

static void
ap_d_s1_plan(ApStarPlan *a)
{
	uint64		sub = a->action;
	void	   *p0 = a->plan, *p1 = a->input, *p2 = a->expression, *p3 = a->target;

	if (sub == 0) {
		ApS1MutCtx	mc = {(uint32) a->value, a->flags, a->kind};

		a->plan = expression_tree_mutator((Node *) p0, ap_s1_tree_mut, &mc);
	} else if (sub == 1) {
		const Param *pr = (const Param *) p0;
		EState	   *es = (EState *) p1;

		if (!es || !es->es_param_exec_vals) {
			a->action = a->kind ? 2 : 0;
			return;
		}
		if (es->es_param_exec_vals[pr->paramid].execPlan)
			ExecSetParamPlan(es->es_param_exec_vals[pr->paramid].execPlan, GetPerTupleExprContext(es));
		*a = (ApStarPlan) {.action = 1, .value = (uint64) es->es_param_exec_vals[pr->paramid].value, .flags = es->es_param_exec_vals[pr->paramid].isnull};
	} else if (sub == 2) {
		HeapTuple	tup = SearchSysCache1(AGGFNOID, ObjectIdGetDatum((Oid) a->value));
		Form_pg_aggregate ag;

		SIFT_INVARIANT(HeapTupleIsValid(tup), "cache lookup failed for aggregate %u", (Oid) a->value);
		ag = (Form_pg_aggregate) GETSTRUCT(tup);
		*a = (ApStarPlan) {.action = ag->aggtransfn, .value = ag->aggfinalfn, .flags = ag->aggcombinefn, .serialize_fn = ag->aggserialfn, .deserialize_fn = ag->aggdeserialfn, .transition_type = ag->aggtranstype};
		ReleaseSysCache(tup);
	} else if (sub == 3)
		ap_s1_compile_quals(a);
	else if (sub == 4) {
		Relation	ix = (Relation) p0;

		if (!ix)
			a->action = 0;
		else
			*a = (ApStarPlan) {.plan = ix->rd_index->indkey.values, .action = 1, .value = (uint64) IndexRelationGetNumberOfKeyAttributes(ix), .flags = ix->rd_indam->amsearcharray};
	} else if (sub == 6) {
		SiftAggSource *inner = (SiftAggSource *) p1;
		ApS1QualSource *q = MemoryContextAllocZero((MemoryContext) p0, sizeof(ApS1QualSource));

		*q = (ApS1QualSource) {.src = {.next = ap_s1_sq_next, .skip = inner->skip ? ap_s1_sq_skip : NULL, .fetch = ap_s1_sq_fetch, .close = ap_s1_sq_close}, .inner = inner, .rs = p2};
		a->plan = &q->src;
	} else if (sub == 10) {
		if (a->kind == 10)
			a->action = sift_agg_vexpr_filter((SiftVexprCtx *) p0, (const SiftAggVexpr *) p1, &(SiftAggBatch) {.n = (uint16) a->value, .col = (SiftVec *) p2, .mask = (const uint64 *) p3}, (uint64 *) a->relation);
		else {
			SiftAggCol	col = sift_agg_vatt_is_json((AttrNumber) a->attribute) ? sift_agg_spec_vatt_col((const SiftAggSpec *) p0, (AttrNumber) a->attribute, (Oid) a->value, 0) : sift_agg_elem_vatt_col((AttrNumber) a->attribute, (Oid) a->value);

			if ((Oid) a->value == NUMERICOID)
				col.scale = sift_agg_numeric_typmod_scale((int32) a->flags);
			*(SiftAggCol *) p1 = col;
		}
	} else if (sub == 11) {
		int64		k = a->kind;
		ApHybPlanScratch *sc = (ApHybPlanScratch *) p3;

		if (k == 0) {
			ScoreRefs	sr = {(Index) a->value, NIL};

			score_walker((Node *) p0, &sr);
			a->action = sr.found != NIL;
		} else if (k == 3) {
			Relation	cr = (Relation) p1;
			const SiftColDef *d = &sift_col_rel(cr)->schema->cols[sift_col_rel(cr)->first[(int) a->flags + 1]];

			a->action = a->attribute == 0
				? (1ULL | ((uint64) ((Oid) a->value == NUMERICOID && ap_hyb_num_stored(cr, d)) << 2) | ((uint64) sift_col_def_array_image(d) << 3) | ((uint64) sift_col_def_arrlen_head(d) << 4))
				: (uint64) (ap_hyb_num_stored(cr, d) && (IsA(p2, Param) || (IsA(p2, Const) && sift_col_numeric_key_fits(d->scale, ((Const *) p2)->constvalue))));
		} else if (k == 6) {
			List	   *ls = (List *) a->relation;
			bool		ok = sift_agg_compile_aggregate((PlannerInfo *) p0, (RelOptInfo *) p1, (RelOptInfo *) p2, list_nth(ls, 0), list_nth(ls, 1), a->attribute ? &sc->tsch : NULL, list_nth(ls, 2), &sc->spec, &sc->scan_tlist, &sc->group_exprs);

			*a = (ApStarPlan) {.plan = ok ? &sc->spec : NULL, .input = ok ? sc->scan_tlist : NULL, .expression = ok ? sc->group_exprs : NULL, .action = (uint64) ok | ((uint64) (ok && sift_agg_spec_reads_score(&sc->spec)) << 1)};
		} else
			*a = (ApStarPlan) {.plan = &sc->tsch, .input = &sc->spec, .expression = &sc->pk, .target = &sc->scan_tlist, .relation = &sc->group_exprs};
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
static SiftRing specs_memo_ring;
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
static SiftCatMemo legs_memo_ring;
static SiftScopeMemoRing ap_legs_ring = SIFT_SCOPE_MEMO_RING(ap_legs_memo);
static const SiftCacheKind ap_legs_kind = SIFT_SCOPE_MEMO_KIND("col_scope_legs", &ap_legs_ring);
static bool ap_legs_reg;

static PlannedStmt *
ap_replan(RawStmt *raw, const char *sql, Oid *types, int ntypes, ParamListInfo params)
{
	int			nest = NewGUCNestLevel();
	PlannedStmt *ag = NULL;

	PG_TRY();
	{
		(void) set_config_option("enable_seqscan", "off", PGC_USERSET, PGC_S_SESSION, GUC_ACTION_SAVE, true, 0, false);
		foreach_ptr(PlannedStmt, p2, pg_plan_queries(pg_analyze_and_rewrite_fixedparams(copyObject(raw), sql, types, ntypes, NULL), sql, CURSOR_OPT_PARALLEL_OK, params))
			if (p2->commandType == CMD_SELECT)
				ag = p2;
	}
	PG_FINALLY();
	{
		AtEOXact_GUC(false, nest);
	}
	PG_END_TRY();
	return ag;
}

static void
ap_explain_parse(FunctionCallInfo fcinfo, void **raw_out, void **sql_out)
{
	char	   *sql = text_to_cstring(PG_GETARG_TEXT_PP(0));
	List	   *ts = pg_parse_query(sql);
	RawStmt    *raw = list_length(ts) == 1 ? linitial_node(RawStmt, ts) : NULL;

	if (!raw || !(IsA(raw->stmt, SelectStmt) || IsA(raw->stmt, ExecuteStmt)))
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("sift.explain_why takes one SELECT statement or the EXECUTE of a prepared one"), errhint("Pass the text of a single SELECT, without a second statement; the SELECT of an INSERT, CREATE TABLE AS or a DELETE is explained by itself.")));
	*raw_out = raw;
	*sql_out = sql;
}

static void
ap_explain_prepared(const ExecuteStmt *es, const char *sql, void **out, int64 *nparams)
{
	PreparedStatement *en = FetchPreparedStatement(es->name, true);
	CachedPlanSource *ps = en->plansource;
	ParseState *pst = make_parsestate(NULL);
	EState	   *est = CreateExecutorState();
	ParamListInfo pm = makeParamList(ps->num_params);
	int			nest, i = 0;
	CachedPlan *cp;

	if (ps->commandTag != CMDTAG_SELECT)
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("sift.explain_why takes the EXECUTE of a prepared SELECT"), errhint("The prepared statement \"%s\" is not a SELECT.", es->name)));
	pst->p_sourcetext = sql;
	if (ps->num_params > 0 || es->params != NIL) {
		List	   *ex = copyObject(es->params);

		if (list_length(ex) != ps->num_params)
			ereport(ERROR, (errcode(ERRCODE_SYNTAX_ERROR), errmsg("wrong number of parameters for prepared statement \"%s\"", en->stmt_name), errdetail("Expected %d parameters but got %d.", ps->num_params, list_length(ex))));
		foreach_ptr(Node, nd, ex) {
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
	out[0] = ps->raw_parse_tree;
	out[1] = (void *) ps->query_string;
	out[2] = cp->stmt_list;
	out[3] = ps->param_types;
	out[4] = pm;
	out[5] = cp;
	out[6] = est;
	*nparams = ps->num_params;
}

static void
ap_define_refusal_gucs(void)
{
	sift_xact_callback(ap_pb_forget_arms_xact, NULL);
	sift_subxact_callback(ap_pb_forget_arms_subxact, NULL);
	DefineCustomBoolVariable("sift.explain_refusals", "Reports as a notice why a query kept the normal plan instead of Custom Scan (SiftAgg): the first reason each candidate path gave up for.", NULL, &sift_refuse_notice, false, PGC_USERSET, 0, NULL, ap_pb_assign_notice, NULL);
	DefineCustomBoolVariable("sift.count_refusals", "Counts in sift.stats() why queries kept the normal plan (refused.<slug>, limit.<id>), without the notice of sift.explain_refusals.", NULL, &sift_refuse_count, false, PGC_SUSET, 0, NULL, ap_pb_assign_count, NULL);
}

static PlannedStmt *
ap_planner_hook(Query *parse, const char *sql, int cursor_options, ParamListInfo params)
{
#if PG_VERSION_NUM >= 190000
	return cte_prev_planner_hook ? cte_prev_planner_hook(parse, sql, cursor_options, params, NULL) : standard_planner(parse, sql, cursor_options, params, NULL);
#else
	return cte_prev_planner_hook ? cte_prev_planner_hook(parse, sql, cursor_options, params) : standard_planner(parse, sql, cursor_options, params);
#endif
}

static List *
ap_cte_mark_scannable(Query *query, CteWalk *w)
{
	ScanWalk	sc = {.memo = w->memo, .rewrite = w, .mark_cte = ap_pb_mark_cte_cb};

	sift_cte_reads_scannable_walker((Node *) query, &sc);
	return w->memo->with_queries;
}

static PlannedStmt *
ap_adaptive_plan(Query *parse, const char *sql, int cursor_options, void *params, void *store, void *descriptor, void *context, void *parameters, void *environment)
{
#if PG_VERSION_NUM >= 190000
	return sift_agg_try_adaptive_key_plan(parse, sql, cursor_options, params, NULL, store, descriptor, context, parameters, environment, cte_runs_agg_scan);
#else
	return sift_agg_try_adaptive_key_plan(parse, sql, cursor_options, params, store, descriptor, context, parameters, environment, cte_runs_agg_scan);
#endif
}

static void
ap_qual_sel(const PlannedStmt *ps, List *qual, Oid rid, Index sri, double *selectivity, double *tuples)
{
	PlannerGlobal glob = {.type = T_PlannerGlobal};
	Query		parse = {.type = T_Query, .rtable = ps->rtable};
	PlannerInfo pr = {.type = T_PlannerInfo, .glob = &glob, .parse = &parse, .simple_rel_array_size = (int) sri + 1};
	HeapTuple	tp = SearchSysCache1(RELOID, ObjectIdGetDatum(rid));
	Form_pg_class rd = HeapTupleIsValid(tp) ? (Form_pg_class) GETSTRUCT(tp) : NULL;
	double		rt = rd ? Max((double) rd->reltuples, 0.0) : 0.0;
	RelOptInfo	ro = {.type = T_RelOptInfo, .reloptkind = RELOPT_BASEREL, .relid = sri, .relids = bms_make_singleton((int) sri), .rtekind = RTE_RELATION, .tuples = rt, .rows = rt, .pages = (BlockNumber) Max(rd ? rd->relpages : 1, 1)};
	RangeTblEntry **rtes = palloc0_array(RangeTblEntry *, pr.simple_rel_array_size);
	RelOptInfo **rels = palloc0_array(RelOptInfo *, pr.simple_rel_array_size);

	if (HeapTupleIsValid(tp))
		ReleaseSysCache(tp);
	rtes[sri] = rt_fetch(sri, ps->rtable);
	rels[sri] = &ro;
	pr.simple_rte_array = rtes;
	pr.simple_rel_array = rels;
	*selectivity = rd ? clauselist_selectivity(&pr, qual, (int) sri, JOIN_INNER, NULL) : 1.0;
	*tuples = rt;
	bms_free(ro.relids);
	pfree(rels);
	pfree(rtes);
}

void *
sift_ap_specs_memo(void)
{
	return ap_specs_memo;
}

void
sift_ap_specs_memo_register(void)
{
	sift_scope_memo_register(&ap_specs_reg, &ap_specs_kind);
}

void *
sift_ap_legs_memo(void)
{
	return ap_legs_memo;
}

void
sift_ap_card_zone(const void *stats, uint32 leaf, uint32 column, uint64 *out)
{
	SiftCardZone z = sift_card_zone(stats, leaf, column);

	out[0] = z.nnull;
	out[1] = z.flags;
	out[2] = (uint64) z.min;
	out[3] = (uint64) z.max;
}

AP_PG_CALL(sift_ap_specs_memo_next, (int *slot, SiftErrBuf *err),
		   *slot = SIFT_RING_SLOT(specs_memo_ring, lengthof(ap_specs_memo)))
AP_PG_CALL(sift_ap_legs_memo_begin, (uint64 *generation, SiftErrBuf *err),
		   *generation = sift_catmemo_begin(&legs_memo_ring))
AP_PG_CALL(sift_ap_legs_memo_valid, (uint64 generation, bool *valid, SiftErrBuf *err),
		   *valid = sift_catmemo_valid(&legs_memo_ring, generation))
AP_PG_CALL(sift_ap_legs_memo_next, (int *slot, SiftErrBuf *err),
		   sift_scope_memo_register(&ap_legs_reg, &ap_legs_kind); *slot = SIFT_CATMEMO_SLOT(legs_memo_ring, lengthof(ap_legs_memo)))

AP_PG_CALL(sift_ap_cte_index_relation, (ApCtePredicate *a, SiftErrBuf *err), a->predicate = SIFT_U64_PTR(sift_col_is_index((Relation) a->node) ? sift_col_plan_rel((Relation) a->node) : NULL))
AP_PG_CALL(sift_ap_cte_runs_agg, (ApCtePredicate *a, SiftErrBuf *err), a->predicate = ((ApAdaptiveCx *) a->node)->runs_agg((const PlannedStmt *) a->context))
AP_PG_CALL(sift_ap_cte_column_scale, (ApCtePredicate *a, SiftErrBuf *err), a->predicate = ap_cte_column_scale(AP_C(AggPlan, a->node), a->attribute))
AP_PG_CALL(sift_ap_cte_plan, (void *ac, void *query, void *plain, void **out, SiftErrBuf *err), *out = ap_cte_plan(ac, query, plain))
AP_PG_CALL(sift_ap_cte_plan_context, (void *ac, void **out, SiftErrBuf *err), *out = ((ApAdaptiveCx *) ac)->cx)
AP_PG_CALL(sift_ap_cte_memo_tables, (void *memo, SiftErrBuf *err), ap_cte_memo_tables(memo))
AP_PG_CALL(sift_ap_cte_read_enter, (void *memo, void *owner, void *cte, ApCteRead *out, SiftErrBuf *err), *out = ap_cte_read_enter(memo, owner, cte))
AP_PG_CALL(sift_ap_cte_mark, (void *walk, void *owner, void *cte, void *read, SiftErrBuf *err), ((ScanWalk *) walk)->mark_cte(owner, cte, read, ((ScanWalk *) walk)->rewrite))
AP_PG_CALL(sift_ap_cte_swap_relation_stats_hook, (get_relation_stats_hook_type hook, get_relation_stats_hook_type *out, SiftErrBuf *err), (*out = get_relation_stats_hook, get_relation_stats_hook = hook))
AP_PG_CALL(sift_ap_cte_member_col, (void *plan, int32 attno, void *column, SiftErrBuf *err), *AP_M(SiftAggCol, column) = sift_agg_member_col(&AP_M(AggPlan, plan)->spec, (AttrNumber) attno))
AP_PG_CALL(sift_ap_cte_datum_resolver, (void **out, SiftErrBuf *err), *out = (void *) ap_resolve_datum_col_c)
AP_PG_CALL(sift_ap_cte_unnest_elems, (void *plan, void *node, void **out, SiftErrBuf *err), *out = ap_unnest_elem_mut(node, &(ApUnnestMutCx) {plan, 0}))
AP_PG_CALL(sift_ap_cte_copy_att, (void *dst, int64 index, void *src, int64 attribute, SiftErrBuf *err), (AP_M(SiftStoreAtt, dst)[index] = AP_C(SiftStoreAtt, src)[attribute], AP_M(SiftStoreAtt, dst)[index].attno = (AttrNumber) (index + 1)))
AP_PG_CALL(sift_ap_cte_test_inval, (uint32 relid, void *index, SiftErrBuf *err), ap_cte_test_inval(relid, index))
AP_PG_CALL(sift_ap_scope_catalog, (ApScopeCatalog *a, SiftErrBuf *err), ap_d_scope_cat(a))
SiftStatus
sift_ap_star_plan(ApStarPlan *a, SiftErrBuf *err)
{
	uint64		sub = a->action;

	if (sub == 4 ||
		(sub == 1 && (a->input == NULL || ((EState *) a->input)->es_param_exec_vals == NULL ||
					  ((EState *) a->input)->es_param_exec_vals[((const Param *) a->plan)->paramid].execPlan == NULL)) ||
		(sub == 10 && a->kind != 8 && a->kind != 9 && a->kind != 10 && a->kind != 12) ||
		(sub == 11 && a->kind != 0 && a->kind != 3 && a->kind != 6)) {
		ap_d_s1_plan(a);
		return SIFT_STATUS_OK;
	}
	SIFT_LEAF_TRY(ap_d_s1_plan(a));
}
AP_PG_CALL(sift_ap_replan, (void *raw, void *sql, void *types, int ntypes, void *params, void **out, SiftErrBuf *err),
		   *out = ap_replan(raw, sql, types, ntypes, params))
AP_PG_CALL(sift_ap_explain_parse, (void *fcinfo, void **raw, void **sql, SiftErrBuf *err), ap_explain_parse(fcinfo, raw, sql))
AP_PG_CALL(sift_ap_explain_prepared, (const void *execute, const void *sql, void **out, int64 *nparams, SiftErrBuf *err),
		   ap_explain_prepared(execute, sql, out, nparams))
AP_PG_CALL(sift_ap_release_plan, (void *cached, void *estate, SiftErrBuf *err),
		   ReleaseCachedPlan(cached, CurrentResourceOwner); FreeExecutorState(estate))
AP_PG_CALL(sift_ap_refusal_notice, (const char *slug, const char *reason, int reason_len, const char *arm, int arm_len, const char *action, SiftErrBuf *err),
		   ereport(NOTICE, (errmsg("Sift aggregate candidate declined [%s] — %.*s", slug, reason_len, reason), errdetail("arm: %.*s", arm_len, arm), errhint("%s", action))))
AP_PG_CALL(sift_ap_define_refusal_gucs, (SiftErrBuf *err), ap_define_refusal_gucs())
AP_PG_CALL(sift_ap_scope_option_error, (const char *option, const char *problem, SiftErrBuf *err),
		   ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("invalid scope option \"%s\": %s", option, problem))))
AP_PG_CALL(sift_ap_planner_hook, (void *parse, const void *sql, int cursor_options, void *params, void **out, SiftErrBuf *err),
		   *out = ap_planner_hook(parse, sql, cursor_options, params))
AP_PG_CALL(sift_ap_cte_mark_scannable, (void *query, void *walk, void **out, SiftErrBuf *err), *out = ap_cte_mark_scannable(query, walk))
AP_PG_CALL(sift_ap_adaptive_plan, (void *parse, const void *sql, int cursor_options, void *params, void *store, void *descriptor, void *context, void *parameters, void *environment, void **out, SiftErrBuf *err),
		   *out = ap_adaptive_plan(parse, sql, cursor_options, params, store, descriptor, context, parameters, environment))
AP_PG_CALL(sift_ap_qual_sel, (const void *stmt, void *qual, uint32 relid, uint32 rti, double *selectivity, double *tuples, SiftErrBuf *err),
		   ap_qual_sel(stmt, qual, relid, rti, selectivity, tuples))
AP_PG_CALL(sift_ap_card_ensure_col, (void *stats, uint32 column, SiftErrBuf *err),
		   ((const SiftCardStatsView *) stats)->ensure_col(stats, column))
#include "catalog/pg_proc.h"
#include "agg/gen/gen.h"
static FunctionCallInfo
ap_gen_init_fn(Oid fn, Expr *e, FmgrInfo *fi, int nargs, Oid coll, AggState *as)
{
	FunctionCallInfo fc = palloc0(SizeForFunctionCallInfo(nargs));
	fmgr_info(fn, fi);
	if (e)
		fmgr_info_set_expr((Node *) e, fi);
	InitFunctionCallInfoData(*fc, fi, nargs, coll, (Node *) as, NULL);
	return fc;
}
static Datum
ap_gen_invoke(AggGen *gen, AggGenAgg *ga, FunctionCallInfo fc, bool is_final, bool switch_tmp, bool *isnull)
{
	MemoryContext old = switch_tmp ? MemoryContextSwitchTo(gen->tmp->ecxt_per_tuple_memory) : CurrentMemoryContext;
	Datum		res;
	gen->as->curpertrans = is_final ? NULL : &ga->pertrans;
	gen->as->curperagg = is_final ? &ga->peragg : NULL;
	gen->as->curaggcontext = ga->cx;
	fc->isnull = false;
	res = FunctionCallInvoke(fc);
	*isnull = fc->isnull;
	if (switch_tmp)
		MemoryContextSwitchTo(old);
	return res;
}
static void
ap_e_s1_gen(ApStarBuild *a)
{
	uint64		sub = a->action;
	AggGen	   *gen = (AggGen *) a->aggregate;
	AggGenAgg  *ga = (AggGenAgg *) a->context;
	if (sub == 0)
	{
		HeapTuple	tup = SearchSysCache1(AGGFNOID, ObjectIdGetDatum((Oid) a->final_fn));
		HeapTuple	proc = SearchSysCache1(PROCOID, ObjectIdGetDatum((Oid) a->final_fn));
		Form_pg_aggregate ag;
		bool		inull = true;
		Datum		txt;
		SIFT_INVARIANT(HeapTupleIsValid(tup) && HeapTupleIsValid(proc), "cache lookup failed for aggregate %u", (Oid) a->final_fn);
		ag = (Form_pg_aggregate) GETSTRUCT(tup);
		txt = SysCacheGetAttr(AGGFNOID, tup, Anum_pg_aggregate_agginitval, &inull);
		if (!inull)
			txt = PointerGetDatum(DatumGetTextPCopy(txt));
		*a = (ApStarBuild) {
			.action = ag->aggtransfn,
			.final_fn = ag->aggfinalfn,
			.combine_fn = ag->aggcombinefn,
			.serialize_fn = ag->aggserialfn,
			.deserialize_fn = ag->aggdeserialfn,
			.transition_type = ag->aggtranstype,
			.final_extra = ag->aggfinalextra,
			.owner = ((Form_pg_proc) GETSTRUCT(proc))->proowner,
			.kind = (int64) txt,
			.index = inull,
			.object_aggregate = OBJECT_AGGREGATE,
			.object_function = OBJECT_FUNCTION
		};
		ReleaseSysCache(proc);
		ReleaseSysCache(tup);
	}
	else if (sub == 7)
		a->aggregate = ap_gen_init_fn((Oid) a->final_fn, (Expr *) a->aggregate, (FmgrInfo *) a->context, (int) a->kind, (Oid) a->combine_fn, (AggState *) a->input);
	else if (sub == 8)
	{
		bool		nl = false;
		a->action = (uint64) ap_gen_invoke(gen, ga, (FunctionCallInfo) a->input, a->final_fn != 0, a->combine_fn != 0, &nl);
		a->final_fn = nl;
	}
	else if (sub == 9)
	{
		bool		rw = DatumIsReadWriteExpandedObject((Datum) a->final_fn, false, (int16) a->kind);
		a->action = rw && MemoryContextGetParent(DatumGetEOHP((Datum) a->final_fn)->eoh_context) == (MemoryContext) a->aggregate;
		a->final_fn = rw;
	}
	else if (sub == 2)
	{
		AggAcc	   *acc = (AggAcc *) a->input;
		bool		an = (acc->n & AGGGEN_NULL) != 0;
		ga->ffc->args[0].value = MakeExpandedObjectReadOnly((Datum) acc->v0, an, ga->tlen);
		ga->ffc->args[0].isnull = an;
		*a = (ApStarBuild) {.action = (uint64) ga->nfinal | ((uint64) ga->ndirect << 16) | ((uint64) ga->finalfn.fn_strict << 32), .final_fn = an, .combine_fn = 1};
	}
	else if (sub == 5)
	{
		SiftAggGroup *g = (SiftAggGroup *) a->aggregate;
		if (a->kind == 0)
			*a = (ApStarBuild) {
				.aggregate = &g->set[a->final_fn].plain[a->combine_fn],
				.action = (uint64) g->set[a->final_fn].nk | ((uint64) g->set[a->final_fn].plain_row << 32),
				.final_fn = g->set[a->final_fn].ht.capacity,
				.combine_fn = g->off[a->combine_fn]
			};
		else
		{
			uint32		nx = sift_ht_next_occupied(&g->set[a->final_fn].ht, (uint32) a->combine_fn);
			*a = nx < g->set[a->final_fn].ht.capacity ? (ApStarBuild) {.aggregate = sift_ht_ext(&g->set[a->final_fn].ht, &g->set[a->final_fn].ht.slots[nx]) + a->serialize_fn, .action = 1, .final_fn = nx} : (ApStarBuild) {0};
		}
	}
}
AP_PG_CALL(sift_ap_star_build, (ApStarBuild *a, SiftErrBuf *err), ap_e_s1_gen(a))
