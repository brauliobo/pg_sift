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
extern SiftStatus sift_rs_cte_member_att(void *arg, const void *expr, int *att, Oid *typid, SiftErrBuf *err);
extern SiftStatus sift_rs_cte_probe_stats(PlannerInfo *root, void *rte, AttrNumber att, void *stats, bool *out, SiftErrBuf *err);
extern SiftStatus sift_rs_cte_resolve_datum(void *cx, const void *expr, bool numeric, void *column, bool *out, SiftErrBuf *err);
#define sift_rs_union_ix_cache_inval_cb ((void (*)(void)) sift_vtbl_agg_plan_host_pg[404])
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
static int ap_member_vatt_cb(void *arg, const Expr *e, Oid *typid) {
	int att;
	SIFT_RS_CALL(NULL, sift_rs_cte_member_att(arg, e, &att, typid, &_sift_eb));
	return att;
}
static get_relation_stats_hook_type probe_once_prev = NULL;
static const VariableStatData *probe_subq_vd = NULL;
static const PlannerInfo *probe_subq_root = NULL;
static Oid probe_first_oid[16];
static const RelOptInfo *probe_first_rel[16];
static int probe_first_n = 0;

static bool ap_probe_once_stats_hook(PlannerInfo *r, RangeTblEntry *e, AttrNumber a, VariableStatData *v) {
	bool found = false;
	if (probe_once_prev == NULL) {
		if ((e->rtekind == RTE_SUBQUERY && !e->inh) || (e->rtekind == RTE_CTE && !e->self_reference)) {
			probe_subq_vd = v;
			probe_subq_root = r;
			return false;
		}
		bool from_subq = (v == probe_subq_vd && r != probe_subq_root);
		probe_subq_vd = NULL;
		probe_subq_root = NULL;
		if (from_subq || e->rtekind != RTE_RELATION || a <= 0)
			return false;
		RelOptInfo *rel = NULL;
		if (v != NULL && v->rel != NULL && r != NULL &&
			(int) v->rel->relid > 0 && (int) v->rel->relid < r->simple_rel_array_size &&
			r->simple_rte_array[v->rel->relid] == e)
			rel = v->rel;
		else if (r != NULL && r->simple_rte_array != NULL && r->simple_rel_array != NULL) {
			for (int i = 1; i < r->simple_rel_array_size; i++) {
				if (r->simple_rte_array[i] == e) {
					rel = r->simple_rel_array[i];
					break;
				}
			}
		}
		if (rel == NULL || rel->indexlist == NIL)
			return false;
		for (int i = 0; i < probe_first_n; i++) {
			if (probe_first_oid[i] == e->relid) {
				if (probe_first_rel[i] == rel)
					return false;
				goto slow;
			}
		}
		bool has_ordered = false;
		foreach_ptr(IndexOptInfo, idx, rel->indexlist) {
			if (idx->sortopfamily != NULL && idx->indpred == NIL) {
				has_ordered = true;
				break;
			}
		}
		if (!has_ordered)
			return false;
		SIFT_RS_CALL(NULL, sift_rs_cte_probe_stats(r, e, a, v, &found, &_sift_eb));
		if (!found && probe_first_n < 16) {
			probe_first_oid[probe_first_n] = e->relid;
			probe_first_rel[probe_first_n] = rel;
			probe_first_n++;
		}
		return found;
	}
slow:
	SIFT_RS_CALL(NULL, sift_rs_cte_probe_stats(r, e, a, v, &found, &_sift_eb));
	return found;
}
static bool ap_resolve_datum_col_c(void *c, const Expr *e, bool n, SiftAggCol *o) {
	bool resolved;
	SIFT_RS_CALL(NULL, sift_rs_cte_resolve_datum(c, e, n, o, &resolved, &_sift_eb));
	return resolved;
}

/* op 300: Irreducible Unnest & AggPlan leaves (rest handled in Rust ap_host_d) */
static void
ap_d_unnest_plan(ApUnnestPlan *a)
{
	uint64		sub = a->action;

	if (sub == 7) {
		SiftAggRel	ar = sift_agg_plan_rel(AP_C(AggPlan, a->root));

		a->kind = (int32) sift_agg_json_presence(&ar, AP_C(Expr, a->relation));
	} else if (sub == 11) {
		if (a->kind == 8) {
			AggPlan    *ap = AP_M(AggPlan, a->root);
			double		in_r = a->total;

			a->rows = sift_agg_granule_rows(ap->root, ap->rel, &ap->spec, sift_agg_plan_bound_scan(ap));
			a->startup = sift_agg_plan_read_share(ap, in_r);
		} else
			*AP_M(SiftAggCol, a->relation) = sift_agg_xdim_key_col(AP_C(SiftAggXDim, a->root), (int) a->attribute);
	}
}

static uint32
ap_cte_column_scale(const AggPlan *plan, int att)
{
	if (plan->sch.leaves != NULL)
		return (uint32) plan->sch.leaves->cols[plan->sch.att_first[att]].scale;
	return (uint32) plan->sch.atts[att - 1].scale;
}

/* op 302: Irreducible pl_cte SiftAggRel column leaves */
static uint64
ap_d_pl_cte_cols(ApCteColumns *a)
{
	AggPlan    *p = AP_M(AggPlan, a->plan);
	SiftAggCol *co = AP_M(SiftAggCol, a->column);
	const Expr *e = AP_C(Expr, a->expression);
	SiftAggRel	r = sift_agg_plan_rel(p);
	List	   *path = NIL;
	int			at = 0;
	bool		ok;
	const SiftColSchema *ls;

	r.numeric_paths = (a->kind == 2 || a->kind == 4) && a->numeric_paths != 0;
	if (a->kind == 0 || a->kind == 2)
		return a->kind == 0 ? sift_agg_json_type_col(&r, (const Var *) e, co) : sift_agg_json_read(&r, e, co);
	if (a->kind == 4) {
		ok = sift_agg_json_map_member(&r, e, co, &path);
		a->numeric_paths = SIFT_U64_PTR(path);
		return ok;
	}
	if (a->kind == 5) {
		if ((ok = sift_agg_json_doc_att(&r, e, &at))) {
			a->numeric_paths = (uint64) (int64) at;
			a->type_id = (uint64) (int64) sift_agg_unnest_group_of(&p->leaves, at, a->path != NULL ? strVal((Node *) a->path) : NULL);
		}
		return ok;
	}
	if (a->kind == 6) {
		ls = sift_agg_rel_leaves(&r);
		a->numeric_paths = ls != NULL && co->jleaf > 0 ? (uint64) ls->cols[co->jleaf - 1].store : 0;
		return ls != NULL && co->jleaf > 0 ? (uint64) (uint32) ls->cols[co->jleaf - 1].parent : (uint64) (uint32) -1;
	}
	if (a->kind == 7)
		return SIFT_U64_PTR(sift_agg_json_vars(&r, e, a->numeric_paths != 0, a->type_id != 0, ap_member_vatt_cb, p));
	a->numeric_paths = co->typid;
	return (uint64) (int64) sift_agg_col_input_attno(co);
}

/* op 303: pl_cte host/CTE ScanMemo leaves */
static void
ap_d_pl_cte_host(ApCteHost *a)
{
	uint64		sub = a->action;

	if (sub == 2 || sub == 3) {
			ApAdaptiveCx *ac = AP_M(ApAdaptiveCx, a->plan);
			bool		frc = sub == 2, sf = sift_agg_force;
			void	   *sv = frc ? sift_agg_arms_save() : NULL;
			PlannedStmt *volatile res = NULL;

			MemoryContextSwitchTo(ac->cx);
			if (frc)
				sift_agg_force = true;
			PG_TRY();
			{
				res = sift_hybrid_plan_base(SIFT_PLANNER_REPLAY(ac, (Query *) a->input));
			}
			PG_FINALLY();
			{
				if (frc)
					sift_agg_force = sf;
				MemoryContextSwitchTo(ac->caller);
			}
			PG_END_TRY();
			if (frc)
				sift_agg_arms_restore(sv, NULL, 0, res->planTree->total_cost, ((const PlannedStmt *) a->context)->planTree->total_cost);
			a->plan = res;
		} else if (sub == 4) {
			ApAdaptiveCx *ac = AP_M(ApAdaptiveCx, a->plan);

			a->plan = ac->cx;
			a->input = ac->caller;
		} else if (sub == 6) {
			ScanMemo   *m = AP_M(ScanMemo, a->plan);

			if (a->mode == 0 && m->ctes == NULL) {
				m->ctes = sift_cte_scan_memo_table("sift CTE dependencies", sizeof(CteKey), sizeof(CteRead));
				m->names = sift_cte_scan_memo_table("sift CTE names", sizeof(CteName), sizeof(ApNamedCte));
			} else if (a->mode == 2) {
				CteKey		k = {AP_C(Query, a->input), AP_C(CommonTableExpr, a->context)};
				bool		ex;
				CteRead    *rd = hash_search(m->ctes, &k, HASH_ENTER, &ex);

				if (!ex)
					*rd = (CteRead) {.key = k, .copies = 1};
				a->action = ex;
				a->plan = rd;
			}
		} else if (sub == 8)
			((ScanWalk *) a->plan)->mark_cte((Query *) a->input, (CommonTableExpr *) a->context, (CteRead *) a->target, ((ScanWalk *) a->plan)->rewrite);
		else if (sub == 9) {
			a->plan = (void *) get_relation_stats_hook;
			probe_subq_vd = NULL;
			probe_subq_root = NULL;
			probe_first_n = 0;
			if (a->mode != 0) {
				probe_once_prev = get_relation_stats_hook;
				get_relation_stats_hook = ap_probe_once_stats_hook;
			} else {
				probe_once_prev = NULL;
				get_relation_stats_hook = (get_relation_stats_hook_type) a->input;
			}
		} else if (sub == 13)
			*AP_M(SiftAggCol, a->input) = sift_agg_member_col(&AP_M(AggPlan, a->plan)->spec, (AttrNumber) a->kind);
		else if (sub == 15)
			a->plan = (void *) ap_resolve_datum_col_c;
		else if (sub == 16) {
			ApUnnestMutCx uc = {AP_M(AggPlan, a->plan), 0};

			a->plan = ap_unnest_elem_mut(AP_M(Node, a->input), &uc);
		} else if (sub == 18) {
			if (a->mode == 2) {
				SiftStoreAtt *dst = AP_M(SiftStoreAtt, a->input);

				dst[a->kind] = AP_C(SiftStoreAtt, a->context)[a->attribute];
				dst[a->kind].attno = (AttrNumber) (a->kind + 1);
			}
#ifdef SIFT_TESTING
			else if (a->mode == 4 && sift_test_col_rel_inval)
				RelationCacheInvalidateEntry((Oid) a->flags);
			else if (a->mode == 5)
				sift_col_test_inval((Relation) a->input);
#endif
		}
}

/* op 304: Scope-specific PG/Sift catalog & ScopePlan leaves */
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
				a->object = GetActiveSnapshot();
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
		if (a->kind == 3) {
			FmgrInfo	fl;
			ErrorSaveContext es = {T_ErrorSaveContext};
			Datum		d = 0;

			fmgr_info(F_DATE_IN, &fl);
			a->action = InputFunctionCallSafe(&fl, (char *) p0, InvalidOid, -1, (Node *) &es, &d) && !es.error_occurred;
			a->lookup = (uint64) d;
		} else if (a->kind == 4) {
			Interval	iv2 = {.time = (TimeOffset) in[2], .day = (int32) in[1], .month = (int32) in[0]};
			Datum		d = DirectFunctionCall2(timestamp_pl_interval, TimestampGetDatum((Timestamp) x0), IntervalPGetDatum(&iv2));

			a->action = (uint64) DatumGetTimestamp(d);
			a->lookup = (uint64) DirectFunctionCall1(timestamp_date, d);
		} else
			a->action = a->kind == 5 ? (uint64) sift_int_key((Oid) x0, (Datum) in[0]) : (uint64) DatumGetBool(DirectFunctionCall2(jsonb_eq, (Datum) in[0], (Datum) in[1]));
		return;
	}
	if (sub == 4) {
		const ScopePlan *p = (const ScopePlan *) p0;
		SiftStoreSchema sch;
		SiftAggRel	rel = {.relid = p->fact->relid, .reloid = p->spec.relid, .index = p->index, .ops = p->ops, .numeric_paths = true, .int_casts = p->ops->jsonb->int_casts};
		SiftAggCol	col = {0};
		List	   *keys = NIL;

		a->action = 0;
		if (p->index != NULL)
			rel.colrel = sift_col_rel(p->irel);
		else if (p->ops->schema(p->spec.relid, true, &sch))
			rel.table = &sch;
		else
			return;
		if (!(in[0] == 0 ? sift_agg_json_read(&rel, (const Expr *) p1, &col) : (sift_agg_json_read(&rel, (const Expr *) p1, &col) || sift_agg_json_map_member(&rel, (const Expr *) p1, &col, &keys))))
			return;
		*a = (ApScopeCatalog){.action = 1, .lookup = (uint64) (uint32) col.attno | ((uint64) (uint32) col.jleaf << 32), .flags = (uint64) col.typid |
									((uint64) (uint32) sift_agg_rel_leaves(&rel)->cols[col.jleaf - 1].store << 32), .type_id = (keys != NIL && sift_agg_rel_leaves(&rel)->cols[col.jleaf - 1].parent >= 0)
									? SIFT_U64_PTR(strVal(llast(keys)))
									: 0};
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

extern void sift_ap_hyb_init(void *scratch);
void
sift_ap_hyb_init(void *scratch)
{
	memset(scratch, 0, sizeof(ApHybPlanScratch));
}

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
	ApHybPlanScratch sc;
	S1Io		io = {.subject = SIFT_U64_PTR(r), .input = SIFT_U64_PTR(rel), .context = SIFT_U64_PTR(rte), .target = SIFT_U64_PTR(&sc)};

	sift_ap_s1_call(210, &io);
}

void
sift_ap_hyb_upper_paths(PlannerInfo *r, UpperRelationKind s, RelOptInfo *in, RelOptInfo *out, void *ex)
{
	if (s == UPPERREL_GROUP_AGG && in->reloptkind == RELOPT_BASEREL) {
		ApHybPlanScratch sc;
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
		a->input = (void *) ap_s1_sq_held_col;
	} else if (sub == 10) {
		if (a->kind == 8)
			a->action = sift_agg_join_for_clauses((PlannerInfo *) p0, (Relids) p1, ap_s1_star_clause_cb, p2);
		else if (a->kind == 9)
			sift_agg_fact_paths((PlannerInfo *) p0, (RelOptInfo *) p1, (RelOptInfo *) p2, ap_s1_star_compile_cb, ap_s1_star_add_cb, p3);
		else if (a->kind == 10)
			a->action = sift_agg_vexpr_filter((SiftVexprCtx *) p0, (const SiftAggVexpr *) p1, &(SiftAggBatch) {.n = (uint16) a->value, .col = (SiftVec *) p2, .mask = (const uint64 *) p3}, (uint64 *) a->relation);
		else if (a->kind == 12)
			a->plan = (void *) ((SiftAggBqCol) p1)(p2, &((const SiftAggInput *) p0)->col[a->value]);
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

static void
ap_d_pb_plan_refuse(ApPlanHooks *a)
{
	uint64		sub = a->action;
	uint64		k = a->hook;

	if (sub == 0) {
		if (k == 0) {
			int			nest = NewGUCNestLevel();
			PlannedStmt *ag = NULL;

			PG_TRY();
			{
				(void) set_config_option("enable_seqscan", "off", PGC_USERSET, PGC_S_SESSION, GUC_ACTION_SAVE, true, 0, false);
				foreach_ptr(PlannedStmt, p2, pg_plan_queries(pg_analyze_and_rewrite_fixedparams(copyObject(a->query), a->sql, a->statement, (int) a->kind, NULL), a->sql, CURSOR_OPT_PARALLEL_OK, a->store))
					if (p2->commandType == CMD_SELECT)
						ag = p2;
			}
			PG_FINALLY();
			{
				AtEOXact_GUC(false, nest);
			}
			PG_END_TRY();
			a->query = ag;
		} else if (k == 1) {
			FunctionCallInfo fcinfo = a->query;
			char	   *sql = text_to_cstring(PG_GETARG_TEXT_PP(0));
			List	   *ts = pg_parse_query(sql);
			RawStmt    *raw = list_length(ts) == 1 ? linitial_node(RawStmt, ts) : NULL;

			if (!raw || !(IsA(raw->stmt, SelectStmt) || IsA(raw->stmt, ExecuteStmt)))
				ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("sift.explain_why takes one SELECT statement or the EXECUTE of a prepared one"), errhint("Pass the text of a single SELECT, without a second statement; the SELECT of an INSERT, CREATE TABLE AS or a DELETE is explained by itself.")));
			a->query = raw;
			a->sql = sql;
		} else if (k == 2) {
			const ExecuteStmt *es = a->query;
			PreparedStatement *en = FetchPreparedStatement(es->name, true);
			CachedPlanSource *ps = en->plansource;
			ParseState *pst = make_parsestate(NULL);
			EState	   *est = CreateExecutorState();
			ParamListInfo pm = makeParamList(ps->num_params);
			int			nest, i = 0;
			CachedPlan *cp;

			if (ps->commandTag != CMDTAG_SELECT)
				ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("sift.explain_why takes the EXECUTE of a prepared SELECT"), errhint("The prepared statement \"%s\" is not a SELECT.", es->name)));
			pst->p_sourcetext = a->sql;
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
			*a = (ApPlanHooks) {.query = ps->raw_parse_tree, .sql = (void *) ps->query_string, .statement = cp->stmt_list, .store = ps->param_types, .descriptor = pm, .context = cp, .parameters = est, .kind = ps->num_params};
		} else if (k == 3) {
			ReleaseCachedPlan(a->query, CurrentResourceOwner);
			FreeExecutorState(a->sql);
		}
		return;
	}
	if (sub == 1) {
		if (k == 2)
			ereport(NOTICE, (errmsg("Sift aggregate candidate declined [%s] — %.*s", (const char *) a->query, (int) a->flags, (const char *) a->sql), errdetail("arm: %.*s", (int) a->count, (const char *) a->statement), errhint("%s", (const char *) a->store)));
		else if (k == 5) {
			sift_xact_callback((XactCallback) sift_ap_pb_cb(1), NULL);
			sift_subxact_callback((SubXactCallback) sift_ap_pb_cb(2), NULL);
			DefineCustomBoolVariable("sift.explain_refusals", "Reports as a notice why a query kept the normal plan instead of Custom Scan (SiftAgg): the first reason each candidate path gave up for.", NULL, &sift_refuse_notice, false, PGC_USERSET, 0, NULL, (GucBoolAssignHook) sift_ap_pb_cb(3), NULL);
			DefineCustomBoolVariable("sift.count_refusals", "Counts in sift.stats() why queries kept the normal plan (refused.<slug>, limit.<id>), without the notice of sift.explain_refusals.", NULL, &sift_refuse_count, false, PGC_SUSET, 0, NULL, (GucBoolAssignHook) sift_ap_pb_cb(4), NULL);
		} else
			ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("invalid scope option \"%s\": %s", (const char *) a->query, (const char *) a->sql)));
		return;
	}
	if (sub == 2) {
		if (k == 99)
			a->query = ap_specs_memo;
		else if (k == 98)
			sift_scope_memo_register(&ap_specs_reg, &ap_specs_kind);
		else if (k == 97)
			*a = (ApPlanHooks) {.query = ap_specs_memo, .action = SIFT_RING_SLOT(specs_memo_ring, lengthof(ap_specs_memo))};
		else if (k == 96)
			*a = (ApPlanHooks) {.query = ap_legs_memo, .action = sift_catmemo_begin(&legs_memo_ring)};
		else if (k == 95)
			a->action = sift_catmemo_valid(&legs_memo_ring, a->flags);
		else if (k == 94) {
			sift_scope_memo_register(&ap_legs_reg, &ap_legs_kind);
			*a = (ApPlanHooks) {.query = ap_legs_memo, .action = SIFT_CATMEMO_SLOT(legs_memo_ring, lengthof(ap_legs_memo))};
		}
		return;
	}
	if (sub == 3) {
		if (k == 0) {
#if PG_VERSION_NUM >= 190000
			a->query = cte_prev_planner_hook ? cte_prev_planner_hook(a->query, a->sql, (int) a->kind, a->statement, a->store) : standard_planner(a->query, a->sql, (int) a->kind, a->statement, a->store);
#else
			a->query = cte_prev_planner_hook ? cte_prev_planner_hook(a->query, a->sql, (int) a->kind, a->statement) : standard_planner(a->query, a->sql, (int) a->kind, a->statement);
#endif
		} else if (k == 1) {
			CteWalk    *w = a->sql;
			ScanWalk	sc = {.memo = w->memo, .rewrite = w, .mark_cte = (void (*) (Query *, CommonTableExpr *, CteRead *, CteWalk *)) sift_ap_pb_cb(6)};

			sift_cte_reads_scannable_walker(a->query, &sc);
			a->query = w->memo->with_queries;
		} else if (k == 3) {
#if PG_VERSION_NUM >= 190000
			a->query = sift_agg_try_adaptive_key_plan(a->query, a->sql, (int) a->kind, a->statement, (ExplainState *) (uintptr_t) a->flags, a->store, a->descriptor, a->context, a->parameters, a->environment, cte_runs_agg_scan);
#else
			a->query = sift_agg_try_adaptive_key_plan(a->query, a->sql, (int) a->kind, a->statement, a->store, a->descriptor, a->context, a->parameters, a->environment, cte_runs_agg_scan);
#endif
		}
		return;
	}
	if (k == 1) {
		const PlannedStmt *ps = a->query;
		Oid			rid = (Oid) a->count;
		Index		sri = (Index) a->flags;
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
		a->cost = rd ? clauselist_selectivity(&pr, a->sql, (int) sri, JOIN_INNER, NULL) : 1.0;
		a->rows = rt;
		bms_free(ro.relids);
		pfree(rels);
		pfree(rtes);
	} else if (k == 4) {
		SiftCardZone z = sift_card_zone(a->query, (uint32) a->flags, (uint32) a->count);

		*a = (ApPlanHooks) {.action = z.nnull, .hook = z.flags, .kind = z.min, .index = z.max};
	} else
		((const SiftCardStatsView *) a->query)->ensure_col(a->query, (uint32) a->flags);
}

AP_PG_CALL(sift_ap_unnest_plan, (ApUnnestPlan *a, SiftErrBuf *err), ap_d_unnest_plan(a))
AP_PG_CALL(sift_ap_cte_ext_piped, (ApCtePredicate *a, SiftErrBuf *err), a->predicate = sift_agg_ext_piped((const SiftAggExt *) a->node))
AP_PG_CALL(sift_ap_cte_index_relation, (ApCtePredicate *a, SiftErrBuf *err), a->predicate = SIFT_U64_PTR(sift_col_is_index((Relation) a->node) ? sift_col_plan_rel((Relation) a->node) : NULL))
AP_PG_CALL(sift_ap_cte_runs_agg, (ApCtePredicate *a, SiftErrBuf *err), a->predicate = ((ApAdaptiveCx *) a->node)->runs_agg((const PlannedStmt *) a->context))
AP_PG_CALL(sift_ap_cte_relation_stats, (ApCtePredicate *a, SiftErrBuf *err),
	a->predicate = ((get_relation_stats_hook_type) a->node)(
		(PlannerInfo *) a->context, (RangeTblEntry *) a->argument,
		(AttrNumber) a->attribute, (VariableStatData *) a->result))
AP_PG_CALL(sift_ap_cte_column_scale, (ApCtePredicate *a, SiftErrBuf *err), a->predicate = ap_cte_column_scale(AP_C(AggPlan, a->node), a->attribute))
AP_PG_CALL(sift_ap_cte_columns, (ApCteColumns *a, SiftErrBuf *err), a->kind = ap_d_pl_cte_cols(a))
AP_PG_CALL(sift_ap_cte_host, (ApCteHost *a, SiftErrBuf *err), ap_d_pl_cte_host(a))
AP_PG_CALL(sift_ap_scope_catalog, (ApScopeCatalog *a, SiftErrBuf *err), ap_d_scope_cat(a))
SiftStatus
sift_ap_star_plan(ApStarPlan *a, SiftErrBuf *err)
{
	SiftStatus	st;
	uint64		sub = a->action;

	if (sub == 4 ||
		(sub == 1 && (a->input == NULL || ((EState *) a->input)->es_param_exec_vals == NULL ||
					  ((EState *) a->input)->es_param_exec_vals[((const Param *) a->plan)->paramid].execPlan == NULL)) ||
		(sub == 10 && a->kind != 8 && a->kind != 9 && a->kind != 10 && a->kind != 12) ||
		(sub == 11 && a->kind != 0 && a->kind != 3 && a->kind != 6)) {
		ap_d_s1_plan(a);
		return SIFT_STATUS_OK;
	}
	SIFT_HOST_TRY(err, st) {
		ap_d_s1_plan(a);
	}
	SIFT_HOST_CATCH();
	return st;
}

SiftStatus
sift_ap_plan_hooks(ApPlanHooks *a, SiftErrBuf *err)
{
	SiftStatus	st;

	if (a->action == 2 || (a->action > 3 && a->hook == 4)) {
		ap_d_pb_plan_refuse(a);
		return SIFT_STATUS_OK;
	}
	SIFT_HOST_TRY(err, st) {
		ap_d_pb_plan_refuse(a);
	}
	SIFT_HOST_CATCH();
	return st;
}
