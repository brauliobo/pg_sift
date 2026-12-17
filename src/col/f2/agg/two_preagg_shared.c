/*
 * col/f2/agg/two_preagg_shared.c - shared physical scan coordinator across compatible Sift Two-Level Aggregate arms:
 * visits each source granule once and reads each (index, gen, cube, granule) payload once across all arms in a cohort.
 */
#include "postgres.h"

#include "catalog/pg_statistic.h"
#include "port/pg_bitutils.h"
#include "storage/bufmgr.h"
#include "utils/memutils.h"
#include "utils/syscache.h"

#include "agg/vexpr/str.h"
#include "col/f2/agg/preagg_source.h"
#include "col/f2/agg/two_preagg.h"
#include "col/f2/agg/two_preagg_derived.h"
#include "col/f2/agg/two_preagg_int.h"
#include "core/hash.h"
#include "core/memtrack.h"

const SiftPreaggDistRef *
two_preagg_dist_ref(const SiftPreaggCubeDesc *cd, const SiftPreaggGroupHdr *grp, int d, int b)
{
	return cd->bin_meas != 0 ? sift_pag_bin_dist(cd, grp, d, b) : sift_pag_dist(cd, grp, d);
}

uint32
two_preagg_dist_cap(const TwoPartBind *pb, int j)
{
	return pb->dist_str[j] ? Max(pb->ddict[pb->dist[j]].d.n, SIFT_PAG_DIST_LIST_MAX) : SIFT_PAG_DIST_PACKED_MAX;
}

bool
two_preagg_month_matches(const TwoPreaggCtx *ctx, const TwoPartBind *pb, const SiftPreaggGroupHdr *grp,
						 uint32 *rows, uint32 *nmatch)
{
	const int	d = pb->eb.range_month_dim;

	return !((grp->dim_null_mask >> d) & 1) &&
		sift_agg_preagg_cell_range_matches(ctx->u->pipe->dim[ctx->range_dim], &pb->pp->cube[pb->cube], grp, d, true,
										   ctx->rpay, ctx->outer_spec->nkeys, rows, nmatch) && *nmatch > 0;
}

bool
two_preagg_has_viable_stored(const TwoPreaggCtx *ctx)
{
	int			idx = 0;

	foreach_ptr(SiftPreaggStored, stored, ctx->stored)
	{
		if (!stored->rejected && (idx >= 64 || !((ctx->stored_rejected_mask >> idx) & 1)))
			return true;
		idx++;
	}
	return false;
}

uint32
two_preagg_dist_capacity(const SiftPreaggDistRef *ref)
{
	switch (ref->mode & SIFT_PDIST_MODE_MASK)
	{
		case SIFT_PDIST_U32_LIST:
			return ref->len / sizeof(uint32);
		case SIFT_PDIST_I64_LIST:
			return ref->count;
		case SIFT_PDIST_INLINE_I64:
		case SIFT_PDIST_INLINE_U32:
			return 1;
		case SIFT_PDIST_I64_DELTA:
		case SIFT_PDIST_I64_DELTA_C:
			return ref->count != 0 ? ref->count : Min(ref->len, SIFT_PAG_DIST_PACKED_MAX);
		case SIFT_PDIST_I64_FIXED:
			return Min(ref->len / sizeof(int64), SIFT_PAG_DIST_PACKED_MAX);
		case SIFT_PDIST_DICT_BM:
			return (uint32) ref->len * 8;
		default:
			return 0;
	}
}

void
two_preagg_init_dist(TwoFoldGran *f, const SiftPreaggCubeDesc *cd, const TwoPreaggCtx *ctx)
{
	const int	nb = cd->bin_meas != 0 ? TWO_DIST_BINS : 1;

	memset(f->set_slot, -1, sizeof(f->set_slot));
	for (int j = 0; j < ctx->plan->naggs; j++)
		if (f->bind.dist_mode[j] == DIST_SRC_LIST)
		{
			const int	d = f->bind.dist[j];

			for (int b = 0; b < nb; b++)
				if ((cd->bin_meas == 0 || ((f->bind.bin_mask[j] >> b) & 1)) && f->set_slot[d][b] < 0)
				{
					SIFT_INVARIANT(f->nsets < lengthof(f->input), "each distinct column and bin has one slot");
					f->input[f->nsets] = (TwoDistInput) {.dim = d,.bin = b,.cap = two_preagg_dist_cap(&f->bind, j)};
					f->set_slot[d][b] = f->nsets++;
				}
		}
}

uint64
two_preagg_read_dist(TwoFoldGran *f, const SiftPreaggCubeDesc *cd, uint64 budget, uint64 *nvalues)
{
	uint64		lo = UINT64_MAX,
				hi = 0,
				used = 0;

	for (uint32 si = 0; f->nsets != 0 && si < f->nsel; si++)
	{
		const uint32 c = f->sel[si];
		const SiftPreaggGroupHdr *grp = sift_pag_group(cd, f->gran.cells, c);

		for (int k = 0; k < f->nsets; k++)
		{
			const TwoDistInput *in = &f->input[k];
			const SiftPreaggDistRef *ref;

			if (f->shared_dist[k] != NULL)
				continue;
			ref = two_preagg_dist_ref(cd, grp, in->dim, in->bin);
			if ((ref->mode & SIFT_PDIST_MODE_MASK) == SIFT_PDIST_EMPTY)
				continue;
			*nvalues += Min(in->cap, two_preagg_dist_capacity(ref));
			if (ref->len > 0)
			{
				lo = Min(lo, ref->off);
				hi = Max(hi, (uint64) ref->off + ref->len);
				used += ref->len;
			}
		}
	}
	if (used == 0 || hi - lo > Min(budget, Max(used * 4, (uint64) BLCKSZ)) || !AllocSizeIsValid(hi - lo))
		return 0;
	f->dist_off = lo;
	f->dist_bytes = sift_preagg_dist_span_read(f->gran.rel, f->gran.pp, lo, hi - lo);
	return hi - lo;
}

void
two_preagg_bind_part(TwoPreaggCtx *ctx, const SiftF2GranOffer *o)
{
	uint64		len;
	MemoryContext old;

	if (ctx->shared != NULL)
		two_preagg_shared_flush(ctx->shared);
	else
		two_preagg_batch_flush(ctx);
	MemoryContextReset(ctx->part_cx);
	old = MemoryContextSwitchTo(ctx->part_cx);
	ctx->exceptions = sift_part_read_section(o->rel, o->part, SEC_VARIANT_EXC, &len);
	ctx->nexceptions = ctx->exceptions != NULL ? (int) (len / sizeof(*ctx->exceptions)) : 0;
	MemoryContextSwitchTo(old);
	ctx->part_gen = o->desc->part_gen;
	ctx->bound = false;
}

bool
sift_agg_unnest_two_level(const SiftAggSpec *outer_spec, SiftAggGroup *outer_group,
						  const SiftTwoCellsPlan *plan, const SiftAggSpec *inner_spec,
						  SiftAggGroup *inner_group, Relation heap, Relation index,
						  ScanKey keys, int nkeys, Snapshot snap,
						  const struct SiftScopeRouter *router, SiftAggScanStats *stats,
						  struct SiftAggStarRun *star, bool *used_fallback)
{
	const SiftTwoExtPlan *ext = ((const SiftTwoExtPlan *) plan)->magic == SIFT_TWO_EXT_MAGIC
		? (const SiftTwoExtPlan *) plan : NULL;
	bool		ok;
	UnRun		run;
	TwoPreaggCtx ctx;

	StaticAssertStmt(offsetof(SiftTwoExtPlan, base) == 0, "SiftTwoExtPlan.base must be first");
	*used_fallback = false;
	if (!two_preagg_ctx_init(&ctx, &run, outer_spec, outer_group, plan, ext, inner_spec, inner_group,
							 heap, index, keys, nkeys, snap, router, stats, star, NIL, NULL))
		return false;
	PG_TRY();
	{
		ok = two_preagg_pull(&ctx, snap, used_fallback);
	}
	PG_FINALLY();
	{
		two_preagg_ctx_finish(&ctx);
	}
	PG_END_TRY();
	return ok;
}

typedef struct TwoSharedPayload
{
	Oid			relid;
	uint64		part_gen;
	int			cube;
	uint32		slot;
	SiftPreaggGran gran;
} TwoSharedPayload;

typedef struct TwoSharedSelEntry
{
	Oid			relid;
	uint64		part_gen;
	int			cube;
	uint32		slot;
	int			nn_meas;
	bool		is_list;
	bool		use_vq_cells;
	bool		partial;
	int			nmonths;
	uint64		mapped_notnull;
	TwoSharedSel *sel;
} TwoSharedSelEntry;

typedef struct TwoSharedCompEntry
{
	Oid			relid;
	uint64		part_gen;
	int			comp_cube;
	uint32		slot;
	int			filter_dim;
	int			ndims;
	int			dim_map[SIFT_PREAGG_MAX_DIMS];
	TwoSharedComp *comp;
} TwoSharedCompEntry;

typedef struct TwoSharedDimEntry
{
	Oid			relid;
	uint64		part_gen;
	int			cube;
	uint32		slot;
	int			dim;
	uint8		vec_type;
	bool		is_month;
	uint8		month_unit;
	bool		month_shifted;
	int64		cal_stride;
	Oid			cal_typid;
	bool		cal_date_source;
	Interval	month_shift;
	TwoSharedDim *d;
} TwoSharedDimEntry;

typedef struct TwoSharedDistEntry
{
	Oid			relid;
	uint64		part_gen;
	int			cube;
	uint32		slot;
	uint8		dim;
	uint8		bin;
	uint32		cap;
	const TwoSharedSel *ssel;
	TwoSharedDist *d;
} TwoSharedDistEntry;

typedef struct TwoSharedPartEntry
{
	Oid			relid;
	uint64		derived_gen;
	const SiftPart *part;
	SiftDerivedListPart *derived;
	const SiftPreaggPart *pp;
} TwoSharedPartEntry;

struct TwoSharedScan
{
	TwoPreaggCtx *ctxs;
	int			narms;
	int			lead_idx;
	bool	   *active;
	bool	   *missed;
	struct TwoGranSet **served;
	SiftTwoCoverage *cov;
	bool		deferred_stream;
	bool		allow_bail_all;
	bool		bailed_all;
	uint64	  **whole_gens;
	int		   *whole_n;
	int		   *whole_cap;
	uint32	  **whole_ht;
	uint32	   *whole_hmask;
	TwoSharedPayload cache[16];
	int			ncache;
	TwoSharedSelEntry sel_cache[16];
	int			nsel_cache;
	TwoSharedCompEntry comp_cache[16];
	int			ncomp_cache;
	TwoSharedDimEntry dim_cache[32];
	int			ndim_cache;
	TwoSharedDistEntry dist_cache[32];
	int			ndist_cache;
	TwoSharedPartEntry part_cache[16];
	int			npart_cache;
	MemoryContext cache_cx;
	MemoryContext span_cx;
	MemoryContext part_cx;
};

static bool
arm_whole_done(const TwoSharedScan *sh, int i, uint64 gen)
{
	const uint32 *ht = sh->whole_ht[i];
	uint32		mask,
				at;

	if (sh->whole_n[i] == 0 || ht == NULL)
		return false;
	mask = sh->whole_hmask[i];
	at = (uint32) sift_fmix64(gen) & mask;
	while (ht[at] != 0)
	{
		if (sh->whole_gens[i][ht[at] - 1] == gen)
			return true;
		at = (at + 1) & mask;
	}
	return false;
}

static void
arm_whole_add(TwoSharedScan *sh, int i, uint64 gen)
{
	uint32		at;

	if (arm_whole_done(sh, i, gen))
		return;
	if (sh->whole_n[i] == sh->whole_cap[i])
	{
		const int	ncap = Max(sh->whole_cap[i] * 2, 8);

		sh->whole_gens[i] = sh->whole_gens[i] != NULL
			? repalloc_array(sh->whole_gens[i], uint64, ncap)
			: palloc_array(uint64, ncap);
		sh->whole_cap[i] = ncap;
	}
	if (sh->whole_ht[i] == NULL || (uint32) (sh->whole_n[i] + 1) * 2 > sh->whole_hmask[i] + 1)
	{
		const uint32 hcap = pg_nextpower2_32(Max((uint32) (sh->whole_n[i] + 1) * 4, 16u));
		uint32	   *ht = palloc0_array(uint32, hcap);
		const uint32 mask = hcap - 1;

		for (int k = 0; k < sh->whole_n[i]; k++)
		{
			uint32		pos = (uint32) sift_fmix64(sh->whole_gens[i][k]) & mask;

			while (ht[pos] != 0)
				pos = (pos + 1) & mask;
			ht[pos] = (uint32) (k + 1);
		}
		if (sh->whole_ht[i] != NULL)
			pfree(sh->whole_ht[i]);
		sh->whole_ht[i] = ht;
		sh->whole_hmask[i] = mask;
	}
	sh->whole_gens[i][sh->whole_n[i]] = gen;
	at = (uint32) sift_fmix64(gen) & sh->whole_hmask[i];
	while (sh->whole_ht[i][at] != 0)
		at = (at + 1) & sh->whole_hmask[i];
	sh->whole_ht[i][at] = (uint32) (++sh->whole_n[i]);
}

bool
two_preagg_shared_open_part(TwoSharedScan *shared, Relation rel, Snapshot snap,
							const SiftPreaggStored *stored, const SiftDerivedRecord *record,
							const SiftPart **part_out, SiftDerivedListPart **derived_out,
							const SiftPreaggPart **pp_out)
{
	const Oid	relid = RelationGetRelid(rel);
	const uint64 gen = record->link.derived_gen;
	MemoryContext old;
	SiftPart   *part;
	SiftDerivedListPart *dlp;
	const SiftPreaggPart *pp = NULL;

	if (shared == NULL || record == NULL)
		return false;
	for (int i = 0; i < shared->npart_cache; i++)
		if (shared->part_cache[i].relid == relid && shared->part_cache[i].derived_gen == gen)
		{
			*part_out = shared->part_cache[i].part;
			*derived_out = shared->part_cache[i].derived;
			*pp_out = shared->part_cache[i].pp;
			return true;
		}
	if (shared->npart_cache >= lengthof(shared->part_cache))
		return false;
	old = MemoryContextSwitchTo(shared->part_cx);
	part = sift_part_open_desc(rel, &record->part, SIFT_DERIVED_PART_ID);
	part->read_page = palloc0(sizeof(SiftPartReadPage));
	dlp = sift_derived_list_open_query(rel, part);
	if (dlp != NULL)
	{
		sift_derived_apply_lookup_cert(stored != NULL ? &stored->ledger : NULL, record,
									   &dlp->hdr.entity_stamp, &dlp->hdr.lookup_stamp);
		dlp->lookup_stale = !sift_derived_list_mvcc_ok(dlp, snap);
		if (dlp->lookup_stale && !sift_derived_list_mvcc_bypass(dlp, snap))
		{
			sift_derived_list_close(dlp);
			dlp = NULL;
		}
	}
	if (dlp != NULL)
		pp = dlp->preagg;
	else
		pp = sift_preagg_part_open(rel, part);
	MemoryContextSwitchTo(old);
	shared->part_cache[shared->npart_cache++] = (TwoSharedPartEntry) {
		.relid = relid,.derived_gen = gen,.part = part,.derived = dlp,.pp = pp
	};
	*part_out = part;
	*derived_out = dlp;
	*pp_out = pp;
	return true;
}

void
two_preagg_shared_read_gran(TwoSharedScan *shared, Relation rel, uint64 part_gen,
							const SiftPreaggPart *pp, int cube, uint32 slot, SiftPreaggGran *out)
{
	const Oid	relid = RelationGetRelid(rel);

	for (int i = 0; i < shared->ncache; i++)
		if (shared->cache[i].relid == relid && shared->cache[i].part_gen == part_gen &&
			shared->cache[i].cube == cube && shared->cache[i].slot == slot)
		{
			*out = shared->cache[i].gran;
			SIFT_PREAGG_RSTAT(payload_cache_hits);
			return;
		}
	if (shared->ncache < lengthof(shared->cache))
	{
		MemoryContext old = MemoryContextSwitchTo(shared->span_cx);
		bool		wrapped = false;

		sift_preagg_gran_read_view(rel, pp, cube, slot, out);
		if (out->span == NULL && out->cells != NULL)
		{
			SiftPreaggSpan *span = palloc(offsetof(SiftPreaggSpan, data));

			span->refs = 1;
			span->cap = 0;
			span->owned = out->cells;
			out->span = span;
			out->borrowed = true;
			wrapped = true;
		}
		MemoryContextSwitchTo(old);
		if (shared->ncache < lengthof(shared->cache))
		{
			if (!wrapped)
				sift_preagg_span_ref(out->span);
			shared->cache[shared->ncache++] = (TwoSharedPayload) {
				.relid = relid,.part_gen = part_gen,.cube = cube,.slot = slot,.gran = *out
			};
		}
	}
	else
		sift_preagg_gran_read_view(rel, pp, cube, slot, out);
}

static void
shared_reset_cache(TwoSharedScan *sh)
{
	while (sh->ncache > 0)
		sift_preagg_span_unref(sh->cache[--sh->ncache].gran.span);
	while (sh->nsel_cache > 0)
		two_shared_sel_unref(sh->sel_cache[--sh->nsel_cache].sel);
	while (sh->ncomp_cache > 0)
		two_shared_comp_unref(sh->comp_cache[--sh->ncomp_cache].comp);
	while (sh->ndim_cache > 0)
		two_shared_dim_unref(sh->dim_cache[--sh->ndim_cache].d);
	while (sh->ndist_cache > 0)
		two_shared_dist_unref(sh->dist_cache[--sh->ndist_cache].d);
	MemoryContextReset(sh->cache_cx);
}

static void
shared_flush_all(void *arg)
{
	TwoSharedScan *sh = arg;

	for (int i = 0; i < sh->narms; i++)
		if (sh->active[i])
			two_preagg_batch_flush(&sh->ctxs[i]);
}

void
two_preagg_shared_flush(TwoSharedScan *shared)
{
	shared_flush_all(shared);
}

TwoSharedSel *
two_preagg_shared_sel_get(TwoPreaggCtx *ctx, const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd,
						  const SiftPreaggGran *gran, Relation read_rel, uint64 read_gen, uint32 read_slot)
{
	TwoSharedScan *sh = ctx->shared;
	const TwoPartBind *pb = &ctx->pb;
	const Oid	relid = RelationGetRelid(read_rel);
	const uint64 mapped_nn = ctx->ext != NULL ? ctx->ext->mapped_notnull_elem_mask : 0;
	MemoryContext old;
	TwoSharedSel *s;
	uint32		nsel = 0;

	if (sh == NULL || ctx->eev != NULL || ctx->sp.entity_star != NULL || gran->ncells == 0)
		return NULL;
	for (int i = 0; i < sh->nsel_cache; i++)
	{
		const TwoSharedSelEntry *e = &sh->sel_cache[i];

		if (e->relid == relid && e->part_gen == read_gen && e->cube == pb->cube && e->slot == read_slot &&
			e->nn_meas == pb->nn_meas && e->is_list == pb->is_list &&
			e->use_vq_cells == ctx->use_vq_cells && e->partial == ctx->mplan.partial &&
			e->nmonths == ctx->mplan.nmonths && e->mapped_notnull == mapped_nn)
		{
			SIFT_PREAGG_RSTAT(shared_pass_hits);
			return e->sel;
		}
	}
	old = MemoryContextSwitchTo(sh->span_cx);
	s = palloc_object(TwoSharedSel);
	s->refs = 1;
	s->ncells = gran->ncells;
	s->pass = palloc_array(bool, gran->ncells);
	s->sel = palloc_array(uint32, gran->ncells);
	MemoryContextSwitchTo(old);
	for (uint32 c = 0; c < gran->ncells; c++)
	{
		const SiftPreaggGroupHdr *grp = sift_pag_group(cd, gran->cells, c);
		const bool	ok = grp->row_count != 0 && two_preagg_cell_passes(ctx, o, cd, grp);

		s->pass[c] = ok;
		if (ok)
			s->sel[nsel++] = c;
	}
	s->nsel = nsel;
	if (sh->nsel_cache < lengthof(sh->sel_cache))
		sh->sel_cache[sh->nsel_cache++] = (TwoSharedSelEntry) {
			.relid = relid,.part_gen = read_gen,.cube = pb->cube,.slot = read_slot,
			.nn_meas = pb->nn_meas,.is_list = pb->is_list,
			.use_vq_cells = ctx->use_vq_cells,.partial = ctx->mplan.partial,
			.nmonths = ctx->mplan.nmonths,.mapped_notnull = mapped_nn,.sel = s
		};
	return s;
}

TwoSharedComp *
two_preagg_shared_comp_get(TwoPreaggCtx *ctx, const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd,
						   Relation read_rel, uint64 read_gen, uint32 read_slot)
{
	TwoSharedScan *sh = ctx->shared;
	const TwoPartBind *pb = &ctx->pb;
	const Oid	relid = RelationGetRelid(read_rel);
	SiftPreaggGran comp_gran;
	MemoryContext old;
	TwoSharedComp *sc;

	if (sh == NULL)
		return NULL;
	for (int i = 0; i < sh->ncomp_cache; i++)
	{
		const TwoSharedCompEntry *e = &sh->comp_cache[i];

		if (e->relid == relid && e->part_gen == read_gen && e->comp_cube == pb->comp_cube &&
			e->slot == read_slot && e->filter_dim == pb->comp_filter_dim && e->ndims == cd->ndims &&
			memcmp(e->dim_map, pb->comp_dim_map, (Size) cd->ndims * sizeof(int)) == 0)
		{
			SIFT_PREAGG_RSTAT(shared_comp_hits);
			return e->comp;
		}
	}
	two_preagg_shared_read_gran(sh, read_rel, read_gen, pb->pp, pb->comp_cube, read_slot, &comp_gran);
	if (comp_gran.ncells == 0)
		return NULL;
	old = MemoryContextSwitchTo(sh->span_cx);
	sc = palloc_object(TwoSharedComp);
	sc->refs = 1;
	sc->gran = comp_gran;
	sift_preagg_span_ref(sc->gran.span);
	two_preagg_build_comp_index(pb, cd, &sc->gran, &sc->ix);
	MemoryContextSwitchTo(old);
	if (sh->ncomp_cache < lengthof(sh->comp_cache))
	{
		TwoSharedCompEntry *e = &sh->comp_cache[sh->ncomp_cache++];

		e->relid = relid;
		e->part_gen = read_gen;
		e->comp_cube = pb->comp_cube;
		e->slot = read_slot;
		e->filter_dim = pb->comp_filter_dim;
		e->ndims = cd->ndims;
		memcpy(e->dim_map, pb->comp_dim_map, (Size) cd->ndims * sizeof(int));
		e->comp = sc;
	}
	return sc;
}

TwoSharedDim *
two_preagg_shared_dim_get(TwoPreaggCtx *ctx, const SiftPreaggCubeDesc *cd, const SiftPreaggGran *gran,
						  const TwoPartBind *pb, Relation read_rel, uint64 read_gen, uint32 read_slot,
						  int dim, uint8 vec_type, bool is_month, const uint32 *sel, uint32 nsel)
{
	TwoSharedScan *sh = ctx->shared;
	const Oid	relid = RelationGetRelid(read_rel);
	const uint8 month_unit = is_month && ctx->ext != NULL ? (uint8) ctx->ext->month_unit : (uint8) SIFT_MUNIT_MONTH;
	const bool	month_shifted = is_month && ctx->ext != NULL && ctx->ext->month_shifted;
	const Interval month_shift = month_shifted ? ctx->ext->month_const_iv : (Interval) {0};
	MemoryContext old;
	TwoSharedDim *sd;

	if (sh == NULL || gran->ncells == 0 || dim < 0)
		return NULL;
	for (int i = 0; i < sh->ndim_cache; i++)
	{
		const TwoSharedDimEntry *e = &sh->dim_cache[i];

		if (e->relid == relid && e->part_gen == read_gen && e->cube == pb->cube && e->slot == read_slot &&
			e->dim == dim && e->vec_type == vec_type && e->is_month == is_month &&
			(!is_month || (e->month_unit == month_unit && e->month_shifted == month_shifted &&
						   e->cal_stride == pb->eb.cal_stride && e->cal_typid == pb->eb.cal_typid &&
						   e->cal_date_source == pb->eb.cal_date_source &&
						   e->month_shift.month == month_shift.month &&
						   e->month_shift.day == month_shift.day &&
						   e->month_shift.time == month_shift.time)))
		{
			SIFT_PREAGG_RSTAT(shared_dim_hits);
			return e->d;
		}
	}
	old = MemoryContextSwitchTo(sh->span_cx);
	sd = palloc_object(TwoSharedDim);
	sd->refs = 1;
	sd->ncells = gran->ncells;
	sd->ok = true;
	sd->vals = MemoryContextAllocAligned(sh->span_cx, (Size) gran->ncells * sizeof(TwoKeyValue), _Alignof(TwoKeyValue), 0);
	sd->valid = palloc0_array(uint8, gran->ncells);
	MemoryContextSwitchTo(old);
	for (uint32 si = 0; si < nsel; si++)
	{
		const uint32 c = sel[si];
		const SiftPreaggGroupHdr *grp = sift_pag_group(cd, gran->cells, c);

		if ((grp->dim_null_mask >> dim) & 1)
			continue;
		if (is_month)
		{
			int64		val;

			if (!two_preagg_cal_key(pb, grp, ctx->ext, false, 0, NULL, &val))
				continue;
			if (vec_type == SVEC_I32)
				((int32 *) sd->vals[c].words)[0] = (int32) val;
			else
				sd->vals[c].words[0] = (uint64) val;
			sd->valid[c] = 1;
		}
		else
		{
			const int64 value = cd->dim_kind[dim] == SIFT_PDIM_DATE_DAY
				? (int64) sift_agg_preagg_cell_day(cd, grp, dim) : grp->keys[dim];

			if (vec_type == SVEC_STRVIEW)
			{
				const SiftKeyDict *dict = &pb->dict[dim];

				if (value < 0 || value >= dict->d.n)
				{
					sd->ok = false;
					break;
				}
				sd->vals[c].str = sift_vstr_make(dict->d.bytes + dict->d.off[value],
												 dict->d.off[value + 1] - dict->d.off[value]);
			}
			else if (vec_type == SVEC_I32)
				((int32 *) sd->vals[c].words)[0] = (int32) value;
			else if (vec_type == SVEC_BOOL)
				((uint8 *) sd->vals[c].words)[0] = value != 0;
			else
				sd->vals[c].words[0] = (uint64) value;
			sd->valid[c] = 1;
		}
	}
	if (sh->ndim_cache < lengthof(sh->dim_cache))
		sh->dim_cache[sh->ndim_cache++] = (TwoSharedDimEntry) {
			.relid = relid,.part_gen = read_gen,.cube = pb->cube,.slot = read_slot,.dim = dim,
			.vec_type = vec_type,.is_month = is_month,.month_unit = month_unit,.month_shifted = month_shifted,
			.cal_stride = pb->eb.cal_stride,.cal_typid = pb->eb.cal_typid,.cal_date_source = pb->eb.cal_date_source,
			.month_shift = month_shift,.d = sd
		};
	return sd;
}

TwoSharedDist *
two_preagg_shared_dist_get(TwoPreaggCtx *ctx, const SiftPreaggCubeDesc *cd, const SiftPreaggGran *gran,
						   Relation read_rel, uint64 read_gen, uint32 read_slot,
						   uint8 dim, uint8 bin, uint32 cap, const TwoSharedSel *ssel, uint64 budget)
{
	TwoSharedScan *sh = ctx->shared;
	const Oid	relid = RelationGetRelid(read_rel);
	uint64		lo = UINT64_MAX,
				hi = 0,
				used = 0,
				nvalues = 0;
	uint8	   *bytes = NULL;
	MemoryContext old;
	TwoSharedDist *sd;
	uint32		off = 0;

	if (sh == NULL || ssel == NULL || ssel->nsel == 0)
		return NULL;
	for (int i = 0; i < sh->ndist_cache; i++)
	{
		const TwoSharedDistEntry *e = &sh->dist_cache[i];

		if (e->relid == relid && e->part_gen == read_gen && e->cube == ctx->pb.cube && e->slot == read_slot &&
			e->dim == dim && e->bin == bin && e->cap == cap && e->ssel == ssel)
		{
			SIFT_PREAGG_RSTAT(shared_dist_hits);
			return e->d;
		}
	}
	for (uint32 si = 0; si < ssel->nsel; si++)
	{
		const uint32 c = ssel->sel[si];
		const SiftPreaggGroupHdr *grp = sift_pag_group(cd, gran->cells, c);
		const SiftPreaggDistRef *ref = two_preagg_dist_ref(cd, grp, dim, bin);

		if ((ref->mode & SIFT_PDIST_MODE_MASK) == SIFT_PDIST_EMPTY)
			continue;
		nvalues += Min(cap, two_preagg_dist_capacity(ref));
		if (ref->len > 0)
		{
			lo = Min(lo, ref->off);
			hi = Max(hi, (uint64) ref->off + ref->len);
			used += ref->len;
		}
	}
	if ((used == 0 && nvalues == 0) ||
		(used > 0 && (hi - lo > Min(budget, Max(used * 4, (uint64) BLCKSZ)) || !AllocSizeIsValid(hi - lo))) ||
		!AllocSizeIsValid(Max(nvalues, 1) * sizeof(int64)))
		return NULL;
	if (used > 0)
		bytes = sift_preagg_dist_span_read(gran->rel, gran->pp, lo, hi - lo);
	old = MemoryContextSwitchTo(sh->span_cx);
	sd = palloc_object(TwoSharedDist);
	sd->refs = 1;
	sd->ncells = gran->ncells;
	sd->sets = palloc0_array(TwoDistSet, gran->ncells);
	sd->values = palloc_array(int64, Max(nvalues, 1));
	MemoryContextSwitchTo(old);
	for (uint32 si = 0; si < ssel->nsel; si++)
	{
		const uint32 c = ssel->sel[si];
		const SiftPreaggGroupHdr *grp = sift_pag_group(cd, gran->cells, c);
		const SiftPreaggDistRef *ref = two_preagg_dist_ref(cd, grp, dim, bin);
		const uint32 rcap = Min(cap, two_preagg_dist_capacity(ref));
		const uint8 *rbytes;

		if ((ref->mode & SIFT_PDIST_MODE_MASK) == SIFT_PDIST_EMPTY)
			continue;
		rbytes = ref->len != 0 ? bytes + (ref->off - lo) : NULL;
		sd->sets[c].offset = off;
		sd->sets[c].count = sift_preagg_dist_decode(ref, rbytes, sd->values + off, rcap);
		off += rcap;
	}
	pfree(bytes);
	if (sh->ndist_cache < lengthof(sh->dist_cache))
		sh->dist_cache[sh->ndist_cache++] = (TwoSharedDistEntry) {
			.relid = relid,.part_gen = read_gen,.cube = ctx->pb.cube,.slot = read_slot,
			.dim = dim,.bin = bin,.cap = cap,.ssel = ssel,.d = sd
		};
	return sd;
}

void
two_preagg_shared_attach_dims(TwoPreaggCtx *ctx, TwoFoldGran *f, const SiftPreaggCubeDesc *cd,
							  Relation read_rel, uint64 read_gen, uint32 read_slot)
{
	const TwoPartBind *pb = &f->bind;

	if (ctx->shared == NULL || f->nsel == 0)
		return;
	for (uint32 m = f->key_mask; m != 0; m &= m - 1)
	{
		const int	i = __builtin_ctz(m);
		const SiftTwoKeyPlan *key = ctx->ext != NULL ? &ctx->ext->keys[i] : NULL;
		const uint8 kind = key != NULL ? key->kind : (i == ctx->plan->month_key_idx ? STWO_KEY_MONTH : STWO_KEY_ELEM);

		if ((kind == STWO_KEY_MONTH || kind == STWO_KEY_SHIFTED_MONTH) && !f->has_const_month)
			f->shared_dim[i] = two_preagg_shared_dim_get(ctx, cd, &f->gran, pb, read_rel, read_gen, read_slot,
														 pb->eb.month_key_dim, ctx->keyvec[i]->type, true, f->sel, f->nsel);
		else if (kind == STWO_KEY_ATTR || kind == STWO_KEY_ELEM)
		{
			const int	dim = kind == STWO_KEY_ATTR ? pb->attr_dim[i] : pb->cdim[key != NULL ? key->idx : ctx->plan->key_ecol[i]];

			if (dim >= 0)
				f->shared_dim[i] = two_preagg_shared_dim_get(ctx, cd, &f->gran, pb, read_rel, read_gen, read_slot,
															 dim, ctx->keyvec[i]->type, false, f->sel, f->nsel);
		}
	}
}

static void
cov_add(SiftTwoCoverage *cov, uint64 part_gen, uint32 granule, bool whole_granule, const SiftPreaggMonthPlan *mp)
{
	MemoryContext old;
	SiftTwoGranCov *e;
	uint32		pos;

	if (cov == NULL)
		return;
	old = MemoryContextSwitchTo(cov->cx);
	if (cov->nentries == cov->cap)
	{
		const int	ncap = Max(cov->cap * 2, 16);

		cov->entries = cov->entries != NULL
			? repalloc_array(cov->entries, SiftTwoGranCov, ncap)
			: palloc_array(SiftTwoGranCov, ncap);
		cov->cap = ncap;
	}
	if (cov->ht == NULL || (uint32) (cov->nentries + 1) * 2 > cov->hmask + 1)
	{
		const uint32 hcap = pg_nextpower2_32(Max((uint32) (cov->nentries + 1) * 4, 16u));
		uint32	   *ht = palloc0_array(uint32, hcap);
		const uint32 mask = hcap - 1;

		for (int k = 0; k < cov->nentries; k++)
		{
			uint32		p = sift_two_cov_hash(cov->entries[k].part_gen, cov->entries[k].granule) & mask;

			while (ht[p] != 0)
				p = (p + 1) & mask;
			ht[p] = (uint32) (k + 1);
		}
		if (cov->ht != NULL)
			pfree(cov->ht);
		cov->ht = ht;
		cov->hmask = mask;
	}
	e = &cov->entries[cov->nentries];
	*e = (SiftTwoGranCov) {.part_gen = part_gen,.granule = granule,.whole_granule = whole_granule};
	if (!whole_granule && mp != NULL && mp->nmonths > 0)
	{
		e->nmonths = (uint32) mp->nmonths;
		e->day_lo = palloc_array(int32, mp->nmonths);
		e->day_hi = palloc_array(int32, mp->nmonths);
		for (int m = 0; m < mp->nmonths; m++)
		{
			e->day_lo[m] = sift_pag_month_first_day(mp->months[m]);
			e->day_hi[m] = sift_pag_month_first_day(mp->months[m] + 1) - 1;
		}
		if (cov->date_leaf < 0)
			cov->date_leaf = mp->date_leaf;
	}
	pos = sift_two_cov_hash(part_gen, granule) & cov->hmask;
	while (cov->ht[pos] != 0)
		pos = (pos + 1) & cov->hmask;
	cov->ht[pos] = (uint32) (++cov->nentries);
	MemoryContextSwitchTo(old);
}

static bool
month_plans_equal(const TwoPreaggCtx *a, const TwoPreaggCtx *b)
{
	if (a->gran_partial != b->gran_partial)
		return false;
	if (!a->gran_partial)
		return true;
	if (a->mplan.date_leaf != b->mplan.date_leaf || a->mplan.nmonths != b->mplan.nmonths)
		return false;
	return memcmp(a->mplan.months, b->mplan.months, (Size) a->mplan.nmonths * sizeof(int32)) == 0;
}

static bool
shared_try_whole_part(void *arg, const SiftF2GranOffer *o)
{
	TwoSharedScan *sh = arg;
	bool		all_ok = true;
	int			first_ok = -1;
	bool		same_cov = true;

	if (sh->bailed_all)
		return false;
	shared_reset_cache(sh);
	for (int i = 0; i < sh->narms; i++)
	{
		if (!sh->active[i])
			continue;
		if (two_preagg_try_granule(&sh->ctxs[i], o))
		{
			if (first_ok < 0)
				first_ok = i;
			else if (!month_plans_equal(&sh->ctxs[first_ok], &sh->ctxs[i]))
				same_cov = false;
			arm_whole_add(sh, i, o->desc->part_gen);
		}
		else
		{
			all_ok = false;
			if (sh->cov != NULL && sh->allow_bail_all && sh->ctxs[i].gran_data_rejected &&
				!sh->cov->any_covered)
			{
				sh->bailed_all = true;
				return false;
			}
		}
	}
	shared_flush_all(sh);
	if (sh->deferred_stream && first_ok >= 0)
	{
		if (all_ok && same_cov)
		{
			const bool	whole = !sh->ctxs[first_ok].gran_partial;

			cov_add(sh->cov, o->desc->part_gen, UINT32_MAX, whole,
					whole ? NULL : &sh->ctxs[first_ok].mplan);
			sh->cov->any_covered = true;
			if (!whole)
				sh->cov->any_uncovered = true;
		}
		else
			sh->deferred_stream = false;
	}
	return all_ok;
}

static bool
shared_try_granule(void *arg, const SiftF2GranOffer *o)
{
	TwoSharedScan *sh = arg;
	bool		lead_ok = false;
	int			n_active = 0,
				n_ok = 0,
				first_ok = -1;
	bool		same_cov = true;

	shared_reset_cache(sh);
	for (int i = 0; i < sh->narms; i++)
	{
		bool		ok;

		if (!sh->active[i])
			continue;
		n_active++;
		if (arm_whole_done(sh, i, o->desc->part_gen))
		{
			sh->ctxs[i].gran_partial = false;
			ok = true;
		}
		else
			ok = two_preagg_try_granule(&sh->ctxs[i], o);
		if (ok)
		{
			n_ok++;
			if (first_ok < 0)
				first_ok = i;
			else if (!month_plans_equal(&sh->ctxs[first_ok], &sh->ctxs[i]))
				same_cov = false;
		}
		else if (sh->cov != NULL && sh->allow_bail_all && sh->ctxs[i].gran_data_rejected &&
				 !sh->cov->any_covered)
		{
			sh->bailed_all = true;
			return false;
		}
		if (i == sh->lead_idx)
			lead_ok = ok;
		else if (ok)
			two_preagg_gran_set_add(sh->served[i], o);
		else
			sh->missed[i] = true;
	}
	if (sh->deferred_stream)
	{
		if (n_ok == 0)
		{
			sh->cov->any_uncovered = true;
			return true;
		}
		if (n_ok == n_active && same_cov)
		{
			const bool	whole = !sh->ctxs[first_ok].gran_partial;

			cov_add(sh->cov, o->desc->part_gen, o->g, whole,
					whole ? NULL : &sh->ctxs[first_ok].mplan);
			sh->cov->any_covered = true;
			if (!whole)
				sh->cov->any_uncovered = true;
			return true;
		}
		sh->deferred_stream = false;
	}
	return lead_ok;
}

typedef struct SharedProbeArg
{
	TwoSharedScan *sh;
	SiftTwoSharedArm *arms;
} SharedProbeArg;

static void
shared_probe_granule_cb(void *arg, const SiftF2GranOffer *o)
{
	SharedProbeArg *pa = arg;
	TwoSharedScan *sh = pa->sh;
	SiftTwoSharedArm *arms = pa->arms;
	const bool	no_emb = o->desc->level > 0 ||
		(o->rel->rd_rel->relkind == RELKIND_INDEX && !sift_f2_rel(o->rel)->spec.preagg);
	bool		any_bailed = false;
	bool		any_data_bail = false;

	for (int i = 0; i < sh->narms; i++)
	{
		TwoPreaggCtx *ctx = &sh->ctxs[i];

		two_preagg_probe_one(ctx, o, no_emb);
		if (arms[i].allow_bail && ctx->permanent_no_cube)
		{
			arms[i].bailed = true;
			sh->active[i] = false;
			any_bailed = true;
			if (ctx->gran_data_rejected)
				any_data_bail = true;
		}
	}
	if (any_bailed)
		sh->deferred_stream = false;
	if (any_data_bail && sh->cov != NULL)
	{
		for (int i = 0; i < sh->narms; i++)
			if (arms[i].allow_bail)
			{
				arms[i].bailed = true;
				sh->active[i] = false;
			}
	}
	for (int i = 0; i < sh->narms; i++)
		if (arms[i].bailed && sh->ctxs[i].ext != NULL && sh->ctxs[i].ext->pair_ok_grans != NULL)
			for (int j = 0; j < sh->narms; j++)
				if (sh->ctxs[j].ext != NULL && sh->ctxs[j].ext->pair_check_grans == sh->ctxs[i].ext->pair_ok_grans)
				{
					arms[j].bailed = true;
					sh->active[j] = false;
				}
	sh->lead_idx = -1;
	for (int i = 0; i < sh->narms; i++)
		if (sh->active[i])
		{
			sh->lead_idx = i;
			break;
		}
}

/*
 * Cost one shared selective raw stream against whole-part stored cubes before opening any
 * stored payload. When a star filter is highly selective on a calendar-aligned window, reading
 * and decompressing a whole-part cube across all entities costs more I/O and CPU than one
 * shared stream of the surviving rows.
 */
static bool
shared_rollup_worth_stored(const TwoSharedScan *sh, Relation heap, Relation index)
{
	const TwoPreaggCtx *ctx = &sh->ctxs[0];
	const UnRun *lead = ctx->u;
	const SiftAggExt *x = lead->x;
	double		base_rows,
				base_pages,
				star_sel = 1.0,
				stream_cost,
				stored_cost;
	uint64		joint_cube_pages = 0;

	if (sift_agg_force || sh->cov == NULL || !sh->allow_bail_all ||
		ctx->stored == NIL || lead->star == NULL || lead->pipe == NULL || x == NULL)
		return true;
	if (ctx->range_dim >= 0 && !sift_agg_preagg_range_month_aligned(lead->pipe->dim[ctx->range_dim]))
		return true;
	base_rows = Max((double) heap->rd_rel->reltuples, 1.0);
	for (int d = 0; d < x->ndims; d++)
	{
		const SiftAggXDim *xd = &x->dim[d];
		const SiftStarDim *dim = lead->pipe->dim[d];
		HeapTuple	tp;

		if (d == ctx->range_dim || sift_star_keeps_fact(xd->mode) ||
			xd->nkeys != 1 || xd->fsrc[0] != SAGG_SRC_ATTR || dim == NULL || dim->nrng > 0)
			continue;
		tp = SearchSysCache3(STATRELATTINH,
							 ObjectIdGetDatum(RelationGetRelid(heap)),
							 Int16GetDatum(xd->fatt[0]),
							 BoolGetDatum(false));
		if (HeapTupleIsValid(tp))
		{
			const float4 sd = ((Form_pg_statistic) GETSTRUCT(tp))->stadistinct;
			const double ndv = sd > 0.0f ? (double) sd : (sd < 0.0f ? -(double) sd * base_rows : 0.0);

			if (ndv > 0.0)
				star_sel = Min(star_sel, Min(1.0, (double) dim->nrows / ndv));
			ReleaseSysCache(tp);
		}
	}
	if (star_sel >= 0.15)
		return true;
	foreach_ptr(SiftPreaggStored, st, ctx->stored)
	{
		if (st->granularity != SIFT_PREAGG_PART)
			return true;
		joint_cube_pages += RelationGetNumberOfBlocks(st->index);
	}
	if (joint_cube_pages == 0)
		return true;
	base_pages = Max((double) RelationGetNumberOfBlocks(index), 1.0);
	stream_cost = base_pages * (0.08 + 0.92 * star_sel) + (star_sel * base_rows) / 32.0;
	stored_cost = (double) joint_cube_pages * 2.5;
	return stored_cost <= stream_cost;
}

static void
shared_probe_cohort(TwoSharedScan *sh, SiftTwoSharedArm *arms, Snapshot snap)
{
	const UnRun *lead = sh->ctxs[0].u;
	bool		any_bail = false;
	SharedProbeArg pa = {.sh = sh,.arms = arms};

	for (int i = 0; i < sh->narms; i++)
	{
		sh->active[i] = true;
		any_bail |= arms[i].allow_bail;
	}
	sh->lead_idx = 0;
	if (!any_bail)
		return;
	sift_preagg_probe_first_granule(lead->vet.heap, lead->host, snap, shared_probe_granule_cb, &pa);
}

bool
sift_agg_unnest_two_level_multi(SiftTwoSharedArm *arms, int narms,
								Relation heap, Relation index, ScanKey keys, int nkeys,
								Snapshot snap, const struct SiftScopeRouter *router)
{
	UnRun	   *runs;
	TwoPreaggCtx *ctxs;
	TwoSharedScan sh = {0};
	volatile int n_init = 0;
	bool		ok = true;
	MemoryContext sh_cx;

	if (narms < 1)
		return false;
	sh_cx = sift_mem_allocset_create(CurrentMemoryContext, "sift agg two shared");
	runs = MemoryContextAllocAligned(sh_cx, (Size) narms * sizeof(UnRun), _Alignof(UnRun), MCXT_ALLOC_ZERO);
	ctxs = MemoryContextAllocAligned(sh_cx, (Size) narms * sizeof(TwoPreaggCtx), _Alignof(TwoPreaggCtx), MCXT_ALLOC_ZERO);
	sh.ctxs = ctxs;
	sh.narms = narms;
	sh.active = palloc0_array(bool, narms);
	sh.missed = palloc0_array(bool, narms);
	sh.served = palloc0_array(struct TwoGranSet *, narms);
	sh.whole_gens = palloc0_array(uint64 *, narms);
	sh.whole_n = palloc0_array(int, narms);
	sh.whole_cap = palloc0_array(int, narms);
	sh.whole_ht = palloc0_array(uint32 *, narms);
	sh.whole_hmask = palloc0_array(uint32, narms);
	sh.cache_cx = sift_mem_allocset_create(sh_cx, "sift agg two shared payload");
	sh.span_cx = sift_mem_allocset_create(sh_cx, "sift agg two shared spans");
	sh.part_cx = sift_mem_allocset_create(sh_cx, "sift agg two shared parts");
	sh.cov = arms[0].cov;
	sh.deferred_stream = sh.cov != NULL;
	sh.allow_bail_all = true;
	for (int i = 0; i < narms; i++)
		sh.allow_bail_all &= arms[i].allow_bail;
	for (int i = 0; i < narms; i++)
		sh.served[i] = two_preagg_gran_set_new(sh_cx);

	PG_TRY();
	{
		for (int i = 0; i < narms; i++)
		{
			const SiftTwoExtPlan *ext = ((const SiftTwoExtPlan *) arms[i].plan)->magic == SIFT_TWO_EXT_MAGIC
				? (const SiftTwoExtPlan *) arms[i].plan : NULL;

			arms[i].used_fallback = false;
			arms[i].needs_stream = false;
			arms[i].handled = false;
			arms[i].bailed = false;
			if (!two_preagg_ctx_init(&ctxs[i], &runs[i], arms[i].outer_spec, arms[i].outer_group,
									 arms[i].plan, ext, arms[i].inner_spec, arms[i].inner_group,
									 heap, index, keys, nkeys, snap, router, arms[i].stats, arms[i].star,
									 i > 0 ? ctxs[0].stored : NIL, &sh))
			{
				ok = false;
				break;
			}
			ctxs[i].allow_partial_month = arms[i].allow_partial;
			n_init = i + 1;
		}
		if (ok)
		{
			bool		any_viable = false;

			for (int i = 0; i < narms; i++)
			{
				if (!two_preagg_prune_stored_static(&ctxs[i], index) && arms[i].allow_bail)
					arms[i].bailed = true;
				else
					any_viable = true;
			}
			if (!any_viable)
				ok = false;
		}
		if (ok && !shared_rollup_worth_stored(&sh, heap, index))
		{
			for (int i = 0; i < narms; i++)
				arms[i].bailed = true;
			ok = false;
		}
		if (ok)
			shared_probe_cohort(&sh, arms, snap);
		if (ok && sh.lead_idx < 0)
			ok = false;
		if (ok)
		{
			UnRun	   *lead = ctxs[sh.lead_idx].u;
			const SiftF2ExtBatch *b;
			SiftF2PullSpec lead_ps;
			TwoSlabArmMap *smap = MemoryContextAllocZero(sh_cx, (Size) narms * sizeof(TwoSlabArmMap));
			bool	   *slab_shared = MemoryContextAllocZero(sh_cx, (Size) narms * sizeof(bool));

			if (ctxs[sh.lead_idx].stored != NIL &&
				(lead->star == NULL || (ctxs[sh.lead_idx].ext != NULL && ctxs[sh.lead_idx].ext->dead_left_dim < 0)))
				lead->ps.plan = sift_preagg_cover_parts(lead->vet.heap, lead->host, snap, lead->ps.router, ctxs[sh.lead_idx].stored,
														&lead->ps.skip_gens, &lead->ps.nskip_gens,
														shared_try_whole_part, &sh);
			if (sh.bailed_all)
			{
				for (int i = 0; i < narms; i++)
					arms[i].bailed = true;
				ok = false;
			}
			else
			{
				lead->ps.gran_sink = shared_try_granule;
				lead->ps.gran_flush = shared_flush_all;
				lead->ps.gran_arg = &sh;
				lead->ps.gran_bail = sh.cov != NULL && sh.allow_bail_all ? &sh.bailed_all : NULL;
				lead_ps = lead->ps;
				two_preagg_prepare_slab_fanout(sh.ctxs, sh.active, sh.narms, sh.lead_idx, sh_cx, &lead_ps, smap, slab_shared);
				SIFT_PREAGG_RSTAT(source_traversals);
				lead->pull = sift_f2_pull_begin(lead->host, snap, &lead_ps);
				while ((b = sift_f2_pull_next(lead->pull)) != NULL)
				{
					two_preagg_batch_flush(&ctxs[sh.lead_idx]);
					if (!arms[sh.lead_idx].used_fallback && arms[sh.lead_idx].allow_bail &&
						ctxs[sh.lead_idx].permanent_no_cube && lead->stats->grans_preagg == 0)
					{
						bool		any_preagg = false;

						for (int i = 0; i < narms; i++)
							if (sh.active[i] && ctxs[i].u->stats->grans_preagg > 0)
								any_preagg = true;
						if (!any_preagg)
						{
							sift_f2_unnest_pull_end(lead);
							for (int i = 0; i < narms; i++)
								if (sh.active[i] && arms[i].allow_bail)
									arms[i].bailed = true;
							ok = false;
							break;
						}
					}
					if (!arms[sh.lead_idx].used_fallback && lead->star != NULL)
					{
						sift_agg_star_open_raw(lead->star);
						sift_agg_star_attach(lead->star, lead->pipe);
					}
					arms[sh.lead_idx].used_fallback = true;
					sift_f2_unnest_batch(lead, b);
					if (b->part == NULL)
						two_preagg_fanout_slab_batch(sh.ctxs, sh.narms, sh.lead_idx, arms, smap, slab_shared, b);
				}
				if (ok && sh.bailed_all)
				{
					sift_f2_unnest_pull_end(lead);
					for (int i = 0; i < narms; i++)
						arms[i].bailed = true;
					ok = false;
				}
			}
			if (ok)
			{
				shared_flush_all(&sh);
				sift_f2_unnest_pull_end(lead);
				if (sh.deferred_stream)
				{
					if (!sh.cov->any_covered)
					{
						for (int i = 0; i < narms; i++)
							if (sh.active[i] && arms[i].allow_bail)
								arms[i].bailed = true;
						ok = false;
					}
					else
					{
						for (int i = 0; i < narms; i++)
							if (sh.active[i])
							{
								arms[i].handled = true;
								arms[i].needs_stream = sh.cov->any_uncovered;
							}
					}
				}
				else
					arms[sh.lead_idx].handled = true;
			}

			for (int i = 0; ok && !sh.deferred_stream && i < narms; i++)
			{
				if (!sh.active[i] || i == sh.lead_idx)
					continue;
				if (sh.missed[i])
				{
					UnRun	   *u = ctxs[i].u;

					u->ps.skip_gens = sh.whole_gens[i];
					u->ps.nskip_gens = sh.whole_n[i];
					u->ps.plan = sh.whole_n[i] > 0 ? lead->ps.plan : NULL;
					u->ps.gran_sink = two_preagg_gran_set_skip;
					u->ps.gran_flush = NULL;
					u->ps.gran_arg = sh.served[i];
					u->ps.skip_slabs = slab_shared[i];
					u->pull = sift_f2_pull_begin(u->host, snap, &u->ps);
					while ((b = sift_f2_pull_next(u->pull)) != NULL)
					{
						if (!arms[i].used_fallback && u->star != NULL)
						{
							sift_agg_star_open_raw(u->star);
							sift_agg_star_attach(u->star, u->pipe);
						}
						arms[i].used_fallback = true;
						sift_f2_unnest_batch(u, b);
					}
					sift_f2_unnest_pull_end(u);
				}
				arms[i].handled = true;
			}
		}
	}
	PG_FINALLY();
	{
		for (int i = n_init - 1; i >= 0; i--)
			two_preagg_ctx_finish(&ctxs[i]);
		for (int i = sh.npart_cache - 1; i >= 0; i--)
			if (sh.part_cache[i].derived != NULL)
			{
				sift_derived_list_unlock(sh.part_cache[i].derived);
				sift_derived_list_close(sh.part_cache[i].derived);
			}
		MemoryContextDelete(sh_cx);
	}
	PG_END_TRY();
	return ok;
}
