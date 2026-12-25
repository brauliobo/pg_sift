/* host_pg/plan_bridge_pg_scope.c - Window and scope PG leaf primitives. */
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

typedef struct WinRunFeed
{
	SiftAggSource *src;
	const SiftAggWindowSpec *spec;
	SiftWinCarry *carry;
	SiftAggBatch b;
} WinRunFeed;

struct SiftAggWindowRun
{
	SiftWindowExec *w;
	WinRunFeed	fd;
};

typedef SiftStatus (*ScopeRwExtCb) (void *, uint32, uint64, uint64, int, const uint64 *, int, const int32 *, int, uint8 *, int, uint64 *, SiftErrBuf *);
extern uint64 sift_scope_run(uint32 entry, void *ctx, ScopeRwExtCb cb, const uint64 *args, int nargs, uint64 *out4);
extern SiftStatus sift_pb_scope_rw_ext_cb(void *, uint32, uint64, uint64, int, const uint64 *, int, const int32 *, int, uint8 *, int, uint64 *, SiftErrBuf *);
extern void sift_pb_leaf_op_scope(uint32 op, SiftPbLeafArgs *a);

static uint32 pb_bb_k[64];
static int32 pb_bb_f[64], pb_bb_a[64];
static uint64 pb_leg_buf[192];

static bool
win_feed_next(void *p, SiftWinBatch *o)
{
	WinRunFeed *fd = p;
	const SiftAggWindowSpec *s = fd->spec;

	if (!fd->src->next(fd->src, &fd->b))
		return false;
	if (fd->carry)
		sift_win_carry_put(fd->carry, &fd->b);
	o->n = fd->b.n;
	o->tag = fd->b.tag;
	o->mask = fd->b.mask;
	for (int i = 0; i < s->win.n_part; i++)
		o->part[i] = &fd->b.col[s->part_slot[i]];
	for (int i = 0; i < s->win.n_ord; i++)
		o->ord[i] = &fd->b.col[s->ord_slot[i]];
	for (int f = 0; f < s->win.n_funcs; f++)
	{
		o->arg[f] = s->arg_slot[f] >= 0 ? &fd->b.col[s->arg_slot[f]] : NULL;
		o->arg2[f] = s->arg2_slot[f] >= 0 ? &fd->b.col[s->arg2_slot[f]] : NULL;
	}
	return true;
}

static void
win_feed_skip(void *p, const int64 *k, const bool *n)
{
	((WinRunFeed *) p)->src->skip(((WinRunFeed *) p)->src, k, n);
}

static bool
pb_is_marker(const Node *n)
{
	const FuncExpr *f = (const FuncExpr *) n;
	const char *nm = IsA(n, FuncExpr) && list_length(f->args) == 4 ? get_func_name(f->funcid) : NULL;

	return nm && strcmp(nm, "in_scope") == 0 && get_func_namespace(f->funcid) == get_namespace_oid("sift", true);
}

static bool
pb_holds_marker(Node *n, void *cx)
{
	return n != NULL && (pb_is_marker(n) || expression_tree_walker(n, pb_holds_marker, cx));
}

static Oid
pb_scope_tbl_oid(const ScopePlan *p)
{
	return planner_rt_fetch(p->leaf ? p->leaf->relid : p->fact->relid, p->root)->relid;
}

static void
op_range_win_scope(uint32 op, SiftPbLeafArgs *a)
{
	if (op == 1026)
	{
		switch (a->u[0])
		{
			case 0:
				a->d[0] = ((double (*) (double, double, void *)) a->p[0])(a->d[0], a->d[1], a->p[1]);
				return;
			case 1:
				*(SiftWinFrameSpec *) a->p[0] = (SiftWinFrameSpec) {.range = (int) a->i[0], .rows_frame = a->u[1] != 0, .frame_start = (int32) a->i[1], .frame_end = (int32) a->i[2]};
				return;
			case 2:
				{
					SiftAggWindowSpec *s = a->p[0];
					int			np = (int) a->i[0], no = (int) a->i[1], nf = (int) a->i[2];

					s->part_slot = palloc_array(int, Max(np, 1));
					s->ord_slot = palloc_array(int, no);
					s->part_collid = palloc_array(Oid, np);
					s->ord_collid = palloc_array(Oid, no);
					if (s->partsort)
						s->ps.ord = palloc_array(SiftWinPsKey, no), s->ps.part_slot = palloc_array(int, np);
					if (s->winx)
						return;
					s->win.funcs = palloc_aligned(nf * sizeof(SiftWinFuncSpec), _Alignof(SiftWinFuncSpec), 0);
					s->arg_slot = palloc_array(int, nf);
					s->arg2_slot = palloc_array(int, nf);
					s->arg_typid = palloc_array(Oid, nf);
					s->res_typid = palloc_array(Oid, nf);
					s->arg_scale = palloc_array(int16, nf);
					return;
				}
			case 3:
				a->u[0] = (uint64) sift_agg_scaled_numeric((SiftI128) {.lo = a->u[1], .hi = a->i[0]}, (int) a->i[1]);
				return;
			case 4:
				{
					SiftAggWindowRun *r = MemoryContextAllocAligned(a->p[0], sizeof(*r), alignof(SiftAggWindowRun), MCXT_ALLOC_ZERO);

					r->fd = (WinRunFeed) {.src = a->p[2], .spec = a->p[1], .carry = a->p[3]};
					r->w = sift_window_create(a->p[0], &((const SiftAggWindowSpec *) a->p[1])->win, (uint64) work_mem * 1024 / 4, win_feed_next, ((SiftAggSource *) a->p[2])->skip ? win_feed_skip : NULL, &r->fd, (SiftWinEmit) a->p[4], a->p[5]);
					a->p[0] = r;
					return;
				}
			case 5:
				{
					const ScopeSpec *s = a->p[0];
					List	   *ex = NIL, *qs = NIL;

					if (a->p[2])
					{
						for (int k = 0; k < s->ntopk_dims; k++)
							qs = lappend(qs, s->topk_dims[k].quals);
						ex = s->list_cube ? lappend(list_make5(a->p[2], qs, s->topk_dim_exprs, s->map_slot_vals, s->bin_band_vals), s->lc_filter_vals) : s->nbin_bands > 0 ? list_make5(a->p[2], qs, s->topk_dim_exprs, s->map_slot_vals, s->bin_band_vals) : list_make4(a->p[2], qs, s->topk_dim_exprs, s->map_slot_vals);
					}
					a->p[0] = list_make5(a->p[1], s->map_meas, sift_agg_scope_dim_pack(s), s->period_labels, ex);
					return;
				}
			case 6:
				{
					const List *pk = a->p[0];
					ScopeSpec  *s = palloc0(sizeof(*s));

					s->map_meas = lsecond(pk);
					s->period_labels = lfourth(pk);
					sift_agg_scope_dim_unpack(list_length(pk) >= 3 ? lthird(pk) : NIL, s);
					a->p[0] = s;
					return;
				}
			case 7:
				{
					ScopeSpec  *s = a->p[0];
					const List *ex = a->p[1];

					s->topk_dim_exprs = lthird(ex);
					s->map_slot_vals = list_length(ex) >= 4 ? list_nth(ex, 3) : NIL;
					s->bin_band_vals = list_length(ex) >= 5 ? list_nth(ex, 4) : NIL;
					s->lc_filter_vals = list_length(ex) >= 6 ? list_nth(ex, 5) : NIL;
					a->i[0] = s->nperiods;
					return;
				}
			case 8:
				{
					ScopeSpec  *s = a->p[0];
					const int  *ec = a->p[1];

					s->key_rel_groups = ec[0] > 0 ? palloc_array(ScopeKeyGroup, ec[0]) : NULL;
					s->topk_dims = ec[1] > 0 ? palloc_array(ScopeTopkDim, ec[1]) : NULL;
					s->period_shift = ec[2] > 0 ? palloc_array(Interval, ec[2]) : NULL;
					s->lookups = ec[3] > 0 ? palloc0_array(ScopeLookupJoin, ec[3]) : NULL;
					s->lookup_groups = ec[4] > 0 ? palloc0_array(ScopeLookupGroup, ec[4]) : NULL;
					*a = (SiftPbLeafArgs) {.p = {s->key_rel_groups, s->topk_dims, s->period_shift, s->lookups, s->lookup_groups}};
					return;
				}
			case 9:
				for (int k = 0; k < (int) a->i[0]; k++)
					((ScopeSpec *) a->p[0])->topk_dims[k].quals = list_nth(a->p[1], k);
				return;
			case 10:
				{
					ScopeSpec  *s = a->p[0];
					const int  *cn = a->p[1];

					s->col = cn[0] > 0 ? palloc_array(int, cn[0]) : NULL;
					s->bound_strat = cn[1] > 0 ? palloc_array(int, cn[1]) : NULL;
					s->agg = palloc_array(SiftAggCall, Max(cn[2], 1));
					*a = (SiftPbLeafArgs) {.p = {s->col, s->bound_strat, s->agg}};
					return;
				}
			case 11:
				{
					List	   *ixs = NIL;

					foreach_oid(ix, RelationGetIndexList(a->p[0]))
					{
						Oid			am = get_rel_relam(ix);
						HeapTuple	tp = (am == (Oid) a->u[1] || am == (Oid) a->u[2]) ? SearchSysCache1(INDEXRELID, ObjectIdGetDatum(ix)) : NULL;

						if (HeapTupleIsValid(tp))
						{
							if (((Form_pg_index) GETSTRUCT(tp))->indisvalid && ((Form_pg_index) GETSTRUCT(tp))->indislive)
								ixs = lappend_oid(ixs, ix);
							ReleaseSysCache(tp);
						}
					}
					a->p[0] = ixs;
					return;
				}
			case 12:
				a->u[0] = sift_scope_run(60, NULL, sift_pb_scope_rw_ext_cb, SIFT_U64S(SIFT_U64(a->p[0])), NULL) != 0;
				return;
			case 13:
				a->u[0] = sift_window_step(((SiftAggWindowRun *) a->p[0])->w);
				return;
			case 14:
				if (a->u[1] != SDB_OK)
					ereport(ERROR, (errcode(a->u[1] == SDB_STRIDE_MONTHS ? ERRCODE_FEATURE_NOT_SUPPORTED : ERRCODE_DATETIME_VALUE_OUT_OF_RANGE), errmsg("%s", sift_datebin_message((SiftDateBinStatus) a->u[1]))));
				return;
			case 15:
				a->u[0] = (uint64) sift_agg_numeric_from_words((uint64[2]) {(uint64) ((const SiftNumAvg *) a->p[0])->mag, (uint64) (((const SiftNumAvg *) a->p[0])->mag >> 64)}, 2, ((const SiftNumAvg *) a->p[0])->neg, ((const SiftNumAvg *) a->p[0])->scale);
				return;
			case 16:
				{
					const Const *c = a->p[0];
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

					*a = (!em && !lo.infinite && !hi.infinite && (et == DATEOID || et == TIMESTAMPOID || et == TIMESTAMPTZOID)) ? (SiftPbLeafArgs) {.u = {1}, .d = {(et == DATEOID ? (double) DatumGetDateADT(lo.val) : floor((double) DatumGetTimestamp(lo.val) / (double) USECS_PER_DAY)) + !lo.inclusive, (et == DATEOID ? (double) DatumGetDateADT(hi.val) : floor((double) DatumGetTimestamp(hi.val) / (double) USECS_PER_DAY)) - !hi.inclusive}} : (SiftPbLeafArgs) {0};
					return;
				}
			case 17:
				{
					TypeCacheEntry *tc = lookup_type_cache((Oid) a->u[2], TYPECACHE_BTREE_OPFAMILY);

					a->i[0] = OidIsValid(tc->btree_opf) ? get_op_opfamily_strategy((Oid) a->u[1], tc->btree_opf) : 0;
					return;
				}
			case 18:
				{
					Relation	hp = relation_open((Oid) a->u[1], AccessShareLock);
					int			cnt = 0;

					foreach_oid(ix, sift_scope_read_indexes(hp))
					{
						Relation	ir = try_relation_open(ix, AccessShareLock);
						const SiftScopeSpecs *sp = ir ? sift_scope_specs(ir) : NULL;

						for (int o = 0; sp && o < sp->n; o++)
						{
							SiftScopeLeg lg[2];
							int			n = sift_scope_legs(ir, o, lg);

							for (int l = 0; l < n && cnt < 64; l++, cnt++)
								pb_leg_buf[cnt * 3] = lg[l].rel, pb_leg_buf[cnt * 3 + 1] = lg[l].via_rel, pb_leg_buf[cnt * 3 + 2] = (uint64) (int64) lg[l].key;
						}
						if (ir)
							relation_close(ir, AccessShareLock);
					}
					relation_close(hp, AccessShareLock);
					*a = (SiftPbLeafArgs) {.p = {pb_leg_buf}, .i = {cnt}};
					return;
				}
			case 19:
				{
					ScalarArrayOpExpr *sa = a->p[0];
					const TargetEntry *te = a->p[1];
					Param	   *pm = makeNode(Param);
					SubLink    *in = makeNode(SubLink);

					*pm = (Param) {.xpr.type = T_Param, .paramkind = PARAM_SUBLINK, .paramid = te->resno, .paramtype = exprType((Node *) te->expr), .paramtypmod = exprTypmod((Node *) te->expr), .paramcollid = exprCollation((Node *) te->expr), .location = -1};
					*in = (SubLink) {.xpr.type = T_SubLink, .subLinkType = ANY_SUBLINK, .subselect = ((SubLink *) lsecond(sa->args))->subselect, .location = -1, .testexpr = (Node *) make_opclause(sa->opno, BOOLOID, false, linitial(sa->args), (Expr *) pm, InvalidOid, sa->inputcollid)};
					((OpExpr *) in->testexpr)->opfuncid = get_opcode(sa->opno);
					a->p[0] = in;
					return;
				}
			case 20:
				{
					SubLink    *in = a->p[0], *ar = makeNode(SubLink);
					const OpExpr *oe = (const OpExpr *) in->testexpr;
					ScalarArrayOpExpr *sa = makeNode(ScalarArrayOpExpr);

					*ar = (SubLink) {.xpr.type = T_SubLink, .subLinkType = ARRAY_SUBLINK, .subselect = in->subselect, .location = -1};
					*sa = (ScalarArrayOpExpr) {.xpr.type = T_ScalarArrayOpExpr, .opno = oe->opno, .opfuncid = oe->opfuncid, .useOr = true, .inputcollid = oe->inputcollid, .args = list_make2(copyObject(a->p[1]), ar), .location = -1};
					a->p[0] = sa;
					return;
				}
			case 21:
				ereport(ERROR, (errcode(ERRCODE_NUMERIC_VALUE_OUT_OF_RANGE), errmsg("bigint out of range")));
				return;
			case 22:
				{
					int16		ln = -1;
					bool		bv = false;

					if (a->u[2] != 0)
						get_typlenbyval((Oid) a->u[2], &ln, &bv);
					a->u[0] = (uint64) datumCopy((Datum) a->u[1], bv, ln);
					return;
				}
			case 23:
				a->u[0] = (uint64) sift_int_key_datum((Oid) a->u[1], a->i[0]);
				return;
		}
		return;
	}
	ScopePlan  *sp = a->p[0];

	switch (a->u[0])
	{
		case 0:
			{
				int			m = 0, bm = 0;

				if (sp->spec.map_each || !sift_agg_scope_bin_filter(sp, a->p[1], &m, &bm) || (sp->bin_qual_meas >= 0 && sp->bin_qual_meas != m))
				{
					a->u[0] = 0;
					return;
				}
				sp->bin_qual_meas = m;
				sp->bin_qual_mask &= bm;
				a->u[0] = 1;
				return;
			}
		case 1:
			{
				const Node *br = sift_strip_relabel(a->p[1]);
				const CaseExpr *ce = br && IsA(br, CaseExpr) ? (const CaseExpr *) br : NULL;

				*a = (!sp->spec.nbin_bands && ce && !ce->arg && ce->args) ? (SiftPbLeafArgs) {.p = {ce->args, ce->defresult}, .u = {1 | ((uint64) sp->spec.map_each << 1), ce->casetype, ce->casecollid}} : (SiftPbLeafArgs) {0};
				return;
			}
		case 2:
			a->u[0] = sift_agg_scope_const_lists_equal(list_make1(a->p[0]), a->p[1]);
			return;
		case 3:
			{
				const CaseWhen *w = a->p[1];
				int			pm = 0, m = -1;
				bool		ok = w->result && IsA(w->result, Const) && (a->u[1] ? sift_agg_scope_map_bin_filter(sp, (const Node *) w->expr, &pm) : sift_agg_scope_bin_filter(sp, (const Node *) w->expr, &m, &pm));

				*a = ok ? (SiftPbLeafArgs) {.p = {w->result}, .u = {1}, .i = {m, pm}} : (SiftPbLeafArgs) {0};
				return;
			}
		case 4:
			sp->spec.nbin_bands = (int) a->i[0];
			sp->spec.bin_band_meas = (int) a->i[1];
			memcpy(sp->spec.bin_band_masks, a->p[3], (Size) a->i[0]);
			sp->spec.bin_band_vals = a->p[1];
			sp->bin_band_expr = a->p[2];
			return;
		case 5:
			{
				int			na = sp->spec.naggs;
				bool		hk = false;
				uint32	   *ks = na <= 64 ? pb_bb_k : palloc((Size) na * sizeof(uint32));
				int32	   *fs = na <= 64 ? pb_bb_f : palloc((Size) na * sizeof(int32));
				int32	   *as = na <= 64 ? pb_bb_a : palloc((Size) na * sizeof(int32));

				for (int i = 0; i < sp->spec.ncols; i++)
					hk |= sp->spec.col[i] == SCOPE_COL_KEYS;
				for (int j = 0; j < na; j++)
					ks[j] = (uint32) sp->spec.agg[j].kind, fs[j] = sp->spec.agg[j].fclause, as[j] = sp->spec.agg[j].arg.attno;
				*a = (SiftPbLeafArgs) {.p = {ks, fs, as, sp->spec.bin_band_masks}, .u = {(uint64) sp->spec.nbin_bands, (uint64) na, (uint64) sp->spec.map_each | ((uint64) sp->spec.has_dim_usage << 1) | ((uint64) sp->has_distinct_agg << 2) | ((uint64) hk << 3), sp->spec.map_agg_mask, (uint64) (uint8) sp->bin_qual_mask}, .i = {sp->bin_qual_meas, sp->spec.bin_band_meas, sp->spec.nlookups}};
				return;
			}
		case 6:
			*a = (sp->spec.by_member && !sp->spec.by_key && !sp->spec.by_month && !sp->spec.ngroup_dims && !sp->spec.nkey_rel_groups && !sp->spec.map_each && !sp->spec.nlookups && !sp->spec.grouped_const && !sp->leaf) ? (SiftPbLeafArgs) {.p = {sp->root}, .u = {1}, .i = {sp->layout.member_col}} : (SiftPbLeafArgs) {0};
			return;
		case 8:
			{
				Oid			rid = sp->index ? sp->index->indexoid : pb_scope_tbl_oid(sp);
				SiftStoreSchema sch;

				if (!sp->index && !sp->table_opfamily && sp->ops->schema(rid, true, &sch))
					sp->table_opfamily = sch.att_opfamily;
				sp->irel = relation_open(rid, AccessShareLock);
				sp->summary = sp->summary_index ? index_open(sp->summary_index->indexoid, AccessShareLock) : NULL;
				return;
			}
		case 9:
			{
				Oid			rid = pb_scope_tbl_oid(sp);

				if (!(sp->ops = sift_store_ops_for_oid(rid, true)) || sp->ops->scope != sp->scope)
				{
					a->u[0] = 0;
					return;
				}
				Relation	r = table_open(rid, AccessShareLock);

				a->u[0] = sp->scope->readable(r);
				table_close(r, NoLock);
				return;
			}
		case 10:
			{
				const IndexOptInfo *ix = a->p[1];

				if ((ix->indpred && !ix->predOK) || ix->hypothetical || !sift_store_ops_may_own(ix->relam, false) || !(sp->ops = sift_store_ops_for_oid(ix->indexoid, false)) || sp->ops->scope != sp->scope)
				{
					a->u[0] = 0;
					return;
				}
				foreach_ptr(Node, pr, ix->indpred)
					if (!(IsA(pr, NullTest) && ((const NullTest *) pr)->nulltesttype == IS_NULL && !((const NullTest *) pr)->argisrow && IsA(((const NullTest *) pr)->arg, Var)))
					{
						a->u[0] = 0;
						return;
					}
				Relation	ir = index_open(ix->indexoid, AccessShareLock);

				a->u[0] = sp->scope->readable(ir);
				index_close(ir, NoLock);
				return;
			}
		case 11:
			{
				RelOptInfo *rl = a->p[1];
				IndexOptInfo *ix = a->p[2], *bs = NULL;
				Oid			to = pb_scope_tbl_oid(sp);

				sp->summary_index = NULL;
				if (!sp->scope->derived_layout || ix->hypothetical)
				{
					a->u[0] = 0;
					return;
				}
				if (ix->indpred && !ix->predOK)
				{
					a->u[0] = 1;
					return;
				}
				Relation	hp = table_open(to, AccessShareLock);
				Oid			oid = sift_derived_plan_base_oid(hp, ix->indexoid);

				table_close(hp, NoLock);
				if (!OidIsValid(oid))
				{
					a->u[0] = 2;
					return;
				}
				if (oid != to)
				{
					foreach_node(IndexOptInfo, cd, rl->indexlist)
						if (cd->indexoid == oid && (!cd->indpred || cd->predOK))
						{
							bs = cd;
							break;
						}
					if (!bs)
					{
						a->u[0] = 1;
						return;
					}
				}
				sp->ops = sift_store_ops_for_oid(oid, !bs);
				if (!sp->ops || sp->ops->scope != sp->scope)
				{
					a->u[0] = 0;
					return;
				}
				Relation	br = relation_open(oid, AccessShareLock);
				SiftScopeReadiness st;

				if (sp->scope->derived_readiness)
				{
					Relation	sr = index_open(ix->indexoid, AccessShareLock);

					st = sp->scope->derived_readiness(br, sr, GetActiveSnapshot());
					index_close(sr, NoLock);
				}
				else
					st = sp->scope->readiness(br, GetActiveSnapshot());
				relation_close(br, NoLock);
				*a = (SiftPbLeafArgs) {.p = {bs}, .u = {3, (uint64) st}};
				return;
			}
		case 12:
			sp->summary_index = a->p[2] ? (sp->leaf ? sift_agg_index_as_parent(sp->root, sp->leaf, sp->fact->relid, a->p[2]) : a->p[2]) : NULL;
			if (a->p[2] && !sp->summary_index)
			{
				a->u[0] = 0;
				return;
			}
			sp->leaf_index = a->p[1];
			sp->index = a->p[1] && sp->leaf ? sift_agg_index_as_parent(sp->root, sp->leaf, sp->fact->relid, a->p[1]) : a->p[1];
			a->u[0] = !a->p[1] || sp->index != NULL;
			return;
		case 13:
			{
				const Query *u = a->p[0], *aq = rt_fetch(((RangeTblRef *) ((SetOperationStmt *) u->setOperations)->larg)->rtindex, u->rtable)->subquery;
				const SiftScopeLeg *lg = a->p[1];

				a->i[0] = InvalidAttrNumber;
				foreach_node(TargetEntry, te, aq->targetList)
					if (IsA(te->expr, Var) && ((Var *) te->expr)->varattno == lg->key && rt_fetch(((Var *) te->expr)->varno, aq->rtable)->relid == lg->rel)
					{
						a->i[0] = te->resno;
						return;
					}
				return;
			}
		case 14:
			if (sp->summary)
				index_close(sp->summary, NoLock);
			relation_close(sp->irel, NoLock);
			return;
		case 15:
			a->i[0] = sp->summary ? 1 : sp->scope->nscopes(sp->irel);
			return;
		case 16:
			*a = (SiftPbLeafArgs) {.u = {pb_holds_marker(a->p[0], NULL), pb_is_marker(a->p[0])}};
			return;
		case 17:
			{
				AggPlan    *p = a->p[0];

				if (!p->spec.marker)
					p->spec.marker = palloc0(sizeof(SiftAggMarker)), p->spec.marker->ord = -1;
				if (!p->spec.marker->why)
					p->spec.marker->why = a->p[1];
				return;
			}
		case 18:
			{
				AggPlan    *p = a->p[0];
				const FuncExpr *f = a->p[1];
				bool		rs = p->index && !p->in_filter && p->ops && p->ops->scope && p->ops->zone && planner_rt_fetch(p->rel->relid, p->root)->relkind == RELKIND_RELATION;

				if (!rs)
					*a = (SiftPbLeafArgs) {.p = {(void *) "the scan reads no scope"}};
				else if (!a->u[1])
					*a = (SiftPbLeafArgs) {.p = {(void *) "scope qual inside another expression"}};
				else if (p->spec.marker && p->spec.marker->ord >= 0)
				{
					if (!p->spec.marker->left)
						p->spec.marker->left = "second scope qual: a scan reads one scope";
					*a = (SiftPbLeafArgs) {0};
				}
				else
				{
					Node	   *a0 = sift_strip_relabel(list_nth(f->args, 0)), *a1 = sift_strip_relabel(list_nth(f->args, 1)), *a3 = sift_strip_relabel(list_nth(f->args, 3));
					const Const *idx = IsA(a0, Const) && !((Const *) a0)->constisnull ? (const Const *) a0 : NULL;
					const Const *nm = IsA(a1, Const) && !((Const *) a1)->constisnull ? (const Const *) a1 : NULL;
					const Const *ks = IsA(a3, Const) && !((Const *) a3)->constisnull ? (const Const *) a3 : NULL;
					const Var  *v = (const Var *) sift_strip_relabel(lthird(f->args));
					int			col = 0, ord = -1;

					if (!idx || !nm || !ks)
						*a = (SiftPbLeafArgs) {.p = {(void *) "scope index, name or keys are not constants"}};
					else if (DatumGetObjectId(idx->constvalue) != p->relid)
						*a = (SiftPbLeafArgs) {.p = {(void *) "scope index is not the scanned index"}};
					else if (ks->consttype == INT8ARRAYOID && array_contains_nulls(DatumGetArrayTypeP(ks->constvalue)))
						*a = (SiftPbLeafArgs) {.p = {(void *) "a scope key is NULL"}};
					else
					{
						if (IsA(v, Var) && v->varno == p->rel->relid && !v->varlevelsup)
							for (int i = 0; i < p->index->ncolumns && !col; i++)
								if (p->index->indexkeys[i] == v->varattno)
									col = i + 1;
						if (!col)
						{
							*a = (SiftPbLeafArgs) {.p = {(void *) "member key is not a column of the scanned index"}};
							return;
						}
						Relation	ir = index_open(p->relid, NoLock);

						if (!p->ops->scope->readable(ir))
							ord = -2;
						else
						{
							const SiftScopeSpecs *ss = sift_scope_specs(ir);
							const char *kn = TextDatumGetCString(nm->constvalue);
							SiftScopeLayout ly;

							for (int o = 0; ss && o < ss->n; o++)
								if (strcmp(ss->s[o]->key_name, kn) == 0)
								{
									ord = p->ops->scope->layout(ir, o, &ly) && ly.member_col == col ? o : -1;
									break;
								}
						}
						index_close(ir, NoLock);
						if (ord < 0)
							*a = (SiftPbLeafArgs) {.p = {(void *) (ord == -2 ? "the scope summary of the index is not current" : "no scope of that name is declared on the member key")}};
						else
						{
							if (!p->spec.marker)
								p->spec.marker = palloc0(sizeof(SiftAggMarker));
							p->spec.marker->ord = ord;
							p->spec.marker->member_col = col;
							p->spec.marker->keys = (Const *) copyObject(ks);
							a->u[0] = 1;
						}
					}
				}
				return;
			}
		case 19:
			{
				const SiftAggMarker *m = a->p[0];

				a->p[0] = list_make5(list_make2_int(m->ord, m->member_col), m->keys, m->why ? list_make1(makeString(pstrdup(m->why))) : NIL, m->left ? list_make1(makeString(pstrdup(m->left))) : NIL, NIL);
				return;
			}
		case 20:
			{
				const List *l = a->p[0];
				SiftAggMarker *m = palloc0(sizeof(*m));

				*m = (SiftAggMarker) {.ord = linitial_int(linitial(l)), .member_col = lsecond_int(linitial(l)), .keys = lsecond(l), .why = lthird(l) ? strVal(linitial(lthird(l))) : NULL, .left = lfourth(l) ? strVal(linitial(lfourth(l))) : NULL};
				a->p[0] = m;
				return;
			}
		case 21:
			{
				SiftAggSpec *s = a->p[0];
				EState	   *es = a->p[1];
				SiftAggMarker *m = s->marker;

				if (!m || m->ord < 0 || ((int) a->i[0] & EXEC_FLAG_EXPLAIN_ONLY))
					return;
				Relation	ix = index_open(s->relid, AccessShareLock), hp = table_open(ix->rd_index->indrelid, AccessShareLock);
				Form_pg_attribute at = TupleDescAttr(RelationGetDescr(ix), m->member_col - 1);
				SiftScopeMembers mm;
				Datum	   *ks;
				int			nk;

				if (m->keys->consttype != INT8ARRAYOID)
					nk = 1, ks = palloc(sizeof(Datum)), ks[0] = m->keys->constvalue;
				else
					deconstruct_array(DatumGetArrayTypeP(m->keys->constvalue), INT8OID, sizeof(int64), FLOAT8PASSBYVAL, TYPALIGN_DOUBLE, &ks, NULL, &nk);
				sift_store_ops_require(s->relid, false)->scope->key_members(hp, ix, m->ord, es->es_snapshot, INT8OID, ks, nk, at->atttypid, NULL, 0, es->es_query_cxt, false, &mm, &m->router);
				Size		nd = (Size) mm.n * (sizeof(Datum) + sizeof(uint32));

				sift_budget_check(mm.n > 0 && !mm.member ? Max(nd, (Size) work_mem * 1024 + 1) : nd, work_mem, "the members of the scope keys", "work_mem", NULL);
				m->members = mm.n;
				ScalarArrayOpExpr *sa = makeNode(ScalarArrayOpExpr);
				Oid			eq = lookup_type_cache(at->atttypid, TYPECACHE_EQ_OPR)->eq_opr;

				*sa = (ScalarArrayOpExpr) {.xpr.type = T_ScalarArrayOpExpr, .opno = eq, .opfuncid = get_opcode(eq), .useOr = true, .inputcollid = at->attcollation, .args = list_make2(makeVar(INDEX_VAR, m->member_col, at->atttypid, at->atttypmod, at->attcollation, 0), makeConst(get_array_type(at->atttypid), -1, InvalidOid, -1, PointerGetDatum(construct_array(mm.member, (int) mm.n, at->atttypid, at->attlen, at->attbyval, at->attalign)), false, false))};
				m->qual = (Expr *) sa;
				s->indexqual = lappend(s->indexqual, m->qual);
				if (m->router)
				{
					int64		kp, tt;

					sift_store_ops_require(s->relid, false)->scope->router_counts(m->router, &kp, &tt);
					m->units_skipped = tt - kp;
				}
				table_close(hp, NoLock);
				index_close(ix, NoLock);
				return;
			}
		case 22:
			{
				const SiftAggMarker *m = a->p[0];
				ExplainState *es = a->p[1];

				if (!m)
					return;
				if (m->ord >= 0)
				{
					Relation	ix = index_open((Oid) a->u[1], AccessShareLock);

					ExplainPropertyText("Scope Index", psprintf("%s (%s)", RelationGetRelationName(ix), sift_scope_specs(ix)->s[m->ord]->key_name), es);
					index_close(ix, AccessShareLock);
					ExplainPropertyInteger("Scope Key Count", NULL, sift_agg_scope_const_keys(m->keys), es);
					ExplainPropertyText("Scope Row Matching", "Once per member", es);
					if (es->analyze && m->qual)
					{
						ExplainPropertyInteger("Scope Members", NULL, m->members, es);
						ExplainPropertyInteger("Scope Storage Units Skipped", NULL, m->units_skipped, es);
					}
				}
				if (m->ord < 0 && m->why)
					ExplainPropertyText("Scope Fallback", m->why, es);
				if (m->left)
					ExplainPropertyText("Remaining Scope Filter", m->left, es);
				return;
			}
		case 23:
			{
				const Node *br = sift_strip_relabel(a->p[1]);

				*a = (SiftPbLeafArgs) {.u = {br && IsA(br, Var)}, .i = {br && IsA(br, Var) ? sift_agg_scope_index_col(sp, (const Var *) br) : 0, sift_agg_scope_period_col(sp, a->p[1])}};
				return;
			}
		case 24:
			sp->spec.member_rollup = true;
			return;
		case 25:
			{
				Relation	ix = index_open((Oid) a->u[1], AccessShareLock);
				const SiftScopeSpecs *ss = sift_scope_specs(ix);
				int			cnt = 0;

				for (int o = 0; ss && o < ss->n; o++)
				{
					SiftScopeLeg l[2];
					int			n = sift_scope_legs(ix, o, l);

					for (int i = 0; i < n && cnt < 64; i++, cnt++)
						pb_leg_buf[cnt * 3] = l[i].rel, pb_leg_buf[cnt * 3 + 1] = l[i].via_rel, pb_leg_buf[cnt * 3 + 2] = (uint64) (int64) l[i].key;
				}
				index_close(ix, AccessShareLock);
				*a = (SiftPbLeafArgs) {.p = {pb_leg_buf}, .u = {ss != NULL}, .i = {cnt}};
				return;
			}
		case 26:
			a->u[0] = has_subclass((Oid) a->u[1]);
			return;
		case 27:
			{
				PlannerInfo *rt = a->p[0];

				a->p[0] = NULL;
				foreach_node(EquivalenceClass, ec, rt->eq_classes)
				{
					Node	   *ky = NULL, *ot = NULL;

					foreach_node(EquivalenceMember, em, ec->ec_members)
					{
						const Var  *v = (const Var *) sift_strip_relabel((Node *) em->em_expr);

						if (IsA(v, Var) && v->varno == (Index) a->i[1] && v->varattno == (AttrNumber) a->i[0])
							ky = (Node *) em->em_expr;
						else if (bms_equal(em->em_relids, bms_make_singleton((int) a->i[2])) && !IsA(v, Var))
							ot = (Node *) em->em_expr;
					}
					if (ky && ot)
					{
						a->p[0] = psprintf("(%s = %s)", sift_agg_deparse_planning(rt, ky, true), sift_agg_deparse_planning(rt, ot, true));
						return;
					}
				}
				return;
			}
		case 28:
			*a = (SiftPbLeafArgs) {.p = {((PlannerInfo *) a->p[0])->join_info_list, ((PlannerInfo *) a->p[0])->all_baserels}};
			return;
		case 29:
			*a = (SiftPbLeafArgs) {.p = {((const SpecialJoinInfo *) a->p[0])->syn_righthand}, .u = {(uint64) ((const SpecialJoinInfo *) a->p[0])->jointype}};
			return;
		case 30:
			foreach_node(EquivalenceClass, ec, ((PlannerInfo *) a->p[0])->eq_classes)
			{
				bool		ky = false, ot = false;

				if (ec->ec_has_const || ec->ec_has_volatile)
					continue;
				foreach_node(EquivalenceMember, em, ec->ec_members)
				{
					const Var  *v = (const Var *) sift_strip_relabel((Node *) em->em_expr);

					if (IsA(v, Var) && !v->varlevelsup)
						ky |= v->varno == (Index) a->i[1] && v->varattno == (AttrNumber) a->i[0], ot |= v->varno != (Index) a->i[1];
				}
				if (ky && ot)
				{
					a->u[0] = 1;
					return;
				}
			}
			a->u[0] = 0;
			return;
	}
}

void
sift_pb_leaf_op_scope(uint32 op, SiftPbLeafArgs *a)
{
	op_range_win_scope(op, a);
}
