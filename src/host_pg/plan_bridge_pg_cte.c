/* host_pg/plan_bridge_pg_cte.c - CTE and grouping-sets PG leaf primitives. */
/* check-memory: allow-allocs planner leaf primitives follow query AST nodes, not table rows */
#include "postgres.h"
#include <math.h>
#include <stdalign.h>
#include "access/genam.h"
#include "access/htup_details.h"
#include "access/nbtree.h"
#include "access/relation.h"
#include "access/stratnum.h"
#include "access/table.h"
#include "catalog/namespace.h"
#include "catalog/pg_am_d.h"
#include "catalog/pg_index.h"
#include "catalog/pg_inherits.h"
#include "catalog/pg_type_d.h"
#include "commands/explain.h"
#include "datatype/timestamp.h"
#include "executor/nodeIndexscan.h"
#include "nodes/makefuncs.h"
#include "nodes/miscnodes.h"
#include "optimizer/clauses.h"
#include "optimizer/cost.h"
#include "optimizer/optimizer.h"
#include "optimizer/pathnode.h"
#include "optimizer/paths.h"
#include "optimizer/restrictinfo.h"
#include "optimizer/tlist.h"
#include "parser/parsetree.h"
#include "parser/scansup.h"
#include "utils/array.h"
#include "utils/builtins.h"
#include "utils/date.h"
#include "utils/datetime.h"
#include "utils/datum.h"
#include "utils/fmgroids.h"
#include "utils/fmgrprotos.h"
#include "utils/jsonb.h"
#include "utils/lsyscache.h"
#include "utils/numeric.h"
#include "utils/rangetypes.h"
#include "utils/ruleutils.h"
#include "utils/selfuncs.h"
#include "utils/snapmgr.h"
#include "utils/syscache.h"
#include "utils/typcache.h"
#include "agg/call_raises.h"
#include "agg/cost/card.h"
#include "agg/cost/cost.h"
#include "agg/cost/range_join_internal.h"
#include "agg/datum.h"
#include "agg/explain.h"
#include "agg/filter/eval.h"
#include "agg/filter/pg.h"
#include "agg/fuse/keys.h"
#include "agg/join/join.h"
#include "agg/join/pairs.h"
#include "agg/join/series_plan.h"
#include "agg/plan/cte/int.h"
#include "agg/plan/cte_read.h"
#include "agg/plan/cte_read_int.h"
#include "agg/plan/host_cb.h"
#include "agg/plan/int.h"
#include "agg/plan/join.h"
#include "agg/plan/part.h"
#include "agg/plan/qual.h"
#include "agg/plan/unnest.h"
#include "agg/qual/qual.h"
#include "agg/qual/step.h"
#include "agg/safety.h"
#include "agg/scan_src.h"
#include "agg/scope/ext.h"
#include "agg/scope/marker.h"
#include "agg/scope/scope.h"
#include "agg/settings.h"
#include "agg/sort_raises.h"
#include "agg/source_rel.h"
#include "agg/star/keys.h"
#include "agg/star/lazy_int.h"
#include "agg/star/run.h"
#include "agg/star/star.h"
#include "agg/stats.h"
#include "agg/unnest/exists.h"
#include "agg/unnest/path.h"
#include "agg/win/carry.h"
#include "agg/win/datebin_pg.h"
#include "agg/win/func.h"
#include "agg/win/window.h"
#include "bm25/planner/planner.h"
#include "col/scope/scope.h"
#include "core/calendar.h"
#include "core/catalog.h"
#include "core/derived.h"
#include "core/int_key.h"
#include "core/memtrack.h"
#include "core/opclass.h"
#include "core/store/ops.h"
#include "host_pg/plan_bridge.h"

typedef struct SiftPbLeafArgs
{
	void	   *p[8];
	uint64		u[8];
	int64		i[4];
	double		d[6];
} SiftPbLeafArgs;

typedef struct AdviceQual
{
	Relation	base;
	bool		remap;
	bool		valid;
} AdviceQual;

extern void sift_pb_mark_cte_cb(Query *q, CommonTableExpr *c, CteRead *r, CteWalk *w);
extern void sift_pb_leaf_op_cte(uint32 op, SiftPbLeafArgs *a);

static AggPlan pb_cur_plan;
static int32 pb_cte_bc[64], pb_cte_be[64];

static bool
pb_is_agg_node(const Plan *p, const void *arg)
{
	return IsA(p, CustomScan) && (arg == NULL ? sift_is_agg_scan_excl_join_filter((const CustomScan *) p) : sift_is_agg_family_scan((const CustomScan *) p));
}

static bool
pb_is_par_app(const Plan *p, const void *arg pg_attribute_unused())
{
	return (IsA(p, Append) || IsA(p, MergeAppend)) && p->parallel_aware;
}

#if PG_VERSION_NUM >= 190000
#define CTE_PLAN_ARGS(a) (a)->p[0], (a)->p[1], (int) (a)->i[0], (a)->p[2], (ExplainState *) (uintptr_t) (a)->u[7]
#else
#define CTE_PLAN_ARGS(a) (a)->p[0], (a)->p[1], (int) (a)->i[0], (a)->p[2]
#endif

static void
op_cte(SiftPbLeafArgs *a)
{
	CteWalk    *w = a->p[1];

	switch (a->u[0])
	{
		case 0:
			a->u[0] = sift_agg_stmt_has_node(a->p[0], pb_is_agg_node, NULL);
			return;
		case 1:
			a->u[0] = (uint64) sift_agg_stmt_has_node(a->p[0], pb_is_agg_node, NULL) | ((uint64) sift_agg_stmt_has_node(a->p[0], pb_is_agg_node, (void *) 1) << 1) | ((uint64) sift_agg_scope_planned(a->p[0]) << 2) | ((uint64) sift_agg_stmt_has_node(a->p[0], pb_is_par_app, NULL) << 3);
			return;
		case 2:
			a->p[0] = cte_prev_planner_hook ? cte_prev_planner_hook(CTE_PLAN_ARGS(a)) : standard_planner(CTE_PLAN_ARGS(a));
			return;
		case 3:
			sift_cte_move_readers(a->p[0]);
			return;
		case 4:
			a->p[0] = sift_mem_allocset_create(a->p[0], pnstrdup(a->p[1], (Size) a->u[1]));
			return;
		case 5:
			{
				ScanWalk	sc = {.memo = w->memo, .rewrite = w, .mark_cte = sift_pb_mark_cte_cb};

				w->top = a->p[0];
				w->scope_only = a->u[1] != 0;
				w->proof_cx = NULL;
				w->folded_cache = NULL;
				if (w->union_collapsed && w->keep_materialized != NIL)
				{
					list_free(w->keep_materialized);
					w->keep_materialized = sift_cte_prepare_filters(a->p[0], false);
				}
				sift_cte_reads_scannable_walker(a->p[0], &sc);
				a->p[0] = w->memo->with_queries;
				return;
			}
		case 6:
			{
				CommonTableExpr *cte = a->p[1];
				CteRead    *rd = a->p[2];
				CteWalk    *wk = a->p[3];

				if (list_member_ptr(wk->keep_materialized, cte))
				{
					a->u[0] = 0;
					return;
				}
				if (sift_cte_keep_shared_non_scope_dim(cte, rd, wk))
				{
					cte->ctematerialized = CTEMaterializeAlways;
					rd->inlined = false;
					a->u[0] = 0;
					return;
				}
				int			n = list_length(rd->body_copies), i = 0;
				int32	   *bc = n <= 64 ? pb_cte_bc : palloc((Size) n * sizeof(int32));
				int32	   *be = n <= 64 ? pb_cte_be : palloc((Size) n * sizeof(int32));

				foreach_ptr(const CteCopies, e, rd->body_copies)
				{
					bc[i] = e->copies;
					be[i++] = e->read->expanded_copies;
				}
				*a = (SiftPbLeafArgs) {.p = {bc, be, cte->ctequery}, .u = {1}, .i = {rd->copies, n}};
				return;
			}
		case 7:
			{
				Query	   *q = a->p[0], *body;
				CommonTableExpr *cte = a->p[1];
				CteRead    *rd = a->p[2];
				CteWalk    *wk = a->p[3];
				int			mc = (int) a->i[0], copies = 0;
				bool		pagg = (a->u[1] & 1) != 0, er = (a->u[1] & 2) != 0;
				List	   *bar = NIL, *fn = NIL, *df = NIL, *es = NIL;
				bool		sh = false, sk = false, le = false, fwr = false, ns = false;

				body = castNode(Query, cte->ctequery);
				if (!wk->scope_only && !cte->cterecursive && cte->ctematerialized != CTEMaterializeNever && (cte->cterefcount > 1 || cte->ctematerialized == CTEMaterializeAlways) && !(cte->cterefcount > 1 && pagg) && body->commandType == CMD_SELECT && body->rowMarks == NIL && !sift_cte_needs_materialization(body, rd->deps, cte->cterefcount > 1) && (rd->scannable || rd->mat_agg_producer) && cte->cterefcount <= mc)
				{
					MemoryContext oc = sift_cte_enter_proof_cx(wk);

					if (!(sift_agg_scope && sift_cte_dimension_candidate(cte, wk->top)) && sift_cte_prepare_safe_queries(wk->top, q, body, rd->deps, rd->raises_below, wk->safe_queries, &es, &fwr))
					{
						bool		ub = wk->union_collapsed || (body->setOperations && sift_cte_union_all(body->setOperations));

						sh = sift_cte_readers_raise_alike(wk->top, q, cte, wk->folded_cache, ub ? SIFT_CTE_READERS_UNION : SIFT_CTE_READERS_TAKE_OR_EVALUATE, mc, &copies, es, fwr, &ns, wk->join_origins ? &wk->full_join_order_needed : NULL, &bar, &fn, &df);
					}
					MemoryContextSwitchTo(oc);
					if (sh)
						wk->serial_append_needed |= ns;
					list_free(es);
				}
				if (!sh && !rd->scannable)
				{
					MemoryContext oc = sift_cte_enter_proof_cx(wk);

					sk = sift_cte_scope_key(cte, q, wk->top, wk->safe_queries, wk->folded_cache);
					MemoryContextSwitchTo(oc);
				}
				bool		mat = !wk->scope_only && !sh && !sk && !cte->cterecursive && cte->ctematerialized == CTEMaterializeNever && cte->cterefcount > 1 && pagg && (rd->scannable || rd->mat_agg_producer) && !rd->raises && !rd->raises_below && !contain_volatile_functions((Node *) body);

				if (!wk->scope_only && !sh && !sk && !mat && (wk->share_lateral || !wk->lateral_share_eligible))
				{
					MemoryContext oc = sift_cte_enter_proof_cx(wk);

					le = sift_cte_lateral_share_eligible(cte, q, wk->top, rd);
					MemoryContextSwitchTo(oc);
				}
				if (le)
					wk->lateral_share_eligible = true;
				bool		ref = false;

				if (sh || sk)
				{
					wk->found++;
					wk->scope_keys += sk;
					cte->ctematerialized = CTEMaterializeNever;
					if (sh)
					{
						wk->safe_queries = lappend(wk->safe_queries, body);
						wk->keep_materialized = list_concat_unique_ptr(wk->keep_materialized, bar);
						wk->fence_rtes = list_concat_unique_ptr(wk->fence_rtes, fn);
						wk->deferred_fence_rtes = list_concat_unique_ptr(wk->deferred_fence_rtes, df);
						wk->hoist_reads = lappend(wk->hoist_reads, rd);
					}
				}
				else if (mat)
				{
					wk->found++;
					wk->materialized_agg = true;
					cte->ctematerialized = CTEMaterializeAlways;
				}
				else if (wk->share_lateral && le)
				{
					wk->found++;
					wk->materialized_lateral = true;
					wk->shared_lateral_names = lappend(wk->shared_lateral_names, cte->ctename);
					cte->ctematerialized = CTEMaterializeAlways;
				}
				else
					ref = er && !wk->scope_only && rd->scannable && !sift_cte_inlined(cte) && cte->cterefcount > 1 && !body->hasAggs && body->groupClause == NIL && body->groupingSets == NIL && body->havingQual == NULL;
				rd->inlined = sift_cte_inlined(cte);
				if (sh && rd->inlined)
				{
					rd->expanded_copies = copies;
					if (copies > 1)
						foreach_ptr(const CteCopies, e, rd->body_copies)
							e->read->expanded_copies += (copies - 1) * e->copies;
				}
				list_free(bar);
				list_free(fn);
				list_free(df);
				a->u[0] = ref;
				return;
			}
		case 8:
			{
				const CteWalk *wk = a->p[0];

				*a = (SiftPbLeafArgs) {.u = {(uint64) wk->union_collapsed | ((uint64) wk->serial_append_needed << 1) | ((uint64) wk->full_join_order_needed << 2) | ((uint64) (wk->union_exact_bounded && !wk->union_raising_rels) << 3) | ((uint64) wk->materialized_agg << 4) | ((uint64) (!wk->union_raising_rels) << 5) | ((uint64) wk->scope_dimensions << 6) | ((uint64) wk->plain_dimension << 7) | ((uint64) wk->materialized_lateral << 8)}, .i = {wk->found, wk->scope_keys, wk->hoisted}};
				return;
			}
		case 10:
			if (((CteWalk *) a->p[3])->full_join_order_needed)
				sift_cte_tag_join_inputs(a->p[0], ((CteWalk *) a->p[3])->join_origins);
			sift_cte_move_readers(a->p[0]);
			a->p[0] = sift_hybrid_plan_base(CTE_PLAN_ARGS(a));
			return;
		case 11:
			{
				Bitmapset  *h = sift_cte_hit_deferred_fences(a->p[0], (int) a->i[0]);

				*a = (SiftPbLeafArgs) {.p = {h}, .i = {h ? bms_num_members(h) : 0}};
				return;
			}
		case 12:
			{
				Query	   *pq = a->p[2];

				sift_cte_wrap_deferred_fences(a->p[0], a->p[1]);
				if (a->u[1])
				{
					sift_cte_tag_deferred_fences(a->p[0], a->p[1]);
					pq = copyObject(a->p[2]);
					sift_cte_restore_deferred_fences(a->p[0]);
				}
				bms_free(a->p[1]);
				a->p[0] = pq;
				return;
			}
		case 13:
			{
				List	   *fn = sift_cte_collect_deferred_fences(a->p[0], w->deferred_fence_rtes);
				Query	   *q = a->p[0];

				list_free(w->deferred_fence_rtes);
				w->deferred_fence_rtes = NIL;
				if (fn)
				{
					sift_cte_tag_deferred_fences(fn, NULL);
					q = copyObject(a->p[0]);
					sift_cte_restore_deferred_fences(fn);
				}
				*a = (SiftPbLeafArgs) {.p = {q, fn}};
				return;
			}
		case 14:
			a->u[0] = sift_cte_same_join_order(a->p[0], a->p[1], ((CteWalk *) a->p[2])->join_origins);
			return;
		case 15:
			a->u[0] = sift_agg_union_scans_safe(a->p[0], w->union_raising_rels, a->u[1] != 0);
			return;
		case 16:
			sift_cte_tag_join_inputs(a->p[0], w->join_origins);
			return;
		case 17:
			a->p[0] = sift_mem_allocset_create(a->p[0], a->p[1]);
			return;
		case 18:
			w->keep_materialized = sift_cte_prepare_filters(a->p[0], true);
			w->union_collapsed = sift_agg_union_cte_collapse(a->p[0], &w->union_raising_rels, &w->union_exact_bounded);
			return;
		case 19:
			{
				List	   *vl = NIL;

				a->u[0] = sift_cte_resolve_rte_values_rows(a->p[0], a->p[1], a->p[2], 0, &vl);
				a->p[0] = vl;
				return;
			}
		case 20:
			{
				Query	   *cp = a->p[0];
				const RangeTblEntry *rt = a->p[1];
				RangeTblEntry *vr = makeNode(RangeTblEntry);

				*vr = (RangeTblEntry) {.type = T_RangeTblEntry, .rtekind = RTE_VALUES, .values_lists = a->p[2], .coltypes = copyObject(rt->coltypes), .coltypmods = copyObject(rt->coltypmods), .colcollations = copyObject(rt->colcollations), .alias = copyObject(rt->alias), .eref = copyObject(rt->eref), .inFromCl = rt->inFromCl};
				list_nth_cell(cp->rtable, (int) a->i[0])->ptr_value = vr;
				return;
			}
		case 21:
			a->p[0] = sift_agg_try_adaptive_key_plan(CTE_PLAN_ARGS(a), a->p[3], a->p[4], a->p[5], a->p[6], a->p[7], cte_runs_agg_scan);
			return;
		case 22:
			a->u[0] = sift_cte_swapped_join_order(a->p[0], a->p[1], ((CteWalk *) a->p[2])->join_origins);
			return;
		case 23:
			a->u[0] = sift_cte_fact_has_competing_index(a->p[0], a->p[1]);
			return;
		case 24:
			{
				CteWalk    *lw = palloc0(sizeof(*lw));

				lw->memo = a->p[1];
				lw->join_origins = a->p[2];
				lw->share_lateral = true;
				lw->keep_materialized = sift_cte_prepare_filters(a->p[0], true);
				a->p[0] = lw;
				return;
			}
		case 25:
			a->d[0] = sift_cte_tuplestore_cost(a->p[0], w->shared_lateral_names);
			return;
		case 26:
			{
				int			ma = 0;

				a->u[0] = sift_agg_union_buckets_rewrite(a->p[0], &ma);
				a->i[0] = ma;
				return;
			}
		case 27:
			a->p[0] = sift_hybrid_plan_base(CTE_PLAN_ARGS(a));
			return;
		case 28:
			a->u[0] = ((const Query *) a->p[0])->rowMarks != NIL;
			return;
		case 29:
			{
				CommonTableExpr *cte = a->p[1];
				CteWalk    *wk = a->p[2];
				CteKey		key = {a->p[0], cte};
				CteDimension kd;

				if (!hash_search(wk->memo->ctes, &key, HASH_FIND, NULL) || list_member_ptr(wk->keep_materialized, cte))
				{
					a->u[0] = 0;
					return;
				}
				MemoryContext oc = sift_cte_enter_proof_cx(wk);

				kd = sift_cte_quiet_dimension(cte, wk->top, a->p[0], wk->safe_queries, wk->folded_cache);
				MemoryContextSwitchTo(oc);
				if (kd == CTE_DIMENSION_NONE)
				{
					a->u[0] = 0;
					return;
				}
				wk->scope_dimensions = true;
				if (a->u[1])
				{
					wk->plain_dimension |= kd == CTE_DIMENSION_PLAIN;
					cte->ctematerialized = CTEMaterializeNever;
					wk->found++;
				}
				a->u[0] = 1;
				return;
			}
		case 30:
			{
				if (w->proof_cx)
					MemoryContextDelete(w->proof_cx);
				w->proof_cx = NULL;
				w->folded_cache = NULL;
				list_free(w->memo->with_queries);
				w->memo->with_queries = NIL;
				list_free(w->keep_materialized);
				w->keep_materialized = NIL;
				if (!a->u[1])
				{
					foreach_ptr(CteRead, rd, w->hoist_reads)
						sift_cte_hoist_in_body_and_deps(a->p[0], unconstify(Query *, rd->key.owner), rd->key.cte, rd->deps, &w->hoisted);
					list_free(w->hoist_reads);
					w->hoist_reads = NIL;
					foreach_ptr(RangeTblEntry, rt, w->fence_rtes)
						sift_cte_wrap_rte_offset_zero(rt);
					list_free(w->fence_rtes);
					w->fence_rtes = NIL;
				}
				if (w->memo->ctes)
				{
					HASH_SEQ_STATUS sq;
					CteRead    *rd;

					hash_seq_init(&sq, w->memo->ctes);
					while ((rd = hash_seq_search(&sq)) != NULL)
						if (rd->body_copy_index)
						{
							list_free(rd->body_copies);
							hash_destroy(rd->body_copy_index);
						}
					hash_destroy(w->memo->ctes);
					hash_destroy(w->memo->names);
					w->memo->ctes = w->memo->names = NULL;
				}
				return;
			}
		case 31:
			{
				CteWalk    *aw = palloc0(sizeof(*aw));

				aw->memo = ((CteWalk *) a->p[0])->memo;
				a->p[0] = aw;
				return;
			}
	}
}

static Node *
pb_advice_qual(Node *n, void *arg)
{
	AdviceQual *q = arg;

	if (!n)
		return NULL;
	if (IsA(n, Var))
	{
		Var		   *v = copyObject(castNode(Var, n));
		int			na = RelationGetDescr(q->base)->natts;

		if (v->varlevelsup != 0 || v->varattno <= 0 || (q->remap && v->varattno > na))
			q->valid = false;
		else if (q->remap && q->base->rd_index)
			v->varattno = q->base->rd_index->indkey.values[v->varattno - 1];
		q->valid &= v->varattno > 0;
		v->varno = v->varnosyn = 1;
		v->varattnosyn = v->varattno;
		return (Node *) v;
	}
	if (IsA(n, Param) || IsA(n, SubPlan))
		q->valid = false;
	return expression_tree_mutator(n, pb_advice_qual, q);
}

static uint64
pb_members_flags(const AggPlan *p, bool ok)
{
	bool		mp = false, rz = false;

	foreach_ptr(List, m, p->spec.jmembers)
	{
		Oid			ty = (Oid) intVal(lthird(m));
		bool		bc = ty == BOOLOID && IsA(llast(m), Const);

		mp |= !p->ops->jsonb->path_casts && !bc;
		rz |= ty != TEXTOID && !bc;
	}
	return 1 | ((uint64) ok << 1) | ((uint64) mp << 2) | ((uint64) (p->ops->jsonb && p->ops->jsonb->int_casts) << 3) | ((uint64) (p->ops->jsonb && p->ops->jsonb->exact_values) << 4) | ((uint64) rz << 5) | ((uint64) (p->spec.vqual != NIL || p->spec.nfilters > 0 || p->spec.ext != NULL || p->text != NULL) << 6);
}

static void
op_gsets(SiftPbLeafArgs *a)
{
	switch (a->u[0])
	{
		case 0:
			a->u[0] = agg_aggref_raises(a->p[1]) || agg_query_expr_may_raise(a->p[0], a->p[2]);
			return;
		case 1:
			a->p[0] = deparse_context_for(get_rel_name((Oid) a->u[1]), (Oid) a->u[1]);
			return;
		case 2:
			{
				Relation	b = a->p[0];
				int			at = (int) a->i[0];
				bool		ix = b->rd_index != NULL;
				Oid			ho = ix ? b->rd_index->indrelid : RelationGetRelid(b);

				if (at <= 0 || at > RelationGetDescr(b)->natts || (ix && b->rd_index->indkey.values[at - 1] <= 0))
				{
					a->p[0] = NULL;
					return;
				}
				a->p[0] = get_attname(ho, ix ? b->rd_index->indkey.values[at - 1] : at, true);
				a->u[1] = TupleDescAttr(RelationGetDescr(b), at - 1)->atttypid;
				return;
			}
		case 3:
		case 4:
			{
				AdviceQual	q = {.base = a->p[0], .remap = a->u[0] == 3, .valid = true};
				Node	   *an = pb_advice_qual((Node *) make_ands_explicit(a->p[1]), &q);
				char	   *dp = q.valid && (a->u[0] == 3 || sift_derived_predicate_ok(a->p[1], true)) ? deparse_expression(an, a->p[2], false, false) : NULL;
				char	   *vn = NULL;

				if (a->u[0] == 4 && dp)
					foreach_node(Var, v, pull_var_clause(a->p[1], 0))
						if ((vn = get_attname((Oid) a->u[1], v->varattno, true)) != NULL)
							break;
				a->p[0] = dp;
				a->p[1] = vn;
				return;
			}
		case 5:
			a->p[0] = quote_qualified_identifier(get_namespace_name(get_rel_namespace((Oid) a->u[1])), get_rel_name((Oid) a->u[1]));
			return;
		case 6:
			a->p[0] = quote_literal_cstr(pnstrdup(a->p[0], (Size) a->u[1]));
			return;
		case 7:
			{
				const AggPlan *p = a->p[0];
				RelOptInfo *dm = a->p[1];
				const RangeTblEntry *rt = planner_rt_fetch(dm->relid, p->root);
				Oid			tb = planner_rt_fetch(p->rel->relid, p->root)->relid, mt, mc;
				AttrNumber	fa = (AttrNumber) a->i[0], mb = (AttrNumber) a->i[1], ky = 0;
				int32		tm;

				foreach_ptr(RestrictInfo, r, dm->baserestrictinfo)
				{
					const OpExpr *op = IsA(r->clause, OpExpr) && list_length(((const OpExpr *) r->clause)->args) == 2 ? (const OpExpr *) r->clause : NULL;
					const Expr *l = op ? linitial(op->args) : NULL, *ri = op ? lsecond(op->args) : NULL;
					const Var  *v = l && IsA(l, Var) ? (const Var *) l : ri && IsA(ri, Var) ? (const Var *) ri : NULL;
					const Expr *vl = (const Expr *) v == l ? ri : l;

					if (v && IsA(vl, Const) && !((const Const *) vl)->constisnull && v->varno == dm->relid && v->varattno > 0 && v->varattno != mb && (sift_scope_word_type(v->vartype) || !sift_keymap_column_refusal(v->vartype, v->varcollid)) && get_op_opfamily_strategy(op->opno, sift_default_btree_opfamily(v->vartype)) == BTEqualStrategyNumber)
					{
						ky = v->varattno;
						break;
					}
				}
				if (ky <= 0)
					foreach_node(SortGroupClause, g, p->root->parse->groupClause)
					{
						const Var  *v = sift_agg_plain_var((Node *) get_sortgroupclause_expr(g, p->root->processed_tlist));

						if (v && v->varno == dm->relid && v->varattno > 0 && v->varattno != mb && (sift_scope_word_type(v->vartype) || !sift_keymap_column_refusal(v->vartype, v->varcollid)))
						{
							ky = v->varattno;
							break;
						}
					}
				if (!rt || rt->rtekind != RTE_RELATION || fa <= 0 || mb <= 0 || ky <= 0)
					return;
				get_atttypetypmodcoll(rt->relid, mb, &mt, &tm, &mc);
				if (!sift_scope_word_type(mt) && sift_keymap_column_refusal(mt, mc))
					return;
				sift_stats_index_advice(tb, "scope_join_missing", (int64) p->rel->rows, psprintf("CREATE INDEX ON %s USING sift_scope (%s) WITH (pairs = %s)", quote_qualified_identifier(get_namespace_name(get_rel_namespace(tb)), get_rel_name(tb)), quote_identifier(get_attname(tb, fa, false)), quote_literal_cstr(psprintf("%s(%s, %s)", quote_qualified_identifier(get_namespace_name(get_rel_namespace(rt->relid)), get_rel_name(rt->relid)), quote_identifier(get_attname(rt->relid, mb, false)), quote_identifier(get_attname(rt->relid, ky, false))))));
				return;
			}
		case 8:
			a->u[0] = agg_query_one_row(a->p[0]);
			return;
		case 9:
			a->u[0] = agg_node_may_raise(a->p[0]);
			return;
		case 10:
			{
				Aggref	   *sm = copyObject(a->p[0]);
				OpExpr	   *pr = copyObject(a->p[1]);

				linitial_node(TargetEntry, sm->args)->expr = copyObject(a->p[2]);
				pr->args = a->u[1] ? list_make2(sm, copyObject(a->p[3])) : list_make2(copyObject(a->p[3]), sm);
				a->p[0] = pr;
				return;
			}
		case 11:
			a->u[0] = sift_is_score_expr(a->p[0], (Index) a->u[1], NULL);
			return;
		case 12:
			a->p[0] = sift_agg_source_open(((const SiftAggRelSource *) a->p[0])->reloid, ((const SiftAggRelSource *) a->p[0])->is_table, AccessShareLock, NULL);
			return;
		case 13:
			pb_cur_plan = (AggPlan) {.root = a->p[0], .rel = a->p[1], .out = a->p[2], .batch_ok = true, .members = a->u[1] != 0, .numeric_paths = true};
			if (!sift_agg_plan_bind(&pb_cur_plan, a->p[3], a->p[4]))
			{
				a->u[0] = 0;
				return;
			}
			pb_cur_plan.check_path_avg = pb_cur_plan.ops->zone && pb_cur_plan.ops->jsonb && pb_cur_plan.ops->jsonb->float8_paths_bounded;
			a->u[0] = pb_members_flags(&pb_cur_plan, sift_agg_compile_on(&pb_cur_plan, a->p[5], a->p[6]));
			a->p[0] = &pb_cur_plan;
			return;
		case 14:
			{
				AggPlan    *p = a->p[0];
				GroupPathExtraData *ex = a->p[3];
				List	   *hv = ex ? (List *) ex->havingQual : NIL;

				sift_agg_add_group_path(p, a->p[1], a->p[2], hv);
				if (a->u[1] && !sift_agg_outputs_as_written(p, (const Node *) hv))
				{
					AggPlan		pp = {.root = p->root, .rel = p->rel, .out = p->out, .batch_ok = true, .members = p->members, .numeric_paths = true, .no_rewrite = true, .par_only = true};

					if (sift_agg_plan_bind(&pp, a->p[4], a->p[5]))
					{
						pp.check_path_avg = p->check_path_avg;
						if (sift_agg_compile_on(&pp, ex, a->p[2]))
							sift_agg_add_group_path(&pp, a->p[1], a->p[2], hv);
					}
				}
				return;
			}
		case 15:
			sift_agg_source_close(a->p[0], ((const SiftAggRelSource *) a->p[1])->is_table, NoLock);
			return;
		case 16:
			{
				pb_cur_plan = (AggPlan) {.root = a->p[0], .rel = a->p[1], .out = a->p[2], .score_ok = true, .members = a->u[1] != 0, .no_rewrite = true};
				if (a->p[5])
				{
					pb_cur_plan.relid = planner_rt_fetch(pb_cur_plan.rel->relid, pb_cur_plan.root)->relid;
					pb_cur_plan.ops = sift_store_ops_for_oid(pb_cur_plan.relid, true);
					pb_cur_plan.is_table = true;
					pb_cur_plan.sch = *(const SiftStoreSchema *) a->p[5];
				}
				else
				{
					pb_cur_plan.relid = ((IndexOptInfo *) a->p[3])->indexoid;
					pb_cur_plan.index = a->p[3];
					sift_agg_plan_index(&pb_cur_plan, a->p[4]);
				}
				a->u[0] = pb_cur_plan.ops && sift_agg_compile_head(&pb_cur_plan, a->p[6], a->p[7]) ? pb_members_flags(&pb_cur_plan, true) : 0;
				a->p[0] = &pb_cur_plan;
				return;
			}
		case 17:
			*(SiftAggSpec *) a->p[1] = ((AggPlan *) a->p[0])->spec;
			*(List **) a->p[2] = ((AggPlan *) a->p[0])->scan_tlist;
			return;
		case 18:
			{
				AggPlan    *p = a->p[0];
				List	   *br = NIL, *ar = NIL;
				IndexOptInfo *ix;

				if (p->rel->reloptkind != RELOPT_BASEREL || !(ix = sift_agg_text_match(p->rel, a->p[1], &br)) || (p->text && ix != p->text) || Max(list_length(p->text_queries), 1) * list_length(br) > a->i[0])
				{
					a->u[0] = 0;
					return;
				}
				foreach_node(List, am, p->text ? p->text_queries : list_make1(NIL))
					foreach_ptr(Expr, q, br)
						ar = lappend(ar, lappend(list_copy(am), q));
				p->text = ix;
				p->text_queries = ar;
				p->text_quals = lappend(p->text_quals, a->p[1]);
				a->u[0] = 1;
				return;
			}
		case 19:
			{
				AggPlan    *p = a->p[0];

				if (sift_agg_spec_reads_score(&p->spec) && (!p->text || list_length(p->text_queries) != 1))
				{
					a->u[0] = 0;
					return;
				}
				if (p->text && p->xseed && p->xseed->unnest)
				{
					a->u[0] = 0;
					return;
				}
				if (p->text)
				{
					p->spec.text_indexoid = p->text->indexoid;
					p->spec.text_queries = p->text_queries;
				}
				a->u[0] = 1;
				return;
			}
		case 20:
			{
				bool		mx = false;

				a->u[0] = ((AggPlan *) a->p[0])->score_ok && a->p[1] && sift_is_score_expr(a->p[1], ((AggPlan *) a->p[0])->rel->relid, &mx) && !mx;
				if (a->u[0])
					*(SiftAggCol *) a->p[2] = (SiftAggCol) {.attno = SIFT_AGG_SCORE_ATTNO, .typid = FLOAT4OID};
				return;
			}
	}
}

void
sift_pb_leaf_op_cte(uint32 op, SiftPbLeafArgs *a)
{
	if (op == 1021)
		op_cte(a);
	else
		op_gsets(a);
}
