/* check-memory: allow-allocs row buffers and decode allocations hold one base granule */
#include "postgres.h"

#include "access/sysattr.h"
#include "executor/executor.h"
#include "miscadmin.h"
#include "optimizer/optimizer.h"
#include "utils/memutils.h"

#include "col/f2/compact/hybrid.h"
#include "col/f2/del/delvec.h"
#include "col/f2/del/delvec_delta.h"
#include "col/f2/lookup/build.h"
#include "col/f2/lookup/sec.h"
#include "col/f2/part/format.h"
#include "col/f2/preagg/am.h"
#include "col/f2/preagg/delta.h"
#include "col/f2/preagg/engine.h"
#include "col/granule/int.h"
#include "core/memtrack.h"

static bool *
selected_rows(const SiftDerivedBase *base, const SiftDerivedPredicate *p, const SiftRowBuf *rb, bool *unknown)
{
	bool       *selected;

	if (p->qual == NULL)
		return NULL;
	selected = palloc_array(bool, rb->n);
	for (int r = 0; r < rb->n && !*unknown; r++)
		selected[r] = sift_derived_predicate_pass(p, base, rb, r, unknown);
	return selected;
}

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

typedef struct ImageDictionary
{
	SiftPreaggEngine engine;
	SiftPartBuf bytes;
	SiftPartBuf offsets;
} ImageDictionary;

typedef struct ImageEntry
{
	ImageDictionary *dictionary;
	const char *bytes;
	uint32 len;
} ImageEntry;

static bool
image_equal(const void *arg, uint64 code)
{
	const ImageEntry *e = arg;
	const uint32 *off = (const uint32 *) e->dictionary->offsets.data;

	return off[code + 1] - off[code] == e->len && memcmp(e->dictionary->bytes.data + off[code], e->bytes, e->len) == 0;
}

static void
image_insert(const void *arg, uint64 code)
{
	const ImageEntry *e = arg;
	ImageDictionary *dict = e->dictionary;
	const uint32 end = dict->bytes.len + e->len;
	MemoryContext old = MemoryContextSwitchTo(dict->engine.cx);

	sift_part_buf_append(&dict->bytes, e->bytes, e->len);
	sift_part_buf_append(&dict->offsets, &end, sizeof(end));
	MemoryContextSwitchTo(old);
}

typedef struct PreaggPartInput
{
	const SiftDerivedBase *base;
	const SiftPart *part;
	const SiftColRemap *remap;
	const SiftDerivedPredicate *predicate;
	const SiftDv *dv;
} PreaggPartInput;

static void
want_predicate(const PreaggPartInput *input, bool *want)
{
	for (int bit = -1; (bit = bms_next_member(input->predicate->attrs, bit)) >= 0;)
		want[input->base->leaf[bit + FirstLowInvalidHeapAttributeNumber]] = true;
}

static bool *
physical_columns(const PreaggPartInput *input, const bool *want)
{
	bool *phys_want = palloc0_array(bool, input->part->hdr.ncols);

	for (int leaf = 0; leaf < input->base->store->spec.ncols; leaf++)
		if (want[leaf])
		{
			const int phys = input->remap != NULL ? input->remap->phys[leaf] : leaf;

			if (phys >= 0 && phys < input->part->hdr.ncols)
				phys_want[phys] = true;
		}
	return phys_want;
}

static bool
read_granule(const PreaggPartInput *input, uint32 g, const SiftGranuleDesc *gd, const bool *want, const bool *phys_want,
			 SiftColIn *cols, const bool **selection)
{
	const SiftDerivedBase *base = input->base;
	const SiftPart *part = input->part;
	const SiftPartSpec *layout = &base->store->spec;
	/* check-memory: allow the row buffer holds one base granule. */
	SiftRowBuf *rb = sift_rowbuf_new(layout);
	/* check-memory: allow the compressed buffer holds one base granule. */
	char *bytes = MemoryContextAllocHuge(CurrentMemoryContext, gd->data_len);
	const SiftDvGran *dg = input->dv != NULL ? sift_dv_granule(input->dv, g) : NULL;
	SiftGranuleView view;
	bool unknown = false;
	bool *selected;

	sift_part_read_granule_into(base->rel, part, g, phys_want, gd, bytes);
	view = sift_granule_open_part(base->rel, part, bytes, gd->data_len, gd);
	sift_rowbuf_add_granule_cols(rb, &view, layout, input->remap, 0, gd->nrows, want);
	(void) sift_rowbuf_rows(rb, cols, layout);
	selected = selected_rows(base, input->predicate, rb, &unknown);
	if (unknown)
		return false;
	if (dg != NULL)
	{
		uint64 dead[SIFT_DV_MASK_WORDS];

		if (sift_dv_mask64(dg, NULL, dead) > 0)
		{
			if (selected == NULL)
			{
				selected = palloc_array(bool, gd->nrows);
				memset(selected, true, gd->nrows * sizeof(bool));
			}
			for (int r = 0; r < gd->nrows; r++)
				if ((dead[r >> 6] >> (r & 63)) & 1)
					selected[r] = false;
		}
	}
	*selection = selected;
	return true;
}

static bool
inline_image(const SiftColIn *col, int row, const bool *selected)
{
	return (selected == NULL || selected[row]) && (col->tag == NULL || col->tag[row] == 0) &&
		(col->isnull == NULL || !col->isnull[row]);
}

static bool
bytea_with_header(const SiftF2Store *store, int leaf)
{
	return !store->headerless && store->schema->cols[leaf].type == SIFT_COLT_BYTEA;
}

static ImageEntry
image_entry(const SiftColIn *col, int row, bool strip_header)
{
	const char *bytes = col->s[row];
	const uint32 header = !strip_header ? 0 : VARATT_IS_SHORT(bytes) ? VARHDRSZ_SHORT : VARHDRSZ;

	return (ImageEntry) {.bytes = bytes + header,.len = col->slen[row] - header};
}

static bool
collect_images(ImageDictionary *dict, const SiftColIn *col, int nrows, const bool *selected, bool strip_header)
{
	for (int r = 0; r < nrows; r++)
		if (inline_image(col, r, selected))
		{
			ImageEntry e = image_entry(col, r, strip_header);

			e.dictionary = dict;
			if (dict->bytes.len + e.len > SIFT_PAG_AGG_CAP ||
				sift_preagg_engine_group(&dict->engine, hash_bytes_extended((const uint8 *) e.bytes, e.len, 0),
										  &e, image_equal, image_insert, SIFT_DICT_PART_MAX) == PG_UINT64_MAX)
				return false;
		}
	return true;
}

static bool
build_image_dictionaries(const PreaggPartInput *input, const SiftGranuleDesc *dir, const Bitmapset *leaves,
						 const SiftDictEnc **dicts, SiftDerivedBuild *build)
{
	const SiftF2Store *store = input->base->store;
	const int ncols = store->spec.ncols;
	ImageDictionary *images = palloc0_array(ImageDictionary, ncols);
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift preagg dictionary granule");
	MemoryContext dict_cx = sift_mem_allocset_create(CurrentMemoryContext, "sift preagg image dictionaries");
	bool *want = palloc0_array(bool, ncols);
	bool *phys_want;
	bool complete = true;

	for (int c = -1; (c = bms_next_member(leaves, c)) >= 0;)
	{
		MemoryContext old = MemoryContextSwitchTo(dict_cx);

		want[c] = true;
		images[c].engine.cx = dict_cx;
		sift_part_buf_reserve(&images[c].bytes, 1);
		sift_part_buf_zero(&images[c].offsets, sizeof(uint32));
		MemoryContextSwitchTo(old);
	}
	want_predicate(input, want);
	phys_want = physical_columns(input, want);
	for (uint32 g = 0; complete && g < input->part->hdr.ngranules; g++)
	{
		MemoryContext old = MemoryContextSwitchTo(cx);
		SiftColIn *cols = palloc_array(SiftColIn, ncols);
		const bool *selected;

		CHECK_FOR_INTERRUPTS();
		if (read_granule(input, g, &dir[g], want, phys_want, cols, &selected))
			for (int c = -1; complete && (c = bms_next_member(leaves, c)) >= 0;)
				complete = collect_images(&images[c], &cols[c], dir[g].nrows, selected, bytea_with_header(store, c));
		build->base_rows_rescanned += dir[g].nrows;
		MemoryContextSwitchTo(old);
		MemoryContextReset(cx);
		complete &= MemoryContextMemAllocated(dict_cx, false) <= SIFT_PAG_AGG_CAP;
	}
	MemoryContextDelete(cx);
	for (int c = -1; complete && (c = bms_next_member(leaves, c)) >= 0;)
	{
		const ImageDictionary *d = &images[c];
		const SiftPartDict image = {.n = d->engine.ngroups,.off = (uint32 *) d->offsets.data,.bytes = d->bytes.data};
		const SiftPartDict *source = &image;
		SiftDictEnc *sorted;

		complete = sift_preagg_merge_dictionary(&source, 1, &sorted);
		dicts[c] = sorted;
	}
	if (!complete)
		MemoryContextDelete(dict_cx);
	return complete;
}

static bool
encode_images(const SiftDictEnc *dict, SiftColIn *col, int nrows, const bool *selected, bool strip_header)
{
	uint32 *codes = palloc0_array(uint32, nrows);

	for (int r = 0; r < nrows; r++)
		if (inline_image(col, r, selected))
		{
			const ImageEntry e = image_entry(col, r, strip_header);

			Assert(dict != NULL);
			codes[r] = sift_hybrid_dict_find(dict, e.bytes, e.len);
			if (codes[r] == PG_UINT32_MAX)
				return false;
		}
	col->dcode = codes;
	return true;
}

static bool
encode_dictionaries(const SiftF2Store *store, const SiftPreaggIndexSpec *spec, const SiftDictEnc *const *dicts,
					SiftColIn *cols, int nrows, const bool *selected)
{
	for (int leaf = -1; (leaf = bms_next_member(spec->dict_leaves, leaf)) >= 0;)
	{
		SiftColIn *col = &cols[leaf];
		const uint32 *eoff = col->group1 ? cols[col->group1 - 1].eoff : NULL;
		const int n = eoff != NULL ? eoff[nrows] - eoff[0] : nrows;

		if (bms_is_member(leaf, spec->image_leaves))
		{
			Assert(eoff == NULL);
			if (!encode_images(dicts[leaf], col, n, selected, bytea_with_header(store, leaf)))
				return false;
		}
		else if (dicts[leaf] == NULL || (col->dcode = sift_hybrid_encode_col_dcodes(dicts[leaf], col, n)) == NULL)
			return false;
	}
	return true;
}

static bool
add_granule(SiftPreaggBuild *pa, SiftDerivedListBuild *lookup, uint32 g, uint32 slot, const SiftGranuleDesc *gd,
			const PreaggPartInput *input, const SiftPreaggIndexSpec *spec, const bool *want,
			const bool *phys_want, const SiftDictEnc *const *dicts)
{
	const SiftF2Store *store = input->base->store;
	SiftColIn *cols = palloc_array(SiftColIn, store->spec.ncols);
	const bool *selected;

	if (read_granule(input, g, gd, want, phys_want, cols, &selected) &&
		encode_dictionaries(store, spec, dicts, cols, gd->nrows, selected))
	{
		int nrows = gd->nrows;

		if (selected != NULL)
		{
			int kept = 0;

			for (int r = 0; r < nrows; r++)
				kept += selected[r];
			if (kept == 0)
				nrows = 0;
		}
		if (lookup != NULL)
		{
			sift_derived_list_add(lookup, slot, cols, nrows, dicts, gd->data_len, selected);
			return true;
		}
		return sift_preagg_v2_add_selected(pa, slot, cols, nrows, dicts, selected, gd->data_len);
	}
	if (pa != NULL)
		sift_preagg_v2_skip_granule(pa, slot);
	return false;
}

static void *
merge_granules(Relation index, const SiftPartIn *in, const SiftDictEnc *const *dicts, uint64 *len)
{
	SiftPartDesc desc;
	SiftPart   *part = sift_part_in_memory(index, in, &desc);
	SiftPreaggMergePart source = {.rel = index,.part = sift_preagg_part_open(index, part)};
	SiftPreaggMergeDicts dictionaries = {.base = dicts,.ncols = in->ncols};

	return sift_preagg_merge_parts(&source, 1, SIFT_PREAGG_PART, &dictionaries, len);
}

static bool
conn_rel_eq(RelFileLocator a, RelFileLocator b)
{
	return a.spcOid == b.spcOid && a.dbOid == b.dbOid && a.relNumber == b.relNumber;
}

static bool
list_hdr_eq(const SiftDerivedListHdr *a, const SiftDerivedListHdr *b)
{
	return a->magic == b->magic && a->version == b->version && a->flags == b->flags &&
		a->entity_relid == b->entity_relid && a->entity_jrnl_oid == b->entity_jrnl_oid &&
		conn_rel_eq(a->entity_rel_loc, b->entity_rel_loc) && conn_rel_eq(a->entity_jrnl_loc, b->entity_jrnl_loc) &&
		a->lookup_relid == b->lookup_relid && a->lookup_jrnl_oid == b->lookup_jrnl_oid &&
		conn_rel_eq(a->lookup_rel_loc, b->lookup_rel_loc) && conn_rel_eq(a->lookup_jrnl_loc, b->lookup_jrnl_loc) &&
		a->fk_leaf == b->fk_leaf && a->list_group1 == b->list_group1 && a->bypass_leaf == b->bypass_leaf &&
		a->n_out == b->n_out && a->raw_key_leaf[0] == b->raw_key_leaf[0] && a->raw_key_leaf[1] == b->raw_key_leaf[1] &&
		a->out_attnum[0] == b->out_attnum[0] && a->out_attnum[1] == b->out_attnum[1] &&
		a->entity_pk_attnum == b->entity_pk_attnum && a->entity_attr_attnum == b->entity_attr_attnum &&
		a->lk_attr_attnum == b->lk_attr_attnum && a->lk_key_attnum[0] == b->lk_key_attnum[0] &&
		a->lk_key_attnum[1] == b->lk_key_attnum[1] &&
		a->where_str_off == b->where_str_off && a->where_str_len == b->where_str_len &&
		a->dict_off[0] == b->dict_off[0] && a->dict_len[0] == b->dict_len[0] &&
		a->dict_off[1] == b->dict_off[1] && a->dict_len[1] == b->dict_len[1] &&
		a->preagg_off == b->preagg_off && a->preagg_len == b->preagg_len;
}

static bool
payload_matches(Relation index, const SiftDerivedRecord *old, const SiftSecInput *sec)
{
	const bool lookup = sec->tag == SEC_DERIVED_LIST;
	SiftPart *part;
	const SiftSecDirEntry *dir;
	uint64 off = 0;

	if (old == NULL || old->link.derived_gen == 0 || sec->data == NULL)
		return false;
	part = sift_part_open_desc(index, &old->part, SIFT_DERIVED_PART_ID);
	dir = sift_part_section(part, sec->tag);
	if (dir == NULL || dir->len != sec->len)
		return false;
	if (lookup)
	{
		SiftDerivedListHdr prev, next = *(const SiftDerivedListHdr *) sec->data;

		sift_part_read_section_bytes(index, part, dir, 0, sizeof(prev), &prev);
		if (!list_hdr_eq(&prev, &next))
			return false;
		off = sizeof(prev);
	}
	while (off < sec->len)
	{
		char bytes[BLCKSZ];
		const Size n = Min(sizeof(bytes), sec->len - off);

		sift_part_read_section_bytes(index, part, dir, off, n, bytes);
		if (memcmp(bytes, (const char *) sec->data + off, n) != 0)
			return false;
		off += n;
	}
	return true;
}

static void
write_payload(Relation index, SiftPartIn *in, SiftDerivedRecord *record, SiftDerivedBuild *build)
{
	in->part_gen = record->link.derived_gen = sift_manifest_new_gen(index, 1);
	record->part = sift_part_write(index, in);
	sift_uncommitted_guard_track_part(&build->guard, &record->part, SIFT_DERIVED_PART_ID);
}

static void
build_directory(Relation index, const PreaggPartInput *input, const SiftPreaggIndexSpec *spec,
				const SiftPartDesc *desc, const SiftGranuleDesc *dir, const bool *want, const bool *phys_want,
				const SiftDictEnc *const *dicts, bool base_dict_ok, SiftDerivedBuild *build, MemoryContext cx)
{
	const bool has_lookup = spec->lookup.decl != NULL;
	const uint64 cap = Max(build->budget / 2, UINT64_C(65536));
	SiftDerivedListBuildView *view = build->lookup_view;
	const bool dict_ref = spec->dict_leaves != NULL && spec->image_leaves == NULL && base_dict_ok;
	SiftPartBuf dictsec = {0};

	if (has_lookup && view == NULL)
	{
		MemoryContext saved = MemoryContextSwitchTo(build->guard.cx);

		build->lookup_view = view = palloc_object(SiftDerivedListBuildView);
		*view = sift_derived_list_prepare_on(&spec->lookup);
		MemoryContextSwitchTo(saved);
	}
	if (spec->dict_leaves != NULL && !dict_ref)
		dictsec = sift_dicts_section(dicts, spec->plan.ncols, input->base->store->spec.compress_alg, NULL);
	for (uint32 g = 0; g < desc->ngranules; g++)
	{
		const uint32 nrows = dir[g].nrows;
		const SiftDerivedRecord *old = build->previous != NULL ?
			sift_derived_granule_record(build->previous, desc->part_gen, g) : NULL;
		SiftDerivedRecord record = {.link = {.src_gen = desc->part_gen,
			.flags = SIFT_DERIVED_GRANULE_PAYLOAD | (dict_ref ? SIFT_DERIVED_BASE_DICT_REF : 0)},.granule = g};
		SiftSecInput sec[2] = {{.tag = SEC_PREAGG}, {.tag = SEC_DICTS,.data = dictsec.data,.len = dictsec.len}};
		SiftPartIn in = {.part_id = SIFT_DERIVED_PART_ID,.level = desc->level,.ncols = spec->plan.ncols,
			.nrows = nrows,.ngranules = 1,.sections = sec,.nsections = dictsec.len != 0 ? 2 : 1,.inline_extent_cap = -1};
		MemoryContext saved;
		SiftPreaggBudget budget = {.slack = SIFT_PAG_BUDGET_SLACK,.cap = cap};
		SiftPreaggBuild *pa;
		SiftDerivedListBuild *lookup;

		CHECK_FOR_INTERRUPTS();
		if (input->dv != NULL)
		{
			const SiftDvGran *dg = sift_dv_granule(input->dv, g);
			uint64 dead[SIFT_DV_MASK_WORDS];

			record.link.src_ndead = dg != NULL ? sift_dv_mask64(dg, NULL, dead) : 0;
			if (record.link.src_ndead != 0)
				record.link.src_dv_gen = desc->dv_gen;
		}
		if (old != NULL && old->link.src_dv_gen == record.link.src_dv_gen &&
			old->link.src_ndead == record.link.src_ndead && dictsec.len == 0 &&
			(!has_lookup || sift_preagg_index_source_current(index, old)))
		{
			sift_derived_append(build, old);
			continue;
		}
		saved = MemoryContextSwitchTo(cx);
		pa = has_lookup ? NULL : sift_preagg_v2_begin(&spec->plan, 1, &budget);
		lookup = has_lookup ? sift_derived_list_begin_granule(&spec->lookup, &spec->plan, cap, view) : NULL;
		if (pa != NULL || lookup != NULL)
		{
			if (!add_granule(pa, lookup, g, 0, &dir[g], input, spec, want, phys_want, dicts))
				record.link.flags |= SIFT_DERIVED_HAS_WHERE_EXC;
			build->base_rows_rescanned += nrows;
		}
		if (lookup != NULL)
		{
			sec[0].tag = SEC_DERIVED_LIST;
			sec[0].data = sift_derived_list_finish(lookup, 1, &sec[0].len);
			record.lookup_stamp[0] = view->stamps.stamp[0];
			record.lookup_stamp[1] = view->stamps.stamp[1];
		}
		else if (pa != NULL)
			sec[0].data = sift_preagg_v2_finish(pa, &sec[0].len);
		if (payload_matches(index, old, &sec[0]) && (dictsec.len == 0 || payload_matches(index, old, &sec[1])))
		{
			record.link.derived_gen = old->link.derived_gen;
			record.part = old->part;
			if (has_lookup && sift_preagg_index_source_current(index, old))
				memcpy(record.lookup_stamp, old->lookup_stamp, sizeof(record.lookup_stamp));
		}
		else if (sec[0].data != NULL)
			write_payload(index, &in, &record, build);
		sift_derived_append(build, &record);
		MemoryContextSwitchTo(saved);
		MemoryContextReset(cx);
	}
}

static char *
serialize_dv(const SiftDv *dv, uint32 *len)
{
	SiftDvHorizon hz;

	sift_dvd_horizon_open(&hz);
	return sift_dvd_serialize(dv, &hz.ops, len);
}

static void
build_cube(Relation heap, Relation index, const SiftDerivedBase *base, const SiftPartDesc *desc, uint32 part_id,
		   const SiftPreaggIndexSpec *spec, const SiftDictEnc ***dicts_out, bool *base_dict_ok, uint32 *flags,
		   SiftDerivedBuild *build, SiftSecInput *sec, const SiftDv **dv_out)
{
	SiftPart   *part = sift_part_open_desc(base->rel, desc, part_id);
	const SiftGranuleDesc *dir = sift_part_granule_dir(base->rel, part);
	const SiftColRemap *remap = base->store->host->build_col_remap != NULL ?
		base->store->host->build_col_remap(base->store, base->rel, part, CurrentMemoryContext) : NULL;
	const bool has_lookup = spec->lookup.decl != NULL;
	const bool directory = spec->granularity == SIFT_PREAGG_GRANULE;
	SiftPreaggBudget pa_budget = {.slack = SIFT_PAG_BUDGET_SLACK,.cap = Max(build->budget / 2, UINT64_C(65536))};
	SiftDerivedListBuild *lookup = has_lookup && !directory ? sift_derived_list_begin_on(&spec->lookup, spec->plan.ncols, &spec->plan, part->hdr.ngranules) : NULL;
	SiftPreaggBuild *pa = has_lookup || directory ? NULL : sift_preagg_v2_begin(&spec->plan, part->hdr.ngranules, &pa_budget);
	SiftDerivedPredicate predicate = sift_derived_predicate_begin(heap, spec->predicate);
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift preagg base granule");
	const SiftDictEnc **dicts = palloc0_array(const SiftDictEnc *, spec->plan.ncols);
	bool       *want = palloc0_array(bool, spec->plan.ncols);
	bool       *phys_want;
	PreaggPartInput input = {.base = base,.part = part,.remap = remap,.predicate = &predicate};
	bool        complete = true;

	*base_dict_ok = remap == NULL;
	if (has_lookup && !directory && lookup == NULL)
		goto cleanup;
	if ((desc->flags & SIFT_PART_FLAG_DV_SETTLED) && desc->dv_blk != InvalidBlockNumber)
	{
		uint16	   *grows = palloc_array(uint16, Max(part->hdr.ngranules, 1));

		for (uint32 g = 0; g < part->hdr.ngranules; g++)
			grows[g] = dir[g].nrows;
		input.dv = sift_dv_read(base->rel, desc, part_id, grows);
		if (dv_out != NULL && !has_lookup && !directory)
			*dv_out = input.dv;
	}
	for (int leaf = -1; (leaf = bms_next_member(spec->dict_leaves, leaf)) >= 0;)
	{
		const int phys = remap != NULL ? remap->phys[leaf] : leaf;

		if (phys >= 0 && !bms_is_member(leaf, spec->image_leaves))
			dicts[leaf] = sift_preagg_index_dictionary(base->rel, part, phys);
	}
	for (int leaf = 0; leaf < spec->plan.ncols; leaf++)
	{
		const SiftColDef *col = &base->store->schema->cols[leaf];

		want[leaf] = col->kind == SIFT_COLK_GROUP || col->parent >= 0 || bms_is_member(leaf, spec->input_leaves);
	}
	want_predicate(&input, want);
	phys_want = physical_columns(&input, want);
	if (spec->image_leaves != NULL)
		complete = build_image_dictionaries(&input, dir, spec->image_leaves, dicts, build);
	if (!complete)
	{
		*flags |= SIFT_DERIVED_HAS_WHERE_EXC;
		goto cleanup;
	}
	if (directory)
	{
		build_directory(index, &input, spec, desc, dir, want, phys_want, dicts, *base_dict_ok, build, cx);
		goto cleanup;
	}
	for (uint32 g = 0; g < part->hdr.ngranules; g++)
	{
		MemoryContext old = MemoryContextSwitchTo(cx);

		CHECK_FOR_INTERRUPTS();
		complete &= add_granule(pa, lookup, g, g, &dir[g], &input, spec, want, phys_want, dicts);
		build->base_rows_rescanned += dir[g].nrows;
		MemoryContextSwitchTo(old);
		MemoryContextReset(cx);
	}
	*dicts_out = dicts;
	if (!complete)
		*flags |= SIFT_DERIVED_HAS_WHERE_EXC;
	if (has_lookup)
	{
		sec->tag = SEC_DERIVED_LIST;
		sec->data = sift_derived_list_finish(lookup, part->hdr.ngranules, &sec->len);
	}
	else if (complete || spec->granularity == SIFT_PREAGG_GRANULE)
		sec->data = sift_preagg_v2_finish(pa, &sec->len);
cleanup:
	MemoryContextDelete(cx);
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
	bool		ok = false;

	if (!dv_settled || part->ndead == 0 || old == NULL || old->link.derived_gen == 0 ||
		(old->link.flags & (SIFT_DERIVED_HAS_WHERE_EXC | SIFT_DERIVED_BASE_DICT_REF)))
		return false;
	if (old->link.src_dv_gen == 0 && old->link.src_ndead != 0)
		return false;
	if (old->link.src_dv_gen != 0 &&
		(part->ndead < old->link.src_ndead || part->ndead - old->link.src_ndead > SIFT_PREAGG_DEAD_MAX))
		return false;
	if (old->link.src_dv_gen == 0 && part->ndead > SIFT_PREAGG_DEAD_MAX)
		return false;
	bpart = sift_part_open_desc(base->rel, part, part_id);
	if (base->store->host->build_col_remap != NULL &&
		base->store->host->build_col_remap(base->store, base->rel, bpart, CurrentMemoryContext) != NULL)
		return false;
	dir = sift_part_granule_dir(base->rel, bpart);
	grows = palloc_array(uint16, Max(bpart->hdr.ngranules, 1));
	for (uint32 g = 0; g < bpart->hdr.ngranules; g++)
		grows[g] = dir[g].nrows;
	if (old->link.src_dv_gen != 0)
	{
		SiftPart   *old_part = sift_part_open_desc(index, &old->part, SIFT_DERIVED_PART_ID);
		uint64		prev_len = 0;
		void	   *prev_bytes = sift_part_read_section(index, old_part, SEC_DELVEC, &prev_len);
		const SiftDvHeaderData *hdr;
		SiftDvHorizon hz;
		const char *why = NULL;

		if (prev_bytes == NULL || prev_len < sizeof(*hdr) || prev_len > PG_UINT32_MAX)
			return false;
		hdr = (const SiftDvHeaderData *) prev_bytes;
		if (hdr->part_gen != part->part_gen || hdr->dv_gen == 0 || hdr->dv_gen > old->link.src_dv_gen)
			return false;
		sift_dvd_horizon_open(&hz);
		prev_dv = sift_dvd_deserialize(prev_bytes, (uint32) prev_len, part->part_gen, hdr->dv_gen, grows, &hz.ops, &why);
		pfree(prev_bytes);
		if (prev_dv == NULL)
			return false;
	}
	dv = sift_dv_read(base->rel, part, part_id, grows);
	grans = palloc0_array(SiftPreaggDvGran, Max(dv->ndirty, 1));
	if (spec->predicate != NIL)
	{
		predicate = sift_derived_predicate_begin(heap, spec->predicate);
		pred_want = palloc0_array(bool, spec->plan.ncols);
		want_predicate(&(PreaggPartInput) {.base = base, .predicate = &predicate}, pred_want);
		pred_phys = physical_columns(&(PreaggPartInput) {.base = base, .part = bpart}, pred_want);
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

			read_ok = read_granule(&(PreaggPartInput) {.base = base, .part = bpart, .predicate = &predicate},
								   g, &dir[g], pred_want, pred_phys, cols, &selected);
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
		build->base_rows_rescanned += dir[g].nrows;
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
	const SiftDictEnc **dicts = NULL;
	const bool  dv_settled = (part->flags & SIFT_PART_FLAG_DV_SETTLED) != 0 && part->dv_blk != InvalidBlockNumber;
	SiftDerivedRecord record = {.link = {.src_gen = part->part_gen,.src_ndead = dv_settled ? part->ndead : 0,
		.src_dv_gen = dv_settled ? part->dv_gen : 0}};
	SiftSecInput sections[3] = {{.tag = SEC_PREAGG}};
	SiftSecInput *sec = &sections[0];
	SiftPartIn  in = {.part_id = SIFT_DERIVED_PART_ID,.level = part->level,.ncols = spec->plan.ncols,
		.nrows = part->nrows,.ngranules = part->ngranules,.sections = sections,.nsections = 1,.inline_extent_cap = -1};
	bool        base_dict_ok = true;
	const SiftDv *dv = NULL;

	if (source->patched)
	{
		record.link.flags |= SIFT_DERIVED_SRC_PATCHED;
		sift_derived_append(build, &record);
		return;
	}
	if (spec->granularity != SIFT_PREAGG_GRANULE && spec->lookup.decl == NULL &&
		try_fold_dv_delta(heap, index, base, spec, part, source->part_id, build))
		return;
	build_cube(heap, index, base, part, source->part_id, spec, &dicts, &base_dict_ok, &record.link.flags, build, sec, &dv);
	if (spec->granularity == SIFT_PREAGG_GRANULE)
		return;
	if (sec->data != NULL && sec->tag == SEC_PREAGG && spec->granularity != SIFT_PREAGG_GRANULE && in.ngranules > 1)
	{
		sec->data = merge_granules(index, &in, dicts, &sec->len);
		in.ngranules = 1;
	}
	if (sec->data != NULL)
	{
		if (spec->dict_leaves != NULL && spec->image_leaves == NULL && base_dict_ok &&
			(sec->tag == SEC_DERIVED_LIST || spec->granularity == SIFT_PREAGG_GRANULE))
			record.link.flags |= SIFT_DERIVED_BASE_DICT_REF;
		else if (spec->dict_leaves != NULL)
		{
			SiftPartBuf dictsec = sift_dicts_section(dicts, spec->plan.ncols, base->store->spec.compress_alg, NULL);

			if (dictsec.len > 0)
			{
				SIFT_INVARIANT(in.nsections < lengthof(sections), "append dictionaries to the pre-aggregate sections");
				sections[in.nsections++] = (SiftSecInput) {.tag = SEC_DICTS,.data = dictsec.data,.len = dictsec.len};
			}
		}
		if (dv != NULL && dv_settled && spec->lookup.decl == NULL &&
			!(record.link.flags & (SIFT_DERIVED_HAS_WHERE_EXC | SIFT_DERIVED_BASE_DICT_REF)))
		{
			uint32		dvlen = 0;
			char	   *dvdata = serialize_dv(dv, &dvlen);

			SIFT_INVARIANT(in.nsections < lengthof(sections), "append a delete vector to the pre-aggregate sections");
			sections[in.nsections++] = (SiftSecInput) {.tag = SEC_DELVEC, .data = dvdata, .len = dvlen};
		}
		write_payload(index, &in, &record, build);
	}
	sift_derived_append(build, &record);
}
