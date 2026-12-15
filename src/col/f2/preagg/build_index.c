/* check-memory: allow-allocs row buffers and decode allocations hold one base granule */
#include "postgres.h"
#include "col/f2/derived/ledger_dir.h"

#include "access/sysattr.h"
#include "executor/executor.h"
#include "miscadmin.h"
#include "optimizer/optimizer.h"
#include "utils/memutils.h"

#include "col/f2/compact/hybrid.h"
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
#include "col/f2/preagg/image.h"
#include "col/f2/preagg/index_range.h"
#include "col/f2/preagg/stats_test.h"
#include "col/f2/store/schema.h"
#include "col/granule/int.h"
#include "core/maint/sched.h"
#include "core/memtrack.h"

SiftDictEnc *
sift_preagg_index_dictionary(Relation rel, const SiftPart *part, int leaf)
{
	const SiftPartDict *base = sift_part_dict_load(rel, part, leaf, SIFT_DICT_KIND_STR);
	SiftDictEnc *d;

	if (base == NULL)
		return NULL;
	d = palloc(sizeof(*d));
	*d = (SiftDictEnc) {.n = base->n,.p = palloc_array(const char *, base->n),.len = palloc_array(uint32, base->n)};
	for (uint32 k = 0; k < d->n; k++)
	{
		d->p[k] = base->bytes + base->off[k];
		d->len[k] = base->off[k + 1] - base->off[k];
	}
	return d;
}

static bool
add_granule(SiftPreaggBuild *pa, SiftPreaggStream *stream, SiftDerivedListBuild *lookup, uint32 g, uint32 slot, const SiftGranuleDesc *gd,
			const SiftPreaggPartInput *input, const SiftPreaggIndexSpec *spec, const bool *want,
			const bool *phys_want, const bool *pred_want, const bool *pred_phys,
			const SiftDictEnc *const *dicts, SiftPreaggImage *images)
{
	const SiftF2Store *store = input->base->store;
	SiftColIn *cols = palloc_array(SiftColIn, store->spec.ncols);
	const bool *selected;
	int nrows = gd->nrows;

	if (sift_preagg_read_granule(input, spec, g, gd, want, phys_want, pred_want, pred_phys,
								 dicts, images, cols, &selected, &nrows))
	{
		if (lookup != NULL)
			return sift_derived_list_add(lookup, slot, cols, nrows, dicts, gd->data_len, selected);
		if (stream != NULL)
			return sift_preagg_stream_add(stream, cols, nrows, dicts, selected, gd->data_len);
		return sift_preagg_v2_add_selected(pa, slot, cols, nrows, dicts, selected, gd->data_len);
	}
	if (lookup != NULL)
		sift_derived_list_skip_granule(lookup, slot);
	else if (pa != NULL)
		sift_preagg_v2_skip_granule(pa, slot);
	return false;
}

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
	bool batch_dv;
	bool lookup_current;
} PackedPreaggSource;

static PackedPreaggSource
packed_source(Relation index, const SiftDerivedRecord *old, const SiftPreaggIndexSpec *spec,
			  SiftDerivedBuild *build, const SiftDictEnc *const *dicts,
			  const SiftGranuleDesc *dir, const SiftDv *prior_dv)
{
	PackedPreaggSource source = {0};
	SiftPart *part;

	if (old == NULL || old->link.derived_gen == 0 || (old->link.flags & SIFT_DERIVED_GRANULE_PAYLOAD))
		return source;
	part = sift_part_open_desc(index, &old->part, SIFT_DERIVED_PART_ID);
	if (!sift_preagg_dicts_match(index, old, part, spec, dicts))
		return source;
	source.batch_dv = (old->link.flags & SIFT_DERIVED_BATCH_DV) != 0;
	source.dv = source.batch_dv ?
		sift_preagg_packed_dv(index, old, part, old->part.ngranules, old->part.nrows, dir + old->granule) :
		prior_dv;
	if (spec->lookup.decl != NULL)
	{
		SiftDerivedListPart *dlp = sift_derived_list_open(index, part);

		if (dlp == NULL)
			return (PackedPreaggSource) {0};
		sift_derived_apply_lookup_cert(build->previous, old, &dlp->hdr.entity_stamp, &dlp->hdr.lookup_stamp);
		source.lookup = dlp;
		source.preagg = source.lookup->preagg;
		source.lookup_current = sift_derived_list_stamps_current(build->previous->verdict, source.lookup,
			build->lookup_view->snapshot);
	}
	else if (spec->granularity != SIFT_PREAGG_GRANULE)
	{
		const SiftSecDirEntry *rsec = (old->link.flags & SIFT_DERIVED_PART_PARTIALS) ?
			sift_part_section(part, SEC_PREAGG_ROLLUP) : NULL;

		if (rsec == NULL)
			return (PackedPreaggSource) {0};
		source.preagg = sift_preagg_part_open_embedded(index, part, SEC_PREAGG_ROLLUP, 0,
													   sift_part_section_length(index, part, rsec), 0);
	}
	else
		source.preagg = sift_preagg_part_open(index, part);
	if (source.preagg == NULL)
		return (PackedPreaggSource) {0};
	source.cd = sift_preagg_cd_read(index, old, part);
	source.section = sift_part_view_section(index, part, sift_part_section(part, source.preagg->sec_tag));
	source.section += source.preagg->sec_base;
	return source;
}

static bool
batch_dv_cd_clean(Relation index, const SiftPreaggIndexSpec *spec, const SiftPreaggPartInput *input,
				  const SiftGranuleDesc *dir, const SiftDictEnc *const *dicts,
				  const SiftDerivedRecord *reuse, const SiftDv *prior_dv, SiftPart **part_out)
{
	const uint32 start = reuse->granule;
	const uint32 stop = start + reuse->part.ngranules;
	const bool	batch_dv = (reuse->link.flags & SIFT_DERIVED_BATCH_DV) != 0;
	SiftPart   *part = sift_part_open_desc(index, &reuse->part, SIFT_DERIVED_PART_ID);
	const SiftDv *reuse_dv;

	if (!sift_preagg_dicts_match(index, reuse, part, spec, dicts))
		return false;
	if (batch_dv)
		reuse_dv = sift_preagg_packed_dv(index, reuse, part, reuse->part.ngranules, reuse->part.nrows, dir + start);
	else
	{
		/* Legacy records stored whole-part SEC_DELVEC on granule 0; only clean legacy batches upgrade in-place. */
		if (sift_part_section(part, SEC_DELVEC) != NULL)
			return false;
		reuse_dv = prior_dv;
		for (uint32 g = start; g < stop; g++)
			if (reuse_dv != NULL && sift_dv_granule(reuse_dv, g) != NULL && sift_dv_granule(reuse_dv, g)->ndead > 0)
				return false;
	}
	for (uint32 g = start; g < stop; g++)
		if (!sift_dv_granule_equal(reuse_dv, batch_dv ? g - start : g, input->dv, g))
			return false;
	if (!sift_preagg_cd_record_current(index, input->base, spec, reuse, input->cd_map, start, stop - start))
		return false;
	if (part_out != NULL)
		*part_out = part;
	return true;
}

static bool
try_reuse_granule_batch(Relation index, const SiftPreaggIndexSpec *spec, const SiftPreaggPartInput *input,
						const SiftGranuleDesc *dir, const SiftDictEnc *const *dicts,
						const SiftDerivedRecord *reuse, const SiftDv *prior_dv,
						SiftDerivedRecord record, SiftDerivedBuild *build)
{
	SiftPart   *part = NULL;
	bool		stamps_current = true;
	SiftDerivedRecord kept;

	if (!batch_dv_cd_clean(index, spec, input, dir, dicts, reuse, prior_dv, &part))
		return false;
	if (spec->lookup.decl != NULL)
	{
		SiftDerivedListPart *dlp = sift_derived_list_open(index, part);
		bool		ok;

		if (dlp == NULL)
			return false;
		sift_derived_apply_lookup_cert(build->previous, reuse, &dlp->hdr.entity_stamp, &dlp->hdr.lookup_stamp);
		ok = sift_derived_list_part_current(&spec->lookup, spec->plan.ncols, build->lookup_view, dlp,
			build->previous->verdict, &stamps_current);
		sift_derived_list_close(dlp);
		if (!ok)
			return false;
	}
	kept = *reuse;
	kept.link.flags = (reuse->link.flags & ~SIFT_DERIVED_UNSETTLED_DV) |
		(record.link.flags & SIFT_DERIVED_UNSETTLED_DV) | SIFT_DERIVED_BATCH_DV;
	(void) stamps_current;
	sift_derived_append(build, &kept);
	sift_derived_progress_carried(build, reuse->part.nrows);
	SIFT_PREAGG_STAT_ADD(summary_granules_reused, reuse->part.ngranules);
	return true;
}

static void
write_cube(Relation index, const SiftPreaggIndexSpec *spec, const SiftPreaggPartInput *input,
		   const SiftDictEnc *const *dicts, const SiftGranuleDesc *dir, SiftSecInput sec,
		   SiftSecInput partials, const SiftPreaggCdDigest *cd_digests,
		   const SiftPartDesc *desc, SiftDerivedRecord record, uint32 ng, uint64 rows, SiftDerivedBuild *build)
{
	const bool by_granule = spec->granularity == SIFT_PREAGG_GRANULE;
	SiftSecInput sections[6] = {sec};
	SiftPartIn in = {.part_id = SIFT_DERIVED_PART_ID, .level = desc->level, .ncols = spec->plan.ncols, .nrows = rows,
		.ngranules = !by_granule && sec.tag == SEC_PREAGG ? 1 : ng, .sections = sections, .nsections = 1,
		.granule_rows = input->part->hdr.granule_rows, .inline_extent_cap = -1};
	record.part.ngranules = in.ngranules;
	if (sec.data != NULL)
	{
		if (by_granule)
			record.link.flags |= SIFT_DERIVED_BATCH_DV;
		if (partials.data != NULL)
		{
			SIFT_INVARIANT(in.nsections < lengthof(sections), "append auxiliary section to the cube");
			sections[in.nsections++] = partials;
			if (!by_granule && partials.tag == SEC_PREAGG_ROLLUP)
				record.link.flags |= SIFT_DERIVED_PART_PARTIALS;
		}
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
		if (spec->dict_leaves != NULL && spec->image_leaves == NULL && input->remap == NULL && (sec.tag == SEC_DERIVED_LIST || by_granule))
			record.link.flags |= SIFT_DERIVED_BASE_DICT_REF;
		else if (spec->dict_leaves != NULL)
		{
			const SiftPartBuf dict = sift_dicts_section(dicts, spec->plan.ncols, input->base->store->spec.compress_alg, NULL);
			SIFT_INVARIANT(in.nsections < lengthof(sections), "append a dictionary to the cube sections");
			if (dict.len > 0)
				sections[in.nsections++] = (SiftSecInput) {.tag = SEC_DICTS, .data = dict.data, .len = dict.len};
		}
		if (input->dv != NULL && (by_granule || (record.granule == 0 && !(record.link.flags & (SIFT_DERIVED_HAS_WHERE_EXC | SIFT_DERIVED_BASE_DICT_REF)))))
		{
			SiftSecInput dv = {.tag = SEC_DELVEC};
			if (by_granule)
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
			else if (spec->lookup.decl == NULL)
			{
				uint32 len;
				dv.data = serialize_dv(input->dv, &len);
				dv.len = len;
			}
			SIFT_INVARIANT(in.nsections < lengthof(sections), "append a delete vector to the cube sections");
			if (dv.data != NULL)
				sections[in.nsections++] = dv;
		}
		write_payload(index, &in, &record, build);
		if (partials.tag == SEC_LOOKUP_DEPS && partials.data != NULL)
			sift_lookup_deps_note_written(index);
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
	const bool batch = by_granule;
	const bool has_images = spec->image_leaves != NULL;
	const uint64 target = sift_preagg_batch_target(build->budget);
	const SiftDerivedLedger *previous = (!has_lookup || by_granule) ? build->previous : NULL;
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
	const SiftDerivedRecord *prior_record = NULL;
	PackedPreaggSource prior = {0};
	const SiftDv *prior_dv = NULL;
	bool part_partials;

	input.cd_map = sift_preagg_cd_load_part(base->rel, build->plan, part_id, desc->part_gen, part->hdr.ngranules, spec->att_bloom);
	part_partials = !by_granule && !has_lookup && sink == NULL && end - first > 1 &&
		(spec->has_non_invertible || input.cd_map != NULL ||
		 (old != NULL && (old->link.flags & SIFT_DERIVED_PART_PARTIALS)));
	if (!by_granule && !part_partials)
		old = NULL;
	if ((desc->flags & SIFT_PART_FLAG_DV_SETTLED) && desc->dv_blk != InvalidBlockNumber)
	{
		uint16 *grows = palloc_array(uint16, Max(part->hdr.ngranules, 1));

		for (uint32 g = 0; g < part->hdr.ngranules; g++)
			grows[g] = dir[g].nrows;
		input.dv = sift_dv_read(base->rel, desc, part_id, grows);
	}
	if (old != NULL && !by_granule && !(old->link.flags & SIFT_DERIVED_PART_PARTIALS))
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
			prior_dv = sift_preagg_cd_part_dv(index, old, dir, part->hdr.ngranules);
	}
	for (int leaf = -1; (leaf = bms_next_member(spec->dict_leaves, leaf)) >= 0;)
	{
		const int phys = remap != NULL ? remap->phys[leaf] : leaf;

		if (phys >= 0 && !bms_is_member(leaf, spec->image_leaves))
			dicts[leaf] = sift_preagg_index_dictionary(base->rel, part, phys);
	}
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
		SiftSecInput sec = {.tag = SEC_PREAGG};
		SiftSecInput partials = {.tag = SEC_PREAGG_ROLLUP};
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
		if (by_granule && sink == NULL && old != NULL)
		{
			reuse = sift_derived_granule_record(previous, desc->part_gen, start);
			if (reuse != NULL && reuse->granule == start && reuse->link.derived_gen != 0 &&
				!(reuse->link.flags & SIFT_DERIVED_GRANULE_PAYLOAD) &&
				reuse->granule + reuse->part.ngranules <= end)
			{
				if (try_reuse_granule_batch(index, spec, &input, dir, dicts, reuse, prior_dv, record, build))
				{
					build->reused_batches++;
					g = reuse->granule + reuse->part.ngranules;
					MemoryContextSwitchTo(outer);
					MemoryContextReset(batch_cx);
					continue;
				}
				stop = reuse->granule + reuse->part.ngranules;
			}
		}
		if (has_images)
		{
			const SiftDerivedRecord *img_reuse = old != NULL ? sift_derived_granule_record(previous, desc->part_gen, start) : NULL;
			bool		img_ok = false;

			if (img_reuse != NULL && img_reuse->granule <= start && img_reuse->link.derived_gen != 0 &&
				!(img_reuse->link.flags & SIFT_DERIVED_GRANULE_PAYLOAD))
			{
				const SiftPart *p = sift_part_open_desc(index, &img_reuse->part, SIFT_DERIVED_PART_ID);
				const bool	img_batch_dv = (img_reuse->link.flags & SIFT_DERIVED_BATCH_DV) != 0;
				const SiftDv *img_dv = img_batch_dv ?
					sift_preagg_packed_dv(index, img_reuse, p, img_reuse->part.ngranules, img_reuse->part.nrows, dir + img_reuse->granule) :
					prior_dv;
				const uint32 img_stop = Min(stop, img_reuse->granule + img_reuse->part.ngranules);

				if (sift_preagg_image_deletes_preserved(img_dv, img_batch_dv ? img_reuse->granule : 0, input.dv, start, img_stop))
				{
					/* Copied cells keep their dictionary codes, so this batch cannot cross the old dictionary's range. */
					stop = img_stop;
					for (int c = -1; (c = bms_next_member(spec->image_leaves, c)) >= 0;)
						dicts[c] = sift_preagg_index_dictionary(index, p, c);
					img_ok = true;
				}
			}
			if (!img_ok)
				images = sift_preagg_images_begin(spec->image_leaves, spec->plan.ncols, dicts);
		}
		lookup = has_lookup ? sift_derived_list_begin_on_view(&spec->lookup, &spec->plan, stop - start,
			build->lookup_view, by_granule, budget.cap) : NULL;
		stream = !by_granule && !has_lookup && !part_partials ? sift_preagg_stream_begin(&spec->plan, &budget) : NULL;
		pa = has_lookup || stream != NULL ? NULL : sift_preagg_v2_begin(&spec->plan, batch ? Min(stop - start, 16) : stop - start, &budget);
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
				const SiftDerivedRecord *r = by_granule ? sift_derived_granule_record(previous, desc->part_gen, g) : old;

				if (r != prior_record)
				{
					MemoryContextReset(prior_cx);
					MemoryContextSwitchTo(prior_cx);
					prior = packed_source(index, r, spec, build, dicts, dir, prior_dv);
					prior_record = r;
				}
			}
			MemoryContextSwitchTo(gran_cx);
			if (batch_cd != NULL)
				batch_cd[slot] = cur_cd;
			if (images == NULL && prior.preagg != NULL &&
				sift_dv_granule_equal(prior.dv, prior.batch_dv ? g - prior_record->granule : g, input.dv, g) &&
				sift_preagg_cd_equal(sift_preagg_cd_slot(prior.cd, g - prior_record->granule), cur_cd) &&
				(prior.lookup == NULL || prior.lookup_current ||
				 sift_derived_list_build_granule_current(lookup, prior.lookup, g - prior_record->granule)))
			{
				batch_record.link.flags |= prior_record->link.flags & SIFT_DERIVED_HAS_WHERE_EXC;
				SIFT_PREAGG_STAT_ADD(summary_granules_reused, 1);
				if (lookup != NULL)
					complete &= sift_derived_list_copy_granule(lookup, prior.lookup, prior.section, g - prior_record->granule, slot, &dir[g]);
				else
					complete &= sift_preagg_v2_copy_granule(pa, index, prior.preagg, prior.section,
														 g - prior_record->granule, slot, &dir[g], NULL, NULL);
				copied_rows += dir[g].nrows;
			}
			else
			{
				complete &= add_granule(pa, stream, lookup, g, slot, &dir[g], &input, spec, want, phys_want, pred_want, pred_phys, dicts, images);
				build->granules_read++;
				build->base_rows_rescanned += dir[g].nrows;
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
			if (lookup != NULL)
				sift_derived_list_abort(lookup);
			MemoryContextSwitchTo(outer);
			MemoryContextReset(batch_cx);
			break;
		}
		const bool images_ok = images == NULL || sift_preagg_images_finish(images, spec->image_leaves, dicts);
		const SiftDictEnc *const *remap_images = images != NULL ? dicts : NULL;

		if (lookup != NULL)
		{
			bool		deps_refs = false;

			sec.tag = SEC_DERIVED_LIST;
			if (images_ok)
			{
				sift_derived_list_set_deps_out(lookup, &partials, &deps_refs);
				sec.data = sift_derived_list_finish(lookup, g - start, remap_images, &sec.len);
			}
			else
				sift_derived_list_abort(lookup);
			batch_record.link.flags |= sift_derived_list_link_flags(sec.data) | (deps_refs ? SIFT_DERIVED_LOOKUP_REFS : 0);
		}
		else if (stream != NULL && complete && images_ok)
			sec.data = sift_preagg_stream_finish(stream, remap_images, &sec.len);
		else if (pa != NULL && (complete || by_granule) && images_ok && (images == NULL || sift_preagg_v2_remap_images(pa, g - start, dicts)))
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
		if (!complete || (has_images && sec.data == NULL))
			batch_record.link.flags |= SIFT_DERIVED_HAS_WHERE_EXC;
		batch_record.granule = start;
		if (sink == NULL || !sink->stage(sink->arg, sec.data, (SiftPreaggRange) {.first = start, .ngranules = by_granule ? g - start : 1, .granule_rows = part->hdr.granule_rows, .flags = batch_record.link.flags, .rows = rows, .len = sec.len}))
			write_cube(index, spec, &input, dicts, dir, sec, partials, batch_cd, desc, batch_record, g - start, rows, build);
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

	if (!dv_settled || part->ndead == 0 || old == NULL || old->link.derived_gen == 0 ||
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
		}
		else
		{
			record.link.derived_gen = old->link.derived_gen;
			record.part = old->part;
			SIFT_PREAGG_STAT_ADD(summary_granules_reused, part->ngranules);
		}
		sift_derived_append(build, &record);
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
	if (source->patched && !by_granule && ((base->rel == heap && spec->granularity == SIFT_PREAGG_GLOBAL) || spec->lookup.decl != NULL))
	{
		record.link.flags |= SIFT_DERIVED_SRC_PATCHED;
		sift_derived_append(build, &record);
		return;
	}
	if (!first && unsettled && !source->patched && old != NULL &&
		!(old->link.flags & (SIFT_DERIVED_SRC_PATCHED | SIFT_DERIVED_GRANULE_PAYLOAD | SIFT_DERIVED_BATCH_CD)) &&
		(!by_granule || old->part.ngranules > 0) &&
		(old->link.src_dv_gen == 0 || (old->link.flags & SIFT_DERIVED_UNSETTLED_DV)) &&
		sift_preagg_index_source_current(index, NULL, old, build->previous->verdict))
	{
		for (int i = sift_derived_lower(build->previous, part->part_gen); i < build->previous->n; i++)
		{
			SiftDerivedRecord kept;
			if (sift_derived_get(build->previous, i, &kept)->link.src_gen != part->part_gen) break;
			kept.link.src_dv_gen = record.link.src_dv_gen;
			kept.link.src_ndead = 0;
			kept.link.flags = SIFT_DERIVED_UNSETTLED_DV | (kept.link.flags & ~SIFT_DERIVED_GLOBAL_MEMBER);
			sift_derived_append(build, &kept);
			if (!by_granule) break;
		}
		sift_derived_progress_carried(build, part->nrows);
		SIFT_PREAGG_STAT_ADD(summary_granules_reused, part->ngranules);
		return;
	}
	if (!first && !by_granule && spec->lookup.decl == NULL && !source->patched &&
		!(old != NULL && (old->link.flags & (SIFT_DERIVED_BATCH_CD | SIFT_DERIVED_PART_PARTIALS))) &&
		try_fold_dv_delta(heap, index, base, spec, part, source->part_id, build))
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
		.src_ndead = unsettled || !has_dv ? 0 : part->ndead,
		.src_dv_gen = has_dv ? part->dv_gen : 0,
		.flags = unsettled ? SIFT_DERIVED_UNSETTLED_DV : 0}};

	build_cube(heap, index, base, part, source->part_id, spec, record, first, end, build, sink);
}

#define PUSH_ITEM(arr, n, cap, type, val) \
	do { if ((n) == (cap)) { (cap) = Max((cap) * 2, 16); (arr) = (arr) ? repalloc_array((arr), type, (cap)) : palloc_array(type, (cap)); } (arr)[(n)++] = (val); } while (0)

void
sift_preagg_split_dirty_part(Relation index, const SiftDerivedBase *base, const SiftPreaggIndexSpec *spec,
							 const SiftDerivedSourcePart *source, int part_idx,
							 const SiftDerivedLedger *previous, SiftPreaggSplitOut *out)
{
	const SiftPartDesc *desc = &source->part;
	int			pos = previous != NULL ? sift_derived_lower(previous, desc->part_gen) : 0;
	SiftDerivedRecord r;

	if (previous == NULL || pos >= previous->n || sift_derived_get(previous, pos, &r)->link.src_gen != desc->part_gen)
	{
		PUSH_ITEM(out->dirty, out->ndirty, out->dirty_cap, SiftPreaggDirtyRange, ((SiftPreaggDirtyRange) {part_idx, 0, desc->ngranules, -1}));
		return;
	}
	MemoryContext outer = CurrentMemoryContext;
	MemoryContext tmp = sift_mem_allocset_create(outer, "sift preagg split dirty");

	MemoryContextSwitchTo(tmp);
	SiftPart   *part = sift_part_open_desc(base->rel, desc, source->part_id);
	const SiftGranuleDesc *dir = sift_part_granule_dir(base->rel, part);
	const SiftColRemap *remap = base->store->host->build_col_remap ? base->store->host->build_col_remap(base->store, base->rel, part, tmp) : NULL;
	const SiftDictEnc **dicts = palloc0_array(const SiftDictEnc *, spec->plan.ncols);
	SiftPreaggPartInput input = {.base = base, .part = part, .remap = remap};
	const SiftDv *prior_dv = NULL;

	if ((desc->flags & SIFT_PART_FLAG_DV_SETTLED) && desc->dv_blk != InvalidBlockNumber)
	{
		uint16	   *grows = palloc_array(uint16, Max(part->hdr.ngranules, 1));

		for (uint32 g = 0; g < part->hdr.ngranules; g++) grows[g] = dir[g].nrows;
		input.dv = sift_dv_read(base->rel, desc, source->part_id, grows);
	}
	if (r.link.derived_gen != 0 && !(r.link.flags & (SIFT_DERIVED_GRANULE_PAYLOAD | SIFT_DERIVED_BATCH_DV)))
		prior_dv = sift_preagg_packed_dv(index, &r, sift_part_open_desc(index, &r.part, SIFT_DERIVED_PART_ID), part->hdr.ngranules, part->hdr.nrows, dir);
	for (int leaf = -1; (leaf = bms_next_member(spec->dict_leaves, leaf)) >= 0;)
	{
		const int	phys = remap ? remap->phys[leaf] : leaf;
		if (phys >= 0 && !bms_is_member(leaf, spec->image_leaves))
			dicts[leaf] = sift_preagg_index_dictionary(base->rel, part, phys);
	}
	uint32		covered = 0;

	while (sift_derived_next_record(previous, desc->part_gen, &pos, &r))
	{
		const uint32 span = sift_derived_granule_span(&r);

		if (r.granule > covered)
		{
			MemoryContextSwitchTo(outer);
			PUSH_ITEM(out->dirty, out->ndirty, out->dirty_cap, SiftPreaggDirtyRange, ((SiftPreaggDirtyRange) {part_idx, covered, r.granule, -1}));
			MemoryContextSwitchTo(tmp);
		}
		if (r.link.derived_gen != 0 && !(r.link.flags & SIFT_DERIVED_GRANULE_PAYLOAD) &&
			r.granule + r.part.ngranules <= desc->ngranules &&
			batch_dv_cd_clean(index, spec, &input, dir, dicts, &r, prior_dv, NULL))
		{
			SiftDerivedRecord kept = r;
			kept.link.flags = (r.link.flags & ~SIFT_DERIVED_UNSETTLED_DV) | SIFT_DERIVED_BATCH_DV;
			MemoryContextSwitchTo(outer);
			PUSH_ITEM(out->carried, out->ncarried, out->carried_cap, SiftDerivedRecord, kept);
			MemoryContextSwitchTo(tmp);
		}
		else
		{
			int			prior_idx = -1;
			MemoryContextSwitchTo(outer);
			if (r.link.derived_gen != 0 && !(r.link.flags & SIFT_DERIVED_GRANULE_PAYLOAD))
			{
				prior_idx = out->npriors;
				PUSH_ITEM(out->priors, out->npriors, out->priors_cap, SiftDerivedRecord, r);
			}
			PUSH_ITEM(out->dirty, out->ndirty, out->dirty_cap, SiftPreaggDirtyRange, ((SiftPreaggDirtyRange) {part_idx, r.granule, r.granule + span, prior_idx}));
			MemoryContextSwitchTo(tmp);
		}
		covered = r.granule + span;
	}
	MemoryContextSwitchTo(outer);
	if (covered < desc->ngranules)
		PUSH_ITEM(out->dirty, out->ndirty, out->dirty_cap, SiftPreaggDirtyRange, ((SiftPreaggDirtyRange) {part_idx, covered, desc->ngranules, -1}));
	MemoryContextDelete(tmp);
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

	for (int i = 0; i < n; i++)
	{
		whole.flags |= ranges[i].flags;
		complete &= ranges[i].len != 0;
	}
	if (complete && (by_granule || !(whole.flags & SIFT_DERIVED_HAS_WHERE_EXC)))
		data = sift_preagg_merge_ranges(index, spec, ranges, n, read, arg, &whole.len);
	if (data != NULL || !by_granule) write_range(index, part, spec, whole, data, build);
	else
		for (int i = 0; i < n; i++)
			if (ranges[i].len != 0) write_range(index, part, spec, ranges[i], read(arg, i), build);
}
