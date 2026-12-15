/*
 * col/f2/agg/two_preagg_spine.c - spine LEFT JOIN probing, outer key vector emission, and shifted-month helpers for two_preagg.
 */
/* check-memory: allow-allocs arrays follow statement keys/aggregates and small dim tables */
#include "postgres.h"

#include "catalog/pg_type_d.h"
#include "datatype/timestamp.h"
#include "executor/executor.h"
#include "nodes/nodeFuncs.h"
#include "port/pg_bitutils.h"
#include "utils/builtins.h"
#include "utils/date.h"
#include "utils/datum.h"
#include "utils/lsyscache.h"
#include "utils/memutils.h"

#include "agg/datum.h"
#include "agg/filter/pg.h"
#include "agg/pg_exec.h"
#include "agg/star/dense.h"
#include "agg/star/run.h"
#include "agg/two/hash.h"
#include "agg/unnest/cells_int.h"
#include "col/f2/agg/two_preagg.h"
#include "col/f2/agg/two_preagg_int.h"
#include "col/f2/part/pin_scan.h"
#include "core/hash.h"
#include "col/f2/agg/two_keys.h"
#include "core/float4.h"

void
two_preagg_alloc_key_vec(TwoPreaggCtx *ctx, int i, Oid typid)
{
	const Oid	base = getBaseType(typid);
	const SiftVecType vt = sift_agg_vec_type_of(base);
	const bool	datum = vt == SVEC_DATUM;
	int16		typlen = 0;
	bool		typbyval = false;

	if (datum)
		get_typlenbyval(base, &typlen, &typbyval);
	ctx->kv_buf[i] = (SiftVec) {
		.data = MemoryContextAllocAligned(CurrentMemoryContext, SIFT_VEC_LEN * Max(sizeof(SiftStrView), sizeof(int64)) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0),
		.valid = palloc0((SIFT_VEC_WORDS + 1) * sizeof(uint64)),
		.dense = true,
		.type = vt,
		.typid = datum ? base : InvalidOid,
		.typlen = datum ? typlen : 0,
		.typbyval = datum && typbyval
	};
	ctx->keyvec[i] = &ctx->kv_buf[i];
}

static bool
plan_mult_invariant(const SiftTwoCellsPlan *plan)
{
	if (plan == NULL)
		return false;
	for (int j = 0; j < plan->naggs; j++)
		switch (plan->agg[j].src)
		{
			case STWO_AGG_ELEM_SUM:
			case STWO_AGG_ELEM_SUM_AVG:
			case STWO_AGG_ELEM_CNT_STAR:
			case STWO_AGG_ELEM_CNT_COL:
				return false;
			default:
				break;
		}
	return true;
}

bool
two_preagg_joins_ok(const UnRun *u, const SiftTwoCellsPlan *plan, const SiftTwoExtPlan *ext)
{
	const SiftAggPipe *p = u->pipe;

	if (u->x->ndims > 0 && !u->where_preds)
		return false;
	for (int d = 0; d < u->x->ndims; d++)
	{
		const SiftStarDim *dim = p->dim[d];
		const int	slot = p->fslot[d][0];

		if (ext != NULL && d == ext->dead_left_dim)
			continue;
		if (dim == NULL || p->found[d] != NULL || p->nparts[d] > 1)
			return false;
		if (dim->shape.nkeys == 0)
		{
			if (dim->shape.mode == SAGG_J_LEFT_EQUI && !dim->shape.on && dim->nrows == 0 && u->x->dim[d].npay == 0)
				continue;
			if ((dim->shape.mode != SAGG_J_INNER_EQUI && dim->shape.mode != SAGG_J_SEMI_EQUI) || dim->shape.on ||
				(dim->shape.mode == SAGG_J_INNER_EQUI ? dim->nrows != 1 : dim->nrows == 0))
				return false;
			continue;
		}
		if (dim->shape.kcls[0] != SSC_INT ||
			slot < 0 || slot >= u->ncols || u->cols[slot].mask > 0 ||
			u->cols[slot].member || u->cols[slot].json || u->cols[slot].month)
			return false;
		if (ext != NULL && (((ext->lookup_dims >> d) & 1) || d == ext->mapping_entity_dim))
		{
			if (dim->shape.mode != SAGG_J_INNER_EQUI || dim->shape.on ||
				(d == ext->mapping_entity_dim && !sift_agg_ldim_keys_unique(dim)))
				return false;
			for (int k = 1; k < dim->shape.nkeys; k++)
				if (p->fslot[d][k] != slot || dim->shape.kcls[k] != SSC_INT)
					return false;
			continue;
		}
		if (dim->shape.nkeys != 1)
			return false;
		if (dim->shape.mode == SAGG_J_RANGE_SMALL && !dim->shape.on)
			continue;
		if (!(dim->unique_keys || dim->shape.mode == SAGG_J_SEMI_EQUI ||
			  (dim->shape.mode == SAGG_J_INNER_EQUI && !dim->shape.on && plan_mult_invariant(plan))))
			return false;
		{
			bool		has_in = false;

			for (int k = 0; k < u->ps.npred; k++)
				if (u->ps.pred[k].col == u->cols[slot].leaf &&
					(u->ps.pred[k].op == SIFT_COLOP_IN || u->ps.pred[k].op == SIFT_COLOP_EQ) &&
					sift_f2_unnest_in_dim_keys(&u->ps.pred[k], dim))
				{
					has_in = true;
					break;
				}
			if (!has_in)
				return false;
		}
	}
	return true;
}

int
two_preagg_find_month_leaf(const UnRun *u, const SiftTwoExtPlan *ext)
{
	const SiftAggSpec *spec = u->spec;

	if (ext != NULL && ext->has_month && ext->month_shifted)
	{
		if (ext->month_date_rcol >= 0 && u->x != NULL && ext->month_date_rcol < u->x->nrcol)
			return u->cols[u->pipe->rslot[ext->month_date_rcol]].leaf;
		for (int i = 0; i < spec->nkeys; i++)
			if (spec->key[i].derive > 0)
			{
				const int	dk = spec->key[i].derive - 1;
				SiftAggPgItem it;

				sift_agg_pgexpr_item(spec, &spec->derive[dk], &it);
				for (int c = 0; c < it.nin; c++)
					if (it.col[c].src == SAGG_SRC_ATTR && it.col[c].typid == DATEOID)
						return u->cols[u->em.pgslot[dk][c]].leaf;
			}
		return -1;
	}
	for (int i = 0; i < spec->nkeys; i++)
		if (sift_agg_key_bin(spec, i) != NULL)
			return u->cols[u->pipe->key_slot[i]].leaf;
	return -1;
}

static int
add_jexpr_attr(TwoPreaggCtx *ctx, int raw_leaf, Oid typid)
{
	TwoSpineState *sp = &ctx->sp;
	const bool	is_str = sift_agg_class(typid) == SAGG_C_TEXT;

	for (int i = 0; i < sp->njattr; i++)
		if (sp->jattr[i].raw_leaf == raw_leaf && sp->jattr[i].is_str == is_str)
			return i;
	if (sp->njattr >= lengthof(sp->jattr))
		return -1;
	sp->jattr[sp->njattr] = (TwoReqAttr) {.raw_leaf = raw_leaf,.is_str = is_str,.typid = typid};
	return sp->njattr++;
}

static bool
bind_two_jexpr_in(TwoPreaggCtx *ctx, TwoJExpr *je, int c, const SiftAggCol *rc, int attr_slot, SiftAggPgIn *pin)
{
	if (rc->derive == 0 && rc->src == SAGG_SRC_DIM && ((ctx->ext->lookup_dims >> rc->dim) & 1))
	{
		je->in_dim[c] = rc->dim;
		je->in_idx[c] = rc->slot;
	}
	else if (sift_agg_cells_attr_input_ok(rc))
	{
		const UnRun *u = ctx->u;
		const int	ai = attr_slot >= 0 && attr_slot < u->ncols ? add_jexpr_attr(ctx, u->cols[attr_slot].leaf, rc->typid) : -1;

		if (ai < 0)
			return false;
		je->in_dim[c] = -1;
		je->in_idx[c] = ai;
	}
	else
		return false;
	je->in_typid[c] = rc->typid;
	*pin = (SiftAggPgIn) {.typid = rc->typid,.scale = rc->scale};
	return true;
}

static int
init_one_two_jexpr(TwoPreaggCtx *ctx, const SiftTwoKeyPlan *kp)
{
	TwoSpineState *sp = &ctx->sp;
	const SiftAggSpec *ispec = ctx->inner_spec;
	const UnRun *u = ctx->u;
	PlanState  *ps = ispec->exec != NULL ? ispec->exec->ps : NULL;
	const bool	is_jexpr = kp->kind == STWO_KEY_JEXPR;
	TwoJExpr   *je;
	SiftAggPgIn pin[SIFT_AGG_MAX_COLS];

	for (int j = 0; j < sp->njexpr; j++)
		if (sp->jexpr[j].is_jexpr == is_jexpr && sp->jexpr[j].idx == kp->idx)
			return j;
	if (sp->njexpr >= SIFT_AGG_MAX_KEYS)
		return -1;
	je = &sp->jexpr[sp->njexpr];
	je->is_jexpr = is_jexpr;
	je->idx = kp->idx;
	if (is_jexpr)
	{
		const SiftAggExt *x = ispec->ext;
		const Expr *expr = (const Expr *) list_nth(x->jexpr, kp->idx);
		const bool	need_exec = sift_agg_pgexpr_exec((const Node *) expr);
		List	   *vars = NIL;

		if ((need_exec && (ps == NULL || ctx->ext->jexpr_cache == NULL)) ||
			!sift_agg_pgexpr_vars(expr, SIFT_AGG_PGX_RELID, 0, &vars) || vars == NIL)
			return -1;
		je->nin = list_length(vars);
		for (int c = 0; c < je->nin; c++)
		{
			const int	ridx = ((const Var *) list_nth(vars, c))->varattno - 1;

			if (!bind_two_jexpr_in(ctx, je, c, &x->rcol[ridx], u->pipe->rslot[ridx], &pin[c]))
			{
				list_free(vars);
				return -1;
			}
		}
		if (need_exec)
		{
			if (ctx->ext->jexpr_cache[kp->idx] == NULL)
			{
				MemoryContext ex_cx = ps->state->es_query_cxt;
				MemoryContext old = MemoryContextSwitchTo(ex_cx);
				SiftAggPgExpr *cached;

				cached = sift_agg_pgexpr_open(ex_cx, ps,
											  sift_agg_pgexpr_renumber(expr, SIFT_AGG_PGX_RELID, 0, vars),
											  je->nin, pin);
				cached->restype = getBaseType(exprType((const Node *) expr));
				MemoryContextSwitchTo(old);
				ctx->ext->jexpr_cache[kp->idx] = cached;
			}
			else
				sift_agg_pgexpr_reset_cache(ctx->ext->jexpr_cache[kp->idx]);
			je->pg = ctx->ext->jexpr_cache[kp->idx];
			je->pg_owned = false;
		}
		else
		{
			je->pg = sift_agg_pgexpr_open(CurrentMemoryContext, NULL,
										  sift_agg_pgexpr_renumber(expr, SIFT_AGG_PGX_RELID, 0, vars),
										  je->nin, pin);
			je->pg->restype = getBaseType(exprType((const Node *) expr));
			je->pg_owned = true;
		}
		list_free(vars);
	}
	else
	{
		SiftAggPgItem it;

		sift_agg_pgexpr_item(ispec, &ispec->derive[kp->idx], &it);
		if (sift_agg_pgexpr_exec((const Node *) it.expr) &&
			(ps == NULL || ispec->exec->item[ispec->derive[kp->idx].aux] == NULL))
			return -1;
		je->nin = it.nin;
		for (int c = 0; c < je->nin; c++)
			if (!bind_two_jexpr_in(ctx, je, c, &it.col[c], u->em.pgslot[kp->idx][c], &pin[c]))
				return -1;
		je->pg = sift_agg_pgexpr_of(CurrentMemoryContext, ispec, &ispec->derive[kp->idx], &it, pin);
		je->pg_owned = !(ispec->exec != NULL && ispec->exec->item[ispec->derive[kp->idx].aux] != NULL);
		if (!je->pg_owned)
			sift_agg_pgexpr_reset_cache(je->pg);
	}
	return sp->njexpr++;
}

bool
two_preagg_spine_init(TwoPreaggCtx *ctx)
{
	const SiftTwoExtPlan *ext = ctx->ext;
	const UnRun *u = ctx->u;

	for (int i = 0; i < SIFT_AGG_MAX_KEYS; i++)
		ctx->sp.key_jexpr[i] = -1;
	for (int s = 0; s < SIFT_STAR_MAX_KEYS; s++)
		ctx->sp.spine_jexpr[s] = -1;
	if (ext == NULL || (ext->elem_notnull_cols == 0 && ext->mapped_elem_quals == NIL))
		ctx->eev = u->eev;
	else
	{
		const int	nn_ecol = ext->elem_notnull_cols ? pg_rightmost_one_pos64(ext->elem_notnull_cols) : -1;
		List	   *kept = NIL;

		foreach_ptr(Node, q, ctx->inner_spec->ext->elem_where)
			if (!sift_f2_unnest_nn_elem(q, nn_ecol))
				kept = lappend(kept, q);
		kept = list_concat_copy(kept, ext->mapped_elem_quals);
		ctx->eev = kept != NIL ? sift_agg_elem_eval_open(CurrentMemoryContext, kept) : NULL;
	}
	ctx->eev_cols = ctx->eev != NULL ? sift_agg_elem_eval_cols(ctx->eev) : 0;
	if (ext == NULL)
		return true;
	ctx->sp.hash = ext->spine_hash;
	if (ctx->sp.hash != NULL)
	{
		ctx->sp.probe_slot = MakeSingleTupleTableSlot(ext->arm_desc, &TTSOpsVirtual);
		ctx->sp.spine_cx = CreateStandaloneExprContext();
		ctx->sp.batch_cx = sift_mem_allocset_create(CurrentMemoryContext, "sift two preagg spine batch");
		for (int i = 0; i < ctx->outer_spec->nkeys; i++)
			if (ext->keys[i].kind == STWO_KEY_SPINE)
				ctx->sp.spine_expr[i] = ExecInitExpr((Expr *) list_nth((List *) ext->outer_inputs, ext->keys[i].idx), NULL);
	}
	for (uint32 m = ext->lookup_dims; m != 0; m &= m - 1)
	{
		const int	d = pg_rightmost_one_pos32(m);

		ctx->sp.lookup_leaf[d] = u->pipe->dim[d]->shape.nkeys > 0
			? u->cols[u->pipe->fslot[d][0]].leaf : -1;
		if (u->pipe->dim[d]->shape.nkeys > 0 && !u->pipe->dim[d]->unique_keys)
			ctx->sp.lookup_expand |= UINT32_C(1) << d;
	}
	if (ctx->sp.hash != NULL && !sift_two_hash_spilled(ctx->sp.hash) && !sift_two_hash_has_match(ctx->sp.hash) &&
		ext->n_spine_keys > 0 && ext->n_spine_keys <= SIFT_STAR_MAX_KEYS)
	{
		bool		cache_ok = true;

		for (int s = 0; s < ext->n_spine_keys; s++)
		{
			const SiftTwoKeyPlan *kp = &ext->spine_keys[s];
			const int	att = kp->attno;

			if (kp->kind == STWO_KEY_RDIM_PAY ||
				(kp->kind == STWO_KEY_SHIFTED_MONTH && ext->month_iv_pay >= 0) ||
				(kp->kind == STWO_KEY_DIM && ((ctx->sp.lookup_expand >> kp->dim) & 1)))
				ctx->sp.spine_depends_expand = true;
			if (att < 1 || kp->kind == STWO_KEY_JEXPR || kp->kind == STWO_KEY_DERIVE || kp->kind == STWO_KEY_CONST)
				cache_ok = false;
			else
			{
				const Oid	typid = TupleDescAttr(ext->arm_desc, att - 1)->atttypid;
				const uint8 vt = kp->kind == STWO_KEY_MONTH || kp->kind == STWO_KEY_SHIFTED_MONTH ? SVEC_I32
					: kp->kind == STWO_KEY_ELEM ? ctx->ev[kp->idx].type
					: kp->kind == STWO_KEY_RDIM_PAY ? sift_agg_preagg_star_vec_type(u->pipe->dim[ctx->range_dim], kp->idx)
					: sift_agg_vec_type_of(typid);

				ctx->sp.spine_key_type[s] = vt;
				if (vt != SVEC_I32 && vt != SVEC_I64 && vt != SVEC_BOOL && vt != SVEC_STRVIEW)
					cache_ok = false;
			}
		}
		if (cache_ok)
		{
			ctx->sp.spine_cache_ok = true;
			ctx->sp.probe_cache_cx = sift_mem_allocset_create(CurrentMemoryContext, "sift two preagg spine cache");
			ctx->sp.probe_cache = MemoryContextAllocAligned(ctx->sp.probe_cache_cx, 256 * sizeof(TwoSpineProbeEntry), _Alignof(TwoSpineProbeEntry), MCXT_ALLOC_ZERO);
		}
	}
	if (ext->mapping_entity_dim >= 0)
	{
		const int ed = ext->mapping_entity_dim;

		ctx->sp.entity_star = u->pipe->dim[ed];
		ctx->sp.entity_raw_leaf = u->pipe->dim[ed]->shape.nkeys > 0
			? u->cols[u->pipe->fslot[ed][0]].leaf : -1;
	}
	for (int i = 0; i < ctx->outer_spec->nkeys; i++)
		if (ext->keys[i].kind == STWO_KEY_ATTR)
			ctx->sp.attr_raw_leaf[i] = u->cols[u->pipe->key_slot[ext->keys[i].idx]].leaf;
		else if (ext->keys[i].kind == STWO_KEY_JEXPR || ext->keys[i].kind == STWO_KEY_DERIVE)
		{
			if ((ctx->sp.key_jexpr[i] = init_one_two_jexpr(ctx, &ext->keys[i])) < 0)
				return false;
		}
	for (int s = 0; s < ext->n_spine_keys; s++)
		if (ext->spine_keys[s].kind == STWO_KEY_ATTR)
			ctx->sp.spine_attr_raw_leaf[s] = u->cols[u->pipe->key_slot[ext->spine_keys[s].idx]].leaf;
		else if (ext->spine_keys[s].kind == STWO_KEY_JEXPR || ext->spine_keys[s].kind == STWO_KEY_DERIVE)
		{
			if ((ctx->sp.spine_jexpr[s] = init_one_two_jexpr(ctx, &ext->spine_keys[s])) < 0)
				return false;
		}
	if ((ctx->sp.njexpr > 0 || ext->nconsts > 0) && ctx->sp.batch_cx == NULL)
		ctx->sp.batch_cx = sift_mem_allocset_create(CurrentMemoryContext, "sift two preagg spine batch");
	if (ext->filter_ecol >= 0)
	{
		for (int j = 0; j < ctx->outer_spec->naggs; j++)
		{
			SiftClause	cl;

			if (ext->agg_fclause[j] <= 0)
				continue;
			if (!sift_agg_clause_bind(CurrentMemoryContext,
									  list_nth(ctx->inner_spec->filter, ext->agg_fclause[j] - 1),
									  ctx->inner_spec, &cl) || cl.npred != 1)
				return false;
			ctx->sp.filter_is_str[j] = cl.pred[0].kind == SPK_STR;
			if (ctx->sp.filter_is_str[j])
			{
				ctx->sp.filter_str[j] = (const char *) cl.pred[0].s.bytes;
				ctx->sp.filter_len[j] = cl.pred[0].s.len;
			}
			else
				ctx->sp.filter_int[j] = cl.pred[0].i;
		}
	}
	return true;
}

void
two_preagg_spine_close(TwoPreaggCtx *ctx)
{
	for (int j = 0; j < ctx->sp.njexpr; j++)
	{
		TwoJExpr   *je = &ctx->sp.jexpr[j];

		if (je->pg_owned && je->pg != NULL)
		{
			if (je->pg->slot != NULL)
				ExecDropSingleTupleTableSlot(je->pg->slot);
			if (je->pg->econtext != NULL)
				FreeExprContext(je->pg->econtext, true);
		}
	}
	if (ctx->sp.probe_slot != NULL)
		ExecDropSingleTupleTableSlot(ctx->sp.probe_slot);
	if (ctx->sp.spine_cx != NULL)
		FreeExprContext(ctx->sp.spine_cx, true);
	if (ctx->sp.batch_cx != NULL)
		MemoryContextDelete(ctx->sp.batch_cx);
	if (ctx->sp.probe_cache_cx != NULL)
		MemoryContextDelete(ctx->sp.probe_cache_cx);
}

void
sift_two_put_int(SiftVec *v, uint32 n, int64 x)
{
	if (v->type == SVEC_I32)
		((int32 *) v->data)[n] = (int32) x;
	else if (v->type == SVEC_BOOL)
		((uint8 *) v->data)[n] = x != 0;
	else
		((int64 *) v->data)[n] = x;
	v->valid[n >> 6] |= UINT64CONST(1) << (n & 63);
}

void
two_preagg_put_attr_val(const SiftF2GranOffer *o, const TwoPartBind *pb, const SiftPreaggGroupHdr *grp,
						int dim, int zleaf, const SiftZone *zones, SiftVec *v, uint32 n)
{
	if (dim >= 0)
	{
		if ((grp->dim_null_mask >> dim) & 1)
			return;
		if (v->type == SVEC_STRVIEW)
		{
			sift_agg_preagg_dict_str_vec(v, &pb->dict[dim], grp->keys[dim], n);
			v->valid[n >> 6] |= UINT64CONST(1) << (n & 63);
		}
		else
			sift_two_put_int(v, n, grp->keys[dim]);
	}
	else if (zleaf >= 0 && zones[o->g].nnull != o->gd->nrows)
		sift_two_put_int(v, n, zones[o->g].min);
}

void
sift_two_put_payload(const SiftStarDim *dim, uint32 row1, int pay, SiftVec *v, uint32 n)
{
	uint64		val = 0,
				nn[SIFT_VEC_WORDS];

	if (row1 == 0)
		return;
	if (v->type == SVEC_STRVIEW)
	{
		SiftStrView sv = {0};

		sift_star_gather_str(dim, pay, &row1, 1, &sv, nn);
		if (!(nn[0] & 1))
			return;
		((SiftStrView *) v->data)[n] = sv;
		v->valid[n >> 6] |= UINT64CONST(1) << (n & 63);
	}
	else
	{
		sift_star_gather_bits(dim, pay, &row1, 1, &val, nn);
		if (!(nn[0] & 1))
			return;
		if (v->type == SVEC_F64)
		{
			memcpy(&((double *) v->data)[n], &val, sizeof(double));
			v->valid[n >> 6] |= UINT64CONST(1) << (n & 63);
		}
		else if (v->type == SVEC_DATUM && dim->shape.pcls[pay] == SSC_STR)
		{
			sift_star_gather_datum(dim, pay, &row1, 1, &val, nn);
			if (!(nn[0] & 1))
				return;
			((Datum *) v->data)[n] = (Datum) (uintptr_t) val;
			v->valid[n >> 6] |= UINT64CONST(1) << (n & 63);
		}
		else
			sift_two_put_int(v, n, (int64) val);
	}
}

bool
two_preagg_bind_jexpr_part(TwoPreaggCtx *ctx, const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd,
						   TwoPartBind *pb, int *score_io)
{
	const TwoSpineState *sp = &ctx->sp;

	for (int i = 0; i < sp->njattr; i++)
	{
		const int	raw = sp->jattr[i].raw_leaf;
		const int	phys = sift_f2_offer_leaf(o, raw);
		const bool	is_str = sp->jattr[i].is_str;
		const int	d = sift_agg_preagg_find_dim_kind(cd, phys, is_str ? SIFT_PDIM_DICT32 : SIFT_PDIM_INT64);

		pb->jattr_dim[i] = -1;
		pb->jattr_zleaf[i] = -1;
		if (d >= 0)
			pb->jattr_dim[i] = d;
		else if (!is_str && sift_agg_preagg_zone_const_part_ok(o, raw, phys))
		{
			pb->jattr_zleaf[i] = phys;
			*score_io += 50;
		}
		else
			return false;
	}
	return true;
}

bool
two_preagg_verify_jexpr_gran(TwoPreaggCtx *ctx, const SiftF2GranOffer *o)
{
	TwoPartBind *pb = &ctx->pb;
	const TwoSpineState *sp = &ctx->sp;

	for (int i = 0; i < sp->njattr; i++)
	{
		const int	phys = pb->jattr_zleaf[i];
		const SiftZone *z;

		if (phys < 0)
			continue;
		if (o->gd == NULL)
			return false;
		if (sift_f2_exc_has(pb->pbind.exc, pb->pbind.nexc, o->g, phys))
			return false;
		if (!pb->jattr_zones_done[i])
		{
			pb->jattr_zones[i] = sift_agg_preagg_read_zones(o, ctx->pcx, phys);
			pb->jattr_zones_done[i] = true;
		}
		if (pb->jattr_zones[i] == NULL)
			return false;
		z = &pb->jattr_zones[i][o->g];
		if (z->nnull != o->gd->nrows && (z->nnull != 0 || !sift_zone_has_int_range(z) || z->min != z->max))
			return false;
	}
	return true;
}

static Datum
eval_two_jexpr(TwoPreaggCtx *ctx, const SiftF2GranOffer *o, const SiftPreaggGroupHdr *grp,
			   int jidx, bool *isnull)
{
	const TwoJExpr *je = &ctx->sp.jexpr[jidx];
	SiftVec		in_v[SIFT_AGG_MAX_COLS];
	const SiftVec *in_p[SIFT_AGG_MAX_COLS];
	uint64		valid[SIFT_AGG_MAX_COLS][1];
	uint64		buf[SIFT_AGG_MAX_COLS][2];
	Datum		res;

	for (int c = 0; c < je->nin; c++)
	{
		valid[c][0] = 0;
		buf[c][0] = buf[c][1] = 0;
		in_v[c] = (SiftVec) {.data = buf[c],.valid = valid[c],.len = 1,.dense = true,
			.type = sift_agg_vec_type_of(je->in_typid[c])};
		if (je->in_dim[c] < 0)
		{
			const int	a = je->in_idx[c];

			two_preagg_put_attr_val(o, &ctx->pb, grp, ctx->pb.jattr_dim[a], ctx->pb.jattr_zleaf[a],
									ctx->pb.jattr_zones[a], &in_v[c], 0);
		}
		else
			sift_two_put_payload(ctx->u->pipe->dim[je->in_dim[c]], ctx->lookup_row[je->in_dim[c]], je->in_idx[c], &in_v[c], 0);
		in_p[c] = &in_v[c];
	}
	sift_agg_pgexpr_eval_one(je->pg, in_p, 0);
	*isnull = je->pg->isnull[0];
	res = *isnull ? (Datum) 0 :
		datumCopy(je->pg->vals[0], je->pg->eval_byval, je->pg->eval_typlen);
	if (je->pg->result_cx != NULL)
		MemoryContextReset(je->pg->result_cx);
	return res;
}

void
two_preagg_put_month_key(const TwoPreaggCtx *ctx, const SiftPreaggGroupHdr *grp, SiftVec *v, uint32 n)
{
	const SiftMonthUnit unit = ctx->ext != NULL ? ctx->ext->month_unit : SIFT_MUNIT_MONTH;
	int32		month;

	if (ctx->ext == NULL || (!ctx->ext->month_shifted && unit == SIFT_MUNIT_MONTH))
	{
		sift_agg_preagg_month_vec_put(v->data, v->valid, v->type == SVEC_I32,
									  &ctx->pb.pp->cube[ctx->pb.cube], &ctx->pb.eb,
									  ctx->has_const_month, ctx->const_month, grp, n);
		return;
	}

	if (ctx->has_const_month)
		month = sift_pag_date_month(ctx->const_month);
	else if ((grp->dim_null_mask >> ctx->pb.eb.month_key_dim) & 1)
		return;
	else
		month = sift_agg_preagg_cell_month(&ctx->pb.pp->cube[ctx->pb.cube], grp, ctx->pb.eb.month_key_dim);
	month = two_preagg_month_unit_id(month, unit);
	if (ctx->ext != NULL && ctx->ext->month_shifted)
	{
		const Interval *iv = &ctx->ext->month_const_iv;

		if (ctx->ext->month_iv_pay >= 0)
		{
			bool		isnull;

			iv = two_preagg_rdim_interval_at(ctx->u->pipe->dim[ctx->range_dim], ctx->ext->month_iv_pay,
											 ctx->period_row, &isnull);
			if (isnull)
				return;
		}
		month += iv->month;
	}
	((int32 *) v->data)[n] = sift_pag_month_first_day(month);
	v->valid[n >> 6] |= UINT64CONST(1) << (n & 63);
}

void
two_preagg_const_keys(TwoPreaggCtx *ctx)
{
	for (int i = 0; ctx->ext != NULL && i < ctx->outer_spec->nkeys; i++)
	{
		const SiftTwoKeyPlan *kp = &ctx->ext->keys[i];

		if (kp->kind == STWO_KEY_CONST)
		{
			const Const *c = ctx->ext->consts[kp->idx];
			uint64		valid = 0;
			SiftVec		key = *ctx->keyvec[i];

			if (c->constisnull)
				continue;
			key.data = &ctx->sp.const_key[i];
			key.valid = &valid;
			sift_agg_vec_put_datum(&key, 0, ctx->outer_spec->key[i].typid, c->constvalue);
			ctx->sp.const_valid |= UINT32_C(1) << i;
		}
	}
}

void
two_preagg_put_ext_keys(TwoPreaggCtx *ctx, const SiftF2GranOffer *o, const SiftPreaggGroupHdr *grp,
						TupleTableSlot *sp_slot, uint32 n, uint32 staged)
{
	const SiftTwoExtPlan *ext = ctx->ext;

	for (int i = 0; i < ctx->outer_spec->nkeys; i++)
	{
		const SiftTwoKeyPlan *kp = &ext->keys[i];
		SiftVec    *v = ctx->keyvec[i];

		if ((staged >> i) & 1)
			continue;
		switch (kp->kind)
		{
			case STWO_KEY_SPINE:
				if (sp_slot != NULL)
				{
					MemoryContext old = MemoryContextSwitchTo(ctx->sp.batch_cx);
					bool		isnull = false;
					Datum		d;

					ctx->sp.spine_cx->ecxt_outertuple = sp_slot;
					d = ExecEvalExpr(ctx->sp.spine_expr[i], ctx->sp.spine_cx, &isnull);
					if (!isnull)
						sift_agg_vec_put_datum(v, n, ctx->outer_spec->key[i].typid, d);
					ResetExprContext(ctx->sp.spine_cx);
					MemoryContextSwitchTo(old);
				}
				break;
			case STWO_KEY_CONST:
				if ((ctx->sp.const_valid >> i) & 1)
				{
					const Size width = sift_vec_cell_size(v->type);

					memcpy((char *) v->data + n * width, &ctx->sp.const_key[i], width);
					v->valid[n >> 6] |= UINT64CONST(1) << (n & 63);
				}
				break;
			case STWO_KEY_MONTH:
			case STWO_KEY_SHIFTED_MONTH:
				two_preagg_put_month_key(ctx, grp, v, n);
				break;
			case STWO_KEY_ATTR:
				two_preagg_put_attr_val(o, &ctx->pb, grp, ctx->pb.attr_dim[i], ctx->pb.attr_zleaf[i],
										ctx->pb.attr_zones[i], v, n);
				break;
			case STWO_KEY_DIM:
				sift_two_put_payload(ctx->u->pipe->dim[kp->dim], ctx->lookup_row[kp->dim], kp->pay, v, n);
				break;
			case STWO_KEY_JEXPR:
			case STWO_KEY_DERIVE:
				{
					MemoryContext old = MemoryContextSwitchTo(ctx->sp.batch_cx);
					bool		isnull = false;
					Datum		d = eval_two_jexpr(ctx, o, grp, ctx->sp.key_jexpr[i], &isnull);

					if (!isnull)
						sift_agg_vec_put_datum(v, n, ctx->outer_spec->key[i].typid, d);
					MemoryContextSwitchTo(old);
				}
				break;
			case STWO_KEY_ELEM:
				if (v == &ctx->kv_buf[i])
				{
					const int	d = ctx->pb.cdim[kp->idx];

					if (d >= 0 && !((grp->dim_null_mask >> d) & 1))
						sift_two_put_int(v, n, grp->keys[d]);
				}
				break;
			default:
				break;
		}
	}
	if (ctx->has_period_row)
		sift_agg_preagg_range_set_period_row(ctx->u->pipe->dim[ctx->range_dim], ctx->period_row,
											 ctx->rpay, ctx->outer_spec->nkeys, ctx->rvec, ctx->rvalid, n);
}

static void
put_slot_datum_from_vec(TupleTableSlot *slot, int attno, Oid typid, const SiftVec *v, uint32 pos)
{
	const int	idx = attno - 1;

	if (!((v->valid[pos >> 6] >> (pos & 63)) & 1))
	{
		slot->tts_values[idx] = (Datum) 0;
		slot->tts_isnull[idx] = true;
		return;
	}
	slot->tts_isnull[idx] = false;
	if (v->type == SVEC_STRVIEW)
	{
		const SiftStrView sv = ((const SiftStrView *) v->data)[pos];

		slot->tts_values[idx] = PointerGetDatum(cstring_to_text_with_len(sift_vstr_bytes(&sv), sv.len));
	}
	else if (v->type == SVEC_I32)
		slot->tts_values[idx] = typid == INT2OID ? Int16GetDatum((int16) ((const int32 *) v->data)[pos])
			: typid == DATEOID ? DateADTGetDatum((DateADT) ((const int32 *) v->data)[pos])
			: Int32GetDatum(((const int32 *) v->data)[pos]);
	else if (v->type == SVEC_BOOL)
		slot->tts_values[idx] = BoolGetDatum(((const uint8 *) v->data)[pos] != 0);
	else if (v->type == SVEC_F64)
		slot->tts_values[idx] = typid == FLOAT4OID ? sift_f4_datum(((const double *) v->data)[pos])
			: Float8GetDatum(((const double *) v->data)[pos]);
	else if (v->type == SVEC_DATUM)
		slot->tts_values[idx] = ((const Datum *) v->data)[pos];
	else
		slot->tts_values[idx] = Int64GetDatum(((const int64 *) v->data)[pos]);
}

static bool
extract_spine_key(const TwoPreaggCtx *ctx, const SiftF2GranOffer *o, const SiftPreaggGroupHdr *grp,
				  int s, uint8 vtype, TwoKeyValue *val, uint64 *ok)
{
	const SiftTwoKeyPlan *kp = &ctx->ext->spine_keys[s];
	SiftVec		tmp = {.data = val,.valid = ok,.dense = true,.type = vtype};

	*ok = 0;
	switch (kp->kind)
	{
		case STWO_KEY_RDIM_PAY:
			{
				const SiftStarDim *rdim = ctx->u->pipe->dim[ctx->range_dim];
				const uint32 dr = ctx->period_row + 1;
				uint64		nn[SIFT_VEC_WORDS];

				if (vtype == SVEC_STRVIEW)
					sift_star_gather_str(rdim, kp->idx, &dr, 1, &val->str, nn);
				else
					sift_star_gather_bits(rdim, kp->idx, &dr, 1, val->words, nn);
				*ok = nn[0] & 1;
				return true;
			}
		case STWO_KEY_MONTH:
		case STWO_KEY_SHIFTED_MONTH:
			two_preagg_put_month_key(ctx, grp, &tmp, 0);
			return true;
		case STWO_KEY_ATTR:
			two_preagg_put_attr_val(o, &ctx->pb, grp, ctx->pb.spine_attr_dim[s], ctx->pb.spine_attr_zleaf[s],
									ctx->pb.spine_attr_zones[s], &tmp, 0);
			return true;
		case STWO_KEY_DIM:
			sift_two_put_payload(ctx->u->pipe->dim[kp->dim], ctx->lookup_row[kp->dim], kp->pay, &tmp, 0);
			return true;
		case STWO_KEY_ELEM:
			{
				const int	d = ctx->pb.cdim[kp->idx];

				if (d >= 0 && !((grp->dim_null_mask >> d) & 1))
				{
					if (vtype == SVEC_STRVIEW)
						sift_agg_preagg_dict_str_vec(&tmp, &ctx->pb.dict[d], grp->keys[d], 0);
					else if (vtype == SVEC_I32)
						((int32 *) val->words)[0] = (int32) grp->keys[d];
					else if (vtype == SVEC_BOOL)
						((uint8 *) val->words)[0] = grp->keys[d] != 0;
					else
						val->words[0] = (uint64) grp->keys[d];
					*ok = 1;
				}
				return true;
			}
		default:
			return false;
	}
}

void
two_preagg_probe_spine(const TwoPreaggCtx *ctx, const SiftF2GranOffer *o, const SiftPreaggGroupHdr *grp)
{
	TupleTableSlot *slot = ctx->sp.probe_slot;
	const SiftTwoExtPlan *ext = ctx->ext;
	MemoryContext old = MemoryContextSwitchTo(ctx->sp.spine_cx->ecxt_per_tuple_memory);

	ExecClearTuple(slot);
	memset(slot->tts_isnull, true, slot->tts_tupleDescriptor->natts * sizeof(bool));
	memset(slot->tts_values, 0, slot->tts_tupleDescriptor->natts * sizeof(Datum));
	for (int s = 0; s < ext->n_spine_keys; s++)
	{
		const SiftTwoKeyPlan *kp = &ext->spine_keys[s];
		const int	att = kp->attno;
		Oid			typid;
		uint64		valid[1] = {0};
		TwoKeyValue val = {0};
		SiftVec		tmp = {.data = &val,.valid = valid,.dense = true};

		if (att < 1)
			continue;
		typid = TupleDescAttr(slot->tts_tupleDescriptor, att - 1)->atttypid;
		if (kp->kind == STWO_KEY_CONST)
		{
			slot->tts_isnull[att - 1] = ext->consts[kp->idx]->constisnull;
			slot->tts_values[att - 1] = ext->consts[kp->idx]->constisnull ? (Datum) 0
				: datumCopy(ext->consts[kp->idx]->constvalue, ext->consts[kp->idx]->constbyval, ext->consts[kp->idx]->constlen);
			continue;
		}
		if (kp->kind == STWO_KEY_JEXPR || kp->kind == STWO_KEY_DERIVE)
		{
			slot->tts_values[att - 1] = eval_two_jexpr(unconstify(TwoPreaggCtx *, ctx), o, grp, ctx->sp.spine_jexpr[s],
													   &slot->tts_isnull[att - 1]);
			continue;
		}
		tmp.type = kp->kind == STWO_KEY_MONTH || kp->kind == STWO_KEY_SHIFTED_MONTH ? SVEC_I32
			: kp->kind == STWO_KEY_ELEM ? ctx->ev[kp->idx].type
			: kp->kind == STWO_KEY_RDIM_PAY ? sift_agg_preagg_star_vec_type(ctx->u->pipe->dim[ctx->range_dim], kp->idx)
			: sift_agg_vec_type_of(typid);
		if (extract_spine_key(ctx, o, grp, s, tmp.type, &val, valid))
			put_slot_datum_from_vec(slot, att, typid, &tmp, 0);
	}
	ExecStoreVirtualTuple(slot);
	sift_two_hash_probe(ctx->sp.hash, slot);
	ResetExprContext(ctx->sp.spine_cx);
	MemoryContextSwitchTo(old);
}

#define TWO_SPINE_CACHE_SLOTS 256
#define TWO_SPINE_CACHE_MAX_ROWS 8192

bool
two_preagg_probe_spine_cached(TwoPreaggCtx *ctx, const SiftF2GranOffer *o, const SiftPreaggGroupHdr *grp,
							  const int64 **rows_out, uint32 *nmatch_out)
{
	TwoSpineState *sp = &ctx->sp;
	const SiftTwoExtPlan *ext = ctx->ext;
	TwoKeyValue vals[SIFT_STAR_MAX_KEYS] = {0};
	uint32		valid = 0,
				off,
				cnt;
	uint64		h = 0;
	TwoSpineProbeEntry *e;

	if (!sp->spine_cache_ok)
		return false;
	for (int s = 0; s < ext->n_spine_keys; s++)
	{
		uint64		ok = 0;
		const uint8 vt = sp->spine_key_type[s];

		if (!extract_spine_key(ctx, o, grp, s, vt, &vals[s], &ok))
			return false;
		if (ok)
		{
			const uint64 v = vt == SVEC_I32 ? (uint64) (uint32) ((int32 *) vals[s].words)[0]
				: vt == SVEC_BOOL ? ((uint8 *) vals[s].words)[0] != 0
				: vt == SVEC_STRVIEW ? sift_hash_bytes(sift_vstr_bytes(&vals[s].str), vals[s].str.len)
				: vals[s].words[0];

			valid |= UINT32_C(1) << s;
			h = sift_fmix64(h ^ v) + (uint64) s;
		}
	}
	h = sift_fmix64(h ^ valid);
	e = &sp->probe_cache[h & (TWO_SPINE_CACHE_SLOTS - 1)];
	if (e->used && e->hash == h && e->valid == valid)
	{
		bool		eq = true;

		for (int s = 0; s < ext->n_spine_keys && eq; s++)
		{
			if (!((valid >> s) & 1))
				continue;
			if (sp->spine_key_type[s] == SVEC_I32)
				eq = ((int32 *) e->vals[s].words)[0] == ((int32 *) vals[s].words)[0];
			else if (sp->spine_key_type[s] == SVEC_BOOL)
				eq = (((uint8 *) e->vals[s].words)[0] != 0) == (((uint8 *) vals[s].words)[0] != 0);
			else if (sp->spine_key_type[s] == SVEC_STRVIEW)
				eq = e->vals[s].str.len == vals[s].str.len &&
					(vals[s].str.len == 0 || memcmp(sift_vstr_bytes(&e->vals[s].str), sift_vstr_bytes(&vals[s].str), vals[s].str.len) == 0);
			else
				eq = e->vals[s].words[0] == vals[s].words[0];
		}
		if (eq)
		{
			SIFT_PREAGG_RSTAT(spine_probe_hits);
			*rows_out = sp->probe_rows + e->off;
			*nmatch_out = e->count;
			return true;
		}
	}
	SIFT_PREAGG_RSTAT(spine_probe_misses);
	if (sp->probe_rows_n >= TWO_SPINE_CACHE_MAX_ROWS)
	{
		MemoryContextReset(sp->probe_cache_cx);
		sp->probe_cache = MemoryContextAllocAligned(sp->probe_cache_cx, TWO_SPINE_CACHE_SLOTS * sizeof(TwoSpineProbeEntry), _Alignof(TwoSpineProbeEntry), MCXT_ALLOC_ZERO);
		sp->probe_rows = NULL;
		sp->probe_rows_n = 0;
		sp->probe_rows_cap = 0;
		e = &sp->probe_cache[h & (TWO_SPINE_CACHE_SLOTS - 1)];
	}
	two_preagg_probe_spine(ctx, o, grp);
	off = sp->probe_rows_n;
	cnt = sift_two_hash_collect(sp->hash, &sp->probe_rows, &sp->probe_rows_n, &sp->probe_rows_cap, sp->probe_cache_cx);
	e->used = true;
	e->hash = h;
	e->valid = valid;
	e->off = off;
	e->count = cnt;
	for (int s = 0; s < ext->n_spine_keys; s++)
	{
		e->vals[s] = vals[s];
		if (((valid >> s) & 1) && sp->spine_key_type[s] == SVEC_STRVIEW && vals[s].str.len > 0)
		{
			char	   *copy = MemoryContextAlloc(sp->probe_cache_cx, vals[s].str.len);

			memcpy(copy, sift_vstr_bytes(&vals[s].str), vals[s].str.len);
			e->vals[s].str = sift_vstr_make(copy, vals[s].str.len);
		}
	}
	*rows_out = sp->probe_rows + off;
	*nmatch_out = cnt;
	return true;
}
