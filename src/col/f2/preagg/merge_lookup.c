/* check-memory: allow-allocs row buffers and decode allocations hold one base granule */
#include "postgres.h"
#include "core/bounds.h"
#include "miscadmin.h"

#include "col/f2/lookup/cache.h"
#include "col/f2/lookup/deps.h"
#include "col/f2/part/format.h"
#include "col/f2/preagg/build_read.h"
#include "core/spool.h"
#include "col/f2/preagg/merge_lookup.h"
#include "col/f2/preagg/stats_test.h"
#include "core/memtrack.h"
#include "core/page_io.h"

void
sift_merge_lookup_plan_begin(SiftMergeLookupPlan *p, Relation index, const SiftPreaggIndexSpec *spec,
							 const SiftDerivedLedger *previous, SiftDerivedBuild *build)
{
	memset(p, 0, sizeof(*p));
	p->index = index;
	p->spec = spec;
	p->previous = previous;
	p->build = build;
	p->cx = sift_mem_allocset_create(CurrentMemoryContext, "sift merge lookup plan");
}

void
sift_merge_lookup_plan_end(SiftMergeLookupPlan *p)
{
	if (p == NULL)
		return;
	if (p->dlp != NULL)
	{
		sift_derived_list_close(p->dlp);
		p->dlp = NULL;
	}
	if (p->cx != NULL)
	{
		MemoryContextDelete(p->cx);
		p->cx = NULL;
	}
	p->valid = false;
}

SiftMergeLookupState
sift_merge_lookup_check_slot(SiftMergeLookupPlan *p, const SiftDerivedRecord *r, uint32 pslot)
{
	SiftDerivedListBuildView *view = p->build->lookup_view;
	SiftDerivedListCache *cache;
	bool		route_changed = false;
	bool		unchanged;

	if (view == NULL || view->snapshot == NULL || r == NULL || r->link.derived_gen == 0)
		return SIFT_MLU_UNUSABLE;
	if (!p->valid || !sift_derived_same_payload(&p->rec, r))
	{
		MemoryContext old;

		if (p->dlp != NULL)
		{
			sift_derived_list_close(p->dlp);
			p->dlp = NULL;
		}
		MemoryContextReset(p->cx);
		old = MemoryContextSwitchTo(p->cx);
		p->sp = sift_part_open_desc(p->index, &r->part, SIFT_DERIVED_PART_ID);
		p->dlp = sift_derived_list_open(p->index, p->sp);
		p->view_ok = false;
		p->stamps_current = false;
		if (p->dlp != NULL && p->dlp->preagg != NULL)
		{
			sift_derived_apply_lookup_cert(p->previous, r, &p->dlp->hdr.entity_stamp, &p->dlp->hdr.lookup_stamp);
			p->view_ok = sift_derived_list_matches_view(p->dlp, view);
			if (p->view_ok)
				p->stamps_current = sift_derived_list_stamps_current(p->previous->verdict, p->dlp, view->snapshot);
		}
		MemoryContextSwitchTo(old);
		p->rec = *r;
		p->valid = true;
	}
	if (!p->view_ok || p->dlp == NULL || p->dlp->preagg == NULL || pslot >= p->dlp->preagg->hdr.ngranules)
		return SIFT_MLU_UNUSABLE;
	if (p->stamps_current)
		return SIFT_MLU_CLEAN;
	if (!sift_derived_list_granule_dependent(p->dlp, pslot))
		return SIFT_MLU_CLEAN;
	cache = sift_derived_list_view_cache(&p->spec->lookup, p->spec->plan.ncols, view);
	if (cache == NULL)
		return SIFT_MLU_UNUSABLE;
	unchanged = sift_derived_list_refs_match(p->dlp, pslot, cache, &route_changed);
	MemoryContextReset(cache->scratch_cx);
	if (unchanged && !route_changed)
	{
		SIFT_PREAGG_STAT_ADD(lookup_exact_matches, 1);
		return SIFT_MLU_CLEAN;
	}
	return unchanged ? SIFT_MLU_ROUTE_ONLY : SIFT_MLU_DIRTY;
}

SiftCompactLineageGran *
sift_merge_lineage_gmap(const SiftCompactLineageView *lin, const SiftDerivedLedger *previous, uint32 ng)
{
	const uint32 ns = lin->hdr.nsources;
	SiftCompactLineageGran *gmap;

	if (ng == 0)
		return NULL;
	if (lin->hdr.flags & SIFT_CLNG_GRANULE_MAP)
	{
		if (lin->hdr.ngranules != ng || lin->grans == NULL)
			return NULL;
		for (uint32 g = 0; g < ng; g++)
			if ((lin->grans[g].flags & SIFT_CLNG_GRAN_EXACT) && lin->grans[g].src_idx >= ns)
				return NULL;
		return (SiftCompactLineageGran *) lin->grans;
	}
	if (!(lin->hdr.flags & SIFT_CLNG_GRANULE_CONCAT))
		return NULL;
	gmap = palloc_array(SiftCompactLineageGran, ng);
	for (uint32 i = 0, at = 0; i < ns; i++)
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
			return NULL;
		for (uint32 k = 0; k < sg; k++)
			gmap[at++] = (SiftCompactLineageGran) {.src_idx = i, .src_granule = k, .flags = SIFT_CLNG_GRAN_EXACT};
		if (i + 1 == ns && at != ng)
			return NULL;
	}
	return gmap;
}

static bool
has_dict_distinct(const SiftPreaggPart *pp, const Bitmapset *dict_leaves)
{
	for (int k = 0; k < pp->hdr.ncubes; k++)
		for (int d = 0; d < pp->cube[k].ndistinct; d++)
			if (bms_is_member(pp->cube[k].dist_leaf[d], dict_leaves))
				return true;
	return false;
}

bool
sift_merge_lookup_part_build(Relation heap, Relation index, const SiftDerivedBase *base,
							 const SiftPreaggIndexSpec *spec, const SiftDerivedSourcePart *src,
							 const SiftPart *base_part, const SiftCompactLineageView *lin,
							 const SiftMergeLookupSources *srcs, const SiftMergeLookupState *gstate, bool all_base_ref,
							 SiftDerivedBuild *build)
{
	const SiftPartDesc *desc = &src->part;
	const uint32 ng = desc->ngranules;
	const int	ns = (int) lin->hdr.nsources;
	const int	ncols = spec->plan.ncols;
	const SiftGranuleDesc *dir = sift_part_granule_dir(base->rel, base_part);
	const SiftColRemap *remap = base->store->host->build_col_remap != NULL ?
		base->store->host->build_col_remap(base->store, base->rel, base_part, CurrentMemoryContext) : NULL;
	const SiftDictEnc **base_dicts = palloc0_array(const SiftDictEnc *, ncols);
	const uint32 ***src_codes = palloc0_array(const uint32 **, Max(ns, 1));
	const char **sections = palloc_array(const char *, Max(srcs->n, 1));
	bool		any_dirty = false;
	bool		complete = true;
	bool		deps_refs = false;
	SiftDerivedListBuild *lookup;
	SiftSecInput sec[2] = {{.tag = SEC_DERIVED_LIST}, {0}};
	SiftPartIn	in = {.part_id = SIFT_DERIVED_PART_ID, .level = desc->level, .ncols = ncols,
		.nrows = desc->nrows, .ngranules = ng, .granule_rows = base_part->hdr.granule_rows,
		.sections = sec, .nsections = 1, .inline_extent_cap = -1};
	SiftDerivedRecord record = {.link = {.src_gen = desc->part_gen}, .part = {.level = desc->level}};
	SiftDerivedPredicate predicate = {0};
	SiftPreaggPartInput input = {.base = base, .part = base_part, .remap = remap};
	bool	   *want = NULL, *phys_want = NULL, *pred_want = NULL, *pred_phys = NULL;
	MemoryContext outer = CurrentMemoryContext;
	MemoryContext gran_cx = NULL;

	if (spec->image_leaves != NULL || remap != NULL)
		return false;
	if (spec->dict_leaves != NULL)
	{
		if (!all_base_ref)
			return false;
		for (int i = 0; i < ns; i++)
			src_codes[i] = palloc0_array(const uint32 *, ncols);
		for (int leaf = -1; (leaf = bms_next_member(spec->dict_leaves, leaf)) >= 0;)
		{
			if ((base_dicts[leaf] = sift_preagg_index_dictionary(base->rel, base_part, leaf)) == NULL)
				return false;
			for (int i = 0; i < ns; i++)
			{
				bool		unmapped = false;
				uint32		ncodes = 0;

				src_codes[i][leaf] = sift_compact_lineage_dict_map(lin, (uint32) i, (uint16) leaf, &unmapped, &ncodes);
				if (unmapped)
					return false;
			}
			for (int p = 0; p < srcs->n; p++)
				if (src_codes[srcs->lineage[p]][leaf] != NULL && has_dict_distinct(srcs->dlps[p]->preagg, spec->dict_leaves))
					return false;
		}
	}
	for (int p = 0; p < srcs->n; p++)
		if (!sift_derived_list_matches_plan(srcs->dlps[p], &spec->plan, ncols))
			return false;
	for (int p = 0; p < srcs->n; p++)
		sections[p] = (const char *) sift_part_view_section(index, srcs->parts[p], sift_part_section(srcs->parts[p], SEC_DERIVED_LIST)) +
			srcs->dlps[p]->preagg->sec_base;
	for (uint32 g = 0; g < ng; g++)
		any_dirty |= (gstate[g] == SIFT_MLU_DIRTY);
	lookup = sift_derived_list_begin_on_view(&spec->lookup, &spec->plan, ng, build->lookup_view, true,
		spec->granularity == SIFT_PREAGG_GRANULE, build->budget);
	if (lookup == NULL)
		return false;
	if (any_dirty)
	{
		predicate = sift_derived_predicate_begin(heap, spec->predicate);
		input.predicate = &predicate;
		want = palloc0_array(bool, ncols);
		for (int leaf = -1; (leaf = bms_next_member(spec->input_leaves, leaf)) >= 0;)
			want[leaf] = true;
		phys_want = sift_preagg_physical_columns(&input, want);
		if (predicate.qual != NULL)
		{
			bool		any_non_pred = false;

			pred_want = palloc0_array(bool, ncols);
			sift_preagg_want_predicate(&input, pred_want);
			for (int c = 0; c < ncols; c++)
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
		gran_cx = sift_mem_allocset_create(outer, "sift merge lookup granule");
	}
	for (uint32 g = 0; g < ng && complete; g++)
	{
		CHECK_FOR_INTERRUPTS();
		if (gstate[g] == SIFT_MLU_DIRTY)
		{
			SiftColIn  *cols;
			const bool *selected;
			int			nrows = dir[g].nrows;

			MemoryContextSwitchTo(gran_cx);
			cols = palloc_array(SiftColIn, base->store->spec.ncols);
			if (sift_preagg_read_granule(&input, spec, g, &dir[g], want, phys_want, pred_want, pred_phys,
										 base_dicts, NULL, cols, &selected, &nrows))
				complete &= sift_derived_list_add(lookup, g, cols, nrows, base_dicts, dir[g].data_len, selected);
			else
			{
				sift_derived_list_skip_granule(lookup, g);
				complete = false;
			}
			MemoryContextSwitchTo(outer);
			MemoryContextReset(gran_cx);
			build->granules_read++;
			build->base_rows_rescanned += dir[g].nrows;
			SIFT_PREAGG_STAT_ADD(base_rows_rescanned, dir[g].nrows);
			build->scanned_bytes += dir[g].data_len;
		}
		else
		{
			const uint32 p = srcs->gmap[g].src_idx;
			const uint32 pslot = sift_derived_payload_slot(srcs->recs[p], srcs->gmap[g].src_granule);

			complete &= sift_derived_list_copy_granule_remap(lookup, srcs->dlps[p], sections[p], pslot, g, &dir[g],
															 src_codes[srcs->lineage[p]], gstate[g] == SIFT_MLU_ROUTE_ONLY);
		}
	}
	if (gran_cx != NULL)
		MemoryContextDelete(gran_cx);
	if (any_dirty)
		sift_derived_predicate_end(&predicate);
	if (!complete)
	{
		sift_derived_list_abort(lookup);
		return false;
	}
	sift_derived_list_set_deps_out(lookup, &sec[1], NULL, &deps_refs);
	sift_phase_visit(sift_resource_id(col_preagg_compact_merge, derived_list_assemble_visits, count));
	sift_phase_visit(sift_resource_id(col_preagg_compact_merge, serialize_dict_enc_visits, count));
	sec[0].data = sift_derived_list_finish(lookup, ng, NULL, &sec[0].len);
	if (sec[0].data == NULL)
	{
		if (sec[1].tag == SEC_LOOKUP_DEPS && sec[1].fill != NULL)
			sift_deps_writer_close(sec[1].fill_arg);
		return false;
	}
	if (sec[1].data != NULL || sec[1].fill != NULL)
		in.nsections = 2;
	record.link.flags = SIFT_DERIVED_BATCH_DV | SIFT_DERIVED_PART_PARTIALS |
		sift_derived_list_link_flags(sec[0].data) |
		(deps_refs ? SIFT_DERIVED_LOOKUP_REFS : 0) |
		(all_base_ref && spec->dict_leaves != NULL ? SIFT_DERIVED_BASE_DICT_REF : 0);
	in.part_gen = record.link.derived_gen = sift_manifest_new_gen(index, 1);
	in.compress_sections = true;
	const bool	has_deps = sec[1].tag == SEC_LOOKUP_DEPS && (sec[1].data != NULL || sec[1].fill != NULL);
	const bool	has_rdep = has_deps && (sec[1].data != NULL ?
		(((const SiftLookupDepsHdr *) sec[1].data)->flags & SIFT_LDEP_HDR_HAS_RDEP) != 0 :
		sift_deps_writer_has_rdep(sec[1].fill_arg));
	record.part = sift_part_write(index, &in);
	if (sec[1].tag == SEC_LOOKUP_DEPS && sec[1].fill != NULL)
		sift_deps_writer_close(sec[1].fill_arg);
	if (has_deps)
		sift_lookup_deps_note_written(index, has_rdep);
	SIFT_PREAGG_STAT_ADD(payload_bytes_written, record.part.nbytes);
	sift_uncommitted_guard_track_part(&build->guard, &record.part, SIFT_DERIVED_PART_ID);
	sift_derived_append(build, &record);
	return true;
}

const SiftPart *
sift_preagg_read_run(Relation index, SiftSpool *runs, int ncols, uint64 *rows)
{
	uint64 header[3];
	SiftSecInput sec[2] = {{.tag = SEC_PREAGG}, {.tag = SEC_DICTS}};
	SiftPartDesc desc;
	SiftPartIn in = {.part_id = SIFT_DERIVED_PART_ID,.level = 1,.ncols = ncols,
		.ngranules = 1,.sections = sec,.inline_extent_cap = -1};

	sift_phase_visit(sift_resource_id(col_derived_stream, read_run_visits, count));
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

bool
sift_merge_lookup_headers_match(const SiftDerivedListPart *a, const SiftDerivedListPart *b)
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
