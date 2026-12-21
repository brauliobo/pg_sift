/*
 * col/f2/agg/preagg_soa.c - PAG2 v8 column projection, zone-map read spec
 * construction, and vectorized SVEC_DICT32 SoA cell folding.
 */
#include "postgres.h"

#include <math.h>

#include "miscadmin.h"

#include "agg/gen/gen.h"
#include "agg/vexpr/str.h"
#include "col/f2/agg/preagg_internal.h"
#include "col/f2/preagg/stats_test.h"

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

static bool
soa_cell_passes(const PartBind *pb, const SiftPreaggCubeDesc *cd, const SiftF2GranOffer *o,
				const SiftPreaggSoaGran *soa, uint32 r)
{
	SiftPreaggGroupHdr grp;

	grp.row_count = soa->row_count[r];
	grp.dim_null_mask = soa->dim_null_mask != NULL ? soa->dim_null_mask[r] : 0;
	grp.flags = soa->grp_flags != NULL ? soa->grp_flags[r] : 0;
	for (int d = 0; d < cd->ndims; d++)
		if (soa->dim_mask & (1u << d))
			grp.keys[d] = sift_preagg_dict_dim(cd->dim_kind[d]) ?
				(int64) soa->dim_u32[d][r] : soa->dim_i64[d][r];
	return sift_agg_preagg_cell_passes(pb, cd, o, &grp);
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
		const uint32 chunk = Min(soa->ncells - base, (uint32) SIFT_VEC_LEN);
		uint16		nout = 0;
		bool		all_pass = true;
		bool		used_dict32 = false;

		CHECK_FOR_INTERRUPTS();
		for (uint32 r = base; r < base + chunk; r++)
		{
			if (soa->row_count[r] == 0 || (has_preds && !soa_cell_passes(pb, cd, o, soa, r)))
			{
				all_pass = false;
				continue;
			}
			if (!soa_cell_acc(pb, pa->spec, cd, soa, r, &acc[(Size) nout * naggs]))
				return false;
			Assert(nout < lengthof(sel));
			sel[nout++] = r;
		}
		if (nout == 0)
			continue;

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
					bool		in_range = true;

					for (uint16 m = 0; m < nout; m++)
						if (soa->dim_u32[d][base + m] >= pb->dict[d].d.n)
						{
							in_range = false;
							break;
						}
					if (in_range)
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
										&kb->vec[i], pa->bin_out[i]);
		}
		if (used_dict32)
			SIFT_PREAGG_STAT_ADD(svec_dict32_batches, 1);
		sift_agg_preagg_cells_to(pa->group, NULL, pb, kb->vp, acc, nout);
	}
	return true;
}
