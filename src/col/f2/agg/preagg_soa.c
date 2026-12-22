/*
 * col/f2/agg/preagg_soa.c - PAG2 v8 column projection, zone-map read spec
 * construction, and vectorized SVEC_DICT32 SoA cell folding.
 */
#include "postgres.h"

#include <math.h>

#include "miscadmin.h"

#include "agg/gen/gen.h"
#include "agg/kern/kern.h"
#include "agg/vexpr/str.h"
#include "col/codec/codec.h"
#include "col/f2/agg/preagg_elem.h"
#include "col/f2/agg/preagg_internal.h"
#include "col/f2/pred/pred.h"
#include "col/f2/preagg/stats_test.h"

static void
tighten_bound(SiftPreaggDimBound *b, bool uns, bool set_lo, int64 lo, bool set_hi, int64 hi)
{
	if (set_lo && (!b->has_lo || (uns ? ((uint64) lo > (uint64) b->lo) : (lo > b->lo))))
	{
		b->lo = lo;
		b->has_lo = true;
	}
	if (set_hi && (!b->has_hi || (uns ? ((uint64) hi < (uint64) b->hi) : (hi < b->hi))))
	{
		b->hi = hi;
		b->has_hi = true;
	}
}

void
sift_agg_preagg_tighten_bound(SiftPreaggReadSpec *spec, int d, bool uns, bool require_nonnull,
							  bool set_lo, int64 lo, bool set_hi, int64 hi)
{
	SiftPreaggDimBound *b = &spec->dim_bound[d];

	if (require_nonnull)
	{
		spec->bound_mask |= (uint16) (1u << d);
		b->require_nonnull = true;
	}
	tighten_bound(b, uns, set_lo, lo, set_hi, hi);
}

static bool
dict_lookup_code(const SiftGranuleDict *d, const char *s, uint32 slen, uint32 *code_out)
{
	for (uint32 i = 0; i < d->n; i++)
	{
		const uint32 off = d->off[i];
		const uint32 len = d->off[i + 1] - off;

		if (len == slen && (slen == 0 || memcmp(d->bytes + off, s, slen) == 0))
		{
			*code_out = i;
			return true;
		}
	}
	return false;
}

void
sift_agg_preagg_apply_pred_bound(const SiftPreaggCubeDesc *cd, const SiftKeyDict *dicts, int d,
								 const SiftColPred *p, SiftPreaggReadSpec *spec)
{
	const SiftPreaggDimKind kind = cd->dim_kind[d];
	const bool	uns = sift_pag_dim_unsigned(kind);
	SiftPreaggDimBound *b = &spec->dim_bound[d];

	if (p->op == SIFT_COLOP_ISNULL)
	{
		spec->bound_mask |= (uint16) (1u << d);
		if (kind == SIFT_PDIM_NULLFLAG)
			tighten_bound(b, true, true, 0, true, 0);
		else
			b->require_null = true;
		return;
	}
	if (p->op == SIFT_COLOP_NOTNULL)
	{
		spec->bound_mask |= (uint16) (1u << d);
		if (kind == SIFT_PDIM_NULLFLAG)
			tighten_bound(b, true, true, 1, true, 1);
		else
			b->require_nonnull = true;
		return;
	}
	if (kind == SIFT_PDIM_INT64 ||
		(sift_preagg_trunc_stride(kind) != 0 && !sift_preagg_trunc_is_date(kind)))
	{
		switch (p->op)
		{
			case SIFT_COLOP_EQ:
				if (p->nvals < 1)
					break;
				spec->bound_mask |= (uint16) (1u << d);
				b->require_nonnull = true;
				tighten_bound(b, false, true, p->vals[0].v.i, true, p->vals[0].v.i);
				break;
			case SIFT_COLOP_GE:
				if (p->nvals < 1)
					break;
				spec->bound_mask |= (uint16) (1u << d);
				b->require_nonnull = true;
				tighten_bound(b, false, true, p->vals[0].v.i, false, 0);
				break;
			case SIFT_COLOP_GT:
				if (p->nvals < 1)
					break;
				spec->bound_mask |= (uint16) (1u << d);
				b->require_nonnull = true;
				if (p->vals[0].v.i < PG_INT64_MAX)
					tighten_bound(b, false, true, p->vals[0].v.i + 1, false, 0);
				else
					tighten_bound(b, false, true, 1, true, 0);
				break;
			case SIFT_COLOP_LE:
				if (p->nvals < 1)
					break;
				spec->bound_mask |= (uint16) (1u << d);
				b->require_nonnull = true;
				tighten_bound(b, false, false, 0, true, p->vals[0].v.i);
				break;
			case SIFT_COLOP_LT:
				if (p->nvals < 1)
					break;
				spec->bound_mask |= (uint16) (1u << d);
				b->require_nonnull = true;
				if (p->vals[0].v.i > PG_INT64_MIN)
					tighten_bound(b, false, false, 0, true, p->vals[0].v.i - 1);
				else
					tighten_bound(b, false, true, 1, true, 0);
				break;
			case SIFT_COLOP_IN:
				spec->bound_mask |= (uint16) (1u << d);
				b->require_nonnull = true;
				if (p->nvals == 0)
					tighten_bound(b, false, true, 1, true, 0);
				else
				{
					int64		lo = p->vals[0].v.i,
								hi = p->vals[0].v.i;

					for (int i = 1; i < p->nvals; i++)
					{
						if (p->vals[i].v.i < lo)
							lo = p->vals[i].v.i;
						if (p->vals[i].v.i > hi)
							hi = p->vals[i].v.i;
					}
					tighten_bound(b, false, true, lo, true, hi);
				}
				break;
			default:
				break;
		}
		return;
	}
	if (sift_preagg_trunc_is_date(kind))
	{
		int64		ts = 0;

		if (p->op == SIFT_COLOP_EQ && p->nvals >= 1 &&
			sift_calendar_date_timestamp(p->vals[0].v.i, &ts))
		{
			spec->bound_mask |= (uint16) (1u << d);
			b->require_nonnull = true;
			tighten_bound(b, false, true, ts, true, ts);
		}
		else if ((p->op == SIFT_COLOP_GE || p->op == SIFT_COLOP_GT) && p->nvals >= 1 &&
				 sift_calendar_date_timestamp(p->vals[0].v.i + (p->op == SIFT_COLOP_GT ? 1 : 0), &ts))
		{
			spec->bound_mask |= (uint16) (1u << d);
			b->require_nonnull = true;
			tighten_bound(b, false, true, ts, false, 0);
		}
		else if ((p->op == SIFT_COLOP_LE || p->op == SIFT_COLOP_LT) && p->nvals >= 1 &&
				 sift_calendar_date_timestamp(p->vals[0].v.i - (p->op == SIFT_COLOP_LT ? 1 : 0), &ts))
		{
			spec->bound_mask |= (uint16) (1u << d);
			b->require_nonnull = true;
			tighten_bound(b, false, false, 0, true, ts);
		}
		else if (p->op == SIFT_COLOP_IN)
		{
			spec->bound_mask |= (uint16) (1u << d);
			b->require_nonnull = true;
			if (p->nvals == 0)
				tighten_bound(b, false, true, 1, true, 0);
			else
			{
				int64		lo = PG_INT64_MAX,
							hi = PG_INT64_MIN;
				bool		any = false;

				for (int i = 0; i < p->nvals; i++)
					if (sift_calendar_date_timestamp(p->vals[i].v.i, &ts))
					{
						if (!any || ts < lo)
							lo = ts;
						if (!any || ts > hi)
							hi = ts;
						any = true;
					}
				if (any)
					tighten_bound(b, false, true, lo, true, hi);
				else
					tighten_bound(b, false, true, 1, true, 0);
			}
		}
		return;
	}
	if (kind == SIFT_PDIM_MONTH)
	{
		if (p->nvals >= 1 && (p->op == SIFT_COLOP_EQ || p->op == SIFT_COLOP_GE || p->op == SIFT_COLOP_GT ||
							  p->op == SIFT_COLOP_LE || p->op == SIFT_COLOP_LT))
		{
			if (p->vals[0].v.i >= SIFT_PAG_MONTH_DAY_MIN && p->vals[0].v.i <= SIFT_PAG_MONTH_DAY_MAX)
			{
				const int64 m = sift_pag_date_month((int32) p->vals[0].v.i);

				spec->bound_mask |= (uint16) (1u << d);
				b->require_nonnull = true;
				if (p->op == SIFT_COLOP_EQ)
					tighten_bound(b, false, true, m, true, m);
				else if (p->op == SIFT_COLOP_GE || p->op == SIFT_COLOP_GT)
					tighten_bound(b, false, true, m, false, 0);
				else
					tighten_bound(b, false, false, 0, true, m);
			}
		}
		return;
	}
	if (kind == SIFT_PDIM_DICT32 && dicts != NULL && dicts[d].d.n > 0)
	{
		if (p->op == SIFT_COLOP_EQ && p->nvals >= 1)
		{
			uint32		code = 0;

			spec->bound_mask |= (uint16) (1u << d);
			b->require_nonnull = true;
			if (dict_lookup_code(&dicts[d].d, p->vals[0].v.s, p->vals[0].len, &code))
				tighten_bound(b, uns, true, (int64) code, true, (int64) code);
			else
				tighten_bound(b, uns, true, 1, true, 0);
		}
		else if (p->op == SIFT_COLOP_IN)
		{
			uint32		lo = UINT32_MAX,
						hi = 0;
			bool		any = false;

			spec->bound_mask |= (uint16) (1u << d);
			b->require_nonnull = true;
			for (int i = 0; i < p->nvals; i++)
			{
				uint32		code = 0;

				if (dict_lookup_code(&dicts[d].d, p->vals[i].v.s, p->vals[i].len, &code))
				{
					if (!any || code < lo)
						lo = code;
					if (!any || code > hi)
						hi = code;
					any = true;
				}
			}
			if (any)
				tighten_bound(b, uns, true, (int64) lo, true, (int64) hi);
			else
				tighten_bound(b, uns, true, 1, true, 0);
		}
	}
}

static void
apply_qual_bounds(const SiftPreaggCubeDesc *cd, const PartBind *pb, const SiftPreaggQual *q,
				  SiftPreaggReadSpec *spec)
{
	if (q->kind == PQ_PRED)
	{
		const int	d = pb->qual_dim[q->leaf_id];

		if (d >= 0)
			sift_agg_preagg_apply_pred_bound(cd, pb->dict, d, &q->pred, spec);
	}
	else if (q->kind == PQ_AND)
	{
		for (int i = 0; i < q->nkids; i++)
			apply_qual_bounds(cd, pb, &q->kids[i], spec);
	}
}

void
sift_agg_preagg_build_read_spec(const SiftAggPreagg *pa, const PartBind *pb, const SiftF2GranOffer *o,
								bool allow_soa_only, SiftPreaggReadSpec *spec)
{
	const SiftPreaggCubeDesc *cd = &pb->pp->cube[pb->cube];
	bool		has_hll = false;

	memset(spec, 0, sizeof(*spec));
	for (int i = 0; i < pa->spec->nkeys; i++)
		if (pb->key_dim[i] >= 0)
			spec->dim_mask |= (uint16) (1u << pb->key_dim[i]);
	for (int k = 0; k < o->npreds; k++)
	{
		const int	d = pb->pred_dim[k];

		if (d >= 0 && (o->decided == NULL || !o->decided[k]))
		{
			spec->dim_mask |= (uint16) (1u << d);
			sift_agg_preagg_apply_pred_bound(cd, pb->dict, d, &o->preds[k], spec);
		}
	}
	for (int k = 0; k < pb->nqual_leaves; k++)
		if (pb->qual_dim[k] >= 0)
			spec->dim_mask |= (uint16) (1u << pb->qual_dim[k]);
	for (int k = 0; k < pb->nquals; k++)
		apply_qual_bounds(cd, pb, &pb->quals[k], spec);
	if (pa->fc != NULL && pb->fcol_dim != NULL)
		for (int k = 0; k < pa->spec->nfcols; k++)
			if (pb->fcol_dim[k] >= 0)
				spec->dim_mask |= (uint16) (1u << pb->fcol_dim[k]);
	if (pb->scope.scope_dim >= 0)
		spec->dim_mask |= (uint16) (1u << pb->scope.scope_dim);
	if (pb->map_dim >= 0)
	{
		spec->dim_mask |= (uint16) (1u << pb->map_dim);
		spec->need_bins = true;
	}
	if (pa->spec->ext != NULL)
		for (int d = 0; d < pa->spec->ext->ndims; d++)
			for (int k = 0; k < pa->spec->ext->dim[d].nkeys; k++)
				if (pb->star_key_dim[d][k] >= 0)
					spec->dim_mask |= (uint16) (1u << pb->star_key_dim[d][k]);
	for (int j = 0; j < pa->spec->naggs; j++)
	{
		switch (pb->agg[j].src)
		{
			case ASRC_MEAS:
				spec->meas_mask |= (uint16) (1u << pb->agg[j].idx);
				break;
			case ASRC_DIM:
			case ASRC_DIM_DIST:
				spec->dim_mask |= (uint16) (1u << pb->agg[j].idx);
				break;
			case ASRC_DIST:
				spec->dist_mask |= (UINT64_C(1) << pb->agg[j].idx);
				break;
			case ASRC_HLL:
				spec->sketch_mask |= (uint16) (1u << pb->agg[j].idx);
				has_hll = true;
				break;
			default:
				break;
		}
	}
	spec->soa_only = allow_soa_only && pb->pp->wire_layout == SIFT_PAG_WIRE_SOA &&
		pb->map_dim < 0 && pa->spec->ext == NULL && !pb->has_dist &&
		pa->spec->scope_weights == NULL && pa->fc == NULL && !has_hll;
}

static bool
soa_float_sum_lost(const SiftAggCall *a, const SiftPreaggMeasure *pm)
{
	return (a->kind == SAGG_SUM || a->kind == SAGG_AVG) && sift_agg_class(a->arg.typid) == SAGG_C_F64 &&
		pm->count_nonnull > 0 && !(pm->flags & (SIFT_PM_HAS_NAN | SIFT_PM_HAS_PINF | SIFT_PM_HAS_NINF)) &&
		!(isfinite(pm->u.f.sum_hi) && isfinite(pm->u.f.sum_lo));
}

static bool
soa_cell_acc(const PartBind *pb, const SiftAggSpec *spec, const SiftPreaggCubeDesc *cd,
			 const SiftPreaggSoaGran *soa, uint32 r, AggAcc *out)
{
	const uint16 nm = soa->dim_null_mask != NULL ? soa->dim_null_mask[r] : 0;

	for (int j = 0; j < spec->naggs; j++)
	{
		const AggBind *b = &pb->agg[j];

		out[j] = (AggAcc) {0};
		switch (b->src)
		{
			case ASRC_ROWS:
				out[j].n = soa->row_count[r];
				break;
			case ASRC_DIM:
				{
					const int64 kv = sift_preagg_dict_dim(cd->dim_kind[b->idx]) ?
						(int64) soa->dim_u32[b->idx][r] : soa->dim_i64[b->idx][r];
					const bool	nonnull = cd->dim_kind[b->idx] == SIFT_PDIM_NULLFLAG ?
						kv != 0 : !((nm >> b->idx) & 1u);
					const SiftAggKind ak = spec->agg[j].kind;

					out[j].n = nonnull ? soa->row_count[r] : 0;
					if (ak == SAGG_BOOL_OR || ak == SAGG_BOOL_AND)
						out[j].v0 = (uint64) (nonnull && kv != 0);
					else if (nonnull && (ak == SAGG_MIN || ak == SAGG_MAX || ak == SAGG_SUM || ak == SAGG_AVG))
					{
						const __int128 prod = (__int128) kv * (__int128) soa->row_count[r];
						SiftPreaggMeasure pm = {
							.count_nonnull = soa->row_count[r],
							.flags = spec->agg[j].arg.typid == NUMERICOID ? SIFT_PM_IS_NUM64 : 0,
							.scale = (uint32) spec->agg[j].arg.scale,
							.u.i = {
								.sum_lo = (int64) (uint64) prod,
								.sum_hi = (int64) (prod >> 64),
								.min_i = kv,
								.max_i = kv
							}
						};

						sift_agg_preagg_meas_acc(&spec->agg[j], &pm, &out[j]);
					}
					break;
				}
			case ASRC_MEAS:
				{
					const SiftPreaggMeasure *pm = &soa->meas[b->idx][r];

					if (b->linear)
					{
						SiftI128	sum;

						out[j].n = pm->count_nonnull;
						if (pm->count_nonnull == 0)
							break;
						if (!sift_agg_linear_fits(&b->lin, pm->u.i.min_i, pm->u.i.max_i) ||
							!sift_agg_linear_sum(&b->lin, (SiftI128) {(uint64) pm->u.i.sum_lo, pm->u.i.sum_hi},
												 (int64) pm->count_nonnull, &sum))
							return false;
						acc_set_i128(&out[j], sum);
					}
					else
					{
						if (soa_float_sum_lost(&spec->agg[j], pm))
							return false;
						sift_agg_preagg_meas_acc(&spec->agg[j], pm, &out[j]);
					}
					break;
				}
			case ASRC_NONE:
				break;
			default:
				return false;
		}
	}
	return true;
}

static inline uint64
soa_bit_tail(uint32 n, uint32 w)
{
	const uint32 rem = n - (w << 6);

	return rem >= 64u ? ~UINT64CONST(0) : (UINT64CONST(1) << rem) - 1u;
}

static inline bool
soa_colop_to_scmp(SiftColOp op, SiftCmpOp *out)
{
	switch (op)
	{
		case SIFT_COLOP_EQ:
			*out = SCMP_EQ;
			return true;
		case SIFT_COLOP_NE:
			*out = SCMP_NE;
			return true;
		case SIFT_COLOP_LT:
			*out = SCMP_LT;
			return true;
		case SIFT_COLOP_LE:
			*out = SCMP_LE;
			return true;
		case SIFT_COLOP_GT:
			*out = SCMP_GT;
			return true;
		case SIFT_COLOP_GE:
			*out = SCMP_GE;
			return true;
		default:
			return false;
	}
}

static inline void
soa_eval_int_pred_vec(const int64 *vals, uint16 chunk, const SiftColPred *p, SiftPredSet *ps, uint64 *out_bits)
{
	const uint32 nwords = ((uint32) chunk + 63u) >> 6;
	SiftCmpOp	scmp;

	if (soa_colop_to_scmp(p->op, &scmp))
	{
		sift_aggk->cmp_i64(out_bits, vals, chunk, scmp, p->vals[0].v.i);
		return;
	}
	if (p->op == SIFT_COLOP_IN || p->op == SIFT_COLOP_NOTIN)
	{
		int64		set[64];
		uint8		nset = 0;

		if (p->nvals <= 64)
		{
			for (int j = 0; j < p->nvals; j++)
				if (!p->vals[j].isnull && nset < 64)
					set[nset++] = p->vals[j].v.i;
			if (nset == 0)
			{
				for (uint32 w = 0; w < nwords; w++)
					out_bits[w] = p->op == SIFT_COLOP_NOTIN ? soa_bit_tail(chunk, w) : 0;
			}
			else
			{
				sift_aggk->in_set_i64(out_bits, vals, chunk, set, nset);
				if (p->op == SIFT_COLOP_NOTIN)
					for (uint32 w = 0; w < nwords; w++)
						out_bits[w] = (~out_bits[w]) & soa_bit_tail(chunk, w);
			}
			return;
		}
	}
	memset(out_bits, 0, (size_t) nwords * sizeof(uint64));
	for (uint16 j = 0; j < chunk; j++)
		if (sift_f2_in_i64(ps, p, vals[j]) == (p->op == SIFT_COLOP_IN))
			out_bits[j >> 6] |= UINT64CONST(1) << (j & 63u);
}

static void
soa_eval_dim_pred(const SiftPreaggCubeDesc *cd, const SiftKeyDict *dicts,
				  const SiftPreaggSoaGran *soa, uint32 base, uint16 chunk,
				  int d, const SiftColPred *p, SiftPredSet *ps, uint64 *out_bits)
{
	const SiftPreaggDimKind kind = cd->dim_kind[d];
	const uint32 nwords = ((uint32) chunk + 63u) >> 6;
	uint64		null_bits[SIFT_VEC_WORDS];

	if (kind == SIFT_PDIM_NULLFLAG)
	{
		if (p->op == SIFT_COLOP_ISNULL)
			sift_aggk->cmp_i64(out_bits, soa->dim_i64[d] + base, chunk, SCMP_EQ, 0);
		else if (p->op == SIFT_COLOP_NOTNULL)
			sift_aggk->cmp_i64(out_bits, soa->dim_i64[d] + base, chunk, SCMP_NE, 0);
		else
			memset(out_bits, 0, (size_t) nwords * sizeof(uint64));
		return;
	}
	if (soa->dim_null_mask != NULL)
	{
		const uint16 *nm = soa->dim_null_mask + base;

		memset(null_bits, 0, (size_t) nwords * sizeof(uint64));
		for (uint16 j = 0; j < chunk; j++)
			if ((nm[j] >> d) & 1u)
				null_bits[j >> 6] |= UINT64CONST(1) << (j & 63u);
	}
	if (p->op == SIFT_COLOP_ISNULL)
	{
		if (soa->dim_null_mask == NULL)
			memset(out_bits, 0, (size_t) nwords * sizeof(uint64));
		else
			memcpy(out_bits, null_bits, (size_t) nwords * sizeof(uint64));
		return;
	}
	if (p->op == SIFT_COLOP_NOTNULL)
	{
		if (soa->dim_null_mask == NULL)
			for (uint32 w = 0; w < nwords; w++)
				out_bits[w] = soa_bit_tail(chunk, w);
		else
			for (uint32 w = 0; w < nwords; w++)
				out_bits[w] = (~null_bits[w]) & soa_bit_tail(chunk, w);
		return;
	}
	if (kind == SIFT_PDIM_INT64 ||
		(sift_preagg_trunc_stride(kind) != 0 && !sift_preagg_trunc_is_date(kind)))
		soa_eval_int_pred_vec(soa->dim_i64[d] + base, chunk, p, ps, out_bits);
	else if (sift_preagg_trunc_is_date(kind))
	{
		int64		days[SIFT_VEC_LEN];
		const int64 *keys = soa->dim_i64[d] + base;

		for (uint16 j = 0; j < chunk; j++)
		{
			const int64 key = keys[j];

			days[j] = !sift_ts_finite(key) ? (key < 0 ? PG_INT32_MIN : PG_INT32_MAX) :
				sift_pag_floor_div(key, SIFT_DATEBIN_DAY);
		}
		soa_eval_int_pred_vec(days, chunk, p, ps, out_bits);
	}
	else if (kind == SIFT_PDIM_MONTH)
	{
		const int64 *keys = soa->dim_i64[d] + base;

		memset(out_bits, 0, (size_t) nwords * sizeof(uint64));
		for (uint16 j = 0; j < chunk; j++)
			if (sift_agg_preagg_month_pred_verdict(p, (int32) keys[j]) == Z_ALL)
				out_bits[j >> 6] |= UINT64CONST(1) << (j & 63u);
	}
	else if (kind == SIFT_PDIM_DICT32)
	{
		const SiftGranuleDict *dict = &dicts[d].d;
		const uint32 *codes = soa->dim_u32[d] + base;

		if (dict->n > 0 && dict->n <= 256 && sift_cck->max32(codes, chunk) < dict->n)
		{
			uint8		lut[256 + SIFT_AK_LUT_PAD];

			for (uint32 c = 0; c < dict->n; c++)
			{
				const uint32 off = dict->off[c];

				lut[c] = sift_f2_str_pred_in(ps, p, dict->bytes + off, dict->off[c + 1] - off) ? 1u : 0u;
			}
			memset(lut + dict->n, 0, SIFT_AK_LUT_PAD);
			sift_aggk->lut_u32(out_bits, codes, chunk, 0, dict->n, lut);
		}
		else
		{
			memset(out_bits, 0, (size_t) nwords * sizeof(uint64));
			for (uint16 j = 0; j < chunk; j++)
			{
				if (soa->dim_null_mask != NULL && ((soa->dim_null_mask[base + j] >> d) & 1u))
					continue;
				{
					const uint32 code = sift_granule_dict_code((int64) codes[j], dict);
					const uint32 off = dict->off[code];

					if (sift_f2_str_pred_in(ps, p, dict->bytes + off, dict->off[code + 1] - off))
						out_bits[j >> 6] |= UINT64CONST(1) << (j & 63u);
				}
			}
		}
	}
	else
		memset(out_bits, 0, (size_t) nwords * sizeof(uint64));

	if (soa->dim_null_mask != NULL)
	{
		if (p->op == SIFT_COLOP_NOTIN && p->nvals == 0)
			for (uint32 w = 0; w < nwords; w++)
				out_bits[w] |= null_bits[w];
		else
			for (uint32 w = 0; w < nwords; w++)
				out_bits[w] &= ~null_bits[w];
	}
}

static void
soa_eval_qual(const PartBind *pb, const SiftPreaggCubeDesc *cd,
			  const SiftPreaggSoaGran *soa, uint32 base, uint16 chunk,
			  const SiftPreaggQual *q, uint64 *out_bits)
{
	const uint32 nwords = ((uint32) chunk + 63u) >> 6;

	if (q->kind == PQ_PRED)
	{
		soa_eval_dim_pred(cd, pb->dict, soa, base, chunk, pb->qual_dim[q->leaf_id], &q->pred, NULL, out_bits);
		return;
	}
	if (q->kind == PQ_AND)
	{
		uint64		tmp[SIFT_VEC_WORDS];

		for (uint32 w = 0; w < nwords; w++)
			out_bits[w] = soa_bit_tail(chunk, w);
		for (int i = 0; i < q->nkids; i++)
		{
			soa_eval_qual(pb, cd, soa, base, chunk, &q->kids[i], tmp);
			if (sift_aggk->mask_and(out_bits, out_bits, tmp, chunk) == 0)
				return;
		}
		return;
	}
	memset(out_bits, 0, (size_t) nwords * sizeof(uint64));
	for (int i = 0; i < q->nkids; i++)
	{
		uint64		tmp[SIFT_VEC_WORDS];

		soa_eval_qual(pb, cd, soa, base, chunk, &q->kids[i], tmp);
		for (uint32 w = 0; w < nwords; w++)
			out_bits[w] |= tmp[w];
	}
}

static uint16
soa_eval_chunk_mask(const PartBind *pb, const SiftPreaggCubeDesc *cd, const SiftF2GranOffer *o,
					const SiftPreaggSoaGran *soa, uint32 base, uint16 chunk, bool has_preds, uint64 *mask)
{
	uint64		pred_bits[SIFT_VEC_WORDS];

	sift_aggk->cmp_i64(mask, (const int64 *) (soa->row_count + base), chunk, SCMP_NE, 0);
	if (!has_preds)
		return sift_aggk->mask_and(mask, mask, mask, chunk);
	for (int k = 0; k < o->npreds; k++)
	{
		if (pb->pred_dim[k] < 0 || (o->decided != NULL && o->decided[k]))
			continue;
		soa_eval_dim_pred(cd, pb->dict, soa, base, chunk, pb->pred_dim[k], &o->preds[k], &o->psets[k], pred_bits);
		if (sift_aggk->mask_and(mask, mask, pred_bits, chunk) == 0)
			return 0;
	}
	for (int k = 0; k < pb->nquals; k++)
	{
		soa_eval_qual(pb, cd, soa, base, chunk, &pb->quals[k], pred_bits);
		if (sift_aggk->mask_and(mask, mask, pred_bits, chunk) == 0)
			return 0;
	}
	return sift_aggk->mask_and(mask, mask, mask, chunk);
}

static void
soa_put_image(SiftVec *v, const SiftKeyDict *dict, uint32 raw_code, int row)
{
	const uint32 code = sift_granule_dict_code((int64) raw_code, &dict->d);
	const char *image = dict->d.bytes + dict->d.off[code];

	if (v->type == SVEC_UUID)
		((SiftUuid16 *) v->data)[row] = sift_uuid16_from_bytes(image);
	else
		((SiftStrView *) v->data)[row] = sift_vstr_make(image, dict->d.off[code + 1] - dict->d.off[code]);
}

/*
 * Vectorized SoA cell folding with direct SVEC_DICT32 key vectors (zero per-cell AoS materialization).
 */
bool
sift_agg_preagg_fold_soa(SiftAggPreagg *pa, const PartBind *pb, const SiftF2GranOffer *o,
						 const SiftPreaggSoaGran *soa)
{
	const SiftPreaggCubeDesc *cd = &pb->pp->cube[pb->cube];
	const int	naggs = pa->spec->naggs;
	const int	nkeys = pa->spec->nkeys;
	const bool	has_preds = o->npreds > 0 || pb->nquals > 0;
	KeyBatch   *kb = pa->kb;
	AggAcc	   *acc;
	uint32		sel[SIFT_VEC_LEN];

	if (soa->ncells == 0)
		return true;
	if ((uint32) SIFT_VEC_LEN > pa->fold_cap)
	{
		MemoryContext owner = GetMemoryChunkContext(pa);
		const uint32 ncap = Max((uint32) SIFT_VEC_LEN, pa->fold_cap * 2u);
		int		   *nc = MemoryContextAlloc(owner, ncap * sizeof(int));
		AggAcc	   *na = MemoryContextAlloc(owner, (Size) ncap * Max(naggs, 1) * sizeof(AggAcc));

		if (pa->fold_cells != NULL)
			pfree(pa->fold_cells);
		if (pa->fold_acc != NULL)
			pfree(pa->fold_acc);
		pa->fold_cells = nc;
		pa->fold_acc = na;
		pa->fold_cap = ncap;
	}
	acc = pa->fold_acc;

	for (uint32 base = 0; base < soa->ncells; base += SIFT_VEC_LEN)
	{
		const uint16 chunk = (uint16) Min(soa->ncells - base, (uint32) SIFT_VEC_LEN);
		uint64		mask[SIFT_VEC_WORDS];
		uint16		sel16[SIFT_VEC_LEN + SIFT_SEL_SLACK];
		uint16		nout;
		bool		all_pass;
		bool		used_dict32 = false;

		CHECK_FOR_INTERRUPTS();
		if (soa_eval_chunk_mask(pb, cd, o, soa, base, chunk, has_preds, mask) == 0)
			continue;
		nout = sift_aggk->mask_to_sel16(sel16, mask, chunk);
		if (nout == 0)
			continue;
		all_pass = (nout == chunk);
		for (uint16 m = 0; m < nout; m++)
		{
			const uint32 r = base + sel16[m];

			if (!soa_cell_acc(pb, pa->spec, cd, soa, r, &acc[(Size) m * naggs]))
				return false;
			sel[m] = r;
		}

		memset(kb->valid, 0, sizeof(kb->valid));
		memset(kb->any_null, 0, sizeof(kb->any_null));
		for (int i = 0; i < nkeys; i++)
		{
			const int	d = pb->key_dim[i];

			kb->vec[i] = (SiftVec) {
				.data = kb->data[i],
				.len = nout,
				.dense = true,
				.type = pa->key_type[i],
				.scale = pb->key_scale[i],
				.dict = (d >= 0 && pa->key_type[i] == SVEC_DICT32) ? &pb->dict[d].d : NULL
			};
			kb->vp[i] = &kb->vec[i];
			if (d < 0)
				continue;
			if (pa->key_type[i] == SVEC_DICT32)
			{
				used_dict32 = true;
				if (all_pass && soa->dim_null_mask == NULL && pb->dict[d].d.n > 0)
				{
					/* Zero-copy SVEC_DICT32 fast path directly over SoA uint32 dict codes */
					if (sift_cck->max32(soa->dim_u32[d] + base, nout) < pb->dict[d].d.n)
					{
						kb->vec[i].data = soa->dim_u32[d] + base;
						kb->vec[i].all_valid = true;
						kb->vec[i].valid = NULL;
						continue;
					}
				}
				{
					uint32	   *dst = (uint32 *) kb->data[i];

					for (uint16 m = 0; m < nout; m++)
					{
						const uint32 r = sel[m];
						const bool	null = soa->dim_null_mask != NULL && ((soa->dim_null_mask[r] >> d) & 1u);

						if (!null)
						{
							dst[m] = sift_granule_dict_code((int64) soa->dim_u32[d][r], &pb->dict[d].d);
							kb->valid[i][m >> 6] |= UINT64CONST(1) << (m & 63);
						}
						else
						{
							dst[m] = pb->dict[d].d.n;
							kb->any_null[i] = true;
						}
					}
				}
			}
			else if (pa->key_type[i] == SVEC_UUID || pa->key_type[i] == SVEC_STRVIEW)
			{
				for (uint16 m = 0; m < nout; m++)
				{
					const uint32 r = sel[m];
					const bool	null = soa->dim_null_mask != NULL && ((soa->dim_null_mask[r] >> d) & 1u);

					if (!null)
					{
						soa_put_image(&kb->vec[i], &pb->dict[d], soa->dim_u32[d][r], m);
						kb->valid[i][m >> 6] |= UINT64CONST(1) << (m & 63);
					}
					else
						kb->any_null[i] = true;
				}
			}
			else
			{
				int64	   *dst = (int64 *) kb->data[i];

				if (all_pass && soa->dim_null_mask == NULL && pa->bin_out[i] == NULL)
				{
					kb->vec[i].data = soa->dim_i64[d] + base;
					kb->vec[i].all_valid = true;
					kb->vec[i].valid = NULL;
					continue;
				}
				for (uint16 m = 0; m < nout; m++)
				{
					const uint32 r = sel[m];
					const bool	null = soa->dim_null_mask != NULL && ((soa->dim_null_mask[r] >> d) & 1u);

					if (!null)
					{
						dst[m] = soa->dim_i64[d][r];
						kb->valid[i][m >> 6] |= UINT64CONST(1) << (m & 63);
					}
					else
						kb->any_null[i] = true;
				}
			}
			kb->vec[i].all_valid = !kb->any_null[i];
			kb->vec[i].valid = kb->any_null[i] ? kb->valid[i] : NULL;
			if (pa->bin_out[i] != NULL)
				sift_agg_preagg_bin_key(sift_agg_key_bin(pa->spec, i),
										sift_preagg_trunc_stride(cd->dim_kind[d]) != 0,
										pa->spec->key[i].typid == DATEOID,
										&kb->vec[i], pa->bin_out[i]);
		}
		if (used_dict32)
			SIFT_PREAGG_STAT_ADD(svec_dict32_batches, 1);
		sift_agg_preagg_cells_to(pa->group, NULL, pb, kb->vp, acc, nout);
	}
	return true;
}
