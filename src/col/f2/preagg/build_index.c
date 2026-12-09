/* check-memory: allow-allocs row buffers and decode allocations hold one base granule */
#include "postgres.h"

#include "access/sysattr.h"
#include "executor/executor.h"
#include "miscadmin.h"
#include "optimizer/optimizer.h"
#include "utils/memutils.h"

#include "col/f2/compact/hybrid.h"
#include "col/f2/del/delvec.h"
#include "col/f2/lookup/build.h"
#include "col/f2/part/format.h"
#include "col/f2/preagg/am.h"
#include "core/memtrack.h"

typedef struct PreaggPredicate
{
	EState     *estate;
	ExprContext *context;
	ExprState  *qual;
	TupleTableSlot *slot;
	Bitmapset  *attrs;
} PreaggPredicate;

static PreaggPredicate
predicate_begin(Relation heap, List *quals)
{
	PreaggPredicate p = {0};

	if (quals == NIL)
		return p;
	p.estate = CreateExecutorState();
	p.context = GetPerTupleExprContext(p.estate);
	p.qual = ExecPrepareQual(quals, p.estate);
	p.slot = MakeSingleTupleTableSlot(RelationGetDescr(heap), &TTSOpsVirtual);
	memset(p.slot->tts_isnull, true, RelationGetDescr(heap)->natts * sizeof(bool));
	p.context->ecxt_scantuple = p.slot;
	pull_varattnos((Node *) quals, 1, &p.attrs);
	return p;
}

static bool *
selected_rows(const SiftDerivedBase *base, const PreaggPredicate *p, const SiftRowBuf *rb, bool *unknown)
{
	bool       *selected;

	if (p->qual == NULL)
		return NULL;
	selected = palloc_array(bool, rb->n);
	for (int r = 0; r < rb->n && !*unknown; r++)
	{
		ExecClearTuple(p->slot);
		ResetExprContext(p->context);
		for (int bit = -1; (bit = bms_next_member(p->attrs, bit)) >= 0;)
		{
			int         att = bit + FirstLowInvalidHeapAttributeNumber;
			int         leaf = base->leaf[att];

			p->slot->tts_isnull[att - 1] = sift_rowbuf_cell(rb, leaf, r).isnull;
			p->slot->tts_values[att - 1] = sift_derived_cell_datum(base, p->context->ecxt_per_tuple_memory,
																rb, r, leaf, TupleDescAttr(p->slot->tts_tupleDescriptor, att - 1), unknown);
		}
		ExecStoreVirtualTuple(p->slot);
		selected[r] = !*unknown && ExecQual(p->qual, p->context);
	}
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

static bool
encode_dictionaries(const SiftPreaggIndexSpec *spec, const SiftDictEnc *const *dicts, SiftColIn *cols, int nrows)
{
	for (int leaf = -1; (leaf = bms_next_member(spec->dict_leaves, leaf)) >= 0;)
	{
		SiftColIn  *col = &cols[leaf];
		const uint32 *eoff = col->group1 ? cols[col->group1 - 1].eoff : NULL;
		int         n = eoff != NULL ? eoff[nrows] - eoff[0] : nrows;

		if (dicts[leaf] == NULL)
			return false;
		col->dcode = sift_hybrid_encode_col_dcodes(dicts[leaf], col, n);
	}
	return true;
}

static bool
add_granule(SiftPreaggBuild *pa, SiftDerivedListBuild *lookup, uint32 g, const SiftGranuleDesc *gd, const SiftDerivedBase *base, const SiftPart *part,
			const SiftPreaggIndexSpec *spec, const PreaggPredicate *predicate, const SiftDvGran *dg, const bool *want, const bool *phys_want,
			const SiftColRemap *remap, const SiftDictEnc *const *dicts)
{
	const SiftPartSpec *layout = &base->store->spec;
	/* check-memory: allow the row buffer holds one base granule. */
	SiftRowBuf *rb = sift_rowbuf_new(layout);
	SiftColIn  *cols = palloc_array(SiftColIn, layout->ncols);
	/* check-memory: allow the compressed buffer holds one base granule. */
	char       *bytes = MemoryContextAllocHuge(CurrentMemoryContext, gd->data_len);
	SiftGranuleView view;
	bool        unknown = false;
	bool       *selected;

	sift_part_read_granule_into(base->rel, part, g, phys_want, gd, bytes);
	view = sift_granule_open_part(base->rel, part, bytes, gd->data_len, gd);
	sift_rowbuf_add_granule_cols(rb, &view, layout, remap, 0, gd->nrows, want);
	(void) sift_rowbuf_rows(rb, cols, layout);
	selected = selected_rows(base, predicate, rb, &unknown);
	if (!unknown && dg != NULL)
	{
		uint64		dead[SIFT_DV_MASK_WORDS];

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
	if (!unknown && encode_dictionaries(spec, dicts, cols, gd->nrows))
	{
		int         nrows = gd->nrows;

		if (selected != NULL)
		{
			int         kept = 0;

			for (int r = 0; r < nrows; r++)
				kept += selected[r];
			if (kept == 0)
				nrows = 0;
		}
		if (lookup != NULL)
		{
			sift_derived_list_add(lookup, g, cols, nrows, dicts, gd->data_len, selected);
			return true;
		}
		return sift_preagg_v2_add_selected(pa, g, cols, nrows, dicts, selected, gd->data_len);
	}
	if (pa != NULL)
		sift_preagg_v2_skip_granule(pa, g);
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

static void
build_cube(Relation heap, const SiftDerivedBase *base, const SiftPartDesc *desc, uint32 part_id,
		   const SiftPreaggIndexSpec *spec, const SiftDictEnc ***dicts_out, bool *base_dict_ok, uint32 *flags, SiftDerivedBuild *build, SiftSecInput *sec)
{
	SiftPart   *part = sift_part_open_desc(base->rel, desc, part_id);
	const SiftGranuleDesc *dir = sift_part_granule_dir(base->rel, part);
	const SiftColRemap *remap = base->store->host->build_col_remap != NULL ?
		base->store->host->build_col_remap(base->store, base->rel, part, CurrentMemoryContext) : NULL;
	const bool has_lookup = spec->lookup.decl != NULL;
	SiftPreaggBudget pa_budget = {.slack = SIFT_PAG_BUDGET_SLACK,.cap = Max(build->budget / 2, UINT64_C(65536))};
	SiftDerivedListBuild *lookup = has_lookup ? sift_derived_list_begin_on(&spec->lookup, spec->plan.ncols, &spec->plan, part->hdr.ngranules) : NULL;
	SiftPreaggBuild *pa = has_lookup ? NULL : sift_preagg_v2_begin(&spec->plan, part->hdr.ngranules, &pa_budget);
	PreaggPredicate predicate = predicate_begin(heap, spec->predicate);
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift preagg base granule");
	const SiftDictEnc **dicts = palloc0_array(const SiftDictEnc *, spec->plan.ncols);
	bool       *want = palloc0_array(bool, spec->plan.ncols);
	bool       *phys_want = palloc0_array(bool, part->hdr.ncols);
	SiftDv     *dv = NULL;
	bool        complete = true;

	*base_dict_ok = remap == NULL;
	if (has_lookup && lookup == NULL)
		return;
	if ((desc->flags & SIFT_PART_FLAG_DV_SETTLED) && desc->dv_blk != InvalidBlockNumber)
	{
		uint16	   *grows = palloc_array(uint16, Max(part->hdr.ngranules, 1));

		for (uint32 g = 0; g < part->hdr.ngranules; g++)
			grows[g] = dir[g].nrows;
		dv = sift_dv_read(base->rel, desc, part_id, grows);
	}
	for (int leaf = -1; (leaf = bms_next_member(spec->dict_leaves, leaf)) >= 0;)
	{
		const int phys = remap != NULL ? remap->phys[leaf] : leaf;

		if (phys >= 0)
			dicts[leaf] = sift_preagg_index_dictionary(base->rel, part, phys);
	}
	for (int leaf = 0; leaf < spec->plan.ncols; leaf++)
	{
		const SiftColDef *col = &base->store->schema->cols[leaf];

		want[leaf] = col->kind == SIFT_COLK_GROUP || col->parent >= 0 || bms_is_member(leaf, spec->input_leaves);
	}
	for (int bit = -1; (bit = bms_next_member(predicate.attrs, bit)) >= 0;)
		want[base->leaf[bit + FirstLowInvalidHeapAttributeNumber]] = true;
	for (int leaf = 0; leaf < spec->plan.ncols; leaf++)
		if (want[leaf])
		{
			const int phys = remap != NULL ? remap->phys[leaf] : leaf;

			if (phys >= 0 && phys < part->hdr.ncols)
				phys_want[phys] = true;
		}
	for (uint32 g = 0; g < part->hdr.ngranules; g++)
	{
		MemoryContext old = MemoryContextSwitchTo(cx);

		CHECK_FOR_INTERRUPTS();
		complete &= add_granule(pa, lookup, g, &dir[g], base, part, spec, &predicate,
								dv != NULL ? sift_dv_granule(dv, g) : NULL, want, phys_want, remap, dicts);
		build->base_rows_rescanned += dir[g].nrows;
		MemoryContextSwitchTo(old);
		MemoryContextReset(cx);
	}
	MemoryContextDelete(cx);
	if (predicate.estate != NULL)
	{
		ExecDropSingleTupleTableSlot(predicate.slot);
		FreeExecutorState(predicate.estate);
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
}

void
sift_preagg_index_part(Relation heap, Relation index, const SiftDerivedBase *base, const void *opaque,
					  const SiftPartDesc *part, uint32 part_id, SiftDerivedBuild *build)
{
	const SiftPreaggIndexSpec *spec = opaque;
	const SiftDictEnc **dicts = NULL;
	const bool  dv_settled = (part->flags & SIFT_PART_FLAG_DV_SETTLED) != 0 && part->dv_blk != InvalidBlockNumber;
	SiftDerivedRecord record = {.link = {.src_gen = part->part_gen,.src_ndead = dv_settled ? part->ndead : 0,
		.src_dv_gen = dv_settled ? part->dv_gen : 0}};
	SiftSecInput sections[2] = {{.tag = SEC_PREAGG}};
	SiftSecInput *sec = &sections[0];
	SiftPartIn  in = {.part_id = SIFT_DERIVED_PART_ID,.level = part->level,.ncols = spec->plan.ncols,
		.nrows = part->nrows,.ngranules = part->ngranules,.sections = sections,.nsections = 1,.inline_extent_cap = -1};
	bool        base_dict_ok = true;

	build_cube(heap, base, part, part_id, spec, &dicts, &base_dict_ok, &record.link.flags, build, sec);
	if (sec->data != NULL && sec->tag == SEC_PREAGG && spec->granularity != SIFT_PREAGG_GRANULE && in.ngranules > 1)
	{
		sec->data = merge_granules(index, &in, dicts, &sec->len);
		in.ngranules = 1;
	}
	if (sec->data != NULL)
	{
		in.part_gen = record.link.derived_gen = sift_manifest_new_gen(index, 1);
		if (spec->dict_leaves != NULL && base_dict_ok && (sec->tag == SEC_DERIVED_LIST || spec->granularity == SIFT_PREAGG_GRANULE))
			record.link.flags |= SIFT_DERIVED_BASE_DICT_REF;
		else if (spec->dict_leaves != NULL)
		{
			SiftPartBuf dictsec = sift_dicts_section(dicts, spec->plan.ncols, base->store->spec.compress_alg, NULL);

			if (dictsec.len > 0)
				{
				sections[1] = (SiftSecInput) {.tag = SEC_DICTS,.data = dictsec.data,.len = dictsec.len};
				in.nsections = lengthof(sections);
			}
		}
		record.part = sift_part_write(index, &in);
		sift_uncommitted_guard_track_part(&build->guard, &record.part, SIFT_DERIVED_PART_ID);
	}
	sift_derived_append(build, &record);
}
