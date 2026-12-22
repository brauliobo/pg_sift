/* check-memory: allow-allocs row buffers and decode allocations hold one base granule */
#include "postgres.h"
#include "core/bounds.h"

#include "utils/memutils.h"

#include "col/f2/compact/corr_row.h"
#include "col/f2/compact/transform_log.h"
#include "col/f2/del/delvec.h"
#include "col/f2/part/format.h"
#include "col/f2/preagg/build_index_cd.h"
#include "col/f2/preagg/build_read.h"
#include "col/f2/preagg/cd_stamp.h"
#include "col/f2/preagg/delta.h"
#include "col/f2/preagg/stats_test.h"
#include "col/f2/store/schema.h"
#include "core/memtrack.h"

static bool
patch_cd_section(Relation index, const SiftPreaggIndexSpec *spec,
				 const void *in_data, uint64 in_len, uint32 ngranules,
				 bool by_granule, uint64 src_gen, uint32 gran_hi,
				 const SiftCorrRowBuf *corr,
				 void **out_data, uint64 *out_len)
{
	if (corr->ncorrs > 0)
	{
		SiftTransformPreaggCorrs corrs = {
			.complete = true,
			.ncorrs = corr->ncorrs,
			.corrs = corr->corrs,
			.payload = corr->payload,
			.payload_bytes = corr->payload_len
		};
		SiftPreaggCorrFilter flt = {
			.src_gen = src_gen,
			.gran_lo = 0,
			.gran_hi = gran_hi,
			.out_base = 0,
			.apply_dv = false,
			.apply_cd = true,
			.reject_dv = false
		};

		return sift_preagg_apply_corrections(index, spec, in_data, in_len, NULL, spec->plan.ncols,
											 ngranules, by_granule, &corrs, &flt, 1, out_data, out_len);
	}
	*out_data = (void *) in_data;
	*out_len = in_len;
	return true;
}

bool
sift_preagg_try_fold_cd_delta(Relation heap, Relation index, const SiftDerivedBase *base,
							  const SiftPreaggIndexSpec *spec, const SiftPartDesc *part,
							  uint32 part_id, SiftDerivedBuild *build)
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
	SiftPreaggCdDigest *cd_digests;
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
	uint64		rollup_len = 0;
	const void *rollup_data = NULL;
	void	   *rollup_out = NULL;
	uint64		rollup_out_len = 0;
	void	   *out_data = NULL;
	uint64		out_len = 0;
	SiftSecInput sections[4];
	int			nsections = 0;
	bool		ok = false;

	(void) heap;
	if (spec->granularity == SIFT_PREAGG_GLOBAL ||
		spec->ncond_streams > 0 || spec->predicate != NIL ||
		spec->dict_leaves != NULL ||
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
	cd_digests = sift_preagg_cd_begin(cd_map, bpart->hdr.ngranules);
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
		cd_digests[g] = sift_preagg_cd_granule_digest(gm, spec->att_bloom, spec->input_leaves, base->store);
		saved = MemoryContextSwitchTo(gran_cx);
		/* check-memory: allow the row buffer holds one base granule. */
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
	if (fold_rows == 0)
		goto cleanup;
	old_part = sift_part_open_desc(index, &old->part, SIFT_DERIVED_PART_ID);
	pa_data = sift_part_read_section(index, old_part, SEC_PREAGG, &pa_len);
	if (pa_data == NULL || pa_len == 0)
		goto cleanup;
	if (!patch_cd_section(index, spec, pa_data, pa_len, 1, false,
						  part->part_gen, bpart->hdr.ngranules, &corr, &out_data, &out_len))
		goto cleanup;
	sections[0] = (SiftSecInput) {.tag = SEC_PREAGG, .data = out_data, .len = out_len};
	nsections = 1;
	if (bpart->hdr.ngranules > 1 && (old->link.flags & SIFT_DERIVED_PART_PARTIALS) != 0)
	{
		rollup_data = sift_part_read_section(index, old_part, SEC_PREAGG_ROLLUP, &rollup_len);
		if (rollup_data == NULL || rollup_len == 0)
			goto cleanup;
		if (!patch_cd_section(index, spec, rollup_data, rollup_len, bpart->hdr.ngranules, true,
							  part->part_gen, bpart->hdr.ngranules, &corr, &rollup_out, &rollup_out_len))
			goto cleanup;
		SIFT_INVARIANT(nsections < lengthof(sections), "append rollup partials to folded preagg sections");
		sections[nsections++] = (SiftSecInput) {.tag = SEC_PREAGG_ROLLUP, .data = rollup_out, .len = rollup_out_len};
	}
	if (has_dv)
	{
		old_dv_data = sift_part_read_section(index, old_part, SEC_DELVEC, &old_dv_len);
		if (old_dv_data != NULL && old_dv_len > 0)
		{
			SIFT_INVARIANT(nsections < lengthof(sections), "append delvec to folded preagg sections");
			sections[nsections++] = (SiftSecInput) {.tag = SEC_DELVEC, .data = (void *) old_dv_data, .len = old_dv_len};
		}
	}
	{
		const bool	gran_links = build->ledger.header.link_mode == SIFT_DERIVED_GRANULE_LINKS;
		SiftDerivedRecord record = {.link = {.src_gen = part->part_gen, .src_ndead = cur_ndead,
			.src_dv_gen = cur_dv_gen,
			.flags = (rollup_out != NULL ? SIFT_DERIVED_PART_PARTIALS : 0) |
				(gran_links ? SIFT_DERIVED_BATCH_DV : 0)}};
		uint64		cd_len = 0;
		bool		has_cd = false;
		void	   *cd_data = sift_preagg_cd_serialize(cd_digests, dv, cur_dv_gen,
													   (part->flags & SIFT_PART_FLAG_DV_SETTLED) != 0,
													   0, bpart->hdr.ngranules, &has_cd, &cd_len);
		SiftPartIn in;

		if (cd_data != NULL)
		{
			SIFT_INVARIANT(nsections < lengthof(sections), "append granule state to folded preagg sections");
			sift_granule_state_ensure_compat(index);
			sections[nsections++] = (SiftSecInput) {.tag = SEC_GRANULE_STATE, .data = cd_data, .len = cd_len};
			if (has_cd)
				record.link.flags |= SIFT_DERIVED_BATCH_CD;
		}
		in = (SiftPartIn) {.part_id = SIFT_DERIVED_PART_ID, .level = part->level, .ncols = spec->plan.ncols,
			.nrows = part->nrows, .ngranules = gran_links ? bpart->hdr.ngranules : 1,
			.sections = sections, .nsections = nsections, .inline_extent_cap = -1};

		sift_preagg_write_payload(index, &in, &record, build);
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
