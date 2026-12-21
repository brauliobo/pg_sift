/* check-memory: allow-allocs row buffers and decode allocations hold one base granule */
#include "postgres.h"

#include "access/sysattr.h"
#include "utils/memutils.h"

#include "col/f2/compact/hybrid.h"
#include "col/f2/del/delvec.h"
#include "col/f2/derived/derived.h"
#include "col/f2/part/format.h"
#include "col/f2/preagg/am.h"
#include "col/f2/lookup/build.h"
#include "col/f2/preagg/build_read.h"
#include "col/f2/preagg/build_stream.h"
#include "col/f2/preagg/cd_stamp.h"
#include "col/f2/preagg/delta.h"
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

bool
sift_preagg_dv_granule_newly_dead(const SiftDv *prior_dv, uint32 prior_slot,
								  const SiftDv *cur_dv, uint32 g, uint16 nrows,
								  uint16 *diff_buf, uint16 *ndiff_out)
{
	const SiftDvGran *pg = prior_dv != NULL ? sift_dv_granule(prior_dv, prior_slot) : NULL;
	const SiftDvGran *dg = cur_dv != NULL ? sift_dv_granule(cur_dv, g) : NULL;
	uint16		ndiff = 0;

	*ndiff_out = 0;
	if (dg == NULL || dg->ndead == 0)
		return pg == NULL || pg->ndead == 0;
	if (pg == NULL || pg->ndead == 0)
	{
		if (!sift_preagg_delta_ok(nrows, dg->ndead))
			return false;
		ndiff = (uint16) dg->ndead;
		memcpy(diff_buf, dg->rows, (Size) ndiff * sizeof(uint16));
		*ndiff_out = ndiff;
		return true;
	}
	if (dg->ndead == pg->ndead && memcmp(dg->rows, pg->rows, (Size) dg->ndead * sizeof(uint16)) == 0)
		return true;
	for (int i = 0, j = 0; i < dg->ndead || j < pg->ndead;)
	{
		if (j == pg->ndead || (i < dg->ndead && dg->rows[i] < pg->rows[j]))
		{
			if (ndiff >= SIFT_PREAGG_DEAD_MAX)
				return false;
			diff_buf[ndiff++] = dg->rows[i++];
		}
		else if (i < dg->ndead && dg->rows[i] == pg->rows[j])
		{
			i++;
			j++;
		}
		else
			return false;
	}
	if (ndiff > 0 && !sift_preagg_delta_ok(nrows, ndiff))
		return false;
	*ndiff_out = ndiff;
	return true;
}

bool
sift_preagg_dv_diff_excluded(const SiftPreaggPartInput *input, const SiftGranuleDesc *gd, uint32 g,
							 const SiftDv *prior_dv, uint32 prior_slot, const SiftDv *cur_dv,
							 const bool *pred_want, const bool *pred_phys, MemoryContext gran_cx)
{
	uint16		diff_buf[SIFT_PREAGG_DEAD_MAX];
	uint16		ndiff = 0;
	MemoryContext outer;
	SiftColIn  *cols;
	const bool *selected;
	SiftPreaggPartInput pred_in;
	bool		read_ok;
	bool		any_pass = false;

	if (input->predicate == NULL || input->predicate->qual == NULL)
		return false;
	if (!sift_preagg_dv_granule_newly_dead(prior_dv, prior_slot, cur_dv, g, gd->nrows, diff_buf, &ndiff))
		return false;
	if (ndiff == 0)
		return true;
	pred_in = *input;
	pred_in.dv = NULL;
	outer = MemoryContextSwitchTo(gran_cx);
	cols = palloc_array(SiftColIn, input->base->store->spec.ncols);
	read_ok = sift_preagg_read_granule(&pred_in, NULL, g, gd, pred_want, pred_phys, NULL, NULL, NULL, NULL,
									   cols, &selected, NULL);
	if (read_ok)
		for (int r = 0; r < ndiff; r++)
			if (selected == NULL || selected[diff_buf[r]])
			{
				any_pass = true;
				break;
			}
	MemoryContextSwitchTo(outer);
	MemoryContextReset(gran_cx);
	return read_ok && !any_pass;
}

static bool
leaf_has_cd_patch(const SiftF2Store *store, const SiftColDeltaGranMap *gm, int leaf)
{
	int16		attnum;

	if (gm == NULL)
		return false;
	attnum = sift_f2_delta_attnum(store, leaf);
	if (attnum > 0 && (gm->attnum_bloom & sift_cd_att_bit(attnum)) != 0)
		return true;
	if (store->spec.parent != NULL && store->spec.parent[leaf] >= 0)
	{
		attnum = sift_f2_delta_attnum(store, store->spec.parent[leaf]);
		if (attnum > 0 && (gm->attnum_bloom & sift_cd_att_bit(attnum)) != 0)
			return true;
	}
	/* GROUP_REPLACE patches are keyed under the owning attribute's first leaf. */
	attnum = sift_f2_delta_attnum(store, store->att_first[store->leaf_attno[leaf]]);
	if (attnum > 0 && (gm->attnum_bloom & sift_cd_att_bit(attnum)) != 0)
		return true;
	return false;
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

		if (bms_is_member(leaf, input->local_dicts))
		{
			const bool	strip = !store->headerless && store->schema->cols[leaf].type == SIFT_COLT_BYTEA;

			if (!sift_preagg_image_codes(images, leaf, col, n, eoff == NULL ? selected : NULL, strip, dicts[leaf]))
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
			bms_is_member(leaf, input->local_dicts) || dicts[leaf] == NULL ||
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

/* Loads the base part's dictionary of each dictionary leaf; returns the leaves the payload codes with a dictionary of its own built from the values it reads:
 * image leaves, and text leaves the part keeps no dictionary for (a part that encodes them as a prefix and a number) */
Bitmapset *
sift_preagg_part_dicts(Relation rel, const SiftPart *part, const SiftColRemap *remap, const SiftPreaggIndexSpec *spec,
					   const SiftDictEnc **dicts)
{
	Bitmapset  *local = bms_copy(spec->image_leaves);

	for (int leaf = -1; (leaf = bms_next_member(spec->dict_leaves, leaf)) >= 0;)
	{
		const int	phys = remap != NULL ? remap->phys[leaf] : leaf;

		if (phys >= 0 && !bms_is_member(leaf, local) &&
			(dicts[leaf] = sift_preagg_index_dictionary(rel, part, phys)) == NULL)
			local = bms_add_member(local, leaf);
	}
	return local;
}

bool
sift_preagg_add_granule(SiftPreaggBuild *pa, SiftPreaggStream *stream, SiftDerivedListBuild *lookup, uint32 g, uint32 slot, const SiftGranuleDesc *gd,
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
