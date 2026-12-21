/*
 * col/f2/agg/map_preagg_dim.c - shifted-month, row-attribute keys, entity-keyed lookup dims, and joined expressions for map_preagg (col/f2/agg/map_preagg_int.h).
 */
/* check-memory: allow-allocs every array here follows the keys of one statement, one granule, or one small lookup dimension */
#include "postgres.h"

#include "catalog/pg_type_d.h"
#include "datatype/timestamp.h"
#include "nodes/nodeFuncs.h"
#include "port/pg_bitutils.h"
#include "utils/builtins.h"
#include "utils/date.h"
#include "utils/fmgroids.h"
#include "utils/fmgrprotos.h"
#include "utils/lsyscache.h"
#include "utils/memutils.h"

#include "agg/datum.h"
#include "agg/distinct/pg.h"
#include "agg/pg_exec.h"
#include "agg/star/int.h"
#include "agg/unnest/cells.h"
#include "agg/unnest/cells_int.h"
#include "agg/vexpr/str.h"
#include "col/f2/agg/map_preagg_int.h"
#include "col/f2/part/pin_scan.h"
#include "core/hash.h"

int
sift_agg_map_notnull_col(const SiftAggSpec *spec)
{
	const List *quals = spec->ext->elem_where;
	const Node *q = list_length(quals) == 1 ? linitial(quals) : NULL;
	const NullTest *test = (const NullTest *) q;
	const Var  *v;
	int			col;

	if (q == NULL || !IsA(q, NullTest) || test->argisrow || test->nulltesttype != IS_NOT_NULL || !IsA(test->arg, Var))
		return -1;
	v = (const Var *) test->arg;
	col = v->varattno - SIFT_AGG_ELEM_VATT;
	if (v->varno != INDEX_VAR || col < 0 || col >= spec->ext->elem.ncols || spec->ext->elem.col_leaf[col] < 0)
		return -1;
	for (int j = 0; j < spec->naggs; j++)
	{
		const SiftAggCall *a = &spec->agg[j];

		if (a->kind == SAGG_COUNT_STAR)
			continue;
		if (a->arg.src == SAGG_SRC_ELEM && a->arg.derive == 0 && a->arg.slot == col &&
			(a->kind == SAGG_COUNT || a->kind == SAGG_SUM || a->kind == SAGG_AVG ||
			 a->kind == SAGG_MIN || a->kind == SAGG_MAX))
			continue;
		return -1;
	}
	return col;
}

bool
sift_agg_map_bind_notnull(const SiftAggMapPreagg *m, const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd, MapBind *pb)
{
	pb->nn_dim = pb->nn_meas = -1;
	if (m->nn_col >= 0)
	{
		const int	leaf = sift_f2_offer_leaf(o, m->spec->ext->elem.col_leaf[m->nn_col]);

		pb->nn_dim = sift_agg_preagg_find_dim(cd, leaf);
		pb->nn_meas = sift_agg_preagg_find_meas(cd, leaf);
		return pb->nn_dim >= 0 || pb->nn_meas >= 0;
	}
	return true;
}

bool
sift_agg_map_cell_notnull(const MapBind *pb, const SiftPreaggCubeDesc *cd, const SiftPreaggGroupHdr *grp)
{
	if (pb->nn_dim >= 0)
		return !((grp->dim_null_mask >> pb->nn_dim) & 1);
	return pb->nn_meas < 0 || sift_pag_measure(cd, grp, pb->nn_meas)->count_nonnull != 0;
}

static bool
dim_ok(SiftAggMapPreagg *m, const UnRun *u, int d, int *ldim_out, int *kdim_out, int *mdim_out)
{
	const SiftAggPipe *p = u->pipe;
	const SiftStarDim *dim = p->dim[d];
	const SiftAggXDim *xd = &u->x->dim[d];
	const int	slot = p->fslot[d][0];

	if (dim == NULL || p->found[d] != NULL || p->nparts[d] > 1 ||
		!sift_agg_on_const_true(u->x->on[d]) || dim->shape.null_safe != 0 ||
		dim->shape.date_to_ts_mask != 0 || dim->shape.dim_date_to_ts_mask != 0)
		return false;
	if (m->list_ext != NULL && d == m->list_ext->mapping_entity_dim &&
		xd->mode == SAGG_J_INNER_EQUI && dim->shape.nkeys == 0 && dim->nrows == 1)
		return true;
	if (xd->mode == SAGG_J_LEFT_EQUI && xd->npay > 0 && !xd->first_row && !xd->probed)
		return sift_agg_map_dim_kdim_ok(u, d, kdim_out);
	if (!sift_agg_preagg_dim_keys_ok(dim, p->fslot[d], slot) ||
		slot < 0 || slot >= u->ncols || u->cols[slot].mask > 0 || u->cols[slot].member || u->cols[slot].json || u->cols[slot].month)
		return false;
	if (dim->shape.mode == SAGG_J_RANGE_SMALL)
		return true;
	if (xd->mode == SAGG_J_INNER_EQUI && (xd->npay > 0 || !dim->unique_keys))
	{
		if (*ldim_out >= 0)
			return false;
		*ldim_out = d;
		return true;
	}
	if (xd->npay != 0 || !(dim->unique_keys || dim->shape.mode == SAGG_J_SEMI_EQUI))
		return false;
	if (!sift_agg_preagg_dim_filter_ok(dim, p->fslot[d], slot, u->cols[slot].leaf,
									   u->ps.pred, u->ps.npred, false, m->fdims, &m->nfdims))
		return false;
	if (*mdim_out < 0)
		*mdim_out = d;
	return true;
}

static bool
rdim_intervals_finite(const SiftStarDim *dim, int iv_pay)
{
	for (uint32 r = 0; r < dim->nrows; r++)
	{
		Interval	iv;

		if (!sift_agg_rdim_shift_interval(dim, iv_pay, r, &iv))
			continue;
		if (!sift_agg_shift_interval_ok(&iv))
			return false;
	}
	return true;
}

static int
add_req_leaf_ex(MapDimCtx *dc, int raw_leaf, bool is_str, bool month_inv)
{
	for (int i = 0; i < dc->nreq; i++)
		if (dc->req[i].raw_leaf == raw_leaf && dc->req[i].is_str == is_str)
		{
			if (!month_inv)
				dc->req[i].month_inv = false;
			return i;
		}
	if (dc->nreq >= lengthof(dc->req))
		return -1;
	dc->req[dc->nreq] = (MapReqLeaf) {.raw_leaf = raw_leaf,.is_str = is_str,.month_inv = month_inv};
	return dc->nreq++;
}

static int
add_req_leaf(MapDimCtx *dc, int raw_leaf, bool is_str)
{
	return add_req_leaf_ex(dc, raw_leaf, is_str, false);
}

static bool
add_attr_slot_ex(SiftAggMapPreagg *m, int slot, Oid typid, bool month_inv)
{
	UnRun	   *u = m->u;
	MapDimCtx  *dc = &m->dim_ctx;
	const bool	is_str = sift_agg_class(typid) == SAGG_C_TEXT;
	int			req;

	if (slot < 0 || slot >= u->ncols ||
		(dc->month_shifted && !dc->month_in_jexpr && slot == dc->month_date_slot))
		return false;
	for (int i = 0; i < dc->nattr; i++)
		if (dc->attr[i].slot == slot)
		{
			if (!month_inv)
				dc->req[dc->attr[i].req_idx].month_inv = false;
			return true;
		}
	if (dc->nattr >= lengthof(dc->attr) || (req = add_req_leaf_ex(dc, u->cols[slot].leaf, is_str, month_inv)) < 0)
		return false;
	dc->attr[dc->nattr++] = (MapAttrKey) {.req_idx = req,.slot = slot};
	*u->em.out[slot] = (SiftVec) {.data = u->em.out_data[slot],.valid = u->em.out_valid[slot],
		.dense = true,.type = u->pipe->type[slot]};
	return true;
}

static bool
add_attr_slot(SiftAggMapPreagg *m, int slot, Oid typid)
{
	return add_attr_slot_ex(m, slot, typid, false);
}

static bool
bind_jexpr_in(SiftAggMapPreagg *m, MapJExpr *mj, int c, const SiftAggCol *rc, int attr_slot, SiftAggPgIn *pin)
{
	MapDimCtx  *dc = &m->dim_ctx;

	if (dc->ldim >= 0 && rc->derive == 0 && rc->src == SAGG_SRC_DIM && rc->dim == dc->ldim)
	{
		if (rc->slot < 0 || rc->slot >= SIFT_STAR_MAX_PAY || rc->slot >= m->u->x->dim[dc->ldim].npay)
			return false;
		mj->src_kind[c] = MJ_SRC_LDIM;
		mj->pay[c] = rc->slot;
		dc->ldim_pay_used |= UINT32_C(1) << rc->slot;
	}
	else if (dc->kdim >= 0 && rc->derive == 0 && rc->src == SAGG_SRC_DIM && rc->dim == dc->kdim)
	{
		if (rc->slot < 0 || rc->slot >= SIFT_STAR_MAX_PAY || rc->slot >= m->u->x->dim[dc->kdim].npay)
			return false;
		mj->src_kind[c] = MJ_SRC_KDIM;
		mj->pay[c] = rc->slot;
		dc->kdim_pay_used |= UINT32_C(1) << rc->slot;
	}
	else if (rc->derive == 0 && rc->src == SAGG_SRC_ELEM && rc->slot == 0 && getBaseType(rc->typid) == TEXTOID)
	{
		mj->src_kind[c] = MJ_SRC_ELEM0;
		mj->pay[c] = 0;
	}
	else if (sift_agg_cells_attr_input_ok(rc))
	{
		if (!add_attr_slot(m, attr_slot, rc->typid))
			return false;
		mj->src_kind[c] = MJ_SRC_ATTR;
		mj->pay[c] = attr_slot;
	}
	else
		return false;
	*pin = (SiftAggPgIn) {.typid = rc->typid,.scale = rc->scale};
	return true;
}

static bool
init_jexpr(SiftAggMapPreagg *m)
{
	UnRun	   *u = m->u;
	const SiftAggSpec *spec = m->spec;
	const SiftAggExt *x = u->x;
	MapDimCtx  *dc = &m->dim_ctx;
	PlanState  *ps = spec->exec != NULL ? spec->exec->ps : NULL;

	for (int i = 0; i < SIFT_AGG_MAX_KEYS; i++)
		dc->key_jexpr[i] = -1;
	for (int k = 0; k < spec->nderive; k++)
		dc->derive_on[k] = true;
	foreach_ptr(Expr, je, x->jexpr)
	{
		const int	ji = foreach_current_index(je);
		const bool	need_exec = sift_agg_pgexpr_exec((const Node *) je);
		MapJExpr   *mj;
		List	   *vars = NIL;
		SiftAggPgIn pin[SIFT_AGG_MAX_COLS];

		if (dc->month_shifted && dc->month_in_jexpr && ji == dc->month_jexpr_idx)
			continue;
		if (m->list_ext != NULL && ji < m->list_ext->njexpr && m->list_ext->jexpr_elem_slot[ji] >= 0)
			continue;
		if (dc->njexpr >= SIFT_AGG_MAX_KEYS || (need_exec && (ps == NULL || spec->exec == NULL)))
			return false;
		if (!sift_agg_pgexpr_vars(je, SIFT_AGG_PGX_RELID, 0, &vars) || vars == NIL)
			return false;
		mj = &dc->jexpr[dc->njexpr];
		mj->is_jexpr = true;
		mj->idx = ji;
		mj->nin = list_length(vars);
		for (int c = 0; c < mj->nin; c++)
		{
			const int	ridx = ((const Var *) list_nth(vars, c))->varattno - 1;

			if (!bind_jexpr_in(m, mj, c, &x->rcol[ridx], u->pipe->rslot[ridx], &pin[c]))
			{
				list_free(vars);
				return false;
			}
		}
		if (!need_exec)
		{
			mj->pg = sift_agg_pgexpr_open(CurrentMemoryContext, NULL,
										  sift_agg_pgexpr_renumber(je, SIFT_AGG_PGX_RELID, 0, vars),
										  mj->nin, pin);
			mj->pg->restype = getBaseType(exprType((const Node *) je));
			mj->owned = true;
		}
		else
		{
			if (spec->exec->map_joined != NULL && spec->exec->map_joined[ji] != NULL)
				mj->pg = spec->exec->map_joined[ji];
			else
			{
				SiftAggExec *ex = spec->exec;
				MemoryContext ex_cx = ps->state->es_query_cxt;
				MemoryContext old = MemoryContextSwitchTo(ex_cx);

				if (ex->map_joined == NULL)
					ex->map_joined = MemoryContextAllocZero(ex_cx, list_length(x->jexpr) * sizeof(SiftAggPgExpr *));
				mj->pg = sift_agg_pgexpr_open(ex_cx, ps,
											  sift_agg_pgexpr_renumber(je, SIFT_AGG_PGX_RELID, 0, vars),
											  mj->nin, pin);
				mj->pg->restype = getBaseType(exprType((const Node *) je));
				ex->map_joined[ji] = mj->pg;
				MemoryContextSwitchTo(old);
			}
			mj->owned = false;
		}
		sift_vx_out_init(&mj->out, CurrentMemoryContext);
		list_free(vars);
		dc->njexpr++;
	}
	for (int k = 0; k < spec->nderive; k++)
	{
		SiftAggPgItem it;
		bool		reads_ldim = false;
		MapJExpr   *mj;
		SiftAggPgIn pin[SIFT_AGG_MAX_COLS];

		if (spec->derive[k].kind != SVD_PG_EXPR ||
			(dc->month_shifted && !dc->month_in_jexpr && k == dc->month_derive_idx))
			continue;
		sift_agg_pgexpr_item(spec, &spec->derive[k], &it);
		if (sift_agg_pgexpr_exec((const Node *) it.expr) && (ps == NULL || spec->exec->item[spec->derive[k].aux] == NULL))
			return false;
		for (int c = 0; c < it.nin; c++)
			reads_ldim |= (dc->ldim >= 0 && it.col[c].src == SAGG_SRC_DIM && it.col[c].dim == dc->ldim) ||
				(dc->kdim >= 0 && it.col[c].src == SAGG_SRC_DIM && it.col[c].dim == dc->kdim);
		if (!reads_ldim)
		{
			const bool	minv = sift_agg_month_invariant_derive(spec, k);

			for (int c = 0; c < it.nin; c++)
				if (sift_agg_cells_attr_input_ok(&it.col[c]) &&
					!add_attr_slot_ex(m, u->em.pgslot[k][c], it.col[c].typid, minv && it.col[c].typid == DATEOID))
					return false;
			continue;
		}
		if (dc->njexpr >= SIFT_AGG_MAX_KEYS)
			return false;
		mj = &dc->jexpr[dc->njexpr];
		mj->is_jexpr = false;
		mj->idx = k;
		mj->nin = it.nin;
		for (int c = 0; c < it.nin; c++)
			if (!bind_jexpr_in(m, mj, c, &it.col[c], u->em.pgslot[k][c], &pin[c]))
				return false;
		mj->pg = sift_agg_pgexpr_of(CurrentMemoryContext, spec, &spec->derive[k], &it, pin);
		mj->owned = !(spec->exec != NULL && spec->exec->item[spec->derive[k].aux] != NULL);
		sift_vx_out_init(&mj->out, CurrentMemoryContext);
		dc->derive_on[k] = false;
		dc->has_ldim_derive = true;
		dc->njexpr++;
	}
	for (int i = 0; i < spec->nkeys; i++)
	{
		const SiftAggCol *k = &spec->key[i];

		if (k->derive > 0 && !dc->derive_on[k->derive - 1])
		{
			for (int j = 0; j < dc->njexpr; j++)
				if (!dc->jexpr[j].is_jexpr && dc->jexpr[j].idx == k->derive - 1)
					dc->key_jexpr[i] = j;
		}
		else if (k->derive == 0 && k->src == SAGG_SRC_DIM && k->dim == SIFT_AGG_JOINED_DIM &&
				 !(dc->month_shifted && dc->month_in_jexpr && i == m->month_key_idx))
		{
			for (int j = 0; j < dc->njexpr; j++)
				if (dc->jexpr[j].is_jexpr && dc->jexpr[j].idx == k->slot)
					dc->key_jexpr[i] = j;
		}
	}
	return true;
}

static void
init_dim_vecs(const UnRun *u, int dim_idx, uint32 pay_used, SiftVec *vecs, uint64 **valids)
{
	const SiftAggExt *x = u->x;

	for (int p = 0; p < x->dim[dim_idx].npay; p++)
		if ((pay_used >> p) & 1)
		{
			const int	ps = sift_agg_pipe_dim_slot(u->pipe, dim_idx, p);
			const SiftVecType vt = u->pipe->type[ps];

			valids[p] = palloc0(SIFT_VEC_WORDS * sizeof(uint64));
			vecs[p] = (SiftVec) {
				.data = MemoryContextAllocAligned(CurrentMemoryContext, SIFT_VEC_LEN * sift_gather_width(vt) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0),
				.valid = valids[p],.dense = true,.type = vt,
				.typid = vt == SVEC_DATUM ? x->dim[dim_idx].ptype[p] : InvalidOid,
				.typlen = vt == SVEC_DATUM ? u->pipe->typlen[ps] : 0,
				.typbyval = vt == SVEC_DATUM ? u->pipe->typbyval[ps] : false
			};
		}
}

static void
set_map_shifted_month(SiftAggMapPreagg *m, MapDimCtx *dc, int key_idx, int leaf, int iv_pay, const Interval *const_iv)
{
	m->month_key_idx = key_idx;
	m->month_leaf = leaf;
	m->cal_stride = sift_agg_month_unit_stride(dc->month_unit);
	m->cal_typid = DATEOID;
	m->cal_date_source = true;
	dc->month_shifted = true;
	dc->month_iv_pay = iv_pay;
	dc->month_const_iv = *const_iv;
}

void
sift_agg_map_budget_note_reject(MapStoredPartCache *ce, uint64 part_nbytes, uint64 wlen, double work,
								uint16 bound_mask, bool all_blocks, bool has_dist)
{
	if (ce == NULL || wlen == 0 || work <= 0.0)
		return;
	ce->has_budget_rej = true;
	ce->rej_part_nbytes = part_nbytes;
	ce->rej_wlen = wlen;
	ce->rej_work = work;
	ce->rej_bound_mask = bound_mask;
	ce->rej_all_blocks = all_blocks;
	ce->rej_has_dist = has_dist;
}

bool
sift_agg_map_in_zone_bounds(const SiftColPred *p, const SiftZone *z, int64 *lo_out, int64 *hi_out)
{
	int64		lo = PG_INT64_MAX,
				hi = PG_INT64_MIN;

	if (p == NULL || p->op != SIFT_COLOP_IN)
		return false;
	for (int i = 0; i < p->nvals; i++)
	{
		const int64 v = p->vals[i].v.i;

		if (v >= z->min && v <= z->max)
			lo = Min(lo, v), hi = Max(hi, v);
	}
	*lo_out = lo;
	*hi_out = hi;
	return true;
}

bool
sift_agg_map_dim_init(SiftAggMapPreagg *m)
{
	UnRun	   *u = m->u;
	const SiftAggSpec *spec = m->spec;
	MapDimCtx  *dc = &m->dim_ctx;
	int			mdim = -1;

	dc->ldim = -1;
	dc->ldim_req = -1;
	dc->mem_leaf = -1;
	dc->mem_in_pred = -1;
	dc->kdim = -1;
	dc->kdim_elem_key = -1;
	dc->kdim_attr_key = -1;
	dc->kdim_req = -1;
	dc->month_derive_idx = -1;
	dc->month_jexpr_idx = -1;
	dc->month_date_slot = -1;
	dc->month_iv_pay = -1;
	for (int d = 0; d < u->x->ndims; d++)
		if (m->list_ext != NULL && d == m->list_ext->dead_left_dim)
			continue;
		else if (!dim_ok(m, u, d, &dc->ldim, &dc->kdim, &mdim))
			return false;
	if (dc->kdim >= 0)
	{
		const SiftAggXDim *xd = &u->x->dim[dc->kdim];
		const SiftStarDim *dim = u->pipe->dim[dc->kdim];

		if (m->has_count_rows && !sift_agg_kmap_dim_keys_unique(dim))
			return false;
		for (int k = 0; k < xd->nkeys; k++)
			if (xd->fsrc[k] == SAGG_SRC_ELEM)
				dc->kdim_elem_key = k;
			else
				dc->kdim_attr_key = k;
		if (dc->kdim_attr_key >= 0)
		{
			const int	fslot = u->pipe->fslot[dc->kdim][dc->kdim_attr_key];
			const bool	is_str = sift_agg_class(xd->ftype[dc->kdim_attr_key]) == SAGG_C_TEXT;

			dc->kdim_req = add_req_leaf(dc, u->cols[fslot].leaf, is_str);
			if (dc->kdim_req < 0)
				return false;
		}
	}
	for (int i = 0; i < spec->nkeys; i++)
	{
		const SiftAggCol *k = &spec->key[i];
		SiftAggCol	date_col;
		int			iv_pay,
					date_rcol;
		Interval	const_iv;

		const SiftAggBin *bin = sift_agg_key_bin(spec, i);

		if (bin != NULL)
		{
			m->month_key_idx = i;
			m->month_leaf = u->cols[u->pipe->key_slot[i]].leaf;
			m->cal_stride = bin->stride_us;
			m->cal_typid = k->typid;
			m->cal_date_source = bin->date_source;
			break;
		}
		if (k->derive > 0 && sift_agg_month_expr_derive(spec, k->derive - 1, m->range_dim, &dc->month_unit, &date_col, &iv_pay, &const_iv))
		{
			const int	didx = k->derive - 1;
			const int	dslot = u->em.pgslot[didx][0];

			if (dslot < 0 || dslot >= u->ncols)
				return false;
			set_map_shifted_month(m, dc, i, u->cols[dslot].leaf, iv_pay, &const_iv);
			dc->month_derive_idx = didx;
			dc->month_date_slot = dslot;
			*u->em.out[dslot] = (SiftVec) {.data = u->em.out_data[dslot],.valid = u->em.out_valid[dslot],.dense = true,.type = SVEC_I64};
			break;
		}
		if (k->derive == 0 && k->src == SAGG_SRC_DIM && k->dim == SIFT_AGG_JOINED_DIM &&
			sift_agg_month_expr_jexpr(spec, k->slot, m->range_dim, true, &dc->month_unit, &date_rcol, &iv_pay, &const_iv))
		{
			const int	dslot = u->pipe->rslot[date_rcol];

			if (dslot < 0 || dslot >= u->ncols)
				return false;
			set_map_shifted_month(m, dc, i, u->cols[dslot].leaf, iv_pay, &const_iv);
			dc->month_in_jexpr = true;
			dc->month_jexpr_idx = k->slot;
			break;
		}
	}
	if (dc->month_shifted && dc->month_iv_pay >= 0 &&
		(m->range_dim < 0 || !rdim_intervals_finite(u->pipe->dim[m->range_dim], dc->month_iv_pay)))
		return false;
	if (dc->month_shifted && dc->month_in_jexpr)
	{
		dc->shift_data = MemoryContextAllocAligned(CurrentMemoryContext, SIFT_VEC_LEN * sizeof(int64) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0);
		dc->shift_valid = palloc0(SIFT_VEC_WORDS * sizeof(uint64));
		dc->shift_vec = (SiftVec) {.data = dc->shift_data,.valid = dc->shift_valid,.dense = true,.type = SVEC_I64};
	}
	for (int i = 0; i < spec->nkeys; i++)
	{
		const SiftAggCol *k = &spec->key[i];

		if (k->derive == 0 && k->src == SAGG_SRC_ATTR && !sift_agg_cells_month_key_ok(spec, i))
		{
			if (!add_attr_slot(m, u->pipe->key_slot[i], k->typid))
				return false;
		}
	}
	if (!init_jexpr(m))
		return false;
	if (dc->ldim >= 0)
	{
		const int	fslot = u->pipe->fslot[dc->ldim][0];
		const SiftStarDim *ldim = u->pipe->dim[dc->ldim];

		if (ldim != NULL && ldim->nrows > 0 && ldim->hull_min <= ldim->hull_max)
		{
			dc->ldim_has_bounds = true;
			dc->ldim_min = ldim->hull_min;
			dc->ldim_max = ldim->hull_max;
			dc->ldim_nkeys = ldim->ndistinct > 0 ? ldim->ndistinct : ldim->nrows;
		}
		dc->ldim_req = add_req_leaf(dc, u->cols[fslot].leaf, false);
		if (dc->ldim_req < 0)
			return false;
		for (int i = 0; i < spec->nkeys; i++)
			if (spec->key[i].derive == 0 && spec->key[i].src == SAGG_SRC_DIM && spec->key[i].dim == dc->ldim)
				dc->ldim_pay_used |= UINT32_C(1) << spec->key[i].slot;
		if (!sift_agg_map_ldim_distinct_ok(m))
			return false;
		init_dim_vecs(u, dc->ldim, dc->ldim_pay_used, dc->lvec, dc->lvalid);
		dc->has_mem_filter = true;
		dc->mem_leaf = dc->req[dc->ldim_req].raw_leaf;
		dc->mem_has_bounds = dc->ldim_has_bounds;
		dc->mem_min = dc->ldim_min;
		dc->mem_max = dc->ldim_max;
		dc->mem_nkeys = dc->ldim_nkeys;
	}
	else if (mdim >= 0)
	{
		const int	fslot = u->pipe->fslot[mdim][0];
		const SiftStarDim *dim = u->pipe->dim[mdim];

		dc->has_mem_filter = true;
		dc->mem_leaf = u->cols[fslot].leaf;
		if (dim != NULL && dim->nrows > 0 && dim->hull_min <= dim->hull_max)
		{
			dc->mem_has_bounds = true;
			dc->mem_min = dim->hull_min;
			dc->mem_max = dim->hull_max;
			dc->mem_nkeys = dim->ndistinct > 0 ? dim->ndistinct : dim->nrows;
		}
	}
	else if (u->host != NULL)
	{
		const SiftColSchema *schema = u->table ? sift_f2_store_open(u->host)->schema : sift_col_rel(u->host)->schema;
		double		best_frac = 1.0;

		for (int k = 0; schema != NULL && k < u->ps.npred; k++)
		{
			const SiftColPred *p = &u->ps.pred[k];

			if (p->op == SIFT_COLOP_IN && p->nvals >= 2 && p->col >= 0 && p->col < schema->ncols &&
				schema->cols[p->col].store == SIFT_COLS_INT &&
				schema->cols[p->col].type >= SIFT_COLT_INT2 && schema->cols[p->col].type <= SIFT_COLT_INT8)
			{
				int64		lo = p->vals[0].v.i,
							hi = lo;

				for (int i = 1; i < p->nvals; i++)
					lo = Min(lo, p->vals[i].v.i), hi = Max(hi, p->vals[i].v.i);
				if (hi > lo && (uint64) (hi - lo) >= (uint64) p->nvals)
				{
					const double frac = (double) p->nvals / ((double) (hi - lo) + 1.0);

					if (!dc->has_mem_filter || frac < best_frac)
					{
						best_frac = frac;
						dc->has_mem_filter = true;
						dc->mem_leaf = p->col;
						dc->mem_in_pred = k;
						dc->mem_has_bounds = true;
						dc->mem_min = lo;
						dc->mem_max = hi;
						dc->mem_nkeys = (uint32) p->nvals;
					}
				}
			}
		}
	}
	if (dc->kdim >= 0)
	{
		for (int i = 0; i < spec->nkeys; i++)
			if (spec->key[i].derive == 0 && spec->key[i].src == SAGG_SRC_DIM && spec->key[i].dim == dc->kdim)
			{
				if (spec->key[i].slot < 0 || spec->key[i].slot >= SIFT_STAR_MAX_PAY ||
					spec->key[i].slot >= u->x->dim[dc->kdim].npay)
					return false;
				dc->kdim_pay_used |= UINT32_C(1) << spec->key[i].slot;
			}
		if (m->has_count_rows && !sift_agg_map_dim_kmap_keys_ok(m))
			return false;
		init_dim_vecs(u, dc->kdim, dc->kdim_pay_used, dc->kvec, dc->kvalid);
	}
	return true;
}

void
sift_agg_map_dim_part_init(const SiftAggMapPreagg *m, MapDimBind *db)
{
	const int	n = Max(m->dim_ctx.nreq, 1);

	db->req_zones = palloc0(n * sizeof(SiftZone *));
	db->req_zones_done = palloc0(n * sizeof(bool));
}

bool
sift_agg_map_dim_bind_cube(const SiftAggMapPreagg *m, const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd,
						   MapDimBind *db, uint32 *bound_mask, int *score_io)
{
	const MapDimCtx *dc = &m->dim_ctx;

	for (int i = 0; i < dc->nreq; i++)
	{
		const int	raw = dc->req[i].raw_leaf;
		const int	phys = sift_f2_offer_leaf(o, raw);
		const SiftPreaggDimKind want = dc->req[i].is_str ? SIFT_PDIM_DICT32 : SIFT_PDIM_INT64;
		int			d = sift_agg_preagg_find_dim_kind(cd, phys, want);
		bool		is_month = false;

		if (d < 0 && !dc->req[i].is_str && raw >= 0 && o->schema->cols[raw].type == SIFT_COLT_DATE)
			d = sift_agg_preagg_find_dim_kind(cd, phys, SIFT_PDIM_DATE_DAY);
		if (d < 0 && dc->req[i].month_inv)
		{
			d = sift_agg_preagg_find_cal_dim(o, cd, raw, phys, SIFT_DATEBIN_MONTH, 0, true);
			is_month = d >= 0 && (cd->dim_kind[d] == SIFT_PDIM_MONTH || cd->dim_kind[d] == SIFT_PDIM_DATE_MONTH);
		}
		db->req[i] = (MapReqBind) {.dim = d,.phys_leaf = phys,.is_month = is_month};
		if (d >= 0)
			*bound_mask |= UINT32_C(1) << d;
		else if (!dc->req[i].is_str && sift_agg_preagg_zone_const_col_ok(o, raw, phys))
			*score_io += 50;
		else
			return false;
	}
	return true;
}

static uint32
ldim_lookup(const SiftStarDim *d, int64 key)
{
	if (d->nrows == 0)
		return 0;
	if (d->dense)
		return sift_star_dense_row(d, key);
	{
		const uint64 kh = sift_star_mix64((uint64) key);
		uint64		h = 0;
		uint32		slot;

		for (int k = 0; k < d->shape.nkeys; k++)
			h = sift_star_mix64(h * 31 + kh);
		slot = (uint32) h & (d->ht_cap - 1);

		for (; d->head[slot] != 0; slot = (slot + 1) & (d->ht_cap - 1))
		{
			const uint32 r0 = d->head[slot] - 1;
			bool		eq = true;

			for (int k = 0; k < d->shape.nkeys; k++)
				if (d->null[k][r0] || d->col[k][r0] != (uint64) key)
				{
					eq = false;
					break;
				}
			if (eq)
				return d->head[slot];
		}
		return 0;
	}
}

bool
sift_agg_map_dim_gran_ok(SiftAggMapPreagg *m, const SiftF2GranOffer *o, bool *pruned)
{
	const MapDimCtx *dc = &m->dim_ctx;
	MapDimBind *db = &m->pb.db;

	for (int i = 0; i < dc->nreq; i++)
	{
		const int	phys = db->req[i].phys_leaf;
		const SiftZone *z;

		m->req_const_null[i] = false;
		m->req_const_val[i] = 0;
		if (db->req[i].dim >= 0)
			continue;
		if (o->gd == NULL)
			return false;
		if (!db->req_zones_done[i])
		{
			db->req_zones[i] = sift_agg_preagg_read_zones(o, m->bcx, phys);
			db->req_zones_done[i] = true;
		}
		if (db->req_zones[i] == NULL || sift_f2_exc_has(m->pb.pbind.exc, m->pb.pbind.nexc, o->g, phys))
			return false;
		z = &db->req_zones[i][o->g];
		if (z->nnull == o->gd->nrows)
		{
			if (i == dc->ldim_req)
			{
				*pruned = true;
				return true;
			}
			m->req_const_null[i] = true;
		}
		else if (z->nnull == 0 && sift_zone_has_int_range(z) && z->min == z->max)
			m->req_const_val[i] = z->min;
		else
			return false;
	}
	if (dc->ldim >= 0 && db->req[dc->ldim_req].dim < 0)
	{
		const SiftStarDim *dim = m->u->pipe->dim[dc->ldim];

		if (ldim_lookup(dim, m->req_const_val[dc->ldim_req]) == 0)
		{
			*pruned = true;
			return true;
		}
	}
	return true;
}

static bool
shift_date_safe(int32 d0, const Interval *iv, int32 *out)
{
	return sift_agg_shift_date(d0, iv, out);
}

static bool
month_start_of_cell(const SiftAggMapPreagg *m, const SiftPreaggCubeDesc *cd, const SiftPreaggGroupHdr *grp, int32 *d0_out, bool *ok_out)
{
	const int64 stride = sift_agg_month_unit_stride(m->dim_ctx.month_unit);
	int64		val;
	bool		ok = false;

	*ok_out = true;
	if (m->has_const_month)
	{
		*d0_out = (int32) m->const_month;
		return true;
	}
	if ((grp->dim_null_mask >> m->pb.eb.month_key_dim) & 1)
		return false;
	ok = sift_agg_preagg_cal_value(cd, grp, m->pb.eb.month_key_dim, stride, DATEOID, true, false, &val);
	*ok_out = ok;
	if (ok)
		*d0_out = (int32) val;
	return ok;
}

static bool
check_period_shift(const SiftAggMapPreagg *m, int32 d0, uint32 period_row)
{
	const MapDimCtx *dc = &m->dim_ctx;
	Interval	iv;
	int32		out;

	if (dc->month_iv_pay >= 0)
	{
		if (!sift_agg_rdim_shift_interval(m->u->pipe->dim[m->range_dim], dc->month_iv_pay, period_row, &iv))
			return true;
	}
	else
		iv = dc->month_const_iv;
	return shift_date_safe(d0, &iv, &out);
}

bool
sift_agg_map_cell_month_matches(SiftAggMapPreagg *m, const SiftPreaggCubeDesc *cd,
								const SiftPreaggGroupHdr *grp, uint32 *cmatch)
{
	return !(((grp->dim_null_mask >> m->pb.eb.range_month_dim) & 1) ||
			 !sift_agg_preagg_cell_range_matches(m->u->pipe->dim[m->range_dim],
												 cd, grp, m->pb.eb.range_month_dim,
												 m->has_count_rows, m->has_count_rows ? m->dist_rpay : m->rpay,
												 m->spec->nkeys, m->match_rows, cmatch) || *cmatch == 0);
}

bool
sift_agg_map_dim_verify_shift(SiftAggMapPreagg *m, const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd,
							  const SiftPreaggGran *gran, uint32 nmatch,
							  bool (*cell_ok) (const SiftAggMapPreagg *, const SiftF2GranOffer *, const SiftPreaggCubeDesc *, const SiftPreaggGroupHdr *))
{
	const MapDimCtx *dc = &m->dim_ctx;

	if (!dc->month_shifted)
		return true;
	for (uint32 c = 0; c < gran->ncells; c++)
	{
		const SiftPreaggGroupHdr *grp = sift_pag_group(cd, gran->cells, c);
		int32		d0;
		uint32		cmatch = m->range_dim >= 0 && !m->use_month_cells ? nmatch : 1;
		bool		mok = true;

		if (grp->row_count == 0 || !cell_ok(m, o, cd, grp))
			continue;
		if (dc->ldim >= 0 && sift_agg_map_dim_ldim_first(m, grp) == 0)
			continue;
		if (!month_start_of_cell(m, cd, grp, &d0, &mok))
		{
			if (!mok)
				return false;
			continue;
		}
		if (m->use_month_cells && !sift_agg_map_cell_month_matches(m, cd, grp, &cmatch))
			continue;
		if (m->range_dim < 0)
		{
			if (!check_period_shift(m, d0, 0))
				return false;
			continue;
		}
		for (uint32 p = 0; p < cmatch; p++)
			if (!check_period_shift(m, d0, m->match_rows[p]))
				return false;
	}
	return true;
}

uint32
sift_agg_map_dim_ldim_first(const SiftAggMapPreagg *m, const SiftPreaggGroupHdr *grp)
{
	const MapDimCtx *dc = &m->dim_ctx;
	const MapReqBind *rb = &m->pb.db.req[dc->ldim_req];
	const SiftStarDim *dim = m->u->pipe->dim[dc->ldim];

	if (rb->dim < 0)
		return m->req_const_null[dc->ldim_req] ? 0 : ldim_lookup(dim, m->req_const_val[dc->ldim_req]);
	if ((grp->dim_null_mask >> rb->dim) & 1)
		return 0;
	return ldim_lookup(dim, grp->keys[rb->dim]);
}

uint32
sift_agg_map_dim_ldim_next(const SiftAggMapPreagg *m, uint32 dr)
{
	const SiftStarDim *dim = m->u->pipe->dim[m->dim_ctx.ldim];

	return dim->dense ? 0 : dim->next[dr - 1];
}

/* Copies the payload columns in used of row dr of a dim into row n of vec, setting the valid bit of each non-null one */
static void
gather_pay(const SiftStarDim *dim, uint32 dr, uint32 used, const SiftVec *vec, uint64 *const *valid, uint32 n)
{
	for (uint32 mask = used; mask != 0; mask &= mask - 1)
	{
		const int	p = pg_rightmost_one_pos32(mask);
		uint64		nn[SIFT_VEC_WORDS] = {0};

		if (vec[p].type == SVEC_STRVIEW)
		{
			SiftStrView sv = {0};

			sift_star_gather_str(dim, p, &dr, 1, &sv, nn);
			((SiftStrView *) vec[p].data)[n] = sv;
		}
		else
		{
			uint64		val = 0;

			if (vec[p].type == SVEC_DATUM && dim->shape.pcls[p] == SSC_STR)
				sift_star_gather_datum(dim, p, &dr, 1, &val, nn);
			else
				sift_star_gather_bits(dim, p, &dr, 1, &val, nn);
			((uint64 *) vec[p].data)[n] = val;
		}
		if (nn[0] & 1)
			valid[p][n >> 6] |= UINT64CONST(1) << (n & 63);
	}
}

void
sift_agg_map_dim_cell(SiftAggMapPreagg *m, const SiftPreaggGroupHdr *grp, uint32 n)
{
	const MapDimCtx *dc = &m->dim_ctx;
	const MapBind *pb = &m->pb;
	const SiftUnEmit *em = &m->u->em;

	for (int i = 0; i < dc->nattr; i++)
	{
		const MapAttrKey *ak = &dc->attr[i];
		const int	d = pb->db.req[ak->req_idx].dim;
		const int	slot = ak->slot;

		if (d >= 0)
		{
			const SiftPreaggCubeDesc *cd = &pb->pp->cube[pb->cube];
			int64		val;

			if ((grp->dim_null_mask >> d) & 1)
				continue;
			if (pb->db.req[ak->req_idx].is_month)
				sift_agg_preagg_dict_str_vec(em->out[slot], NULL,
											 sift_pag_month_first_day(sift_agg_preagg_cell_month(cd, grp, d)), n);
			else
			{
				val = cd->dim_kind[d] == SIFT_PDIM_DATE_DAY ? (int64) sift_agg_preagg_cell_day(cd, grp, d) : grp->keys[d];
				sift_agg_preagg_dict_str_vec(em->out[slot], &pb->dict[d], val, n);
			}
			em->out_valid[slot][n >> 6] |= UINT64CONST(1) << (n & 63);
		}
		else if (!m->req_const_null[ak->req_idx])
		{
			((int64 *) em->out_data[slot])[n] = m->req_const_val[ak->req_idx];
			em->out_valid[slot][n >> 6] |= UINT64CONST(1) << (n & 63);
		}
	}
	if (dc->month_shifted)
	{
		int32		d0;
		bool		mok = true;

		if (month_start_of_cell(m, &pb->pp->cube[pb->cube], grp, &d0, &mok))
		{
			if (dc->month_in_jexpr)
			{
				Interval	iv;
				bool		iv_null = false;

				if (dc->month_iv_pay >= 0)
					iv_null = !sift_agg_rdim_shift_interval(m->u->pipe->dim[m->range_dim], dc->month_iv_pay,
															m->period_row, &iv);
				else
					iv = dc->month_const_iv;
				if (!iv_null)
				{
					int32		shifted;

					if (!sift_agg_shift_date(d0, &iv, &shifted))
						SIFT_INVARIANT(false, "sift: map preagg shifted date overflowed verified range");
					dc->shift_data[n] = shifted;
					dc->shift_valid[n >> 6] |= UINT64CONST(1) << (n & 63);
				}
			}
			else
			{
				const int	slot = dc->month_date_slot;

				((int64 *) em->out_data[slot])[n] = (int64) d0;
				em->out_valid[slot][n >> 6] |= UINT64CONST(1) << (n & 63);
			}
		}
	}
	if (dc->ldim >= 0 && dc->ldim_pay_used != 0)
		gather_pay(m->u->pipe->dim[dc->ldim], dc->ldim_row, dc->ldim_pay_used, dc->lvec, dc->lvalid, n);
	if (dc->kdim >= 0 && dc->kdim_pay_used != 0 && dc->kdim_row != 0)
		gather_pay(m->u->pipe->dim[dc->kdim], dc->kdim_row, dc->kdim_pay_used, dc->kvec, dc->kvalid, n);
}
