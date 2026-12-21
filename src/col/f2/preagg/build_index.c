/* check-memory: allow-allocs row buffers and decode allocations hold one base granule */
#include "postgres.h"
#include "core/bounds.h"
#include "col/f2/derived/dirty_plan.h"
#include "col/f2/derived/ledger_dir.h"

#include "access/sysattr.h"
#include "executor/executor.h"
#include "miscadmin.h"
#include "optimizer/optimizer.h"
#include "utils/memutils.h"

#include "col/f2/compact/corr_row.h"
#include "col/f2/compact/hybrid.h"
#include "col/f2/compact/transform_log.h"
#include "col/f2/del/delvec.h"
#include "col/f2/del/delvec_delta.h"
#include "col/f2/lookup/build.h"
#include "col/f2/lookup/deps.h"
#include "col/f2/part/format.h"
#include "col/f2/preagg/am.h"
#include "col/f2/preagg/build_read.h"
#include "col/f2/preagg/build_stream.h"
#include "col/f2/preagg/cd_stamp.h"
#include "col/f2/preagg/delta.h"
#include "col/f2/preagg/family_meta.h"
#include "col/f2/preagg/image.h"
#include "col/f2/preagg/index_range.h"
#include "col/f2/preagg/stats_test.h"
#include "col/f2/store/schema.h"
#include "col/granule/int.h"
#include "core/maint/sched.h"
#include "core/memtrack.h"

static void
write_payload(Relation index, SiftPartIn *in, SiftDerivedRecord *record, SiftDerivedBuild *build)
{
	in->bulk_tail = true;
	in->part_gen = record->link.derived_gen = sift_manifest_new_gen(index, 1);
	in->compress_sections = true;
	record->part = sift_part_write(index, in);
	SIFT_PREAGG_STAT_ADD(payload_bytes_written, record->part.nbytes);
	if (build->ledger.output == NULL || (build->ledger.output->pending == NULL && build->guard.armed))
		sift_uncommitted_guard_track_part(&build->guard, &record->part, SIFT_DERIVED_PART_ID);
}

static char *
serialize_dv(const SiftDv *dv, uint32 *len)
{
	SiftDvHorizon hz;

	sift_dvd_horizon_open(&hz);
	return sift_dvd_serialize(dv, &hz.ops, len);
}

typedef struct PackedPreaggSource
{
	const SiftPreaggPart *preagg;
	const SiftDerivedListPart *lookup;
	const char *section;
	const SiftDv *dv;
	const SiftGranuleStateSec *cd;
	uint32		part_ngranules;
	bool		batch_dv;
	bool		can_carry;
	bool		lookup_current;
	const uint8 *lookup_stale;
} PackedPreaggSource;

typedef struct PriorSourceCache
{
	MemoryContext cx;
	SiftDerivedRecord rec;
	PackedPreaggSource src;
	bool		valid;
} PriorSourceCache;

static PackedPreaggSource
packed_source(Relation index, const SiftDerivedRecord *old, const SiftPreaggIndexSpec *spec,
			  SiftDerivedBuild *build, const Bitmapset *local, const SiftDictEnc *const *dicts,
			  const SiftGranuleDesc *dir, const SiftDv *prior_dv)
{
	PackedPreaggSource source = {0};
	SiftPart *part;

	if (old == NULL || old->link.derived_gen == 0 || (old->link.flags & SIFT_DERIVED_GRANULE_PAYLOAD))
		return source;
	SIFT_PREAGG_STAT_ADD(prior_payload_opens, 1);
	part = sift_part_open_desc(index, &old->part, SIFT_DERIVED_PART_ID);
	if (!sift_preagg_dicts_match(index, old, part, spec, local, dicts))
		return source;
	source.part_ngranules = part->hdr.ngranules;
	source.batch_dv = (old->link.flags & SIFT_DERIVED_BATCH_DV) != 0;
	source.can_carry = source.batch_dv || sift_part_section(part, SEC_DELVEC) == NULL;
	source.dv = source.batch_dv ?
		sift_preagg_packed_dv(index, old, part, part->hdr.ngranules, part->hdr.nrows,
							  dir + sift_derived_payload_base_granule(old)) :
		prior_dv;
	if (spec->lookup.decl != NULL)
	{
		SiftDerivedListPart *dlp = sift_derived_list_open(index, part);

		if (dlp == NULL || !sift_derived_list_matches_plan(dlp, &spec->plan, spec->plan.ncols))
			return (PackedPreaggSource) {0};
		sift_derived_apply_lookup_cert(build->previous, old, &dlp->hdr.entity_stamp, &dlp->hdr.lookup_stamp);
		source.lookup = dlp;
		source.preagg = source.lookup->preagg;
		source.lookup_current = sift_derived_list_stamps_current(build->previous->verdict, source.lookup,
			build->lookup_view->snapshot);
		if (!source.lookup_current)
			source.lookup_stale = sift_derived_list_stale_slots(&spec->lookup, spec->plan.ncols, build->lookup_view,
																dlp, build->previous->verdict);
	}
	else if (spec->granularity != SIFT_PREAGG_GRANULE)
		source.preagg = (old->link.flags & SIFT_DERIVED_PART_PARTIALS) ?
			sift_preagg_part_open_section(index, part, SEC_PREAGG_ROLLUP) : NULL;
	else
		source.preagg = sift_preagg_part_open(index, part);
	if (source.preagg == NULL)
		return (PackedPreaggSource) {0};
	source.cd = sift_preagg_cd_read(index, old, part);
	source.section = sift_part_view_section(index, part, sift_part_section(part, source.preagg->sec_tag));
	source.section += source.preagg->sec_base;
	return source;
}

static void
ensure_prior_source(PriorSourceCache *cache, Relation index, const SiftDerivedRecord *r,
					const SiftPreaggIndexSpec *spec, SiftDerivedBuild *build, const Bitmapset *local,
					const SiftDictEnc *const *dicts, const SiftGranuleDesc *dir, const SiftDv *prior_dv)
{
	MemoryContext old_cx;

	if (r == NULL)
	{
		cache->valid = false;
		cache->src = (PackedPreaggSource) {0};
		return;
	}
	if (cache->valid && sift_derived_same_payload(&cache->rec, r))
	{
		cache->rec = *r;
		return;
	}
	MemoryContextReset(cache->cx);
	old_cx = MemoryContextSwitchTo(cache->cx);
	cache->src = packed_source(index, r, spec, build, local, dicts, dir, prior_dv);
	MemoryContextSwitchTo(old_cx);
	cache->rec = *r;
	cache->valid = true;
}

static bool
lookup_stale_at(const PackedPreaggSource *prior, const SiftDerivedRecord *rec, uint32 g)
{
	const uint32 pslot = sift_derived_range_slot(sift_derived_payload_range(rec), g);

	return prior->lookup != NULL && !prior->lookup_current &&
		(prior->lookup_stale == NULL || (prior->lookup_stale[pslot >> 3] & (1U << (pslot & 7))) != 0);
}

static bool
granule_clean_in_prior(const PackedPreaggSource *prior, const SiftDerivedRecord *rec,
					   const SiftPreaggPartInput *input, const SiftPreaggIndexSpec *spec, uint32 g)
{
	const SiftDerivedPayloadRange range = sift_derived_payload_range(rec);
	const uint32 pslot = sift_derived_range_slot(range, g);
	const SiftPreaggCdDigest cur_cd = input->cd_map != NULL ?
		sift_preagg_cd_granule_digest(sift_col_delta_gran_map(input->cd_map, g),
									  spec->att_bloom, spec->input_leaves, input->base->store) :
		(SiftPreaggCdDigest) {0, 0};

	if (!prior->batch_dv && prior->dv != NULL &&
		sift_dv_granule(prior->dv, g) != NULL && sift_dv_granule(prior->dv, g)->ndead > 0)
		return false;
	if (lookup_stale_at(prior, rec, g))
		return false;
	return sift_dv_granule_equal(prior->dv, prior->batch_dv ? pslot : g, input->dv, g) &&
		sift_preagg_cd_equal(sift_preagg_cd_slot(prior->cd, pslot), cur_cd);
}

static bool
range_clean_in_plan(const uint64 *dirty_bits, uint32 start, uint32 end)
{
	sift_phase_visit(sift_resource_id(col_derived_locality, range_clean_in_plan_visits, count));
	if (dirty_bits == NULL)
		return false;
	for (uint32 g = start; g < end; g++)
		if (dirty_bits[g / 64] & (UINT64_C(1) << (g % 64)))
			return false;
	return true;
}

static void
emit_carried_slice(const SiftDerivedRecord *reuse, SiftDerivedRecord record, const SiftGranuleDesc *dir,
				   uint32 run_start, uint32 run_end, bool certify, SiftDerivedBuild *build)
{
	const SiftDerivedPayloadRange range = sift_derived_payload_range(reuse);
	const uint32 span = run_end - run_start;
	const bool	full = run_start == range.logical_start && span == range.len;
	SiftDerivedRecord kept = *reuse;

	const bool	carry_unsettled = (record.link.flags & SIFT_DERIVED_UNSETTLED_DV) != 0 &&
		(kept.link.src_dv_gen == 0 || (kept.link.flags & SIFT_DERIVED_UNSETTLED_DV) != 0);

	kept.link.flags = (kept.link.flags & ~SIFT_DERIVED_UNSETTLED_DV) |
		(carry_unsettled ? SIFT_DERIVED_UNSETTLED_DV : 0) | SIFT_DERIVED_BATCH_DV;
	if (certify)
		sift_derived_certify_lookup(&kept, build->lookup_view->stamps.stamp);
	if (!full)
	{
		uint64		rows = 0;

		for (uint32 k = run_start; k < run_end; k++)
			rows += dir[k].nrows;
		kept.part.nrows = rows;
		SIFT_INVARIANT(sift_derived_range_slice(&kept, run_start, span, false),
					   "carry slice within logical payload range");
	}
	sift_derived_append_carried(build, &kept);
	SIFT_PREAGG_STAT_ADD(summary_granules_reused, span);
	sift_derived_progress_carried(build, kept.part.nrows);
	build->reused_batches++;
}

static void
write_cube(Relation index, const SiftPreaggIndexSpec *spec, const SiftPreaggPartInput *input,
		   const SiftDictEnc *const *dicts, const SiftGranuleDesc *dir, SiftSecInput sec,
		   SiftSecInput partials, SiftSecInput raw_sec, const SiftPreaggCdDigest *cd_digests,
		   const SiftPartDesc *desc, SiftDerivedRecord record, uint32 ng, uint64 rows, SiftDerivedBuild *build)
{
	const bool by_granule = spec->granularity == SIFT_PREAGG_GRANULE;
	SiftSecInput sections[9] = {sec};
	SiftPartIn in = {.part_id = SIFT_DERIVED_PART_ID, .level = desc->level, .ncols = spec->plan.ncols, .nrows = rows,
		.ngranules = !by_granule && sec.tag == SEC_PREAGG ? 1 : ng, .sections = sections, .nsections = 1,
		.granule_rows = input->part->hdr.granule_rows, .inline_extent_cap = -1};
	record.part.ngranules = in.ngranules;
	if (sec.data != NULL)
	{
		if (by_granule || sec.tag == SEC_DERIVED_LIST)
			record.link.flags |= SIFT_DERIVED_BATCH_DV;
		if (partials.data != NULL || partials.fill != NULL)
		{
			SIFT_INVARIANT(in.nsections < lengthof(sections), "append auxiliary section to the cube");
			sections[in.nsections++] = partials;
			if (!by_granule && (partials.tag == SEC_PREAGG_ROLLUP || partials.tag == SEC_LOOKUP_DEPS))
				record.link.flags |= SIFT_DERIVED_PART_PARTIALS;
		}
		if (raw_sec.data != NULL)
			sections[in.nsections++] = raw_sec;
		if (cd_digests != NULL || input->dv != NULL)
		{
			uint64		cd_len = 0; bool has_cd = false;
			void	   *cd_data = sift_preagg_cd_serialize(cd_digests, input->dv, desc->dv_gen, (desc->flags & SIFT_PART_FLAG_DV_SETTLED) != 0, record.granule, ng, &has_cd, &cd_len);
			if (cd_data != NULL)
			{
				SIFT_INVARIANT(in.nsections < lengthof(sections), "append granule state to the cube sections");
				sift_granule_state_ensure_compat(index);
				sections[in.nsections++] = (SiftSecInput) {.tag = SEC_GRANULE_STATE, .data = cd_data, .len = cd_len};
				if (has_cd) record.link.flags |= SIFT_DERIVED_BATCH_CD;
			}
		}
		if (spec->dict_leaves != NULL && input->local_dicts == NULL && input->remap == NULL && (sec.tag == SEC_DERIVED_LIST || by_granule))
			record.link.flags |= SIFT_DERIVED_BASE_DICT_REF;
		else if (spec->dict_leaves != NULL)
		{
			const SiftPartBuf dict = sift_dicts_section(dicts, spec->plan.ncols, input->base->store->spec.compress_alg, NULL);
			SIFT_INVARIANT(in.nsections < lengthof(sections), "append a dictionary to the cube sections");
			if (dict.len > 0)
				sections[in.nsections++] = (SiftSecInput) {.tag = SEC_DICTS, .data = dict.data, .len = dict.len};
		}
		if (input->dv != NULL && (by_granule || sec.tag == SEC_DERIVED_LIST ||
			(record.granule == 0 && !(record.link.flags & SIFT_DERIVED_HAS_WHERE_EXC) &&
			 (spec->lookup.decl != NULL || !(record.link.flags & SIFT_DERIVED_BASE_DICT_REF)))))
		{
			SiftSecInput dv = {.tag = SEC_DELVEC};
			if (by_granule || sec.tag == SEC_DERIVED_LIST)
			{
				SiftDv slice;
				SiftDvGran *grans = NULL;
				if (sift_preagg_dv_slice(input->dv, record.granule, ng, &slice, &grans))
				{
					SiftDvHorizon hz;
					sift_dvd_horizon_open(&hz);
					dv.data = sift_dvd_serialize_packed(&slice, dir + record.granule, &hz.ops, &dv.len);
					pfree(grans);
				}
			}
			else
			{
				uint32 len;
				dv.data = serialize_dv(input->dv, &len);
				dv.len = len;
			}
			SIFT_INVARIANT(in.nsections < lengthof(sections), "append a delete vector to the cube sections");
			if (dv.data != NULL)
				sections[in.nsections++] = dv;
		}
		const bool	has_deps = partials.tag == SEC_LOOKUP_DEPS && (partials.data != NULL || partials.fill != NULL);
		const bool	has_rdep = has_deps && (partials.data != NULL ? (((const SiftLookupDepsHdr *) partials.data)->flags & SIFT_LDEP_HDR_HAS_RDEP) != 0 : sift_deps_writer_has_rdep(partials.fill_arg));
		sift_preagg_f24_append_sections(index, spec, input, dicts, dir, &sec, record.link.flags, record.granule, ng, sections, &in.nsections, lengthof(sections));
		write_payload(index, &in, &record, build);
		if (has_deps) sift_lookup_deps_note_written(index, has_rdep);
	}
	sift_derived_append(build, &record);
}

static void
build_cube(Relation heap, Relation index, const SiftDerivedBase *base, const SiftPartDesc *desc, uint32 part_id,
		   const SiftPreaggIndexSpec *spec, SiftDerivedRecord record, uint32 first, uint32 end,
		   SiftDerivedBuild *build, const SiftPreaggRangeSink *sink)
{
	SiftPart *part = sift_part_open_desc(base->rel, desc, part_id);
	const SiftGranuleDesc *dir = sift_part_granule_dir(base->rel, part);
	const SiftColRemap *remap = base->store->host->build_col_remap != NULL ?
		base->store->host->build_col_remap(base->store, base->rel, part, CurrentMemoryContext) : NULL;
	const bool has_lookup = spec->lookup.decl != NULL;
	const bool by_granule = spec->granularity == SIFT_PREAGG_GRANULE;
	const bool batch = by_granule || has_lookup;
	const uint64 target = sift_preagg_batch_target(build->budget);
	const SiftDerivedLedger *previous = build->previous;
	const SiftDerivedRecord *old = previous != NULL ? sift_derived_record(previous, desc->part_gen) : NULL;
	SiftDerivedPredicate predicate = sift_derived_predicate_begin(heap, spec->predicate);
	MemoryContext outer = CurrentMemoryContext;
	MemoryContext gran_cx = sift_mem_allocset_create(outer, "sift preagg base granule");
	MemoryContext prior_cx = sift_mem_allocset_create(outer, "sift preagg previous payload");
	MemoryContext batch_cx = sift_mem_allocset_create(outer, "sift preagg payload");
	const SiftDictEnc **dicts = palloc0_array(const SiftDictEnc *, spec->plan.ncols);
	bool *want = palloc0_array(bool, spec->plan.ncols);
	bool *phys_want;
	bool *pred_want = NULL;
	bool *pred_phys = NULL;
	SiftPreaggPartInput input = {.base = base,.part = part,.remap = remap,.predicate = &predicate};
	PriorSourceCache prior = {.cx = prior_cx};
	const SiftPreaggSectionOpener runs = {.index = index, .ncols = spec->plan.ncols, .level = desc->level,
		.granule_rows = part->hdr.granule_rows};
	const SiftDv *prior_dv = NULL;
	bool part_partials;
	bool has_local_dicts;

	input.cd_map = sift_preagg_cd_load_part(base->rel, build->plan, part_id, desc->part_gen, part->hdr.ngranules, spec->att_bloom);
	part_partials = !by_granule && sink == NULL &&
		(has_lookup || (end - first > 1 &&
		 ((spec->stream_caps.summary_flags & SIFT_PSTREAM_EXTREMA) != 0 ||
		  sift_preagg_plan_keeps_fact_lists(&spec->plan) || input.cd_map != NULL || (old != NULL && (old->link.flags & SIFT_DERIVED_PART_PARTIALS)))));
	if (!by_granule && !part_partials)
		old = NULL;
	if ((desc->flags & SIFT_PART_FLAG_DV_SETTLED) && desc->dv_blk != InvalidBlockNumber)
	{
		uint16 *grows = palloc_array(uint16, Max(part->hdr.ngranules, 1));

		for (uint32 g = 0; g < part->hdr.ngranules; g++)
			grows[g] = dir[g].nrows;
		input.dv = sift_dv_read(base->rel, desc, part_id, grows);
	}
	if (old != NULL && !by_granule && !(old->link.flags & SIFT_DERIVED_PART_PARTIALS) &&
		!(has_lookup && old->part.ngranules == part->hdr.ngranules))
		old = NULL;
	if (old != NULL && old->link.derived_gen != 0 &&
		!(old->link.flags & (SIFT_DERIVED_GRANULE_PAYLOAD | SIFT_DERIVED_BATCH_DV)))
	{
		if (by_granule)
		{
			SiftPart *prior_part = sift_part_open_desc(index, &old->part, SIFT_DERIVED_PART_ID);

			prior_dv = sift_preagg_packed_dv(index, old, prior_part, part->hdr.ngranules, part->hdr.nrows, dir);
		}
		else
		{
			prior_dv = sift_preagg_cd_part_dv(index, old, dir, part->hdr.ngranules);
			if (old->link.src_dv_gen != 0 && prior_dv == NULL)
				old = NULL;
		}
	}
	input.local_dicts = sift_preagg_part_dicts(base->rel, part, remap, spec, dicts);
	has_local_dicts = input.local_dicts != NULL;
	for (int leaf = -1; (leaf = bms_next_member(spec->input_leaves, leaf)) >= 0;)
		want[leaf] = true;
	phys_want = sift_preagg_physical_columns(&input, want);
	if (predicate.qual != NULL)
	{
		bool		any_non_pred = false;

		pred_want = palloc0_array(bool, spec->plan.ncols);
		sift_preagg_want_predicate(&input, pred_want);
		for (int c = 0; c < spec->plan.ncols; c++)
			if (want[c] && !pred_want[c])
			{
				any_non_pred = true;
				break;
			}
		if (any_non_pred)
			pred_phys = sift_preagg_physical_columns(&input, pred_want);
		else
			pred_want = NULL;
	}
	for (uint32 g = first; g < end;)
	{
		const uint32 start = g;
		const SiftDerivedRecord *reuse = NULL;
		SiftDerivedRecord batch_record = record;
		SiftSecInput sec = {.tag = SEC_PREAGG}, partials = {.tag = SEC_PREAGG_ROLLUP}, raw_sec = {0};
		SiftPreaggCdDigest *batch_cd = NULL;
		SiftPreaggBudget budget = {.slack = SIFT_PAG_BUDGET_SLACK,
			.cap = has_lookup ? build->budget : batch ? 0 : build->budget / 2};
		SiftDerivedListBuild *lookup;
		SiftPreaggStream *stream;
		SiftPreaggBuild *pa;
		SiftPreaggImage *images = NULL;
		uint32 stop = end;
		uint64 rows = 0, decoded_rows = 0, copied_rows = 0;
		bool complete = true;

		MemoryContextSwitchTo(batch_cx);
		if (sink == NULL && old != NULL &&
			(by_granule || (has_lookup && previous->header.link_mode == SIFT_DERIVED_GRANULE_LINKS)))
		{
			reuse = (prior.valid && sift_derived_range_contains(sift_derived_payload_range(&prior.rec), start)) ?
				&prior.rec : sift_derived_granule_record(previous, desc->part_gen, start);
			if (reuse != NULL && !(reuse->link.flags & SIFT_DERIVED_GRANULE_PAYLOAD))
			{
				const SiftDerivedPayloadRange range = sift_derived_payload_range(reuse);
				const uint32 r_end = sift_derived_range_end(range);
				const uint32 r_stop = Min(end, r_end);

				if (range.payload_id != 0 && start == range.logical_start && r_stop == r_end &&
					spec->lookup.decl == NULL && (reuse->link.flags & SIFT_DERIVED_BATCH_DV) &&
					range_clean_in_plan(build->plan_dirty_bits, start, r_end))
				{
					emit_carried_slice(reuse, record, dir, start, r_end, false, build);
					g = r_end;
					MemoryContextSwitchTo(outer);
					MemoryContextReset(batch_cx);
					continue;
				}
				if (range.payload_id != 0 && sift_derived_range_contains(range, start))
				{
					ensure_prior_source(&prior, index, reuse, spec, build, input.local_dicts, dicts, dir, prior_dv);
					if (prior.src.preagg != NULL && prior.src.can_carry)
					{
						const bool	can_slice = sift_format_write_ceiling >= SIFT_F2_FMT_2_4 &&
							prior.src.batch_dv && prior.src.part_ngranules <= UINT16_MAX;
						const bool	certify = prior.src.lookup != NULL && !prior.src.lookup_current;
						uint32		clean_end = start;

						while (clean_end < r_stop &&
							   granule_clean_in_prior(&prior.src, &prior.rec, &input, spec, clean_end))
							clean_end++;
						if (clean_end == r_stop && start == range.logical_start && r_stop == r_end)
						{
							emit_carried_slice(&prior.rec, record, dir, start, r_stop, certify, build);
							g = r_stop;
							MemoryContextSwitchTo(outer);
							MemoryContextReset(batch_cx);
							continue;
						}
						if (can_slice)
						{
							if (clean_end > start)
							{
								emit_carried_slice(&prior.rec, record, dir, start, clean_end, certify, build);
								g = clean_end;
								MemoryContextSwitchTo(outer);
								MemoryContextReset(batch_cx);
								continue;
							}
							stop = start + 1;
							while (stop < r_stop &&
								   !granule_clean_in_prior(&prior.src, &prior.rec, &input, spec, stop))
								stop++;
						}
						else
							stop = r_stop;
					}
					else
						stop = r_stop;
				}
			}
		}
		if (has_local_dicts)
		{
			const SiftDerivedRecord *img_reuse = old != NULL ? sift_derived_granule_record(previous, desc->part_gen, start) : NULL;
			bool		img_ok = false;

			if (img_reuse != NULL && img_reuse->granule <= start && img_reuse->link.derived_gen != 0 &&
				!(img_reuse->link.flags & (SIFT_DERIVED_GRANULE_PAYLOAD | SIFT_DERIVED_BASE_DICT_REF | SIFT_DERIVED_HAS_WHERE_EXC)))
			{
				const SiftPart *p = sift_part_open_desc(index, &img_reuse->part, SIFT_DERIVED_PART_ID);
				const bool	img_batch_dv = (img_reuse->link.flags & SIFT_DERIVED_BATCH_DV) != 0;
				const SiftDv *img_dv = img_batch_dv ?
					sift_preagg_packed_dv(index, img_reuse, p, p->hdr.ngranules, p->hdr.nrows,
										  dir + sift_derived_payload_base_granule(img_reuse)) :
					prior_dv;
				const uint32 img_stop = Min(stop, img_reuse->granule + sift_derived_granule_span(img_reuse));

				if (sift_preagg_image_deletes_preserved(index, img_reuse, p, img_dv,
														img_batch_dv ? sift_derived_payload_base_granule(img_reuse) : 0,
														input.dv, base, spec, input.cd_map,
														input.local_dicts, predicate.attrs, start, img_stop))
				{
					img_ok = true;
					for (int c = -1; (c = bms_next_member(input.local_dicts, c)) >= 0;)
						if ((dicts[c] = sift_preagg_index_dictionary(index, p, c)) == NULL)
						{
							img_ok = false;
							break;
						}
					/* Copied cells keep their dictionary codes, so this batch cannot cross the old dictionary's range. */
					if (img_ok)
						stop = img_stop;
				}
			}
			if (!img_ok)
				images = sift_preagg_images_begin(input.local_dicts, spec->plan.ncols, dicts);
		}
		lookup = has_lookup ? sift_derived_list_begin_on_view(&spec->lookup, &spec->plan, stop - start,
			build->lookup_view, by_granule || part_partials, by_granule || part_partials, budget.cap) : NULL;
		stream = !by_granule && !has_lookup && !part_partials ?
			sift_preagg_stream_begin(&spec->plan, &budget, images == NULL ? &runs : NULL) : NULL;
		pa = has_lookup || stream != NULL ? NULL : sift_preagg_v2_begin(&spec->plan, batch ? Min(stop - start, 16) : stop - start, &budget);
		if (batch && pa != NULL)
			sift_preagg_v2_stage_granules(pa);
		batch_cd = sift_preagg_cd_begin(input.cd_map, stop - start);
		if (has_lookup && lookup == NULL)
			g = end;
		while (g < stop)
		{
			const uint32 slot = g - start;
			const SiftPreaggCdDigest cur_cd = input.cd_map != NULL ?
				sift_preagg_cd_granule_digest(sift_col_delta_gran_map(input.cd_map, g), spec->att_bloom, spec->input_leaves, base->store) :
				(SiftPreaggCdDigest) {0, 0};

			CHECK_FOR_INTERRUPTS();
			if (sift_maint_step_lock_waiter())
			{
				complete = false;
				break;
			}
			if (batch && pa != NULL)
				sift_preagg_v2_grow(pa, slot + 1);
			if (old != NULL && images == NULL && (by_granule || part_partials))
			{
				const SiftDerivedRecord *r = previous->header.link_mode != SIFT_DERIVED_GRANULE_LINKS ? old :
					(prior.valid && prior.rec.granule <= g &&
					 g < prior.rec.granule + sift_derived_granule_span(&prior.rec)) ?
					&prior.rec : sift_derived_granule_record(previous, desc->part_gen, g);

				ensure_prior_source(&prior, index, r, spec, build, input.local_dicts, dicts, dir, prior_dv);
			}
			MemoryContextSwitchTo(gran_cx);
			if (batch_cd != NULL)
				batch_cd[slot] = cur_cd;
			if (images == NULL && prior.valid && prior.src.preagg != NULL)
			{
				const uint32 pslot = sift_derived_payload_slot(&prior.rec, g);
				const bool	prior_clean = sift_dv_granule_equal(prior.src.dv, prior.src.batch_dv ? pslot : g, input.dv, g) &&
					sift_preagg_cd_equal(sift_preagg_cd_slot(prior.src.cd, pslot), cur_cd);

				if (prior_clean && (prior.src.lookup == NULL || prior.src.lookup_current ||
					sift_derived_list_build_granule_current(lookup, prior.src.lookup, pslot)))
				{
					batch_record.link.flags |= prior.rec.link.flags & SIFT_DERIVED_HAS_WHERE_EXC;
					SIFT_PREAGG_STAT_ADD(summary_granules_reused, 1);
					complete &= lookup != NULL ?
						sift_derived_list_copy_granule_remap(lookup, prior.src.lookup, prior.src.section, pslot, slot, &dir[g], NULL, !prior.src.lookup_current) :
						sift_preagg_v2_copy_granule(pa, index, prior.src.preagg, prior.src.section, pslot, slot, &dir[g], NULL, NULL);
					copied_rows += dir[g].nrows;
				}
				else if (prior_clean && lookup != NULL && prior.src.lookup != NULL && prior.src.lookup->has_raw_cube &&
					sift_derived_list_remap_granule(lookup, prior.src.lookup, pslot, slot, &dir[g]))
				{
					batch_record.link.flags |= prior.rec.link.flags & SIFT_DERIVED_HAS_WHERE_EXC;
					SIFT_PREAGG_STAT_ADD(summary_granules_reused, 1);
					build->scanned_bytes += dir[g].data_len;
					copied_rows += dir[g].nrows;
				}
				else
				{
					complete &= sift_preagg_add_granule(pa, stream, lookup, g, slot, &dir[g], &input, spec, want, phys_want, pred_want, pred_phys, dicts, images);
					build->granules_read++;
					build->base_rows_rescanned += dir[g].nrows;
					SIFT_PREAGG_STAT_ADD(base_rows_rescanned, dir[g].nrows);
					build->scanned_bytes += dir[g].data_len;
					decoded_rows += dir[g].nrows;
				}
			}
			else
			{
				complete &= sift_preagg_add_granule(pa, stream, lookup, g, slot, &dir[g], &input, spec, want, phys_want, pred_want, pred_phys, dicts, images);
				build->granules_read++;
				build->base_rows_rescanned += dir[g].nrows;
				SIFT_PREAGG_STAT_ADD(base_rows_rescanned, dir[g].nrows);
				build->scanned_bytes += dir[g].data_len;
				decoded_rows += dir[g].nrows;
			}
			rows += dir[g++].nrows;
			MemoryContextSwitchTo(batch_cx);
			MemoryContextReset(gran_cx);
			if ((!complete && stream != NULL) ||
				(batch && ((lookup != NULL ? sift_derived_list_used(lookup) :
							budget.used_exempt + budget.used[0] + budget.used[1]) >= target ||
						   (sink == NULL && sift_derived_budget_hit(build)))))
				break;
		}
		if (sift_maint_step_lock_waiter())
		{
			if (lookup != NULL) sift_derived_list_abort(lookup);
			MemoryContextSwitchTo(outer); MemoryContextReset(batch_cx);
			break;
		}
		const bool images_ok = images == NULL || sift_preagg_images_finish(images, input.local_dicts, dicts);
		const SiftDictEnc *const *remap_images = images != NULL ? dicts : NULL;

		if (lookup != NULL)
		{
			bool deps_refs = false;
			sec.tag = SEC_DERIVED_LIST;
			if (images_ok) { sift_derived_list_set_deps_out(lookup, &partials, &raw_sec, &deps_refs); sec.data = sift_derived_list_finish(lookup, g - start, remap_images, &sec.len); }
			else sift_derived_list_abort(lookup);
			batch_record.link.flags |= sift_derived_list_link_flags(sec.data) | (deps_refs ? SIFT_DERIVED_LOOKUP_REFS : 0);
		}
		else if (stream != NULL && complete && images_ok)
			sec.data = sift_preagg_stream_finish(stream, remap_images, &sec.len);
		else if (pa != NULL && (complete || by_granule) && images_ok && (images == NULL || sift_preagg_v2_remap_images(pa, g - start, dicts, spec->plan.ncols)))
		{
			if (part_partials)
			{
				partials.data = sift_preagg_v2_finish_ng(pa, g - start, &partials.len);
				sec.data = sift_preagg_rollup_partials(index, spec, dicts, g - start, rows, part->hdr.granule_rows, desc->level, partials, &sec.len);
				if (sec.data == NULL)
					partials = (SiftSecInput) {0};
			}
			else
				sec.data = sift_preagg_v2_finish_ng(pa, g - start, &sec.len);
		}
		else if (part_partials && !complete)
		{
			part_partials = false;
			g = start;
			MemoryContextSwitchTo(outer);
			MemoryContextReset(batch_cx);
			continue;
		}
		if (!complete || (has_local_dicts && sec.data == NULL))
			batch_record.link.flags |= SIFT_DERIVED_HAS_WHERE_EXC;
		batch_record.granule = start;
		if (sink == NULL || !sink->stage(sink->arg, sec.data, (SiftPreaggRange) {.first = start, .ngranules = by_granule ? g - start : 1, .granule_rows = part->hdr.granule_rows, .flags = batch_record.link.flags, .rows = rows, .len = sec.len}))
			write_cube(index, spec, &input, dicts, dir, sec, partials, raw_sec, batch_cd, desc, batch_record, g - start, rows, build);
		if (partials.tag == SEC_LOOKUP_DEPS && partials.fill != NULL)
			sift_deps_writer_close(partials.fill_arg);
		sift_derived_progress_rows(build, decoded_rows);
		sift_derived_progress_copied(build, copied_rows);
		MemoryContextSwitchTo(outer);
		MemoryContextReset(batch_cx);
		if (!batch || (sink == NULL && g < end && sift_derived_budget_yield(build, g)))
			break;
	}
	if (input.cd_map != NULL)
		sift_col_delta_part_map_free(input.cd_map);
	MemoryContextDelete(batch_cx);
	MemoryContextDelete(prior_cx);
	MemoryContextDelete(gran_cx);
	sift_derived_predicate_end(&predicate);
}

static bool
try_fold_dv_delta(Relation heap, Relation index, const SiftDerivedBase *base, const SiftPreaggIndexSpec *spec,
				  const SiftPartDesc *part, uint32 part_id, SiftDerivedBuild *build)
{
	const bool	dv_settled = (part->flags & SIFT_PART_FLAG_DV_SETTLED) != 0 && part->dv_blk != InvalidBlockNumber;
	const SiftDerivedRecord *old = build->previous != NULL ? sift_derived_record(build->previous, part->part_gen) : NULL;
	SiftPart   *bpart;
	const SiftGranuleDesc *dir;
	uint16	   *grows;
	SiftDv	   *dv;
	SiftDv	   *prev_dv = NULL;
	SiftPreaggDvGran *grans;
	int			ngrans = 0;
	SiftDerivedPredicate predicate = {0};
	bool	   *pred_want = NULL;
	bool	   *pred_phys = NULL;
	MemoryContext gran_cx = NULL;
	SiftSecInput sections[3] = {{.tag = SEC_PREAGG}};
	int			nsections = 1;
	int			p = 0;
	uint64		fold_rows = 0;
	bool		ok = false;

	if (spec->ncond_streams > 0 || !dv_settled || part->ndead == 0 || old == NULL || old->link.derived_gen == 0 ||
		(old->link.flags & (SIFT_DERIVED_HAS_WHERE_EXC | SIFT_DERIVED_BASE_DICT_REF | SIFT_DERIVED_UNSETTLED_DV)))
		return false;
	if (old->link.src_dv_gen == 0 && old->link.src_ndead != 0)
		return false;
	if (old->link.src_dv_gen != 0 &&
		(part->ndead < old->link.src_ndead || !sift_preagg_part_delta_ok(part->nrows, part->ndead - old->link.src_ndead)))
		return false;
	if (old->link.src_dv_gen == 0 && !sift_preagg_part_delta_ok(part->nrows, part->ndead))
		return false;
	bpart = sift_part_open_desc(base->rel, part, part_id);
	if (base->store->host->build_col_remap != NULL &&
		base->store->host->build_col_remap(base->store, base->rel, bpart, CurrentMemoryContext) != NULL)
		return false;
	dir = sift_part_granule_dir(base->rel, bpart);
	grows = palloc_array(uint16, Max(bpart->hdr.ngranules, 1));
	for (uint32 g = 0; g < bpart->hdr.ngranules; g++)
		grows[g] = dir[g].nrows;
	if (old->link.src_dv_gen != 0 &&
		(prev_dv = (SiftDv *) sift_preagg_cd_part_dv(index, old, dir, bpart->hdr.ngranules)) == NULL)
		return false;
	dv = sift_dv_read(base->rel, part, part_id, grows);
	grans = palloc0_array(SiftPreaggDvGran, Max(dv->ndirty, 1));
	if (spec->predicate != NIL)
	{
		predicate = sift_derived_predicate_begin(heap, spec->predicate);
		pred_want = palloc0_array(bool, spec->plan.ncols);
		sift_preagg_want_predicate(&(SiftPreaggPartInput) {.base = base, .predicate = &predicate}, pred_want);
		pred_phys = sift_preagg_physical_columns(&(SiftPreaggPartInput) {.base = base, .part = bpart}, pred_want);
		gran_cx = sift_mem_allocset_create(CurrentMemoryContext, "sift preagg dv predicate");
	}
	for (int k = 0; k < dv->ndirty; k++)
	{
		const SiftDvGran *dg = &dv->gran[k];
		const uint32 g = dg->granule_id;
		const SiftDvGran *pg = NULL;
		uint16		diff_buf[SIFT_PREAGG_DEAD_MAX];
		uint16		ndiff = 0;
		uint16	   *rows;
		uint16		n = 0;

		if (prev_dv != NULL && p < prev_dv->ndirty && prev_dv->gran[p].granule_id < g)
			goto cleanup;
		if (prev_dv != NULL && p < prev_dv->ndirty && prev_dv->gran[p].granule_id == g)
			pg = &prev_dv->gran[p++];
		if (dg->ndead == 0)
		{
			if (pg != NULL && pg->ndead > 0)
				goto cleanup;
			continue;
		}
		if (pg == NULL)
		{
			if (!sift_preagg_delta_ok(dir[g].nrows, dg->ndead))
				goto cleanup;
			ndiff = (uint16) dg->ndead;
			memcpy(diff_buf, dg->rows, (Size) ndiff * sizeof(uint16));
		}
		else
		{
			int			i = 0,
						j = 0;

			if (dg->ndead == pg->ndead && memcmp(dg->rows, pg->rows, (Size) dg->ndead * sizeof(uint16)) == 0)
				continue;
			while (i < dg->ndead || j < pg->ndead)
			{
				if (j == pg->ndead || (i < dg->ndead && dg->rows[i] < pg->rows[j]))
				{
					if (ndiff >= SIFT_PREAGG_DEAD_MAX)
						goto cleanup;
					diff_buf[ndiff++] = dg->rows[i++];
				}
				else if (i < dg->ndead && dg->rows[i] == pg->rows[j])
				{
					i++;
					j++;
				}
				else
					goto cleanup;
			}
			if (ndiff == 0)
				continue;
			if (!sift_preagg_delta_ok(dir[g].nrows, ndiff))
				goto cleanup;
		}
		rows = palloc_array(uint16, ndiff);
		if (spec->predicate != NIL)
		{
			MemoryContext outer = MemoryContextSwitchTo(gran_cx);
			SiftColIn  *cols = palloc_array(SiftColIn, base->store->spec.ncols);
			const bool *selected;
			bool		read_ok;

			read_ok = sift_preagg_read_granule(&(SiftPreaggPartInput) {.base = base, .part = bpart, .predicate = &predicate},
											   NULL, g, &dir[g], pred_want, pred_phys, NULL, NULL, NULL, NULL,
											   cols, &selected, NULL);
			if (read_ok)
				for (int r = 0; r < ndiff; r++)
					if (selected == NULL || selected[diff_buf[r]])
						rows[n++] = diff_buf[r];
			MemoryContextSwitchTo(outer);
			MemoryContextReset(gran_cx);
			if (!read_ok)
				goto cleanup;
		}
		else
		{
			memcpy(rows, diff_buf, (Size) ndiff * sizeof(uint16));
			n = ndiff;
		}
		if (n > 0)
			grans[ngrans++] = (SiftPreaggDvGran) {.granule = g, .nrows = n, .rows = rows};
		fold_rows += dir[g].nrows;
		build->scanned_bytes += dir[g].data_len;
	}
	if (prev_dv != NULL && p < prev_dv->ndirty)
		goto cleanup;
	if (ngrans > 0)
	{
		SiftPreaggDvPart delta = {.desc = *part, .part_id = part_id, .ngrans = ngrans, .grans = grans};
		SiftPreaggDvState *st = build->am_state;
		const int max_deltas = MaxAllocSize / sizeof(SiftPreaggDvPart);
		uint32		dvlen = 0;
		char	   *dvdata;

		if (st != NULL && st->ndeltas >= max_deltas)
			goto cleanup;
		if (!sift_preagg_dv_subtract_section(index, base->rel, spec, old, &delta, 1, sections, &nsections))
			goto cleanup;
		dvdata = serialize_dv(dv, &dvlen);
		SIFT_INVARIANT(nsections < lengthof(sections), "append a delete vector to the pre-aggregate sections");
		sections[nsections++] = (SiftSecInput) {.tag = SEC_DELVEC, .data = dvdata, .len = dvlen};
	}
	{
		SiftDerivedRecord record = {.link = {.src_gen = part->part_gen, .src_ndead = part->ndead, .src_dv_gen = part->dv_gen,
			.flags = spec->granularity == SIFT_PREAGG_GLOBAL ? (old->link.flags & SIFT_DERIVED_GLOBAL_MEMBER) : 0}};

		if (ngrans > 0)
		{
			SiftPartIn in = {.part_id = SIFT_DERIVED_PART_ID, .level = part->level, .ncols = spec->plan.ncols,
				.nrows = part->nrows, .ngranules = 1, .sections = sections, .nsections = nsections, .inline_extent_cap = -1};

			write_payload(index, &in, &record, build);
			sift_derived_append(build, &record);
		}
		else
		{
			record.link.derived_gen = old->link.derived_gen;
			record.part = old->part;
			SIFT_PREAGG_STAT_ADD(summary_granules_reused, part->ngranules);
			sift_derived_append_carried(build, &record);
		}
		if ((record.link.flags & SIFT_DERIVED_GLOBAL_MEMBER) && ngrans > 0)
		{
			MemoryContext saved = MemoryContextSwitchTo(build->guard.cx);
			SiftPreaggDvState *st = build->am_state;
			SiftPreaggDvPart *dst;
			const int max_deltas = MaxAllocSize / sizeof(SiftPreaggDvPart);

			if (st == NULL)
			{
				build->am_state = st = palloc0_object(SiftPreaggDvState);
				st->base_rel = base->rel;
			}
			if (st->ndeltas == st->cap)
			{
				st->cap = Min(Max(st->cap * 2, 4), max_deltas);
				st->deltas = st->deltas != NULL ? repalloc_array(st->deltas, SiftPreaggDvPart, st->cap) :
					palloc_array(SiftPreaggDvPart, st->cap);
			}
			dst = &st->deltas[st->ndeltas++];
			*dst = (SiftPreaggDvPart) {.desc = *part, .part_id = part_id, .ngrans = ngrans,
				.grans = palloc_array(SiftPreaggDvGran, ngrans)};
			for (int k = 0; k < ngrans; k++)
			{
				dst->grans[k] = grans[k];
				dst->grans[k].rows = palloc_array(uint16, grans[k].nrows);
				memcpy(dst->grans[k].rows, grans[k].rows, (Size) grans[k].nrows * sizeof(uint16));
			}
			MemoryContextSwitchTo(saved);
		}
		build->base_rows_rescanned += fold_rows;
		SIFT_PREAGG_STAT_ADD(base_rows_rescanned, fold_rows);
		if (part->nrows > fold_rows)
			sift_derived_progress_carried(build, part->nrows - fold_rows);
		ok = true;
	}
cleanup:
	if (gran_cx != NULL)
		MemoryContextDelete(gran_cx);
	sift_derived_predicate_end(&predicate);
	return ok;
}

static bool
try_fold_cd_delta(Relation heap, Relation index, const SiftDerivedBase *base, const SiftPreaggIndexSpec *spec,
				  const SiftPartDesc *part, uint32 part_id, SiftDerivedBuild *build)
{
	const SiftDerivedRecord *old = build->previous != NULL ? sift_derived_record(build->previous, part->part_gen) : NULL;
	const bool has_dv = part->dv_blk != InvalidBlockNumber;
	const uint64 cur_dv_gen = has_dv ? part->dv_gen : 0;
	const uint64 cur_ndead = has_dv ? part->ndead : 0;
	const SiftPartSpec *layout = &base->store->spec;
	SiftPart   *bpart;
	SiftPart   *old_part;
	const SiftGranuleDesc *dir;
	SiftColDeltaPartMap *cd_map;
	SiftDv	   *dv = NULL;
	DeadBits	dead = NULL;
	int			dvi = 0;
	bool	   *want;
	bool	   *phys_want;
	MemoryContext outer = CurrentMemoryContext;
	MemoryContext work_cx;
	MemoryContext gran_cx;
	SiftCorrRowBuf corr;
	uint64		fold_rows = 0;
	uint64		pa_len = 0;
	const void *pa_data;
	uint64		old_dv_len = 0;
	const void *old_dv_data = NULL;
	void	   *out_data = NULL;
	uint64		out_len = 0;
	SiftSecInput sections[2];
	int			nsections = 0;
	bool		ok = false;

	if (spec->ncond_streams > 0 || spec->predicate != NIL ||
		old == NULL || old->link.derived_gen == 0 || old->part.ngranules != 1 ||
		(old->link.flags & (SIFT_DERIVED_HAS_WHERE_EXC | SIFT_DERIVED_BASE_DICT_REF | SIFT_DERIVED_UNSETTLED_DV)) ||
		old->link.src_dv_gen != cur_dv_gen || old->link.src_ndead != cur_ndead)
		return false;
	bpart = sift_part_open_desc(base->rel, part, part_id);
	if (base->store->host->build_col_remap != NULL &&
		base->store->host->build_col_remap(base->store, base->rel, bpart, CurrentMemoryContext) != NULL)
		return false;
	cd_map = sift_preagg_cd_load_part(base->rel, build->plan, part_id, part->part_gen,
									  bpart->hdr.ngranules, spec->att_bloom);
	if (cd_map == NULL)
		return false;
	work_cx = sift_mem_allocset_create(outer, "sift preagg cd fold");
	gran_cx = sift_mem_allocset_create(work_cx, "sift preagg cd gran");
	MemoryContextSwitchTo(work_cx);
	dir = sift_part_granule_dir(base->rel, bpart);
	if (has_dv && (part->flags & SIFT_PART_FLAG_DV_SETTLED))
	{
		uint16	   *grows = palloc_array(uint16, Max(bpart->hdr.ngranules, 1));

		for (uint32 g = 0; g < bpart->hdr.ngranules; g++)
			grows[g] = dir[g].nrows;
		dv = sift_dv_read(base->rel, part, part_id, grows);
	}
	want = palloc0_array(bool, layout->ncols);
	for (int leaf = -1; (leaf = bms_next_member(spec->input_leaves, leaf)) >= 0;)
		want[leaf] = true;
	phys_want = sift_preagg_physical_columns(&(SiftPreaggPartInput) {.base = base, .part = bpart}, want);
	sift_corr_row_init(&corr, base->rel, work_cx);
	corr.enabled = true;
	for (uint32 g = 0; g < bpart->hdr.ngranules; g++)
	{
		const SiftColDeltaGranMap *gm = sift_col_delta_gran_map(cd_map, g);
		const SiftDvGran *dg = NULL;
		SiftRowBuf *rb;
		char	   *bytes;
		SiftGranuleView view;
		SiftCorrSnap *snap;
		MemoryContext saved;

		while (dv != NULL && dvi < dv->ndirty && dv->gran[dvi].granule_id < g)
			dvi++;
		if (dv != NULL && dvi < dv->ndirty && dv->gran[dvi].granule_id == g)
			dg = &dv->gran[dvi++];
		if (gm == NULL)
			continue;
		saved = MemoryContextSwitchTo(gran_cx);
		rb = sift_rowbuf_new(layout);
		bytes = palloc(Max(dir[g].data_len, 1));
		sift_part_read_granule_into(base->rel, bpart, g, phys_want, &dir[g], bytes);
		SIFT_PREAGG_STAT_ADD(base_granules_decoded, 1);
		view = sift_granule_open_part(base->rel, bpart, bytes, dir[g].data_len, &dir[g]);
		sift_rowbuf_add_granule_cols(rb, &view, layout, NULL, 0, dir[g].nrows, want);
		snap = sift_corr_row_snapshot_before_fold(&corr, rb, part->part_gen, g, NULL);
		if (!sift_preagg_cd_apply_rowbuf(rb, base->store, gm, want, dir[g].nrows))
		{
			MemoryContextSwitchTo(saved);
			goto cleanup;
		}
		if (dg != NULL && dg->ndead > 0)
		{
			dead = palloc0_array(uint64 *, bpart->hdr.ngranules);
			dead[g] = palloc0_array(uint64, (dir[g].nrows + 63) / 64);
			for (int k = 0; k < dg->ndead; k++)
				dead[g][dg->rows[k] >> 6] |= UINT64_C(1) << (dg->rows[k] & 63);
		}
		sift_corr_row_diff_after_fold(&corr, snap, rb, part->part_gen, g, 0, dead);
		dead = NULL;
		MemoryContextSwitchTo(saved);
		MemoryContextReset(gran_cx);
		if (corr.overflow)
			goto cleanup;
		fold_rows += dir[g].nrows;
		build->scanned_bytes += dir[g].data_len;
	}
	if (corr.ncorrs == 0)
		goto cleanup;
	old_part = sift_part_open_desc(index, &old->part, SIFT_DERIVED_PART_ID);
	pa_data = sift_part_read_section(index, old_part, SEC_PREAGG, &pa_len);
	if (pa_data == NULL || pa_len == 0)
		goto cleanup;
	{
		SiftTransformPreaggCorrs corrs = {
			.complete = true,
			.ncorrs = corr.ncorrs,
			.corrs = corr.corrs,
			.payload = corr.payload,
			.payload_bytes = corr.payload_len
		};
		SiftPreaggCorrFilter flt = {
			.src_gen = part->part_gen,
			.gran_lo = 0,
			.gran_hi = bpart->hdr.ngranules,
			.out_base = 0,
			.apply_dv = false,
			.apply_cd = true,
			.reject_dv = false
		};

		if (!sift_preagg_apply_corrections(index, spec, pa_data, pa_len, NULL, spec->plan.ncols,
										   1, false, &corrs, &flt, 1, &out_data, &out_len))
			goto cleanup;
	}
	sections[0] = (SiftSecInput) {.tag = SEC_PREAGG, .data = out_data, .len = out_len};
	nsections = 1;
	if (has_dv)
	{
		old_dv_data = sift_part_read_section(index, old_part, SEC_DELVEC, &old_dv_len);
		if (old_dv_data != NULL && old_dv_len > 0)
		{
			sections[1] = (SiftSecInput) {.tag = SEC_DELVEC, .data = (void *) old_dv_data, .len = old_dv_len};
			nsections = 2;
		}
	}
	{
		SiftDerivedRecord record = {.link = {.src_gen = part->part_gen, .src_ndead = cur_ndead,
			.src_dv_gen = cur_dv_gen,
			.flags = spec->granularity == SIFT_PREAGG_GLOBAL ? (old->link.flags & SIFT_DERIVED_GLOBAL_MEMBER) : 0}};
		SiftPartIn in = {.part_id = SIFT_DERIVED_PART_ID, .level = part->level, .ncols = spec->plan.ncols,
			.nrows = part->nrows, .ngranules = 1, .sections = sections, .nsections = nsections, .inline_extent_cap = -1};

		write_payload(index, &in, &record, build);
		sift_derived_append(build, &record);
		build->base_rows_rescanned += fold_rows;
		SIFT_PREAGG_STAT_ADD(base_rows_rescanned, fold_rows);
		if (part->nrows > fold_rows)
			sift_derived_progress_carried(build, part->nrows - fold_rows);
		ok = true;
	}
cleanup:
	MemoryContextSwitchTo(outer);
	MemoryContextDelete(work_cx);
	return ok;
}

void
sift_preagg_index_part(Relation heap, Relation index, const SiftDerivedBase *base, const void *opaque,
					  const SiftDerivedSourcePart *source, SiftDerivedBuild *build)
{
	const SiftPreaggIndexSpec *spec = opaque;
	const SiftPartDesc *part = &source->part;
	const SiftDerivedRecord *old = build->previous != NULL ? sift_derived_record(build->previous, part->part_gen) : NULL;
	const bool has_dv = part->dv_blk != InvalidBlockNumber;
	const bool unsettled = has_dv && !(part->flags & SIFT_PART_FLAG_DV_SETTLED);
	const bool by_granule = spec->granularity == SIFT_PREAGG_GRANULE;
	const uint32 first = by_granule && build->resume_granule < part->ngranules ? build->resume_granule : 0;
	SiftDerivedRecord record = {.link = {.src_gen = part->part_gen,.src_ndead = unsettled || !has_dv ? 0 : part->ndead,
		.src_dv_gen = has_dv ? part->dv_gen : 0,.flags = unsettled ? SIFT_DERIVED_UNSETTLED_DV : 0}};

	build->resume_granule = 0;
	if (source->patched && base->rel == heap && spec->granularity == SIFT_PREAGG_GLOBAL)
	{
		record.link.flags |= SIFT_DERIVED_SRC_PATCHED;
		sift_derived_append(build, &record);
		return;
	}
	if (!first && unsettled && !source->patched && old != NULL &&
		sift_derived_records_unsettled_carry_ok(build->previous, part->part_gen, by_granule) &&
		sift_preagg_index_source_current(index, base, old, build->previous->verdict))
	{
		SiftDerivedRangeIter it;

		sift_derived_range_iter_init(&it, build->previous, part->part_gen);
		while (sift_derived_range_iter_next(&it))
		{
			it.record.link.src_dv_gen = record.link.src_dv_gen;
			it.record.link.src_ndead = 0;
			it.record.link.flags = SIFT_DERIVED_UNSETTLED_DV | (it.record.link.flags & ~SIFT_DERIVED_GLOBAL_MEMBER);
			sift_derived_append_carried(build, &it.record);
			if (!by_granule) break;
		}
		sift_derived_progress_carried(build, part->nrows);
		SIFT_PREAGG_STAT_ADD(summary_granules_reused, part->ngranules);
		return;
	}
	if (!first && !by_granule && spec->lookup.decl == NULL &&
		!(old != NULL && (old->link.flags & (SIFT_DERIVED_BATCH_CD | SIFT_DERIVED_PART_PARTIALS))) &&
		(source->patched
			? try_fold_cd_delta(heap, index, base, spec, part, source->part_id, build)
			: try_fold_dv_delta(heap, index, base, spec, part, source->part_id, build)))
		return;
	build_cube(heap, index, base, part, source->part_id, spec, record, first, part->ngranules, build, NULL);
}

void
sift_preagg_build_range(Relation heap, Relation index, const SiftDerivedBase *base,
						const SiftDerivedSourcePart *source, const SiftPreaggIndexSpec *spec,
						uint32 first, uint32 end, SiftDerivedBuild *build, const SiftPreaggRangeSink *sink)
{
	const SiftPartDesc *part = &source->part;
	const bool	has_dv = part->dv_blk != InvalidBlockNumber;
	const bool	unsettled = has_dv && !(part->flags & SIFT_PART_FLAG_DV_SETTLED);
	SiftDerivedRecord record = {.link = {.src_gen = part->part_gen,
		.src_ndead = unsettled || !has_dv ? 0 : part->ndead, .src_dv_gen = has_dv ? part->dv_gen : 0,
		.flags = unsettled ? SIFT_DERIVED_UNSETTLED_DV : 0}};

	build_cube(heap, index, base, part, source->part_id, spec, record, first, end, build, sink);
}

static void
write_range(Relation index, const SiftPartDesc *part, const SiftPreaggIndexSpec *spec,
			SiftPreaggRange range, const void *data, SiftDerivedBuild *build)
{
	const bool	by_granule = spec->granularity == SIFT_PREAGG_GRANULE;
	SiftDerivedRecord record = {.link = {.src_gen = part->part_gen,
		.flags = range.flags | (by_granule && data != NULL ? SIFT_DERIVED_BATCH_DV : 0)},.granule = range.first};

	if (data != NULL)
	{
		SiftSecInput sec = {.tag = SEC_PREAGG,.data = data,.len = range.len};
		SiftPartIn in = {.part_id = SIFT_DERIVED_PART_ID,.level = part->level,.ncols = spec->plan.ncols,
			.nrows = range.rows,.ngranules = range.ngranules,.granule_rows = range.granule_rows,
			.inline_extent_cap = -1,.sections = &sec,.nsections = 1};

		write_payload(index, &in, &record, build);
	}
	sift_derived_append(build, &record);
}

void
sift_preagg_write_ranges(Relation index, const SiftDerivedSourcePart *source, const SiftPreaggIndexSpec *spec,
						 const SiftPreaggRange *ranges, int n, SiftPreaggRangeRead read, const void *arg, SiftDerivedBuild *build)
{
	const SiftPartDesc *part = &source->part;
	const bool by_granule = spec->granularity == SIFT_PREAGG_GRANULE;
	SiftPreaggRange whole = {.ngranules = by_granule ? part->ngranules : 1,
		.granule_rows = ranges[0].granule_rows,.rows = part->nrows};
	bool complete = true;
	const void *data = NULL;

	for (int i = 0; i < n; i++) { whole.flags |= ranges[i].flags; complete &= ranges[i].len != 0; }
	if (complete && (by_granule || !(whole.flags & SIFT_DERIVED_HAS_WHERE_EXC)))
		data = sift_preagg_merge_ranges(index, spec, ranges, n, read, arg, &whole.len);
	if (data != NULL || !by_granule) write_range(index, part, spec, whole, data, build);
	else for (int i = 0; i < n; i++) if (ranges[i].len != 0) write_range(index, part, spec, ranges[i], read(arg, i), build);
}
