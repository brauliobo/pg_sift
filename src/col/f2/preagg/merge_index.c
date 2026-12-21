/* check-memory: allow-allocs dictionary merge arrays are bounded by the aggregate byte cap */
#include "postgres.h"
#include "core/bounds.h"
#include "miscadmin.h"

#include "agg/stats.h"
#include "col/f2/compact/corr_row.h"
#include "col/f2/compact/hybrid.h"
#include "col/f2/compact/lineage.h"
#include "col/f2/compact/transform_log.h"
#include "col/f2/lookup/build.h"
#include "col/f2/lookup/cache.h"
#include "col/f2/lookup/deps.h"
#include "col/f2/lookup/route.h"
#include "col/f2/part/format.h"
#include "col/f2/preagg/am.h"
#include "col/f2/preagg/cd_stamp.h"
#include "col/f2/preagg/delta.h"
#include "col/f2/preagg/image.h"
#include "col/f2/preagg/index_range.h"
#include "col/f2/preagg/merge_lookup.h"
#include "col/f2/preagg/merge_runs.h"
#include "col/f2/preagg/stats_test.h"
#include "col/granule/int.h"
#include "core/memtrack.h"
#include "core/page_io.h"
#include "core/spool.h"
#include "col/f2/derived/ledger_dir.h"

#ifdef SIFT_TESTING
int			sift_test_fail_relink_rewrite = 0;
#endif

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
	const SiftPart **parts = palloc_array(const SiftPart *, n);
	const uint32 **codes = palloc0_array(const uint32 *, n);

	for (int p = 0; p < n; p++) parts[p] = inputs[p].part;
	if (!sift_preagg_union_part_dicts(index, leaf, parts, n, image, out, codes)) return false;
	if (*out != NULL)
		for (int p = 0; p < n; p++) inputs[p].codes[leaf] = codes[p];
	return true;
}

static bool
extend_dicts_with_corrs(Relation index, const SiftPreaggIndexSpec *spec,
						PreaggMergeInput *inputs, int n, SiftDictEnc **dicts,
						const SiftTransformPreaggCorrs *corrs)
{
	const int	ncols = spec->plan.ncols;
	Bitmapset  *grown = NULL;
	SiftPreaggImage *images = NULL;
	const SiftDictEnc **new_dicts = NULL;

	if (corrs == NULL || corrs->ncorrs == 0)
		return true;
	for (uint32 ci = 0; ci < corrs->ncorrs; ci++)
	{
		const SiftTransformCorrection *c = &corrs->corrs[ci];
		SiftCorrRowHdr hdr;
		const SiftCorrVal *vals;
		const char *strs;

		if (c->payload_len < sizeof(hdr) || (uint64) c->payload_off + c->payload_len > corrs->payload_bytes)
			continue;
		memcpy(&hdr, corrs->payload + c->payload_off, sizeof(hdr));
		if (sizeof(hdr) + (uint64) hdr.nvals * sizeof(SiftCorrVal) + hdr.str_bytes != c->payload_len)
			continue;
		vals = (const SiftCorrVal *) (corrs->payload + c->payload_off + sizeof(hdr));
		strs = (const char *) (corrs->payload + c->payload_off + sizeof(hdr) + (uint64) hdr.nvals * sizeof(SiftCorrVal));
		for (uint32 vi = 0; vi < hdr.nvals; vi++)
		{
			const SiftCorrVal *v = &vals[vi];
			const int	leaf = v->leaf;
			uint32		code = 0;

			if ((v->isnull & SIFT_CORR_VAL_NULL) || leaf < 0 || leaf >= ncols ||
				!bms_is_member(leaf, spec->dict_leaves) || dicts[leaf] == NULL ||
				v->val < 0 || (uint64) v->val + v->str_len > hdr.str_bytes)
				continue;
			code = sift_dict_find(dicts[leaf], strs + v->val, v->str_len);
			if (code != PG_UINT32_MAX)
				continue;
			if (images == NULL)
			{
				new_dicts = palloc0_array(const SiftDictEnc *, ncols);
				images = sift_preagg_images_begin(spec->dict_leaves, ncols, new_dicts);
			}
			if (!bms_is_member(leaf, grown))
			{
				if (!sift_preagg_image_add_dict(images, leaf, dicts[leaf], NULL))
					return false;
				grown = bms_add_member(grown, leaf);
			}
			if (!sift_preagg_image_intern(images, leaf, strs + v->val, v->str_len, &code))
				return false;
		}
	}
	if (images == NULL)
		return true;
	if (!sift_preagg_images_finish(images, grown, new_dicts))
		return false;
	for (int leaf = -1; (leaf = bms_next_member(grown, leaf)) >= 0;)
	{
		const SiftDictEnc *old_d = dicts[leaf];
		const SiftDictEnc *new_d = new_dicts[leaf];
		uint32	   *remap = palloc_array(uint32, Max(old_d->n, 1));

		for (uint32 k = 0; k < old_d->n; k++)
		{
			uint32	nc = sift_dict_find(new_d, old_d->p[k], old_d->len[k]);

			if (nc == PG_UINT32_MAX)
				return false;
			remap[k] = nc;
		}
		for (int i = 0; i < n; i++)
		{
			if (inputs[i].codes[leaf] == NULL)
				inputs[i].codes[leaf] = remap;
			else
			{
				const SiftDictEnc *sd = sift_preagg_index_dictionary(index, inputs[i].part, leaf);
				uint32	   *composed;

				if (sd == NULL)
					return false;
				composed = palloc_array(uint32, Max(sd->n, 1));
				for (uint32 k = 0; k < sd->n; k++)
					composed[k] = remap[inputs[i].codes[leaf][k]];
				inputs[i].codes[leaf] = composed;
			}
		}
		dicts[leaf] = (SiftDictEnc *) new_d;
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
	if (!base_dict_ref && ncorr_filters > 0 && corrs != NULL &&
		!extend_dicts_with_corrs(index, spec, inputs, n, dicts, corrs))
		return false;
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

static inline bool
mergeable(const SiftDerivedRecord *r)
{
	return sift_preagg_record_mergeable(r);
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
open_list_merge_payload(Relation index, const SiftCompactLineageView *lin, uint32 si,
						const SiftDerivedRecord *r, SiftDerivedBuild *build,
						SiftMergeLookupSources *srcs, bool *all_base_ref, bool *any_base_ref)
{
	const SiftDerivedPayloadRange range = sift_derived_payload_range(r);
	const int	p = srcs->n;

	if (r->link.flags & (SIFT_DERIVED_HAS_WHERE_EXC | SIFT_DERIVED_GRANULE_PAYLOAD))
		return false;
	*all_base_ref &= (r->link.flags & SIFT_DERIVED_BASE_DICT_REF) != 0;
	*any_base_ref |= (r->link.flags & SIFT_DERIVED_BASE_DICT_REF) != 0;
	srcs->recs[p] = r;
	srcs->lineage[p] = si;
	srcs->parts[p] = sift_part_open_desc(index, &r->part, SIFT_DERIVED_PART_ID);
	srcs->dlps[p] = sift_derived_list_open(index, srcs->parts[p]);
	srcs->n++;
	return srcs->dlps[p] != NULL && srcs->dlps[p]->preagg != NULL &&
		range.physical_start + range.len <= srcs->dlps[p]->preagg->hdr.ngranules &&
		sift_derived_list_matches_view(srcs->dlps[p], build->lookup_view) &&
		(p == 0 || lookup_headers_match(srcs->dlps[0], srcs->dlps[p]));
}

static bool
open_list_merge_sources(Relation index, const SiftCompactLineageView *lin, const SiftCompactLineageGran *lgmap,
						uint32 ng, const SiftGranuleStateSec *folded_gs, uint64 att_bloom, bool relevant_fold,
						const SiftDerivedLedger *previous, SiftDerivedBuild *build,
						SiftMergeLookupSources *srcs, SiftMergeLookupState *gstate,
						bool *all_base_ref, bool *any_base_ref)
{
	uint32	   *src_gran_base = palloc_array(uint32, Max(lin->hdr.nsources, 1));
	bool		any_clean = false;

	sift_phase_visit(sift_resource_id(col_preagg_compact_merge, open_list_merge_sources_visits, count));
	if (build->lookup_view == NULL || build->lookup_view->snapshot == NULL)
		return false;
	for (uint32 i = 0, at = 0; i < lin->hdr.nsources; at += lin->sources[i++].ngranules)
		src_gran_base[i] = at;
	srcs->recs = palloc_array(const SiftDerivedRecord *, ng);
	srcs->lineage = palloc_array(uint32, ng);
	srcs->parts = palloc_array(SiftPart *, ng);
	srcs->dlps = palloc0_array(SiftDerivedListPart *, ng);
	srcs->gmap = palloc_array(SiftCompactLineageGran, ng);
	for (uint32 g = 0; g < ng; g++)
	{
		const uint32 si = lgmap[g].src_idx, sg = lgmap[g].src_granule;
		const SiftCompactLineageSrc *src = &lin->sources[si];
		const int	last = srcs->n - 1;
		const SiftDerivedRecord *r;
		bool		dv_miss;

		if (!(lgmap[g].flags & SIFT_CLNG_GRAN_EXACT))
		{
			gstate[g] = SIFT_MLU_DIRTY;
			continue;
		}
		if (last < 0 || srcs->lineage[last] != si ||
			!sift_derived_range_contains(sift_derived_payload_range(srcs->recs[last]), sg))
		{
			r = sift_derived_granule_record(previous, src->src_gen, sg);
			if (r == NULL || !sift_derived_range_contains(sift_derived_payload_range(r), sg) ||
				!open_list_merge_payload(index, lin, si, r, build, srcs, all_base_ref, any_base_ref))
				return false;
		}
		r = srcs->recs[srcs->n - 1];
		dv_miss = r->link.src_dv_gen != src->dv_gen || r->link.src_ndead != src->ndead;
		if (!sift_merge_gran_clean(index, r, src, lgmap, g, src_gran_base[si], sg,
								   folded_gs, att_bloom, relevant_fold, dv_miss))
		{
			gstate[g] = SIFT_MLU_DIRTY;
			continue;
		}
		srcs->gmap[g] = (SiftCompactLineageGran) {.src_idx = (uint32) (srcs->n - 1), .src_granule = sg, .flags = lgmap[g].flags};
		gstate[g] = SIFT_MLU_CLEAN;
		any_clean = true;
	}
	return any_clean;
}

static bool
merge_lookup_parts(Relation heap, Relation index, const SiftDerivedBase *base, const SiftPreaggIndexSpec *spec,
				   const SiftDerivedSourcePart *src, const SiftPart *base_part, const SiftCompactLineageView *lin,
				   const SiftGranuleStateSec *folded_gs, bool relevant_fold,
				   const SiftDerivedLedger *previous, SiftDerivedBuild *build)
{
	sift_phase_visit(sift_resource_id(col_preagg_compact_merge, merge_lookup_parts_visits, count));
	const SiftPartDesc *desc = &src->part;
	const uint32 ng = desc->ngranules;
	SiftCompactLineageGran *gmap;
	SiftMergeLookupSources srcs = {0};
	SiftMergeLookupState *gstate;
	SiftMergeLookupPlan lplan;
	bool		all_base_ref = true, any_base_ref = false, ok = false;

	gmap = sift_merge_lineage_gmap(lin, previous, ng);
	if (gmap == NULL)
		return false;
	gstate = palloc_array(SiftMergeLookupState, ng);
	sift_merge_lookup_plan_begin(&lplan, index, spec, previous, build);
	if (!open_list_merge_sources(index, lin, gmap, ng, folded_gs, spec->att_bloom, relevant_fold, previous, build,
								 &srcs, gstate, &all_base_ref, &any_base_ref))
		goto cleanup;
	if (any_base_ref && !all_base_ref)
		goto cleanup;
	for (uint32 g = 0; g < ng; g++)
	{
		const SiftDerivedRecord *r;

		if (gstate[g] == SIFT_MLU_DIRTY)
			continue;
		r = srcs.recs[srcs.gmap[g].src_idx];
		gstate[g] = sift_merge_lookup_check_slot(&lplan, r, sift_derived_payload_slot(r, srcs.gmap[g].src_granule));
		if (gstate[g] == SIFT_MLU_UNUSABLE)
			goto cleanup;
	}
	ok = sift_merge_lookup_part_build(heap, index, base, spec, src, base_part, lin, &srcs, gstate, all_base_ref, build);
cleanup:
	sift_merge_lookup_plan_end(&lplan);
	for (int p = 0; p < srcs.n; p++)
		if (srcs.dlps[p] != NULL)
			sift_derived_list_close(srcs.dlps[p]);
	return ok;
}

static bool
rewrite_granule_run(Relation index, const SiftDerivedBase *base, const SiftPreaggIndexSpec *spec,
					const SiftPartDesc *desc, const SiftPart *base_part, const SiftGranuleDesc *dir,
					const SiftCompactLineageView *lin, const SiftDerivedLedger *previous,
					const SiftTransformPreaggCorrs *corrs, const SiftMergeGranRun *run, SiftDerivedBuild *build,
					SiftUncommittedGuard *guard, SiftDerivedRecord *out_rec)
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
	SiftLookupDepsWriter *dw = NULL;
	bool		deps_refs = false;
	uint64		pa_len = 0, rows = 0;
	void	   *pa;
	bool		ok = false;

	if (pp == NULL || (uint64) run->slot_off + run->span > pp->hdr.ngranules)
		goto cleanup;
#ifdef SIFT_TESTING
	if (sift_test_fail_relink_rewrite > 0 && run->out_gran + 1 >= (uint32) sift_test_fail_relink_rewrite)
		goto cleanup;
#endif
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
			.out_base = 0, .apply_dv = run->apply_dv, .apply_cd = run->apply_cd,
			.reject_dv = run->apply_dv && (run->rec.link.flags & SIFT_DERIVED_BATCH_CD) != 0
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
		SiftSecInput deps_sec = {0};
		SiftDerivedListCache *cache = run->route_changed ?
			sift_derived_list_view_cache(&spec->lookup, spec->plan.ncols, build->lookup_view) : NULL;
		const uint32 spec_sig = sift_lookup_spec_sig(hdr.lk_attr_attnum, hdr.lk_key_attnum[0], hdr.lk_key_attnum[1]);

		if (run->route_changed && cache == NULL)
			goto cleanup;
		hdr.flags &= ~(SIFT_DERIVED_LIST_REFS | SIFT_DERIVED_LIST_DEPS);
		if (build->lookup_view != NULL)
		{
			hdr.entity_stamp = build->lookup_view->stamps.stamp[0];
			hdr.lookup_stamp = build->lookup_view->stamps.stamp[1];
		}
		else
			sift_derived_apply_lookup_cert(previous, &run->rec, &hdr.entity_stamp, &hdr.lookup_stamp);
		if (!sift_derived_list_assemble(hdr, dlp->where, derived_dicts, pa, pa_len, &sec[0]))
			goto cleanup;
		SiftRdepBuilder rdep;
		sift_rdep_builder_init(&rdep, CurrentMemoryContext, Min(UINT64_C(8) << 20, build->budget / 4) * 2);
		dw = sift_deps_writer_begin(run->span, &hdr, build->budget);
		for (uint32 k = 0; k < run->span; k++)
		{
			sift_deps_writer_copy_slot(dw, k, dlp, run->slot_off + k, cache, spec_sig, &rdep, run->route_changed);
			if (cache != NULL) MemoryContextReset(cache->scratch_cx);
		}
		sift_deps_writer_finish(dw, run->span, &rdep, &deps_sec, &deps_refs);
		sift_rdep_builder_free(&rdep);
		if (deps_sec.data != NULL || deps_sec.fill != NULL)
		{
			Assert(in.nsections < lengthof(sec));
			sec[in.nsections++] = deps_sec;
		}
	}
	else
		sec[0] = (SiftSecInput) {.tag = SEC_PREAGG, .data = pa, .len = pa_len};
	if (!base_ref && sift_part_section(sp, SEC_DICTS) != NULL)
	{
		uint64		dlen = 0;
		void	   *ddata = sift_part_read_section(index, sp, SEC_DICTS, &dlen);

		if (ddata != NULL && dlen > 0)
		{
			Assert(in.nsections < lengthof(sec));
			sec[in.nsections++] = (SiftSecInput) {.tag = SEC_DICTS, .data = ddata, .len = dlen};
		}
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
	if (dw != NULL)
		sift_lookup_deps_note_written(index, sift_deps_writer_has_rdep(dw));
	sift_uncommitted_guard_track_part(guard, &out.part, SIFT_DERIVED_PART_ID);
	*out_rec = out;
	ok = true;
cleanup:
	if (dw != NULL) sift_deps_writer_close(dw);
	if (dlp != NULL) sift_derived_list_close(dlp);
	return ok;
}

static void
fallback_corr_run(Relation heap, Relation index, const SiftDerivedBase *base, const SiftPreaggIndexSpec *spec,
				  const SiftDerivedSourcePart *src_part, const SiftPart *base_part, const SiftGranuleDesc *dir,
				  const SiftCompactLineageView *lin, const SiftCompactLineageGran *gmap,
				  const SiftGranuleStateSec *folded_gs, bool relevant_fold,
				  const SiftDerivedLedger *previous, const SiftMergeGranRun *run, SiftDerivedBuild *build)
{
	const uint32 si = gmap[run->out_gran].src_idx;
	const uint32 sg = gmap[run->out_gran].src_granule;
	const SiftCompactLineageSrc *src = &lin->sources[si];
	uint32		src_base = 0;

	if (run->span <= 1 || (!relevant_fold && !run->apply_dv))
	{
		sift_preagg_build_range(heap, index, base, src_part, spec,
								run->out_gran, run->out_gran + run->span, build, NULL);
		return;
	}
	for (uint32 s = 0; s < si; s++)
		src_base += lin->sources[s].ngranules;
	for (uint32 k = 0; k < run->span; )
	{
		const uint32 sg_idx = src_base + sg + k;
		const bool	clean =
			(!run->apply_dv ||
			 (run->rec.link.src_dv_gen == 0 && run->rec.link.src_ndead == 0 &&
			  (gmap[run->out_gran + k].flags & SIFT_CLNG_GRAN_DV_EXCISED) == 0 &&
			  (folded_gs == NULL || sg_idx >= folded_gs->hdr.count ||
			   (folded_gs->entries[sg_idx].flags & SIFT_GSTATE_HAS_DV) == 0))) &&
			sift_preagg_cd_folded_matches(index, &run->rec, src, src_base, sg + k, 1, folded_gs, spec->att_bloom, relevant_fold, true);
		uint32		len = 1;
		SiftMergeGranRun sub = *run;
		SiftDerivedRecord sub_rec;

		while (k + len < run->span)
		{
			const uint32 n_idx = src_base + sg + k + len;
			const bool	next_clean =
				(!run->apply_dv ||
				 (run->rec.link.src_dv_gen == 0 && run->rec.link.src_ndead == 0 &&
				  (gmap[run->out_gran + k + len].flags & SIFT_CLNG_GRAN_DV_EXCISED) == 0 &&
				  (folded_gs == NULL || n_idx >= folded_gs->hdr.count ||
				   (folded_gs->entries[n_idx].flags & SIFT_GSTATE_HAS_DV) == 0))) &&
				sift_preagg_cd_folded_matches(index, &run->rec, src, src_base, sg + k + len, 1, folded_gs, spec->att_bloom, relevant_fold, true);

			if (next_clean != clean)
				break;
			len++;
		}
		sub.out_gran = run->out_gran + k;
		sub.slot_off = run->slot_off + k;
		sub.span = len;
		sub.needs_corr = false;
		sub.apply_dv = false;
		sub.apply_cd = false;
		if (clean &&
			rewrite_granule_run(index, base, spec, &src_part->part, base_part, dir, lin, previous, NULL,
								&sub, build, &build->guard, &sub_rec))
			sift_derived_append(build, &sub_rec);
		else
			sift_preagg_build_range(heap, index, base, src_part, spec,
									sub.out_gran, sub.out_gran + len, build, NULL);
		k += len;
	}
}

static bool
relink_granules(Relation heap, Relation index, const SiftDerivedBase *base, const SiftPreaggIndexSpec *spec,
				const SiftDerivedSourcePart *src_part, const SiftPart *base_part, const SiftCompactLineageView *lin,
				const SiftGranuleStateSec *folded_gs, bool relevant_fold,
				const SiftTransformPreaggCorrs *corrs,
				const SiftDerivedLedger *previous, SiftDerivedBuild *build)
{
	sift_phase_visit(sift_resource_id(col_derived_lineage, relink_granules_visits, count));
	const SiftPartDesc *desc = &src_part->part;
	const uint32 ng = desc->ngranules, ns = lin->hdr.nsources;
	SiftCompactLineageGran *gmap;
	SiftMergeGranRun *runs;
	int			nruns = 0;
	const SiftGranuleDesc *dir = NULL;
	bool		any_rewrite = false;
	SiftMergeLookupPlan lplan = {0};
	bool		ok = false;

	gmap = sift_merge_lineage_gmap(lin, previous, ng);
	if (gmap == NULL)
		return false;
	if (spec->lookup.decl != NULL)
		sift_merge_lookup_plan_begin(&lplan, index, spec, previous, build);

	/* Validate every contiguous run before appending to the forward-only ledger. */
	runs = palloc_array(SiftMergeGranRun, ng);
	nruns = sift_merge_build_gran_runs(index, spec, lin, gmap, ng, ns, folded_gs, relevant_fold,
									   corrs, previous, &lplan, runs, &any_rewrite);
	if (nruns < 0)
		goto cleanup;
	sift_merge_lookup_plan_end(&lplan);
	if (any_rewrite)
	{
		SiftUncommittedGuard stage_guard;
		volatile bool stage_ok = true;

		dir = sift_part_granule_dir(base->rel, base_part);
		sift_uncommitted_guard_init(&stage_guard, index);
		PG_TRY();
		{
			for (int i = 0; i < nruns; i++)
				if (!runs[i].dirty && runs[i].needs_rewrite &&
					!rewrite_granule_run(index, base, spec, desc, base_part, dir, lin, previous, corrs,
										 &runs[i], build, &stage_guard, &runs[i].out_rec))
				{
					if (!runs[i].needs_corr) { stage_ok = false; break; }
					runs[i].dirty = true;
				}
			if (stage_ok)
				sift_uncommitted_guard_transfer(&build->guard, &stage_guard);
		}
		PG_CATCH(); { sift_uncommitted_guard_rethrow(&stage_guard, false); }
		PG_END_TRY();
		if (!stage_ok) { sift_uncommitted_guard_finish(&stage_guard, false); return false; }
	}
	for (int i = 0; i < nruns; i++)
	{
		if (runs[i].dirty)
		{
			const uint64 saved_cap = build->scan_cap;
			build->scan_cap = 0;
			if (runs[i].needs_corr)
				fallback_corr_run(heap, index, base, spec, src_part, base_part, dir, lin, gmap,
								  folded_gs, relevant_fold, previous, &runs[i], build);
			else
				sift_preagg_build_range(heap, index, base, src_part, spec,
										runs[i].out_gran, runs[i].out_gran + runs[i].span, build, NULL);
			build->scan_cap = saved_cap;
		}
		else if (runs[i].needs_rewrite)
			sift_derived_append(build, &runs[i].out_rec);
		else
		{
			SiftDerivedRecord r = runs[i].rec;
			r.link.src_gen = desc->part_gen; r.link.src_dv_gen = 0; r.link.src_ndead = 0;
			r.link.flags &= ~SIFT_DERIVED_RETAINED; r.granule = runs[i].out_gran;
			sift_derived_append_carried(build, &r);
		}
	}
	ok = true;
cleanup:
	sift_merge_lookup_plan_end(&lplan);
	return ok;
}

bool
sift_preagg_index_merge(Relation heap, Relation index, const SiftDerivedBase *base, const void *opaque,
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
		ok = relink_granules(heap, index, base, spec, src, part, &lin, folded_gs, relevant_fold,
							 have_corrs ? &corrs : NULL, previous, build);
		if (ok && have_corrs && corrs.max_seq > build->ledger.corr_ack_seq)
			build->ledger.corr_ack_seq = corrs.max_seq;
		sift_transform_preagg_corrs_free(&corrs);
		return ok;
	}
	if (spec->lookup.decl != NULL)
	{
		ok = merge_lookup_parts(heap, index, base, spec, src, part, &lin, folded_gs, relevant_fold, previous, build);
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
		if (!sift_preagg_cd_folded_matches(index, members[i], s, (uint32) slot_base, 0, s->ngranules, folded_gs, spec->att_bloom, relevant_fold, false))
		{
			const bool	dv_miss = (members[i]->link.src_dv_gen != s->dv_gen || members[i]->link.src_ndead != s->ndead);
			const bool	cd_miss = relevant_fold && !sift_preagg_cd_folded_matches(index, members[i], s, (uint32) slot_base, 0, s->ngranules, folded_gs, spec->att_bloom, relevant_fold, true);

			if (!have_corrs || !corrs.complete ||
				(members[i]->link.flags & (SIFT_DERIVED_SRC_PATCHED | SIFT_DERIVED_UNSETTLED_DV)) != 0 ||
				(dv_miss && (members[i]->link.src_dv_gen != 0 || members[i]->link.src_ndead != 0)) ||
				(cd_miss && (members[i]->link.flags & SIFT_DERIVED_BATCH_CD) != 0) ||
				(!dv_miss && !cd_miss))
			{
				sift_transform_preagg_corrs_free(&corrs);
				return false;
			}
			filters[i] = (SiftPreaggCorrFilter) {.src_gen = s->src_gen, .apply_dv = dv_miss, .apply_cd = cd_miss,
				.reject_dv = dv_miss && (members[i]->link.flags & SIFT_DERIVED_BATCH_CD) != 0};
			any_corr = true;
		}
		all_base_ref &= (members[i]->link.flags & SIFT_DERIVED_BASE_DICT_REF) != 0;
		any_base_ref |= (members[i]->link.flags & SIFT_DERIVED_BASE_DICT_REF) != 0;
		all_global_members &= (members[i]->link.flags & SIFT_DERIVED_GLOBAL_MEMBER) != 0;
		slot_base += (int) s->ngranules;
		SIFT_INVARIANT(members[i]->link.derived_gen != 0,
					   "compact merge source record must have a derived payload");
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

static bool
global_merge(Relation index, const SiftPreaggIndexSpec *spec, SiftDerivedBuild *build,
			 const SiftDerivedRecord *prior, const SiftPart *adjusted, int count, uint64 largest, SiftDerivedRecord *record)
{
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
					parts[i] = sift_preagg_read_run(index, runs, spec->plan.ncols, &rows[i]);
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

	if (spec->lookup.decl != NULL) { sift_lookup_route_finish(index, spec, previous, build); return; }
	if (spec->granularity != SIFT_PREAGG_GLOBAL || current->n == 0) return;
	if (build->partial_step)
	{
		const bool	keep_root = !build->has_missing_prev && !build->global_member_invalidated &&
			build->repacked_global_delta == 0 && (st == NULL || st->ndeltas == 0);
		SiftSpool  *sp = current->output != NULL ? current->output->records : NULL;
		bool		appended = false;

		if (previous == NULL || previous->n == 0)
			return;
		for (int i = sift_derived_lower(previous, SIFT_DERIVED_CONTRIB_GEN_BASE); i < previous->n; i++)
		{
			const SiftDerivedRecord *r = sift_derived_get(previous, i, &item);
			const bool	is_root = r->link.src_gen == SIFT_DERIVED_GLOBAL_GEN;

			if ((is_root && !keep_root) || (!is_root && !sift_derived_is_contrib_node(r)))
				continue;
			if (!appended && sp != NULL && sift_spool_spilled(sp))
				sift_spool_seek(sp, sift_spool_len(sp));
			sift_derived_append_carried(build, r);
			appended = true;
		}
		if (appended && sp != NULL)
			sift_spool_rewind(sp);
		return;
	}
	if (sift_meta_resolve_minor(index) >= SIFT_F2_FMT_2_4 &&
		sift_preagg_contrib_tree_finish(index, spec, previous, build))
		return;
	prior = previous != NULL ? sift_derived_record(previous, SIFT_DERIVED_GLOBAL_GEN) : NULL;
	for (int i = 0; previous != NULL && i < previous->n; i++)
		old_members += (sift_derived_get(previous, i, &item)->link.flags & SIFT_DERIVED_GLOBAL_MEMBER) != 0;
	for (int i = 0; i < current->n; i++)
	{
		const SiftDerivedRecord *r = sift_derived_get(current, i, &item);
		if (!mergeable(r)) continue;
		total_nrows += r->part.nrows;
		largest = Max(largest, r->part.nbytes);
		retained += (r->link.flags & SIFT_DERIVED_GLOBAL_MEMBER) != 0;
		added += (r->link.flags & SIFT_DERIVED_GLOBAL_MEMBER) == 0;
	}
	incremental = prior != NULL && retained + build->repacked_global_delta == old_members;
	if (incremental && added == 0 && (st == NULL || st->ndeltas == 0)) record = *prior;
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
			else largest = Max(largest, desc.nbytes);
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
				else largest = Max(largest, (adjusted = sift_part_in_memory(index, &in, &desc), desc.nbytes));
			}
		}
		n = added + (incremental ? 1 : retained);
		if (incremental) largest = Max(largest, prior->part.nbytes);
		if (!record.link.derived_gen &&
			global_merge(index, spec, build, incremental ? prior : NULL, adjusted, n, largest, &record))
			{ sift_stat_add(SIFT_STAT_GLOBAL_ROLLUP_INPUTS, n); SIFT_PREAGG_STAT_ADD(contrib_children_merged, n); }
	}
	sift_preagg_mark_global_members(build, record.link.derived_gen != 0, false);
	if (record.link.derived_gen != 0)
		sift_derived_append(build, &record);
	if (current->output != NULL)
		sift_spool_rewind(current->output->records);
}
