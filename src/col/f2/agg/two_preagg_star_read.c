/*
 * col/f2/agg/two_preagg_star_read.c - read only the stored cells a two-level star can keep: the
 * star's fact predicates bound the cube dimensions they name, and each value of an integer IN
 * list becomes its own span, so the SoA reader skips every block of cells of other entities.
 */
#include "postgres.h"

#include "common/hashfn.h"

#include "col/f2/agg/preagg.h"
#include "col/f2/agg/two_preagg_int.h"
#include "col/f2/preagg/v2_soa.h"
#include "core/cmp.h"
#include "core/memtrack.h"

/* The distinct values of an integer IN list in order, sorted once a run per predicate */
static const int64 *
in_values(TwoPreaggCtx *ctx, int k, uint16 *n_out)
{
	const SiftColPred *p = &ctx->u->ps.pred[k];

	if (ctx->star_in == NULL)
		ctx->star_in = MemoryContextAllocZero(ctx->gcx, sizeof(TwoStarIn) * ctx->u->ps.npred);
	if (ctx->star_in[k].src != p->vals || ctx->star_in[k].nsrc != p->nvals)
	{
		const Size	bytes = sizeof(int64) * (Size) p->nvals;
		int64	   *v;

		if (sift_mem_would_exceed(&ctx->validation_mem, bytes))
			return NULL;
		v = sift_mem_alloc(&ctx->validation_mem, ctx->validation_mem.root_cx, bytes);
		for (int i = 0; i < p->nvals; i++)
			v[i] = p->vals[i].v.i;
		ctx->star_in[k] = (TwoStarIn) {.src = p->vals,.nsrc = p->nvals,.vals = v,
			.n = (uint16) sift_i64_sort_unique(v, (uint32) p->nvals)};
	}
	*n_out = ctx->star_in[k].n;
	return ctx->star_in[k].vals;
}

static uint64
spec_key(const SiftPreaggCubeDesc *cd, const SiftPreaggReadSpec *spec)
{
	uint64		h = spec->bound_mask;

	for (int d = 0; d < cd->ndims; d++)
	{
		const SiftPreaggDimBound *b = &spec->dim_bound[d];
		const int64 head[] = {b->has_lo, b->lo, b->has_hi, b->hi, b->require_nonnull, b->require_null, b->nspans};

		if (!(spec->bound_mask & (1u << d)))
			continue;
		h = hash_bytes_extended((const unsigned char *) head, sizeof(head), h);
		if (b->nspans > 0)
			h = hash_bytes_extended((const unsigned char *) b->span_lo, sizeof(int64) * b->nspans, h);
	}
	return h | 1;
}

/*
 * The read of a granule's cells bounded by the star's fact predicates, NULL to read them all.
 * Every bounded predicate is also checked on each cell, so a skipped block holds no cell that
 * passes. *key names the bounds for the shared payload cache, 0 for an unbounded read.
 */
const SiftPreaggReadSpec *
two_preagg_star_read_spec(TwoPreaggCtx *ctx, const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd,
						  SiftPreaggReadSpec *spec, uint64 *key)
{
	const TwoPartBind *pb = &ctx->pb;

	*key = 0;
	if (o->rows_pass)
		return NULL;
	memset(spec, 0, sizeof(*spec));
	for (int k = 0; k < ctx->u->ps.npred; k++)
	{
		const SiftColPred *p = &ctx->u->ps.pred[k];
		const int	d = pb->eb.pred_dim[k];
		SiftPreaggDimBound *b;

		if (d < 0)
			continue;
		sift_agg_preagg_apply_pred_bound(cd, pb->dict, d, p, spec);
		b = &spec->dim_bound[d];
		if (p->op == SIFT_COLOP_IN && cd->dim_kind[d] == SIFT_PDIM_INT64 && b->nspans == 0 &&
			p->nvals > 1 && p->nvals <= PG_UINT16_MAX)
		{
			const int64 *vals = in_values(ctx, k, &b->nspans);

			if (vals != NULL)
				b->span_lo = b->span_hi = vals;
		}
	}
	if (spec->bound_mask == 0)
		return NULL;
	spec->dim_mask = PG_UINT16_MAX;
	spec->meas_mask = PG_UINT16_MAX;
	spec->sketch_mask = PG_UINT16_MAX;
	spec->dist_mask = PG_UINT64_MAX;
	spec->need_bins = true;
	spec->need_fact = true;
	*key = spec_key(cd, spec);
	return spec;
}
