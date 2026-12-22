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
#include "col/f2/part/granule_state.h"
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
		if (pass_only && !grans[g].is_pass && !grans[g].has_col_lineage)
		{
			g++;
			continue;
		}
		const uint32 si = grans[g].src_part;
		const uint32 sg = grans[g].src_g;
		uint32		rflags = SIFT_XFORM_RUN_EXACT;
		uint32		cnt = 1;

		if (grans[g].has_col_lineage)
			rflags |= SIFT_XFORM_RUN_COL_LINEAGE;
		if (!grans[g].is_pass)
		{
			if (srcs[si].ndead > 0 && !grans[g].has_col_lineage)
				rflags |= SIFT_XFORM_RUN_DV_EXCISED;
			if (srcs[si].flags & SIFT_XFORM_PART_FOLDED)
				rflags |= SIFT_XFORM_RUN_DELTA_FOLDED;
		}
		while (g + cnt < ng && (!pass_only || grans[g + cnt].is_pass || grans[g + cnt].has_col_lineage) &&
			   grans[g + cnt].src_part == si && grans[g + cnt].src_g == sg + cnt)
		{
			uint32		nf = SIFT_XFORM_RUN_EXACT;

			if (grans[g + cnt].has_col_lineage)
				nf |= SIFT_XFORM_RUN_COL_LINEAGE;
			if (!grans[g + cnt].is_pass)
			{
				if (srcs[si].ndead > 0 && !grans[g + cnt].has_col_lineage)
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
						  const SiftPartDesc *const *descs, const uint32 *src_ngranules,
						  const SiftHybridCtx *hx, int ngens, int ncols,
						  const SiftHybridOutGran *grans, uint32 ng,
						  const SiftPartBuf *dict_buf, const SiftPartBuf *code_buf, bool any_fold)
{
	SiftPartBuf state_buf = {0};
	SiftPartBuf col_buf = {0};
	const bool	allow_v2 = sift_col_lineage_write_allowed(rel);

	sift_phase_visit(sift_resource_id(col_compact_transform_log, finalize_draft_fold_state_visits, count));
	if (any_fold)
	{
		uint64		cut = 0;
		uint64		bloom = sift_transform_folded_bloom_cut(rel, fold, &cut);
		SiftTransformState pst = {
			.src_idx = 0, .granule = UINT32_MAX, .delta_cut = cut, .delta_hash_lo = bloom,
			.flags = SIFT_XFORM_STATE_PART_FOLD
		};

		d->flags |= SIFT_XFORM_F_DELTA_FOLDED;
		sift_part_buf_append(&state_buf, &pst, sizeof(pst));
		if (allow_v2 && fold != NULL && sift_compact_fold != NULL &&
			sift_compact_fold->folded_granule_state != NULL)
		{
			for (int i = 0; i < ngens; i++)
			{
				const SiftPartDesc *sd = hx != NULL ? &hx->in[i].d : descs[i];
				const uint32 sng = hx != NULL ? hx->in[i].ngranules : src_ngranules[i];
				const bool	settled_dv = sd->dv_blk != InvalidBlockNumber &&
					(sd->flags & SIFT_PART_FLAG_DV_SETTLED) != 0 && sd->ndead > 0;

				if (!sift_compact_fold->folds_part(fold, sd->part_gen))
					continue;
				for (uint32 g = 0; g < sng; g++)
				{
					uint64		gcut = 0, h0 = 0, h1 = 0;
					SiftGranuleColDigest *cols = NULL;
					uint32		gncols = 0;
					uint64		gbloom = 0;
					uint32		col_off = (uint32) (col_buf.len / sizeof(SiftTransformColDigest));
					SiftTransformState gst;

					if (!sift_compact_fold->folded_granule_state(fold, sd->part_gen, g, &gcut, &h0, &h1, &cols, &gncols))
						continue;
					for (uint32 c = 0; c < gncols; c++)
					{
						SiftTransformColDigest td = {
							.attnum = cols[c].attnum,
							.hash_lo = cols[c].hash_lo,
							.hash_hi = cols[c].hash_hi
						};

						gbloom |= sift_cd_att_bit(cols[c].attnum);
						sift_part_buf_append(&col_buf, &td, sizeof(td));
					}
					if (cols != NULL)
						pfree(cols);
					gst = (SiftTransformState) {
						.src_idx = (uint32) i,
						.granule = g,
						.dv_gen = settled_dv ? sd->dv_gen : 0,
						.delta_cut = gcut,
						.delta_hash_lo = gbloom,
						.delta_hash_hi = sift_xform_state_pack_cols(col_off, gncols),
						.flags = SIFT_XFORM_STATE_GRAN_FOLD
					};
					sift_part_buf_append(&state_buf, &gst, sizeof(gst));
					d->flags |= SIFT_XFORM_F_COL_LINEAGE;
				}
			}
		}
	}
	if (allow_v2 && grans != NULL && ncols > 0)
	{
		for (uint32 g = 0; g < ng; g++)
		{
			uint32		col_off;
			SiftTransformState cst;

			if (!grans[g].has_col_lineage || grans[g].out_col_digests == NULL)
				continue;
			col_off = (uint32) (col_buf.len / sizeof(SiftTransformColDigest));
			sift_part_buf_append(&col_buf, grans[g].out_col_digests,
								 (uint64) ncols * sizeof(SiftTransformColDigest));
			cst = (SiftTransformState) {
				.src_idx = grans[g].src_part,
				.granule = grans[g].src_g,
				.delta_hash_lo = grans[g].col_diff_bloom,
				.delta_hash_hi = sift_xform_state_pack_cols(col_off, (uint32) ncols),
				.flags = SIFT_XFORM_STATE_COL_LINEAGE
			};
			sift_part_buf_append(&state_buf, &cst, sizeof(cst));
			d->flags |= SIFT_XFORM_F_COL_LINEAGE;
		}
	}
	d->states = (SiftTransformState *) state_buf.data;
	d->nstates = (uint32) (state_buf.len / sizeof(SiftTransformState));
	d->col_digests = (SiftTransformColDigest *) col_buf.data;
	d->ncol_digests = (uint32) (col_buf.len / sizeof(SiftTransformColDigest));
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

bool
sift_compact_code_map_is_identity(const uint32 *map, uint32 n)
{
	sift_phase_visit(sift_resource_id(col_preagg_compact_merge, code_map_is_identity_visits, count));
	if (map == NULL)
		return true;
	for (uint32 i = 0; i < n; i++)
		if (map[i] != i)
			return false;
	return true;
}

static void
capture_draft_core(SiftTransformDraft *d, Relation rel, uint64 part_id, const SiftPartSpec *spec,
				   const SiftPartDesc *const *descs, const uint32 *src_ngranules, int ngens,
				   const SiftDictMerge *dm, const SiftHybridCtx *hx, void *fold,
				   bool all_settled_ok, bool aborted_removed, bool concat,
				   const SiftHybridOutGran *grans, uint32 ng,
				   const SiftPartDesc *out_desc, uint64 out_nrows)
{
	const int	nc = spec->ncols;
	SiftPartBuf dict_buf = {0},
				code_buf = {0};
	uint64		expected_live = 0;
	bool		any_dv = false,
				any_fold = false,
				want_dicts = false;

	sift_transform_preagg_caps(rel, &want_dicts, NULL);
	sift_transform_draft_free(d);
	if (ngens <= 0 || out_desc == NULL)
		return;
	d->populated = true;
	d->part_id = part_id;
	d->flags = SIFT_XFORM_F_COMPLETE_SRC | SIFT_XFORM_F_COMPLETE_DST;
	d->nsrc = (uint32) ngens;
	d->nout = 1;
	d->srcs = palloc0_array(SiftTransformPart, ngens);
	d->outs = palloc0_array(SiftTransformPart, 1);
	d->outs[0] = (SiftTransformPart) {
		.gen = out_desc->part_gen, .rows = out_nrows, .ndead = out_desc->ndead,
		.ngranules = hx != NULL ? ng : out_desc->ngranules
	};
	for (int i = 0; i < ngens; i++)
	{
		const SiftPartDesc *sd = hx != NULL ? &hx->in[i].d : descs[i];
		uint32		sng = hx != NULL ? hx->in[i].ngranules : src_ngranules[i];
		bool		src_dict_id = want_dicts;

		init_draft_src(&d->srcs[i], sd, sng, fold,
					   &expected_live, &all_settled_ok, &any_dv, &any_fold);
		if (want_dicts)
		{
			SIFT_FIXED_WALK(cwalk, nc);
			for (int c = 0; c < nc; c++)
			{
				SIFT_WALK_STEP(cwalk);
				if (hx != NULL)
				{
					if (spec->kinds[c] == SIFT_CELL_STR)
					{
						bool		id = hx->dp.map_identity[i * nc + c];

						if (!id)
							src_dict_id = false;
						append_draft_dict(&dict_buf, &code_buf, (uint32) i, (uint16) c,
										  hx->dp.code_map[i * nc + c], hx->dp.map_n[i * nc + c], id);
					}
				}
				else if (dm != NULL && dm->dict[c].n > 0)
				{
					const SiftCodeMap *cm = &dm->map[i * dm->ncols + c];
					bool		id = sift_compact_code_map_is_identity(cm->to, cm->n);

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
	if (aborted_removed)
		d->flags |= SIFT_XFORM_F_ABORTED_REMOVED;
	finalize_draft_fold_state(d, rel, fold, descs, src_ngranules, hx, ngens, nc, grans, ng,
							  &dict_buf, &code_buf, any_fold);
	if (grans != NULL && sift_compact_all_grans_mapped(grans, ng))
	{
		coalesce_granule_runs(grans, ng, d->srcs, false, d);
		d->flags |= SIFT_XFORM_F_EXACT_RUNS;
		return;
	}
	if (concat && (d->flags & SIFT_XFORM_F_WHOLE_UNION))
		finalize_draft_concat_runs(d, (uint32) ngens);
	else if (grans != NULL && ng > 0)
	{
		coalesce_granule_runs(grans, ng, d->srcs, true, d);
		if (d->nruns > 0)
			d->flags |= SIFT_XFORM_F_PARTIAL_RUNS;
	}
}

void
sift_transform_draft_capture_hybrid(SiftTransformDraft *d, const SiftHybridCtx *hx,
									const SiftHybridOutGran *grans, uint32 ng, uint64 nrows,
									bool concat, const SiftCompactResult *res, const SiftPartDesc *out_desc)
{
	sift_phase_visit(sift_resource_id(col_preagg_compact_merge, lineage_build_hybrid_visits, count));
	capture_draft_core(d, hx->rel, hx->part_id, hx->spec, NULL, NULL, hx->ngens,
					   NULL, hx, hx->fold,
					   res->aborted_dropped == 0 && hx->single_out,
					   res->aborted_dropped > 0, concat, grans, ng, out_desc, nrows);
}

void
sift_transform_draft_capture_full(SiftTransformDraft *d, Relation rel, const SiftPartSpec *spec,
								  const SiftPartDesc *const *at, const uint32 *src_ngranules, int ngens,
								  const SiftDictMerge *dm, void *fold, bool whole_parts, bool concat,
								  const SiftPartDesc *out_desc, uint64 out_nrows)
{
	sift_phase_visit(sift_resource_id(col_preagg_compact_merge, lineage_build_full_visits, count));
	capture_draft_core(d, rel, 0, spec, at, src_ngranules, ngens,
					   dm, NULL, fold,
					   whole_parts, !whole_parts, concat, NULL, 0, out_desc, out_nrows);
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
	dst.col_digests = src->ncol_digests > 0 && src->col_digests != NULL ? memcpy(palloc((Size) src->ncol_digests * sizeof(*dst.col_digests)), src->col_digests, (Size) src->ncol_digests * sizeof(*dst.col_digests)) : NULL;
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
	if (d->col_digests != NULL)
		pfree(d->col_digests);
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
			.ncol_digests = ev.ncol_digests,
			.srcs = (SiftTransformPart *) unconstify(SiftTransformPart *, ev.srcs),
			.outs = (SiftTransformPart *) unconstify(SiftTransformPart *, ev.outs),
			.runs = (SiftTransformRun *) unconstify(SiftTransformRun *, ev.runs),
			.states = (SiftTransformState *) unconstify(SiftTransformState *, ev.states),
			.dicts = (SiftTransformDict *) unconstify(SiftTransformDict *, ev.dicts),
			.codes = (uint32 *) unconstify(uint32 *, ev.codes),
			.col_digests = (SiftTransformColDigest *) unconstify(SiftTransformColDigest *, ev.col_digests),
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
