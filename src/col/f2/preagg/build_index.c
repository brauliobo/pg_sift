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
#include "col/f2/part/format.h"
#include "col/f2/preagg/am.h"
#include "col/f2/preagg/build_stream.h"
#include "col/f2/preagg/delta.h"
#include "col/f2/preagg/engine.h"
#include "col/f2/preagg/index_range.h"
#include "col/f2/store/schema.h"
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
	const SiftF2Store *store = input->base->store;

	for (int bit = -1; (bit = bms_next_member(input->predicate->attrs, bit)) >= 0;)
	{
		const int first = input->base->leaf[bit + FirstLowInvalidHeapAttributeNumber];
		const int end = first + sift_f2_store_attr_leaves(store, store->leaf_attno[first]);

		for (int leaf = first; leaf < end; leaf++)
			want[leaf] = true;
	}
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
		MemoryContext old;

		want[c] = true;
		images[c].engine.cx = dict_cx;
		sift_part_buf_reserve(&images[c].bytes, 1);
		old = MemoryContextSwitchTo(dict_cx);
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
		uint64 image_bytes = 0;

		CHECK_FOR_INTERRUPTS();
		if (read_granule(input, g, &dir[g], want, phys_want, cols, &selected))
			for (int c = -1; complete && (c = bms_next_member(leaves, c)) >= 0;)
				complete = collect_images(&images[c], &cols[c], dir[g].nrows, selected, bytea_with_header(store, c));
		build->base_rows_rescanned += dir[g].nrows;
		MemoryContextSwitchTo(old);
		MemoryContextReset(cx);
		for (int c = -1; (c = bms_next_member(leaves, c)) >= 0;)
			image_bytes += images[c].bytes.cap;
		complete &= MemoryContextMemAllocated(dict_cx, false) + image_bytes <= SIFT_PAG_AGG_CAP;
	}
	MemoryContextDelete(cx);
	for (int c = -1; complete && (c = bms_next_member(leaves, c)) >= 0;)
	{
		const ImageDictionary *d = &images[c];
		const SiftPartDict image = {.n = d->engine.ngroups,.off = (uint32 *) d->offsets.data,.bytes = d->bytes.data};
		SiftDictEnc *sorted;

		complete = sift_preagg_sort_dictionary(&image, &sorted);
		dicts[c] = sorted;
	}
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
add_granule(SiftPreaggBuild *pa, SiftPreaggStream *stream, SiftDerivedListBuild *lookup, uint32 g, uint32 slot, const SiftGranuleDesc *gd,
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
	bool lookup_current;
} PackedPreaggSource;

static bool
same_granule_deletes(const SiftDv *left, const SiftDv *right, uint32 g)
{
	const SiftDvGran *a = left != NULL ? sift_dv_granule(left, g) : NULL;
	const SiftDvGran *b = right != NULL ? sift_dv_granule(right, g) : NULL;

	return a == b || (a != NULL && b != NULL && a->ndead == b->ndead &&
					  memcmp(a->rows, b->rows, a->ndead * sizeof(*a->rows)) == 0);
}

static bool
image_deletes_preserved(const SiftDv *old, const SiftDv *dv)
{
	for (int i = 0; old != NULL && i < old->ndirty; i++)
	{
		const SiftDvGran *a = &old->gran[i];
		const SiftDvGran *b = dv != NULL ? sift_dv_granule(dv, a->granule_id) : NULL;
		int row = 0;

		if (b == NULL)
			return false;
		for (int j = 0; j < b->ndead && row < a->ndead; j++)
			row += b->rows[j] == a->rows[row];
		if (row != a->ndead)
			return false;
	}
	return true;
}

static bool
same_dictionary(const SiftPartDict *stored, const SiftDictEnc *base)
{
	if (stored == NULL || base == NULL)
		return stored == NULL && base == NULL;
	if (stored->n != base->n)
		return false;
	for (uint32 i = 0; i < stored->n; i++)
	{
		const uint32 len = stored->off[i + 1] - stored->off[i];

		if (len != base->len[i] || memcmp(stored->bytes + stored->off[i], base->p[i], len) != 0)
			return false;
	}
	return true;
}

static PackedPreaggSource
packed_source(Relation index, const SiftDerivedRecord *old, const SiftPreaggIndexSpec *spec,
			  SiftDerivedListBuild *lookup, const SiftDictEnc *const *dicts)
{
	PackedPreaggSource source = {0};
	SiftPart *part;

	if (old == NULL || old->link.derived_gen == 0 || (old->link.flags & SIFT_DERIVED_GRANULE_PAYLOAD))
		return source;
	part = sift_part_open_desc(index, &old->part, SIFT_DERIVED_PART_ID);
	for (int leaf = -1; !(old->link.flags & SIFT_DERIVED_BASE_DICT_REF) &&
		 (leaf = bms_next_member(spec->dict_leaves, leaf)) >= 0;)
		if (!bms_is_member(leaf, spec->image_leaves) &&
			!same_dictionary(sift_part_dict_load(index, part, leaf, SIFT_DICT_KIND_STR), dicts[leaf]))
			return source;
	if (lookup != NULL)
	{
		source.lookup = sift_derived_list_open(index, part);
		source.preagg = source.lookup->preagg;
		source.lookup_current = sift_derived_list_build_current(lookup, source.lookup);
	}
	else
		source.preagg = sift_preagg_part_open(index, part);
	source.section = sift_part_view_section(index, part, sift_part_section(part, source.preagg->sec_tag));
	source.section += source.preagg->sec_base;
	return source;
}

static void
write_cube(Relation index, const SiftPreaggIndexSpec *spec, const PreaggPartInput *input,
		   const SiftDictEnc *const *dicts, const SiftGranuleDesc *dir, SiftSecInput sec,
		   const SiftPartDesc *desc, SiftDerivedRecord record, uint32 ng, uint64 rows, SiftDerivedBuild *build)
{
	const bool by_granule = spec->granularity == SIFT_PREAGG_GRANULE;
	SiftSecInput sections[3] = {sec};
	SiftPartIn in = {.part_id = SIFT_DERIVED_PART_ID,.level = desc->level,.ncols = spec->plan.ncols,
		.nrows = rows,.ngranules = !by_granule && sec.tag == SEC_PREAGG ? 1 : ng,
		.sections = sections,.nsections = 1,.inline_extent_cap = -1};
	in.granule_rows = input->part->hdr.granule_rows;
	record.part.ngranules = in.ngranules;
	if (sec.data != NULL)
	{
		if (spec->dict_leaves != NULL && spec->image_leaves == NULL && input->remap == NULL &&
			(sec.tag == SEC_DERIVED_LIST || by_granule))
			record.link.flags |= SIFT_DERIVED_BASE_DICT_REF;
		else if (spec->dict_leaves != NULL)
		{
			const SiftPartBuf dict = sift_dicts_section(dicts, spec->plan.ncols, input->base->store->spec.compress_alg, NULL);

			SIFT_INVARIANT(in.nsections < lengthof(sections), "append a dictionary to the cube sections");
			if (dict.len > 0)
				sections[in.nsections++] = (SiftSecInput) {.tag = SEC_DICTS,.data = dict.data,.len = dict.len};
		}
		if (record.granule == 0 && input->dv != NULL &&
			(by_granule || !(record.link.flags & (SIFT_DERIVED_HAS_WHERE_EXC | SIFT_DERIVED_BASE_DICT_REF))))
		{
			SiftSecInput dv = {.tag = SEC_DELVEC};

			if (by_granule)
			{
				SiftDvHorizon hz;

				sift_dvd_horizon_open(&hz);
				dv.data = sift_dvd_serialize_packed(input->dv, dir, &hz.ops, &dv.len);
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
	}
	sift_derived_append(build, &record);
}

static void
build_cube(Relation heap, Relation index, const SiftDerivedBase *base, const SiftPartDesc *desc, uint32 part_id,
		   const SiftPreaggIndexSpec *spec, SiftDerivedRecord record, uint32 first, uint32 end,
		   SiftDerivedBuild *build, SiftPreaggRange *range, SiftSecInput *out)
{
	SiftPart *part = sift_part_open_desc(base->rel, desc, part_id);
	const SiftGranuleDesc *dir = sift_part_granule_dir(base->rel, part);
	const SiftColRemap *remap = base->store->host->build_col_remap != NULL ?
		base->store->host->build_col_remap(base->store, base->rel, part, CurrentMemoryContext) : NULL;
	const bool has_lookup = spec->lookup.decl != NULL;
	const bool by_granule = spec->granularity == SIFT_PREAGG_GRANULE;
	const bool batch = by_granule && !has_lookup;
	const uint64 target = Min(Max(build->budget / 4, UINT64_C(65536)), SIFT_PAG_EXPLICIT_SLACK / 2);
	const SiftDerivedLedger *previous = by_granule ? build->previous : NULL;
	const SiftDerivedRecord *old = previous != NULL ? sift_derived_record(previous, desc->part_gen) : NULL;
	SiftDerivedPredicate predicate = sift_derived_predicate_begin(heap, spec->predicate);
	MemoryContext outer = CurrentMemoryContext;
	MemoryContext gran_cx = sift_mem_allocset_create(outer, "sift preagg base granule");
	MemoryContext prior_cx = sift_mem_allocset_create(outer, "sift preagg previous payload");
	MemoryContext batch_cx = range == NULL ? sift_mem_allocset_create(outer, "sift preagg payload") : outer;
	const SiftDictEnc **dicts = palloc0_array(const SiftDictEnc *, spec->plan.ncols);
	bool *want = palloc0_array(bool, spec->plan.ncols);
	bool *phys_want;
	PreaggPartInput input = {.base = base,.part = part,.remap = remap,.predicate = &predicate};
	const SiftDerivedRecord *prior_record = NULL;
	PackedPreaggSource prior = {0};
	const SiftDv *prior_dv = NULL;
	bool images_current = false;

	if ((desc->flags & SIFT_PART_FLAG_DV_SETTLED) && desc->dv_blk != InvalidBlockNumber)
	{
		uint16 *grows = palloc_array(uint16, Max(part->hdr.ngranules, 1));

		for (uint32 g = 0; g < part->hdr.ngranules; g++)
			grows[g] = dir[g].nrows;
		input.dv = sift_dv_read(base->rel, desc, part_id, grows);
	}
	if (old != NULL && previous->header.link_mode != SIFT_DERIVED_GRANULE_LINKS &&
		old->part.ngranules != part->hdr.ngranules)
		old = NULL;
	if (old != NULL && old->link.derived_gen != 0 && !(old->link.flags & SIFT_DERIVED_GRANULE_PAYLOAD))
	{
		SiftPart *prior_part = sift_part_open_desc(index, &old->part, SIFT_DERIVED_PART_ID);

		prior_dv = sift_preagg_packed_dv(index, old, prior_part, part->hdr.ngranules, part->hdr.nrows, dir);
		images_current = image_deletes_preserved(prior_dv, input.dv);
		for (int leaf = -1; images_current && (leaf = bms_next_member(spec->image_leaves, leaf)) >= 0;)
			dicts[leaf] = sift_preagg_index_dictionary(index, prior_part, leaf);
	}
	for (int leaf = -1; (leaf = bms_next_member(spec->dict_leaves, leaf)) >= 0;)
	{
		const int phys = remap != NULL ? remap->phys[leaf] : leaf;

		if (phys >= 0 && !bms_is_member(leaf, spec->image_leaves))
			dicts[leaf] = sift_preagg_index_dictionary(base->rel, part, phys);
	}
	for (int leaf = -1; (leaf = bms_next_member(spec->input_leaves, leaf)) >= 0;)
	{
		const int parent = base->store->schema->cols[leaf].parent;

		want[leaf] = true;
		if (parent >= 0)
			want[parent] = true;
	}
	want_predicate(&input, want);
	phys_want = physical_columns(&input, want);
	if (spec->image_leaves != NULL && !images_current && !build_image_dictionaries(&input, dir, spec->image_leaves, dicts, build))
	{
		record.link.flags |= SIFT_DERIVED_HAS_WHERE_EXC;
		record.granule = first;
		record.part.ngranules = end - first;
		sift_derived_append(build, &record);
		goto cleanup;
	}
	for (uint32 g = first; g < end;)
	{
		const uint32 start = g;
		SiftDerivedRecord batch_record = record;
		SiftSecInput sec = {.tag = SEC_PREAGG};
		SiftPreaggBudget budget = {.slack = SIFT_PAG_BUDGET_SLACK,
			.cap = batch ? 0 : has_lookup ? build->budget : build->budget / 2};
		SiftDerivedListBuild *lookup;
		SiftPreaggStream *stream;
		SiftPreaggBuild *pa;
		uint64 rows = 0;
		bool complete = true;

		MemoryContextSwitchTo(batch_cx);
		lookup = has_lookup ? sift_derived_list_begin_on_view(&spec->lookup, &spec->plan, end - start,
			build->lookup_view, by_granule, budget.cap) : NULL;
		stream = !by_granule && !has_lookup && end - first == part->hdr.ngranules ?
			sift_preagg_stream_begin(&spec->plan, &budget) : NULL;
		pa = has_lookup || stream != NULL ? NULL : sift_preagg_v2_begin(&spec->plan, batch ? Min(end - start, 16) : end - start, &budget);
		if (has_lookup && lookup == NULL)
			g = end;
		while (g < end)
		{
			const uint32 slot = g - start;

			CHECK_FOR_INTERRUPTS();
			if (batch)
				sift_preagg_v2_grow(pa, slot + 1);
			if (old != NULL && (spec->image_leaves == NULL || images_current))
			{
				const SiftDerivedRecord *r = sift_derived_granule_record(previous, desc->part_gen, g);

				if (r != prior_record)
				{
					MemoryContextReset(prior_cx);
					MemoryContextSwitchTo(prior_cx);
					prior = packed_source(index, r, spec, lookup, dicts);
					prior_record = r;
				}
			}
			MemoryContextSwitchTo(gran_cx);
			if (prior.preagg != NULL && same_granule_deletes(prior_dv, input.dv, g) &&
				(prior.lookup == NULL || prior.lookup_current ||
				 sift_derived_list_build_granule_current(lookup, prior.lookup, g - prior_record->granule)))
			{
				batch_record.link.flags |= prior_record->link.flags & SIFT_DERIVED_HAS_WHERE_EXC;
				if (lookup != NULL)
					complete &= sift_derived_list_copy_granule(lookup, prior.lookup, prior.section, g - prior_record->granule, slot, &dir[g]);
				else
					complete &= sift_preagg_v2_copy_granule(pa, index, prior.preagg, prior.section,
														 g - prior_record->granule, slot, &dir[g], NULL, NULL);
			}
			else
			{
				complete &= add_granule(pa, stream, lookup, g, slot, &dir[g], &input, spec, want, phys_want, dicts);
				build->base_rows_rescanned += dir[g].nrows;
			}
			rows += dir[g++].nrows;
			MemoryContextSwitchTo(batch_cx);
			MemoryContextReset(gran_cx);
			if ((!complete && stream != NULL) ||
				(batch && budget.used_exempt + budget.used[0] + budget.used[1] >= target))
				break;
		}
		if (!complete)
			batch_record.link.flags |= SIFT_DERIVED_HAS_WHERE_EXC;
		if (lookup != NULL)
		{
			sec.tag = SEC_DERIVED_LIST;
			sec.data = sift_derived_list_finish(lookup, g - start, &sec.len);
			batch_record.link.flags |= sift_derived_list_link_flags(sec.data);
		}
		else if (stream != NULL && complete)
			sec.data = sift_preagg_stream_finish(stream, &sec.len);
		else if (pa != NULL && (complete || by_granule))
			sec.data = sift_preagg_v2_finish_ng(pa, g - start, &sec.len);
		batch_record.granule = start;
		if (out != NULL)
		{
			range->flags = batch_record.link.flags;
			*out = sec;
		}
		else
			write_cube(index, spec, &input, dicts, dir, sec, desc, batch_record, g - start, rows, build);
		MemoryContextSwitchTo(outer);
		if (range == NULL)
			MemoryContextReset(batch_cx);
		if (!batch)
			break;
	}
cleanup:
	if (range == NULL)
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
	bool		ok = false;

	if (!dv_settled || part->ndead == 0 || old == NULL || old->link.derived_gen == 0 ||
		(old->link.flags & (SIFT_DERIVED_HAS_WHERE_EXC | SIFT_DERIVED_BASE_DICT_REF | SIFT_DERIVED_UNSETTLED_DV)))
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
	const SiftDerivedRecord *old = build->previous != NULL ? sift_derived_record(build->previous, part->part_gen) : NULL;
	const bool has_dv = part->dv_blk != InvalidBlockNumber;
	const bool unsettled = has_dv && !(part->flags & SIFT_PART_FLAG_DV_SETTLED);
	const bool by_granule = spec->granularity == SIFT_PREAGG_GRANULE;
	SiftDerivedRecord record = {.link = {.src_gen = part->part_gen,.src_ndead = unsettled || !has_dv ? 0 : part->ndead,
		.src_dv_gen = has_dv ? part->dv_gen : 0,.flags = unsettled ? SIFT_DERIVED_UNSETTLED_DV : 0}};

	if (source->patched)
	{
		record.link.flags |= SIFT_DERIVED_SRC_PATCHED;
		record.part.ngranules = by_granule ? part->ngranules : 0;
		sift_derived_append(build, &record);
		return;
	}
	if (unsettled && old != NULL && !(old->link.flags & (SIFT_DERIVED_SRC_PATCHED | SIFT_DERIVED_GRANULE_PAYLOAD)) &&
		(!by_granule || old->part.ngranules > 0) &&
		(old->link.src_dv_gen == 0 || (old->link.flags & SIFT_DERIVED_UNSETTLED_DV)) &&
		sift_preagg_index_source_current(index, old))
	{
		const SiftDerivedRecord *r = old;

		do
		{
			record.granule = r->granule;
			record.part = r->part;
			record.link.derived_gen = r->link.derived_gen;
			record.link.flags = SIFT_DERIVED_UNSETTLED_DV | (r->link.flags & ~SIFT_DERIVED_GLOBAL_MEMBER);
			sift_derived_append(build, &record);
			r++;
		} while (by_granule && r < build->previous->records + build->previous->n && r->link.src_gen == part->part_gen);
		return;
	}
	if (!by_granule && spec->lookup.decl == NULL &&
		try_fold_dv_delta(heap, index, base, spec, part, source->part_id, build))
		return;
	build_cube(heap, index, base, part, source->part_id, spec, record, 0, part->ngranules, build, NULL, NULL);
}

void
sift_preagg_write_granule_range(Relation heap, Relation index, const SiftDerivedBase *base,
							  const SiftDerivedSourcePart *source, const SiftPreaggIndexSpec *spec,
							  uint32 first, uint32 end, SiftDerivedBuild *build)
{
	SiftDerivedRecord record = {.link = {.src_gen = source->part.part_gen}};

	build_cube(heap, index, base, &source->part, source->part_id, spec, record, first, end, build, NULL, NULL);
}

const void *
sift_preagg_build_range(Relation heap, const SiftDerivedBase *base, const SiftDerivedSourcePart *source,
						 const SiftPreaggIndexSpec *spec, uint32 first, uint32 end, SiftDerivedBuild *build,
						 SiftPreaggRange *range)
{
	SiftSecInput sec = {.tag = SEC_PREAGG};
	*range = (SiftPreaggRange) {.ngranules = end - first};
	build_cube(heap, NULL, base, &source->part, source->part_id, spec, (SiftDerivedRecord) {0},
			   first, end, build, range, &sec);
	range->rows = build->base_rows_rescanned;
	range->len = sec.len;
	if (sec.data != NULL)
		range->format_flags = ((const SiftPreaggSecHdr *) sec.data)->flags;
	return sec.data;
}

void
sift_preagg_write_ranges(Relation index, const SiftDerivedSourcePart *source, const SiftPreaggIndexSpec *spec,
						  const SiftPreaggRange *ranges, int n, SiftPreaggRangeRead read, const void *arg, SiftDerivedBuild *build)
{
	const SiftPartDesc *part = &source->part;
	const bool by_granule = spec->granularity == SIFT_PREAGG_GRANULE;
	SiftDerivedRecord record = {.link = {.src_gen = part->part_gen}};
	bool complete = true;

	for (int i = 0; i < n; i++)
	{
		build->base_rows_rescanned += ranges[i].rows;
		record.link.flags |= ranges[i].flags;
		complete &= ranges[i].len != 0;
	}
	if (complete && (by_granule || !(record.link.flags & SIFT_DERIVED_HAS_WHERE_EXC)))
	{
		SiftSecInput sec = {.tag = SEC_PREAGG};

		sec.data = sift_preagg_merge_ranges(index, spec, ranges, n, read, arg, &sec.len);
		if (sec.data != NULL)
		{
			SiftPartIn in = {.part_id = SIFT_DERIVED_PART_ID,.level = part->level,.ncols = spec->plan.ncols,
				.nrows = part->nrows,.ngranules = by_granule ? part->ngranules : 1,
				.inline_extent_cap = -1,.sections = &sec,.nsections = 1};

			write_payload(index, &in, &record, build);
		}
	}
	sift_derived_append(build, &record);
}
