#include "postgres.h"

#include "col/f2/compact/lineage.h"
#include "col/f2/derived/ledger_dir.h"
#include "col/f2/preagg/am.h"
#include "col/f2/preagg/cd_stamp.h"
#include "col/f2/preagg/merge_lookup.h"
#include "col/f2/preagg/merge_runs.h"
#include "core/sift.h"

bool
sift_merge_gran_dv_clean(const SiftDerivedRecord *r, const SiftCompactLineageGran *gmap,
						 uint32 out_gran, const SiftGranuleStateSec *folded_gs, uint32 src_gran_idx)
{
	if (r->link.src_dv_gen != 0 || r->link.src_ndead != 0)
		return false;
	if ((gmap[out_gran].flags & SIFT_CLNG_GRAN_DV_EXCISED) != 0)
		return false;
	if (folded_gs != NULL && src_gran_idx < folded_gs->hdr.count &&
		(folded_gs->entries[src_gran_idx].flags & SIFT_GSTATE_HAS_DV) != 0)
		return false;
	return true;
}

bool
sift_merge_gran_clean(Relation index, const SiftDerivedRecord *r, const SiftCompactLineageSrc *src,
					  const SiftCompactLineageGran *gmap, uint32 out_gran, uint32 src_base, uint32 src_gran,
					  const SiftGranuleStateSec *folded_gs, uint64 att_bloom, bool relevant_fold, bool dv_miss)
{
	return (!dv_miss || sift_merge_gran_dv_clean(r, gmap, out_gran, folded_gs, src_base + src_gran)) &&
		sift_preagg_cd_folded_matches(index, r, src, src_base, src_gran, 1, folded_gs, att_bloom, relevant_fold, true);
}

bool
sift_merge_sources_sliced(const SiftCompactLineageView *lin, const SiftDerivedLedger *previous)
{
	for (uint32 i = 0; i < lin->hdr.nsources; i++)
	{
		const SiftCompactLineageSrc *s = &lin->sources[i];
		const SiftDerivedRecord *m = sift_derived_record(previous, s->src_gen);

		if (m == NULL || sift_derived_is_slice(m) || sift_derived_granule_span(m) != s->ngranules ||
			(s->ngranules > 1 && !(m->link.flags & SIFT_DERIVED_PART_PARTIALS)))
			return true;
	}
	return false;
}

static bool
merge_dirty_span(const SiftDerivedLedger *previous, const SiftCompactLineageView *lin,
				 const SiftCompactLineageGran *gmap, uint32 g, uint32 ng,
				 SiftMergeLookupPlan *lplan, uint32 *span_out)
{
	uint32		span = 1;

	while (g + span < ng)
	{
		if (gmap[g + span].flags & SIFT_CLNG_GRAN_EXACT)
		{
			const uint32 nsi = gmap[g + span].src_idx;
			const uint32 nsg = gmap[g + span].src_granule;
			const SiftDerivedRecord *nr = sift_derived_granule_record(previous, lin->sources[nsi].src_gen, nsg);

			if (nr != NULL)
			{
				if (lplan == NULL)
					break;
				if (nsg < nr->granule || nsg >= nr->granule + sift_derived_granule_span(nr))
					return false;
				SiftMergeLookupState nst = sift_merge_lookup_check_slot(lplan, nr, sift_derived_payload_slot(nr, nsg));

				if (nst == SIFT_MLU_UNUSABLE)
					return false;
				if (nst != SIFT_MLU_DIRTY)
					break;
			}
		}
		span++;
	}
	*span_out = span;
	return true;
}

int
sift_merge_build_gran_runs(Relation index, const SiftPreaggIndexSpec *spec,
						   const SiftCompactLineageView *lin,
						   const SiftCompactLineageGran *gmap,
						   uint32 ng, uint32 ns,
						   const SiftGranuleStateSec *folded_gs,
						   bool relevant_fold,
						   const SiftTransformPreaggCorrs *corrs,
						   const SiftDerivedLedger *previous,
						   SiftMergeLookupPlan *lplan,
						   SiftMergeGranRun *runs,
						   bool *any_rewrite_out)
{
	uint32	   *src_gran_base = palloc_array(uint32, Max(ns, 1));
	int8	   *dv_ok = palloc0_array(int8, Max(ns, 1));
	int			nruns = 0;
	bool		any_rewrite = false;
	bool		any_clean = false;

	for (uint32 i = 0, base_g = 0; i < ns; i++)
	{
		src_gran_base[i] = base_g;
		base_g += lin->sources[i].ngranules;
	}
	for (uint32 g = 0; g < ng;)
	{
		if (!(gmap[g].flags & SIFT_CLNG_GRAN_EXACT))
		{
			uint32		span = 1;

			while (g + span < ng && !(gmap[g + span].flags & SIFT_CLNG_GRAN_EXACT))
				span++;
			runs[nruns++] = (SiftMergeGranRun) {
				.out_gran = g,
				.span = span,
				.dirty = true
			};
			g += span;
			continue;
		}
		const uint32 si = gmap[g].src_idx;
		const uint32 sg = gmap[g].src_granule;
		const SiftCompactLineageSrc *src = &lin->sources[si];
		const SiftDerivedRecord *r = sift_derived_granule_record(previous, src->src_gen, sg);
		SiftDerivedPayloadRange range;
		uint32		rel_off;
		uint32		phys_off;
		uint32		max_sub;
		uint32		span = 1;
		bool		needs_remap = false;
		bool		needs_dv_strip;
		bool		is_subrange;
		bool		needs_rewrite;
		bool		route_changed = false;
		bool		needs_corr = false;
		bool		apply_dv = false;
		bool		apply_cd = false;

		if (r == NULL)
		{
			uint32		dspan;

			merge_dirty_span(previous, lin, gmap, g, ng, NULL, &dspan);
			if (nruns > 0 && runs[nruns - 1].dirty && !runs[nruns - 1].needs_corr)
				runs[nruns - 1].span += dspan;
			else
				runs[nruns++] = (SiftMergeGranRun) {
					.out_gran = g,
					.span = dspan,
					.dirty = true
				};
			g += dspan;
			continue;
		}
		range = sift_derived_payload_range(r);
		if (range.len == 0 || !sift_derived_range_contains(range, sg))
			return -1;
		rel_off = sg - range.logical_start;
		phys_off = sift_derived_range_slot(range, sg);
		max_sub = Min(range.len - rel_off, ng - g);
		if ((r->link.src_dv_gen != src->dv_gen || r->link.src_ndead != src->ndead) && dv_ok[si] == 0)
			dv_ok[si] = sift_preagg_dv_source_aligned(index, previous, src) ? 1 : -1;

		if (spec->lookup.decl != NULL)
		{
			SiftMergeLookupState st = sift_merge_lookup_check_slot(lplan, r, phys_off);

			if (st == SIFT_MLU_UNUSABLE)
				return -1;
			if (st == SIFT_MLU_DIRTY)
			{
				if (!merge_dirty_span(previous, lin, gmap, g, ng, lplan, &span))
					return -1;
				runs[nruns++] = (SiftMergeGranRun) {
					.out_gran = g,
					.span = span,
					.dirty = true
				};
				g += span;
				continue;
			}
			route_changed = (st == SIFT_MLU_ROUTE_ONLY);
			while (span < max_sub && (gmap[g + span].flags & SIFT_CLNG_GRAN_EXACT) &&
				   gmap[g + span].src_idx == si && gmap[g + span].src_granule == sg + span)
			{
				SiftMergeLookupState nst = sift_merge_lookup_check_slot(lplan, r, phys_off + span);

				if (nst == SIFT_MLU_UNUSABLE)
					return -1;
				if (nst == SIFT_MLU_DIRTY)
					break;
				route_changed |= (nst == SIFT_MLU_ROUTE_ONLY);
				span++;
			}
		}
		else
		{
			while (span < max_sub && (gmap[g + span].flags & SIFT_CLNG_GRAN_EXACT) &&
				   gmap[g + span].src_idx == si && gmap[g + span].src_granule == sg + span)
				span++;
		}
		if ((gmap[g].flags & SIFT_CLNG_GRAN_COL_LINEAGE) &&
			lin->gran_att_bloom != NULL &&
			(lin->gran_att_bloom[g] & spec->att_bloom) == 0 &&
			r->link.src_dv_gen == 0 && r->link.src_ndead == 0 &&
			(r->link.flags & (SIFT_DERIVED_SRC_PATCHED | SIFT_DERIVED_UNSETTLED_DV | SIFT_DERIVED_BATCH_CD)) == 0)
		{
			span = 1;
		}
		else if ((gmap[g].flags & SIFT_CLNG_GRAN_COL_LINEAGE) &&
				 !(gmap[g].flags & (SIFT_CLNG_GRAN_DV_EXCISED | SIFT_CLNG_GRAN_FOLDED)))
		{
			runs[nruns++] = (SiftMergeGranRun) {
				.out_gran = g,
				.span = 1,
				.dirty = true
			};
			g += 1;
			continue;
		}
		else if (!sift_preagg_cd_folded_matches(index, r, src, src_gran_base[si], sg, span, folded_gs, spec->att_bloom, relevant_fold, dv_ok[si] > 0))
		{
			const bool	dv_miss = (r->link.src_dv_gen != src->dv_gen || r->link.src_ndead != src->ndead) && dv_ok[si] <= 0;
			const bool	cd_miss = relevant_fold && !sift_preagg_cd_folded_matches(index, r, src, src_gran_base[si], sg, span, folded_gs, spec->att_bloom, relevant_fold, true);

			if ((cd_miss || dv_miss) &&
				!(r->link.flags & (SIFT_DERIVED_GRANULE_PAYLOAD | SIFT_DERIVED_SRC_PATCHED | SIFT_DERIVED_UNSETTLED_DV)))
			{
				const bool	first_ok = sift_merge_gran_clean(index, r, src, gmap, g, src_gran_base[si], sg,
															 folded_gs, spec->att_bloom, relevant_fold, dv_miss);
				uint32		sub = 1;

				while (sub < span &&
					   sift_merge_gran_clean(index, r, src, gmap, g + sub, src_gran_base[si], sg + sub,
											 folded_gs, spec->att_bloom, relevant_fold, dv_miss) == first_ok)
					sub++;
				span = sub;
				if (!first_ok)
				{
					if (corrs != NULL && corrs->complete &&
						(!dv_miss || (r->link.src_dv_gen == 0 && r->link.src_ndead == 0)) &&
						(!cd_miss || (r->link.flags & SIFT_DERIVED_BATCH_CD) == 0))
					{
						needs_corr = true;
						apply_dv = dv_miss;
						apply_cd = cd_miss;
					}
					else
					{
						runs[nruns++] = (SiftMergeGranRun) {
							.out_gran = g,
							.span = sub,
							.dirty = true
						};
						g += sub;
						continue;
					}
				}
			}
			else if (corrs == NULL || !corrs->complete ||
				(r->link.flags & (SIFT_DERIVED_SRC_PATCHED | SIFT_DERIVED_UNSETTLED_DV)) != 0 ||
				(dv_miss && (r->link.src_dv_gen != 0 || r->link.src_ndead != 0)) ||
				(cd_miss && (r->link.flags & SIFT_DERIVED_BATCH_CD) != 0) ||
				(!dv_miss && !cd_miss))
				return -1;
			else
			{
				needs_corr = true;
				apply_dv = dv_miss;
				apply_cd = cd_miss;
			}
		}
		if (r->link.flags & SIFT_DERIVED_BASE_DICT_REF)
		{
			for (int leaf = -1; (leaf = bms_next_member(spec->dict_leaves, leaf)) >= 0;)
			{
				bool		unmapped = false;
				uint32		ncodes = 0;
				const uint32 *cm = sift_compact_lineage_dict_map(lin, si, (uint16) leaf, &unmapped, &ncodes);

				if (unmapped)
					return -1;
				if (cm != NULL)
					needs_remap = true;
			}
		}
		is_subrange = rel_off != 0 || span != range.len;
		needs_dv_strip = r->link.src_dv_gen != 0 || r->link.src_ndead != 0 || (r->link.flags & SIFT_DERIVED_BATCH_CD) != 0;
		const bool	can_slice = !(r->link.flags & SIFT_DERIVED_GRANULE_PAYLOAD) &&
			range.payload_id != 0 &&
			sift_format_write_ceiling >= SIFT_F2_FMT_2_4 &&
			r->part.ngranules <= UINT16_MAX &&
			phys_off <= UINT16_MAX && span <= UINT16_MAX &&
			(uint64) phys_off + span <= r->part.ngranules &&
			g >= phys_off && (uint64) (g - phys_off) + r->part.ngranules <= ng;
		const bool	slice_oob = sift_derived_is_slice(r) &&
			(g < phys_off || (uint64) (g - phys_off) + r->part.ngranules > ng);

		needs_rewrite = needs_remap || needs_dv_strip || (is_subrange && !can_slice) ||
			needs_corr || route_changed || slice_oob;
		if (needs_rewrite && (r->link.flags & SIFT_DERIVED_GRANULE_PAYLOAD))
			return -1;
		any_rewrite |= needs_rewrite;
		any_clean = true;
		runs[nruns++] = (SiftMergeGranRun) {
			.rec = *r,
			.src_gen = src->src_gen,
			.src_idx = si,
			.src_gran = sg,
			.out_gran = g,
			.slot_off = phys_off,
			.span = span,
			.needs_rewrite = needs_rewrite,
			.needs_corr = needs_corr,
			.apply_dv = apply_dv,
			.apply_cd = apply_cd,
			.route_changed = route_changed
		};
		g += span;
	}
	if (!any_clean)
		return -1;
	*any_rewrite_out = any_rewrite;
	return nruns;
}

void
sift_merge_emit_carried_run(Relation base_rel, const SiftPart *base_part,
							const SiftPartDesc *desc, const SiftGranuleDesc **dir,
							const SiftMergeGranRun *run, SiftDerivedBuild *build)
{
	SiftDerivedRecord r = run->rec;
	const SiftDerivedPayloadRange range = sift_derived_payload_range(&r);

	if (run->src_gran != range.logical_start || run->span != range.len)
	{
		uint64		rows = 0;

		if (*dir == NULL)
			*dir = sift_part_granule_dir(base_rel, base_part);
		for (uint32 k = 0; k < run->span; k++)
			rows += (*dir)[run->out_gran + k].nrows;
		r.part.nrows = rows;
		SIFT_INVARIANT(sift_derived_range_slice(&r, run->src_gran, run->span, false),
					   "relink carry slice within logical payload range");
		r.link.flags |= SIFT_DERIVED_BATCH_DV;
	}
	r.link.src_gen = desc->part_gen;
	r.link.src_dv_gen = 0;
	r.link.src_ndead = 0;
	r.link.flags &= ~SIFT_DERIVED_RETAINED;
	r.granule = run->out_gran;
	if (build->lookup_view != NULL)
		sift_derived_certify_lookup(&r, build->lookup_view->stamps.stamp);
	sift_derived_append_carried(build, &r);
	sift_derived_progress_carried(build, r.part.nrows);
}

bool
sift_merge_try_col_lineage_carry(const SiftPreaggIndexSpec *spec, const SiftPartDesc *desc,
								 const SiftCompactLineageView *lin, const SiftDerivedLedger *previous,
								 SiftDerivedBuild *build)
{
	const uint32 ng = desc->ngranules;
	const uint32 bad_flags = SIFT_DERIVED_SRC_PATCHED | SIFT_DERIVED_UNSETTLED_DV |
		SIFT_DERIVED_HAS_WHERE_EXC | SIFT_DERIVED_BATCH_CD;
	uint32		si;
	bool		any_col_lin = false;
	const SiftCompactLineageSrc *src;
	int			pos;
	SiftDerivedRecord r;
	SiftDerivedRecord *carried = NULL;
	int			ncarried = 0;
	int			cap = 0;
	uint32		covered = 0;
	uint64		total_rows = 0;

	if (previous == NULL || previous->n == 0 || spec->lookup.decl != NULL || spec->att_bloom == 0 ||
		lin->grans == NULL || lin->gran_att_bloom == NULL || ng == 0 || lin->hdr.ngranules != ng ||
		lin->hdr.out_nrows != desc->nrows)
		return false;
	si = lin->grans[0].src_idx;
	if (si >= lin->hdr.nsources)
		return false;
	for (uint32 g = 0; g < ng; g++)
	{
		if (!(lin->grans[g].flags & SIFT_CLNG_GRAN_EXACT) ||
			(lin->grans[g].flags & SIFT_CLNG_GRAN_DV_EXCISED) != 0 ||
			lin->grans[g].src_idx != si || lin->grans[g].src_granule != g ||
			(lin->gran_att_bloom[g] & spec->att_bloom) != 0)
			return false;
		if (lin->grans[g].flags & SIFT_CLNG_GRAN_COL_LINEAGE)
			any_col_lin = true;
	}
	if (!any_col_lin)
		return false;
	src = &lin->sources[si];
	pos = sift_derived_lower(previous, src->src_gen);
	while (sift_derived_next_record(previous, src->src_gen, &pos, &r))
	{
		if (r.link.derived_gen == 0 || (r.link.flags & bad_flags) != 0 ||
			r.link.src_dv_gen != 0 || r.link.src_ndead != 0)
		{
			if (carried != NULL)
				pfree(carried);
			return false;
		}
		if (r.link.flags & SIFT_DERIVED_BASE_DICT_REF)
		{
			for (int leaf = -1; (leaf = bms_next_member(spec->dict_leaves, leaf)) >= 0;)
			{
				bool		unmapped = false;
				uint32		ncodes = 0;
				const uint32 *cm = sift_compact_lineage_dict_map(lin, si, (uint16) leaf, &unmapped, &ncodes);

				if (unmapped || cm != NULL)
				{
					if (carried != NULL)
						pfree(carried);
					return false;
				}
			}
		}
		if (ncarried == cap)
		{
			int			ncap = cap > 0 ? Min(cap * 2, (int) (MaxAllocSize / sizeof(SiftDerivedRecord))) : 8;

			carried = carried != NULL
				? repalloc_array(carried, SiftDerivedRecord, ncap)
				: palloc_array(SiftDerivedRecord, ncap);
			cap = ncap;
		}
		r.link.src_gen = desc->part_gen;
		r.link.src_dv_gen = 0;
		r.link.src_ndead = 0;
		r.link.flags &= ~SIFT_DERIVED_RETAINED;
		carried[ncarried++] = r;
		if (previous->header.link_mode == SIFT_DERIVED_GRANULE_LINKS)
			covered += sift_derived_granule_span(&r);
		else
			covered = ng;
		total_rows += r.part.nrows;
	}
	if (ncarried == 0 || covered != ng || total_rows != desc->nrows)
	{
		if (carried != NULL)
			pfree(carried);
		return false;
	}
	for (int i = 0; i < ncarried; i++)
		sift_derived_append_carried(build, &carried[i]);
	pfree(carried);
	sift_derived_progress_carried(build, desc->nrows);
	return true;
}
