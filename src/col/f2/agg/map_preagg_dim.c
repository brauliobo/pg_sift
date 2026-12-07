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

static bool
in_dim_keys(const SiftColPred *in, const SiftStarDim *dim)
{
	const SiftStarPush push = sift_star_push(dim, 0);

	if (push.kind != SSP_EXACT || push.nkeys == 0 || in->nvals == 0)
		return false;
	for (int i = 0; i < in->nvals; i++)
		if (!sift_set_meets_i64(push.keys, push.nkeys, in->vals[i].v.i, in->vals[i].v.i))
			return false;
	return true;
}

static bool
dim_ok(const UnRun *u, int d, int *ldim_out)
{
	const SiftAggPipe *p = u->pipe;
	const SiftStarDim *dim = p->dim[d];
	const SiftAggXDim *xd = &u->x->dim[d];
	const int	slot = p->fslot[d][0];

	if (dim == NULL || p->found[d] != NULL || p->nparts[d] > 1 || dim->shape.nkeys != 1 || dim->shape.kcls[0] != SSC_INT ||
		dim->shape.on || dim->shape.null_safe != 0 || dim->shape.date_to_ts_mask != 0 || dim->shape.dim_date_to_ts_mask != 0 ||
		slot < 0 || slot >= u->ncols || u->cols[slot].mask > 0 || u->cols[slot].member || u->cols[slot].json || u->cols[slot].month)
		return false;
	if (dim->shape.mode == SAGG_J_RANGE_SMALL)
		return true;
	if (xd->mode == SAGG_J_INNER_EQUI && xd->npay > 0)
	{
		if (*ldim_out >= 0)
			return false;
		*ldim_out = d;
		return true;
	}
	if (xd->npay != 0 || !(dim->unique_keys || dim->shape.mode == SAGG_J_SEMI_EQUI))
		return false;
	for (int k = 0; k < u->ps.npred; k++)
		if (u->ps.pred[k].col == u->cols[slot].leaf && u->ps.pred[k].op == SIFT_COLOP_IN && in_dim_keys(&u->ps.pred[k], dim))
			return true;
	return false;
}

static bool
rdim_intervals_finite(const SiftStarDim *dim, int iv_pay)
{
	for (uint32 r = 0; r < dim->nrows; r++)
	{
		Interval	iv;

		if (sift_star_pay_null(dim, iv_pay, r))
			continue;
		memcpy(&iv, dim->arena + sift_star_pay_bits(dim, iv_pay, r), sizeof(Interval));
		if (INTERVAL_NOT_FINITE(&iv) || iv.time != 0 || iv.day != 0 || iv.month < -12000 || iv.month > 12000)
			return false;
	}
	return true;
}

static bool
pay_row_eq(const SiftStarDim *d, const int *pay, int np, uint32 ra, uint32 rb)
{
	for (int k = 0; k < np; k++)
	{
		const int	p = pay[k];
		const bool	na = sift_star_pay_null(d, p, ra),
					nb = sift_star_pay_null(d, p, rb);

		if (na || nb)
		{
			if (na != nb)
				return false;
			continue;
		}
		if (d->shape.pcls[p] == SSC_STR)
		{
			const uint32 la = sift_star_pay_len(d, p, ra),
						lb = sift_star_pay_len(d, p, rb);

			if (la != lb || memcmp(d->arena + sift_star_pay_bits(d, p, ra),
								   d->arena + sift_star_pay_bits(d, p, rb), la) != 0)
				return false;
		}
		else if (d->shape.pcls[p] == SSC_F64)
		{
			double		fa,
						fb;
			const uint64 ba = sift_star_pay_bits(d, p, ra),
						bb = sift_star_pay_bits(d, p, rb);

			memcpy(&fa, &ba, sizeof(fa));
			memcpy(&fb, &bb, sizeof(fb));
			if (sift_distinct_f64_bits(fa) != sift_distinct_f64_bits(fb))
				return false;
		}
		else if (sift_star_pay_bits(d, p, ra) != sift_star_pay_bits(d, p, rb))
			return false;
	}
	return true;
}

static uint64
pay_row_hash(const SiftStarDim *d, const int *pay, int np, uint32 r)
{
	uint64		h = 0;

	for (int k = 0; k < np; k++)
	{
		const int	p = pay[k];
		uint64		kh;

		if (sift_star_pay_null(d, p, r))
			kh = UINT64CONST(0x9e3779b97f4a7c15);
		else if (d->shape.pcls[p] == SSC_STR)
			kh = sift_fmix64(sift_aggk_hash_bytes(d->arena + sift_star_pay_bits(d, p, r), sift_star_pay_len(d, p, r)));
		else if (d->shape.pcls[p] == SSC_F64)
		{
			double		f;
			const uint64 bits = sift_star_pay_bits(d, p, r);

			memcpy(&f, &bits, sizeof(f));
			kh = sift_fmix64(sift_distinct_f64_bits(f));
		}
		else
			kh = sift_fmix64(sift_star_pay_bits(d, p, r));
		h = sift_fmix64(h * 31 + kh);
	}
	return h;
}

static bool
chain_distinct_ok(const SiftStarDim *d, const int *pay, int np, uint32 head, uint32 len)
{
	if (len <= 8)
	{
		for (uint32 ra = head; ra != 0; ra = d->next[ra - 1])
			for (uint32 rb = d->next[ra - 1]; rb != 0; rb = d->next[rb - 1])
				if (pay_row_eq(d, pay, np, ra - 1, rb - 1))
					return false;
		return true;
	}
	{
		const uint32 cap = pg_nextpower2_32(len * 2);
		uint32	   *ht = palloc0(cap * sizeof(uint32));
		uint64	   *hv = palloc(cap * sizeof(uint64));
		bool		ok = true;

		for (uint32 r = head; r != 0 && ok; r = d->next[r - 1])
		{
			const uint64 h = pay_row_hash(d, pay, np, r - 1);
			uint32		at = (uint32) h & (cap - 1);

			for (; ht[at] != 0; at = (at + 1) & (cap - 1))
				if (hv[at] == h && pay_row_eq(d, pay, np, ht[at] - 1, r - 1))
				{
					ok = false;
					break;
				}
			ht[at] = r;
			hv[at] = h;
		}
		pfree(ht);
		pfree(hv);
		return ok;
	}
}

/* Mandatory O(dim->nrows) soundness check for !unique_keys lookup dim with SAGG_COUNT_ROWS */
static bool
ldim_distinct_ok(const SiftAggMapPreagg *m)
{
	const SiftAggSpec *spec = m->spec;
	const MapDimCtx *dc = &m->dim_ctx;
	const SiftStarDim *dim = m->u->pipe->dim[dc->ldim];
	int			pay[SIFT_STAR_MAX_PAY];
	int			np = 0;
	uint32		common_mask = ~UINT32_C(0);

	if (!m->has_count_rows || sift_agg_ldim_keys_unique(dim))
		return true;
	if (dc->njexpr > 0)
		return false;
	for (int s = 0; s < spec->nsets; s++)
		common_mask &= spec->set_mask[s];
	for (int i = 0; i < spec->nkeys; i++)
	{
		const SiftAggCol *k = &spec->key[i];
		bool		seen = false;

		if (spec->nsets > 0 && !((common_mask >> i) & 1))
			continue;
		if (k->derive != 0 || k->src != SAGG_SRC_DIM || k->dim != dc->ldim)
			continue;
		if (sift_agg_key_generic(spec, k))
			return false;
		for (int j = 0; j < np; j++)
			seen |= pay[j] == k->slot;
		if (!seen)
		{
			if (np >= SIFT_STAR_MAX_PAY)
				return false;
			pay[np++] = k->slot;
		}
	}
	if (np == 0)
		return false;
	for (uint32 slot = 0; slot < dim->ht_cap; slot++)
	{
		const uint32 head = dim->head[slot];
		uint32		len = 0;

		if (head == 0 || dim->next[head - 1] == 0)
			continue;
		for (uint32 r = head; r != 0; r = dim->next[r - 1])
			len++;
		if (!chain_distinct_ok(dim, pay, np, head, len))
			return false;
	}
	return true;
}

static int
add_req_leaf(MapDimCtx *dc, int raw_leaf, bool is_str)
{
	for (int i = 0; i < dc->nreq; i++)
		if (dc->req[i].raw_leaf == raw_leaf && dc->req[i].is_str == is_str)
			return i;
	if (dc->nreq >= lengthof(dc->req))
		return -1;
	dc->req[dc->nreq] = (MapReqLeaf) {.raw_leaf = raw_leaf,.is_str = is_str};
	return dc->nreq++;
}

static bool
add_attr_slot(SiftAggMapPreagg *m, int slot, Oid typid)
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
			return true;
	if (dc->nattr >= lengthof(dc->attr) || (req = add_req_leaf(dc, u->cols[slot].leaf, is_str)) < 0)
		return false;
	dc->attr[dc->nattr++] = (MapAttrKey) {.req_idx = req,.slot = slot};
	*u->em.out[slot] = (SiftVec) {.data = u->em.out_data[slot],.valid = u->em.out_valid[slot],
		.dense = true,.type = u->pipe->type[slot]};
	return true;
}

static bool
bind_jexpr_in(SiftAggMapPreagg *m, MapJExpr *mj, int c, const SiftAggCol *rc, int attr_slot, SiftAggPgIn *pin)
{
	MapDimCtx  *dc = &m->dim_ctx;

	if (dc->ldim >= 0 && rc->derive == 0 && rc->src == SAGG_SRC_DIM && rc->dim == dc->ldim)
	{
		mj->is_attr[c] = false;
		mj->pay[c] = rc->slot;
		dc->ldim_pay_used |= UINT32_C(1) << rc->slot;
	}
	else if (sift_agg_cells_attr_input_ok(rc))
	{
		if (!add_attr_slot(m, attr_slot, rc->typid))
			return false;
		mj->is_attr[c] = true;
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
		MapJExpr   *mj;
		List	   *vars = NIL;
		SiftAggPgIn pin[SIFT_AGG_MAX_COLS];
		MemoryContext ex_cx,
					old;

		if (dc->month_shifted && dc->month_in_jexpr && ji == dc->month_jexpr_idx)
			continue;
		if (dc->njexpr >= SIFT_AGG_MAX_KEYS || (sift_agg_pgexpr_exec((const Node *) je) && ps == NULL))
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
		ex_cx = ps != NULL ? ps->state->es_query_cxt : CurrentMemoryContext;
		old = MemoryContextSwitchTo(ex_cx);
		mj->pg = sift_agg_pgexpr_open(ex_cx, ps,
									  sift_agg_pgexpr_renumber(je, SIFT_AGG_PGX_RELID, 0, vars),
									  mj->nin, pin);
		mj->pg->restype = getBaseType(exprType((const Node *) je));
		MemoryContextSwitchTo(old);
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
			reads_ldim |= dc->ldim >= 0 && it.col[c].src == SAGG_SRC_DIM && it.col[c].dim == dc->ldim;
		if (!reads_ldim)
		{
			for (int c = 0; c < it.nin; c++)
				if (sift_agg_cells_attr_input_ok(&it.col[c]) && !add_attr_slot(m, u->pgslot[k][c], it.col[c].typid))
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
			if (!bind_jexpr_in(m, mj, c, &it.col[c], u->pgslot[k][c], &pin[c]))
				return false;
		mj->pg = sift_agg_pgexpr_of(CurrentMemoryContext, spec, &spec->derive[k], &it, pin);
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

bool
sift_agg_map_dim_init(SiftAggMapPreagg *m)
{
	UnRun	   *u = m->u;
	const SiftAggSpec *spec = m->spec;
	MapDimCtx  *dc = &m->dim_ctx;

	dc->ldim = -1;
	dc->ldim_req = -1;
	dc->month_derive_idx = -1;
	dc->month_jexpr_idx = -1;
	dc->month_date_slot = -1;
	dc->month_iv_pay = -1;
	for (int d = 0; d < u->x->ndims; d++)
		if (!dim_ok(u, d, &dc->ldim))
			return false;
	for (int i = 0; i < spec->nkeys; i++)
	{
		const SiftAggCol *k = &spec->key[i];
		SiftAggCol	date_col;
		int			iv_pay,
					date_rcol;
		Interval	const_iv;

		if (sift_agg_key_bin(spec, i) != NULL)
		{
			m->month_key_idx = i;
			m->month_leaf = u->cols[u->pipe->key_slot[i]].leaf;
			break;
		}
		if (k->derive > 0 && sift_agg_month_expr_derive(spec, k->derive - 1, m->range_dim, &dc->month_unit, &date_col, &iv_pay, &const_iv))
		{
			const int	didx = k->derive - 1;
			const int	dslot = u->pgslot[didx][0];

			if (dslot < 0 || dslot >= u->ncols)
				return false;
			m->month_key_idx = i;
			m->month_leaf = u->cols[dslot].leaf;
			dc->month_shifted = true;
			dc->month_derive_idx = didx;
			dc->month_date_slot = dslot;
			dc->month_iv_pay = iv_pay;
			dc->month_const_iv = const_iv;
			*u->em.out[dslot] = (SiftVec) {.data = u->em.out_data[dslot],.valid = u->em.out_valid[dslot],.dense = true,.type = SVEC_I64};
			break;
		}
		if (k->derive == 0 && k->src == SAGG_SRC_DIM && k->dim == SIFT_AGG_JOINED_DIM &&
			sift_agg_month_expr_jexpr(spec, k->slot, m->range_dim, true, &dc->month_unit, &date_rcol, &iv_pay, &const_iv))
		{
			const int	dslot = u->pipe->rslot[date_rcol];

			if (dslot < 0 || dslot >= u->ncols)
				return false;
			m->month_key_idx = i;
			m->month_leaf = u->cols[dslot].leaf;
			dc->month_shifted = true;
			dc->month_in_jexpr = true;
			dc->month_jexpr_idx = k->slot;
			dc->month_iv_pay = iv_pay;
			dc->month_const_iv = const_iv;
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
		const SiftAggExt *x = u->x;
		const int	fslot = u->pipe->fslot[dc->ldim][0];

		dc->ldim_req = add_req_leaf(dc, u->cols[fslot].leaf, false);
		if (dc->ldim_req < 0)
			return false;
		for (int i = 0; i < spec->nkeys; i++)
			if (spec->key[i].derive == 0 && spec->key[i].src == SAGG_SRC_DIM && spec->key[i].dim == dc->ldim)
				dc->ldim_pay_used |= UINT32_C(1) << spec->key[i].slot;
		if (!ldim_distinct_ok(m))
			return false;
		for (int p = 0; p < x->dim[dc->ldim].npay; p++)
			if ((dc->ldim_pay_used >> p) & 1)
			{
				const int	ps = sift_agg_pipe_dim_slot(u->pipe, dc->ldim, p);
				const SiftVecType vt = u->pipe->type[ps];

				dc->lvalid[p] = palloc0(SIFT_VEC_WORDS * sizeof(uint64));
				dc->lvec[p] = (SiftVec) {
					.data = MemoryContextAllocAligned(CurrentMemoryContext, SIFT_VEC_LEN * sift_gather_width(vt) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0),
					.valid = dc->lvalid[p],.dense = true,.type = vt,
					.typid = vt == SVEC_DATUM ? x->dim[dc->ldim].ptype[p] : InvalidOid,
					.typlen = vt == SVEC_DATUM ? u->pipe->typlen[ps] : 0,
					.typbyval = vt == SVEC_DATUM ? u->pipe->typbyval[ps] : false
				};
			}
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
		const int	d = sift_agg_preagg_find_dim_kind(cd, phys, want);

		db->req[i] = (MapReqBind) {.dim = d,.phys_leaf = phys};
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
		const uint64 h = sift_star_mix64(sift_star_mix64((uint64) key));
		uint32		slot = (uint32) h & (d->ht_cap - 1);

		for (; d->head[slot] != 0; slot = (slot + 1) & (d->ht_cap - 1))
		{
			const uint32 r0 = d->head[slot] - 1;

			if (!d->null[0][r0] && d->col[0][r0] == (uint64) key)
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
		if (!db->req_zones_done[i])
		{
			db->req_zones[i] = sift_agg_preagg_read_zones(o, m->pcx, phys);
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
	bool		ok = true;
	DateADT		res = 0;

	SIFT_PG_TRY_QUIET();
	{
		const Datum ts = DirectFunctionCall2(date_pl_interval, DateADTGetDatum(d0), IntervalPGetDatum(iv));

		res = DatumGetDateADT(DirectFunctionCall1(timestamp_date, ts));
	}
	SIFT_PG_CATCH_QUIET();
	{
		if (ERRCODE_TO_CATEGORY(geterrcode()) != ERRCODE_DATA_EXCEPTION)
			PG_RE_THROW();
		FlushErrorState();
		ok = false;
	}
	SIFT_PG_END_TRY_QUIET();
	if (!ok || res < SIFT_DATEBIN_MONTH_DAY_MIN || res > SIFT_DATEBIN_MONTH_DAY_MAX)
		return false;
	*out = res;
	return true;
}

static int32
month_unit_start_date(int32 month_id, SiftMonthUnit unit, bool *ok)
{
	int64		fm;
	int32		m_coarsen,
				target;

	if (unit == SIFT_MUNIT_MONTH)
		return sift_agg_preagg_month_start_date(month_id, ok);
	fm = sift_pag_floor_div(month_id, 12);
	m_coarsen = unit == SIFT_MUNIT_YEAR ? (int32) (fm * 12) :
		month_id - (int32) ((month_id - fm * 12) % 3);
	target = sift_pag_month_first_day(m_coarsen);
	*ok = sift_agg_month_unit_dst_ok(unit, sift_pag_month_first_day(month_id),
									 sift_pag_month_first_day(month_id + 1) - 1, target);
	return *ok ? target : 0;
}

static bool
month_start_of_cell(const SiftAggMapPreagg *m, const SiftPreaggGroupHdr *grp, int32 *d0_out, bool *ok_out)
{
	const SiftMonthUnit unit = m->dim_ctx.month_unit;
	bool		ok = false;

	*ok_out = true;
	if (m->has_const_month)
	{
		if (unit == SIFT_MUNIT_MONTH)
		{
			*d0_out = m->const_month;
			return true;
		}
		*d0_out = month_unit_start_date(sift_pag_date_month(m->const_month), unit, &ok);
		*ok_out = ok;
		return ok;
	}
	if ((grp->dim_null_mask >> m->pb.eb.month_key_dim) & 1)
		return false;
	*d0_out = month_unit_start_date((int32) grp->keys[m->pb.eb.month_key_dim], unit, &ok);
	*ok_out = ok;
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
		const SiftStarDim *rdim = m->u->pipe->dim[m->range_dim];

		if (sift_star_pay_null(rdim, dc->month_iv_pay, period_row))
			return true;
		memcpy(&iv, rdim->arena + sift_star_pay_bits(rdim, dc->month_iv_pay, period_row), sizeof(Interval));
	}
	else
		iv = dc->month_const_iv;
	return shift_date_safe(d0, &iv, &out);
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
		if (!month_start_of_cell(m, grp, &d0, &mok))
		{
			if (!mok)
				return false;
			continue;
		}
		if (m->use_month_cells)
		{
			if (((grp->dim_null_mask >> m->pb.eb.range_month_dim) & 1) ||
				!sift_agg_preagg_month_cell_matches(m->u->pipe->dim[m->range_dim],
													(int32) grp->keys[m->pb.eb.range_month_dim],
													m->has_count_rows, m->has_count_rows ? m->dist_rpay : m->rpay,
													m->spec->nkeys, m->match_rows, &cmatch) || cmatch == 0)
				continue;
		}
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
			if ((grp->dim_null_mask >> d) & 1)
				continue;
			sift_agg_preagg_dict_str_vec(em->out[slot], &pb->dict[d], grp->keys[d], n);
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

		if (month_start_of_cell(m, grp, &d0, &mok))
		{
			if (dc->month_in_jexpr)
			{
				Interval	iv;
				bool		iv_null = false;

				if (dc->month_iv_pay >= 0)
				{
					const SiftStarDim *rdim = m->u->pipe->dim[m->range_dim];

					iv_null = sift_star_pay_null(rdim, dc->month_iv_pay, m->period_row);
					if (!iv_null)
						memcpy(&iv, rdim->arena + sift_star_pay_bits(rdim, dc->month_iv_pay, m->period_row), sizeof(Interval));
				}
				else
					iv = dc->month_const_iv;
				if (!iv_null)
				{
					const Datum ts = DirectFunctionCall2(date_pl_interval, DateADTGetDatum(d0), IntervalPGetDatum(&iv));

					dc->shift_data[n] = DatumGetDateADT(DirectFunctionCall1(timestamp_date, ts));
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
	{
		const SiftStarDim *dim = m->u->pipe->dim[dc->ldim];
		const uint32 dr = dc->ldim_row;

		for (uint32 mask = dc->ldim_pay_used; mask != 0; mask &= mask - 1)
		{
			const int	p = pg_rightmost_one_pos32(mask);
			const SiftVecType vt = dc->lvec[p].type;
			uint64		nn[SIFT_VEC_WORDS] = {0};

			if (vt == SVEC_STRVIEW)
			{
				SiftStrView sv = {0};

				sift_star_gather_str(dim, p, &dr, 1, &sv, nn);
				((SiftStrView *) dc->lvec[p].data)[n] = sv;
			}
			else if (vt == SVEC_DATUM && dim->shape.pcls[p] == SSC_STR)
			{
				uint64		val = 0;

				sift_star_gather_datum(dim, p, &dr, 1, &val, nn);
				((uint64 *) dc->lvec[p].data)[n] = val;
			}
			else
			{
				uint64		val = 0;

				sift_star_gather_bits(dim, p, &dr, 1, &val, nn);
				((uint64 *) dc->lvec[p].data)[n] = val;
			}
			if (nn[0] & 1)
				dc->lvalid[p][n >> 6] |= UINT64CONST(1) << (n & 63);
		}
	}
}

void
sift_agg_map_dim_emit_prep(SiftAggMapPreagg *m, uint32 n)
{
	MapDimCtx  *dc = &m->dim_ctx;
	const SiftUnEmit *em = &m->u->em;

	for (int i = 0; i < dc->nattr; i++)
		em->out[dc->attr[i].slot]->len = (uint16) n;
	if (dc->month_shifted)
	{
		if (dc->month_in_jexpr)
			dc->shift_vec.len = (uint16) n;
		else
			em->out[dc->month_date_slot]->len = (uint16) n;
	}
	for (uint32 mask = dc->ldim_pay_used; mask != 0; mask &= mask - 1)
		dc->lvec[pg_rightmost_one_pos32(mask)].len = (uint16) n;
}

void
sift_agg_map_dim_eval_jexpr(SiftAggMapPreagg *m, const SiftBatchSel *bs, uint32 n)
{
	MapDimCtx  *dc = &m->dim_ctx;
	const SiftUnEmit *em = &m->u->em;

	for (int j = 0; j < dc->njexpr; j++)
	{
		MapJExpr   *mj = &dc->jexpr[j];
		const SiftVec *in[SIFT_AGG_MAX_COLS];

		for (int c = 0; c < mj->nin; c++)
			in[c] = mj->is_attr[c] ? em->out[mj->pay[c]] : &dc->lvec[mj->pay[c]];
		sift_agg_pgexpr_derive(mj->pg, in, bs, &mj->out);
		if (!mj->is_jexpr)
			em->out[em->ncols + em->nel + mj->idx] = &mj->out.vec;
	}
	(void) n;
}

void
sift_agg_map_dim_build_keys(SiftAggMapPreagg *m, uint32 n)
{
	const MapDimCtx *dc = &m->dim_ctx;
	const SiftUnEmit *em = &m->u->em;
	const SiftAggPipe *p = em->pipe;

	for (int i = 0; i < m->spec->nkeys; i++)
	{
		const SiftAggCol *k = &m->spec->key[i];

		if (m->rpay[i] >= 0)
		{
			m->rvec[i].len = (uint16) n;
			m->keyvec[i] = &m->rvec[i];
		}
		else if (dc->month_shifted && dc->month_in_jexpr && i == m->month_key_idx)
			m->keyvec[i] = unconstify(SiftVec *, &dc->shift_vec);
		else if (dc->key_jexpr[i] >= 0)
			m->keyvec[i] = unconstify(SiftVec *, &dc->jexpr[dc->key_jexpr[i]].out.vec);
		else if (dc->ldim >= 0 && k->derive == 0 && k->src == SAGG_SRC_DIM && k->dim == dc->ldim)
			m->keyvec[i] = unconstify(SiftVec *, &dc->lvec[k->slot]);
		else
			m->keyvec[i] = em->out[p->key_slot[i]];
	}
}

void
sift_agg_map_dim_batch_reset(SiftAggMapPreagg *m)
{
	const MapDimCtx *dc = &m->dim_ctx;
	const SiftUnEmit *em = &m->u->em;

	for (int i = 0; i < dc->nattr; i++)
		memset(em->out_valid[dc->attr[i].slot], 0, SIFT_VEC_WORDS * sizeof(uint64));
	if (dc->month_shifted)
	{
		if (dc->month_in_jexpr)
			memset(dc->shift_valid, 0, SIFT_VEC_WORDS * sizeof(uint64));
		else
			memset(em->out_valid[dc->month_date_slot], 0, SIFT_VEC_WORDS * sizeof(uint64));
	}
	for (uint32 mask = dc->ldim_pay_used; mask != 0; mask &= mask - 1)
		memset(dc->lvalid[pg_rightmost_one_pos32(mask)], 0, SIFT_VEC_WORDS * sizeof(uint64));
}
