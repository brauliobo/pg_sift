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
#include "col/f2/agg/two_preagg_shared_int.h"
#include "col/f2/preagg/distinct.h"
#include "col/f2/preagg/v2_soa.h"
#include "core/hash.h"
#include "core/memtrack.h"
#include "core/steps.h"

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
		case SIFT_PDIST_I64_COUNTED:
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

bool
two_preagg_shared_open_part(TwoSharedScan *shared, Relation rel, const SiftF2GranOffer *o,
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
		dlp->lookup_stale = !sift_derived_list_mvcc_cached(&shared->mvcc_cache, shared->part_cx, dlp, o->snap);
		if (dlp->lookup_stale && !sift_derived_list_mvcc_bypass(dlp, o->snap))
		{
		dlp->lookup_stale = !sift_derived_list_mvcc_cached(&shared->mvcc_cache, shared->part_cx, dlp, o->snap);
		if (dlp->lookup_stale && !sift_derived_list_mvcc_bypass(dlp, o->snap))
		{
			sift_derived_list_close(dlp);
			dlp = NULL;
		}
		}
	}
	if (dlp != NULL)
		pp = dlp->preagg;
	else
		pp = sift_preagg_record_open(stored, rel, part, record, o);
	MemoryContextSwitchTo(old);
	if (shared->npart_cache < lengthof(shared->part_cache))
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
							const SiftPreaggPart *pp, int cube, uint32 slot,
							const SiftPreaggReadSpec *spec, uint64 spec_key, SiftPreaggGran *out)
{
	const Oid	relid = RelationGetRelid(rel);

	for (int i = 0; i < shared->ncache; i++)
		if (shared->cache[i].relid == relid && shared->cache[i].part_gen == part_gen &&
			shared->cache[i].cube == cube && shared->cache[i].slot == slot && shared->cache[i].spec_key == spec_key)
		{
			*out = shared->cache[i].gran;
			SIFT_PREAGG_RSTAT(payload_cache_hits);
			return;
		}
	if (shared->ncache < lengthof(shared->cache))
	{
		MemoryContext old = MemoryContextSwitchTo(shared->span_cx);
		bool		wrapped = false;

		sift_preagg_gran_read_projected(rel, pp, cube, slot, spec, out);
		out->read_key = spec_key;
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
				.relid = relid,.part_gen = part_gen,.cube = cube,.slot = slot,.spec_key = spec_key,.gran = *out
			};
		}
	}
	else
	{
		sift_preagg_gran_read_projected(rel, pp, cube, slot, spec, out);
		out->read_key = spec_key;
	}
}

void
two_preagg_shared_reset_cache(TwoSharedScan *sh)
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

void
two_preagg_shared_flush_all(void *arg)
{
	TwoSharedScan *sh = arg;

	for (int i = 0; i < sh->narms; i++)
		if (sh->active[i])
			two_preagg_batch_flush(&sh->ctxs[i]);
}

void
two_preagg_shared_flush(TwoSharedScan *shared)
{
	two_preagg_shared_flush_all(shared);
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
			e->spec_key == gran->read_key &&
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
			.relid = relid,.part_gen = read_gen,.cube = pb->cube,.slot = read_slot,.spec_key = gran->read_key,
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
	two_preagg_shared_read_gran(sh, read_rel, read_gen, pb->pp, pb->comp_cube, read_slot, NULL, 0, &comp_gran);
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
			e->spec_key == gran->read_key &&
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
			.relid = relid,.part_gen = read_gen,.cube = pb->cube,.slot = read_slot,.spec_key = gran->read_key,.dim = dim,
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
			e->spec_key == gran->read_key &&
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
			.relid = relid,.part_gen = read_gen,.cube = ctx->pb.cube,.slot = read_slot,.spec_key = gran->read_key,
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
solo_probe_cb(void *arg, const SiftF2GranOffer *o)
{
	const bool	no_emb = o->desc->level > 0 ||
		(o->rel->rd_rel->relkind == RELKIND_INDEX && !sift_f2_rel(o->rel)->spec.preagg);

	two_preagg_probe_one((TwoPreaggCtx *) arg, o, no_emb);
}

bool
two_preagg_pull(TwoPreaggCtx *ctx, Snapshot snap, bool *used_fallback)
{
	UnRun *u = ctx->u;
	const uint64 grans0 = u->stats->grans_preagg;
	const SiftF2ExtBatch *b;

	if (ctx->ext != NULL && ctx->ext->bail_no_cube)
	{
		if (!two_preagg_prune_stored_static(ctx, u->host))
		{
			if (ctx->ext->data_bailed != NULL)
				*ctx->ext->data_bailed = true;
			return false;
		}
		sift_preagg_probe_first_granule(u->vet.heap, u->host, snap, solo_probe_cb, ctx);
		if (ctx->permanent_no_cube)
		{
			if (ctx->gran_data_rejected && ctx->ext->data_bailed != NULL)
				*ctx->ext->data_bailed = true;
			return false;
		}
	}
	if (ctx->ext != NULL && ctx->ext->dead_left_dim >= 0)
		ctx->served = two_preagg_gran_set_new(CurrentMemoryContext);
	ctx->progress = (TwoPullProgress) {.grans0 = grans0};
	if (ctx->stored != NIL && (u->star == NULL || (ctx->ext != NULL && ctx->ext->dead_left_dim < 0)))
	{
		u->ps.plan = sift_preagg_cover_parts(u->vet.heap, u->host, snap, u->ps.router, ctx->stored,
											 &u->ps.skip_gens, &u->ps.nskip_gens,
											 two_preagg_try_granule, ctx);
		two_preagg_batch_flush(ctx);
	}
	u->ps.gran_bail = ctx->ext != NULL && ctx->ext->bail_no_cube ? &ctx->progress.gran_bailed : NULL;
	do
	{
		SIFT_PREAGG_RSTAT(source_traversals);
		u->pull = sift_f2_pull_begin(u->host, snap, &u->ps);
		while ((b = sift_f2_pull_next(u->pull)) != NULL)
		{
			two_preagg_batch_flush(ctx);
			if (!ctx->progress.used_fallback)
			{
				if (two_preagg_can_bail(ctx, true, true))
				{
					if (ctx->gran_data_rejected && ctx->ext->data_bailed != NULL)
						*ctx->ext->data_bailed = true;
					sift_f2_unnest_pull_end(u);
					return false;
				}
				if (u->star != NULL)
				{
					sift_agg_star_open_raw(u->star);
					sift_agg_star_attach(u->star, u->pipe);
				}
				ctx->progress.used_fallback = true;
				*used_fallback = true;
			}
			sift_f2_unnest_batch(u, b);
		}
		if (ctx->progress.gran_bailed)
		{
			Assert(!ctx->progress.used_fallback && !*used_fallback);
			if (ctx->gran_data_rejected && ctx->ext != NULL && ctx->ext->data_bailed != NULL)
				*ctx->ext->data_bailed = true;
			sift_f2_unnest_pull_end(u);
			return false;
		}
		two_preagg_batch_flush(ctx);
		sift_f2_unnest_pull_end(u);
		if (!ctx->progress.used_fallback || u->star == NULL || !sift_agg_star_next_raw(u->star))
			break;
		sift_agg_star_attach(u->star, u->pipe);
		sift_f2_unnest_dict_close(u);
		sift_f2_unnest_dict_open(u);
		u->ps.gran_sink = two_preagg_gran_set_skip;
		u->ps.gran_flush = NULL;
		u->ps.gran_bail = NULL;
		u->ps.gran_arg = ctx->served;
	} while (true);
	return true;
}

/* The days of [lo, hi] in calendar months it holds whole */
static int64
date_range_full_month_days(int64 lo, int64 hi)
{
	int32		first,
				last;

	if (lo > hi)
		return 0;
	first = sift_pag_date_month((int32) lo);
	if ((int64) sift_pag_month_first_day(first) < lo)
		first++;
	last = sift_pag_date_month((int32) hi);
	if ((int64) sift_pag_month_first_day(last + 1) - 1 > hi)
		last--;
	return last < first ? 0 : (int64) sift_pag_month_first_day(last + 1) - (int64) sift_pag_month_first_day(first);
}

static bool
date_range_has_full_month(int64 lo, int64 hi)
{
	return date_range_full_month_days(lo, hi) > 0;
}

/* The days of the window, and in *full those of the calendar months it holds whole: the months a hybrid read answers from month cubes */
double
two_preagg_window_days(const TwoPreaggCtx *ctx, double *full)
{
	const SiftStarDim *dim = ctx->range_dim >= 0 && ctx->u->pipe != NULL ? ctx->u->pipe->dim[ctx->range_dim] : NULL;
	double		days = 0.0;

	*full = 0.0;
	for (uint32 r = 0; dim != NULL && r < dim->nrng; r++)
	{
		int64		lo,
					hi;

		if (sift_star_dim_range(dim, r, &lo, &hi) && lo <= hi)
		{
			days += (double) (hi - lo + 1);
			*full += (double) date_range_full_month_days(lo, hi);
		}
	}
	return days;
}

static bool
date_bounds_viable_for_month(const TwoPreaggCtx *ctx, int date_leaf, bool *decided)
{
	const UnRun *u = ctx->u;

	*decided = false;
	if (ctx->range_dim >= 0 && ctx->range_leaf == date_leaf &&
		u->pipe != NULL && u->pipe->dim[ctx->range_dim] != NULL)
	{
		const SiftStarDim *dim = u->pipe->dim[ctx->range_dim];
		bool		any_full = false;

		*decided = true;
		if (sift_agg_preagg_range_month_aligned(dim))
			return true;
		if (!ctx->allow_partial_month)
			return false;
		for (uint32 r = 0; r < dim->nrng; r++)
		{
			int64		lo,
						hi;

			if (sift_star_dim_range(dim, r, &lo, &hi) && date_range_has_full_month(lo, hi))
			{
				any_full = true;
				break;
			}
		}
		return any_full;
	}
	if (u->ps.npred > 0)
	{
		bool		has_lo = false,
					has_hi = false,
					lo_aligned = false,
					hi_aligned = false;
		int64		lo = 0,
					hi = 0;

		for (int p = 0; p < u->ps.npred; p++)
		{
			const SiftColPred *pr = &u->ps.pred[p];

			if (pr->col != date_leaf || pr->nvals != 1 || pr->vals[0].isnull || pr->vals[0].overflow)
				continue;
			if (pr->op == SIFT_COLOP_GE || pr->op == SIFT_COLOP_GT)
			{
				const int64 d = pr->vals[0].v.i + (pr->op == SIFT_COLOP_GT ? 1 : 0);

				if (!has_lo || d > lo)
				{
					lo = d;
					has_lo = true;
					lo_aligned = (int64) sift_pag_month_first_day(sift_pag_date_month((int32) d)) == d;
				}
			}
			else if (pr->op == SIFT_COLOP_LE || pr->op == SIFT_COLOP_LT)
			{
				const int64 d = pr->vals[0].v.i - (pr->op == SIFT_COLOP_LT ? 1 : 0);

				if (!has_hi || d < hi)
				{
					hi = d;
					has_hi = true;
					hi_aligned = (int64) sift_pag_month_first_day(sift_pag_date_month((int32) d) + 1) - 1 == d;
				}
			}
		}
		if (has_lo && has_hi)
		{
			*decided = true;
			if (lo_aligned && hi_aligned)
				return true;
			return date_range_has_full_month(lo, hi);
		}
	}
	return true;
}

static bool
stored_plan_layout_calendar_viable(const TwoPreaggCtx *ctx, const SiftPreaggStored *st)
{
	const int64 target_stride = ctx->cal_stride != 0 ? ctx->cal_stride : SIFT_DATEBIN_MONTH;
	const bool	date_source = ctx->cal_stride != 0 ? ctx->cal_date_source : true;

	if (st->granularity != SIFT_PREAGG_PART || st->plan_layout.ncubes <= 0)
		return true;
	for (int c = 0; c < st->plan_layout.ncubes; c++)
	{
		const SiftPreaggCubeDesc *cd = &st->plan_layout.cube[c];
		bool		cube_ok = true;

		if (ctx->month_leaf >= 0 && !sift_preagg_cube_has_cal_leaf(cd, ctx->month_leaf, target_stride, date_source))
			continue;
		for (int d = 0; d < cd->ndims; d++)
		{
			bool		decided = false;

			if (cd->dim_kind[d] != SIFT_PDIM_DATE_MONTH && cd->dim_kind[d] != SIFT_PDIM_TS_MONTH)
				continue;
			if (!date_bounds_viable_for_month(ctx, cd->dim_leaf[d], &decided) && decided)
			{
				cube_ok = false;
				break;
			}
		}
		if (cube_ok)
			return true;
	}
	return false;
}

/*
 * Static calendar pre-check against stored->plan_layout before any ledger, part, or lookup
 * journal I/O. Returns false when every stored candidate is pruned and no embedded preagg exists.
 */
bool
two_preagg_prune_stored_static(TwoPreaggCtx *ctx, Relation host)
{
	const bool	no_emb = host != NULL && host->rd_rel->relkind == RELKIND_INDEX && !sift_f2_rel(host)->spec.preagg;
	int			idx = 0;

	if (ctx->stored == NIL)
		return true;
	SIFT_LINEAR_WALK(w, list_length(ctx->stored));
	foreach_ptr(SiftPreaggStored, st, ctx->stored)
	{
		SIFT_WALK_STEP(w);
		if (idx < 64 && !((ctx->stored_rejected_mask >> idx) & 1) && !stored_plan_layout_calendar_viable(ctx, st))
			ctx->stored_rejected_mask |= UINT64_C(1) << idx;
		idx++;
	}
	if (no_emb && !two_preagg_has_viable_stored(ctx))
	{
		ctx->permanent_no_cube = true;
		return false;
	}
	return true;
}

bool
two_preagg_cube_has_month(const SiftPreaggCubeDesc *cd)
{
	for (int d = 0; d < cd->ndims; d++)
		if (cd->dim_kind[d] == SIFT_PDIM_DATE_MONTH || cd->dim_kind[d] == SIFT_PDIM_TS_MONTH)
			return true;
	return false;
}

bool
two_preagg_stored_has_monthly_dim(const SiftPreaggStored *st)
{
	if (st == NULL || st->plan_layout.ncubes <= 0)
		return false;
	for (int c = 0; c < st->plan_layout.ncubes; c++)
		if (two_preagg_cube_has_month(&st->plan_layout.cube[c]))
			return true;
	return false;
}

bool
two_preagg_ctx_needs_hybrid_month(const TwoPreaggCtx *ctx)
{
	int			idx = 0;

	if (!ctx->allow_partial_month || ctx->stored == NIL)
		return false;
	if (ctx->range_dim >= 0 && ctx->u->pipe != NULL &&
		ctx->u->pipe->dim[ctx->range_dim] != NULL &&
		sift_agg_preagg_range_month_aligned(ctx->u->pipe->dim[ctx->range_dim]))
		return false;
	SIFT_LINEAR_WALK(w, list_length(ctx->stored));
	foreach_ptr(SiftPreaggStored, st, ctx->stored)
	{
		const bool	rejected = idx < 64 && ((ctx->stored_rejected_mask >> idx) & 1);

		SIFT_WALK_STEP(w);
		idx++;
		if (!rejected && st->granularity == SIFT_PREAGG_GRANULE)
			return false;
	}
	idx = 0;
	SIFT_LINEAR_WALK(w2, list_length(ctx->stored));
	foreach_ptr(SiftPreaggStored, st, ctx->stored)
	{
		const bool	rejected = idx < 64 && ((ctx->stored_rejected_mask >> idx) & 1);

		SIFT_WALK_STEP(w2);
		idx++;
		if (!rejected && two_preagg_stored_has_monthly_dim(st))
			return true;
	}
	return false;
}

