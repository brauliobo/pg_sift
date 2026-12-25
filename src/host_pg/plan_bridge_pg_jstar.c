/* host_pg/plan_bridge_pg_jstar.c - Star-join and qual-fuse PG leaf primitives. */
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

extern bool sift_pb_may_union_cb(const SiftAggFuseArm *a, const SiftAggFuseArm *b);
extern RegProcedure sift_pb_lazy_resolve_eq_cb(void *ctx, int ic, Oid key_typid);
extern void sift_pb_leaf_op_jstar(uint32 op, SiftPbLeafArgs *a);

static int64 pb_tz_off[SIFT_VEC_LEN];

static NullTest *
pb_null_test(Expr *arg, NullTestType ty)
{
	NullTest   *nt = makeNode(NullTest);

	*nt = (NullTest) {.xpr.type = T_NullTest, .arg = arg, .nulltesttype = ty, .location = -1};
	return nt;
}

static List *
pb_member_flags(const AggPlan *p, const Node *c, Expr **rs)
{
	List	   *fl = NIL;

	*rs = NULL;
	foreach_ptr(Expr, m, p->tests == NIL ? NIL : sift_agg_unnest_path_members(c, rs))
	{
		Expr	   *q = sift_agg_unnest_test_qual(p, (const Node *) m);

		if (!q)
			return NIL;
		fl = lappend(fl, q);
	}
	return fl;
}

static void
op_jstar(SiftPbLeafArgs *a)
{
	switch (a->u[0])
	{
		case 0:
			a->u[0] = sift_agg_type_native((Oid) a->u[1]) || get_typlen((Oid) a->u[1]) > 0;
			return;
		case 3:
			{
				int			att[SIFT_STAR_MAX_DIMS * SIFT_STAR_MAX_KEYS], key[SIFT_STAR_MAX_DIMS * SIFT_STAR_MAX_KEYS];
				const SiftAggXDim *xd[SIFT_STAR_MAX_DIMS * SIFT_STAR_MAX_KEYS];
				const SiftStarDim *dm[SIFT_STAR_MAX_DIMS * SIFT_STAR_MAX_KEYS];
				SiftStarPush ps[SIFT_STAR_MAX_DIMS * SIFT_STAR_MAX_KEYS];
				int			np = sift_agg_star_attr_pushes(a->p[0], att, xd, dm, key, ps), nk = (int) a->i[0], *no = a->p[3];
				Relation	ix = a->p[1];
				ScanKey		out = palloc(Max((Size) nk + 3 * (Size) np, 1) * sizeof(ScanKeyData));
				Bitmapset  *fl = NULL;

				if (nk > 0)
					memcpy(out, a->p[2], nk * sizeof(ScanKeyData));
				*no = nk;
				for (int i = 0; i < np; i++)
				{
					AttrNumber	at = (AttrNumber) xd[i]->fatt[key[i]];
					Oid			ty = xd[i]->ftype[key[i]];
					bool		ii = dm[i]->shape.kcls[key[i]] == SSC_INT;
					Oid			fm = at >= 1 && at <= ix->rd_index->indnatts ? ix->rd_opfamily[at - 1] : InvalidOid;
					Oid			eq = OidIsValid(fm) ? get_opfamily_member(fm, ty, ty, BTEqualStrategyNumber) : InvalidOid;
					Oid			ge = OidIsValid(fm) ? get_opfamily_member(fm, ty, ty, BTGreaterEqualStrategyNumber) : InvalidOid;
					Oid			le = OidIsValid(fm) ? get_opfamily_member(fm, ty, ty, BTLessEqualStrategyNumber) : InvalidOid;
					bool		bd = ii && ps[i].kind != SSP_NONE && OidIsValid(ge) && OidIsValid(le);
					bool		in = ps[i].kind == SSP_EXACT && (!ii || ps[i].nkeys <= (uint32) a->u[1]) && OidIsValid(eq);

					if (!bd && !in)
						continue;
					if (bd)
					{
						ScanKeyEntryInitialize(&out[(*no)++], 0, at, BTGreaterEqualStrategyNumber, ty, ix->rd_indcollation[at - 1], get_opcode(ge), sift_int_key_datum(ty, ps[i].lo));
						ScanKeyEntryInitialize(&out[(*no)++], 0, at, BTLessEqualStrategyNumber, ty, ix->rd_indcollation[at - 1], get_opcode(le), sift_int_key_datum(ty, ps[i].hi));
					}
					if (in)
					{
						Datum	   *vl = palloc(Max(ps[i].nkeys, 1) * sizeof(Datum));
						int16		ln;
						bool		bv;
						char		al;

						for (uint32 j = 0; j < ps[i].nkeys; j++)
							vl[j] = ii ? sift_int_key_datum(ty, ps[i].keys[j]) : sift_agg_type_native(ty) ? PointerGetDatum(cstring_to_text_with_len(dm[i]->arena + dm[i]->col[key[i]][ps[i].rows[j]], (int) dm[i]->len[key[i]][ps[i].rows[j]])) : PointerGetDatum(dm[i]->arena + dm[i]->col[key[i]][ps[i].rows[j]]);
						get_typlenbyvalalign(ty, &ln, &bv, &al);
						ScanKeyEntryInitialize(&out[(*no)++], SK_SEARCHARRAY, at, BTEqualStrategyNumber, ty, ix->rd_indcollation[at - 1], get_opcode(eq), PointerGetDatum(construct_array(vl, (int) ps[i].nkeys, ty, ln, bv, al)));
					}
					fl = bms_add_member(fl, att[i]);
				}
				sift_agg_star_set_key_filters(a->p[0], (uint32) bms_num_members(fl));
				a->p[0] = out;
				return;
			}
		case 4:
			{
				AggPlan    *p = a->p[0];
				const FuncExpr *fn = a->p[2];
				const Const *sc = list_length(fn->args) == 3 ? lthird(fn->args) : NULL;

				if (!p->xseed)
					p->xseed = sift_agg_ext_new();
				SiftAggXSeries *s = &p->xseed->series;

				s->type = fn->funcresulttype;
				s->left = a->u[1] != 0;
				p->series_rel = a->p[1];
				s->step = !sc ? 1 : (IsA(sc, Const) && !sc->constisnull ? (sc->consttype == INT4OID ? DatumGetInt32(sc->constvalue) : DatumGetInt64(sc->constvalue)) : 0);
				if (s->step == 0)
				{
					a->u[0] = 0;
					return;
				}
				for (int sd = 0; sd < 2; sd++)
				{
					Node	   *bd = list_nth(fn->args, sd), *e = sift_agg_pair_expr(p, bd);

					if (!e)
					{
						a->u[0] = 0;
						return;
					}
					foreach_node(Var, v, pull_var_clause(e, PVC_RECURSE_PLACEHOLDERS))
						if (sift_agg_class(p->xseed->rcol[v->varattno - 1].typid) == SAGG_C_NONE)
						{
							a->u[0] = 0;
							return;
						}
					p->xseed->kexpr = lappend(p->xseed->kexpr, e);
					p->kexpr_raises |= p->root ? agg_planned_expr_may_raise(p->root, bd) : agg_node_may_raise(e);
					if (sd == 0)
						s->lo = list_length(p->xseed->kexpr);
					else
						s->hi = list_length(p->xseed->kexpr);
				}
				a->u[0] = 1;
				return;
			}
		case 5:
			{
				const AggPlan *p = a->p[0];
				const Var  *v = a->p[1];

				a->u[0] = p->series_rel && v->varno == p->series_rel->relid && v->varlevelsup == 0 && v->varattno == 1;
				if (a->u[0])
					*(SiftAggCol *) a->p[2] = (SiftAggCol) {.typid = v->vartype, .src = SAGG_SRC_DIM, .dim = SIFT_AGG_SERIES_DIM};
				return;
			}
		case 6:
			{
				PlannerInfo *rt = a->p[0];
				RelOptInfo *ot = a->p[1];
				const SpecialJoinInfo *sj = ((JoinPathExtraData *) a->p[2])->sjinfo;
				int			rid;
				ListCell   *op, *e;

				if (!ot->cheapest_total_path || ot->cheapest_total_path->param_info || !sj->semi_rhs_exprs || !bms_get_singleton_member(sj->syn_righthand, &rid) || rid >= rt->simple_rel_array_size || !rt->simple_rel_array[rid])
				{
					a->u[0] = 0;
					return;
				}
				forboth(op, sj->semi_operators, e, sj->semi_rhs_exprs)
				{
					Oid			on = lfirst_oid(op), ty = exprType(lfirst(e)), cl = exprCollation(lfirst(e)), eq;

					if (on >= FirstNormalObjectId || !get_compatible_hash_operators(on, NULL, &eq) || eq >= FirstNormalObjectId || eq != lookup_type_cache(ty, TYPECACHE_EQ_OPR)->eq_opr || (OidIsValid(cl) && !get_collation_isdeterministic(cl)))
					{
						a->u[0] = 0;
						return;
					}
				}
				a->u[0] = 1;
				a->p[0] = rt->simple_rel_array[rid];
				return;
			}
		case 7:
			{
				PlannerInfo *rt = a->p[0], *sb;
				RelOptInfo *jr = a->p[1], *ot = a->p[2], *rl = a->p[3], *ks;
				JoinPathExtraData *ex = a->p[4];
				const SpecialJoinInfo *sj = ex->sjinfo;
				Query	   *q;
				List	   *cl = NIL;
				JoinCostWorkspace ws;

				foreach_ptr(Expr, v, rl->reltarget->exprs)
					if (!list_member(sj->semi_rhs_exprs, v))
						return;
				if (!sift_agg_rels_have_index(rt, rl->relids))
					return;
				ks = makeNode(RelOptInfo);
				ks->reloptkind = RELOPT_UPPER_REL;
				ks->relids = bms_copy(rl->relids);
				ks->reltarget = create_empty_pathtarget();
				foreach_ptr(Expr, e, sj->semi_rhs_exprs)
					add_column_to_pathtarget(ks->reltarget, e, 0);
				set_pathtarget_cost_width(rt, ks->reltarget);
				sb = makeNode(PlannerInfo);
				q = makeNode(Query);
				*sb = *rt;
				*q = *rt->parse;
				q->groupClause = q->groupingSets = q->sortClause = q->distinctClause = q->windowClause = NIL;
				q->limitCount = q->limitOffset = q->havingQual = NULL;
				q->hasAggs = q->hasWindowFuncs = q->hasDistinctOn = q->hasTargetSRFs = false;
				sb->parse = q;
				sb->processed_groupClause = sb->processed_distinctClause = NIL;
				sift_agg_scan_paths(sb, rl, ks, NULL, sj->semi_rhs_exprs);
				if (!ks->pathlist)
					return;
				set_cheapest(ks);
				Path	   *ou = (JoinType) a->u[1] == JOIN_UNIQUE_INNER ? ot->cheapest_total_path : ks->cheapest_total_path;
				Path	   *in = (JoinType) a->u[1] == JOIN_UNIQUE_INNER ? ks->cheapest_total_path : ot->cheapest_total_path;

				foreach_node(RestrictInfo, ri, ex->restrictlist)
				{
					if (!ri->can_join || !OidIsValid(ri->hashjoinoperator) || ri->hashjoinoperator >= FirstNormalObjectId)
						continue;
					if (bms_is_subset(ri->left_relids, ou->parent->relids) && bms_is_subset(ri->right_relids, in->parent->relids))
						ri->outer_is_left = true;
					else if (bms_is_subset(ri->left_relids, in->parent->relids) && bms_is_subset(ri->right_relids, ou->parent->relids))
						ri->outer_is_left = false;
					else
						continue;
					cl = lappend(cl, ri);
				}
				if (cl)
				{
					initial_cost_hashjoin(rt, &ws, JOIN_INNER, cl, ou, in, ex, false);
					add_path(jr, (Path *) create_hashjoin_path(rt, jr, JOIN_INNER, &ws, ex, ou, in, false, ex->restrictlist, NULL, cl));
				}
				return;
			}
		case 8:
			a->u[0] = agg_rte_raises_itself(a->p[1]) || agg_planned_dim_may_raise(a->p[0], a->p[2]) || (a->u[1] && (a->p[3] ? agg_planned_query_may_raise(a->p[3]) : agg_planned_dim_may_raise(a->p[0], a->p[4])));
			return;
		case 9:
			{
				PlannerInfo *rt = a->p[0];
				Relids		rl = a->p[1];
				List	   *cl = NIL;
				bool		rz = false;

				foreach_node(EquivalenceClass, ec, rt->eq_classes)
				{
					List	   *ms = ec->ec_sources ? sift_ec_parent_members(ec) : NIL;
					int			in = 0;

					foreach_node(EquivalenceMember, em, ms)
						if (!bms_is_empty(em->em_relids) && bms_is_subset(em->em_relids, rl))
							cl = lappend(cl, em->em_expr), in++;
					foreach_node(RestrictInfo, ri, ec->ec_sources)
						if (bms_is_subset(ri->clause_relids, rl) && (!ri->pseudoconstant || bms_is_subset(ri->required_relids, rl)))
							cl = lappend(cl, ri->clause);
					if (in >= 2 || (in > 0 && ec->ec_has_const))
					{
						foreach_oid(opf, ec->ec_opfamilies)
							foreach_node(EquivalenceMember, ma, ms)
								foreach_node(EquivalenceMember, mb, ms)
									rz |= agg_btree_pair_user_proc(opf, ma->em_datatype, mb->em_datatype);
						foreach_node(EquivalenceMember, em, ms)
							rz |= agg_type_user_compared(em->em_datatype);
					}
				}
				a->u[0] = rz || agg_planned_dim_may_raise(rt, (Node *) cl);
				return;
			}
		case 10:
			{
				PlannerInfo *rt = a->p[0];
				Path	   *p = a->p[1], *in;
				bool		nb = a->u[1] != 0;

				if (sift_agg_join_is_sip_path(p))
					a->u[0] = 0;
				else if ((in = sift_agg_join_whole_input(p)) != NULL)
					*a = (SiftPbLeafArgs) {.p = {in}, .u = {2, sift_agg_join_whole_input_block(rt, p, nb)}};
				else if (sift_agg_join_scan_path(p))
					a->u[0] = bms_equal(sift_agg_join_rels_of(p), a->p[2]) && (!nb || sift_agg_join_subquery_blocking(rt, p));
				else if (IsA(p, NestPath))
					*a = (SiftPbLeafArgs) {.p = {((const JoinPath *) p)->outerjoinpath}, .u = {2, nb || sift_agg_join_path_raises(rt, ((const JoinPath *) p)->innerjoinpath, ((const JoinPath *) p)->joinrestrictinfo)}};
				else if (IsA(p, HashPath))
				{
					const HashPath *hp = (const HashPath *) p;

					*a = !sift_agg_join_hash_outer_first(hp) ? (SiftPbLeafArgs) {.p = {hp->jpath.innerjoinpath}, .u = {2, 0}} : (SiftPbLeafArgs) {.p = {hp->jpath.outerjoinpath}, .u = {2, !sift_agg_join_keeps_side(hp->jpath.jointype, true) || nb || sift_agg_join_path_raises(rt, hp->jpath.innerjoinpath, hp->jpath.joinrestrictinfo)}};
				}
				else if (IsA(p, MergePath))
					*a = (SiftPbLeafArgs) {.p = {((const JoinPath *) p)->outerjoinpath}, .u = {2, !sift_agg_join_merge_sorts_outer((const MergePath *) p)}};
				else
					a->u[0] = 0;
				return;
			}
		case 11:
			*a = (SiftPbLeafArgs) {.p = {sift_agg_join_own_paths(a->p[0], a->p[1])}, .u = {sift_agg_join_need_block(a->p[0])}};
			return;
		case 12:
			{
				const PlannerInfo *rt = a->p[0];
				const SiftAggJoinShape *sh = a->p[1];
				List	   *qs = rt->parse->jointree && rt->parse->jointree->quals ? list_copy(make_ands_implicit((Expr *) rt->parse->jointree->quals)) : NIL;

				if (sh->fact->baserestrictinfo)
					qs = list_concat(qs, extract_actual_clauses(sh->fact->baserestrictinfo, false));
				a->p[0] = qs ? (Node *) make_ands_explicit(qs) : NULL;
				return;
			}
		case 13:
			{
				const SiftAggJoinDim *d = a->p[1];
				bool		rz = agg_rinfos_may_raise(d->on) && agg_planned_rinfos_may_raise(a->p[0], d->on);

				for (int k = 0; k < d->nkeys; k++)
					rz |= agg_planned_expr_may_raise_after(a->p[0], unconstify(Node *, d->probe[k]), a->p[2]);
				a->u[0] = rz;
				return;
			}
		case 14:
			a->u[0] = !(((SiftAggJoinShape *) a->p[0])->elem_left && ((SiftAggJoinShape *) a->p[0])->elem->baserestrictinfo != NIL);
			if (a->u[0])
				((SiftAggJoinShape *) a->p[0])->resid = list_concat_unique_ptr(((SiftAggJoinShape *) a->p[0])->resid, ((SiftAggJoinShape *) a->p[0])->elem->baserestrictinfo);
			return;
		case 15:
			{
				const Node *n = a->p[0];
				const BooleanTest *bt = IsA(n, BooleanTest) ? (const BooleanTest *) n : NULL;

				*a = (SiftPbLeafArgs) {.p = {bt ? (void *) bt->arg : is_notclause(n) ? (void *) get_notclausearg((const Expr *) n) : NULL}, .u = {bt != NULL, bt ? (uint64) bt->booltesttype : 0}};
				return;
			}
		case 16:
			{
				AggPlan    *p = a->p[0];
				Expr	  **rs = a->p[2];
				uint32		ps = (uint32) a->u[1];
				List	   *fl = pb_member_flags(p, a->p[1], rs), *ar = NIL;

				if (ps == 1U || !fl)
				{
					a->p[0] = fl;
					return;
				}
				if (*rs)
				{
					*rs = NULL;
					a->p[0] = NIL;
					return;
				}
				const Expr *dc = sift_agg_unnest_path_doc(a->p[1]);
				bool		nb = !IsA(dc, Var) || !bms_is_member(((const Var *) dc)->varattno, sift_agg_plan_rel(p).notnull);
				bool		ws = p->in_filter;
				Expr	   *q;

				foreach_node(OpExpr, f, fl)
					ar = lappend(ar, makeBoolExpr(OR_EXPR, list_make2(make_opclause(f->opno, BOOLOID, false, linitial(f->args), (Expr *) makeBoolConst(false, false), InvalidOid, InvalidOid), pb_null_test(copyObject(linitial(f->args)), IS_NULL)), -1));
				if (ps == ((1U << 1) | (1U << 2)))
					a->p[0] = list_make1(make_orclause(ar));
				else if (ps == (1U << 1))
					a->p[0] = !nb ? list_make1(make_orclause(ar)) : (q = sift_agg_index_qual(p, (Expr *) pb_null_test(copyObject(unconstify(Expr *, dc)), IS_NOT_NULL))) ? list_make2(make_orclause(ar), q) : NIL;
				else if (ps == ((1U << 0) | (1U << 2)))
				{
					p->in_filter |= true;
					q = nb ? sift_agg_index_qual(p, (Expr *) pb_null_test(copyObject(unconstify(Expr *, dc)), IS_NULL)) : NULL;
					p->in_filter = ws;
					a->p[0] = !nb ? fl : q ? list_make1(make_orclause(list_make2(make_ands_explicit(fl), q))) : NIL;
				}
				else
					a->p[0] = NIL;
				return;
			}
		case 17:
			{
				Expr	   *rs = NULL;
				List	   *pt = pb_member_flags(a->p[0], a->p[1], &rs);

				if (!pt)
				{
					a->u[0] = 0;
					return;
				}
				pt = sift_agg_unnest_path_members(a->p[1], &rs);
				Expr	   *dc = linitial(((const OpExpr *) linitial(((const OpExpr *) linitial(pt))->args))->args);
				BooleanTest *hd = makeNode(BooleanTest);

				*hd = (BooleanTest) {.xpr.type = T_BooleanTest, .arg = make_ands_explicit(rs ? lappend(pt, rs) : pt), .booltesttype = IS_TRUE, .location = -1};
				if (IsA(dc, Var) && bms_is_member(((const Var *) dc)->varattno, sift_agg_plan_rel(a->p[0]).notnull))
					*a = (SiftPbLeafArgs) {.p = {hd}, .u = {1}};
				else
				{
					CaseWhen   *nd = makeNode(CaseWhen);
					CaseExpr   *vl = makeNode(CaseExpr);

					*nd = (CaseWhen) {.xpr.type = T_CaseWhen, .expr = (Expr *) pb_null_test(copyObject(dc), IS_NULL), .result = (Expr *) makeNullConst(BOOLOID, -1, InvalidOid), .location = -1};
					*vl = (CaseExpr) {.xpr.type = T_CaseExpr, .casetype = BOOLOID, .args = list_make1(nd), .defresult = (Expr *) hd, .location = -1};
					*a = (SiftPbLeafArgs) {.p = {vl}, .u = {1}};
				}
				return;
			}
		case 18:
			*a = (SiftPbLeafArgs) {.u = {((Relation) a->p[0])->rd_opfamily[a->i[0]], ((Relation) a->p[0])->rd_indcollation[a->i[0]]}, .i = {((Relation) a->p[0])->rd_index->indkey.values[a->i[0]]}};
			return;
		case 19:
			ScanKeyInit(a->p[0], (AttrNumber) a->i[0], BTEqualStrategyNumber, (RegProcedure) a->u[1], datumCopy(((const Const *) a->p[1])->constvalue, ((const Const *) a->p[1])->constbyval, ((const Const *) a->p[1])->constlen));
			((ScanKeyData *) a->p[0])->sk_collation = (Oid) a->u[2];
			return;
		case 20:
			{
				const PlanState *ps = a->p[0];
				const Var  *v = a->p[1];

				if (v && IsA(ps->plan, IndexOnlyScan) && v->varno == INDEX_VAR)
				{
					const TargetEntry *te = get_tle_by_resno(((const IndexOnlyScan *) ps->plan)->indextlist, v->varattno);
					const Node *e = te ? sift_strip_relabel_const((const Node *) te->expr) : NULL;

					a->p[0] = e && IsA(e, Var) ? (void *) e : NULL;
				}
				else
					a->p[0] = (void *) v;
				return;
			}
		case 21:
			*a = (SiftPbLeafArgs) {.p = {((Relation) a->p[0])->rd_index->indkey.values, ((Relation) a->p[0])->rd_indcollation, (void *) sift_pb_lazy_resolve_eq_cb}, .i = {((Relation) a->p[0])->rd_index->indnkeyatts}};
			return;
		case 23:
			{
				SiftStarLazy *lz = a->p[0];
				int			nc = (int) a->i[0];

				if (lz->close_index && lz->index)
					index_close(lz->index, AccessShareLock);
				memcpy(lz->idx_col, a->p[2], lz->spec.nkeys * sizeof(*lz->idx_col));
				memcpy(lz->key_eq_proc, a->p[3], lz->spec.nkeys * sizeof(*lz->key_eq_proc));
				lz->spec.nconst = nc;
				if (nc > 0)
					memcpy(lz->const_skey, a->p[4], nc * sizeof(ScanKeyData));
				lz->index = a->p[1];
				lz->close_index = true;
				lz->spec.dir = (ScanDirection) a->i[1];
				return;
			}
		case 24:
			a->u[0] = agg_planned_qual_may_raise(a->p[0], a->p[1]);
			return;
		case 25:
			*a = (SiftPbLeafArgs) {.p = {((const SiftAggJoinShape *) a->p[0])->resid, ((const SiftAggJoinShape *) a->p[0])->fact->joininfo, ((const SiftAggJoinShape *) a->p[0])->series ? ((const SiftAggJoinShape *) a->p[0])->series->args : NULL, ((const SiftAggJoinShape *) a->p[0])->elem}, .i = {((const SiftAggJoinShape *) a->p[0])->nd}};
			return;
		case 26:
			a->u[0] = agg_planned_expr_may_raise(a->p[0], a->p[1]);
			return;
		case 27:
			*a = (SiftPbLeafArgs) {.p = {((const SiftAggJoinShape *) a->p[0])->dim[a->i[0]].on, ((const SiftAggJoinShape *) a->p[0])->dim[a->i[0]].rel ? ((const SiftAggJoinShape *) a->p[0])->dim[a->i[0]].rel->joininfo : NIL}, .i = {((const SiftAggJoinShape *) a->p[0])->dim[a->i[0]].nkeys}};
			return;
		case 28:
			a->u[0] = agg_planned_expr_may_raise_after(a->p[0], unconstify(Node *, ((const SiftAggJoinShape *) a->p[1])->dim[a->i[0]].probe[a->i[1]]), a->p[2]);
			return;
		case 29:
			a->u[0] = ((const AggPlan *) a->p[0])->tests != NIL;
			return;
	}
}

static char *
pb_exc_text(const char *pl, uint32 ln)
{
	Jsonb	   *jb = memcpy(palloc(ln), pl, ln);
	JsonbValue	jv;

	if (!JsonbExtractScalar(&jb->root, &jv))
		return JsonbToCString(NULL, &jb->root, (int) ln);
	return jv.type == jbvString ? pnstrdup(jv.val.string.val, jv.val.string.len) : jv.type == jbvNumeric ? DatumGetCString(DirectFunctionCall1(numeric_out, NumericGetDatum(jv.val.numeric))) : jv.type == jbvBool ? pstrdup(jv.val.boolean ? "true" : "false") : NULL;
}

static PGFunction
pb_text_in(Oid ty)
{
	return ty == FLOAT4OID ? float4in : ty == FLOAT8OID ? float8in : ty == INT2OID ? int2in : ty == INT4OID ? int4in : ty == INT8OID ? int8in : boolin;
}

static Oid
pb_rel_opf(Relation rel, bool tb, int att, Oid ty)
{
	const SiftStoreOps *ops;
	SiftStoreSchema sch;

	if (!tb)
		return rel->rd_opfamily[att - 1];
	ops = sift_store_ops_for_oid(RelationGetRelid(rel), true);
	if (ops && ops->schema(RelationGetRelid(rel), true, &sch) && sch.att_opfamily && att <= sch.natts && OidIsValid(sch.att_opfamily[att]))
		return sch.att_opfamily[att];
	return lookup_type_cache(ty, TYPECACHE_BTREE_OPFAMILY)->btree_opf;
}

static void
op_qual_fuse(SiftPbLeafArgs *a)
{
	switch (a->u[0])
	{
		case 0:
			*a = (SiftPbLeafArgs) {.p = {(void *) ((const SiftAggFuseArm *) a->p[0])->spec->indexqual, (void *) ((const SiftAggFuseArm *) a->p[1])->spec->indexqual}, .u = {(uint64) sift_agg_ext_piped(((const SiftAggFuseArm *) a->p[0])->spec->ext) | ((uint64) sift_agg_ext_piped(((const SiftAggFuseArm *) a->p[1])->spec->ext) << 1)}, .i = {((const SiftAggFuseArm *) a->p[0])->lead_att, ((const SiftAggFuseArm *) a->p[1])->lead_att, ((const SiftAggFuseArm *) a->p[0])->key_set.n, ((const SiftAggFuseArm *) a->p[1])->key_set.n}};
			return;
		case 1:
			{
				SiftAggFuseArm *ar = a->p[0];
				Relation	rl = a->p[1];
				const SiftAggSpec *sp = a->p[2];
				bool		tb = a->u[1] != 0;
				const SiftStoreOps *ops = sift_store_ops_for_oid(RelationGetRelid(rl), tb);
				int			la = sp->nparts > 0 ? 0 : (ops && ops->order ? ops->order->lead_att(RelationGetRelid(rl), tb) : 0);
				Oid			opf = la > 0 ? pb_rel_opf(rl, tb, la, TupleDescAttr(RelationGetDescr(rl), la - 1)->atttypid) : InvalidOid;

				ar->spec = (const struct SiftAggSpec *) sp;
				ar->lead_att = la;
				ar->quals = sp->indexqual;
				ar->jsonqual = sp->jsonqual;
				ar->may_union = sift_pb_may_union_cb;
				ar->key_set = (SiftScanSpans) {0};
				*a = (SiftPbLeafArgs) {.p = {sp->indexqual}, .u = {opf}, .i = {la}};
				return;
			}
		case 2:
			((SiftAggFuseArm *) a->p[0])->key_set.n = (int) a->i[0];
			for (int i = 0; i < (int) a->i[0]; i++)
				((SiftAggFuseArm *) a->p[0])->key_set.span[i] = (SiftScanSpan) {((int64 *) a->p[1])[i], ((int64 *) a->p[2])[i]};
			return;
		case 3:
			{
				const char *nm = a->p[0];
				int			ty, off;
				pg_tz	   *tz = NULL;
				DateTimeErrorExtra ex;

				a->p[0] = DecodeTimezoneAbbrev(0, downcase_truncate_identifier(nm, strlen(nm), false), &ty, &off, &tz, &ex) != 0 ? NULL : (ty == TZ || ty == DTZ) ? pg_tzset_offset(-off) : ty == DYNTZ ? tz : pg_tzset(nm);
				return;
			}
		case 4:
			{
				const pg_tz *tz = sift_agg_resolve_tz(TextDatumGetCString(((const Const *) a->p[0])->constvalue));

				a->u[0] = tz != NULL && zone_is_utc(tz);
				return;
			}
		case 5:
			((SiftAggStep *) a->p[1])->us = a->i[0];
			((SiftAggStep *) a->p[1])->zone = a->i[0] > 0 && a->u[1] ? zone_open(a->p[0], session_timezone) : NULL;
			return;
		case 6:
			{
				const SiftAggStep *st = a->p[0];
				const SiftVec *v = a->p[1];
				const SiftBatchSel *bs = a->p[2];
				SiftBatchSel *hd = a->p[3];
				const int64 *t = v->data, *off = NULL;

				*hd = (SiftBatchSel) {.n_raw = bs->n_raw};
				if (st->zone)
				{
					int64		lo = PG_INT64_MAX, hi = PG_INT64_MIN;

					for (uint16 w = 0; w < (bs->n_raw + 63) / 64; w++)
						for (uint64 b = bs->mask[w]; b; b &= b - 1)
						{
							uint16		r = (uint16) (w * 64 + __builtin_ctzll(b));

							if ((v->all_valid || ((v->valid[r >> 6] >> (r & 63)) & 1)) && !TIMESTAMP_NOT_FINITE(t[r]))
								lo = Min(lo, t[r]), hi = Max(hi, t[r]);
						}
					if (lo <= hi)
						zone_cover(st->zone, lo, hi);
					for (uint16 w = 0; w < (bs->n_raw + 63) / 64; w++)
						for (uint64 b = bs->mask[w]; b; b &= b - 1)
						{
							uint16		r = (uint16) (w * 64 + __builtin_ctzll(b));

							pb_tz_off[r] = (v->all_valid || ((v->valid[r >> 6] >> (r & 63)) & 1)) && !TIMESTAMP_NOT_FINITE(t[r]) ? zone_offset_at(st->zone, t[r]) : 0;
						}
					off = pb_tz_off;
				}
				*a = (SiftPbLeafArgs) {.p = {(void *) t, v->all_valid ? NULL : (void *) v->valid, (void *) bs->mask, (void *) off, hd->mask}, .u = {bs->n_raw}, .i = {st->us}};
				return;
			}
		case 7:
			((SiftBatchSel *) a->p[0])->n_active = (uint16) a->u[1];
			((SiftBatchSel *) a->p[0])->all_active = a->u[1] == a->u[2];
			return;
		case 8:
			{
				Oid			ty = (Oid) a->u[1];
				uint32		cls = (uint32) (a->u[2] & 0xff), ln = (uint32) a->u[3];
				bool		jc = (a->u[2] >> 8) != 0, err = false;
				SiftAggJsonValue *out = a->p[1];
				ErrorSaveContext esc = {T_ErrorSaveContext};

				if (jc && cls != SAGG_C_F64)
				{
					Jsonb	   *jb = memcpy(palloc(ln), a->p[0], ln);
					JsonbValue	jv;
					int64		v;

					if (!JsonbExtractScalar(&jb->root, &jv) || (jv.type != (ty == BOOLOID ? jbvBool : jbvNumeric) && jv.type != jbvNull))
						a->u[0] = SAGG_JX_RAISES;
					else if (jv.type == jbvNull)
						a->u[0] = SAGG_JX_NULL;
					else if (ty == BOOLOID)
						out->value = BoolGetDatum(jv.val.boolean), a->u[0] = SAGG_JX_VALUE;
					else if ((v = sift_numeric_int8(jv.val.numeric, &err), err) || (ty == INT4OID && (v < PG_INT32_MIN || v > PG_INT32_MAX)) || (ty == INT2OID && (v < PG_INT16_MIN || v > PG_INT16_MAX)))
						a->u[0] = SAGG_JX_RAISES;
					else
						out->value = ty == INT8OID ? Int64GetDatum(v) : ty == INT4OID ? Int32GetDatum((int32) v) : Int16GetDatum((int16) v), a->u[0] = SAGG_JX_VALUE;
					return;
				}
				char	   *s = NULL;
				bool		rz = false;

				if (jc)
				{
					Jsonb	   *jb = memcpy(palloc(ln), a->p[0], ln);
					JsonbValue	jv;
					bool		sc = JsonbExtractScalar(&jb->root, &jv);

					rz = !sc || (jv.type != jbvNumeric && jv.type != jbvNull);
					s = sc && jv.type == jbvNumeric ? DatumGetCString(DirectFunctionCall1(numeric_out, NumericGetDatum(jv.val.numeric))) : NULL;
				}
				else
					s = pb_exc_text(a->p[0], ln);
				SiftAggJsonExc res = rz ? SAGG_JX_RAISES : !s ? SAGG_JX_NULL : SAGG_JX_VALUE;

				if (res == SAGG_JX_VALUE && cls == SAGG_C_TEXT)
					*out = (SiftAggJsonValue) {.text = s, .tlen = strlen(s)};
				else if (res == SAGG_JX_VALUE && !DirectInputFunctionCallSafe(pb_text_in(ty), s, InvalidOid, -1, (Node *) &esc, &out->value))
					res = SAGG_JX_RAISES;
				a->u[0] = (uint64) res;
				return;
			}
		case 9:
			{
				MemoryContext old = MemoryContextSwitchTo(a->p[1]);
				Oid			ty = (Oid) a->u[1];
				char	   *s;

				if (a->u[2])
					(void) DirectFunctionCall1(ty == INT2OID ? jsonb_int2 : ty == INT4OID ? jsonb_int4 : ty == INT8OID ? jsonb_int8 : ty == BOOLOID ? jsonb_bool : ty == FLOAT4OID ? jsonb_float4 : jsonb_float8, PointerGetDatum(memcpy(palloc((Size) a->u[3]), a->p[0], (Size) a->u[3])));
				else if ((s = pb_exc_text(a->p[0], (uint32) a->u[3])) != NULL)
					(void) DirectFunctionCall1(pb_text_in(ty), CStringGetDatum(s));
				MemoryContextSwitchTo(old);
				SIFT_INVARIANT(false, "the conversion of a value of a key that does not convert raises");
				return;
			}
		case 10:
			{
				Oid			ty = (Oid) a->u[1];

				SIFT_INVARIANT(ty == INT2OID || ty == INT4OID || ty == INT8OID, "the float8 cast to an integer raises for an integer type");
				(void) DirectFunctionCall1(ty == INT2OID ? numeric_int2 : ty == INT4OID ? numeric_int4 : numeric_int8, DirectFunctionCall1(float8_numeric, Float8GetDatum(a->d[0])));
				SIFT_INVARIANT(false, "the integer cast of a number out of the range of its type raises");
				return;
			}
		case 11:
			*a = (SiftPbLeafArgs) {.p = {AllocSetContextCreate(CurrentMemoryContext, "sift fuse gate check", ALLOCSET_SMALL_SIZES)}, .u = {((const SiftAggFuseCohort *) a->p[0])->same_keys}, .i = {((const SiftAggFuseCohort *) a->p[0])->narms, ((const SiftAggFuseCohort *) a->p[0])->union_keys.n}};
			return;
		case 12:
			{
				const SiftAggFuseArm *ar = ((const SiftAggFuseCohort *) a->p[0])->arms[a->i[0]];

				*a = (SiftPbLeafArgs) {.p = {(void *) ar->spec, (void *) ar->spec->indexqual}, .u = {sift_agg_ext_piped(ar->spec->ext)}};
				return;
			}
		case 13:
			{
				SiftAggSpec sp = *(const SiftAggSpec *) a->p[2];
				SiftClause	gt;

				a->u[0] = sift_agg_clause_make(a->p[0], a->p[1], &sp, &gt, NULL);
				return;
			}
		case 14:
			*a = (SiftPbLeafArgs) {.u = {((const SiftAggFuseCohort *) a->p[0])->same_keys}, .i = {((const SiftAggFuseCohort *) a->p[0])->narms}};
			return;
		case 15:
			a->p[0] = (void *) (a->u[1] ? ((const SiftAggScanArm *) a->p[1])[a->i[0]].spec->indexqual : ((const SiftAggFuseCohort *) a->p[0])->arms[a->i[0]]->spec->indexqual);
			return;
		case 16:
			{
				const SiftAggFuseCohort *c = a->p[0];
				const SiftAggScanSrc *sr = a->p[1];
				const SiftAggFuseArm *ld = c->arms[0];
				const SiftScanSpans *u = &c->union_keys;
				Relation	rl = sr->index ? sr->index : sr->heap;
				Datum		el[SIFT_FUSE_MAX_SPANS];
				int16		ln;
				bool		bv;
				char		al;

				a->p[0] = a->p[2];
				if (u->n == 0 || ld->lead_att <= 0)
					return;
				Oid			ty = TupleDescAttr(RelationGetDescr(rl), ld->lead_att - 1)->atttypid;

				for (int i = 0; i < u->n; i++)
				{
					if (u->span[i].hi - 1 != u->span[i].lo)
						return;
					el[i] = (ty == INT8OID || ty == TIMESTAMPOID || ty == TIMESTAMPTZOID) ? Int64GetDatum(u->span[i].lo) : ty == INT2OID ? Int16GetDatum((int16) u->span[i].lo) : Int32GetDatum((int32) u->span[i].lo);
				}
				Oid			opf = pb_rel_opf(rl, !sr->index, ld->lead_att, ty);
				Oid			ono = OidIsValid(opf) ? get_opfamily_member(opf, ty, ty, BTEqualStrategyNumber) : InvalidOid;

				if (!OidIsValid(ono))
					return;
				get_typlenbyvalalign(ty, &ln, &bv, &al);
				ScalarArrayOpExpr *sa = makeNode(ScalarArrayOpExpr);

				*sa = (ScalarArrayOpExpr) {.xpr.type = T_ScalarArrayOpExpr, .opno = ono, .opfuncid = get_opcode(ono), .useOr = true, .args = list_make2(makeVar(INDEX_VAR, ld->lead_att, ty, -1, InvalidOid, 0), makeConst(get_array_type(ty), -1, InvalidOid, -1, PointerGetDatum(construct_array(el, u->n, ty, ln, bv, al)), false, false)), .location = -1};
				a->p[0] = lappend(list_copy(a->p[2]), sa);
				return;
			}
		case 17:
			{
				PlanState  *ps = a->p[0];
				const SiftAggScanSrc *sr = a->p[2];
				int		   *nk = a->p[4];
				ScanKey		ks = NULL;

				if (a->u[1])
				{
					if (sr->index)
						*nk = sr->nkeys, ks = sr->keys;
					else if (!sr->ops->zone->table_json)
						*nk = 0;
					else if (!sr->ops->zone->quals_keys(sr->quals, &ks, nk))
						*nk = -1;
				}
				else if (sr->index)
				{
					IndexRuntimeKeyInfo *rt = NULL;
					int			nrt = 0;

					sift_agg_qual_scankeys(ps, sr->spec->jsonqual, sr->index, a->p[3], 0, &ks, nk, &rt, &nrt);
					if (nrt > 0)
						ExecIndexEvalRuntimeKeys(ps->ps_ExprContext, rt, nrt);
				}
				else if (!sr->ops->zone->table_json)
					*nk = 0;
				else
				{
					struct SiftStoreQuals *sq = sr->ops->zone->compile_quals(sr->heap, a->p[3], sr->spec->jsonqual, a->p[1]);

					sr->ops->zone->bind_quals(sr->heap, sq, ps->ps_ExprContext);
					if (!sr->ops->zone->quals_keys(sq, &ks, nk))
						*nk = -1;
				}
				a->p[0] = ks;
				return;
			}
		case 18:
			{
				SiftAggScanArm *ar = &((SiftAggScanArm *) a->p[1])[a->i[0]];

				ar->gate = NULL;
				if (a->p[2])
				{
					SiftAggSpec *ps = MemoryContextAlloc(a->p[0], sizeof(*ps));
					SiftClause *gt = MemoryContextAlloc(a->p[0], sizeof(*gt));

					*ps = *ar->spec;
					SIFT_INVARIANT(sift_agg_clause_make(a->p[0], a->p[2], ps, gt, NULL), "the quals of an arm of index %u are not compiled", ar->spec->relid);
					ar->spec = ps;
					ar->gate = gt;
				}
				return;
			}
	}
}

void
sift_pb_leaf_op_jstar(uint32 op, SiftPbLeafArgs *a)
{
	if (op == 1023)
		op_jstar(a);
	else
		op_qual_fuse(a);
}
