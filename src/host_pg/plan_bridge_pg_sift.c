/* host_pg/plan_bridge_pg_sift.c - Sift-call and range-join PG leaf primitives. */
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
#include <stdalign.h>
#include "access/genam.h"
#include "access/nbtree.h"
#include "access/relation.h"
#include "access/stratnum.h"
#include "catalog/pg_am_d.h"
#include "commands/explain.h"
#include "datatype/timestamp.h"
#include "executor/nodeIndexscan.h"
#include "nodes/miscnodes.h"
#include "optimizer/restrictinfo.h"
#include "optimizer/tlist.h"
#include "parser/scansup.h"
#include "utils/datetime.h"
#include "utils/datum.h"
#include "utils/jsonb.h"
#include "utils/numeric.h"
#include "utils/rangetypes.h"
#include "utils/ruleutils.h"
#include "utils/snapmgr.h"
#include "utils/typcache.h"
#include "agg/call_raises.h"
#include "agg/cost/range_join_internal.h"
#include "agg/datum.h"
#include "agg/explain.h"
#include "agg/filter/eval.h"
#include "agg/filter/pg.h"
#include "agg/join/join.h"
#include "agg/join/pairs.h"
#include "agg/join/series_plan.h"
#include "agg/plan/cte/int.h"
#include "agg/plan/cte_read.h"
#include "agg/plan/cte_read_int.h"
#include "agg/plan/join.h"
#include "agg/plan/unnest.h"
#include "agg/qual/qual.h"
#include "agg/qual/step.h"
#include "agg/scan_src.h"
#include "agg/scope/ext.h"
#include "agg/scope/marker.h"
#include "agg/settings.h"
#include "agg/sort_raises.h"
#include "agg/star/keys.h"
#include "agg/star/lazy_int.h"
#include "agg/star/run.h"
#include "agg/star/star.h"
#include "agg/unnest/exists.h"
#include "agg/unnest/path.h"
#include "agg/win/carry.h"
#include "agg/win/datebin_pg.h"
#include "agg/win/func.h"
#include "agg/win/window.h"
#include "bm25/planner/planner.h"
#include "core/calendar.h"
#include "core/derived.h"
#include "core/memtrack.h"
#include "core/opclass.h"

typedef struct SiftPbLeafArgs
{
	void	   *p[8];
	uint64		u[8];
	int64		i[4];
	double		d[6];
} SiftPbLeafArgs;

extern void sift_pb_leaf_op_sift(uint32 op, SiftPbLeafArgs *a);

static SiftPbLeafArgs
op_sift_call_a(SiftPbLeafArgs *a)
{
	switch (a->u[0])
	{
		case 0: return (SiftPbLeafArgs) {.u = {sift_agg_nulled_placeholder(a->p[0], a->p[1])}};
		case 1: return (SiftPbLeafArgs) {.u = {agg_query_has_rls(a->p[0]) || !agg_rel_security_ok(a->p[0], a->p[1]) || sift_agg_reads_other_score(a->p[0], (Index) a->u[1])}};
		case 2: return (SiftPbLeafArgs) {.u = {sift_agg_rte_stored(a->p[2]) && sift_agg_rel_has_source(a->p[0], a->p[1])}};
		case 3: return (SiftPbLeafArgs) {.u = {(uint64) agg_rel_security_ok(a->p[0], a->p[1]) | ((uint64) sift_agg_rte_stored(a->p[2]) << 1)}};
		case 4: return (SiftPbLeafArgs) {.p = {(void *) sift_pg_catalog_opname((Oid) a->u[1], (Oid) a->u[2])}, .u = {sift_text_bytes_equal((Oid) a->u[3])}};
		case 5: return (SiftPbLeafArgs) {.p = {sift_strip_relabel(a->p[0]), a->p[1] ? sift_strip_relabel(a->p[1]) : NULL}};
		case 6: return (SiftPbLeafArgs) {.u = {sift_base_type((Oid) a->u[1])}};
		case 8: return (SiftPbLeafArgs) {.u = {sift_collate_is_c((Oid) a->u[1])}};
		case 9: return (SiftPbLeafArgs) {.u = {sift_tbl_is_f1_oid(IndexGetRelation((Oid) a->u[1], false))}};
		case 10: return (SiftPbLeafArgs) {.u = {sift_agg_const_array_len(a->p[0])}};
		case 11: return (SiftPbLeafArgs) {.u = {sift_agg_rel_scannable((Oid) a->u[1])}};
		case 12: return (SiftPbLeafArgs) {.u = {sift_agg_index_owned(a->p[0])}};
		case 13: return (SiftPbLeafArgs) {.d = {sift_agg_unforced(a->d[0])}};
		case 14: return (SiftPbLeafArgs) {.d = {sift_agg_par_participants((int) a->i[0])}};
		case 18: return (SiftPbLeafArgs) {.i = {sift_argext_aggref_dir(a->p[0])}};
		case 21: return (SiftPbLeafArgs) {.u = {(uint64) sift_agg_class((Oid) a->u[1]), (uint64) sift_dkey_datum_type((Oid) a->u[1]) | ((uint64) sift_agg_arg_val_type((Oid) a->u[1]) << 1)}};
		case 22: return (SiftPbLeafArgs) {.u = {(uint64) sift_agg_class((Oid) a->u[1]), (uint64) sift_dkey_datum_type((Oid) a->u[1]) | ((uint64) sift_agg_arg_val_type((Oid) a->u[1]) << 1) | ((uint64) sift_agg_path_avg_needs_check(a->p[0]) << 2)}};
		case 23: return (SiftPbLeafArgs) {.u = {agg_refused_at(a->p[0], (AggRefusal) a->u[1], a->p[1])}};
		case 24: return (SiftPbLeafArgs) {.p = {find_all_inheritors((Oid) a->u[1], AccessShareLock, NULL)}};
		case 25: return (SiftPbLeafArgs) {.p = {(void *) (uintptr_t) sift_pt_run(16, NULL, NULL, SIFT_U64S(SIFT_U64(a->p[0]), SIFT_U64(a->p[1])))}};
		case 26: return (SiftPbLeafArgs) {.u = {(uint64) (a->u[1] ? sift_agg_class((Oid) a->u[1]) : 0)}, .i = {agg_index_col(a->p[0], (AttrNumber) a->i[0])}};
		case 28: return (SiftPbLeafArgs) {.u = {agg_node_has_extern_param(a->p[0])}};
		case 31: return (SiftPbLeafArgs) {.u = {agg_rte_has_rls(a->p[0], a->p[1])}};
		case 34: return (SiftPbLeafArgs) {.p = {(void *) sift_agg_rel_card_view((Oid) a->u[1], a->u[2] != 0)}};
		case 39: return (SiftPbLeafArgs) {.i = {sift_agg_rel_card_leaf((Oid) a->u[1], (int) a->i[0])}};
		case 42: return (SiftPbLeafArgs) {.i = {sift_agg_table_lead((Oid) a->u[1])}};
		case 43: return (SiftPbLeafArgs) {.d = {sift_store_ops_for_oid((Oid) a->u[1], false) && sift_store_ops_for_oid((Oid) a->u[1], false)->range_prune ? sift_store_ops_for_oid((Oid) a->u[1], false)->range_prune((Oid) a->u[1], a->p[0]) : 1.0}};
		case 47: return (SiftPbLeafArgs) {.u = {sift_store_ops_may_own((Oid) a->u[1], false)}};
		case 49: return (SiftPbLeafArgs) {.u = {sift_store_ops_for_oid((Oid) a->u[1], a->u[2] != 0) && sift_store_ops_for_oid((Oid) a->u[1], a->u[2] != 0)->cached_open && sift_store_ops_for_oid((Oid) a->u[1], a->u[2] != 0)->cached_open((Oid) a->u[1])}};
		case 52: return (SiftPbLeafArgs) {.u = {IS_DUMMY_REL((RelOptInfo *) a->p[0])}};
		case 53: return (sift_agg_spec_free(a->p[0]), (SiftPbLeafArgs) {0});
		case 56: return (SiftPbLeafArgs) {.i = {(sift_store_ops_for_oid(((const IndexOptInfo *) a->p[0])->indexoid, false) && sift_store_ops_for_oid(((const IndexOptInfo *) a->p[0])->indexoid, false)->order && sift_store_ops_for_oid(((const IndexOptInfo *) a->p[0])->indexoid, false)->order->lead_att(((const IndexOptInfo *) a->p[0])->indexoid, false) > 0 && sift_store_ops_for_oid(((const IndexOptInfo *) a->p[0])->indexoid, false)->order->lead_att(((const IndexOptInfo *) a->p[0])->indexoid, false) <= ((const IndexOptInfo *) a->p[0])->ncolumns) ? ((const IndexOptInfo *) a->p[0])->indexkeys[sift_store_ops_for_oid(((const IndexOptInfo *) a->p[0])->indexoid, false)->order->lead_att(((const IndexOptInfo *) a->p[0])->indexoid, false) - 1] : 0}};
		case 57: return (SiftPbLeafArgs) {.u = {agg_node_has_param(a->p[0])}};
		case 61: return (SiftPbLeafArgs) {.d = {sift_agg_index_addr_frac((Oid) a->u[1])}};
		case 63: return (SiftPbLeafArgs) {.d = {sift_agg_preagg_granule_cells(a->p[0], a->p[1], a->p[2], a->d[0])}};
		case 65: return (SiftPbLeafArgs) {.u = {exprType(a->p[0]) == exprType(a->p[1]) || sift_int_pair(exprType(a->p[0]), exprType(a->p[1]))}};
		case 66: return (SiftPbLeafArgs) {.u = {sift_node_hash(a->p[0])}};
		case 67: return (SiftPbLeafArgs) {.p = {sift_agg_bq_pg_clauses(a->p[0], a->p[1])}};
		default: return (SiftPbLeafArgs) {.u = {0xDEAD}};
	}
}

static void
op_sift_call(SiftPbLeafArgs *a)
{
	SiftPbLeafArgs r = op_sift_call_a(a);

	if (r.u[0] != 0xDEAD)
	{
		*a = r;
		return;
	}
	switch (a->u[0])
	{
		case 7:
			{
				const CustomScan *cs = a->p[0];
				Oid			po = InvalidOid, dp = InvalidOid, dl = InvalidOid, ss = InvalidOid;
				List	   *so = NIL;

				po = sift_agg_proj_sort_derived_oid(cs);
				if (sift_is_scope_scan(cs) && cs->custom_private)
				{
					const List *scopes = (const List *) linitial(cs->custom_private);

					foreach_ptr(List, scope, scopes)
					{
						ScopeSpec  *sc = sift_agg_scope_spec_unpack(scope);

						if (sc && OidIsValid(sc->summary_oid))
							so = lappend_oid(so, sc->summary_oid);
					}
				}
				if (sift_has_agg_spec(cs) && cs->custom_private)
				{
					SiftAggSpec *sp = sift_agg_spec_unpack(cs->custom_private, NULL);

					if (sp)
					{
						dp = sp->derived_preagg;
						dl = sp->derived_list_preagg;
						ss = sp->route ? sp->route->summary_oid : InvalidOid;
						sift_agg_spec_free(sp);
					}
				}
				*a = (SiftPbLeafArgs) {.p = {so}, .u = {po, dp, dl, ss}};
				return;
			}
		case 15:
			{
				SiftAggSpec *sp = ((const CustomScan *) a->p[0])->custom_private ? sift_agg_spec_unpack(((const CustomScan *) a->p[0])->custom_private, NULL) : NULL;
				double		f = -1.0;

				if (sp && sp->ext && sp->ext->unnest && sp->ext->elem.group_leaf >= 0 && !sp->ext->elem.image)
				{
					const SiftCardStatsView *vw = sift_agg_rel_card_view(sp->relid, sp->is_table);
					const SiftColCardStats *cl = vw ? sift_card_col(vw, (uint32) sp->ext->elem.group_leaf) : NULL;

					if (cl && cl->total_rows > 0)
						f = sift_card_mean(cl) * (1.0 - (double) cl->null_rows / cl->total_rows);
				}
				sift_agg_spec_free(sp);
				a->d[0] = f;
				return;
			}
		case 16:
			{
				double		ca = 0.0, cb = 0.0;
				int			da = sift_plan_disabled(a->p[0], &ca), db = sift_plan_disabled(a->p[1], &cb);

				*a = (SiftPbLeafArgs) {.i = {da, db}, .d = {ca, cb}};
				return;
			}
		case 17:
			{
				const AggPlan *p = a->p[0];
				SiftAggScopeRoute *r = p->spec.route;
				double		sv = r ? r->share : -1.0, kp = sift_agg_plan_read_share(p, a->d[0]);

				if (r)
					r->share = sv;
				*a = (SiftPbLeafArgs) {.p = {(void *) (r ? r->why : p->route_why)}, .u = {p->scan != NULL, p->index ? p->index->indexoid : p->relid}, .i = {(int64) p->spec.key_runs}, .d = {kp, p->scan ? p->scan->rows_in_units : 0.0, p->scan ? p->scan->granule_rows : 1.0, p->spec.key_share}};
				return;
			}
		case 19:
			{
				SiftAggKind k = 0;

				a->u[0] = sift_agg_ext_kind(a->p[0], (Oid) a->u[1], &k);
				a->u[1] = (uint64) k;
				return;
			}
		case 20:
			((SiftAggCall *) a->p[0])->kind = (SiftAggKind) a->u[1];
			((SiftAggCall *) a->p[0])->sep = ((const Const *) a->p[1])->constisnull ? NULL : DatumGetTextPP(((const Const *) a->p[1])->constvalue);
			return;
		case 27:
			{
				const IndexOptInfo *ix = a->p[0];
				int			ic = agg_index_col(ix, (AttrNumber) a->i[0]);
				int			lf = ic >= 0 ? sift_agg_card_leaf(ix, ic) : -1;
				const SiftCardStatsView *vw = ix->hypothetical ? NULL : sift_agg_rel_card_view(ix->indexoid, false);
				const SiftColCardStats *cs = lf >= 0 && vw ? sift_card_col(vw, (uint32) lf) : NULL;
				const Const *c = a->p[1];
				text	   *t = cs && (cs->flags & SIFT_CSTAT_HAS_MSTATS) && !c->constisnull && (c->consttype == TEXTOID || c->consttype == VARCHAROID) ? DatumGetTextPP(c->constvalue) : NULL;

				*a = t ? (SiftPbLeafArgs) {.u = {1, sift_mstats_hash_bytes(VARDATA_ANY(t), (uint32) VARSIZE_ANY_EXHDR(t))}, .i = {lf}} : (SiftPbLeafArgs) {0};
				return;
			}
		case 29:
			{
				const Node *e = a->p[0];
				const IndexOptInfo *ix = a->p[1];
				bool		ab = is_notclause(e) && IsA(get_notclausearg(e), OpExpr);
				const Node *in = ab ? (const Node *) get_notclausearg(e) : e;
				const OpExpr *op = IsA(in, OpExpr) ? (const OpExpr *) in : NULL;
				const NullTest *nt = IsA(in, NullTest) ? (const NullTest *) in : NULL;
				const Const *k = op && list_length(op->args) == 2 && get_opcode(op->opno) == F_JSONB_EXISTS && IsA(lsecond(op->args), Const) ? lsecond(op->args) : NULL;
				const Var  *dc = NULL;
				const char *ky = NULL;

				if (k && !k->constisnull)
					dc = (const Var *) sift_strip_relabel(linitial(op->args)), ky = TextDatumGetCString(k->constvalue);
				else if (nt && !nt->argisrow && nt->nulltesttype == IS_NOT_NULL && sift_agg_json_member(nt->arg, true, &dc, &ky))
					dc = (const Var *) sift_strip_relabel((Node *) dc);
				int			cl = ky && ix && dc && IsA(dc, Var) && dc->varno == (Index) a->u[1] && !dc->varlevelsup && dc->vartype == JSONBOID ? agg_index_col(ix, dc->varattno) : -1;
				const SiftStoreOps *ops = cl >= 0 ? sift_store_ops_for_oid(ix->indexoid, false) : NULL;
				int			lf = ops && ops->jsonb && ops->jsonb->key_leaf ? ops->jsonb->key_leaf(ix->indexoid, false, cl + 1, list_make1(makeString(pstrdup(ky)))) : -1;

				*a = (SiftPbLeafArgs) {.u = {lf >= 0, ab}, .i = {lf}};
				return;
			}
		case 30:
			{
				SiftAggCardQuery *q = a->p[0];
				int			np = (int) a->u[1], nv = (int) a->u[2];
				const size_t (*offs)[2] = a->p[5];

				memset(q, 0, sizeof(*q));
				q->q.preds = q->preds;
				q->q.npreds = (uint32) np;
				q->q.lead_col = -1;
				q->q.has_uncovered = a->p[3] != NULL;
				q->rest = a->p[3];
				q->nvals = q->cap = (uint32) nv;
				q->vals = nv > 0 ? memcpy(palloc((Size) nv * sizeof(uint64)), a->p[2], (Size) nv * sizeof(uint64)) : NULL;
				for (int i = 0; i < np; i++)
				{
					q->preds[i] = ((const SiftCardPred *) a->p[1])[i];
					q->eq[i] = ((const OpExpr *const *) a->p[4])[i];
					if (offs[i][1] > 0)
						q->preds[i].vals = q->vals + offs[i][0], q->preds[i].nvals = (uint32) offs[i][1];
				}
				return;
			}
		case 32:
			{
				uint32		mr = 0;

				a->u[0] = sift_agg_rel_unique_in_bound(a->p[0], &mr);
				a->u[1] = mr;
				return;
			}
		case 33:
			{
				uint32		mr = 0;

				a->u[0] = sift_rel_unique_bound(a->p[0], a->p[1]) || (a->d[0] > 0.0 && sift_agg_rel_unique_in_bound(a->p[1], &mr));
				return;
			}
		case 35:
			sift_agg_sip_rel_paths(a->p[0], a->p[1], (Index) a->u[1], a->p[2]);
			sift_agg_col_scan_rel_paths(a->p[0], a->p[1], (Index) a->u[1], a->p[2]);
			return;
		case 36:
			SIFT_INVARIANT(a->i[0] < a->i[1], "card leaf col %d out of range", (int) a->i[0]);
			a->i[0] = sift_agg_rel_card_leaf((Oid) a->u[1], (int) a->i[0]);
			return;
		case 37:
			*a = (SiftPbLeafArgs) {.u = {sizeof(SiftAggSlot64), sizeof(AggAcc), ((const SiftAggSpec *) a->p[0])->relid, ((const SiftAggSpec *) a->p[0])->is_table}, .i = {((const SiftAggSpec *) a->p[0])->nkeys, ((const SiftAggSpec *) a->p[0])->naggs}, .d = {(double) get_hash_memory_limit()}};
			return;
		case 40:
			{
				const PlannerInfo *rt = a->p[0];
				const RelOptInfo *rl = a->p[1];
				const IndexOptInfo *ix = a->p[2];
				const SiftAggSpec *s = a->p[3];
				const SiftStoreOps *ops = ix && !ix->hypothetical ? sift_store_ops_for_oid(ix->indexoid, false) : NULL;

				a->u[0] = ops && ops->preagg && ops->preagg->answered && (s->ext ? (s->ext->unnest && ops->jsonb && ops->jsonb->unnest_two_level) : bms_equal(rt->all_baserels, rl->reloptkind == RELOPT_OTHER_MEMBER_REL ? rl->top_parent_relids : rl->relids));
				return;
			}
		case 41:
			a->d[0] = sift_store_ops_for_oid(((const IndexOptInfo *) a->p[0])->indexoid, false)->preagg->answered(((const IndexOptInfo *) a->p[0])->indexoid, false, a->p[1], a->p[2]);
			return;
		case 45:
			sift_stat_add(SIFT_STAT_QUAL_ESTIMATED, a->u[1]);
			return;
		case 48:
			{
				const PlannerInfo *rt = a->p[0];
				const SiftAggSpec *s = a->p[1];
				bool		ok = s->nparts == 0 && !s->marker && !OidIsValid(s->text_indexoid) && !agg_node_has_exec_param((const Node *) s->indexqual) && !agg_node_has_exec_param((const Node *) s->vqual);
				bool		sb = rt->glob->boundParams == NULL && rt->init_plans == NIL;

				*a = (SiftPbLeafArgs) {.p = {s->vqual}, .u = {(uint64) (s->route && OidIsValid(s->route->summary_oid)) | ((uint64) (s->ext && s->ext->unnest) << 1) | ((uint64) ok << 2) | ((uint64) (s->ext && s->ext->unnest && s->ext->elem.fn == SAGG_E_EACH && s->ext->elem.group_leaf >= 0) << 3) | ((uint64) (s->ext != NULL) << 4) | ((uint64) sb << 5)}};
				return;
			}
		case 50:
			{
				const CustomPath *cp = a->p[0];
				SiftAggSpec *sp = cp->methods == sift_agg_group_methods() && cp->custom_paths && cp->custom_private ? sift_agg_spec_unpack(linitial(cp->custom_private), NULL) : NULL;

				if (!sp || !sp->ext || OidIsValid(sp->derived_list_preagg))
				{
					sift_agg_spec_free(sp);
					*a = (SiftPbLeafArgs) {0};
					return;
				}
				*a = (SiftPbLeafArgs) {.p = {sp, cp->custom_paths}, .i = {Min(sp->ext->ndims, list_length(cp->custom_paths))}};
				return;
			}
		case 51:
			{
				const SiftAggXDim *xd = &((const SiftAggSpec *) a->p[0])->ext->dim[a->i[0]];

				*a = (!xd->probed && xd->nkeys > 0) ? (SiftPbLeafArgs) {.p = {list_nth(a->p[1], (int) a->i[0]), (void *) xd}, .u = {1}} : (SiftPbLeafArgs) {0};
				return;
			}
		case 54:
			*a = (SiftPbLeafArgs) {.p = {((const AggPlan *) a->p[0])->index}, .i = {((const AggPlan *) a->p[0])->spec.lock_k}, .d = {((const AggPlan *) a->p[0])->lift_rows}};
			return;
		case 55:
			{
				Relation	r = table_open((Oid) a->u[1], NoLock);

				a->d[0] = (double) sift_vis_nblocks(r);
				table_close(r, NoLock);
				return;
			}
		case 59:
			{
				const IndexOptInfo *ix = a->p[2];
				int			col = (int) a->i[0];
				AttrNumber	at = a->u[2] ? (col > 0 && col <= ix->ncolumns ? ix->indexkeys[col - 1] : 0) : (col > 0 && (!ix || agg_index_col(ix, col) >= 0) ? col : 0);
				Oid			ty = at > 0 ? get_atttype((Oid) a->u[1], at) : InvalidOid;

				if (type_is_range(ty))
					*a = (SiftPbLeafArgs) {.u = {1}};
				else if (type_is_array(ty))
				{
					VariableStatData vd;
					bool		isd = true;

					examine_variable(a->p[0], (Node *) makeVar(((const RelOptInfo *) a->p[1])->relid, at, ty, -1, InvalidOid, 0), 0, &vd);
					double		nd = get_variable_numdistinct(&vd, &isd);

					ReleaseVariableStats(vd);
					*a = (SiftPbLeafArgs) {.u = {2, isd}, .d = {nd, (double) get_attavgwidth((Oid) a->u[1], at)}};
				}
				else
					*a = (SiftPbLeafArgs) {0};
				return;
			}
		case 60:
			{
				AttrNumber	at = (AttrNumber) a->i[0];
				bool		js = sift_agg_vatt_is_json(at);
				bool		two = at < SIFT_AGG_JTEXT_VATT || (at >= SIFT_AGG_JF8_VATT && at < SIFT_AGG_JPRES_VATT) || (at >= SIFT_AGG_JINT_VATT && at < SIFT_AGG_JMEMBER_VATT);

				*a = (SiftPbLeafArgs) {.u = {js}, .i = {js && a->p[0] ? sift_agg_spec_vatt_col(a->p[0], at, FLOAT8OID, 0).jleaf : 0}, .d = {js ? (two ? 2.0 : 1.0) : 0.0}};
				return;
			}
		case 62:
			{
				const SiftAggSpec *s = a->p[1];
				SiftAggPgItem it;
				QualCost	qc = {0, 0};
				Bitmapset  *rd = a->p[2];

				sift_agg_pgexpr_item(s, &s->derive[a->i[0]], &it);
				cost_qual_eval_node(&qc, (Node *) it.expr, a->p[0]);
				for (int k = 0; k < it.nin; k++)
					if (it.col[k].src == SAGG_SRC_ATTR && it.col[k].attno > 0)
						rd = bms_add_member(rd, it.col[k].attno - FirstLowInvalidHeapAttributeNumber);
				*a = (SiftPbLeafArgs) {.p = {rd}, .d = {qc.per_tuple + it.nin * cpu_operator_cost}};
				return;
			}
		case 64:
			{
				const RelOptInfo *rl = a->p[0];
				Bitmapset  *f = a->i[0] > 0 ? bms_make_singleton((int) a->i[0] - FirstLowInvalidHeapAttributeNumber) : NULL, *m = NULL;

				foreach_node(RestrictInfo, ri, rl->baserestrictinfo)
					pull_varattnos((Node *) ri->clause, rl->relid, &f);
				pull_varattnos((Node *) rl->reltarget->exprs, rl->relid, &m);
				*a = (SiftPbLeafArgs) {.p = {f, m, a->i[0] > 0 ? bms_add_member(bms_copy(m), (int) a->i[0] - FirstLowInvalidHeapAttributeNumber) : m, sift_agg_bq_pg_clauses(a->p[1], a->p[2])}};
				return;
			}
	}
}

static Oid
pb_elem_op(Oid ty, int st)
{
	TypeCacheEntry *tc = lookup_type_cache(ty, TYPECACHE_BTREE_OPFAMILY);

	return OidIsValid(tc->btree_opf) ? get_opfamily_member(tc->btree_opf, tc->btree_opintype, tc->btree_opintype, st) : InvalidOid;
}

static void
op_range(SiftPbLeafArgs *a)
{
	switch (a->u[0])
	{
		case 0:
			{
				RelOptInfo *dm = a->p[1];
				const Var  *rn = a->p[2];

				if (dm->rtekind == RTE_SUBQUERY && dm->subroot)
				{
					const Query *q = dm->subroot->parse;
					const TargetEntry *te = NULL;

					if (!q->hasAggs && !q->hasWindowFuncs && !q->hasTargetSRFs && !q->setOperations && !q->limitCount && q->jointree && !q->jointree->quals && list_length(q->jointree->fromlist) == 1)
					{
						foreach_node(TargetEntry, t, q->targetList)
							if (t->resno == rn->varattno && !t->resjunk)
								te = t;
						const Var  *v = te ? (const Var *) sift_strip_relabel_const((const Node *) te->expr) : NULL;

						if (v && IsA(v, Var) && v->varlevelsup == 0)
						{
							List	   *ls = NIL;

							if (sift_agg_range_join_list_vals(dm->subroot, rt_fetch(v->varno, q->rtable), v->varattno, true, &ls))
							{
								*a = (SiftPbLeafArgs) {.p = {ls}, .u = {1}};
								return;
							}
						}
					}
				}
				if (dm->rtekind == RTE_RELATION)
					foreach_node(RestrictInfo, ri, dm->baserestrictinfo)
					{
						const Node *cl = (const Node *) ri->clause;

						if (IsA(cl, OpExpr) && list_length(((const OpExpr *) cl)->args) == 2)
						{
							const OpExpr *op = (const OpExpr *) cl;
							const Node *na = linitial(op->args), *nb = lsecond(op->args);
							const Var  *v = (const Var *) sift_strip_relabel_const(na);
							const Const *c = IsA(nb, Const) ? (const Const *) nb : NULL;
							bool		eq = get_oprrest(op->opno) == F_EQSEL, sb = op->opfuncid == F_RANGE_CONTAINED_BY;

							if ((!v || !IsA(v, Var) || v->varlevelsup) && IsA(na, Const))
								v = (const Var *) sift_strip_relabel_const(nb), c = (const Const *) na, sb = op->opfuncid == F_RANGE_CONTAINS;
							if (v && IsA(v, Var) && !v->varlevelsup && c && v->varno == rn->varno && v->varattno == rn->varattno && (eq || sb))
							{
								*a = (SiftPbLeafArgs) {.p = {c->constisnull ? NIL : list_make1((Const *) c)}, .u = {1}};
								return;
							}
						}
						else if (IsA(cl, ScalarArrayOpExpr))
						{
							const ScalarArrayOpExpr *sa = (const ScalarArrayOpExpr *) cl;
							const Var  *v = list_length(sa->args) == 2 ? (const Var *) sift_strip_relabel_const(linitial(sa->args)) : NULL;
							const Node *ar = list_length(sa->args) == 2 ? lsecond(sa->args) : NULL;

							if (sa->useOr && v && IsA(v, Var) && !v->varlevelsup && v->varno == rn->varno && v->varattno == rn->varattno && get_oprrest(sa->opno) == F_EQSEL && IsA(ar, Const) && !((const Const *) ar)->constisnull)
							{
								ArrayType  *at = DatumGetArrayTypeP(((const Const *) ar)->constvalue);
								Oid			et = ARR_ELEMTYPE(at);
								int16		ln;
								bool		bv, *nl;
								char		al;
								Datum	   *el;
								int			n;
								List	   *ls = NIL;

								get_typlenbyvalalign(et, &ln, &bv, &al);
								deconstruct_array(at, et, ln, bv, al, &el, &nl, &n);
								for (int i = 0; i < n; i++)
									if (!nl[i])
										ls = lappend(ls, makeConst(et, -1, InvalidOid, ln, el[i], false, bv));
								*a = (SiftPbLeafArgs) {.p = {ls}, .u = {1}};
								return;
							}
						}
					}
				a->u[0] = 0;
				return;
			}
		case 1:
			foreach_node(EquivalenceClass, ec, ((PlannerInfo *) a->p[0])->eq_classes)
			{
				bool		hr = false;
				Const	   *c = NULL;
				const Var  *rn = a->p[1];

				if (!ec->ec_has_const || ec->ec_broken)
					continue;
				foreach_node(EquivalenceMember, em, ec->ec_members)
				{
					const Var  *v = (const Var *) sift_strip_relabel_const((const Node *) em->em_expr);

					if (v && IsA(v, Var) && !v->varlevelsup && v->varno == rn->varno && v->varattno == rn->varattno)
						hr = true;
					else if (em->em_is_const && IsA(em->em_expr, Const))
						c = (Const *) em->em_expr;
				}
				if (hr && c)
				{
					*a = (SiftPbLeafArgs) {.p = {c->constisnull ? NIL : list_make1(c)}, .u = {1}};
					return;
				}
			}
			a->u[0] = 0;
			return;
		case 2:
			{
				PlannerInfo *rt = a->p[0];
				RelOptInfo *rl = a->p[1];
				RestrictInfo *ri = a->p[2];
				OpExpr	   *op = IsA(ri->clause, OpExpr) ? (OpExpr *) ri->clause : NULL;

				if (ri->norm_selec >= 0 || !op || list_length(op->args) != 2 || (op->opfuncid != F_ELEM_CONTAINED_BY_RANGE && op->opfuncid != F_RANGE_CONTAINS_ELEM))
					return;
				Node	   *na = op->opfuncid == F_RANGE_CONTAINS_ELEM ? lsecond(op->args) : linitial(op->args);
				Node	   *nb = op->opfuncid == F_RANGE_CONTAINS_ELEM ? linitial(op->args) : lsecond(op->args);

				if (!IsA(na, Var) || !IsA(nb, Var))
					return;
				Var		   *cl = (Var *) na, *rn = (Var *) nb;
				List	   *rgs = NIL, *rs = rl->baserestrictinfo, *uc = NIL, *cls = NIL;

				if (cl->varno != rl->relid || cl->varlevelsup || rn->varlevelsup || rn->varno == rl->relid || cl->varattno <= 0 || rn->varattno <= 0 || !sift_agg_range_join_list_vals(rt, planner_rt_fetch(rn->varno, rt), rn->varattno, false, &rgs) || !rgs)
					return;
				double		bs = rs ? clauselist_selectivity(rt, rs, rl->relid, JOIN_INNER, NULL) : 1.0, al = 0.0, tg = -1.0;

				if (bs <= 0.0)
					return;
				foreach_node(Const, r, rgs)
				{
					TypeCacheEntry *tr = lookup_type_cache(r->consttype, TYPECACHE_RANGE_INFO);
					RangeBound	lo, hi;
					bool		em = false;
					List	   *cd = NIL;

					if (r->consttype != exprType((Node *) rn) || !tr->rngelemtype || tr->rngelemtype->type_id != exprType((Node *) cl))
						return;
					range_deserialize(tr, DatumGetRangeTypeP(r->constvalue), &lo, &hi, &em);
					if (em)
						continue;
					for (int sd = 0; sd < 2; sd++)
					{
						RangeBound *b = sd == 0 ? &lo : &hi;
						Oid			eo;

						if (b->infinite)
							continue;
						if (!OidIsValid(eo = pb_elem_op(tr->rngelemtype->type_id, sd == 0 ? (b->inclusive ? BTGreaterEqualStrategyNumber : BTGreaterStrategyNumber) : (b->inclusive ? BTLessEqualStrategyNumber : BTLessStrategyNumber))))
							return;
						cd = lappend(cd, make_opclause(eo, BOOLOID, false, (Expr *) copyObject(cl), (Expr *) makeConst(tr->rngelemtype->type_id, exprTypmod((Node *) cl), exprCollation((Node *) cl), tr->rngelemtype->typlen, b->val, false, tr->rngelemtype->typbyval), InvalidOid, exprCollation((Node *) cl)));
					}
					cls = lappend(cls, cd);
					uc = lappend(uc, cd ? (Node *) make_andclause(cd) : (Node *) makeBoolConst(true, false));
				}
				if (rs && uc && predicate_implied_by(list_make1(make_orclause(uc)), rs, false))
				{
					Node	   *on = (Node *) make_orclause(uc);
					const RestrictInfo *r0 = list_length(rs) == 1 ? linitial_node(RestrictInfo, rs) : NULL;
					bool		sm = r0 && r0->orclause;

					if (sm)
					{
						fix_opfuncids(on);
						sm = equal(r0->clause, on);
						foreach_ptr(Node, am, sm ? ((BoolExpr *) r0->orclause)->args : NIL)
							if (!is_andclause(am))
								sm = false;
					}
					double		ov = clauselist_selectivity(rt, sm ? rs : list_make1(make_orclause(uc)), rl->relid, JOIN_INNER, NULL);

					if (ov > 0.0)
					{
						if (sm)
							foreach_node(BoolExpr, am, ((BoolExpr *) r0->orclause)->args)
								al += clauselist_selectivity(rt, am->args, rl->relid, JOIN_INNER, NULL);
						else
							foreach_ptr(List, cd, cls)
								al += clauselist_selectivity(rt, cd, rl->relid, JOIN_INNER, NULL);
						tg = Max(al / ov, 1.0);
					}
				}
				if (tg < 0.0)
				{
					tg = 0.0;
					foreach_ptr(List, cd, cls)
						tg += Min(clauselist_selectivity(rt, list_concat(list_copy(rs), cd), rl->relid, JOIN_INNER, NULL) / bs, 1.0);
				}
				ri->norm_selec = ri->outer_selec = Max(tg / list_length(rgs), 0.0);
				return;
			}
		case 3:
			{
				SiftCardZone z = sift_card_zone(a->p[0], (uint32) a->u[1], (uint32) a->u[2]);

				*a = (SiftPbLeafArgs) {.u = {z.nnull, z.flags}, .i = {z.min, z.max}};
				return;
			}
		case 4:
			{
				const Const *r = a->p[0];
				Oid			ft = (Oid) a->u[1];
				TypeCacheEntry *rt = lookup_type_cache(r->consttype, TYPECACHE_RANGE_INFO);
				RangeBound	lo, hi;
				bool		em = r->constisnull;

				if (!rt->rngelemtype || rt->rngelemtype->type_id != ft)
				{
					a->u[0] = 0;
					return;
				}
				if (!em)
					range_deserialize(rt, DatumGetRangeTypeP(r->constvalue), &lo, &hi, &em);
				if (em)
				{
					*a = (SiftPbLeafArgs) {.u = {1, 1}};
					return;
				}
				int64		lv = lo.infinite ? PG_INT64_MIN : ft == INT2OID ? DatumGetInt16(lo.val) : (ft == INT4OID || ft == DATEOID) ? DatumGetInt32(lo.val) : DatumGetInt64(lo.val);
				int64		hv = hi.infinite ? PG_INT64_MAX : ft == INT2OID ? DatumGetInt16(hi.val) : (ft == INT4OID || ft == DATEOID) ? DatumGetInt32(hi.val) : DatumGetInt64(hi.val);

				if ((!lo.infinite && !lo.inclusive && lv == PG_INT64_MAX) || (!hi.infinite && !hi.inclusive && hv == PG_INT64_MIN))
				{
					*a = (SiftPbLeafArgs) {.u = {1, 1}};
					return;
				}
				lv += !lo.infinite && !lo.inclusive;
				hv -= !hi.infinite && !hi.inclusive;
				*a = (SiftPbLeafArgs) {.u = {1, lv > hv}, .i = {lv, hv}};
				return;
			}
		case 6:
			{
				Var		   *cl = a->p[1];
				const SiftStarRange *mg = a->p[2];
				Oid			ge = pb_elem_op(cl->vartype, BTGreaterEqualStrategyNumber), le = pb_elem_op(cl->vartype, BTLessEqualStrategyNumber);
				int16		ln;
				bool		bv;
				List	   *uc = NIL, *rf = NIL;

				if (!OidIsValid(ge) || !OidIsValid(le))
				{
					a->p[0] = NULL;
					return;
				}
				get_typlenbyval(cl->vartype, &ln, &bv);
				for (int i = 0; i < (int) a->i[0]; i++)
				{
					List	   *cd = NIL;
					Datum		ld = cl->vartype == INT2OID ? Int16GetDatum((int16) mg[i].lo) : (cl->vartype == INT4OID || cl->vartype == DATEOID) ? Int32GetDatum((int32) mg[i].lo) : Int64GetDatum(mg[i].lo);
					Datum		hd = cl->vartype == INT2OID ? Int16GetDatum((int16) mg[i].hi) : (cl->vartype == INT4OID || cl->vartype == DATEOID) ? Int32GetDatum((int32) mg[i].hi) : Int64GetDatum(mg[i].hi);

					if (mg[i].lo > PG_INT64_MIN)
						cd = lappend(cd, make_opclause(ge, BOOLOID, false, (Expr *) copyObject(cl), (Expr *) makeConst(cl->vartype, cl->vartypmod, cl->varcollid, ln, ld, false, bv), InvalidOid, cl->varcollid));
					if (mg[i].hi < PG_INT64_MAX)
						cd = lappend(cd, make_opclause(le, BOOLOID, false, (Expr *) copyObject(cl), (Expr *) makeConst(cl->vartype, cl->vartypmod, cl->varcollid, ln, hd, false, bv), InvalidOid, cl->varcollid));
					uc = lappend(uc, !cd ? (Node *) makeBoolConst(true, false) : list_length(cd) == 1 ? linitial(cd) : (Node *) make_andclause(cd));
				}
				if (uc)
					foreach_ptr(Expr, c, make_ands_implicit(list_length(uc) == 1 ? linitial(uc) : make_orclause(uc)))
						rf = lappend(rf, make_simple_restrictinfo(a->p[0], c));
				a->p[0] = rf;
				return;
			}
		case 9:
			{
				PlannerInfo *rt = a->p[0];
				RelOptInfo *rl = a->p[1];
				const IndexOptInfo *ix = a->p[2];
				const SiftAggXDim *xd = a->p[3];
				const SiftCardStatsView *vw = a->p[4];
				AttrNumber	la = ix && a->d[0] > 1.0 ? sift_agg_lead_heap_att(ix) : 0;

				a->u[0] = 0;
				if (la <= 0 || !vw || (vw->n_sample == 0 && vw->total_granules == 0))
					return;
				for (int k = 0; k < xd->nkeys; k++)
				{
					int			eci = -1;

					if (xd->fsrc[k] != SAGG_SRC_ATTR || xd->kx[k] != 0 || xd->fatt[k] <= 0 || xd->fatt[k] > ix->ncolumns || ix->indexkeys[xd->fatt[k] - 1] != la)
						continue;
					int			lf = sift_agg_card_leaf(ix, xd->fatt[k] - 1);

					if (lf < 0 || (uint32) lf >= vw->ncols)
						continue;
					while ((eci = bms_next_member(rl->eclass_indexes, eci)) >= 0)
					{
						EquivalenceClass *ec = list_nth(rt->eq_classes, eci);
						bool		hc = false;

						foreach_node(EquivalenceMember, em, ec->ec_members)
						{
							const Var  *v = (const Var *) sift_strip_relabel_const((const Node *) em->em_expr);

							hc |= v && IsA(v, Var) && !v->varlevelsup && v->varno == rl->relid && v->varattno == la;
						}
						if (!hc)
							continue;
						foreach_node(EquivalenceMember, em, ec->ec_members)
						{
							const Var  *ot = (const Var *) sift_strip_relabel_const((const Node *) em->em_expr);

							if (!ot || !IsA(ot, Var) || ot->varlevelsup || ot->varno == rl->relid || ot->varno <= 0 || ot->varno >= (Index) rt->simple_rel_array_size)
								continue;
							RangeTblEntry *ore = rt->simple_rte_array[ot->varno];
							List	   *qs = NIL;
							Index		qr = ot->varno;
							AttrNumber	qa = ot->varattno;

							if (ore && ore->rtekind == RTE_RELATION && rt->simple_rel_array[ot->varno])
								qs = rt->simple_rel_array[ot->varno]->baserestrictinfo;
							else if (ore && ore->rtekind == RTE_CTE)
							{
								PlannerInfo *bd = sift_agg_cte_root(rt, ore);

								if (bd && bd->parse && bd->parse->jointree && bd->parse->jointree->quals && ot->varattno >= 1 && ot->varattno <= list_length(bd->parse->targetList))
								{
									const Var  *cv = (const Var *) sift_strip_relabel_const((const Node *) ((TargetEntry *) list_nth(bd->parse->targetList, ot->varattno - 1))->expr);

									if (cv && IsA(cv, Var) && !cv->varlevelsup)
										qr = cv->varno, qa = cv->varattno, qs = IsA(bd->parse->jointree->quals, List) ? (List *) bd->parse->jointree->quals : list_make1(bd->parse->jointree->quals);
								}
							}
							bool		hl = false, hh = false;
							int64		lo = 0, hi = 0;

							foreach_ptr(Node, nd, qs)
							{
								const Node *cl = IsA(nd, RestrictInfo) ? (const Node *) ((const RestrictInfo *) nd)->clause : nd;
								List	   *arms = IsA(cl, BoolExpr) && ((const BoolExpr *) cl)->boolop == AND_EXPR ? ((const BoolExpr *) cl)->args : list_make1((void *) cl);

								foreach_ptr(Node, am, arms)
								{
									if (!IsA(am, OpExpr) || list_length(((const OpExpr *) am)->args) != 2)
										continue;
									const OpExpr *oe = (const OpExpr *) am;
									const Var  *v = (const Var *) sift_strip_relabel_const(linitial(oe->args));
									const Node *kn = lsecond(oe->args);
									Oid			on = oe->opno;

									if (!v || !IsA(v, Var) || v->varlevelsup || v->varno != qr || v->varattno != qa)
										v = (const Var *) sift_strip_relabel_const(lsecond(oe->args)), kn = linitial(oe->args), on = get_commutator(on);
									kn = sift_strip_relabel_const(kn);
									if (!v || !IsA(v, Var) || v->varlevelsup || v->varno != qr || v->varattno != qa || !kn || !IsA(kn, Const) || ((const Const *) kn)->constisnull || !OidIsValid(on))
										continue;
									const Const *kc = (const Const *) kn;

									if (kc->consttype != INT2OID && kc->consttype != INT4OID && kc->consttype != INT8OID)
										continue;
									int64		cv = kc->consttype == INT2OID ? DatumGetInt16(kc->constvalue) : kc->consttype == INT4OID ? DatumGetInt32(kc->constvalue) : DatumGetInt64(kc->constvalue);
									int			st = on == pb_elem_op(v->vartype, BTEqualStrategyNumber) ? BTEqualStrategyNumber : on == pb_elem_op(v->vartype, BTGreaterEqualStrategyNumber) ? BTGreaterEqualStrategyNumber : on == pb_elem_op(v->vartype, BTGreaterStrategyNumber) ? BTGreaterStrategyNumber : on == pb_elem_op(v->vartype, BTLessEqualStrategyNumber) ? BTLessEqualStrategyNumber : on == pb_elem_op(v->vartype, BTLessStrategyNumber) ? BTLessStrategyNumber : 0;

									if (st == BTEqualStrategyNumber)
										hl = hh = true, lo = hi = cv;
									else if (st == BTGreaterEqualStrategyNumber || st == BTGreaterStrategyNumber)
										lo = (!hl || cv + (st == BTGreaterStrategyNumber) > lo) ? cv + (st == BTGreaterStrategyNumber) : lo, hl = true;
									else if (st == BTLessEqualStrategyNumber || st == BTLessStrategyNumber)
										hi = (!hh || cv - (st == BTLessStrategyNumber) < hi) ? cv - (st == BTLessStrategyNumber) : hi, hh = true;
								}
							}
							if (!hl && !hh)
								continue;
							int64		fl = hl ? lo : PG_INT64_MIN, fh = hh ? hi : PG_INT64_MAX;

							if (vw->n_sample > 0)
							{
								*a = (SiftPbLeafArgs) {.u = {1, (uint64) lf}, .i = {fl, fh}};
								return;
							}
							const SiftColCardStats *cs = sift_card_col(vw, (uint32) lf);

							if (cs && (cs->flags & SIFT_CSTAT_HAS_RANGE) && cs->max_i64 >= cs->min_i64)
							{
								double		sp = (double) cs->max_i64 - (double) cs->min_i64, c0 = Max((double) fl, (double) cs->min_i64), c1 = Min((double) fh, (double) cs->max_i64);
								double		rs = c1 >= c0 ? Min((c1 - c0 + 1.0) / (sp + 1.0), 1.0) : 0.0, ov = Min(Max(cs->zone_overlap_ratio, 0.0), 1.0);

								*a = (SiftPbLeafArgs) {.u = {2}, .d = {Min(Max(ov + (1.0 - ov) * rs, 1.0 / Max(a->d[0], 1.0)), 1.0)}};
								return;
							}
						}
					}
				}
				return;
			}
	}
}

void
sift_pb_leaf_op_sift(uint32 op, SiftPbLeafArgs *a)
{
	if (op == 1012)
		op_sift_call(a);
	else
		op_range(a);
}
