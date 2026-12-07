/*
 * col/f2/agg/two_preagg_spine.c - spine LEFT JOIN probing, outer key vector emission, and shifted-month helpers for two_preagg.
 */
/* check-memory: allow-allocs arrays follow statement keys/aggregates and small dim tables */
#include "postgres.h"

#include "catalog/pg_type_d.h"
#include "datatype/timestamp.h"
#include "executor/executor.h"
#include "port/pg_bitutils.h"
#include "utils/builtins.h"
#include "utils/date.h"
#include "utils/datum.h"
#include "utils/memutils.h"

#include "agg/datum.h"
#include "agg/filter/pg.h"
#include "agg/star/dense.h"
#include "agg/two/hash.h"
#include "agg/win/datebin.h"
#include "col/f2/agg/two_preagg_int.h"

static SiftVecType
outer_key_vec_type(Oid typid)
{
	typid = getBaseType(typid);
	if (!sift_agg_type_native(typid))
		return SVEC_DATUM;
	switch (sift_agg_class(typid))
	{
		case SAGG_C_I32:
			return SVEC_I32;
		case SAGG_C_F64:
			return SVEC_F64;
		case SAGG_C_BOOL:
			return SVEC_BOOL;
		case SAGG_C_TEXT:
			return SVEC_STRVIEW;
		default:
			return SVEC_I64;
	}
}

void
two_preagg_alloc_key_vec(TwoPreaggCtx *ctx, int i, Oid typid)
{
	const Oid	base = getBaseType(typid);
	const SiftVecType vt = outer_key_vec_type(base);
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

bool
two_preagg_shifted_month_safe(int32 d0, const Interval *iv)
{
	int64		m_lo,
				m_hi;

	if (d0 < SIFT_DATEBIN_MONTH_DAY_MIN || d0 > SIFT_DATEBIN_MONTH_DAY_MAX ||
		INTERVAL_NOT_FINITE(iv) || iv->day != 0 || iv->time != 0 ||
		iv->month < -1000000 || iv->month > 1000000)
		return false;
	m_lo = iv->month >= 0 ? (int64) iv->month * 28 : (int64) iv->month * 31;
	m_hi = iv->month >= 0 ? (int64) iv->month * 31 : (int64) iv->month * 28;
	return (int64) d0 + m_lo >= SIFT_DATEBIN_MONTH_DAY_MIN &&
		(int64) d0 + m_hi <= SIFT_DATEBIN_MONTH_DAY_MAX;
}

DateADT
two_preagg_shift_month_date(int32 d0, const Interval *iv)
{
	return DatumGetDateADT(DirectFunctionCall1(timestamp_date,
											   DirectFunctionCall2(date_pl_interval, DateADTGetDatum(d0), IntervalPGetDatum(iv))));
}

const Interval *
two_preagg_rdim_interval_at(const SiftStarDim *rdim, int pay, uint32 row, bool *isnull)
{
	const uint32 dr = row + 1;
	uint64		val = 0,
				nn[SIFT_VEC_WORDS];

	sift_star_gather_datum(rdim, pay, &dr, 1, &val, nn);
	*isnull = !(nn[0] & 1);
	return *isnull ? NULL : (const Interval *) (uintptr_t) val;
}

static bool
in_dim_keys_local(const SiftColPred *in, const SiftStarDim *dim)
{
	const SiftStarPush push = sift_star_push(dim, 0);

	if (push.kind != SSP_EXACT || push.nkeys == 0 || in->nvals == 0)
		return false;
	for (int i = 0; i < in->nvals; i++)
		if (!sift_set_meets_i64(push.keys, push.nkeys, in->vals[i].v.i, in->vals[i].v.i))
			return false;
	return true;
}

bool
two_preagg_joins_ok(const UnRun *u, const SiftTwoExtPlan *ext)
{
	const SiftAggPipe *p = u->pipe;

	if (u->x->ndims > 0 && !u->where_preds)
		return false;
	for (int d = 0; d < u->x->ndims; d++)
	{
		const SiftStarDim *dim = p->dim[d];
		const int	slot = p->fslot[d][0];

		if (dim == NULL || p->found[d] != NULL || p->nparts[d] > 1 ||
			dim->shape.nkeys != 1 || dim->shape.kcls[0] != SSC_INT ||
			slot < 0 || slot >= u->ncols || u->cols[slot].mask > 0 ||
			u->cols[slot].member || u->cols[slot].json || u->cols[slot].month)
			return false;
		if (ext != NULL && d == ext->lookup_dim)
		{
			if (dim->shape.mode != SAGG_J_INNER_EQUI || dim->shape.on)
				return false;
			continue;
		}
		if (dim->shape.mode == SAGG_J_RANGE_SMALL && !dim->shape.on)
			continue;
		if (!(dim->unique_keys || dim->shape.mode == SAGG_J_SEMI_EQUI))
			return false;
		{
			bool		has_in = false;

			for (int k = 0; k < u->ps.npred; k++)
				if (u->ps.pred[k].col == u->cols[slot].leaf && u->ps.pred[k].op == SIFT_COLOP_IN &&
					in_dim_keys_local(&u->ps.pred[k], dim))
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

static bool
lookup_pay_eq(const SiftStarDim *d, uint32 r0, uint32 r1, uint32 pay_mask)
{
	for (uint32 m = pay_mask; m != 0; m &= m - 1)
	{
		const int	c = pg_rightmost_one_pos32(m);
		const bool	n0 = sift_star_pay_null(d, c, r0),
					n1 = sift_star_pay_null(d, c, r1);

		if (n0 != n1)
			return false;
		if (n0)
			continue;
		if (d->shape.pcls[c] == SSC_STR)
		{
			const uint32 l0 = sift_star_pay_len(d, c, r0),
						l1 = sift_star_pay_len(d, c, r1);

			if (l0 != l1 || memcmp(d->arena + sift_star_pay_bits(d, c, r0),
								   d->arena + sift_star_pay_bits(d, c, r1), l0) != 0)
				return false;
		}
		else if (sift_star_pay_bits(d, c, r0) != sift_star_pay_bits(d, c, r1))
			return false;
	}
	return true;
}

static bool
lookup_payloads_distinct_ok(const SiftStarDim *dim, uint32 pay_mask)
{
	if (dim->dense || dim->unique_keys)
		return true;
	if (pay_mask == 0)
		return false;
	for (uint32 slot = 0; slot < dim->ht_cap; slot++)
	{
		uint32		rows[64];
		int			n = 0;

		if (dim->head[slot] == 0 || dim->next[dim->head[slot] - 1] == 0)
			continue;
		for (uint32 r = dim->head[slot]; r != 0; r = dim->next[r - 1])
		{
			if (n == lengthof(rows))
				return false;
			for (int i = 0; i < n; i++)
				if (lookup_pay_eq(dim, rows[i], r - 1, pay_mask))
					return false;
			rows[n++] = r - 1;
		}
	}
	return true;
}

static bool
is_nn_elem_test(const Node *q, int nn_ecol)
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
	return v->varno == INDEX_VAR && v->varattno == SIFT_AGG_ELEM_VATT + nn_ecol;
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
						return u->cols[u->pgslot[dk][c]].leaf;
			}
		return -1;
	}
	for (int i = 0; i < spec->nkeys; i++)
		if (sift_agg_key_bin(spec, i) != NULL)
			return u->cols[u->pipe->key_slot[i]].leaf;
	return -1;
}

bool
two_preagg_spine_init(TwoPreaggCtx *ctx)
{
	const SiftTwoExtPlan *ext = ctx->ext;
	const UnRun *u = ctx->u;

	if (ext == NULL || ext->elem_notnull_cols == 0)
		ctx->eev = u->eev;
	else
	{
		const int	nn_ecol = pg_rightmost_one_pos64(ext->elem_notnull_cols);
		List	   *kept = NIL;

		foreach_ptr(Node, q, ctx->inner_spec->ext->elem_where)
			if (!is_nn_elem_test(q, nn_ecol))
				kept = lappend(kept, q);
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
	if (ext->lookup_dim >= 0)
	{
		const int	ld = ext->lookup_dim;

		ctx->sp.lookup_star = u->pipe->dim[ld];
		ctx->sp.lookup_raw_leaf = u->cols[u->pipe->fslot[ld][0]].leaf;
		ctx->sp.lookup_unique_ok = lookup_payloads_distinct_ok(ctx->sp.lookup_star, ext->lookup_pay_mask);
		if (!ctx->sp.lookup_unique_ok)
			return false;
	}
	for (int i = 0; i < ctx->outer_spec->nkeys; i++)
		if (ext->keys[i].kind == STWO_KEY_ATTR)
			ctx->sp.attr_raw_leaf[i] = u->cols[u->pipe->key_slot[ext->keys[i].idx]].leaf;
	for (int s = 0; s < ext->n_spine_keys; s++)
		if (ext->spine_keys[s].kind == STWO_KEY_ATTR)
			ctx->sp.spine_attr_raw_leaf[s] = u->cols[u->pipe->key_slot[ext->spine_keys[s].idx]].leaf;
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
	if (ctx->sp.probe_slot != NULL)
		ExecDropSingleTupleTableSlot(ctx->sp.probe_slot);
	if (ctx->sp.spine_cx != NULL)
		FreeExprContext(ctx->sp.spine_cx, true);
	if (ctx->sp.batch_cx != NULL)
		MemoryContextDelete(ctx->sp.batch_cx);
}

static void
put_i_vec(SiftVec *v, uint32 n, int64 x)
{
	if (v->type == SVEC_I32)
		((int32 *) v->data)[n] = (int32) x;
	else if (v->type == SVEC_BOOL)
		((uint8 *) v->data)[n] = x != 0;
	else
		((int64 *) v->data)[n] = x;
	v->valid[n >> 6] |= UINT64CONST(1) << (n & 63);
}

static void
put_datum_to_vec(SiftVec *v, uint32 n, Oid typid, Datum d)
{
	typid = getBaseType(typid);
	if (v->type == SVEC_STRVIEW)
		sift_agg_result_put(TEXTOID, v->data, n, datumCopy(d, false, -1));
	else if (v->type == SVEC_I32)
		((int32 *) v->data)[n] = typid == INT2OID ? (int32) DatumGetInt16(d) : DatumGetInt32(d);
	else if (v->type == SVEC_F64)
		((double *) v->data)[n] = typid == FLOAT4OID ? (double) DatumGetFloat4(d) : DatumGetFloat8(d);
	else if (v->type == SVEC_BOOL)
		((uint8 *) v->data)[n] = DatumGetBool(d);
	else if (v->type == SVEC_DATUM)
		((Datum *) v->data)[n] = datumCopy(d, v->typbyval, v->typlen);
	else
		((int64 *) v->data)[n] = DatumGetInt64(d);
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
			put_i_vec(v, n, grp->keys[dim]);
	}
	else if (zleaf >= 0 && zones[o->g].nnull != o->gd->nrows)
		put_i_vec(v, n, zones[o->g].min);
}

void
two_preagg_put_lookup_pay(const SiftStarDim *dim, uint32 row1, int pay, SiftVec *v, uint32 n)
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
		else
			put_i_vec(v, n, (int64) val);
	}
}

void
two_preagg_put_month_key(const TwoPreaggCtx *ctx, const SiftPreaggGroupHdr *grp, SiftVec *v, uint32 n)
{
	int32		d0;
	bool		ok = false;

	if (ctx->has_const_month)
		d0 = ctx->const_month;
	else if ((grp->dim_null_mask >> ctx->pb.eb.month_key_dim) & 1)
		return;
	else
	{
		d0 = sift_agg_preagg_month_start_date((int32) grp->keys[ctx->pb.eb.month_key_dim], &ok);
		SIFT_INVARIANT(ok, "sift: preagg month %d is outside the verified month-date range",
					   (int) grp->keys[ctx->pb.eb.month_key_dim]);
	}
	if (ctx->ext != NULL && ctx->ext->month_shifted)
	{
		const Interval *iv;

		if (ctx->ext->month_iv_pay >= 0)
		{
			bool		isnull = false;

			iv = two_preagg_rdim_interval_at(ctx->u->pipe->dim[ctx->range_dim], ctx->ext->month_iv_pay,
											 ctx->period_row, &isnull);
			if (isnull)
				return;
		}
		else
			iv = &ctx->ext->month_const_iv;
		d0 = (int32) two_preagg_shift_month_date(d0, iv);
	}
	((int32 *) v->data)[n] = d0;
	v->valid[n >> 6] |= UINT64CONST(1) << (n & 63);
}

void
two_preagg_put_ext_keys(TwoPreaggCtx *ctx, const SiftF2GranOffer *o, const SiftPreaggGroupHdr *grp,
						TupleTableSlot *sp_slot, uint32 n)
{
	const SiftTwoExtPlan *ext = ctx->ext;

	for (int i = 0; i < ctx->outer_spec->nkeys; i++)
	{
		const SiftTwoKeyPlan *kp = &ext->keys[i];
		SiftVec    *v = ctx->keyvec[i];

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
						put_datum_to_vec(v, n, ctx->outer_spec->key[i].typid, d);
					ResetExprContext(ctx->sp.spine_cx);
					MemoryContextSwitchTo(old);
				}
				break;
			case STWO_KEY_CONST_NULL:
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
				two_preagg_put_lookup_pay(ctx->sp.lookup_star, ctx->lookup_row, kp->pay, v, n);
				break;
			case STWO_KEY_RDIM_PAY:
				if (ctx->has_period_row)
					sift_agg_preagg_range_set_period_row(ctx->u->pipe->dim[ctx->range_dim], ctx->period_row,
														 ctx->rpay, ctx->outer_spec->nkeys, ctx->rvec, ctx->rvalid, n);
				break;
			case STWO_KEY_ELEM:
				if (v == &ctx->kv_buf[i])
				{
					const int	d = ctx->pb.cdim[kp->idx];

					if (d >= 0 && !((grp->dim_null_mask >> d) & 1))
						put_i_vec(v, n, grp->keys[d]);
				}
				break;
			default:
				break;
		}
	}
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
		slot->tts_values[idx] = typid == FLOAT4OID ? Float4GetDatum((float4) ((const double *) v->data)[pos])
			: Float8GetDatum(((const double *) v->data)[pos]);
	else
		slot->tts_values[idx] = Int64GetDatum(((const int64 *) v->data)[pos]);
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
		uint64		buf[2] = {0};
		SiftVec		tmp = {.data = buf,.valid = valid,.dense = true};

		if (att < 1 || kp->kind == STWO_KEY_CONST_NULL)
			continue;
		typid = TupleDescAttr(slot->tts_tupleDescriptor, att - 1)->atttypid;
		switch (kp->kind)
		{
			case STWO_KEY_RDIM_PAY:
				{
					const SiftStarDim *rdim = ctx->u->pipe->dim[ctx->range_dim];
					const uint32 dr = ctx->period_row + 1;
					uint64		nn[SIFT_VEC_WORDS];

					tmp.type = sift_agg_preagg_star_vec_type(rdim, kp->idx);
					if (tmp.type == SVEC_STRVIEW)
						sift_star_gather_str(rdim, kp->idx, &dr, 1, (SiftStrView *) buf, nn);
					else
						sift_star_gather_bits(rdim, kp->idx, &dr, 1, buf, nn);
					if (nn[0] & 1)
						valid[0] = 1;
				}
				break;
			case STWO_KEY_MONTH:
			case STWO_KEY_SHIFTED_MONTH:
				tmp.type = SVEC_I32;
				two_preagg_put_month_key(ctx, grp, &tmp, 0);
				break;
			case STWO_KEY_ATTR:
				tmp.type = sift_agg_class(typid) == SAGG_C_TEXT ? SVEC_STRVIEW
					: sift_agg_class(typid) == SAGG_C_I32 ? SVEC_I32
					: sift_agg_class(typid) == SAGG_C_BOOL ? SVEC_BOOL : SVEC_I64;
				two_preagg_put_attr_val(o, &ctx->pb, grp, ctx->pb.spine_attr_dim[s], ctx->pb.spine_attr_zleaf[s],
										ctx->pb.spine_attr_zones[s], &tmp, 0);
				break;
			case STWO_KEY_DIM:
				tmp.type = sift_agg_class(typid) == SAGG_C_TEXT ? SVEC_STRVIEW
					: sift_agg_class(typid) == SAGG_C_I32 ? SVEC_I32
					: sift_agg_class(typid) == SAGG_C_F64 ? SVEC_F64 : SVEC_I64;
				two_preagg_put_lookup_pay(ctx->sp.lookup_star, ctx->lookup_row, kp->pay, &tmp, 0);
				break;
			case STWO_KEY_ELEM:
				{
					const int	c = kp->idx;
					const int	d = ctx->pb.cdim[c];

					tmp.type = ctx->ev[c].type;
					if (d >= 0 && !((grp->dim_null_mask >> d) & 1))
					{
						if (tmp.type == SVEC_STRVIEW)
							sift_agg_preagg_dict_str_vec(&tmp, &ctx->pb.dict[d], grp->keys[d], 0);
						else
							((int64 *) buf)[0] = grp->keys[d];
						valid[0] = 1;
					}
				}
				break;
			default:
				break;
		}
		put_slot_datum_from_vec(slot, att, typid, &tmp, 0);
	}
	ExecStoreVirtualTuple(slot);
	sift_two_hash_probe(ctx->sp.hash, slot);
	ResetExprContext(ctx->sp.spine_cx);
	MemoryContextSwitchTo(old);
}
