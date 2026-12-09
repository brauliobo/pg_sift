/*
 * col/f2/agg/two_scope/plan.c - eligibility, binding, and entrypoint for two-level scope summary execution.
 */
/* check-memory: allow-allocs bounded to one statement's spans, predicates, and scope handle */
#include "postgres.h"

#include <stdlib.h>

#include "access/attmap.h"
#include "access/stratnum.h"
#include "catalog/pg_type_d.h"
#include "executor/executor.h"
#include "miscadmin.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"
#include "port/pg_bitutils.h"
#include "rewrite/rewriteManip.h"
#include "utils/array.h"
#include "utils/date.h"
#include "utils/lsyscache.h"
#include "utils/memutils.h"

#include "agg/filter/pg.h"
#include "agg/group/int.h"
#include "agg/scope/route.h"
#include "agg/star/run.h"
#include "agg/vexpr/str.h"
#include "col/f2/agg/preagg.h"
#include "col/f2/agg/scope/int.h"
#include "col/f2/agg/two_scope/int.h"
#include "col/f2/agg/unnest/int.h"
#include "col/f2/cube/span.h"
#include "col/f2/scope/dims_int.h"
#include "col/f2/scope/map_meas.h"
#include "core/horizon.h"
#include "core/memtrack.h"
#include "core/store/ops.h"
#include "core/zoneoff.h"

static int
day_span_cmp(const void *a, const void *b)
{
	const DaySpan *x = a;
	const DaySpan *y = b;

	if (x->lo != y->lo)
		return x->lo < y->lo ? -1 : 1;
	return (x->hi > y->hi) - (x->hi < y->hi);
}

int
two_scope_merge_day_spans(DaySpan *sp, int n)
{
	int			out = 0;

	if (n <= 0)
		return 0;
	qsort(sp, n, sizeof(*sp), day_span_cmp);
	for (int i = 0; i < n; i++)
	{
		if (sp[i].lo > sp[i].hi)
			continue;
		if (out == 0 || (sp[i].lo != PG_INT64_MIN && sp[i].lo > sp[out - 1].hi + 1 && sp[out - 1].hi < PG_INT64_MAX))
			sp[out++] = sp[i];
		else if (sp[i].hi > sp[out - 1].hi)
			sp[out - 1].hi = sp[i].hi;
	}
	return out;
}

int
two_scope_intersect_day_spans(const DaySpan *a, int na, const DaySpan *b, int nb, DaySpan *out)
{
	int			n = 0;

	for (int i = 0; i < na; i++)
		for (int j = 0; j < nb; j++)
		{
			const int64 lo = Max(a[i].lo, b[j].lo);
			const int64 hi = Min(a[i].hi, b[j].hi);

			if (lo <= hi)
			{
				if (n >= SIFT_PREAGG_VQUAL_MAX_SPANS)
					return -1;
				out[n++] = (DaySpan) {lo, hi};
			}
		}
	return two_scope_merge_day_spans(out, n);
}

static bool
is_nn_elem_node(const Node *q, int ecol)
{
	const NullTest *nt;
	const Node *arg;
	const Var  *v;

	while (q != NULL && IsA(q, RelabelType))
		q = (const Node *) ((const RelabelType *) q)->arg;
	if (q == NULL || !IsA(q, NullTest))
		return false;
	nt = (const NullTest *) q;
	if (nt->argisrow || nt->nulltesttype != IS_NOT_NULL)
		return false;
	arg = (const Node *) nt->arg;
	while (arg != NULL && IsA(arg, RelabelType))
		arg = (const Node *) ((const RelabelType *) arg)->arg;
	if (arg == NULL || !IsA(arg, Var))
		return false;
	v = (const Var *) arg;
	return v->varno == INDEX_VAR && v->varattno == SIFT_AGG_ELEM_VATT + ecol;
}

static bool
list_compile_bin_mask(const SiftScopeListMeasure *lm, const SiftTwoBinPred *bp, uint8 *mask_out)
{
	uint8		acc = bp->is_or ? 0 : 63;

	if (!lm->has_bins)
		return false;
	for (int k = 0; k < bp->nclauses; k++)
	{
		uint8		m = 0;

		if (bp->op[k] == STWO_BOP_IS_NULL)
			m = 32;
		else if (bp->op[k] == STWO_BOP_NOT_NULL)
			m = 31;
		else
		{
			const int	ci = bp->val[k] == lm->bin_cut[0] ? 0 : bp->val[k] == lm->bin_cut[1] ? 1 : -1;

			if (ci < 0)
				return false;
			switch (bp->op[k])
			{
				case STWO_BOP_LT:	m = ci == 0 ? 0x01 : 0x07; break;
				case STWO_BOP_LE:	m = ci == 0 ? 0x03 : 0x0F; break;
				case STWO_BOP_EQ:	m = ci == 0 ? 0x02 : 0x08; break;
				case STWO_BOP_GE:	m = ci == 0 ? 0x1E : 0x18; break;
				case STWO_BOP_GT:	m = ci == 0 ? 0x1C : 0x10; break;
				case STWO_BOP_NE:	m = ci == 0 ? 0x1D : 0x17; break;
				default:			return false;
			}
		}
		acc = bp->is_or ? (acc | m) : (acc & m);
	}
	*mask_out = (uint8) (acc & 31);
	return true;
}

static int
find_scope_dim_for_leaf(const SiftF2ScopeCfg *cfg, int leaf)
{
	for (uint16 d = 0; d < cfg->shape.ndims; d++)
		if (cfg->dim_leaf[d] == leaf &&
			(cfg->dim_desc[d].kind == SIFT_SDIM_INT || cfg->dim_desc[d].kind == SIFT_SDIM_DICT))
			return (int) d;
	return -1;
}

static bool
bind_dim_key(const TwoScopePlan *tp, const SiftAggCol *ik, Oid out_typid, KeySlotBind *kb)
{
	int			leaf;
	int			d;
	SiftScopeDimKind dk;

	if (ik->src != SAGG_SRC_ATTR || ik->derive != 0 || ik->scale != 0 ||
		ik->jtype || ik->jsonb_cast || ik->jmember || ik->jint ||
		(ik->jleaf > 0 && sift_agg_class(ik->typid) != SAGG_C_TEXT))
		return false;
	if (ik->jleaf > 0)
		leaf = ik->jleaf - 1;
	else if (ik->attno >= 1 && ik->attno <= tp->store->natts)
		leaf = tp->store->att_first[ik->attno];
	else
		return false;
	if (leaf < 0 || (d = find_scope_dim_for_leaf(&tp->cfg, leaf)) < 0)
		return false;
	dk = (SiftScopeDimKind) tp->cfg.dim_desc[d].kind;
	if (dk == SIFT_SDIM_DICT)
	{
		if (sift_agg_class(ik->typid) != SAGG_C_TEXT || sift_agg_class(out_typid) != SAGG_C_TEXT)
			return false;
		kb->is_str = true;
	}
	else if (dk == SIFT_SDIM_INT)
	{
		const SiftAggClass cls = sift_agg_class(ik->typid);

		if (cls != SAGG_C_I32 && cls != SAGG_C_I64 && cls != SAGG_C_BOOL)
			return false;
		kb->is_str = false;
	}
	else
		return false;
	kb->dim = d;
	return true;
}

static bool
check_key_plan(TwoScopePlan *tp, const SiftTwoKeyPlan *kp, Oid typid, KeySlotBind *kb, bool allow_spine)
{
	*kb = (KeySlotBind) {.dim = -1};
	switch (kp->kind)
	{
		case STWO_KEY_SPINE:
			return allow_spine;
		case STWO_KEY_CONST:
			return true;
		case STWO_KEY_RDIM_PAY:
			return tp->rdim != NULL && sift_agg_preagg_star_vec_type(tp->rdim, kp->idx) != SVEC_DATUM;
		case STWO_KEY_MONTH:
			if (tp->ext->month_shifted || tp->ext->month_unit != SIFT_MUNIT_MONTH ||
				tp->cfg.time_leaf < 0 ||
				tp->store->schema->cols[tp->cfg.time_leaf].type != SIFT_COLT_DATE ||
				tp->ext->month_date_col.src != SAGG_SRC_ATTR || tp->ext->month_date_col.jleaf != 0 ||
				tp->ext->month_date_col.attno < 1 || tp->ext->month_date_col.attno > tp->store->natts ||
				tp->store->att_first[tp->ext->month_date_col.attno] != tp->cfg.time_leaf ||
				!zone_is_utc(session_timezone))
				return false;
			tp->has_month_key = true;
			return true;
		case STWO_KEY_ATTR:
			if (!bind_dim_key(tp, &tp->inner_spec->key[kp->idx], typid, kb))
				return false;
			tp->dim_mask |= UINT32_C(1) << kb->dim;
			return true;
		default:
			return false;
	}
}

static bool
find_list_measure(TwoScopePlan *tp)
{
	const SiftScopeListMeasures *lists = tp->cfg.list_meas;
	const SiftAggXElem *x = &tp->inner_spec->ext->elem;
	int			val_ecol = -1;
	int			val_leaf = -1;

	if (lists == NULL || lists->n == 0)
		return false;
	if (tp->ext->elem_where_cols != 0 || pg_popcount64(tp->ext->elem_notnull_cols) != 1 ||
		list_length(tp->inner_spec->ext->elem_where) != 1)
		return false;
	val_ecol = pg_rightmost_one_pos64(tp->ext->elem_notnull_cols);
	if (!is_nn_elem_node((const Node *) linitial(tp->inner_spec->ext->elem_where), val_ecol))
		return false;
	if (val_ecol >= x->ncols || x->col_leaf[val_ecol] < 0)
		return false;
	val_leaf = x->col_leaf[val_ecol];
	for (int i = 0; i < lists->n; i++)
		if ((int) lists->entry[i].val_leaf == val_leaf)
		{
			tp->lm = &lists->entry[i];
			tp->val_ecol = val_ecol;
			return true;
		}
	return false;
}

static int
find_list_enum(const SiftScopeListMeasure *lm, int leaf, const char *s, uint32 len)
{
	for (int e = 0; e < lm->nenums; e++)
		if ((int) lm->enums[e].leaf == leaf &&
			strlen(lm->enums[e].val) == len &&
			(len == 0 || memcmp(lm->enums[e].val, s, len) == 0))
			return e;
	return -1;
}

static bool
bind_aggs_plan(TwoScopePlan *tp)
{
	const SiftAggSpec *outer = tp->outer_spec;
	const SiftAggXElem *el = &tp->inner_spec->ext->elem;
	const SiftScopeListMeasure *lm = tp->lm;

	tp->measures |= UINT32_C(1) << lm->avg_slot;
	tp->list_need_mask |= UINT32_C(1) << lm->avg_slot;
	for (int j = 0; j < outer->naggs; j++)
	{
		const SiftTwoAggMap *am = &tp->ext->base.agg[j];
		const SiftAggCall *oa = &outer->agg[j];
		AggSlotPlan *ap = &tp->aplan[j];

		*ap = (AggSlotPlan) {.enum_idx = -1};
		switch (am->src)
		{
			case STWO_AGG_GROUPING:
			case STWO_AGG_FACT_COUNT:
				break;
			case STWO_AGG_FACT_NONNULL:
			case STWO_AGG_FACT_AVG:
				if (am->ecol != tp->val_ecol || el->col_leaf[am->ecol] != (int) lm->val_leaf)
					return false;
				if (oa->kind == SAGG_MIN || oa->kind == SAGG_MAX)
					tp->need_minmax = true;
				break;
			case STWO_AGG_ELEM_CNT_STAR:
				if (tp->ext->agg_fclause[j] > 0)
				{
					SiftClause	cl;
					int			eleaf;
					int			eidx;

					if (tp->ext->filter_ecol < 0 || tp->ext->filter_ecol >= el->ncols ||
						(eleaf = el->col_leaf[tp->ext->filter_ecol]) < 0 ||
						!sift_agg_clause_bind(CurrentMemoryContext,
											  list_nth(tp->inner_spec->filter, tp->ext->agg_fclause[j] - 1),
											  tp->inner_spec, &cl) ||
						cl.npred != 1 || cl.pred[0].op != SPO_EQ || cl.pred[0].kind != SPK_STR)
						return false;
					eidx = find_list_enum(lm, eleaf, (const char *) cl.pred[0].s.bytes, cl.pred[0].s.len);
					if (eidx < 0)
						return false;
					ap->enum_idx = (int8) eidx;
					tp->used_enum_mask |= UINT32_C(1) << eidx;
					tp->measures |= UINT32_C(1) << lm->enums[eidx].slot;
					tp->list_need_mask |= UINT32_C(1) << lm->enums[eidx].slot;
				}
				else
				{
					tp->measures |= UINT32_C(1) << lm->cnt_slot;
					tp->list_need_mask |= UINT32_C(1) << lm->cnt_slot;
				}
				break;
			case STWO_AGG_BIN_COUNT:
				if ((oa->kind != SAGG_SUM && oa->kind != SAGG_COUNT && oa->kind != SAGG_COUNT_STAR) ||
					am->map_only_bin || am->bin.ecol != tp->val_ecol ||
					!list_compile_bin_mask(lm, &am->bin, &ap->bin_mask))
					return false;
				ap->need_bins = true;
				tp->need_bins = true;
				break;
			case STWO_AGG_DIST_ATTR:
				{
					const SiftAggCol *ik;
					const SiftAggClass cls = sift_agg_class(oa->arg.typid);
					int			leaf;

					if (am->has_bin || am->inner_key < 0 || am->inner_key >= tp->inner_spec->nkeys)
						return false;
					ik = &tp->inner_spec->key[am->inner_key];
					if (ik->src != SAGG_SRC_ATTR || ik->derive != 0 || ik->jleaf > 0 || ik->jtype ||
						ik->jsonb_cast || ik->jmember || ik->jint ||
						(cls != SAGG_C_I32 && cls != SAGG_C_I64))
						return false;
					leaf = ik->attno >= 1 && ik->attno <= tp->store->natts ? tp->store->att_first[ik->attno] : -1;
					if (leaf < 0 || leaf != tp->cfg.member_leaf)
						return false;
					ap->is_dist_ent = true;
					tp->need_dist_ent = true;
				}
				break;
			default:
				return false;
		}
	}
	return true;
}

static bool
parse_time_pred(const SiftColPred *pr, DaySpan spans[SIFT_PREAGG_VQUAL_MAX_SPANS], int *nspans)
{
	int			n = 0;

	if (pr->nvals <= 0)
		return false;
	if (pr->op == SIFT_COLOP_IN)
	{
		if (pr->nvals > SIFT_PREAGG_VQUAL_MAX_SPANS)
			return false;
		for (int i = 0; i < pr->nvals; i++)
		{
			const int64 d = pr->vals[i].v.i;

			if (d == DATEVAL_NOBEGIN || d == DATEVAL_NOEND)
				return false;
			spans[n++] = (DaySpan) {d, d};
		}
	}
	else if (pr->nvals == 1)
	{
		const int64 d = pr->vals[0].v.i;

		if (d == DATEVAL_NOBEGIN || d == DATEVAL_NOEND)
			return false;
		switch (pr->op)
		{
			case SIFT_COLOP_EQ:	spans[n++] = (DaySpan) {d, d}; break;
			case SIFT_COLOP_GE:	spans[n++] = (DaySpan) {d, PG_INT64_MAX}; break;
			case SIFT_COLOP_GT:	spans[n++] = (DaySpan) {d + 1, PG_INT64_MAX}; break;
			case SIFT_COLOP_LE:	spans[n++] = (DaySpan) {PG_INT64_MIN, d}; break;
			case SIFT_COLOP_LT:	spans[n++] = (DaySpan) {PG_INT64_MIN, d - 1}; break;
			default:			return false;
		}
	}
	else
		return false;
	*nspans = two_scope_merge_day_spans(spans, n);
	return true;
}

static List *
list_fact_quals(const TwoScopePlan *tp, Relation heap)
{
	List	   *where = tp->inner_spec->ext->where;
	AttrMap    *map;
	List	   *pred;
	List	   *rest = NIL;
	bool		whole_row;

	if (tp->cfg.predicate == NIL)
		return where;
	map = make_attrmap(RelationGetDescr(heap)->natts);
	for (int i = 0; i < tp->index->rd_index->indnatts; i++)
	{
		const AttrNumber att = tp->index->rd_index->indkey.values[i];

		if (att > 0 && map->attnums[att - 1] == 0)
			map->attnums[att - 1] = i + 1;
	}
	pred = (List *) map_variable_attnos((Node *) tp->cfg.predicate, 1, 0, map, InvalidOid, &whole_row);
	ChangeVarNodes((Node *) pred, 1, INDEX_VAR, 0);
	free_attrmap(map);
	foreach_ptr(Node, qual, where)
		if (!predicate_implied_by(list_make1(qual), pred, false))
			rest = lappend(rest, qual);
	return rest;
}

static bool
bind_quals_and_dims(TwoScopePlan *tp, Relation heap, ScanKey keys, int nkeys)
{
	const UnLeaves r = {.schema = tp->store->schema,.first = tp->store->att_first,.key_leaf = sift_f2_path_key_leaves(tp->store)};

	tp->base_spans[0] = (DaySpan) {PG_INT64_MIN, PG_INT64_MAX};
	tp->n_base_spans = 1;
	if (!sift_f2_unnest_parse_quals(tp->index, &r, list_fact_quals(tp, heap), keys, nkeys, &tp->preds, &tp->npred))
		return false;
	for (int i = 0; i < tp->npred; i++)
	{
		const SiftColPred *pr = &tp->preds[i];

		if (pr->op == SIFT_COLOP_ISNULL && pr->col >= 0 && pr->col < tp->store->ncols &&
			tp->store->schema->cols[pr->col].parent < 0 && tp->excl_col == 0 && tp->cfg.owner == NULL &&
			sift_f2_scope_excl_ok(tp->index, tp->ord, tp->store->schema->cols[pr->col].attno))
		{
			tp->excl_col = tp->store->schema->cols[pr->col].attno;
			continue;
		}
		if (tp->cfg.time_leaf >= 0 && pr->col == tp->cfg.time_leaf &&
			tp->store->schema->cols[tp->cfg.time_leaf].type == SIFT_COLT_DATE)
		{
			DaySpan		ps[SIFT_PREAGG_VQUAL_MAX_SPANS],
						isect[SIFT_PREAGG_VQUAL_MAX_SPANS];
			int			nps = 0,
						ni;

			if (!parse_time_pred(pr, ps, &nps) ||
				(ni = two_scope_intersect_day_spans(tp->base_spans, tp->n_base_spans, ps, nps, isect)) < 0)
				return false;
			memcpy(tp->base_spans, isect, ni * sizeof(DaySpan));
			tp->n_base_spans = ni;
			continue;
		}
		{
			const int	d = find_scope_dim_for_leaf(&tp->cfg, pr->col);

			if (d < 0 || tp->ndflt >= TWO_SCOPE_MAX_DIM_FILTERS)
				return false;
			if (tp->cfg.dim_desc[d].kind == SIFT_SDIM_DICT)
			{
				if (pr->op != SIFT_COLOP_EQ && pr->op != SIFT_COLOP_IN &&
					pr->op != SIFT_COLOP_ISNULL && pr->op != SIFT_COLOP_NOTNULL)
					return false;
				if ((pr->op == SIFT_COLOP_EQ || pr->op == SIFT_COLOP_IN) && !sift_text_bytes_equal(pr->collid))
					return false;
			}
			else if (pr->op != SIFT_COLOP_EQ && pr->op != SIFT_COLOP_IN &&
					 pr->op != SIFT_COLOP_ISNULL && pr->op != SIFT_COLOP_NOTNULL &&
					 pr->op != SIFT_COLOP_LT && pr->op != SIFT_COLOP_LE &&
					 pr->op != SIFT_COLOP_GT && pr->op != SIFT_COLOP_GE)
				return false;
			tp->dflt[tp->ndflt++] = (DimFilter) {
				.dim = d,.pred_idx = i,.is_str = tp->cfg.dim_desc[d].kind == SIFT_SDIM_DICT
			};
			tp->dim_mask |= UINT32_C(1) << d;
		}
	}
	if (tp->inner_spec->vqual != NIL)
	{
		SiftF2GranOffer fake = {.rel = tp->index,.schema = tp->store->schema};
		SiftPreaggVqual *vq = sift_agg_preagg_vqual_compile(tp->inner_spec, &fake);
		DaySpan		vs[SIFT_PREAGG_VQUAL_MAX_SPANS],
					isect[SIFT_PREAGG_VQUAL_MAX_SPANS];
		int			ni;

		if (vq == NULL)
			return false;
		if (!vq->always_true)
		{
			if (tp->cfg.time_leaf < 0 || vq->leaf != tp->cfg.time_leaf ||
				vq->vartype != DATEOID || tp->store->schema->cols[tp->cfg.time_leaf].type != SIFT_COLT_DATE)
				return false;
			for (int i = 0; i < vq->nspans; i++)
				vs[i] = (DaySpan) {vq->lo[i], vq->hi[i]};
			if ((ni = two_scope_intersect_day_spans(tp->base_spans, tp->n_base_spans, vs, vq->nspans, isect)) < 0)
				return false;
			memcpy(tp->base_spans, isect, ni * sizeof(DaySpan));
			tp->n_base_spans = ni;
		}
	}
	return true;
}

static bool
rdim_rows_distinct_ok(const TwoScopePlan *tp)
{
	const SiftStarDim *dim = tp->rdim;
	int			rpay[SIFT_AGG_MAX_KEYS];
	int			nrpay = 0;

	if (dim == NULL || dim->nrng <= 1)
		return true;
	for (int i = 0; i < tp->outer_spec->nkeys; i++)
		if (tp->ext->keys[i].kind == STWO_KEY_RDIM_PAY)
		{
			if (nrpay >= lengthof(rpay))
				return false;
			rpay[nrpay++] = tp->ext->keys[i].idx;
		}
	for (int s = 0; s < tp->ext->n_spine_keys; s++)
		if (tp->ext->spine_keys[s].kind == STWO_KEY_RDIM_PAY)
		{
			if (nrpay >= lengthof(rpay))
				return false;
			rpay[nrpay++] = tp->ext->spine_keys[s].idx;
		}
	if (nrpay == 0)
		return false;
	for (uint32 a = 0; a < dim->nrng; a++)
	{
		int64		la,
					ha;

		if (!two_scope_rdim_bounds_of(dim, a, &la, &ha))
			continue;
		for (uint32 b = a + 1; b < dim->nrng; b++)
		{
			int64		lb,
						hb;
			const uint32 ra = dim->rng_ord[a] + 1,
						rb = dim->rng_ord[b] + 1;
			bool		same = true;

			if (!two_scope_rdim_bounds_of(dim, b, &lb, &hb) || Max(la, lb) > Min(ha, hb))
				continue;
			for (int k = 0; k < nrpay && same; k++)
			{
				const int	pay = rpay[k];
				uint64		va = 0,
							vb = 0,
							nna[SIFT_VEC_WORDS],
							nnb[SIFT_VEC_WORDS];

				if (dim->shape.pcls[pay] == SSC_STR)
				{
					SiftStrView sa = {0},
								sb = {0};

					sift_star_gather_str(dim, pay, &ra, 1, &sa, nna);
					sift_star_gather_str(dim, pay, &rb, 1, &sb, nnb);
					same = (nna[0] & 1) == (nnb[0] & 1) && (!(nna[0] & 1) ||
						   (sa.len == sb.len && memcmp(sift_vstr_bytes(&sa), sift_vstr_bytes(&sb), sa.len) == 0));
				}
				else
				{
					sift_star_gather_bits(dim, pay, &ra, 1, &va, nna);
					sift_star_gather_bits(dim, pay, &rb, 1, &vb, nnb);
					same = (nna[0] & 1) == (nnb[0] & 1) && (!(nna[0] & 1) || va == vb);
				}
			}
			if (same)
				return false;
		}
	}
	return true;
}

static bool
check_inner_joins(TwoScopePlan *tp, SiftAggStarRun *star)
{
	const SiftAggExt *x = tp->inner_spec->ext;
	const SiftAggScopeRoute *route = tp->inner_spec->route;
	bool		saw_route = false;

	tp->rdim_idx = -1;
	for (int d = 0; d < x->ndims; d++)
	{
		const SiftAggXDim *xd = &x->dim[d];
		const bool routed = d == route->dim;
		const int	leaf = xd->fatt[0] >= 1 && xd->fatt[0] <= tp->store->natts ? tp->store->att_first[xd->fatt[0]] : -1;

		if (xd->first_row || xd->probed || !sift_agg_two_fact_probe(xd, routed && route->joined) || leaf < 0)
			return false;
		if (routed && (xd->mode == SAGG_J_INNER_EQUI || (xd->mode == SAGG_J_SEMI_EQUI && route->once)) &&
			xd->kres[0] == 0 && leaf == tp->cfg.member_leaf)
		{
			const SiftStarDim *dim = sift_agg_star_dim_try(star, d);
			const bool verify = route->joined || (route->once && xd->mode == SAGG_J_INNER_EQUI);

			if ((xd->mode == SAGG_J_INNER_EQUI && (dim == NULL || !dim->unique_keys)) ||
				(verify && (dim == NULL || dim->nexact != dim->ndistinct)))
				return false;
			tp->scope_dim = verify ? dim : NULL;
			saw_route = true;
		}
		else if (xd->mode == SAGG_J_RANGE_SMALL && tp->rdim_idx < 0 && star != NULL &&
				 tp->cfg.time_leaf >= 0 &&
				 tp->store->schema->cols[tp->cfg.time_leaf].type == SIFT_COLT_DATE &&
				 leaf == tp->cfg.time_leaf)
		{
			tp->rdim_idx = d;
			tp->rdim = sift_agg_star_dim_try(star, d);
			if (tp->rdim == NULL)
				return false;
		}
		else
			return false;
	}
	return saw_route && rdim_rows_distinct_ok(tp);
}

static bool
scope_members_match(const SiftStarDim *dim, const SiftF2Scope *sc, int64 key)
{
	SiftScopeMembers members;

	if (dim->shape.null_safe || dim->shape.date_to_ts_mask || dim->shape.dim_date_to_ts_mask)
		return false;
	for (int k = 0; k < dim->shape.nkeys; k++)
		if (dim->shape.kcls[k] != SSC_INT)
			return false;
	for (int k = 1; k < dim->shape.nkeys; k++)
		for (uint32 i = 0; i < dim->nrows; i++)
			if (!sift_star_row_null_key(dim, i) && dim->col[k][i] != dim->col[0][i])
				return false;
	sift_f2s_key_members(sc->heap, sc->rel, sc->ord, sc->snap, NULL, &key, 1, INT8OID, &members);
	if (members.member == NULL || members.n != dim->nexact)
		return false;
	for (uint32 i = 0; i < members.n; i++)
		if (DatumGetInt64(members.member[i]) != dim->exact[i])
			return false;
	return true;
}

static int
eval_route_keys(const Expr *keys_expr, PlanState *ps, int64 *key_out)
{
	ExprState  *es = ExecInitExpr((Expr *) keys_expr, ps);
	ExprContext *ec = ps->ps_ExprContext;
	Oid			typid = exprType((const Node *) keys_expr);
	Oid			elem = get_element_type(typid);
	Oid			base = OidIsValid(elem) ? elem : typid;
	bool		isnull = false;
	Datum		d;
	int64		kbuf[8];
	int			n = 0;

	if (base != INT2OID && base != INT4OID && base != INT8OID)
		return -1;
	d = ExecEvalExprSwitchContext(es, ec, &isnull);
	if (isnull)
		return 0;
	if (!OidIsValid(elem))
	{
		*key_out = typid == INT2OID ? (int64) DatumGetInt16(d) :
			typid == INT4OID ? (int64) DatumGetInt32(d) : DatumGetInt64(d);
		return 1;
	}
	{
		Datum	   *vals;
		bool	   *nulls;
		int			nvals;
		int16		len;
		bool		byval;
		char		align;

		get_typlenbyvalalign(elem, &len, &byval, &align);
		deconstruct_array(DatumGetArrayTypeP(d), elem, len, byval, align, &vals, &nulls, &nvals);
		for (int i = 0; i < nvals; i++)
		{
			const int64 v = nulls[i] ? 0 :
				(elem == INT2OID ? (int64) DatumGetInt16(vals[i]) :
				 elem == INT4OID ? (int64) DatumGetInt32(vals[i]) : DatumGetInt64(vals[i]));

			if (!nulls[i])
			{
				bool		dup = false;

				for (int k = 0; k < n; k++)
					dup |= kbuf[k] == v;
				if (!dup)
				{
					if (n >= lengthof(kbuf))
						return -1;
					kbuf[n++] = v;
				}
			}
		}
	}
	if (n == 1)
		*key_out = kbuf[0];
	return n;
}

static bool
load_scope_plan(TwoScopePlan *tp, SiftScopeStorage *storage)
{
	SiftScopeMeta meta;
	bool		ok = false;

	if (!sift_scope_storage_open(storage, tp->ord, &meta, 0))
		return false;
	sift_f2s_storage_cfg(storage, tp->store, tp->ord, &tp->cfg);
	if (sift_f2s_maps_of(&tp->cfg, tp->store, &meta) && sift_f2s_lists_of(&tp->cfg, tp->store, &meta))
	{
		tp->list_copy = meta.list_meas;
		tp->cfg.list_meas = &tp->list_copy;
		sift_f2s_dims_of(&tp->cfg, tp->store, &meta);
		storage->summary_gen = meta.hdr.meta_epoch;
		ok = true;
	}
	sift_scope_meta_close(&meta);
	return ok;
}

bool
sift_agg_two_scope_level(const SiftAggSpec *outer_spec, SiftAggGroup *outer_group,
						 const SiftTwoExtPlan *ext, const SiftAggSpec *inner_spec,
						 PlanState *inner_ps, Relation heap, Relation index, ScanKey keys, int nkeys,
						 Snapshot snap, SiftAggStarRun *star, struct TwoHash *spine_hash,
						 TupleDesc arm_desc, bool *delta_mode_out)
{
	MemoryContext tcx;
	MemoryContext old_cx;
	TwoScopePlan tp = {0};
	Relation	summary;
	SiftScopeStorage storage;
	int64		scope_key = 0;
	int			n_scope_keys;
	SiftF2Scope *sc = NULL;
	SiftScopeQueryNeeds q = {0};
	TwoEmitGroup *emit_buf = NULL;
	uint32		n_emit = 0,
				cap_emit = 0;
	bool		ok = true;

	*delta_mode_out = false;
	if (index == NULL || ext == NULL || ext->magic != SIFT_TWO_EXT_MAGIC || ext->base.inner_elem_dims != 0 ||
		inner_spec == NULL || inner_spec->route == NULL || inner_spec->ext == NULL || !inner_spec->ext->unnest ||
		!sift_agg_group_takes_cells(outer_group) ||
		inner_spec->par_strategy != 0 || inner_spec->rows || inner_spec->topk != 0 || inner_spec->tid_range ||
		inner_spec->affine || inner_spec->constant_groups || inner_spec->lock_k != 0 || inner_spec->nsets != 0 ||
		inner_spec->nfuncs != 0 || inner_spec->nbins > 1 || inner_spec->nderive != 0 || inner_spec->genref != NIL ||
		inner_spec->text_queries != NIL || inner_spec->jsonqual != NIL || inner_spec->indexqual != NIL ||
		inner_spec->marker != NULL || inner_spec->ext->nstreams != 0 || inner_spec->ext->quals_first ||
		inner_spec->ext->ntests != 0 || inner_spec->ext->nrcol != 0 || inner_spec->ext->jexpr != NIL ||
		inner_spec->ext->kexpr != NIL || inner_spec->ext->resid != NIL || inner_spec->ext->late_probe != NIL ||
		inner_spec->ext->elem.group_leaf < 0 || inner_spec->ext->late_where != NIL || inner_spec->ext->test_quals != NIL ||
		inner_spec->ext->first_quals != NIL ||
		inner_spec->ext->series.lo != 0 || inner_spec->ext->late_joined ||
		inner_spec->ext->elem.left || inner_spec->ext->elem.semi ||
		!sift_agg_preagg_fn_ok(inner_spec->ext->elem.fn) || sift_agg_preagg_fn_map(inner_spec->ext->elem.fn))
		return false;

	tp.store = sift_f2_store_open(index);
	tp.ord = inner_spec->route->ord;
	if (tp.store == NULL || sift_f2s_readiness(index, snap) != SIFT_SCOPE_READY)
		return false;

	summary = OidIsValid(inner_spec->route->summary_oid) ?
		try_index_open(inner_spec->route->summary_oid, AccessShareLock) : index;
	if (summary == NULL || (summary == index && !sift_f2s_supported(index, tp.store, tp.ord)))
		return false;
	storage = (SiftScopeStorage) {index, summary};
	tcx = sift_mem_allocset_create(CurrentMemoryContext, "sift two scope");
	old_cx = MemoryContextSwitchTo(tcx);
	tp.outer_spec = outer_spec;
	tp.ext = ext;
	tp.inner_spec = inner_spec;
	tp.index = index;

	sift_horizon_vacuum_read_begin(summary);
	PG_TRY();
	{
		ok = load_scope_plan(&tp, &storage);
	}
	PG_FINALLY();
	{
		sift_horizon_vacuum_read_end(summary);
	}
	PG_END_TRY();
	if (!ok)
		goto done;

	if (!check_inner_joins(&tp, star) || !find_list_measure(&tp) || !bind_aggs_plan(&tp) ||
		!bind_quals_and_dims(&tp, heap, keys, nkeys))
		goto refused;
	for (int i = 0; i < outer_spec->nkeys; i++)
		if (!check_key_plan(&tp, &ext->keys[i], outer_spec->key[i].typid, &tp.kbind[i], spine_hash != NULL))
			goto refused;
	for (int s = 0; s < ext->n_spine_keys; s++)
	{
		const AttrNumber att = ext->spine_keys[s].attno;
		const Oid	typid = att >= 1 && arm_desc != NULL ? TupleDescAttr(arm_desc, att - 1)->atttypid : InvalidOid;

		if (!check_key_plan(&tp, &ext->spine_keys[s], typid, &tp.skbind[s], false))
			goto refused;
	}

	n_scope_keys = eval_route_keys(inner_spec->route->keys, inner_ps, &scope_key);
	if (n_scope_keys < 0 || n_scope_keys > 1)
		goto refused;
	if (n_scope_keys == 0)
		goto done;

	sc = sift_f2_scope_open_storage(&storage, tp.ord, snap, tp.excl_col, &scope_key, 1, NULL,
									tp.measures, tp.dim_mask, NIL, SIFT_SPAN_ALL,
									tp.need_dist_ent, false, tp.need_bins);
	if (sc == NULL)
		goto refused;
	if ((tp.scope_dim != NULL && !scope_members_match(tp.scope_dim, sc, scope_key)) ||
		!sift_f2_scope_prepare_exclusions(sc, SIFT_SPAN_ALL))
		goto refused;
	two_scope_prepare_dim_filters(&tp, sc);

	q = (SiftScopeQueryNeeds) {
		.minmax = tp.need_minmax,
		.distinct = tp.need_dist_ent,
		.dim_bins = tp.dim_mask != 0 && tp.need_bins,
		.month = SIFT_SCOPE_NO_MONTH,
		.has_need = true,
		.need = sift_f2_scope_need(sc),
		.unfiltered_excl = tp.excl_col == 0 && (sc->meta.hdr.flags & SIFT_SMETA_DUAL_EXCL) != 0
	};
	*delta_mode_out = (sift_f2_scope_mode(sc) == SIFT_SERVE_DELTA_CUBE);

	{
		const SiftScopeL2Root *root = sift_scope_l2_find(&sc->meta, scope_key, &(SiftScopeL2Root) {0});

		if (tp.rdim != NULL)
		{
			for (uint32 r = 0; r < tp.rdim->nrng && ok; r++)
			{
				int64		rlo = 0,
							rhi = 0;
				DaySpan		rspan,
							isect[SIFT_PREAGG_VQUAL_MAX_SPANS];
				int			ni;

				if (!two_scope_rdim_bounds_of(tp.rdim, r, &rlo, &rhi))
					continue;
				rspan = (DaySpan) {rlo, rhi};
				ni = two_scope_intersect_day_spans(tp.base_spans, tp.n_base_spans, &rspan, 1, isect);
				if (ni < 0)
					ok = false;
				else if (ni > 0)
				{
					const uint32 row_ord = tp.rdim->rng_ord[r];

					ok = tp.has_month_key
						? two_scope_collect_months_for_spans(&tp, sc, root, scope_key, &q, isect, ni, true, row_ord, &emit_buf, &n_emit, &cap_emit)
						: two_scope_collect_span_cube(&tp, sc, root, scope_key, &q, isect, ni, true, row_ord, false, 0, &emit_buf, &n_emit, &cap_emit);
				}
			}
		}
		else if (tp.n_base_spans > 0)
		{
			ok = tp.has_month_key
				? two_scope_collect_months_for_spans(&tp, sc, root, scope_key, &q, tp.base_spans, tp.n_base_spans, false, 0, &emit_buf, &n_emit, &cap_emit)
				: two_scope_collect_span_cube(&tp, sc, root, scope_key, &q, tp.base_spans, tp.n_base_spans, false, 0, false, 0, &emit_buf, &n_emit, &cap_emit);
		}
	}

	if (ok && n_emit > 0)
		two_scope_emit_groups(&tp, sc, outer_group, spine_hash, arm_desc, emit_buf, n_emit);
	goto done;

refused:
	ok = false;
done:
	if (sc != NULL)
		sift_f2_scope_close(sc);
	else if (summary != index)
		index_close(summary, NoLock);
	MemoryContextSwitchTo(old_cx);
	MemoryContextDelete(tcx);
	return ok;
}
