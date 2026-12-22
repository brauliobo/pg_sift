#include "core/host.h"
#include "core/steps.h"
#include "core/bounds.h"
#include "core/cmp.h"

#include "col/f2/cache_int.h"
#include "core/cachebudget.h"

typedef struct CardOldRef
{
	MemoryContextCallback cb;
	MemoryContext card_cx;
	uint32	   *card_refs;
} CardOldRef;

static void
card_old_ref_cb(void *arg)
{
	CardOldRef *r = (CardOldRef *) arg;

	sift_plan_card_cx_release(r->card_cx, r->card_refs);
}

/* Another statement may still read the view: it joins card_old, which the last unpin frees */
static void
retire_card(SiftPlanSnapshot *s)
{
	if (s->card_refs != NULL)
	{
		CardOldRef *r;

		if (s->card_old == NULL)
			s->card_old = sift_cache_create_context_in(s->cx, "sift cache card old");
		r = MemoryContextAlloc(s->card_old, sizeof(CardOldRef));
		r->cb.func = card_old_ref_cb;
		r->cb.arg = r;
		r->card_cx = s->card_cx;
		r->card_refs = s->card_refs;
		MemoryContextRegisterResetCallback(s->card_old, &r->cb);
		return;
	}
	if (s->card_old == NULL)
		s->card_old = s->card_cx;
	else
		sift_cache_adopt_in(s->card_cx, s->card_old);
}

bool
sift_plan_card_built(const SiftPlanSnapshot *snap, uint32 schema_hash)
{
	return snap->card_built && snap->card_schema_hash == schema_hash;
}

const struct SiftCardStatsView *
sift_plan_card_get(const SiftPlanSnapshot *snap)
{
	return snap->card_view;
}

void
sift_plan_card_put(const SiftPlanSnapshot *snap, struct SiftCardStatsView *view, MemoryContext card_cx,
				   uint32 schema_hash, const SiftPlanCardPart *sampled, int nsampled)
{
	SiftPlanSnapshot *s = (SiftPlanSnapshot *) snap;

	if (card_cx != NULL)
		sift_cache_adopt_in(card_cx, s->cx);
	if (s->card_cx != NULL && s->pins > 1)
		retire_card(s);
	else
		sift_plan_card_cx_release(s->card_cx, s->card_refs);
	s->card_view = view;
	s->card_cx = card_cx;
	s->card_refs = NULL;
	s->card_built = true;
	s->card_schema_hash = schema_hash;
	s->card_version = s->manifest_version;
	s->card_live_rows = s->total_rows - Min(s->total_dead, s->total_rows);
	s->card_nparts = 0;
	for (int i = 0; i < s->npartitions; i++)
		s->card_nparts += s->partlists[i].nparts;
	s->card_nsampled = Min(nsampled, (int) lengthof(s->card_sampled));
	if (s->card_nsampled > 0)
		memcpy(s->card_sampled, sampled, s->card_nsampled * sizeof(SiftPlanCardPart));
	sift_plan_snapshot_account(s);
}

static int
scope_position(const SiftPlanSnapshot *s, int ord)
{
	int			lo = 0, hi = s->nscopes;

	if (hi == 0)
		return ord == 0 ? 0 : -1;
	SIFT_BISECT(int, m, lo, hi, (SIFT_STEP(SCOPE_MAP_COMPARE), s->scopes[m].scope_ord < ord));
	SIFT_STEP(SCOPE_MAP_COMPARE);
	return lo < s->nscopes && s->scopes[lo].scope_ord == ord ? lo : -1;
}

static void
copy_scope_dims(bool *dst_em, bool *dst_dsets, int *dst_ndims, SiftScopeLayoutDim *dst_dims, int *dst_nrollups, SiftScopeLayoutRollup *dst_rollups,
				bool src_em, bool src_dsets, int src_ndims, const SiftScopeLayoutDim *src_dims, int src_nrollups, const SiftScopeLayoutRollup *src_rollups)
{
	*dst_em = src_em;
	*dst_dsets = src_dsets;
	*dst_ndims = src_ndims;
	memcpy(dst_dims, src_dims, sizeof(SiftScopeLayoutDim) * SIFT_SCOPE_LAYOUT_DIMS);
	*dst_nrollups = src_nrollups;
	memcpy(dst_rollups, src_rollups, sizeof(SiftScopeLayoutRollup) * SIFT_SCOPE_LAYOUT_ROLLUPS);
}

bool
sift_plan_scope_map_get(const SiftPlanSnapshot *snap, int ord, uint64 meta_gen, uint32 *schema_hash, SiftScopeMapMeasures *out, SiftF2ScopeLayout *dims_out, bool *has_base_bins_out, SiftScopeBaseBins *base_bins_out)
{
	sift_phase_visit(sift_resource_id(core_cache_eviction, plan_scope_map_get_visits, count));
	if (snap->scope_maps == NULL)
		return false;
	int i = scope_position(snap, ord);
	if (i >= 0)
	{
		const SiftPlanScopeMap *m = &snap->scope_maps[i];

		if (m->loaded && m->scope_ord == ord && m->meta_gen == meta_gen)
		{
			*schema_hash = m->schema_hash;
			*out = m->maps;
			if (dims_out != NULL)
			{
				copy_scope_dims(&dims_out->has_entity_month, &dims_out->has_dsets, &dims_out->ndims, dims_out->dims, &dims_out->nrollups, dims_out->rollups,
								m->has_entity_month, m->has_dsets, m->ndims, m->dims, m->nrollups, m->rollups);
				dims_out->has_em_day_masks = m->has_em_day_masks;
				dims_out->nlist_cubes = m->nlist_cubes;
				memcpy(dims_out->list_cubes, m->list_cubes, sizeof(dims_out->list_cubes));
				dims_out->ring_cols = NULL;
				for (int q = 0; q < m->nrings; q++)
					dims_out->ring_cols = bms_add_member(dims_out->ring_cols, m->ring_cols[q]);
			}
			if (has_base_bins_out != NULL)
				*has_base_bins_out = m->has_base_bins;
			if (base_bins_out != NULL)
				*base_bins_out = m->base_bins;
			return true;
		}
	}
	return false;
}

static void
fill_scope_map(SiftPlanScopeMap *dst, int ord, uint64 meta_gen, uint32 schema_hash, const SiftScopeMapMeasures *maps, const SiftF2ScopeLayout *dims, bool has_base_bins, const SiftScopeBaseBins *base_bins)
{
	*dst = (SiftPlanScopeMap) {.scope_ord = (uint16) ord,.loaded = true,.meta_gen = meta_gen,
	.schema_hash = schema_hash,.maps = *maps,.has_base_bins = has_base_bins};
	if (base_bins != NULL)
		dst->base_bins = *base_bins;
	if (dims != NULL)
	{
		copy_scope_dims(&dst->has_entity_month, &dst->has_dsets, &dst->ndims, dst->dims, &dst->nrollups, dst->rollups,
						dims->has_entity_month, dims->has_dsets, dims->ndims, dims->dims, dims->nrollups, dims->rollups);
		dst->has_em_day_masks = dims->has_em_day_masks;
		dst->nlist_cubes = dims->nlist_cubes;
		memcpy(dst->list_cubes, dims->list_cubes, sizeof(dst->list_cubes));
		for (int c = -1; (c = bms_next_member(dims->ring_cols, c)) >= 0 && dst->nrings < SIFT_SCOPE_TOPK_RINGS_CAP;)
			dst->ring_cols[dst->nrings++] = c;
	}
}

void
sift_plan_scope_map_put(const SiftPlanSnapshot *snap, int ord, uint64 meta_gen, uint32 schema_hash, const SiftScopeMapMeasures *maps, const SiftF2ScopeLayout *dims, bool has_base_bins, const SiftScopeBaseBins *base_bins)
{
	sift_phase_visit(sift_resource_id(core_cache_eviction, plan_scope_map_put_visits, count));
	SiftPlanSnapshot *s = (SiftPlanSnapshot *) snap;
	const int	n = s->nscopes > 0 ? s->nscopes : (ord == 0 ? 1 : 0);

	if (n <= 0)
		return;
	if (s->scope_maps == NULL)
	{
		s->scope_maps = MemoryContextAllocZero(s->cx, n * sizeof(SiftPlanScopeMap));
		s->nscope_maps = n;
		sift_plan_snapshot_account(s);
	}
	int i = scope_position(s, ord);

	if (i >= 0)
		fill_scope_map(&s->scope_maps[i], ord, meta_gen, schema_hash, maps, dims, has_base_bins, base_bins);
}

bool
sift_plan_preagg_get(const SiftPlanSnapshot *snap, uint64 part_gen, BlockNumber header_blk, uint32 schema_hash,
					 int nphys, int *ncubes, const SiftPreaggCubeDesc **cubes, const int16 **phys,
					 uint64 *cov_loaded, const double **cov)
{
	const SiftPlanPreagg *pa = snap->preagg;

	if (pa == NULL || pa->part_gen != part_gen || pa->header_blk != header_blk || pa->schema_hash != schema_hash ||
		(pa->phys != NULL && pa->nphys != nphys))
		return false;
	*ncubes = pa->ncubes;
	*cubes = pa->cube;
	*phys = pa->phys;
	*cov_loaded = pa->cov_loaded;
	*cov = pa->cov;
	return true;
}

void
sift_plan_preagg_put(const SiftPlanSnapshot *snap, uint64 part_gen, BlockNumber header_blk, uint32 schema_hash,
					 int ncubes, const SiftPreaggCubeDesc *cubes, const int16 *phys, int nphys,
					 uint64 cov_loaded, const double *cov)
{
	SiftPlanSnapshot *s = (SiftPlanSnapshot *) snap;
	SiftPlanPreagg *old = s->preagg;
	SiftPlanPreagg *pa;

	pa = MemoryContextAllocZero(s->cx, sizeof(*pa));
	pa->part_gen = part_gen;
	pa->header_blk = header_blk;
	pa->schema_hash = schema_hash;
	pa->ncubes = Min(ncubes, SIFT_PREAGG_MAX_CUBES);
	pa->cov_loaded = cov_loaded;
	if (pa->ncubes > 0 && cubes != NULL)
		memcpy(pa->cube, cubes, (Size) pa->ncubes * sizeof(*cubes));
	if (cov != NULL)
		memcpy(pa->cov, cov, sizeof(pa->cov));
	if (phys != NULL && nphys > 0)
	{
		pa->nphys = nphys;
		pa->phys = MemoryContextAlloc(s->cx, (Size) nphys * sizeof(int16));
		memcpy(pa->phys, phys, (Size) nphys * sizeof(int16));
	}
	s->preagg = pa;
	if (old != NULL)
	{
		if (old->phys != NULL)
			pfree(old->phys);
		pfree(old);
	}
	sift_plan_snapshot_account(s);
}

void
sift_plan_preagg_set_cov(const SiftPlanSnapshot *snap, uint64 part_gen, BlockNumber header_blk, uint32 schema_hash, int cube, double cov)
{
	SiftPlanPreagg *pa = snap->preagg;

	if (pa != NULL && pa->part_gen == part_gen && pa->header_blk == header_blk && pa->schema_hash == schema_hash &&
		cube >= 0 && cube < pa->ncubes)
	{
		pa->cov[cube] = cov;
		pa->cov_loaded |= UINT64_C(1) << cube;
	}
}
