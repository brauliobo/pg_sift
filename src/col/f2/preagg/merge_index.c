/* check-memory: allow-allocs dictionary merge arrays are bounded by the aggregate byte cap */
#include "postgres.h"
#include "core/bounds.h"
#include "miscadmin.h"

#include "agg/stats.h"
#include "col/f2/compact/hybrid.h"
#include "col/f2/compact/lineage.h"
#include "col/f2/lookup/build.h"
#include "col/f2/part/format.h"
#include "col/f2/preagg/am.h"
#include "col/f2/preagg/cd_stamp.h"
#include "col/f2/preagg/delta.h"
#include "col/f2/preagg/stats_test.h"
#include "col/granule/int.h"
#include "core/memtrack.h"
#include "core/page_io.h"
#include "core/spool.h"
#include "col/f2/derived/ledger_dir.h"

typedef struct PreaggMergeInput
{
	const SiftPart *part;
	const uint32 **codes;
	const uint32 *derived_codes[2];
} PreaggMergeInput;

static uint32
remap_code(const void *arg, uint16 leaf, uint32 code)
{
	const PreaggMergeInput *input = arg;

	if (leaf >= SIFT_DERIVED_LEAF_BASE)
	{
		const uint16 idx = leaf - SIFT_DERIVED_LEAF_BASE;

		return idx < 2 && input->derived_codes[idx] != NULL ? input->derived_codes[idx][code] : code;
	}
	return input->codes[leaf] != NULL ? input->codes[leaf][code] : code;
}

static bool
union_dictionary(Relation index, int leaf, PreaggMergeInput *inputs, int n, bool image, SiftDictEnc **out)
{
	const SiftPartDict **source = palloc_array(const SiftPartDict *, n);
	const SiftPartDict empty = {0};
	int         at = 0;

	for (int p = 0; p < n; p++)
	{
		source[p] = sift_part_dict_load(index, inputs[p].part, leaf, SIFT_DICT_KIND_STR);
		if (source[p] == NULL)
		{
			if (!image)
				return false;
			source[p] = &empty;
		}
	}
	if (!sift_preagg_merge_dictionary(source, n, out))
		return false;
	if (*out != NULL)
	{
		sift_stat_add(SIFT_STAT_PREAGG_DICT_MERGE_VALUES, (*out)->nrows);
		for (int p = 0; p < n; p++)
		{
			inputs[p].codes[leaf] = (*out)->row_codes + at;
			at += source[p]->n;
		}
	}
	return true;
}

static bool
merge_opened_parts(Relation index, const SiftPreaggIndexSpec *spec, const SiftPart **src_parts, const uint64 *src_nrows,
				   int n, SiftDerivedRecord *out, SiftDerivedBuild *build, SiftSpool *runs)
{
	sift_phase_visit(sift_resource_id(col_derived_stream, merge_opened_parts_visits, count));
	int         ncols = spec->plan.ncols;
	PreaggMergeInput *inputs = palloc_array(PreaggMergeInput, n);
	SiftPreaggMergePart *parts = palloc_array(SiftPreaggMergePart, n);
	SiftDictEnc **dicts = palloc0_array(SiftDictEnc *, ncols);
	const SiftPreaggMergeDicts dictionaries = {.base = (const SiftDictEnc *const *) dicts,.ncols = ncols};
	SiftSecInput sec[2] = {{.tag = SEC_PREAGG}};
	SiftPreaggGranularity mode = spec->granularity == SIFT_PREAGG_GRANULE ? SIFT_PREAGG_GRANULE : SIFT_PREAGG_PART;
	SiftPartIn  in = {.part_id = SIFT_DERIVED_PART_ID,.level = Max(out->part.level, 1),
		.ncols = ncols,.sections = sec,.nsections = 1,.inline_extent_cap = -1};
	SiftPartBuf dictsec;

#ifdef SIFT_TESTING
	sift_merge_width = Max(sift_merge_width, (uint64) n);
#endif

	for (int i = 0; i < n; i++)
	{
		inputs[i] = (PreaggMergeInput) {.part = src_parts[i], .codes = palloc0_array(const uint32 *, ncols)};
		parts[i] = (SiftPreaggMergePart) {.rel = index,.part = sift_preagg_part_open(index, inputs[i].part),
			.remap = remap_code,.remap_arg = &inputs[i]};
		in.nrows += src_nrows[i];
	}
	for (int leaf = -1; (leaf = bms_next_member(spec->dict_leaves, leaf)) >= 0;)
		if (!union_dictionary(index, leaf, inputs, n, bms_is_member(leaf, spec->image_leaves), &dicts[leaf]))
			return false;
	sec[0].data = sift_preagg_merge_parts(parts, n, mode, &dictionaries, &sec[0].len);
	if (sec[0].data == NULL)
		return false;
	in.ngranules = ((const SiftPreaggSecHdr *) sec[0].data)->ngranules;
	dictsec = sift_dicts_section(dictionaries.base, ncols, 0, NULL);
	if (dictsec.len > 0)
	{
		sec[1] = (SiftSecInput) {.tag = SEC_DICTS,.data = dictsec.data,.len = dictsec.len};
		in.nsections = lengthof(sec);
	}
	if (runs != NULL)
	{
		const uint64 header[] = {in.nrows, sec[0].len, sec[1].len};

		sift_spool_write(runs, header, sizeof(header));
		for (int i = 0; i < in.nsections; i++)
			sift_spool_write(runs, sec[i].data, sec[i].len);
		return true;
	}
	in.part_gen = out->link.derived_gen = sift_manifest_new_gen(index, 1);
	in.compress_sections = true;
	out->part = sift_part_write(index, &in);
	SIFT_PREAGG_STAT_ADD(payload_bytes_written, out->part.nbytes);
	sift_uncommitted_guard_track_part(&build->guard, &out->part, SIFT_DERIVED_PART_ID);
	return true;
}

bool
sift_preagg_dv_subtract_section(Relation index, Relation base_rel, const SiftPreaggIndexSpec *spec,
								const SiftDerivedRecord *target, const SiftPreaggDvPart *deltas, int ndeltas,
								SiftSecInput sec[2], int *nsections)
{
	MemoryContext outer = CurrentMemoryContext;
	MemoryContext work_cx = sift_mem_allocset_create(outer, "sift preagg dv subtract");
	MemoryContext gran_cx = sift_mem_allocset_create(work_cx, "sift preagg dv granule");
	SiftPart   *target_part;
	SiftPreaggPart *pp;
	SiftPreaggCubeDesc cd;
	const SiftPartDict *cell_dicts[SIFT_PREAGG_MAX_DIMS] = {0};
	SiftPreaggGran gran;
	SiftPreaggReads reads;
	SiftPartBuf cells_buf = {0};
	SiftPartBuf dist_buf = {0};
	uint32		csize, nd, nlive = 0;
	uint32		first[2] = {0, 0};
	uint32	   *first_ptr = first;
	bool		result = false;

	MemoryContextSwitchTo(work_cx);
	target_part = sift_part_open_desc(index, &target->part, SIFT_DERIVED_PART_ID);
	pp = sift_preagg_part_open(index, target_part);
	if (pp == NULL || pp->hdr.ncubes != 1 || pp->hdr.ngranules != 1)
		goto cleanup;
	cd = pp->cube[0];
	if (cd.nsketches != 0 || (cd.flags & (SIFT_PCUBE_PER_FACT | SIFT_PCUBE_ELEM_ENUM | SIFT_PCUBE_ELEM_ENUM_NN)))
		goto cleanup;
	for (int d = 0; d < cd.ndims; d++)
	{
		if (cd.dim_kind[d] == SIFT_PDIM_IMAGE32)
			goto cleanup;
		if (cd.dim_kind[d] == SIFT_PDIM_DICT32)
		{
			cell_dicts[d] = sift_part_dict_load(index, target_part, cd.dim_leaf[d], SIFT_DICT_KIND_STR);
			if (cell_dicts[d] == NULL)
				goto cleanup;
		}
	}
	sift_preagg_gran_read(index, pp, 0, 0, &gran);
	if (gran.ncells == 0)
		goto cleanup;
	reads = (SiftPreaggReads) {
		.meas = cd.nmeasures >= 32 ? ~UINT32_C(0) : (UINT32_C(1) << cd.nmeasures) - 1,
		.minmax = cd.nmeasures >= 32 ? ~UINT32_C(0) : (UINT32_C(1) << cd.nmeasures) - 1,
		.dist = cd.ndistinct >= 32 ? ~UINT32_C(0) : (UINT32_C(1) << cd.ndistinct) - 1,
		.cell_dict = cell_dicts
	};
	for (int m = 0; m < cd.nmeasures; m++)
		if (cd.meas_kind[m] >= SIFT_PMEAS_F4)
			reads.float_sum |= UINT32_C(1) << m;
	for (int i = 0; i < ndeltas; i++)
	{
		SiftPart   *bpart = sift_part_open_desc(base_rel, &deltas[i].desc, deltas[i].part_id);
		const SiftGranuleDesc *bdir = sift_part_granule_dir(base_rel, bpart);
		bool	   *want = palloc0_array(bool, bpart->hdr.ncols);

		sift_preagg_v2_subtract_cols(&cd, &reads, want);
		if ((cd.flags & SIFT_PCUBE_ELEMENTS) && spec->group_leaf >= 0 && spec->group_leaf < bpart->hdr.ncols)
			want[spec->group_leaf] = true;
		for (int k = 0; k < deltas[i].ngrans; k++)
		{
			const uint32 g = deltas[i].grans[k].granule;
			const uint16 nrows = deltas[i].grans[k].nrows;
			char	   *bytes;
			SiftGranuleView v;
			bool		ok;

			if (nrows == 0)
				continue;
			MemoryContextSwitchTo(gran_cx);
			/* check-memory: allow bounded to one base granule */
			bytes = MemoryContextAllocHuge(CurrentMemoryContext, bdir[g].data_len);
			sift_part_read_granule_into(base_rel, bpart, g, want, &bdir[g], bytes);
			SIFT_PREAGG_STAT_ADD(base_granules_decoded, 1);
			v = sift_granule_open_part(base_rel, bpart, bytes, bdir[g].data_len, &bdir[g]);
			ok = sift_preagg_v2_subtract(&cd, &gran, &v, deltas[i].grans[k].rows, nrows, &reads);
			MemoryContextSwitchTo(work_cx);
			MemoryContextReset(gran_cx);
			if (!ok)
				goto cleanup;
		}
	}
	csize = sift_pag_cell_size(&cd);
	nd = sift_pag_cell_ndist(&cd);
	cd.flags &= ~SIFT_PCUBE_NULL_GROUPS;
	for (uint32 c = 0; c < gran.ncells; c++)
	{
		const SiftPreaggGroupHdr *grp = sift_pag_group(&cd, gran.cells, c);
		SiftPreaggGroupHdr *dst_grp;

		if (grp->row_count == 0)
			continue;
		if (grp->dim_null_mask != 0)
			cd.flags |= SIFT_PCUBE_NULL_GROUPS;
		sift_part_buf_append(&cells_buf, grp, csize);
		dst_grp = (SiftPreaggGroupHdr *) (cells_buf.data + cells_buf.len - csize);
		dst_grp->flags &= ~SIFT_PGRP_DIST_OVERFLOW;
		for (uint32 d = 0; d < nd; d++)
		{
			SiftPreaggDistRef *ref = (SiftPreaggDistRef *) sift_pag_dist(&cd, dst_grp, (int) d);
			const uint8 mode = ref->mode & SIFT_PDIST_MODE_MASK;

			if ((ref->mode & SIFT_PDIST_SAT_TOUCHED) != 0)
				goto cleanup;
			if (mode == SIFT_PDIST_EMPTY || mode == SIFT_PDIST_OVERFLOW || ref->len == 0)
			{
				ref->off = (uint32) dist_buf.len;
				ref->len = 0;
				ref->mode = mode;
				if (mode == SIFT_PDIST_OVERFLOW)
					dst_grp->flags |= SIFT_PGRP_DIST_OVERFLOW;
			}
			else
			{
				uint8	   *dbytes = sift_preagg_gran_dist_read(index, &gran, ref);
				const uint32 off = (uint32) dist_buf.len;

				sift_part_buf_append(&dist_buf, dbytes, ref->len);
				if ((ref->mode & SIFT_PDIST_PATCHED) == 0)
					pfree(dbytes);
				ref->off = off;
				ref->mode = mode;
			}
		}
		nlive++;
	}
	if (!sift_preagg_v2_cells_fit(1, &cd, 1, &cells_buf, &dist_buf, nlive))
		goto cleanup;
	first[1] = nlive;
	cd.max_groups_per_gran = nlive;
	MemoryContextSwitchTo(outer);
	sec[0] = (SiftSecInput) {.tag = SEC_PREAGG};
	sec[0].data = sift_preagg_v2_assemble(1, &cd, NULL, 1, pp->hdr.flags, &first_ptr, &cells_buf, &dist_buf, &sec[0].len);
	*nsections = 1;
	if (sift_part_section(target_part, SEC_DICTS) != NULL)
	{
		uint64		dlen = 0;
		void	   *ddata = sift_part_read_section(index, target_part, SEC_DICTS, &dlen);

		if (ddata != NULL && dlen > 0)
		{
			sec[1] = (SiftSecInput) {.tag = SEC_DICTS, .data = ddata, .len = dlen};
			*nsections = 2;
		}
	}
	result = true;
cleanup:
	MemoryContextSwitchTo(outer);
	MemoryContextDelete(work_cx);
	return result;
}

static bool
mergeable(const SiftDerivedRecord *r)
{
	return r != NULL && r->link.derived_gen != 0 &&
		!(r->link.flags & (SIFT_DERIVED_HAS_WHERE_EXC | SIFT_DERIVED_BASE_DICT_REF |
						   SIFT_DERIVED_SRC_PATCHED | SIFT_DERIVED_UNSETTLED_DV | SIFT_DERIVED_RETAINED | SIFT_DERIVED_BATCH_CD));
}

static bool
lookup_headers_match(const SiftDerivedListPart *a, const SiftDerivedListPart *b)
{
	const SiftDerivedListHdr *ha = &a->hdr, *hb = &b->hdr;

	if (ha->entity_relid != hb->entity_relid || ha->lookup_relid != hb->lookup_relid ||
		ha->fk_leaf != hb->fk_leaf || ha->list_group1 != hb->list_group1 ||
		ha->bypass_leaf != hb->bypass_leaf || ha->n_out != hb->n_out || ha->n_out > 2)
		return false;
	if ((a->where == NULL) != (b->where == NULL) || (a->where != NULL && strcmp(a->where, b->where) != 0))
		return false;
	return true;
}

static bool
open_list_merge_sources(Relation index, int ncols, const SiftCompactLineageView *lin,
						const SiftGranuleStateSec *folded_gs, bool relevant_fold,
						const SiftDerivedLedger *previous, const SiftDerivedRecord **members,
						SiftPart **src_parts, SiftDerivedListPart **dlps,
						PreaggMergeInput *inputs, SiftPreaggMergePart *parts,
						uint64 *total_rows, bool *all_base_ref, bool *any_base_ref, bool *all_bypass)
{
	const int	n = (int) lin->hdr.nsources;
	uint32		slot_base = 0;
	sift_phase_visit(sift_resource_id(col_preagg_compact_merge, open_list_merge_sources_visits, count));
	for (int i = 0; i < n; i++)
	{
		const SiftCompactLineageSrc *s = &lin->sources[i];

		members[i] = sift_derived_record(previous, s->src_gen);
		if (!sift_preagg_cd_folded_matches(index, members[i], s, slot_base, 0, s->ngranules, folded_gs, relevant_fold, false) ||
			(members[i]->link.flags & SIFT_DERIVED_HAS_WHERE_EXC) ||
			!sift_preagg_index_source_current(index, NULL, members[i], previous->verdict))
			return false;
		slot_base += s->ngranules;
		*total_rows += s->live_rows;
		*all_base_ref &= (members[i]->link.flags & SIFT_DERIVED_BASE_DICT_REF) != 0;
		*any_base_ref |= (members[i]->link.flags & SIFT_DERIVED_BASE_DICT_REF) != 0;
		src_parts[i] = sift_part_open_desc(index, &members[i]->part, SIFT_DERIVED_PART_ID);
		dlps[i] = sift_derived_list_open(index, src_parts[i]);
		if (dlps[i] == NULL || dlps[i]->preagg == NULL || (i > 0 && !lookup_headers_match(dlps[0], dlps[i])))
			return false;
		*all_bypass &= (dlps[i]->hdr.flags & SIFT_DERIVED_LIST_BYPASS_ONLY) != 0;
		inputs[i] = (PreaggMergeInput) {.part = src_parts[i], .codes = palloc0_array(const uint32 *, ncols)};
		parts[i] = (SiftPreaggMergePart) {.rel = index, .part = dlps[i]->preagg, .remap = remap_code, .remap_arg = &inputs[i]};
	}
	return true;
}

static bool
merge_lookup_parts(Relation index, const SiftDerivedBase *base, const SiftPreaggIndexSpec *spec,
				   const SiftPartDesc *desc, const SiftPart *base_part, const SiftCompactLineageView *lin,
				   const SiftGranuleStateSec *folded_gs, bool relevant_fold,
				   const SiftDerivedLedger *previous, SiftDerivedBuild *build)
{
	sift_phase_visit(sift_resource_id(col_preagg_compact_merge, merge_lookup_parts_visits, count));
	const int	n = (int) lin->hdr.nsources, ncols = spec->plan.ncols;
	const SiftDerivedRecord **members = palloc_array(const SiftDerivedRecord *, n);
	SiftPart  **src_parts = palloc_array(SiftPart *, n);
	SiftDerivedListPart **dlps = palloc0_array(SiftDerivedListPart *, n);
	PreaggMergeInput *inputs = palloc0_array(PreaggMergeInput, n);
	SiftPreaggMergePart *parts = palloc0_array(SiftPreaggMergePart, n);
	SiftDictEnc **base_dicts = palloc0_array(SiftDictEnc *, ncols), *derived_dicts[2] = {NULL, NULL};
	SiftPreaggMergeDicts dictionaries = {.base = (const SiftDictEnc *const *) base_dicts,
		.derived = (const SiftDictEnc *const *) derived_dicts, .ncols = ncols};
	bool		all_base_ref = true, any_base_ref = false, all_bypass = true, ok = false;
	uint64		pa_len = 0, total_rows = 0;
	void	   *pa;
	SiftDerivedListHdr hdr;
	SiftSecInput sec[2] = {{.tag = SEC_DERIVED_LIST}};
	SiftPartIn	in = {.part_id = SIFT_DERIVED_PART_ID, .level = Max(desc->level, 1), .ncols = ncols,
		.nrows = desc->nrows, .ngranules = 1, .sections = sec, .nsections = 1, .inline_extent_cap = -1};
	SiftDerivedRecord record = {.link = {.src_gen = desc->part_gen}, .part = {.level = desc->level}};

	if (!(lin->hdr.flags & SIFT_CLNG_WHOLE_PARTS) || lin->hdr.out_nrows != desc->nrows)
		return false;
	if (!open_list_merge_sources(index, ncols, lin, folded_gs, relevant_fold, previous, members,
								 src_parts, dlps, inputs, parts, &total_rows, &all_base_ref, &any_base_ref, &all_bypass))
		goto cleanup;
	if (total_rows != desc->nrows || (any_base_ref && !all_base_ref))
		goto cleanup;
	dictionaries.nderived = dlps[0]->hdr.n_out;
	for (int d = 0; d < dlps[0]->hdr.n_out; d++)
	{
		const SiftPartDict **vsrc = palloc_array(const SiftPartDict *, n);
		int			at = 0;

		for (int i = 0; i < n; i++)
			vsrc[i] = &dlps[i]->dict[d];
		if (!sift_preagg_merge_dictionary(vsrc, n, &derived_dicts[d]))
			goto cleanup;
		for (int i = 0; derived_dicts[d] != NULL && i < n; i++)
		{
			inputs[i].derived_codes[d] = derived_dicts[d]->row_codes + at;
			at += vsrc[i]->n;
		}
	}
	for (int leaf = -1; (leaf = bms_next_member(spec->dict_leaves, leaf)) >= 0;)
	{
		if (all_base_ref)
		{
			if (bms_is_member(leaf, spec->image_leaves) ||
				(base_dicts[leaf] = sift_preagg_index_dictionary(base->rel, base_part, leaf)) == NULL)
				goto cleanup;
			for (int i = 0; i < n; i++)
			{
				bool		unmapped = false;
				uint32		ncodes = 0;

				inputs[i].codes[leaf] = sift_compact_lineage_dict_map(lin, (uint32) i, (uint16) leaf, &unmapped, &ncodes);
				if (unmapped)
					goto cleanup;
			}
		}
		else if (!union_dictionary(index, leaf, inputs, n, bms_is_member(leaf, spec->image_leaves), &base_dicts[leaf]))
			goto cleanup;
	}
	if ((pa = sift_preagg_merge_parts(parts, n, SIFT_PREAGG_PART, &dictionaries, &pa_len)) == NULL)
		goto cleanup;
	hdr = dlps[0]->hdr;
	hdr.flags = all_bypass ? SIFT_DERIVED_LIST_BYPASS_ONLY : 0;
	if (build->lookup_view != NULL)
	{
		hdr.entity_stamp = build->lookup_view->stamps.stamp[0];
		hdr.lookup_stamp = build->lookup_view->stamps.stamp[1];
	}
	if (!sift_derived_list_assemble(hdr, dlps[0]->where, derived_dicts, pa, pa_len, &sec[0]))
		goto cleanup;
	if (all_base_ref)
		record.link.flags |= SIFT_DERIVED_BASE_DICT_REF;
	else
	{
		SiftPartBuf dictsec = sift_dicts_section(dictionaries.base, ncols, 0, NULL);

		if (dictsec.len > 0)
		{
			sec[1] = (SiftSecInput) {.tag = SEC_DICTS, .data = dictsec.data, .len = dictsec.len};
			in.nsections = 2;
		}
	}
	in.part_gen = record.link.derived_gen = sift_manifest_new_gen(index, 1);
	in.compress_sections = true;
	record.part = sift_part_write(index, &in);
	sift_uncommitted_guard_track_part(&build->guard, &record.part, SIFT_DERIVED_PART_ID);
	sift_derived_append(build, &record);
	ok = true;
cleanup:
	for (int i = 0; i < n; i++)
		if (dlps[i] != NULL)
			sift_derived_list_close(dlps[i]);
	return ok;
}

typedef struct GranRun
{
	SiftDerivedRecord rec;
	uint32		src_idx, out_gran, slot_off, span;
	bool		needs_remap, needs_dv_strip, is_subrange;
} GranRun;

static bool
rewrite_granule_run(Relation index, const SiftDerivedBase *base, const SiftPreaggIndexSpec *spec,
					const SiftPartDesc *desc, const SiftPart *base_part, const SiftGranuleDesc *dir,
					const SiftCompactLineageView *lin, const GranRun *run, SiftDerivedBuild *build)
{
	sift_phase_visit(sift_resource_id(col_preagg_compact_merge, rewrite_granule_run_visits, count));
	const int	ncols = spec->plan.ncols;
	const bool	base_ref = (run->rec.link.flags & SIFT_DERIVED_BASE_DICT_REF) != 0;
	SiftPart   *sp = sift_part_open_desc(index, &run->rec.part, SIFT_DERIVED_PART_ID);
	SiftDerivedListPart *dlp = spec->lookup.decl != NULL ? sift_derived_list_open(index, sp) : NULL;
	const SiftPreaggPart *pp = dlp != NULL ? dlp->preagg : sift_preagg_part_open(index, sp);
	SiftDictEnc **base_dicts = palloc0_array(SiftDictEnc *, ncols);
	SiftDictEnc *derived_dicts[2] = {NULL, NULL};
	PreaggMergeInput input = {.part = sp, .codes = palloc0_array(const uint32 *, ncols)};
	SiftPreaggMergePart mp = {.rel = index, .part = pp, .first_gran = run->slot_off, .ngrans = run->span,
		.remap = remap_code, .remap_arg = &input};
	SiftPreaggMergeDicts dicts = {.base = (const SiftDictEnc *const *) base_dicts,
		.derived = (const SiftDictEnc *const *) derived_dicts, .ncols = ncols};
	SiftSecInput sec[2] = {{.tag = dlp != NULL ? SEC_DERIVED_LIST : SEC_PREAGG}};
	SiftPartIn	in = {.part_id = SIFT_DERIVED_PART_ID, .level = desc->level, .ncols = ncols,
		.ngranules = run->span, .granule_rows = base_part->hdr.granule_rows, .sections = sec,
		.nsections = 1, .inline_extent_cap = -1};
	SiftDerivedRecord out = run->rec;
	uint64		pa_len = 0, rows = 0;
	void	   *pa;
	bool		ok = false;

	if (pp == NULL || (uint64) run->slot_off + run->span > pp->hdr.ngranules)
		goto cleanup;
	for (uint32 k = 0; k < run->span; k++)
		rows += dir[run->out_gran + k].nrows;
	in.nrows = rows;
	for (int leaf = -1; (leaf = bms_next_member(spec->dict_leaves, leaf)) >= 0;)
	{
		if (base_ref)
		{
			bool		unmapped = false;
			uint32		ncodes = 0;

			base_dicts[leaf] = sift_preagg_index_dictionary(base->rel, base_part, leaf);
			if (base_dicts[leaf] == NULL)
				goto cleanup;
			input.codes[leaf] = sift_compact_lineage_dict_map(lin, run->src_idx, (uint16) leaf, &unmapped, &ncodes);
			if (unmapped)
				goto cleanup;
		}
		else
		{
			base_dicts[leaf] = sift_preagg_index_dictionary(index, sp, leaf);
			if (base_dicts[leaf] == NULL && !bms_is_member(leaf, spec->image_leaves))
				goto cleanup;
		}
	}
	if (dlp != NULL)
	{
		dicts.nderived = dlp->hdr.n_out;
		for (int d = 0; d < dlp->hdr.n_out; d++)
		{
			const SiftPartDict *vd = &dlp->dict[d];
			SiftDictEnc *de = palloc0_object(SiftDictEnc);

			de->n = vd->n;
			if (vd->n > 0)
			{
				de->p = palloc_array(const char *, vd->n);
				de->len = palloc_array(uint32, vd->n);
				for (uint32 c = 0; c < vd->n; c++)
				{
					de->p[c] = vd->bytes + vd->off[c];
					de->len[c] = vd->off[c + 1] - vd->off[c];
				}
			}
			derived_dicts[d] = de;
		}
	}
	if ((pa = sift_preagg_merge_parts(&mp, 1, SIFT_PREAGG_GRANULE, &dicts, &pa_len)) == NULL)
		goto cleanup;
	if (dlp != NULL)
	{
		SiftDerivedListHdr hdr = dlp->hdr;

		hdr.flags &= ~(SIFT_DERIVED_LIST_REFS | SIFT_DERIVED_LIST_DEPS);
		if (run->rec.link.flags & (SIFT_DERIVED_GRANULE_PAYLOAD | SIFT_DERIVED_LOOKUP_STAMPS))
		{
			hdr.entity_stamp = run->rec.lookup_stamp[0];
			hdr.lookup_stamp = run->rec.lookup_stamp[1];
		}
		if (!sift_derived_list_assemble(hdr, dlp->where, derived_dicts, pa, pa_len, &sec[0]))
			goto cleanup;
	}
	else
		sec[0] = (SiftSecInput) {.tag = SEC_PREAGG, .data = pa, .len = pa_len};
	if (!base_ref && sift_part_section(sp, SEC_DICTS) != NULL)
	{
		uint64		dlen = 0;
		void	   *ddata = sift_part_read_section(index, sp, SEC_DICTS, &dlen);

		if (ddata != NULL && dlen > 0)
		{
			sec[1] = (SiftSecInput) {.tag = SEC_DICTS, .data = ddata, .len = dlen};
			in.nsections = 2;
		}
	}
	out.link.src_gen = desc->part_gen;
	out.link.src_dv_gen = 0;
	out.link.src_ndead = 0;
	out.link.flags &= ~(SIFT_DERIVED_RETAINED | SIFT_DERIVED_LOOKUP_REFS | SIFT_DERIVED_LOOKUP_STAMPS | SIFT_DERIVED_BATCH_CD);
	out.link.flags |= SIFT_DERIVED_BATCH_DV;
	out.granule = run->out_gran;
	in.part_gen = out.link.derived_gen = sift_manifest_new_gen(index, 1);
	in.compress_sections = true;
	out.part = sift_part_write(index, &in);
	sift_uncommitted_guard_track_part(&build->guard, &out.part, SIFT_DERIVED_PART_ID);
	sift_derived_append(build, &out);
	ok = true;
cleanup:
	if (dlp != NULL)
		sift_derived_list_close(dlp);
	return ok;
}

static bool
relink_granules(Relation index, const SiftDerivedBase *base, const SiftPreaggIndexSpec *spec,
						 const SiftPartDesc *desc, const SiftPart *base_part, const SiftCompactLineageView *lin,
						 const SiftGranuleStateSec *folded_gs, bool relevant_fold,
						 const SiftDerivedLedger *previous, SiftDerivedBuild *build)
{
	sift_phase_visit(sift_resource_id(col_derived_lineage, relink_granules_visits, count));
	const uint32 ng = desc->ngranules, ns = lin->hdr.nsources;
	SiftCompactLineageGran *gmap = NULL;
	GranRun	   *runs;
	uint32	   *src_gran_base;
	int8	   *dv_ok;
	int			nruns = 0;
	const SiftGranuleDesc *dir = NULL;
	bool		any_rewrite = false;

	if (ng == 0)
		return false;
	if (lin->hdr.flags & SIFT_CLNG_GRANULE_MAP)
	{
		if (lin->hdr.ngranules != ng || lin->grans == NULL)
			return false;
		gmap = (SiftCompactLineageGran *) lin->grans;
		for (uint32 g = 0; g < ng; g++)
			if (gmap[g].src_idx >= ns || !(gmap[g].flags & SIFT_CLNG_GRAN_EXACT))
				return false;
	}
	else if (lin->hdr.flags & SIFT_CLNG_GRANULE_CONCAT)
	{
		uint32		at = 0;

		gmap = palloc_array(SiftCompactLineageGran, ng);
		for (uint32 i = 0; i < ns; i++)
		{
			uint32		sg = lin->sources[i].ngranules;

			if (sg == 0)
			{
				int			pos = sift_derived_lower(previous, lin->sources[i].src_gen);
				SiftDerivedRecord tmp;

				while (sift_derived_next_record(previous, lin->sources[i].src_gen, &pos, &tmp))
					sg += sift_derived_granule_span(&tmp);
			}
			if (sg == 0 || at + sg > ng)
				return false;
			for (uint32 k = 0; k < sg; k++)
				gmap[at++] = (SiftCompactLineageGran) {.src_idx = i, .src_granule = k, .flags = SIFT_CLNG_GRAN_EXACT};
		}
		if (at != ng)
			return false;
	}
	else
		return false;

	/* Validate every contiguous run before appending to the forward-only ledger. */
	src_gran_base = palloc_array(uint32, Max(ns, 1));
	dv_ok = palloc0_array(int8, Max(ns, 1));
	for (uint32 i = 0, base_g = 0; i < ns; i++)
	{
		src_gran_base[i] = base_g;
		base_g += lin->sources[i].ngranules;
	}
	runs = palloc_array(GranRun, ng);
	for (uint32 g = 0; g < ng;)
	{
		const uint32 si = gmap[g].src_idx, sg = gmap[g].src_granule;
		const SiftCompactLineageSrc *src = &lin->sources[si];
		const SiftDerivedRecord *r = sift_derived_granule_record(previous, src->src_gen, sg);
		uint32		rec_span, slot_off, max_sub, span = 1;
		bool		needs_remap = false, needs_dv_strip, is_subrange;

		if (r == NULL)
			return false;
		rec_span = sift_derived_granule_span(r);
		if (rec_span == 0 || sg < r->granule || sg >= r->granule + rec_span)
			return false;
		slot_off = sg - r->granule;
		max_sub = Min(rec_span - slot_off, ng - g);
		while (span < max_sub && gmap[g + span].src_idx == si && gmap[g + span].src_granule == sg + span)
			span++;
		if ((r->link.src_dv_gen != src->dv_gen || r->link.src_ndead != src->ndead) && dv_ok[si] == 0)
			dv_ok[si] = sift_preagg_dv_source_aligned(index, previous, src) ? 1 : -1;
		if (!sift_preagg_cd_folded_matches(index, r, src, src_gran_base[si], sg, span, folded_gs, relevant_fold, dv_ok[si] > 0) ||
			!sift_preagg_index_source_current(index, NULL, r, previous->verdict))
			return false;
		if (r->link.flags & SIFT_DERIVED_BASE_DICT_REF)
		{
			for (int leaf = -1; (leaf = bms_next_member(spec->dict_leaves, leaf)) >= 0;)
			{
				bool		unmapped = false;
				uint32		ncodes = 0;
				const uint32 *cm = sift_compact_lineage_dict_map(lin, si, (uint16) leaf, &unmapped, &ncodes);

				if (unmapped)
					return false;
				if (cm != NULL)
					needs_remap = true;
			}
		}
		is_subrange = slot_off != 0 || span != rec_span;
		needs_dv_strip = r->link.src_dv_gen != 0 || r->link.src_ndead != 0 || (r->link.flags & SIFT_DERIVED_BATCH_CD) != 0;
		if ((needs_remap || needs_dv_strip || is_subrange) && (r->link.flags & SIFT_DERIVED_GRANULE_PAYLOAD))
			return false;
		any_rewrite |= needs_remap || needs_dv_strip || is_subrange;
		runs[nruns++] = (GranRun) {.rec = *r, .src_idx = si, .out_gran = g, .slot_off = slot_off, .span = span,
			.needs_remap = needs_remap, .needs_dv_strip = needs_dv_strip, .is_subrange = is_subrange};
		g += span;
	}
	if (any_rewrite)
		dir = sift_part_granule_dir(base->rel, base_part);
	for (int i = 0; i < nruns; i++)
	{
		if (runs[i].needs_remap || runs[i].needs_dv_strip || runs[i].is_subrange)
		{
			if (!rewrite_granule_run(index, base, spec, desc, base_part, dir, lin, &runs[i], build))
				return false;
		}
		else
		{
			SiftDerivedRecord r = runs[i].rec;

			r.link.src_gen = desc->part_gen;
			r.link.src_dv_gen = 0;
			r.link.src_ndead = 0;
			r.link.flags &= ~SIFT_DERIVED_RETAINED;
			r.granule = runs[i].out_gran;
			sift_derived_append(build, &r);
		}
	}
	return true;
}

bool
sift_preagg_index_merge(Relation index, const SiftDerivedBase *base, const void *opaque,
						const SiftDerivedSourcePart *src, const SiftDerivedLedger *previous, SiftDerivedBuild *build)
{
	sift_phase_visit(sift_resource_id(col_preagg_compact_merge, preagg_index_merge_visits, count));
	const SiftPreaggIndexSpec *spec = opaque;
	const SiftPartDesc *desc = &src->part;
	const bool	by_granule = spec->granularity == SIFT_PREAGG_GRANULE;
	SiftPart   *part;
	SiftCompactLineageView lin;
	const SiftDerivedRecord **members;
	const SiftPart **src_parts;
	uint64	   *src_nrows;
	uint64		rows = 0;
	int			n;
	SiftDerivedRecord record = {.link = {.src_gen = desc->part_gen}, .part = {.level = desc->level}};

	if (src->patched || desc->dv_blk != InvalidBlockNumber || desc->ndead != 0 || desc->col_delta_nblocks != 0)
		return false;
	part = sift_part_open_desc(base->rel, desc, src->part_id);
	if (!sift_compact_lineage_read_for_ledger(base->rel, part, previous, &lin))
		return false;
	const bool	relevant_fold = (lin.hdr.flags & SIFT_CLNG_DELTA_FOLDED) != 0 && (lin.hdr.folded_att_bloom & spec->att_bloom) != 0;
	SiftGranuleStateSec *folded_gs = relevant_fold ? sift_granule_state_read(base->rel, part) : NULL;
	if (relevant_fold && folded_gs == NULL)
		return false;
	if (by_granule)
		return relink_granules(index, base, spec, desc, part, &lin, folded_gs, relevant_fold, previous, build);
	if (spec->lookup.decl != NULL)
		return merge_lookup_parts(index, base, spec, desc, part, &lin, folded_gs, relevant_fold, previous, build);
	if (!(lin.hdr.flags & SIFT_CLNG_WHOLE_PARTS) || lin.hdr.out_nrows != desc->nrows)
		return false;
	n = (int) lin.hdr.nsources;
	members = palloc_array(const SiftDerivedRecord *, n);
	src_parts = palloc_array(const SiftPart *, n);
	src_nrows = palloc_array(uint64, n);
	for (int i = 0, slot_base = 0; i < n; i++)
	{
		const SiftCompactLineageSrc *s = &lin.sources[i];

		members[i] = sift_derived_record(previous, s->src_gen);
		if (!sift_preagg_cd_folded_matches(index, members[i], s, (uint32) slot_base, 0, s->ngranules, folded_gs, relevant_fold, false) ||
			(members[i]->link.flags & (SIFT_DERIVED_HAS_WHERE_EXC | SIFT_DERIVED_BASE_DICT_REF)))
			return false;
		slot_base += (int) s->ngranules;
		src_parts[i] = sift_part_open_desc(index, &members[i]->part, SIFT_DERIVED_PART_ID);
		src_nrows[i] = s->live_rows != 0 || s->ndead != 0 ? s->live_rows : members[i]->part.nrows;
		rows += src_nrows[i];
	}
	if (rows != desc->nrows || !merge_opened_parts(index, spec, src_parts, src_nrows, n, &record, build, NULL))
		return false;
	sift_derived_append(build, &record);
	return true;
}

static const SiftPart *
read_run(Relation index, SiftSpool *runs, int ncols, uint64 *rows)
{
	sift_phase_visit(sift_resource_id(col_derived_stream, read_run_visits, count));
	uint64 header[3];
	SiftSecInput sec[2] = {{.tag = SEC_PREAGG}, {.tag = SEC_DICTS}};
	SiftPartDesc desc;
	SiftPartIn in = {.part_id = SIFT_DERIVED_PART_ID,.level = 1,.ncols = ncols,
		.ngranules = 1,.sections = sec,.inline_extent_cap = -1};

	sift_spool_read(runs, header, sizeof(header));
	*rows = in.nrows = header[0];
	in.nsections = header[2] ? 2 : 1;
	for (int i = 0; i < in.nsections; i++)
	{
		void *data = palloc(header[i + 1]);

		sec[i].len = header[i + 1];
		sift_spool_read(runs, data, sec[i].len);
		sec[i].data = data;
	}
	return sift_part_in_memory(index, &in, &desc);
}

static bool
global_merge(Relation index, const SiftPreaggIndexSpec *spec, SiftDerivedBuild *build,
			 const SiftDerivedRecord *prior, const SiftPart *adjusted, int count, uint64 largest, SiftDerivedRecord *record)
{
	sift_phase_visit(sift_resource_id(col_derived_stream, global_merge_visits, count));
	MemoryContext outer = CurrentMemoryContext;
	MemoryContext batch = sift_mem_allocset_create(outer, "sift global merge inputs");
	enum { RunCapacity = 16 };

	SiftSpool *runs = NULL;
	int cursor = 0;
	bool ok = true;

	for (;;)
	{
		const uint64 limit = build->budget / 8;
		const uint64 fixed = sizeof(PreaggMergeInput) + sizeof(SiftPreaggMergePart) + sizeof(SiftPreaggPart) +
			sizeof(SiftPart) + spec->plan.ncols * sizeof(uint32 *);
		const uint64 input = fixed + Max(largest, 2 * BLCKSZ) + (runs ? largest : 0);
		const int fan = Min(RunCapacity, limit / input);

		if (fan < Min(count, 2))
		{
			if (runs)
				sift_spool_close(runs);
			ok = false;
			break;
		}
		SiftSpool *next = count > fan ? sift_spool_budget(build->budget / 16) : NULL;

		largest = 0;
		for (int start = 0; start < count; start += fan)
		{
			const int n = Min(fan, count - start);
			const SiftPart *parts[RunCapacity];
			uint64 rows[RunCapacity];
			uint64 charge = n * input;

			CHECK_FOR_INTERRUPTS();
			MemoryContextSwitchTo(batch);
			SiftMemGrant *grant = palloc0(sizeof(*grant));

			sift_mem_commit(grant, batch, charge);
			for (int i = 0; i < n; i++)
			{
				SiftDerivedRecord item;

				if (runs != NULL)
					parts[i] = read_run(index, runs, spec->plan.ncols, &rows[i]);
				else if (prior != NULL && start + i == 0)
				{
					parts[i] = adjusted != NULL ? adjusted :
						sift_part_open_desc(index, &prior->part, SIFT_DERIVED_PART_ID);
					rows[i] = prior->part.nrows;
				}
				else
				{
					do
					{
						Assert(cursor < build->ledger.n);
						sift_derived_get(&build->ledger, cursor++, &item);
					} while (!mergeable(&item) || (prior != NULL && (item.link.flags & SIFT_DERIVED_GLOBAL_MEMBER)));
					parts[i] = sift_part_open_desc(index, &item.part, SIFT_DERIVED_PART_ID);
					rows[i] = item.part.nrows;
				}
				const SiftSecDirEntry *sec = sift_part_section(parts[i], SEC_PREAGG);

				if (sec && (sec->flags & SIFT_SEC_FLAG_COMPRESSED))
				{
					charge += sift_part_decoded_size(index, parts[i], sec);
					if (charge > limit)
					{
						ok = false;
						break;
					}
				}
			}
			const uint64 before = next != NULL ? sift_spool_len(next) : 0;

			if (ok)
			{
				sift_mem_commit(grant, batch, charge);
				ok = merge_opened_parts(index, spec, parts, rows, n, record, build, next);
			}
			if (next != NULL)
				largest = Max(largest, sift_spool_len(next) - before);
			MemoryContextSwitchTo(outer);
			MemoryContextReset(batch);
			if (!ok)
				break;
		}
		if (runs != NULL)
			sift_spool_close(runs);
		if (next == NULL)
			break;
		if (!ok)
		{
			sift_spool_close(next);
			break;
		}
		runs = next;
		sift_spool_rewind(runs);
		count = 1 + (count - 1) / fan;
	}
	MemoryContextDelete(batch);
	return ok;
}

void
sift_preagg_index_finish(Relation index, const void *opaque, const SiftDerivedLedger *previous, SiftDerivedBuild *build)
{
	sift_phase_visit(sift_resource_id(col_derived_stream, preagg_index_finish_visits, count));
	const SiftPreaggIndexSpec *spec = opaque;
	SiftDerivedLedger *current = &build->ledger;
	SiftDerivedRecord record = {.link = {.src_gen = SIFT_DERIVED_GLOBAL_GEN}}, item;
	const SiftDerivedRecord *prior;
	SiftPreaggDvState *st = build->am_state;
	int         n = 0, old_members = 0, retained = 0, added = 0;
	uint64		total_nrows = 0, largest = 0;
	bool        incremental;

	if (spec->lookup.decl != NULL || spec->granularity != SIFT_PREAGG_GLOBAL || current->n == 0)
		return;
	prior = previous != NULL ? sift_derived_record(previous, SIFT_DERIVED_GLOBAL_GEN) : NULL;
	for (int i = 0; previous != NULL && i < previous->n; i++)
		old_members += (sift_derived_get(previous, i, &item)->link.flags & SIFT_DERIVED_GLOBAL_MEMBER) != 0;
	for (int i = 0; i < current->n; i++)
	{
		const SiftDerivedRecord *r = sift_derived_get(current, i, &item);

		if (!mergeable(r))
			continue;
		total_nrows += r->part.nrows;
		largest = Max(largest, r->part.nbytes);
		retained += (r->link.flags & SIFT_DERIVED_GLOBAL_MEMBER) != 0;
		added += (r->link.flags & SIFT_DERIVED_GLOBAL_MEMBER) == 0;
	}
	incremental = prior != NULL && retained == old_members;
	if (incremental && added == 0 && (st == NULL || st->ndeltas == 0))
		record = *prior;
	else if (retained + added > 0)
	{
		const SiftPart *adjusted = NULL;
		SiftPartDesc desc = {0};

		if (!incremental && prior != NULL && previous != NULL && retained > old_members - retained &&
			!spec->has_non_invertible && bms_is_empty(spec->dict_leaves) && bms_is_empty(spec->image_leaves) &&
			(st == NULL || st->ndeltas == 0) &&
			(adjusted = sift_preagg_global_subtract_ledger(index, previous, current, prior, old_members - retained,
														   spec->plan.ncols, total_nrows, added == 0, &record, &desc)) != NULL)
		{
			incremental = true;
			if (added == 0)
			{
				SIFT_PREAGG_STAT_ADD(payload_bytes_written, record.part.nbytes);
				sift_uncommitted_guard_track_part(&build->guard, &record.part, SIFT_DERIVED_PART_ID);
			}
			else
				largest = Max(largest, desc.nbytes);
		}
		else if (incremental && st != NULL && st->ndeltas > 0)
		{
			SiftSecInput sec[2];
			int nsections = 0;

			if ((incremental = sift_preagg_dv_subtract_section(index, st->base_rel, spec, prior,
															   st->deltas, st->ndeltas, sec, &nsections)))
			{
				SiftPartIn in = {.part_id = SIFT_DERIVED_PART_ID,.level = 1,.ncols = spec->plan.ncols,
					.nrows = added == 0 ? total_nrows : prior->part.nrows,.ngranules = 1,
					.sections = sec,.nsections = nsections,.inline_extent_cap = -1};

				if (added == 0)
				{
					in.part_gen = record.link.derived_gen = sift_manifest_new_gen(index, 1);
					in.compress_sections = true;
					record.part = sift_part_write(index, &in);
					SIFT_PREAGG_STAT_ADD(payload_bytes_written, record.part.nbytes);
					sift_uncommitted_guard_track_part(&build->guard, &record.part, SIFT_DERIVED_PART_ID);
				}
				else
					largest = Max(largest, (adjusted = sift_part_in_memory(index, &in, &desc), desc.nbytes));
			}
		}
		n = added + (incremental ? 1 : retained);
		if (incremental)
			largest = Max(largest, prior->part.nbytes);
		if (!record.link.derived_gen &&
			global_merge(index, spec, build, incremental ? prior : NULL, adjusted, n, largest, &record))
			sift_stat_add(SIFT_STAT_GLOBAL_ROLLUP_INPUTS, n);
	}
	SiftSpool *updated = current->output != NULL ? sift_spool_budget(build->budget / 16) : NULL;

	for (int i = 0; i < current->n; i++)
	{
		SiftDerivedRecord *r = sift_derived_get(current, i, &item);

		r->link.flags &= ~SIFT_DERIVED_GLOBAL_MEMBER;
		if (record.link.derived_gen != 0 && mergeable(r))
			r->link.flags |= SIFT_DERIVED_GLOBAL_MEMBER;
		if (updated != NULL)
			sift_spool_write(updated, r, sizeof(*r));
		else
			current->records[i] = *r;
	}
	if (updated != NULL)
	{
		sift_spool_close(current->output->records);
		current->output->records = updated;
	}
	if (record.link.derived_gen != 0)
		sift_derived_append(build, &record);
	if (updated != NULL)
		sift_spool_rewind(updated);
}
