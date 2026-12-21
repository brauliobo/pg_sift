#include "postgres.h"

#include <math.h>

#include "miscadmin.h"
#include "utils/float.h"

#include "agg/gen/gen.h"
#include "agg/vexpr/str.h"
#include "col/f2/agg/preagg_elem.h"
#include "col/f2/agg/preagg_internal.h"
#include "col/f2/preagg/distinct.h"
#include "col/f2/preagg/sketch.h"

/* ---- cells to states ---- */

/* A float sum of finite numbers that left the range of a float8 in the cell: the cell no longer holds it */
static bool
float_sum_lost(const SiftAggCall *a, const SiftPreaggMeasure *pm)
{
	return (a->kind == SAGG_SUM || a->kind == SAGG_AVG) && sift_agg_class(a->arg.typid) == SAGG_C_F64 && pm->count_nonnull > 0 &&
		!(pm->flags & (SIFT_PM_HAS_NAN | SIFT_PM_HAS_PINF | SIFT_PM_HAS_NINF)) && !(isfinite(pm->u.f.sum_hi) && isfinite(pm->u.f.sum_lo));
}

static bool
float_sum_acc(const SiftPreaggMeasure *pm, AggAcc *out, bool avg)
{
	if (pm->flags & SIFT_PM_HAS_NAN)
		*out = group_acc_of_f64_sum(avg ? sift_pm_nan_avg(pm) : sift_pm_nan_sum(pm), 0, pm->count_nonnull);
	else if ((pm->flags & SIFT_PM_HAS_PINF) && (pm->flags & SIFT_PM_HAS_NINF))
		*out = group_acc_of_f64_sum(sift_f8_inf_nan(), 0, pm->count_nonnull);
	else if (pm->flags & SIFT_PM_HAS_PINF)
		*out = group_acc_of_f64_sum(get_float8_infinity(), 0, pm->count_nonnull);
	else if (pm->flags & SIFT_PM_HAS_NINF)
		*out = group_acc_of_f64_sum(-get_float8_infinity(), 0, pm->count_nonnull);
	else if (!isfinite(pm->u.f.sum_hi) || !isfinite(pm->u.f.sum_lo))
		return false;
	else if (pm->flags & SIFT_PM_SUM_NEG_ZERO)
		*out = group_acc_of_f64_sum(-0.0, -0.0, pm->count_nonnull);
	else
		*out = group_acc_of_f64_sum(pm->u.f.sum_hi, pm->u.f.sum_lo, pm->count_nonnull);
	return true;
}

bool
sift_agg_preagg_try_meas_acc(const SiftAggCall *a, const SiftPreaggMeasure *pm, AggAcc *out)
{
	const bool	is_float = sift_agg_class(a->arg.typid) == SAGG_C_F64;

	out->n = pm->count_nonnull;
	if (a->kind == SAGG_COUNT || pm->count_nonnull == 0)
		return true;
	if (a->kind == SAGG_BOOL_OR || a->kind == SAGG_BOOL_AND)
	{
		out->v0 = (uint64) ((a->kind == SAGG_BOOL_OR ? pm->u.i.max_i : pm->u.i.min_i) != 0);
		return true;
	}
	if (a->kind == SAGG_SUM || a->kind == SAGG_AVG)
	{
		if (is_float)
			return float_sum_acc(pm, out, a->kind == SAGG_AVG);
		else
			acc_set_i128(out, (SiftI128) {(uint64) pm->u.i.sum_lo, pm->u.i.sum_hi});
	}
	else if (!is_float)
		out->v0 = (uint64) (a->kind == SAGG_MIN ? pm->u.i.min_i : pm->u.i.max_i);
	else if (a->kind == SAGG_MAX)
		acc_set_f64(out, (pm->flags & SIFT_PM_HAS_NAN) ? sift_pm_nan(pm) : pm->u.f.max_f);
	else
		acc_set_f64(out, (pm->flags & SIFT_PM_HAS_NONNAN) ? pm->u.f.min_f : sift_pm_nan(pm));
	return true;
}

void
sift_agg_preagg_meas_acc(const SiftAggCall *a, const SiftPreaggMeasure *pm, AggAcc *out)
{
	if (!sift_agg_preagg_try_meas_acc(a, pm, out))
		float_overflow_error();
}

/* The state of the sum of a line of a measure: false when the line may leave its type on a row of the cell */
static bool
line_acc(const AggBind *b, const SiftPreaggMeasure *pm, AggAcc *out)
{
	SiftI128	sum;

	out->n = pm->count_nonnull;
	if (pm->count_nonnull == 0)
		return true;
	if (!sift_agg_linear_fits(&b->lin, pm->u.i.min_i, pm->u.i.max_i) ||
		!sift_agg_linear_sum(&b->lin, (SiftI128) {(uint64) pm->u.i.sum_lo, pm->u.i.sum_hi}, (int64) pm->count_nonnull, &sum))
		return false;
	acc_set_i128(out, sum);
	return true;
}

/* The states of the aggregates of a cell; false when one of them is not the cell's (a line that may leave its type, a float sum that left its range: the rows of a FILTER may not reach it) */
static bool
cell_acc(const PartBind *pb, const SiftAggSpec *spec, const SiftPreaggCubeDesc *cd,
		 const SiftPreaggGran *gran, uint32 cell_idx, const SiftPreaggGroupHdr *grp, AggAcc *out)
{
	for (int j = 0; j < spec->naggs; j++)
	{
		const AggBind *b = &pb->agg[j];

		out[j] = (AggAcc) {0};
		switch (b->src)
		{
			case ASRC_ROWS:
				out[j].n = grp->row_count;
				break;
			case ASRC_DIM:
				{
					const bool	nonnull = cd->dim_kind[b->idx] == SIFT_PDIM_NULLFLAG ? grp->keys[b->idx] != 0 : !((grp->dim_null_mask >> b->idx) & 1);
					const SiftAggKind ak = spec->agg[j].kind;

					out[j].n = nonnull ? grp->row_count : 0;
					if (ak == SAGG_BOOL_OR || ak == SAGG_BOOL_AND)
						out[j].v0 = (uint64) (nonnull && grp->keys[b->idx] != 0);
					else if (nonnull && (ak == SAGG_MIN || ak == SAGG_MAX || ak == SAGG_SUM || ak == SAGG_AVG))
					{
						const __int128 prod = (__int128) grp->keys[b->idx] * (__int128) grp->row_count;
						SiftPreaggMeasure pm = {.count_nonnull = grp->row_count,
							.flags = spec->agg[j].arg.typid == NUMERICOID ? SIFT_PM_IS_NUM64 : 0,
							.scale = (uint32) spec->agg[j].arg.scale,
							.u.i = {.sum_lo = (int64) (uint64) prod,.sum_hi = (int64) (prod >> 64),
								.min_i = grp->keys[b->idx],.max_i = grp->keys[b->idx]}};

						sift_agg_preagg_meas_acc(&spec->agg[j], &pm, &out[j]);
					}
					break;
				}
			case ASRC_MEAS:
				if (b->linear && !line_acc(b, sift_pag_measure(cd, grp, b->idx), &out[j]))
					return false;
				if (!b->linear && float_sum_lost(&spec->agg[j], sift_pag_measure(cd, grp, b->idx)))
					return false;
				if (!b->linear)
					sift_agg_preagg_meas_acc(&spec->agg[j], sift_pag_measure(cd, grp, b->idx), &out[j]);
				break;
			case ASRC_HLL:
				{
					const SiftPreaggSketchRef *ref = sift_pag_sketch(cd, grp, b->idx);

					if (ref->len != 0)
					{
						const SiftPreaggSketchSpec *sk = &pb->pp->sketches[pb->cube][b->idx];
						const uint8 *blob = sift_preagg_dist_span_read(gran->rel, gran->pp, ref->off, ref->len);
						SiftPreaggSketch state = {0};

						if (!sift_preagg_sketch_merge(&state, sk, blob, ref->len, CurrentMemoryContext))
							return false;
						out[j] = (AggAcc) {.n = AGGGEN_INIT,.v0 = PointerGetDatum(state.hll)};
					}
					break;
				}
			case ASRC_COND_STREAM:
				{
					const SiftPreaggCondEntry *ce = sift_preagg_cond_lookup(pb->cond, (uint16) pb->cube,
																			gran->granule, cell_idx, (uint16) b->idx);

					if (ce != NULL)
					{
						if (spec->agg[j].kind == SAGG_COUNT_STAR)
							out[j].n = ce->row_count;
						else
						{
							if (float_sum_lost(&spec->agg[j], &ce->meas))
								return false;
							sift_agg_preagg_meas_acc(&spec->agg[j], &ce->meas, &out[j]);
						}
					}
					break;
				}
			case ASRC_DIST:
			case ASRC_DIM_DIST:
			case ASRC_RESIDUAL:
			case ASRC_NONE:
				break;
		}
	}
	return true;
}

/* ---- batches of keys ---- */

static void
put_image(SiftVec *v, const SiftKeyDict *dict, int64 key, int row)
{
	const uint32 code = sift_granule_dict_code(key, &dict->d);
	const char *image = dict->d.bytes + dict->d.off[code];

	if (v->type == SVEC_UUID)
		((SiftUuid16 *) v->data)[row] = sift_uuid16_from_bytes(image);
	else
		((SiftStrView *) v->data)[row] = sift_vstr_make(image, dict->d.off[code + 1] - dict->d.off[code]);
}


static void
kb_reset(SiftAggPreagg *pa, const PartBind *pb)
{
	KeyBatch   *kb = pa->kb;

	kb->n = 0;
	if (pa->fc != NULL && pb->eval_fclause_mask != 0)
		sift_agg_preagg_fcols_reset(pa->fc, pb);
	memset(kb->valid, 0, sizeof(kb->valid));
	memset(kb->any_null, 0, sizeof(kb->any_null));
	for (int i = 0; i < pa->spec->nkeys; i++)
	{
		const int	d = pb->key_dim[i];

		kb->vec[i] = (SiftVec) {.data = kb->data[i],.dense = true,.type = pa->key_type[i],
			.scale = pb->key_scale[i],.dict = (d >= 0 && pa->key_type[i] == SVEC_DICT32) ? &pb->dict[d].d : NULL};
		kb->vp[i] = &kb->vec[i];
	}
}

static void
kb_put(SiftAggPreagg *pa, const PartBind *pb, const SiftPreaggGroupHdr *grp)
{
	KeyBatch   *kb = pa->kb;
	const int	r = kb->n++;

	for (int i = 0; i < pa->spec->nkeys; i++)
	{
		const int	d = pb->key_dim[i];

		if (d < 0)
			continue;
		const bool	null = (grp->dim_null_mask >> d) & 1;

		if (!null)
		{
			if (pa->key_type[i] == SVEC_DICT32)
				((uint32 *) kb->data[i])[r] = sift_granule_dict_code(grp->keys[d], &pb->dict[d].d);
			else if (pa->key_type[i] == SVEC_UUID || pa->key_type[i] == SVEC_STRVIEW)
				put_image(&kb->vec[i], &pb->dict[d], grp->keys[d], r);
			else if (pa->bin_out[i] != NULL && pb->pp->cube[pb->cube].dim_kind[d] == SIFT_PDIM_MONTH)
				((int64 *) kb->data[i])[r] = sift_pag_month_first_day((int32) grp->keys[d]);
			else
				((int64 *) kb->data[i])[r] = grp->keys[d];
		}
		else if (pa->key_type[i] == SVEC_DICT32)
			((uint32 *) kb->data[i])[r] = pb->dict[d].d.n;
		if (!null)
			kb->valid[i][r >> 6] |= UINT64CONST(1) << (r & 63);
		kb->any_null[i] |= null;
	}
	if (pa->fc != NULL && pb->eval_fclause_mask != 0)
		sift_agg_preagg_fcols_put(pa->fc, pb, grp, r);
}

static SiftVec *const *
kb_finish(SiftAggPreagg *pa, const PartBind *pb)
{
	KeyBatch   *kb = pa->kb;

	for (int i = 0; i < pa->spec->nkeys; i++)
	{
		kb->vec[i].len = (uint16) kb->n;
		kb->vec[i].all_valid = !kb->any_null[i];
		kb->vec[i].valid = kb->any_null[i] ? kb->valid[i] : NULL;
		if (pa->bin_out[i] != NULL)
			sift_agg_preagg_bin_key(sift_agg_key_bin(pa->spec, i),
				sift_preagg_trunc_stride(pb->pp->cube[pb->cube].dim_kind[pb->key_dim[i]]) != 0,
				pa->spec->key[i].typid == DATEOID, &kb->vec[i], pa->bin_out[i]);
	}
	return kb->vp;
}

/* ---- the sets of distinct values ---- */

typedef struct DistSet
{
	uint32		n;
	const int64 *v;
} DistSet;

/* The distinct values of the set of each passing cell for aggregate j; false when a set is one the cube left out */
static bool
read_dist(SiftAggPreagg *pa, const PartBind *pb, const SiftPreaggGran *gran, const int *cells, int ncells, int j, DistSet *out)
{
	const SiftPreaggCubeDesc *cd = &pb->pp->cube[pb->cube];
	const bool by_dict = sift_preagg_dict_dim(pb->agg[j].dist_kind);
	const SiftPreaggDistRef **refs;
	const uint8 **payloads;

	if (pb->agg[j].src == ASRC_DIM_DIST)
	{
		for (int i = 0; i < ncells; i++)
		{
			const SiftPreaggGroupHdr *grp = sift_pag_group(cd, gran->cells, cells[i]);

			out[i].n = (grp->dim_null_mask >> pb->agg[j].idx) & 1 ? 0 : 1;
			out[i].v = &grp->keys[pb->agg[j].idx];
		}
		return true;
	}
	refs = palloc_array(const SiftPreaggDistRef *, Max(ncells, 1));
	payloads = palloc_array(const uint8 *, Max(ncells, 1));
	for (int i = 0; i < ncells; i++)
	{
		const SiftPreaggGroupHdr *grp = sift_pag_group(cd, gran->cells, cells[i]);
		const SiftPreaggDistRef *ref = sift_pag_dist(cd, grp, pb->agg[j].idx);
		const uint8 mode = ref->mode & SIFT_PDIST_MODE_MASK;

		if (mode == SIFT_PDIST_OVERFLOW ||
			(mode != SIFT_PDIST_EMPTY && sift_pag_dist_integer(mode) == by_dict))
			return false;
		refs[i] = ref;
	}
	sift_preagg_gran_dist_batch_read(gran->rel, gran, refs, ncells, payloads);
	for (int i = 0; i < ncells; i++)
	{
		out[i].n = sift_preagg_dist_values(refs[i], payloads[i], pa->scratch, SIFT_PAG_DIST_BM_BITS);
		if (out[i].n > SIFT_PAG_DIST_BM_BITS)
			return false;
		out[i].v = out[i].n > 0 ? memcpy(palloc(out[i].n * sizeof(int64)), pa->scratch, out[i].n * sizeof(int64)) : NULL;
	}
	return true;
}

static void
dist_flush(SiftAggPreagg *pa, const PartBind *pb, int j)
{
	SiftVec    *v = &pa->dvec;
	SiftVec *const *keys = kb_finish(pa, pb);

	v->len = (uint16) pa->kb->n;
	v->all_valid = true;
	v->valid = NULL;
	v->dense = true;
	sift_agg_preagg_dist_to(pa->group, pb->eval_fclause_mask != 0 ? pa->fc : NULL, pb, j, keys, v, (uint16) pa->kb->n);
	kb_reset(pa, pb);
}

static inline void
dist_put_val(SiftAggPreagg *pa, const PartBind *pb, const SiftKeyDict *kd,
			 SiftPreaggDimKind kind, int64 val, const SiftPreaggGroupHdr *grp)
{
	const int	r = pa->kb->n;

	if (kind == SIFT_PDIM_IMAGE32)
		put_image(&pa->dvec, kd, val, r);
	else
		sift_agg_preagg_dict_str_vec(&pa->dvec, kd, val, (uint32) r);
	kb_put(pa, pb, grp);
}

static void
merge_dist(SiftAggPreagg *pa, const PartBind *pb, const SiftPreaggCubeDesc *cd, const SiftPreaggGran *gran, const int *cells, int ncells, int j, const DistSet *sets)
{
	const SiftPreaggDimKind kind = pb->agg[j].dist_kind;
	const SiftKeyDict *kd = pb->agg[j].src == ASRC_DIM_DIST ? &pb->dict[pb->agg[j].idx] : &pb->dist_dict[j];
	const Oid type = pa->spec->agg[j].arg.typid;

	pa->dvec = (SiftVec) {.data = pa->ddata,.dense = true,
		.type = type == UUIDOID ? SVEC_UUID : sift_preagg_dict_dim(kind) ? SVEC_STRVIEW : SVEC_I64};
	kb_reset(pa, pb);
	for (int i = 0; i < ncells; i++)
	{
		CHECK_FOR_INTERRUPTS();
		for (uint32 k = 0; k < sets[i].n; k++)
		{
			dist_put_val(pa, pb, kd, kind, sets[i].v[k],
						 sift_pag_group(cd, gran->cells, cells[i]));
			if (pa->kb->n == SIFT_VEC_LEN)
				dist_flush(pa, pb, j);
		}
	}
	if (pa->kb->n > 0)
		dist_flush(pa, pb, j);
}

/* ---- a granule ---- */

static void
cells_flush(SiftAggPreagg *pa, const PartBind *pb, const AggAcc *acc)
{
	sift_agg_preagg_cells_to(pa->group, pb->eval_fclause_mask != 0 ? pa->fc : NULL, pb, kb_finish(pa, pb), acc, (uint16) pa->kb->n);
	kb_reset(pa, pb);
}

void
sift_agg_preagg_merge_cells(SiftAggPreagg *pa, const PartBind *pb, const SiftPreaggGran *gran, const int *cells, int ncells, const AggAcc *acc)
{
	const SiftPreaggCubeDesc *cd = &pb->pp->cube[pb->cube];
	const int	naggs = pa->spec->naggs;

	kb_reset(pa, pb);
	for (int i = 0; i < ncells; i++)
	{
		if (cells[i] >= 0)
			kb_put(pa, pb, sift_pag_group(cd, gran->cells, cells[i]));
		else
			pa->kb->n++;
		if (pa->kb->n == SIFT_VEC_LEN || i == ncells - 1)
			cells_flush(pa, pb, &acc[(i + 1 - pa->kb->n) * naggs]);
	}
}

typedef struct StarFoldStage
{
	int64		kdata[SIFT_STAR_MAX_KEYS][SIFT_VEC_LEN];
	uint64		kvalid[SIFT_STAR_MAX_KEYS][SIFT_VEC_WORDS];
	uint64		active[SIFT_VEC_WORDS];
	uint16		fact_idx[SIFT_VEC_LEN];
	uint32		match_row[SIFT_VEC_LEN];
	int			next_cell[SIFT_VEC_LEN];
	uint32		next_rows[SIFT_STAR_MAX_DIMS][SIFT_VEC_LEN];
} StarFoldStage;

typedef struct StarFoldCtx
{
	SiftAggPreagg *pa;
	const PartBind *pb;
	const SiftPreaggCubeDesc *cd;
	const SiftPreaggGran *gran;
	const int  *cells;
	const AggAcc *acc;
	DistSet *const *sets;
	const SiftStarDim *dims[SIFT_STAR_MAX_DIMS];
	int			ndims;
	int			naggs;
	AggAcc	   *out_acc;
	StarFoldStage *stage;
} StarFoldCtx;

static void
kb_gather_star(const StarFoldCtx *ctx, const uint32 (*dim_rows)[SIFT_VEC_LEN],
			   const uint16 *row_map, uint16 n)
{
	SiftAggPreagg *pa = ctx->pa;
	const PartBind *pb = ctx->pb;
	KeyBatch   *kb = pa->kb;
	uint32		gathered[SIFT_VEC_LEN];

	for (int i = 0; i < pa->spec->nkeys; i++)
	{
		const SiftAggCol *key = &pa->spec->key[i];
		const uint32 *src;

		if (pb->key_dim[i] != -2)
			continue;
		if (row_map != NULL)
		{
			for (uint16 r = 0; r < n; r++)
				gathered[r] = dim_rows[key->dim][row_map[r]];
			src = gathered;
		}
		else
			src = dim_rows[key->dim];
		memset(kb->valid[i], 0, sizeof(kb->valid[i]));
		if (pa->key_type[i] == SVEC_STRVIEW)
			sift_star_gather_str(ctx->dims[key->dim], key->slot, src, n,
								 (SiftStrView *) kb->data[i], kb->valid[i]);
		else
			sift_star_gather_bits(ctx->dims[key->dim], key->slot, src, n,
								  (uint64 *) kb->data[i], kb->valid[i]);
		kb->any_null[i] = true;
	}
	if (pb->eval_fclause_mask != 0)
	{
		uint32		rows_buf[SIFT_STAR_MAX_DIMS][SIFT_VEC_LEN];

		if (row_map != NULL)
		{
			for (int d = 0; d < ctx->ndims; d++)
				for (uint16 r = 0; r < n; r++)
					rows_buf[d][r] = dim_rows[d][row_map[r]];
			sift_agg_preagg_fcols_gather_star(pa->fc, pb, ctx->dims, rows_buf, n);
		}
		else
			sift_agg_preagg_fcols_gather_star(pa->fc, pb, ctx->dims, dim_rows, n);
	}
}

static void
merge_dist_star(const StarFoldCtx *ctx, int j, uint16 n, const int *cell_idx,
				const uint32 (*dim_rows)[SIFT_VEC_LEN])
{
	SiftAggPreagg *pa = ctx->pa;
	const PartBind *pb = ctx->pb;
	const DistSet *sets = ctx->sets[j];
	const SiftPreaggDimKind kind = pb->agg[j].dist_kind;
	const SiftKeyDict *kd = pb->agg[j].src == ASRC_DIM_DIST ? &pb->dict[pb->agg[j].idx] : &pb->dist_dict[j];
	const Oid	type = pa->spec->agg[j].arg.typid;
	uint16		row_map[SIFT_VEC_LEN];

	pa->dvec = (SiftVec) {.data = pa->ddata,.dense = true,
		.type = type == UUIDOID ? SVEC_UUID : sift_preagg_dict_dim(kind) ? SVEC_STRVIEW : SVEC_I64};
	kb_reset(pa, pb);
	for (uint16 m = 0; m < n; m++)
	{
		const int	ci = cell_idx[m];

		CHECK_FOR_INTERRUPTS();
		for (uint32 k = 0; k < sets[ci].n; k++)
		{
			row_map[pa->kb->n] = m;
			dist_put_val(pa, pb, kd, kind, sets[ci].v[k],
						 sift_pag_group(ctx->cd, ctx->gran->cells, ctx->cells[ci]));
			if (pa->kb->n == SIFT_VEC_LEN)
			{
				kb_gather_star(ctx, dim_rows, row_map, (uint16) pa->kb->n);
				dist_flush(pa, pb, j);
			}
		}
	}
	if (pa->kb->n > 0)
	{
		kb_gather_star(ctx, dim_rows, row_map, (uint16) pa->kb->n);
		dist_flush(pa, pb, j);
	}
}

static void
fold_star_stage(StarFoldCtx *ctx, int dim_idx, uint16 n, const int *cell_idx,
				const uint32 (*dim_rows)[SIFT_VEC_LEN])
{
	if (dim_idx == ctx->ndims)
	{
		SiftAggPreagg *pa = ctx->pa;
		const PartBind *pb = ctx->pb;

		kb_reset(pa, pb);
		for (uint16 m = 0; m < n; m++)
		{
			const SiftPreaggGroupHdr *grp = sift_pag_group(ctx->cd, ctx->gran->cells, ctx->cells[cell_idx[m]]);

			kb_put(pa, pb, grp);
			memcpy(&ctx->out_acc[m * ctx->naggs], &ctx->acc[cell_idx[m] * ctx->naggs],
				   ctx->naggs * sizeof(AggAcc));
		}
		kb_gather_star(ctx, dim_rows, NULL, n);
		cells_flush(pa, pb, ctx->out_acc);
		for (int j = 0; ctx->sets != NULL && j < ctx->naggs; j++)
			if (ctx->sets[j] != NULL)
				merge_dist_star(ctx, j, n, cell_idx, dim_rows);
		return;
	}
	{
		const SiftAggXDim *xd = &ctx->pa->spec->ext->dim[dim_idx];
		StarFoldStage *st = &ctx->stage[dim_idx];
		SiftVec		kvec[SIFT_STAR_MAX_KEYS];
		SiftStarProbe probe = {.n = n, .active = st->active};
		SiftStarCursor cur;
		uint32		nmatch;

		if (xd->mode == SAGG_J_RANGE_SMALL && xd->nkeys == 1 &&
			ctx->cd->dim_kind[ctx->pb->star_key_dim[dim_idx][0]] == SIFT_PDIM_DATE_MONTH)
		{
			const int	d = ctx->pb->star_key_dim[dim_idx][0];
			const SiftStarDim *sd = ctx->dims[dim_idx];

			if (!sift_agg_preagg_range_month_aligned(sd))
				return;
			for (uint16 r = 0; r < n; r++)
			{
				const SiftPreaggGroupHdr *grp = sift_pag_group(ctx->cd, ctx->gran->cells, ctx->cells[cell_idx[r]]);
				uint32		rows_out[SIFT_VEC_LEN];
				uint32		nrows = 0;

				if ((grp->dim_null_mask >> d) & 1)
					continue;
				if (!sift_agg_preagg_month_cell_matches(sd, sift_agg_preagg_cell_month(ctx->cd, grp, d),
														false, NULL, 0, rows_out, &nrows))
					continue;
				for (uint32 m = 0; m < nrows; m++)
				{
					st->next_cell[m] = cell_idx[r];
					for (int p = 0; p < dim_idx; p++)
						st->next_rows[p][m] = dim_rows[p][r];
					st->next_rows[dim_idx][m] = rows_out[m] + 1;
				}
				if (nrows > 0)
					fold_star_stage(ctx, dim_idx + 1, (uint16) nrows, st->next_cell, st->next_rows);
			}
			return;
		}
		memset(st->active, 0, sizeof(st->active));
		for (uint16 r = 0; r < n; r++)
			st->active[r >> 6] |= UINT64CONST(1) << (r & 63);
		for (int k = 0; k < xd->nkeys; k++)
		{
			const int	d = ctx->pb->star_key_dim[dim_idx][k];
			bool		any_null = false;

			memset(st->kvalid[k], 0, sizeof(st->kvalid[k]));
			if (ctx->cd->dim_kind[d] == SIFT_PDIM_DICT32)
			{
				uint32	   *codes = (uint32 *) st->kdata[k];

				for (uint16 r = 0; r < n; r++)
				{
					const SiftPreaggGroupHdr *grp = sift_pag_group(ctx->cd, ctx->gran->cells, ctx->cells[cell_idx[r]]);
					const bool	null = (grp->dim_null_mask >> d) & 1;

					if (!null)
					{
						codes[r] = sift_granule_dict_code(grp->keys[d], &ctx->pb->dict[d].d);
						st->kvalid[k][r >> 6] |= UINT64CONST(1) << (r & 63);
					}
					else
						codes[r] = ctx->pb->dict[d].d.n;
					any_null |= null;
				}
				kvec[k] = (SiftVec) {.data = codes, .len = n, .dense = true, .type = SVEC_DICT32,
					.dict = &ctx->pb->dict[d].d, .all_valid = !any_null, .valid = any_null ? st->kvalid[k] : NULL};
			}
			else
			{
				for (uint16 r = 0; r < n; r++)
				{
					const SiftPreaggGroupHdr *grp = sift_pag_group(ctx->cd, ctx->gran->cells, ctx->cells[cell_idx[r]]);
					const bool	null = (grp->dim_null_mask >> d) & 1;

					if (!null)
					{
						st->kdata[k][r] = grp->keys[d];
						st->kvalid[k][r >> 6] |= UINT64CONST(1) << (r & 63);
					}
					any_null |= null;
				}
				kvec[k] = (SiftVec) {.data = st->kdata[k], .len = n, .dense = true, .type = SVEC_I64,
					.all_valid = !any_null, .valid = any_null ? st->kvalid[k] : NULL};
			}
			probe.key[k] = &kvec[k];
		}
		sift_star_cursor_init(ctx->dims[dim_idx], &cur);
		while ((nmatch = sift_star_expand(ctx->dims[dim_idx], &probe, NULL, &cur,
										  st->fact_idx, st->match_row, SIFT_VEC_LEN)) > 0)
		{
			for (uint32 m = 0; m < nmatch; m++)
			{
				st->next_cell[m] = cell_idx[st->fact_idx[m]];
				for (int p = 0; p < dim_idx; p++)
					st->next_rows[p][m] = dim_rows[p][st->fact_idx[m]];
				st->next_rows[dim_idx][m] = st->match_row[m];
			}
			fold_star_stage(ctx, dim_idx + 1, (uint16) nmatch, st->next_cell, st->next_rows);
		}
		sift_star_cursor_free(&cur);
	}
}

static bool
fold_star_cells(SiftAggPreagg *pa, const PartBind *pb, const SiftPreaggCubeDesc *cd,
				const SiftPreaggGran *gran, const int *cells, int ncells, const AggAcc *acc,
				DistSet *const *sets)
{
	StarFoldCtx ctx = {
		.pa = pa, .pb = pb, .cd = cd, .gran = gran, .cells = cells, .acc = acc,
		.sets = sets, .ndims = pa->spec->ext->ndims, .naggs = pa->spec->naggs
	};
	int			init_cell[SIFT_VEC_LEN];

	if (pa->star == NULL || !sift_agg_star_one_pass(pa->star))
		return false;
	for (int d = 0; d < ctx.ndims; d++)
	{
		ctx.dims[d] = sift_agg_star_dim_try(pa->star, d);
		if (ctx.dims[d] == NULL)
			return false;
	}
	if (ncells == 0)
		return true;
	ctx.out_acc = palloc(SIFT_VEC_LEN * ctx.naggs * sizeof(AggAcc));
	ctx.stage = palloc(ctx.ndims * sizeof(StarFoldStage));
	for (int base = 0; base < ncells; base += SIFT_VEC_LEN)
	{
		const uint16 chunk = (uint16) Min(ncells - base, SIFT_VEC_LEN);

		for (uint16 r = 0; r < chunk; r++)
			init_cell[r] = base + r;
		fold_star_stage(&ctx, 0, chunk, init_cell, NULL);
	}
	return true;
}

/* The cells that pass the tests of the granule folded into the groups; false, with nothing folded, when a set of distinct values it needs is one the cube left out or a cell has no state of an aggregate */
bool
sift_agg_preagg_fold_cells(SiftAggPreagg *pa, const PartBind *pb, const SiftF2GranOffer *o, const SiftPreaggGran *gran)
{
	const SiftPreaggCubeDesc *cd = &pb->pp->cube[pb->cube];
	const int	naggs = pa->spec->naggs;
	const uint32 need = Max(gran->ncells, 1);
	int		   *cells;
	int			ncells = 0;
	AggAcc	   *acc;
	DistSet   **sets = NULL;

	if (gran->pruned_all)
		return true;
	if (gran->soa != NULL)
		return sift_agg_preagg_fold_soa(pa, pb, o, gran->soa);

	if (need > pa->fold_cap)
	{
		MemoryContext owner = GetMemoryChunkContext(pa);
		const uint32 ncap = Max(need, pa->fold_cap * 2);
		int		   *nc = MemoryContextAlloc(owner, ncap * sizeof(int));
		AggAcc	   *na = MemoryContextAlloc(owner, (Size) ncap * Max(naggs, 1) * sizeof(AggAcc));

		if (pa->fold_cells != NULL)
			pfree(pa->fold_cells);
		if (pa->fold_acc != NULL)
			pfree(pa->fold_acc);
		pa->fold_cells = nc;
		pa->fold_acc = na;
		pa->fold_cap = ncap;
		SIFT_PREAGG_RSTAT(fold_scratch_allocs);
	}
	cells = pa->fold_cells;
	acc = pa->fold_acc;
	for (uint32 c = 0; c < gran->ncells; c++)
	{
		const SiftPreaggGroupHdr *grp = sift_pag_group(cd, gran->cells, c);
		uint32		mult = 1;

		CHECK_FOR_INTERRUPTS();
		if (grp->row_count == 0 || !sift_agg_preagg_cell_passes(pb, cd, o, grp))
			continue;
		if (pb->scope.mode != SIFT_PSCOPE_NONE)
		{
			mult = sift_agg_preagg_scope_cell_mult(&pb->scope, cd, pb->dict, grp);
			if (mult == 0)
				continue;
		}
		if (!cell_acc(pb, pa->spec, cd, gran, c, grp, &acc[ncells * naggs]))
			return false;
		if (!sift_agg_preagg_scope_scale_cell(&pb->scope, pa->spec, &acc[ncells * naggs], mult))
			return false;
		cells[ncells++] = (int) c;
	}
	if (pb->has_dist)
	{
		sets = palloc0(naggs * sizeof(DistSet *));
		for (int j = 0; j < naggs; j++)
			if (pb->agg[j].src == ASRC_DIST || pb->agg[j].src == ASRC_DIM_DIST)
			{
				for (int p = 0; p < j; p++)
					if (sets[p] != NULL && pb->agg[p].src == pb->agg[j].src &&
						pb->agg[p].idx == pb->agg[j].idx && pb->agg[p].dist_kind == pb->agg[j].dist_kind)
					{
						sets[j] = sets[p];
						break;
					}
				if (sets[j] == NULL)
				{
					sets[j] = palloc(Max(ncells, 1) * sizeof(DistSet));
					if (!read_dist(pa, pb, gran, cells, ncells, j, sets[j]))
						return false;
				}
			}
	}
	if (pa->spec->ext != NULL)
		return fold_star_cells(pa, pb, cd, gran, cells, ncells, acc, sets);
	sift_agg_preagg_merge_cells(pa, pb, gran, cells, ncells, acc);
	for (int j = 0; sets != NULL && j < naggs; j++)
		if (sets[j] != NULL)
			merge_dist(pa, pb, cd, gran, cells, ncells, j, sets[j]);
	return true;
}
