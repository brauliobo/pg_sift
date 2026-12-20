/* check-memory: allow-allocs transformation draft buffers are bounded by compaction source count and dict remap cap */
/*
 * col/f2/compact/transform_draft.c - capture compaction metadata into Format 2.3 transformation drafts.
 */
#include "core/host.h"
#include "core/bounds.h"
#include "core/catalog.h"
#include "core/catname.h"
#include "core/inspect.h"
#include "core/f2/col_delta/col_delta.h"
#include "core/steps.h"

#include "access/table.h"
#include "col/f2/compact/hybrid.h"
#include "col/f2/compact/transform_log.h"
#include "col/f2/derived/derived.h"
#include "col/f2/meta.h"
#include "col/f2/preagg/am.h"
#include "col/f2/scope/lineage.h"
#include "col/f2/store/store.h"

/* ---- Draft capture helpers ---- */

uint64
sift_transform_folded_bloom_cut(Relation rel, void *fold, uint64 *delta_cut)
{
	sift_phase_visit(sift_resource_id(col_preagg_compact_merge, folded_bloom_and_watermark_visits, count));
	uint64		bloom = 0;

	*delta_cut = 0;
	if (fold == NULL || sift_compact_fold == NULL)
		return 0;
	if (sift_compact_fold->folded_watermark != NULL)
		*delta_cut = sift_compact_fold->folded_watermark(fold);
	if (sift_compact_fold->folded_leaves != NULL)
	{
		const bool *leaves = sift_compact_fold->folded_leaves(fold);
		const SiftF2Store *store = sift_f2_store_open(rel);

		if (leaves != NULL && store != NULL)
			for (int c = 0; c < store->ncols; c++)
				if (leaves[c])
					bloom |= sift_cd_att_bit(sift_f2_delta_attnum(store, c));
	}
	return bloom;
}

static void
init_draft_src(SiftTransformPart *sp, const SiftPartDesc *d, uint32 ngranules, void *fold,
			   uint64 *expected_live, bool *all_settled_ok, bool *any_dv, bool *any_fold)
{
	const bool	has_dv = d->dv_blk != InvalidBlockNumber;
	const bool	settled = has_dv && (d->flags & SIFT_PART_FLAG_DV_SETTLED) != 0;
	const uint64 ndead = settled ? Min(d->ndead, d->nrows) : 0;

	if (has_dv && !settled)
		*all_settled_ok = false;
	sp->gen = d->part_gen;
	sp->rows = d->nrows;
	sp->ndead = ndead;
	sp->dv_gen = settled ? d->dv_gen : 0;
	sp->ngranules = ngranules;
	if (has_dv)
		sp->flags |= SIFT_XFORM_PART_HAS_DV;
	if (settled)
		sp->flags |= SIFT_XFORM_PART_DV_SETTLED;
	*expected_live += d->nrows - ndead;
	*any_dv |= ndead > 0;
	if (fold != NULL && sift_compact_fold != NULL && sift_compact_fold->folds_part(fold, d->part_gen))
	{
		sp->flags |= SIFT_XFORM_PART_FOLDED;
		sp->delta_digest = sift_compact_fold->folded_part_digest(fold, d->part_gen);
		*any_fold = true;
	}
}

static void
append_draft_dict(SiftPartBuf *dict_buf, SiftPartBuf *code_buf, uint32 src_idx, uint16 leaf,
				  const uint32 *cm, uint32 mn, bool identity)
{
	SiftTransformDict de = {.src_idx = src_idx, .dst_idx = 0, .leaf = leaf};

	if (identity)
		de.flags = SIFT_XFORM_DICT_IDENTITY;
	else if (cm != NULL && mn > 0 && code_buf->len + (uint64) mn * sizeof(uint32) <= SIFT_TRANSFORM_DICT_CAP)
	{
		de.flags = SIFT_XFORM_DICT_REMAPPED;
		de.ncodes = mn;
		de.code_off = (uint32) (code_buf->len / sizeof(uint32));
		sift_part_buf_append(code_buf, cm, (uint64) mn * sizeof(uint32));
	}
	else
		de.flags = SIFT_XFORM_DICT_UNAVAILABLE;
	sift_part_buf_append(dict_buf, &de, sizeof(de));
}

static void
coalesce_granule_runs(const struct SiftHybridOutGran *grans, uint32 ng, const SiftTransformPart *srcs,
					  bool pass_only, SiftTransformDraft *d)
{
	sift_phase_visit(sift_resource_id(col_compact_transform_log, coalesce_granule_runs_visits, count));
	SiftPartBuf rbuf = {0};

	for (uint32 g = 0; g < ng;)
	{
		if (pass_only && !grans[g].is_pass)
		{
			g++;
			continue;
		}
		const uint32 si = grans[g].src_part;
		const uint32 sg = grans[g].src_g;
		uint32		rflags = SIFT_XFORM_RUN_EXACT;
		uint32		cnt = 1;

		if (!grans[g].is_pass)
		{
			if (srcs[si].ndead > 0)
				rflags |= SIFT_XFORM_RUN_DV_EXCISED;
			if (srcs[si].flags & SIFT_XFORM_PART_FOLDED)
				rflags |= SIFT_XFORM_RUN_DELTA_FOLDED;
		}
		while (g + cnt < ng && (!pass_only || grans[g + cnt].is_pass) &&
			   grans[g + cnt].src_part == si && grans[g + cnt].src_g == sg + cnt)
		{
			uint32		nf = SIFT_XFORM_RUN_EXACT;

			if (!grans[g + cnt].is_pass)
			{
				if (srcs[si].ndead > 0)
					nf |= SIFT_XFORM_RUN_DV_EXCISED;
				if (srcs[si].flags & SIFT_XFORM_PART_FOLDED)
					nf |= SIFT_XFORM_RUN_DELTA_FOLDED;
			}
			if (nf != rflags)
				break;
			cnt++;
		}
		{
			SiftTransformRun run = {
				.src_idx = si, .src_first = sg, .dst_idx = 0, .dst_first = g, .count = cnt, .flags = rflags
			};

			sift_part_buf_append(&rbuf, &run, sizeof(run));
		}
		g += cnt;
	}
	d->runs = (SiftTransformRun *) rbuf.data;
	d->nruns = (uint32) (rbuf.len / sizeof(SiftTransformRun));
}

static void
finalize_draft_fold_state(SiftTransformDraft *d, Relation rel, void *fold,
						  const SiftPartBuf *dict_buf, const SiftPartBuf *code_buf, bool any_fold)
{
	sift_phase_visit(sift_resource_id(col_compact_transform_log, finalize_draft_fold_state_visits, count));
	if (any_fold)
	{
		uint64		cut = 0;
		uint64		bloom = sift_transform_folded_bloom_cut(rel, fold, &cut);

		d->flags |= SIFT_XFORM_F_DELTA_FOLDED;
		d->states = palloc0_array(SiftTransformState, 1);
		d->nstates = 1;
		d->states[0] = (SiftTransformState) {
			.src_idx = 0, .granule = UINT32_MAX, .delta_cut = cut, .delta_hash_lo = bloom,
			.flags = SIFT_XFORM_STATE_PART_FOLD
		};
	}
	d->dicts = (SiftTransformDict *) dict_buf->data;
	d->ndicts = (uint32) (dict_buf->len / sizeof(SiftTransformDict));
	d->codes = (uint32 *) code_buf->data;
	d->ncodes = (uint32) (code_buf->len / sizeof(uint32));
}

static void
finalize_draft_concat_runs(SiftTransformDraft *d, uint32 n)
{
	sift_phase_visit(sift_resource_id(col_compact_transform_log, finalize_draft_concat_runs_visits, count));
	uint32		out_g = 0;

	for (uint32 i = 0; i < n; i++)
		out_g += d->srcs[i].ngranules;
	if (d->nout != 1 || out_g != d->outs[0].ngranules)
		return;
	out_g = 0;
	d->runs = palloc0_array(SiftTransformRun, n);
	d->nruns = n;
	for (uint32 i = 0; i < n; i++)
	{
		d->runs[i] = (SiftTransformRun) {
			.src_idx = i, .src_first = 0, .dst_idx = 0, .dst_first = out_g,
			.count = d->srcs[i].ngranules, .flags = SIFT_XFORM_RUN_EXACT
		};
		out_g += d->srcs[i].ngranules;
	}
	d->flags |= SIFT_XFORM_F_EXACT_RUNS;
}

void
sift_transform_draft_capture_hybrid(SiftTransformDraft *d, const SiftHybridCtx *hx,
									const SiftHybridOutGran *grans, uint32 ng, uint64 nrows,
									bool concat, const SiftCompactResult *res, const SiftPartDesc *out_desc)
{
	sift_phase_visit(sift_resource_id(col_preagg_compact_merge, lineage_build_hybrid_visits, count));
	const int	n = hx->ngens;
	const int	nc = hx->spec->ncols;
	SiftPartBuf dict_buf = {0},
				code_buf = {0};
	uint64		expected_live = 0;
	bool		all_settled_ok = res->aborted_dropped == 0 && !hx->split;
	bool		any_dv = false,
				any_fold = false,
				all_grans_mapped = ng > 0;

	bool		want_dicts = false;

	sift_transform_preagg_caps(hx->rel, &want_dicts, NULL);

	sift_transform_draft_free(d);
	if (n <= 0 || out_desc == NULL)
		return;
	d->populated = true;
	d->part_id = hx->part_id;
	d->flags = SIFT_XFORM_F_COMPLETE_SRC | SIFT_XFORM_F_COMPLETE_DST;
	d->nsrc = (uint32) n;
	d->nout = 1;
	d->srcs = palloc0_array(SiftTransformPart, n);
	d->outs = palloc0_array(SiftTransformPart, 1);
	d->outs[0] = (SiftTransformPart) {
		.gen = out_desc->part_gen, .rows = nrows, .ndead = out_desc->ndead, .ngranules = ng
	};
	for (int i = 0; i < n; i++)
	{
		bool		src_dict_id = want_dicts;

		init_draft_src(&d->srcs[i], &hx->in[i].d, hx->in[i].ngranules, hx->fold,
					   &expected_live, &all_settled_ok, &any_dv, &any_fold);
		if (want_dicts)
		{
			SIFT_FIXED_WALK(cwalk, nc);
			for (int c = 0; c < nc; c++)
			{
				SIFT_WALK_STEP(cwalk);
				if (hx->spec->kinds[c] == SIFT_CELL_STR)
				{
					bool		id = hx->dp.map_identity[i * nc + c];

					if (!id)
						src_dict_id = false;
					append_draft_dict(&dict_buf, &code_buf, (uint32) i, (uint16) c,
									  hx->dp.code_map[i * nc + c], hx->dp.map_n[i * nc + c], id);
				}
			}
		}
		if (src_dict_id)
			d->srcs[i].flags |= SIFT_XFORM_PART_DICT_IDENTITY;
	}
	if (all_settled_ok && nrows == expected_live)
		d->flags |= SIFT_XFORM_F_WHOLE_UNION;
	if (any_dv)
		d->flags |= SIFT_XFORM_F_DV_EXCISED;
	if (res->aborted_dropped > 0)
		d->flags |= SIFT_XFORM_F_ABORTED_REMOVED;
	finalize_draft_fold_state(d, hx->rel, hx->fold, &dict_buf, &code_buf, any_fold);
	for (uint32 g = 0; g < ng; g++)
		if (!grans[g].is_pass && !grans[g].has_lineage_src)
		{
			all_grans_mapped = false;
			break;
		}
	if (all_grans_mapped)
	{
		coalesce_granule_runs(grans, ng, d->srcs, false, d);
		d->flags |= SIFT_XFORM_F_EXACT_RUNS;
	}
	else if (concat && (d->flags & SIFT_XFORM_F_WHOLE_UNION))
		finalize_draft_concat_runs(d, (uint32) n);
	else if (ng > 0)
	{
		coalesce_granule_runs(grans, ng, d->srcs, true, d);
		if (d->nruns > 0)
			d->flags |= SIFT_XFORM_F_PARTIAL_RUNS;
	}
}

static bool
code_map_identity(const uint32 *map, uint32 n)
{
	sift_phase_visit(sift_resource_id(col_preagg_compact_merge, code_map_is_identity_visits, count));
	if (map == NULL)
		return true;
	for (uint32 i = 0; i < n; i++)
		if (map[i] != i)
			return false;
	return true;
}

void
sift_transform_draft_capture_full(SiftTransformDraft *d, Relation rel, const SiftPartSpec *spec,
								  const SiftPartDesc *const *at, const uint32 *src_ngranules, int ngens,
								  const SiftDictMerge *dm, void *fold, bool whole_parts, bool concat,
								  const SiftPartDesc *out_desc, uint64 out_nrows)
{
	sift_phase_visit(sift_resource_id(col_preagg_compact_merge, lineage_build_full_visits, count));
	const int	nc = spec->ncols;
	SiftPartBuf dict_buf = {0},
				code_buf = {0};
	uint64		expected_live = 0;
	bool		all_settled_ok = whole_parts;
	bool		any_dv = false,
				any_fold = false;

	bool		want_dicts = false;

	sift_transform_preagg_caps(rel, &want_dicts, NULL);

	sift_transform_draft_free(d);
	if (ngens <= 0 || out_desc == NULL)
		return;
	d->populated = true;
	d->flags = SIFT_XFORM_F_COMPLETE_SRC | SIFT_XFORM_F_COMPLETE_DST;
	d->nsrc = (uint32) ngens;
	d->nout = 1;
	d->srcs = palloc0_array(SiftTransformPart, ngens);
	d->outs = palloc0_array(SiftTransformPart, 1);
	d->outs[0] = (SiftTransformPart) {
		.gen = out_desc->part_gen, .rows = out_nrows, .ndead = out_desc->ndead, .ngranules = out_desc->ngranules
	};
	for (int i = 0; i < ngens; i++)
	{
		bool		src_dict_id = want_dicts;

		init_draft_src(&d->srcs[i], at[i], src_ngranules[i], fold,
					   &expected_live, &all_settled_ok, &any_dv, &any_fold);
		if (want_dicts)
		{
			SIFT_FIXED_WALK(cwalk, nc);
			for (int c = 0; c < nc; c++)
			{
				SIFT_WALK_STEP(cwalk);
				if (dm != NULL && dm->dict[c].n > 0)
				{
					const SiftCodeMap *cm = &dm->map[i * dm->ncols + c];
					bool		id = code_map_identity(cm->to, cm->n);

					if (!id)
						src_dict_id = false;
					append_draft_dict(&dict_buf, &code_buf, (uint32) i, (uint16) c, cm->to, cm->n, id);
				}
				else if (spec->kinds[c] == SIFT_CELL_STR)
				{
					src_dict_id = false;
					append_draft_dict(&dict_buf, &code_buf, (uint32) i, (uint16) c, NULL, 0, false);
				}
			}
		}
		if (src_dict_id)
			d->srcs[i].flags |= SIFT_XFORM_PART_DICT_IDENTITY;
	}
	if (all_settled_ok && out_nrows == expected_live)
		d->flags |= SIFT_XFORM_F_WHOLE_UNION;
	if (any_dv)
		d->flags |= SIFT_XFORM_F_DV_EXCISED;
	finalize_draft_fold_state(d, rel, fold, &dict_buf, &code_buf, any_fold);
	if (concat && (d->flags & SIFT_XFORM_F_WHOLE_UNION))
		finalize_draft_concat_runs(d, (uint32) ngens);
}

void *
sift_transform_capture_inline_full(SiftTransformDraft *d, MemoryContext cx, Relation rel,
								   const SiftPartSpec *spec, const SiftPartDesc *const *at,
								   const uint32 *src_ngranules, int ngens, const SiftDictMerge *dm,
								   void *fold, bool whole_parts, bool concat, uint64 part_gen,
								   uint64 out_nrows, uint64 *len_out)
{
	uint32		ng = out_nrows > 0 ? (uint32) ((out_nrows + sift_f2_granule_rows() - 1) / sift_f2_granule_rows()) : 0;
	SiftPartDesc tmp = {.part_gen = part_gen, .ngranules = ng};
	MemoryContext prev = MemoryContextSwitchTo(cx);
	bool		granule_only = false;

	sift_transform_draft_capture_full(d, rel, spec, at, src_ngranules, ngens, dm, fold, whole_parts, concat, &tmp, out_nrows);
	MemoryContextSwitchTo(prev);
	sift_transform_preagg_caps(rel, NULL, &granule_only);
	if (granule_only && !(d->flags & SIFT_XFORM_F_EXACT_RUNS))
	{
		d->embedded = true;
		*len_out = 0;
		return NULL;
	}
	return sift_transform_encode_inline(d, ng, len_out);
}

static int
desc_by_key_cmp(const void *a, const void *b)
{
	const SiftPartDesc *x = *(const SiftPartDesc *const *) a;
	const SiftPartDesc *y = *(const SiftPartDesc *const *) b;

	return memcmp(x->key_lo, y->key_lo, SIFT_BOUND_BYTES);
}

void
sift_transform_draft_add_folds(SiftTransformDraft *d, const SiftLineageFoldBuf *fold_buf)
{
	sift_phase_visit(sift_resource_id(col_compact_transform_log, draft_add_folds_visits, count));
	if (d == NULL || fold_buf == NULL)
		return;
	if (fold_buf->overflow)
	{
		d->fold_overflow = true;
		return;
	}
	if (fold_buf->n == 0)
		return;
	d->nfolded_del = fold_buf->ndel;
	d->nfolded_upd = fold_buf->nupd;
	{
		const uint32 old_nc = d->ncorrections;
		const uint32 old_pb = d->corr_payload_bytes;
		const uint32 add_pb = fold_buf->n * (uint32) sizeof(SiftTransformFoldPayload);

		d->ncorrections = old_nc + fold_buf->n;
		d->corrs = d->corrs != NULL
			? repalloc_array(d->corrs, SiftTransformCorrection, d->ncorrections)
			: palloc0_array(SiftTransformCorrection, d->ncorrections);
		d->corr_payload_bytes = old_pb + add_pb;
		d->corr_payload = d->corr_payload != NULL
			? repalloc(d->corr_payload, d->corr_payload_bytes)
			: palloc0(d->corr_payload_bytes);
		for (uint32 i = 0; i < fold_buf->n; i++)
		{
			const SiftLineageFoldedRow *fr = &fold_buf->rows[i];
			SiftTransformFoldPayload pl = {
				.tid = fr->tid, .old_row = fr->old_row, .row_flags = fr->flags
			};
			uint32		off = old_pb + i * (uint32) sizeof(SiftTransformFoldPayload);

			memcpy(d->corr_payload + off, &pl, sizeof(pl));
			d->corrs[old_nc + i] = (SiftTransformCorrection) {
				.consumer_identity = 0,
				.source_gen = fr->old_gen,
				.src_granule = fr->old_granule,
				.dst_idx = 0,
				.dst_granule = 0,
				.kind = (fr->flags & SIFT_LINEAGE_ROW_DELTA) ? SIFT_XFORM_CORR_SIGNED : SIFT_XFORM_CORR_DELETE,
				.flags = fr->flags,
				.payload_off = off,
				.payload_len = (uint32) sizeof(pl)
			};
		}
	}
	if (!d->fold_overflow)
		d->flags |= SIFT_XFORM_F_COMPLETE_CORR;
}

void
sift_transform_draft_capture_generic(SiftTransformDraft *d, Relation rel, uint64 part_id,
									 const char *inputs, Size stride, int nold,
									 const SiftPartDesc *outputs, int nnew,
									 bool pure_granule_order, uint64 dead_dropped,
									 uint64 aborted_dropped, bool folded_deltas,
									 const SiftLineageFoldBuf *fold_buf)
{
	sift_phase_visit(sift_resource_id(col_compact_transform_log, draft_capture_generic_visits, count));
	const SiftPartDesc **ordered;
	uint64		sum_rows = 0,
				out_rows = 0;

	sift_transform_draft_free(d);
	if (nold <= 0)
		return;
	ordered = palloc_array(const SiftPartDesc *, nold);
	for (int i = 0; i < nold; i++)
		ordered[i] = (const SiftPartDesc *) (inputs + i * stride);
	if (pure_granule_order && nold > 1)
		qsort(ordered, nold, sizeof(ordered[0]), desc_by_key_cmp);

	d->populated = true;
	d->part_id = part_id;
	d->flags = SIFT_XFORM_F_COMPLETE_SRC | SIFT_XFORM_F_COMPLETE_DST;
	d->nsrc = (uint32) nold;
	d->nout = (uint32) nnew;
	d->srcs = palloc0_array(SiftTransformPart, nold);
	for (int i = 0; i < nold; i++)
	{
		bool		settled = ordered[i]->dv_blk != InvalidBlockNumber && (ordered[i]->flags & SIFT_PART_FLAG_DV_SETTLED);

		d->srcs[i] = (SiftTransformPart) {
			.gen = ordered[i]->part_gen,
			.rows = ordered[i]->nrows,
			.ndead = ordered[i]->ndead,
			.dv_gen = settled ? ordered[i]->dv_gen : 0,
			.ngranules = ordered[i]->ngranules,
			.flags = SIFT_XFORM_PART_DICT_IDENTITY | (settled ? SIFT_XFORM_PART_DV_SETTLED | SIFT_XFORM_PART_HAS_DV : 0)
		};
		sum_rows += ordered[i]->nrows - Min(ordered[i]->nrows, ordered[i]->ndead);
	}
	if (nnew > 0)
	{
		d->outs = palloc0_array(SiftTransformPart, nnew);
		for (int i = 0; i < nnew; i++)
		{
			d->outs[i] = (SiftTransformPart) {
				.gen = outputs[i].part_gen,
				.rows = outputs[i].nrows,
				.ndead = outputs[i].ndead,
				.ngranules = outputs[i].ngranules
			};
			out_rows += outputs[i].nrows;
		}
	}
	if (aborted_dropped == 0 && out_rows == sum_rows)
		d->flags |= SIFT_XFORM_F_WHOLE_UNION;
	if (dead_dropped > 0)
		d->flags |= SIFT_XFORM_F_DV_EXCISED;
	if (aborted_dropped > 0)
		d->flags |= SIFT_XFORM_F_ABORTED_REMOVED;
	if (folded_deltas)
		d->flags |= SIFT_XFORM_F_DELTA_FOLDED;
	if (pure_granule_order && nnew == 1)
	{
		uint32		sum_g = 0;

		for (int i = 0; i < nold; i++)
			sum_g += d->srcs[i].ngranules;
		if (sum_g == d->outs[0].ngranules && sum_g > 0)
			finalize_draft_concat_runs(d, (uint32) nold);
	}
	sift_transform_draft_add_folds(d, fold_buf);
	pfree(ordered);
}

SiftTransformDraft
sift_transform_draft_clone(const SiftTransformDraft *src)
{
	sift_phase_visit(sift_resource_id(col_compact_transform_log, draft_clone_visits, count));
	SiftTransformDraft dst = *src;

	dst.srcs = src->nsrc > 0 && src->srcs != NULL ? memcpy(palloc((Size) src->nsrc * sizeof(*dst.srcs)), src->srcs, (Size) src->nsrc * sizeof(*dst.srcs)) : NULL;
	dst.outs = src->nout > 0 && src->outs != NULL ? memcpy(palloc((Size) src->nout * sizeof(*dst.outs)), src->outs, (Size) src->nout * sizeof(*dst.outs)) : NULL;
	dst.runs = src->nruns > 0 && src->runs != NULL ? memcpy(palloc((Size) src->nruns * sizeof(*dst.runs)), src->runs, (Size) src->nruns * sizeof(*dst.runs)) : NULL;
	dst.states = src->nstates > 0 && src->states != NULL ? memcpy(palloc((Size) src->nstates * sizeof(*dst.states)), src->states, (Size) src->nstates * sizeof(*dst.states)) : NULL;
	dst.dicts = src->ndicts > 0 && src->dicts != NULL ? memcpy(palloc((Size) src->ndicts * sizeof(*dst.dicts)), src->dicts, (Size) src->ndicts * sizeof(*dst.dicts)) : NULL;
	dst.codes = src->ncodes > 0 && src->codes != NULL ? memcpy(palloc((Size) src->ncodes * sizeof(*dst.codes)), src->codes, (Size) src->ncodes * sizeof(*dst.codes)) : NULL;
	dst.corrs = src->ncorrections > 0 && src->corrs != NULL ? memcpy(palloc((Size) src->ncorrections * sizeof(*dst.corrs)), src->corrs, (Size) src->ncorrections * sizeof(*dst.corrs)) : NULL;
	dst.corr_payload = src->corr_payload_bytes > 0 && src->corr_payload != NULL ? memcpy(palloc(src->corr_payload_bytes), src->corr_payload, src->corr_payload_bytes) : NULL;
	return dst;
}

void
sift_transform_draft_free(SiftTransformDraft *d)
{
	if (d == NULL)
		return;
	if (d->srcs != NULL)
		pfree(d->srcs);
	if (d->outs != NULL)
		pfree(d->outs);
	if (d->runs != NULL)
		pfree(d->runs);
	if (d->states != NULL)
		pfree(d->states);
	if (d->dicts != NULL)
		pfree(d->dicts);
	if (d->codes != NULL)
		pfree(d->codes);
	if (d->corrs != NULL)
		pfree(d->corrs);
	if (d->corr_payload != NULL)
		pfree(d->corr_payload);
	memset(d, 0, sizeof(*d));
}

static bool
preagg_index_needs_str_dicts(Relation idx)
{
	sift_phase_visit(sift_resource_id(col_compact_transform_log, preagg_index_needs_str_dicts_visits, count));
	if (idx->rd_options != NULL)
	{
		const SiftPreaggIndexOptions *o = (const SiftPreaggIndexOptions *) idx->rd_options;

		if (o->measures != 0 || o->sketches != 0 || o->unnest != 0 ||
			o->dims != 0 || o->list_lookup != 0 || o->element_enum != 0)
			return true;
	}
	for (int a = 0; a < idx->rd_att->natts; a++)
		if (!TupleDescAttr(idx->rd_att, a)->attbyval || idx->rd_index->indkey.values[a] <= 0)
			return true;
	return false;
}

void
sift_transform_preagg_caps(Relation rel, bool *need_str_dicts, bool *granule_only)
{
	const Oid	am = sift_catalog()->preagg_am;
	const Oid	baseoid = RelationGetRelid(rel);
	Relation	heap = rel->rd_index != NULL ?
		table_open(sift_rel_must_exist(rel->rd_index->indrelid), AccessShareLock) : rel;
	List	   *indexes = RelationGetIndexList(heap);
	bool		needs = false,
				gonly = true,
				found = false;

	SIFT_LINEAR_WALK(walk, list_length(indexes));
	foreach_oid(oid, indexes)
	{
		Relation	idx;

		bool		busy = false;

		SIFT_WALK_STEP(walk);
		if (sift_relid_relam(oid) != am)
			continue;
		if (rel->rd_index != NULL && sift_derived_base_oid(heap, oid) != baseoid)
			continue;
		idx = sift_try_index_open_nowait(oid, AccessShareLock, &busy);
		if (idx == NULL)
		{
			if (busy) { found = true; gonly = false; needs = true; }
			continue;
		}
		found = true;
		if (sift_preagg_index_granularity(idx) != SIFT_PREAGG_GRANULE)
			gonly = false;
		if (!needs && preagg_index_needs_str_dicts(idx))
			needs = true;
		index_close(idx, AccessShareLock);
	}
	list_free(indexes);
	if (rel->rd_index != NULL)
		table_close(heap, AccessShareLock);
	if (need_str_dicts != NULL)
		*need_str_dicts = needs;
	if (granule_only != NULL)
		*granule_only = found && gonly;
}

bool
sift_transform_inline_ok(Relation rel, bool need_bridge, const char *inputs, Size stride, int nold)
{
	sift_phase_visit(sift_resource_id(col_compact_transform_log, inline_ok_visits, count));
	SiftColMetaPageData meta;
	SiftManifestScopeRef ref;

	if (need_bridge || !sift_transform_has_preagg(rel))
		return false;
	meta = sift_col_meta_read(rel);
	if (meta.common.compat_flags & SIFT_F24_LOGICAL_LINEAGE)
		return false;
	if (sift_transform_find_lineage_ref(rel, &meta, &ref))
		return false;
	for (int i = 0; i < nold; i++)
	{
		const SiftPartDesc *d = (const SiftPartDesc *) (inputs + i * stride);

		if (BlockNumberIsValid(d->header_blk))
		{
			SiftPart   *p = sift_part_open(rel, d->header_blk, d->part_gen, 0);

			if (sift_part_section(p, SEC_TRANSFORM_EVENT) != NULL)
				return false;
		}
	}
	return true;
}

int
sift_transform_collect_inline_inputs(Relation rel, const char *inputs, Size stride, int nold,
									 SiftTransformDraft **out_drafts)
{
	sift_phase_visit(sift_resource_id(col_compact_transform_log, collect_inline_inputs_visits, count));
	SiftTransformRootView rv = {0};
	bool		has_root = sift_transform_read_root(rel, &rv);
	SiftTransformDraft *list = NULL;
	int			n = 0;

	*out_drafts = NULL;
	for (int i = 0; i < nold; i++)
	{
		const SiftPartDesc *d = (const SiftPartDesc *) (inputs + i * stride);
		SiftPart   *p;
		SiftTransformEventView ev;
		SiftTransformDraft tmp;

		if (!BlockNumberIsValid(d->header_blk))
			continue;
		if (has_root && sift_transform_find_output(&rv, d->part_gen, NULL) >= 0)
			continue;
		p = sift_part_open(rel, d->header_blk, d->part_gen, 0);
		if (!sift_transform_read_part_event(rel, p, &ev))
			continue;
		tmp = (SiftTransformDraft) {
			.populated = true,
			.part_id = ev.hdr.part_id,
			.flags = ev.hdr.flags,
			.nsrc = ev.hdr.nsrc,
			.nout = ev.hdr.nout,
			.nruns = ev.hdr.nruns,
			.nstates = ev.hdr.nstates,
			.ndicts = ev.hdr.ndicts,
			.ncodes = ev.hdr.ncodes,
			.srcs = (SiftTransformPart *) unconstify(SiftTransformPart *, ev.srcs),
			.outs = (SiftTransformPart *) unconstify(SiftTransformPart *, ev.outs),
			.runs = (SiftTransformRun *) unconstify(SiftTransformRun *, ev.runs),
			.states = (SiftTransformState *) unconstify(SiftTransformState *, ev.states),
			.dicts = (SiftTransformDict *) unconstify(SiftTransformDict *, ev.dicts),
			.codes = (uint32 *) unconstify(uint32 *, ev.codes),
		};
		if (list == NULL)
			list = palloc0_array(SiftTransformDraft, nold);
		list[n++] = sift_transform_draft_clone(&tmp);
		sift_transform_event_free(&ev);
	}
	sift_transform_root_free(&rv);
	*out_drafts = list;
	return n;
}
