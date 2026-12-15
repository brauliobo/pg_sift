/* check-memory: allow-allocs dictionary merge arrays are bounded by the aggregate byte cap */
#include "postgres.h"
#include "core/bounds.h"
#include "miscadmin.h"

#include "agg/stats.h"
#include "col/f2/compact/hybrid.h"
#include "col/f2/compact/lineage.h"
#include "col/f2/compact/transform_log.h"
#include "col/f2/lookup/build.h"
#include "col/f2/lookup/deps.h"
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

typedef struct PreaggMergeInput { const SiftPart *part; const uint32 **codes; const uint32 *derived_codes[2]; } PreaggMergeInput;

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
		if (source[p] == NULL) { if (!image) return false; source[p] = &empty; }
	}
	if (!sift_preagg_merge_dictionary(source, n, out)) return false;
	if (*out != NULL)
	{
		sift_stat_add(SIFT_STAT_PREAGG_DICT_MERGE_VALUES, (*out)->nrows);
		for (int p = 0; p < n; p++) { inputs[p].codes[leaf] = (*out)->row_codes + at; at += source[p]->n; }
	}
	return true;
}

static bool
merge_opened_parts_ex(Relation index, const SiftDerivedBase *base, const SiftPart *base_part,
					  const SiftCompactLineageView *lin, bool base_dict_ref,
					  const SiftPreaggIndexSpec *spec, const SiftPart **src_parts, const uint64 *src_nrows,
					  int n, const SiftTransformPreaggCorrs *corrs,
					  const SiftPreaggCorrFilter *corr_filters, int ncorr_filters,
					  SiftDerivedRecord *out, SiftDerivedBuild *build, SiftSpool *runs)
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
	SiftPartBuf dictsec = {0};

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
	{
		if (base_dict_ref)
		{
			if (base == NULL || base_part == NULL || lin == NULL || bms_is_member(leaf, spec->image_leaves) ||
				(dicts[leaf] = sift_preagg_index_dictionary(base->rel, base_part, leaf)) == NULL)
				return false;
			for (int i = 0; i < n; i++)
			{
				bool		unmapped = false;
				uint32		ncodes = 0;

				inputs[i].codes[leaf] = sift_compact_lineage_dict_map(lin, (uint32) i, (uint16) leaf, &unmapped, &ncodes);
				if (unmapped)
					return false;
			}
		}
		else if (!union_dictionary(index, leaf, inputs, n, bms_is_member(leaf, spec->image_leaves), &dicts[leaf]))
			return false;
	}
	sec[0].data = sift_preagg_merge_parts(parts, n, mode, &dictionaries, &sec[0].len);
	if (sec[0].data == NULL)
		return false;
	in.ngranules = ((const SiftPreaggSecHdr *) sec[0].data)->ngranules;
	if (ncorr_filters > 0 && corrs != NULL)
	{
		void	   *corr_pa = NULL;
		uint64		corr_len = 0;

		if (!sift_preagg_apply_corrections(index, spec, sec[0].data, sec[0].len, dictionaries.base, ncols,
										   in.ngranules, false, corrs, corr_filters, ncorr_filters,
										   &corr_pa, &corr_len))
			return false;
		sec[0].data = corr_pa;
		sec[0].len = corr_len;
	}
	if (base_dict_ref)
		out->link.flags |= SIFT_DERIVED_BASE_DICT_REF;
	else
	{
		dictsec = sift_dicts_section(dictionaries.base, ncols, 0, NULL);
		if (dictsec.len > 0)
		{
			sec[1] = (SiftSecInput) {.tag = SEC_DICTS,.data = dictsec.data,.len = dictsec.len};
			in.nsections = lengthof(sec);
		}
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

static bool
merge_opened_parts(Relation index, const SiftPreaggIndexSpec *spec, const SiftPart **src_parts, const uint64 *src_nrows,
				   int n, SiftDerivedRecord *out, SiftDerivedBuild *build, SiftSpool *runs)
{
	return merge_opened_parts_ex(index, NULL, NULL, NULL, false, spec, src_parts, src_nrows,
								 n, NULL, NULL, 0, out, build, runs);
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
	uint64		src_gen;
	uint32		src_idx, src_gran, out_gran, slot_off, span;
	bool		needs_rewrite, needs_corr, apply_dv, apply_cd;
} GranRun;

static bool
rewrite_granule_run(Relation index, const SiftDerivedBase *base, const SiftPreaggIndexSpec *spec,
					const SiftPartDesc *desc, const SiftPart *base_part, const SiftGranuleDesc *dir,
					const SiftCompactLineageView *lin, const SiftDerivedLedger *previous,
					const SiftTransformPreaggCorrs *corrs, const GranRun *run, SiftDerivedBuild *build)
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
	SiftSecInput sec[3] = {{.tag = dlp != NULL ? SEC_DERIVED_LIST : SEC_PREAGG}};
	SiftPartIn	in = {.part_id = SIFT_DERIVED_PART_ID, .level = desc->level, .ncols = ncols,
		.ngranules = run->span, .granule_rows = base_part->hdr.granule_rows, .sections = sec,
		.nsections = 1, .inline_extent_cap = -1};
	SiftDerivedRecord out = run->rec;
	uint64		pa_len = 0, rows = 0;
	void	   *pa;
	bool		deps_refs = false;
	bool		wrote_deps = false;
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
	if (run->needs_corr)
	{
		SiftPreaggCorrFilter flt = {
			.src_gen = run->src_gen, .gran_lo = run->src_gran, .gran_hi = run->src_gran + run->span,
			.out_base = 0, .apply_dv = run->apply_dv, .apply_cd = run->apply_cd
		};
		void	   *corr_pa = NULL;
		uint64		corr_len = 0;

		if (dlp != NULL || !sift_preagg_apply_corrections(index, spec, pa, pa_len, dicts.base, ncols,
														  run->span, true, corrs, &flt, 1, &corr_pa, &corr_len))
			goto cleanup;
		pa = corr_pa;
		pa_len = corr_len;
	}
	if (dlp != NULL)
	{
		SiftDerivedListHdr hdr = dlp->hdr;

		hdr.flags &= ~(SIFT_DERIVED_LIST_REFS | SIFT_DERIVED_LIST_DEPS);
		sift_derived_apply_lookup_cert(previous, &run->rec, &hdr.entity_stamp, &hdr.lookup_stamp);
		if (!sift_derived_list_assemble(hdr, dlp->where, derived_dicts, pa, pa_len, &sec[0]))
			goto cleanup;
		if (dlp->deps_v2_slots != NULL)
		{
			uint64		dlen = 0;
			void	   *ddata = sift_deps_sec_slice(dlp, run->slot_off, run->span, &dlen, &deps_refs);

			if (ddata != NULL && dlen > 0)
			{
				sec[in.nsections++] = (SiftSecInput) {.tag = SEC_LOOKUP_DEPS, .data = ddata, .len = dlen};
				wrote_deps = true;
			}
		}
	}
	else
		sec[0] = (SiftSecInput) {.tag = SEC_PREAGG, .data = pa, .len = pa_len};
	if (!base_ref && sift_part_section(sp, SEC_DICTS) != NULL)
	{
		uint64		dlen = 0;
		void	   *ddata = sift_part_read_section(index, sp, SEC_DICTS, &dlen);

		if (ddata != NULL && dlen > 0)
			sec[in.nsections++] = (SiftSecInput) {.tag = SEC_DICTS, .data = ddata, .len = dlen};
	}
	out.link.src_gen = desc->part_gen;
	out.link.src_dv_gen = 0;
	out.link.src_ndead = 0;
	out.link.flags &= ~(SIFT_DERIVED_RETAINED | SIFT_DERIVED_LOOKUP_REFS | SIFT_DERIVED_LOOKUP_STAMPS |
						SIFT_DERIVED_BATCH_CD | SIFT_DERIVED_PAYLOAD_SLICE | SIFT_DERIVED_GRANULE_PAYLOAD);
	out.link.flags |= SIFT_DERIVED_BATCH_DV | (deps_refs ? SIFT_DERIVED_LOOKUP_REFS : 0);
	out.granule = run->out_gran;
	out.payload_slice = 0;
	in.part_gen = out.link.derived_gen = sift_manifest_new_gen(index, 1);
	in.compress_sections = true;
	out.part = sift_part_write(index, &in);
	if (wrote_deps)
		sift_lookup_deps_note_written(index, false);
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
						 const SiftTransformPreaggCorrs *corrs,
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
				SiftDerivedRangeIter it;

				sift_derived_range_iter_init(&it, previous, lin->sources[i].src_gen);
				while (sift_derived_range_iter_next(&it))
					sg += it.range.len;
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
		SiftDerivedPayloadRange range;
		uint32		rel_off, phys_off, max_sub, span = 1;
		bool		needs_remap = false, needs_dv_strip, is_subrange, needs_rewrite;

		if (r == NULL)
			return false;
		range = sift_derived_payload_range(r);
		if (range.len == 0 || !sift_derived_range_contains(range, sg))
			return false;
		rel_off = sg - range.logical_start;
		phys_off = sift_derived_range_slot(range, sg);
		max_sub = Min(range.len - rel_off, ng - g);
		while (span < max_sub && gmap[g + span].src_idx == si && gmap[g + span].src_granule == sg + span)
			span++;
		if ((r->link.src_dv_gen != src->dv_gen || r->link.src_ndead != src->ndead) && dv_ok[si] == 0)
			dv_ok[si] = sift_preagg_dv_source_aligned(index, previous, src) ? 1 : -1;
		bool		needs_corr = false, apply_dv = false, apply_cd = false;

		if (!sift_preagg_cd_folded_matches(index, r, src, src_gran_base[si], sg, span, folded_gs, relevant_fold, dv_ok[si] > 0))
		{
			const bool	dv_miss = (r->link.src_dv_gen != src->dv_gen || r->link.src_ndead != src->ndead) && dv_ok[si] <= 0;
			const bool	cd_miss = relevant_fold && !sift_preagg_cd_folded_matches(index, r, src, src_gran_base[si], sg, span, folded_gs, relevant_fold, true);

			if (corrs == NULL || !corrs->complete ||
				(r->link.flags & (SIFT_DERIVED_SRC_PATCHED | SIFT_DERIVED_UNSETTLED_DV)) != 0 ||
				(dv_miss && (r->link.src_dv_gen != 0 || r->link.src_ndead != 0)) ||
				(cd_miss && (r->link.flags & SIFT_DERIVED_BATCH_CD) != 0) ||
				(!dv_miss && !cd_miss))
				return false;
			needs_corr = true;
			apply_dv = dv_miss;
			apply_cd = cd_miss;
		}
		if (!sift_preagg_index_source_current(index, NULL, r, previous->verdict))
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
		is_subrange = rel_off != 0 || span != range.len;
		needs_dv_strip = r->link.src_dv_gen != 0 || r->link.src_ndead != 0 || (r->link.flags & SIFT_DERIVED_BATCH_CD) != 0;
		if (is_subrange && (r->link.flags & SIFT_DERIVED_GRANULE_PAYLOAD))
			return false;
		needs_rewrite = needs_remap || needs_dv_strip || is_subrange || needs_corr ||
			(sift_derived_is_slice(r) &&
			 (g < range.physical_start || (uint64) (g - range.physical_start) + r->part.ngranules > ng));
		any_rewrite |= needs_rewrite;
		runs[nruns++] = (GranRun) {.rec = *r, .src_gen = src->src_gen, .src_idx = si, .src_gran = sg,
			.out_gran = g, .slot_off = phys_off, .span = span, .needs_rewrite = needs_rewrite,
			.needs_corr = needs_corr, .apply_dv = apply_dv, .apply_cd = apply_cd};
		g += span;
	}
	if (any_rewrite)
		dir = sift_part_granule_dir(base->rel, base_part);
	for (int i = 0; i < nruns; i++)
	{
		if (runs[i].needs_rewrite)
		{
			if (!rewrite_granule_run(index, base, spec, desc, base_part, dir, lin, previous, corrs, &runs[i], build))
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
			sift_derived_append_carried(build, &r);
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
	const bool	f24 = (sift_col_meta_read(base->rel).common.compat_flags & SIFT_F24_LOGICAL_LINEAGE) != 0;
	SiftTransformPreaggCorrs corrs = {0};
	bool		have_corrs = f24 && sift_transform_read_preagg_corrs(base->rel, part, previous, &corrs);
	bool		ok = false;

	if (by_granule)
	{
		ok = relink_granules(index, base, spec, desc, part, &lin, folded_gs, relevant_fold,
							 have_corrs ? &corrs : NULL, previous, build);
		if (ok && have_corrs && corrs.max_seq > build->ledger.corr_ack_seq)
			build->ledger.corr_ack_seq = corrs.max_seq;
		sift_transform_preagg_corrs_free(&corrs);
		return ok;
	}
	if (spec->lookup.decl != NULL)
	{
		ok = merge_lookup_parts(index, base, spec, desc, part, &lin, folded_gs, relevant_fold, previous, build);
		if (ok && have_corrs && corrs.max_seq > build->ledger.corr_ack_seq)
			build->ledger.corr_ack_seq = corrs.max_seq;
		sift_transform_preagg_corrs_free(&corrs);
		return ok;
	}
	if (!(lin.hdr.flags & SIFT_CLNG_WHOLE_PARTS) || lin.hdr.out_nrows != desc->nrows)
	{
		sift_transform_preagg_corrs_free(&corrs);
		return false;
	}
	n = (int) lin.hdr.nsources;
	members = palloc_array(const SiftDerivedRecord *, n);
	src_parts = palloc_array(const SiftPart *, n);
	src_nrows = palloc_array(uint64, n);
	SiftPreaggCorrFilter *filters = palloc0_array(SiftPreaggCorrFilter, Max(n, 1));
	bool		any_corr = false, all_base_ref = true, any_base_ref = false;
	bool		all_global_members = (spec->granularity == SIFT_PREAGG_GLOBAL);

	for (int i = 0, slot_base = 0; i < n; i++)
	{
		const SiftCompactLineageSrc *s = &lin.sources[i];

		members[i] = sift_derived_record(previous, s->src_gen);
		if (members[i] == NULL || (members[i]->link.flags & SIFT_DERIVED_HAS_WHERE_EXC))
		{
			sift_transform_preagg_corrs_free(&corrs);
			return false;
		}
		if (!sift_preagg_cd_folded_matches(index, members[i], s, (uint32) slot_base, 0, s->ngranules, folded_gs, relevant_fold, false))
		{
			const bool	dv_miss = (members[i]->link.src_dv_gen != s->dv_gen || members[i]->link.src_ndead != s->ndead);
			const bool	cd_miss = relevant_fold && !sift_preagg_cd_folded_matches(index, members[i], s, (uint32) slot_base, 0, s->ngranules, folded_gs, relevant_fold, true);

			if (!have_corrs || !corrs.complete ||
				(members[i]->link.flags & (SIFT_DERIVED_SRC_PATCHED | SIFT_DERIVED_UNSETTLED_DV)) != 0 ||
				(dv_miss && (members[i]->link.src_dv_gen != 0 || members[i]->link.src_ndead != 0)) ||
				(cd_miss && (members[i]->link.flags & SIFT_DERIVED_BATCH_CD) != 0) ||
				(!dv_miss && !cd_miss))
			{
				sift_transform_preagg_corrs_free(&corrs);
				return false;
			}
			filters[i] = (SiftPreaggCorrFilter) {.src_gen = s->src_gen, .apply_dv = dv_miss, .apply_cd = cd_miss};
			any_corr = true;
		}
		all_base_ref &= (members[i]->link.flags & SIFT_DERIVED_BASE_DICT_REF) != 0;
		any_base_ref |= (members[i]->link.flags & SIFT_DERIVED_BASE_DICT_REF) != 0;
		all_global_members &= (members[i]->link.flags & SIFT_DERIVED_GLOBAL_MEMBER) != 0;
		slot_base += (int) s->ngranules;
		src_parts[i] = sift_part_open_desc(index, &members[i]->part, SIFT_DERIVED_PART_ID);
		src_nrows[i] = s->live_rows != 0 || s->ndead != 0 ? s->live_rows : members[i]->part.nrows;
		rows += src_nrows[i];
	}
	if (rows != desc->nrows || (any_base_ref && !all_base_ref) ||
		!merge_opened_parts_ex(index, base, part, &lin, all_base_ref, spec, src_parts, src_nrows, n,
							   any_corr ? &corrs : NULL, any_corr ? filters : NULL, any_corr ? n : 0,
							   &record, build, NULL))
	{
		sift_transform_preagg_corrs_free(&corrs);
		return false;
	}
	if (!any_corr && all_global_members && n > 0)
	{
		record.link.flags |= SIFT_DERIVED_GLOBAL_MEMBER;
		build->repacked_global_delta += n - 1;
	}
	if (have_corrs && corrs.max_seq > build->ledger.corr_ack_seq)
		build->ledger.corr_ack_seq = corrs.max_seq;
	sift_transform_preagg_corrs_free(&corrs);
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

				if (sec && (sec->flags & (SIFT_SEC_FLAG_COMPRESSED | SIFT_SEC_FLAG_BLOCKED)))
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
	if (sift_meta_resolve_minor(index) >= SIFT_F2_FMT_2_4)
	{
		SiftDerivedRecord *leaves = palloc_array(SiftDerivedRecord, current->n);
		int			nleaves = 0;

		for (int i = 0; i < current->n; i++)
		{
			const SiftDerivedRecord *r = sift_derived_get(current, i, &item);

			if (!sift_derived_is_synthetic_gen(r->link.src_gen) && mergeable(r))
				leaves[nleaves++] = *r;
		}
		if (nleaves > 1)
		{
			SiftContribTreeOut tree = {0};

			if (sift_preagg_contrib_tree_build(index, spec, previous, build, leaves, nleaves, &tree))
			{
				SiftSpool  *updated = current->output != NULL ? sift_spool_budget(build->budget / 16) : NULL;

				for (int i = 0; i < current->n; i++)
				{
					SiftDerivedRecord *r = sift_derived_get(current, i, &item);

					r->link.flags &= ~SIFT_DERIVED_GLOBAL_MEMBER;
					if (!sift_derived_is_synthetic_gen(r->link.src_gen) && mergeable(r))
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
				for (int i = 0; i < tree.nnodes; i++)
				{
					if (tree.carried[i])
						sift_derived_append_carried(build, &tree.nodes[i]);
					else
						sift_derived_append(build, &tree.nodes[i]);
				}
				if (updated != NULL)
					sift_spool_rewind(updated);
				pfree(leaves);
				return;
			}
		}
		pfree(leaves);
	}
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
	incremental = prior != NULL && retained + build->repacked_global_delta == old_members;
	if (incremental && added == 0 && (st == NULL || st->ndeltas == 0))
		record = *prior;
	else if (retained + added > 0)
	{
		const SiftPart *adjusted = NULL;
		SiftPartDesc desc = {0};

		if (!incremental && prior != NULL && previous != NULL && retained > old_members - retained &&
			(spec->stream_caps.summary_flags & SIFT_PSTREAM_MERGE_ONLY) == 0 &&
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
		{
			sift_stat_add(SIFT_STAT_GLOBAL_ROLLUP_INPUTS, n);
			SIFT_PREAGG_STAT_ADD(contrib_children_merged, n);
		}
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
