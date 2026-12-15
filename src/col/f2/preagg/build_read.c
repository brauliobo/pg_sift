/* check-memory: allow-allocs row buffers and decode allocations hold one base granule */
#include "postgres.h"

#include "access/sysattr.h"
#include "utils/memutils.h"

#include "col/f2/compact/hybrid.h"
#include "col/f2/del/delvec.h"
#include "col/f2/derived/derived.h"
#include "col/f2/part/format.h"
#include "col/f2/preagg/am.h"
#include "col/f2/preagg/build_read.h"
#include "col/f2/preagg/cd_stamp.h"
#include "col/f2/preagg/index_range.h"
#include "col/f2/preagg/stats_test.h"
#include "col/f2/store/schema.h"
#include "col/granule/int.h"
#include "core/memtrack.h"

static bool *
selected_rows(const SiftDerivedBase *base, const SiftDerivedPredicate *p, const SiftRowBuf *rb, bool *unknown)
{
	bool	   *selected;

	if (p->qual == NULL)
		return NULL;
	selected = palloc_array(bool, rb->n);
	for (int r = 0; r < rb->n && !*unknown; r++)
		selected[r] = sift_derived_predicate_pass(p, base, rb, r, unknown);
	return selected;
}

void
sift_preagg_want_predicate(const SiftPreaggPartInput *input, bool *want)
{
	const SiftF2Store *store = input->base->store;

	for (int bit = -1; (bit = bms_next_member(input->predicate->attrs, bit)) >= 0;)
	{
		const int	first = input->base->leaf[bit + FirstLowInvalidHeapAttributeNumber];
		const int	end = first + sift_f2_store_attr_leaves(store, store->leaf_attno[first]);

		for (int leaf = first; leaf < end; leaf++)
			want[leaf] = true;
	}
}

bool *
sift_preagg_physical_columns(const SiftPreaggPartInput *input, const bool *want)
{
	bool	   *phys_want = palloc0_array(bool, input->part->hdr.ncols);

	for (int leaf = 0; leaf < input->base->store->spec.ncols; leaf++)
		if (want[leaf])
		{
			const int	phys = input->remap != NULL ? input->remap->phys[leaf] : leaf;

			if (phys >= 0 && phys < input->part->hdr.ncols)
				phys_want[phys] = true;
		}
	return phys_want;
}

static bool
leaf_has_cd_patch(const SiftF2Store *store, const SiftColDeltaGranMap *gm, int leaf)
{
	int16		attnum;

	if (gm == NULL)
		return false;
	attnum = sift_f2_delta_attnum(store, leaf);
	return attnum > 0 && (gm->attnum_bloom & sift_cd_att_bit(attnum)) != 0;
}

/*
 * Fast-path unchanged part dictionary codes directly from the granule chunk, avoiding string
 * materialization and reverse dictionary lookups.
 */
static bool
try_passthrough_dcode(const SiftGranuleView *view, int phys, const SiftDictEnc *dict, SiftColIn *col, int n)
{
	const SiftChunkRef *ref;
	SiftGranuleDict gdict = {0};
	uint32	   *codes;
	bool	   *isnull;
	uint8	   *tags;

	if (dict == NULL || phys < 0 || phys >= view->hdr->nchunks - 1)
		return false;
	ref = &view->hdr->chunks[phys + 1];
	if ((ref->enc & SIFT_ENC_MASK) != SIFT_CENC_DICT_CODE || !(ref->enc & SIFT_ENC_PART_DICT))
		return false;
	if (sift_granule_chunk_len(view, phys) != n)
		return false;
	codes = palloc_array(uint32, Max(n, 1));
	isnull = palloc_array(bool, Max(n, 1));
	if (!sift_granule_str_codes(view, phys, codes, isnull, &gdict) || !gdict.part || gdict.n != dict->n)
		return false;
	col->dcode = codes;
	col->isnull = isnull;
	col->s = NULL;
	col->slen = NULL;
	if (ref->flags & (SIFT_CHUNK_HAS_OVERFLOW | SIFT_CHUNK_HAS_KINDS))
	{
		tags = palloc_array(uint8, Max(n, 1));
		sift_granule_tags(view, phys, tags);
		col->tag = tags;
	}
	else
		col->tag = NULL;
	return true;
}

static bool
encode_dictionaries(const SiftPreaggPartInput *input, const SiftPreaggIndexSpec *spec,
					const SiftGranuleView *view, const SiftColDeltaGranMap *gm,
					const SiftDictEnc *const *dicts, SiftPreaggImage *images,
					const bool *passthrough, SiftColIn *cols, int nrows, const bool *selected)
{
	const SiftF2Store *store = input->base->store;

	for (int leaf = -1; (leaf = bms_next_member(spec->dict_leaves, leaf)) >= 0;)
	{
		SiftColIn  *col = &cols[leaf];
		const uint32 *eoff = col->group1 ? cols[col->group1 - 1].eoff : NULL;
		const int	n = eoff != NULL ? eoff[nrows] - eoff[0] : nrows;

		if (bms_is_member(leaf, spec->image_leaves))
		{
			const bool	strip = !store->headerless && store->schema->cols[leaf].type == SIFT_COLT_BYTEA;

			Assert(eoff == NULL);
			if (!sift_preagg_image_codes(images, leaf, col, n, selected, strip, dicts[leaf]))
				return false;
			continue;
		}
		if (passthrough != NULL && passthrough[leaf])
		{
			const int	phys = input->remap != NULL ? input->remap->phys[leaf] : leaf;

			if (try_passthrough_dcode(view, phys, dicts[leaf], col, n))
				continue;
		}
		if (dicts[leaf] == NULL)
			return false;
		/* If we deferred decoding strings for passthrough, decode them now as a fallback. */
		if (col->s == NULL && n > 0 && passthrough != NULL && passthrough[leaf])
		{
			const int	phys = input->remap != NULL ? input->remap->phys[leaf] : leaf;
			SiftStrCell *sv = palloc_array(SiftStrCell, n);
			const char **sp = palloc_array(const char *, n);
			uint32	   *sl = palloc_array(uint32, n);
			bool	   *nv = palloc_array(bool, n);

			col->s = sp;
			col->slen = sl;
			col->isnull = nv;
			sift_granule_strs_range(view, phys, 0, n, sv);
			for (int r = 0; r < n; r++)
			{
				sp[r] = sv[r].p;
				sl[r] = sv[r].len;
				nv[r] = sv[r].isnull;
			}
			(void) gm;
		}
		SIFT_PREAGG_STAT_ADD(dict_reverse_lookups, 1);
		if ((col->dcode = sift_hybrid_encode_col_dcodes(dicts[leaf], col, n)) == NULL)
			return false;
	}
	return true;
}

static bool *
apply_dv_selection(const SiftDvGran *dg, uint16 nrows, bool *selected)
{
	if (dg != NULL)
	{
		uint64		dead[SIFT_DV_MASK_WORDS];

		if (sift_dv_mask64(dg, NULL, dead) > 0)
		{
			if (selected == NULL)
			{
				selected = palloc_array(bool, nrows);
				memset(selected, true, nrows * sizeof(bool));
			}
			for (int r = 0; r < nrows; r++)
				if ((dead[r >> 6] >> (r & 63)) & 1)
					selected[r] = false;
		}
	}
	return selected;
}

static int
count_selected(const bool *selected, int nrows)
{
	int			kept = 0;

	if (selected == NULL)
		return nrows;
	for (int r = 0; r < nrows; r++)
		kept += selected[r];
	return kept;
}

#ifdef SIFT_TESTING
static int
count_non_pred_leaves(int ncols, const bool *want, const bool *pred_want)
{
	int			n = 0;

	for (int c = 0; c < ncols; c++)
		if (want[c] && (pred_want == NULL || !pred_want[c]))
			n++;
	return n;
}
#endif

/*
 * Check which dictionary leaves can be decoded directly as part dictionary codes without
 * materializing strings in the row buffer.
 */
static bool *
compute_passthrough_leaves(const SiftPreaggPartInput *input, const SiftPreaggIndexSpec *spec,
						   const SiftGranuleView *view, const SiftColDeltaGranMap *gm,
						   const bool *want, const bool *pred_want, const SiftDictEnc *const *dicts)
{
	const SiftF2Store *store = input->base->store;
	const int	ncols = store->spec.ncols;
	bool	   *pass = NULL;

	if (spec == NULL || spec->dict_leaves == NULL || dicts == NULL)
		return NULL;
	for (int leaf = -1; (leaf = bms_next_member(spec->dict_leaves, leaf)) >= 0;)
	{
		const int	phys = input->remap != NULL ? input->remap->phys[leaf] : leaf;
		const SiftChunkRef *ref;

		if (!want[leaf] || (pred_want != NULL && pred_want[leaf]) ||
			bms_is_member(leaf, spec->image_leaves) || dicts[leaf] == NULL ||
			leaf_has_cd_patch(store, gm, leaf) ||
			phys < 0 || phys >= view->hdr->nchunks - 1)
			continue;
		if (input->remap != NULL && input->remap->num64_scale != NULL && input->remap->num64_scale[leaf] >= 0)
			continue;
		ref = &view->hdr->chunks[phys + 1];
		if ((ref->enc & SIFT_ENC_MASK) != SIFT_CENC_DICT_CODE || !(ref->enc & SIFT_ENC_PART_DICT))
			continue;
		if (pass == NULL)
			pass = palloc0_array(bool, ncols);
		pass[leaf] = true;
	}
	return pass;
}

bool
sift_preagg_read_granule(const SiftPreaggPartInput *input, const SiftPreaggIndexSpec *spec,
						 uint32 g, const SiftGranuleDesc *gd, const bool *want,
						 const bool *phys_want, const bool *pred_want, const bool *pred_phys,
						 const SiftDictEnc *const *dicts, SiftPreaggImage *images,
						 SiftColIn *cols, const bool **selection, int *nrows_out)
{
	const SiftDerivedBase *base = input->base;
	const SiftPart *part = input->part;
	const SiftPartSpec *layout = &base->store->spec;
	const SiftDvGran *dg = input->dv != NULL ? sift_dv_granule(input->dv, g) : NULL;
	const SiftColDeltaGranMap *gm = input->cd_map != NULL ? sift_col_delta_gran_map(input->cd_map, g) : NULL;
	const bool	two_stage = pred_want != NULL && pred_phys != NULL && input->predicate->qual != NULL;
	/* check-memory: allow the compressed buffer holds one base granule. */
	char	   *bytes = MemoryContextAllocHuge(CurrentMemoryContext, gd->data_len);
	SiftGranuleView view;
	bool		unknown = false;
	bool	   *selected = NULL;
	int			kept = gd->nrows;

	if (two_stage)
	{
		/* check-memory: allow the row buffer holds one base granule. */
		SiftRowBuf *pred_rb = sift_rowbuf_new(layout);
		bool	   *rem_want;
		bool	   *pass;
		bool		any_rem = false;

		sift_part_read_granule_into(base->rel, part, g, pred_phys, gd, bytes);
		SIFT_PREAGG_STAT_ADD(base_granules_decoded, 1);
		view = sift_granule_open_part(base->rel, part, bytes, gd->data_len, gd);
		sift_rowbuf_add_granule_cols(pred_rb, &view, layout, input->remap, 0, gd->nrows, pred_want);
		if (gm != NULL && !sift_preagg_cd_apply_rowbuf(pred_rb, base->store, gm, pred_want, gd->nrows))
			return false;
		selected = selected_rows(base, input->predicate, pred_rb, &unknown);
		if (unknown)
			return false;
		selected = apply_dv_selection(dg, gd->nrows, selected);
		kept = count_selected(selected, gd->nrows);
		if (kept == 0)
		{
			SIFT_PREAGG_STAT_ADD(pred_measure_decodes_skipped, count_non_pred_leaves(layout->ncols, want, pred_want));
			(void) sift_rowbuf_rows(pred_rb, cols, layout);
			*selection = selected;
			if (nrows_out != NULL)
				*nrows_out = 0;
			return true;
		}
		/* Some rows survived: read the full requested columns and decode only non-predicate columns. */
		sift_part_read_granule_into(base->rel, part, g, phys_want, gd, bytes);
		view = sift_granule_open_part(base->rel, part, bytes, gd->data_len, gd);
		pass = compute_passthrough_leaves(input, spec, &view, gm, want, NULL, dicts);
		rem_want = palloc0_array(bool, layout->ncols);
		for (int c = 0; c < layout->ncols; c++)
			if (want[c] && !pred_want[c] && (pass == NULL || !pass[c]))
			{
				rem_want[c] = true;
				any_rem = true;
			}
		/* If any remaining wanted leaf is a child of a group leaf, include its group leaf in rem_want. */
		if (any_rem && layout->parent != NULL)
			for (int c = 0; c < layout->ncols; c++)
				if (rem_want[c] && layout->parent[c] >= 0)
					rem_want[layout->parent[c]] = true;
		(void) sift_rowbuf_rows(pred_rb, cols, layout);
		if (any_rem)
		{
			/* check-memory: allow the row buffer holds one base granule. */
			SiftRowBuf *rem_rb = sift_rowbuf_new(layout);
			SiftColIn  *rem_cols = palloc_array(SiftColIn, layout->ncols);

			sift_rowbuf_add_granule_cols(rem_rb, &view, layout, input->remap, 0, gd->nrows, rem_want);
			if (gm != NULL && !sift_preagg_cd_apply_rowbuf(rem_rb, base->store, gm, rem_want, gd->nrows))
				return false;
			(void) sift_rowbuf_rows(rem_rb, rem_cols, layout);
			for (int c = 0; c < layout->ncols; c++)
				if (rem_want[c])
					cols[c] = rem_cols[c];
		}
		if (spec != NULL &&
			!encode_dictionaries(input, spec, &view, gm, dicts, images, pass, cols, gd->nrows, selected))
			return false;
		*selection = selected;
		if (nrows_out != NULL)
			*nrows_out = gd->nrows;
		return true;
	}
	{
		/* check-memory: allow the row buffer holds one base granule. */
		SiftRowBuf *rb = sift_rowbuf_new(layout);
		bool	   *pass;
		bool	   *decode_want = (bool *) want;

		sift_part_read_granule_into(base->rel, part, g, phys_want, gd, bytes);
		SIFT_PREAGG_STAT_ADD(base_granules_decoded, 1);
		view = sift_granule_open_part(base->rel, part, bytes, gd->data_len, gd);
		pass = compute_passthrough_leaves(input, spec, &view, gm, want, pred_want, dicts);
		if (pass != NULL)
		{
			decode_want = palloc_array(bool, layout->ncols);
			memcpy(decode_want, want, layout->ncols * sizeof(bool));
			for (int c = 0; c < layout->ncols; c++)
				if (pass[c])
					decode_want[c] = false;
		}
		sift_rowbuf_add_granule_cols(rb, &view, layout, input->remap, 0, gd->nrows, decode_want);
		if (gm != NULL && !sift_preagg_cd_apply_rowbuf(rb, base->store, gm, decode_want, gd->nrows))
			return false;
		(void) sift_rowbuf_rows(rb, cols, layout);
		selected = selected_rows(base, input->predicate, rb, &unknown);
		if (unknown)
			return false;
		selected = apply_dv_selection(dg, gd->nrows, selected);
		kept = count_selected(selected, gd->nrows);
		if (kept == 0 && input->predicate->qual != NULL)
			SIFT_PREAGG_STAT_ADD(pred_measure_decodes_unnecessary, count_non_pred_leaves(layout->ncols, want, pred_want));
		if (spec != NULL && kept > 0 &&
			!encode_dictionaries(input, spec, &view, gm, dicts, images, pass, cols, gd->nrows, selected))
			return false;
	}
	*selection = selected;
	if (nrows_out != NULL)
		*nrows_out = kept == 0 ? 0 : gd->nrows;
	return true;
}

static bool
batch_dv_cd_clean(Relation index, const SiftPreaggIndexSpec *spec, const SiftPreaggPartInput *input,
				  const SiftGranuleDesc *dir, const SiftDictEnc *const *dicts,
				  const SiftDerivedRecord *reuse, const SiftDv *prior_dv)
{
	const SiftDerivedPayloadRange range = sift_derived_payload_range(reuse);
	const uint32 start = range.logical_start;
	const uint32 stop = sift_derived_range_end(range);
	const bool	batch_dv = (reuse->link.flags & SIFT_DERIVED_BATCH_DV) != 0;
	SiftPart   *part = sift_part_open_desc(index, &reuse->part, SIFT_DERIVED_PART_ID);
	const SiftDv *reuse_dv;

	if (range.len == 0 || (batch_dv && start < range.physical_start))
		return false;
	if (!sift_preagg_dicts_match(index, reuse, part, spec, dicts))
		return false;
	if (batch_dv && sift_part_section(part, SEC_DELVEC) != NULL &&
		(uint64) (start - range.physical_start) + part->hdr.ngranules > input->part->hdr.ngranules)
		return false;
	reuse_dv = batch_dv ?
		sift_preagg_packed_dv(index, reuse, part, part->hdr.ngranules, part->hdr.nrows, dir + (start - range.physical_start)) :
		prior_dv;
	if (!batch_dv && reuse_dv != NULL)
		for (uint32 g = start; g < stop; g++)
			if (sift_dv_granule(reuse_dv, g) != NULL && sift_dv_granule(reuse_dv, g)->ndead > 0)
				return false;
	for (uint32 g = start; g < stop; g++)
		if (!sift_dv_granule_equal(reuse_dv, batch_dv ? sift_derived_range_slot(range, g) : g, input->dv, g))
			return false;
	return sift_preagg_cd_record_current(index, input->base, spec, reuse, input->cd_map, start, range.len);
}

#define PUSH_ITEM(arr, n, cap, type, val) \
	do { if ((n) == (cap)) { (cap) = Max((cap) * 2, 16); (arr) = (arr) ? repalloc_array((arr), type, (cap)) : palloc_array(type, (cap)); } (arr)[(n)++] = (val); } while (0)

void
sift_preagg_split_dirty_part(Relation index, const SiftDerivedBase *base, const SiftPreaggIndexSpec *spec,
							 const SiftDerivedSourcePart *source, int part_idx,
							 const SiftDerivedLedger *previous, uint32 resume_granule,
							 bool *prefix_stale, SiftPreaggSplitOut *out)
{
	const SiftPartDesc *desc = &source->part;
	int			pos = previous != NULL ? sift_derived_lower(previous, desc->part_gen) : 0;
	SiftDerivedRecord r;

	if (prefix_stale != NULL)
		*prefix_stale = false;
	if (previous == NULL || pos >= previous->n || sift_derived_get(previous, pos, &r)->link.src_gen != desc->part_gen)
	{
		PUSH_ITEM(out->dirty, out->ndirty, out->dirty_cap, SiftPreaggDirtyRange, ((SiftPreaggDirtyRange) {part_idx, 0, desc->ngranules, -1}));
		return;
	}
	if (resume_granule > 0)
	{
		int			scan = pos;
		uint32		pfx = 0;

		while (pfx < resume_granule && sift_derived_next_record(previous, desc->part_gen, &scan, &r))
		{
			if (r.granule != pfx)
				break;
			pfx += sift_derived_granule_span(&r);
		}
		if (pfx != resume_granule)
			resume_granule = 0;
		(void) sift_derived_get(previous, pos, &r);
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
	SiftDerivedRangeIter it;

	sift_derived_range_iter_init(&it, previous, desc->part_gen);
	while (sift_derived_range_iter_next(&it))
	{
		const SiftDerivedPayloadRange range = it.range;
		const uint32 r_end = sift_derived_range_end(range);
		bool		clean;

		r = it.record;
		clean = range.payload_id != 0 && !(r.link.flags & SIFT_DERIVED_GRANULE_PAYLOAD) &&
			range.len > 0 && r_end <= desc->ngranules &&
			batch_dv_cd_clean(index, spec, &input, dir, dicts, &r, prior_dv);
		if (range.logical_start > covered)
		{
			MemoryContextSwitchTo(outer);
			PUSH_ITEM(out->dirty, out->ndirty, out->dirty_cap, SiftPreaggDirtyRange, ((SiftPreaggDirtyRange) {part_idx, covered, range.logical_start, -1}));
			MemoryContextSwitchTo(tmp);
		}
		if (clean)
		{
			SiftDerivedRecord kept = r;
			kept.link.flags = (r.link.flags & ~SIFT_DERIVED_UNSETTLED_DV) | SIFT_DERIVED_BATCH_DV;
			MemoryContextSwitchTo(outer);
			PUSH_ITEM(out->carried, out->ncarried, out->carried_cap, SiftDerivedRecord, kept);
			MemoryContextSwitchTo(tmp);
		}
		else if (resume_granule > 0 && r_end <= resume_granule)
		{
			if (prefix_stale != NULL)
				*prefix_stale = true;
			MemoryContextSwitchTo(outer);
			PUSH_ITEM(out->deferred, out->ndeferred, out->deferred_cap, SiftDerivedRecord, r);
			MemoryContextSwitchTo(tmp);
		}
		else
		{
			int			prior_idx = -1;
			MemoryContextSwitchTo(outer);
			if (range.payload_id != 0 && !(r.link.flags & SIFT_DERIVED_GRANULE_PAYLOAD))
			{
				prior_idx = out->npriors;
				PUSH_ITEM(out->priors, out->npriors, out->priors_cap, SiftDerivedRecord, r);
			}
			PUSH_ITEM(out->dirty, out->ndirty, out->dirty_cap, SiftPreaggDirtyRange, ((SiftPreaggDirtyRange) {part_idx, range.logical_start, r_end, prior_idx}));
			MemoryContextSwitchTo(tmp);
		}
		covered = r_end;
	}
	MemoryContextSwitchTo(outer);
	if (covered < desc->ngranules)
		PUSH_ITEM(out->dirty, out->ndirty, out->dirty_cap, SiftPreaggDirtyRange, ((SiftPreaggDirtyRange) {part_idx, covered, desc->ngranules, -1}));
	MemoryContextDelete(tmp);
}
