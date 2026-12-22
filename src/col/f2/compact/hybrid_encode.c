/*
 * col/f2/compact/hybrid_encode.c - the granules hybrid compaction re-encodes: a slice of the sorted rows of the dirty and overlapping granules encoded with the dictionaries of
 * the output part, with its zones, key bounds, row versions, time strides, range zones, variant exceptions and one-granule pre-aggregates.
 * check-memory: allow-allocs bounded to tracked compaction memory context
 */
#include "core/host.h"

#include "access/transam.h"

#include "col/fsst.h"
#include "col/f2/aux_budget.h"
#include "col/f2/compact/hybrid.h"
#include "col/granule/int.h"
#include "col/granule/part/int.h"
#include "col/skip/skip.h"
#include "core/meta_peek.h"

void
sift_hybrid_row_key_bytes(const SiftHybridCtx *hx, const SiftRowBuf *rb, int r, uint8 *out, bool *cut_out)
{
	SiftKeyVal	vals[SIFT_KEY_COLS_MAX];
	bool		cut = false;

	for (int k = 0; k < hx->km_spec.ncols; k++)
	{
		int			col = hx->spec->sort_cols[k];
		SiftKeyVal *v = &vals[k];

		*v = (SiftKeyVal) {0};
		if (rb->isnull[col][r])
			v->isnull = true;
		else if (rb->kinds[col] == SIFT_CELL_INT)
			v->i = rb->i[col][r];
		else if (rb->kinds[col] == SIFT_CELL_F8)
			v->f = rb->f[col][r];
		else
		{
			v->p = (const uint8 *) rb->s[col][r];
			v->len = rb->slen[col][r];
		}
	}
	sift_key_enc_tuple(&hx->km_spec, vals, hx->km_spec.ncols, out, &cut);
	if (cut_out != NULL && cut)
		*cut_out = true;
}

/* Whether a key column of the slice holds a NaN or a variant exception, which the key marks do not order */
static bool
key_rows_unorderable(const SiftHybridCtx *hx, const SiftColIn *gcols, int cnt)
{
	for (int k = 0; k < hx->km_spec.ncols; k++)
	{
		const SiftColIn *c = &gcols[hx->spec->sort_cols[k]];

		for (int r = 0; r < cnt; r++)
			if ((c->tag != NULL && c->tag[r] != 0) ||
				(c->kind == SIFT_CELL_F8 && (c->isnull == NULL || !c->isnull[r]) && isnan(c->f[r])))
				return true;
	}
	return false;
}

void
sift_hybrid_encode_slice(SiftHybridCtx *hx, SiftRowBuf *rb, int from, int to, int64 epoch_id, SiftHybridOutGran *og)
{
	int			nc = hx->spec->ncols;
	int			cnt = to - from;
	SiftColIn  *cols = palloc(Max(nc, 1) * sizeof(SiftColIn));
	SiftColIn  *gcols = palloc(Max(nc, 1) * sizeof(SiftColIn));
	SiftRows	rows = sift_rowbuf_rows(rb, cols, hx->spec);
	SiftPartBuf gbuf = {0};
	SiftGranuleIn gi = {.nrows = cnt,.ncols = nc,.tid = rows.tid + from,.cols = gcols,.row_base = 0,.compress_alg = hx->spec->compress_alg,
		.tier = SIFT_TIER_COLD_L2,.dicts = (const SiftDictEnc *const *) hx->dp.dicts,
		.part_fsst = hx->dp.codecs ? (const SiftFsst *const *) hx->dp.codecs->fsst : NULL,
		.part_cdict = hx->dp.codecs ? hx->dp.codecs->cdict : NULL,
		.framed = rows.ncol_ids > 0,
		.framed_large = rows.ncol_ids == 0 && hx->rel != NULL && sift_meta_resolve_minor(hx->rel) >= SIFT_F2_FMT_2_4 && cnt >= SIFT_FRAME_ROWS * 2};
	TransactionId lo = InvalidTransactionId,
				hi = InvalidTransactionId;
	bool		frozen = true;
	SiftPartBuf rzb = {0};
	uint32	  **dcodes = palloc0(Max(nc, 1) * sizeof(uint32 *));

	for (int c = 0; c < nc; c++)
	{
		SiftColIn	sl = sift_colin_slice(&rows.cols[c], rows.cols[c].group1 > 0 ? (int) rows.cols[rows.cols[c].group1 - 1].eoff[from] : from);

		if (hx->dp.dicts[c] != NULL && sl.dcode == NULL)
		{
			int			nv = sl.group1 > 0 ? (int) (rows.cols[sl.group1 - 1].eoff[to] - rows.cols[sl.group1 - 1].eoff[from]) : cnt;
			uint32	   *dc = sift_hybrid_encode_col_dcodes(hx->dp.dicts[c], &sl, nv);

			if (dc != NULL)
			{
				dcodes[c] = dc;
				sl.dcode = dc;
				sl.pdict = hx->dp.dicts[c];
			}
		}
		gcols[c] = sl;
	}
	for (int r = 0; r < cnt; r++)
	{
		TransactionId x = rows.xmin[from + r];

		if (TransactionIdIsNormal(x))
		{
			frozen = false;
			lo = TransactionIdIsValid(lo) && TransactionIdPrecedes(lo, x) ? lo : x;
			hi = TransactionIdIsValid(hi) && TransactionIdFollows(hi, x) ? hi : x;
		}
	}
	gi.all_frozen = frozen;
	gi.min_xid = frozen ? sift_xid_to_fxid(FrozenTransactionId) : sift_xid_to_fxid(lo);
	gi.max_xid = frozen ? sift_xid_to_fxid(FrozenTransactionId) : sift_xid_to_fxid(hi);
	memset(og, 0, sizeof(*og));
	og->epoch_id = epoch_id;
	if (hx->draft != NULL && sift_col_lineage_write_allowed(hx->rel))
		og->out_col_digests = sift_col_digest_cols(hx->rel, gcols, nc, cnt);
	og->gd = sift_granule_encode_buf(&gbuf, &gi);
	og->rec = gbuf.data;
	og->tids = memcpy(palloc(cnt * sizeof(uint64)), rows.tid + from, cnt * sizeof(uint64));
	og->tix.tid_min = og->gd.tid_min;
	og->tix.tid_max = og->gd.tid_max;
	og->tid_end = sift_granule_tid_end(og->rec);
	for (int r = 0; r < cnt; r++)
		og->tix.blk_bloom |= sift_tid_block_bit(og->tids[r]);
	og->zones = palloc0(Max(nc, 1) * sizeof(SiftZone));
	for (int c = 0; c < nc; c++)
	{
		SiftZone   *z = &og->zones[c];
		int			nv = gcols[c].group1 > 0 ? (int) (gcols[gcols[c].group1 - 1].eoff[cnt] - gcols[gcols[c].group1 - 1].eoff[0]) : cnt;
		const SiftChunkRef *ref = &((const SiftGranuleHeader *) gbuf.data)->chunks[c + 1];

		z->flags = SIFT_ZONE_NONE;
		for (int r = 0; r < nv; r++)
		{
			if (gcols[c].isnull && gcols[c].isnull[r])
				z->nnull++;
			else if (gcols[c].kind == SIFT_CELL_F8)
			{
				double		v = gcols[c].f[r] == 0 ? 0.0 : gcols[c].f[r];

				z->flags |= SIFT_ZONE_FLOAT;
				if (isnan(v))
					z->flags |= SIFT_ZONE_HAS_NAN;
				else if (z->flags & SIFT_ZONE_NONE)
				{
					z->fmin = z->fmax = v;
					z->flags &= ~SIFT_ZONE_NONE;
				}
				else
				{
					z->fmin = Min(z->fmin, v);
					z->fmax = Max(z->fmax, v);
				}
			}
			else if (gcols[c].kind == SIFT_CELL_INT)
			{
				if (z->flags & SIFT_ZONE_NONE)
				{
					z->min = z->max = gcols[c].i[r];
					z->flags &= ~SIFT_ZONE_NONE;
				}
				else
				{
					z->min = Min(z->min, gcols[c].i[r]);
					z->max = Max(z->max, gcols[c].i[r]);
				}
			}
		}
		if (ref->enc & SIFT_ENC_KEY_ALL_ABSENT)
			z->flags |= SIFT_ZONE_KEY_ALL_ABSENT;
		if (ref->enc & SIFT_ENC_KEY_ALL_PRESENT)
			z->flags |= SIFT_ZONE_KEY_ALL_PRESENT;
	}
	og->km_broken = key_rows_unorderable(hx, gcols, cnt);
	sift_hybrid_row_key_bytes(hx, rb, from, og->key_lo, &og->key_cut);
	sift_hybrid_row_key_bytes(hx, rb, to - 1, og->key_hi, &og->key_cut);
	if (hx->range_types != NULL)
	{
		sift_range_zone_build(&rzb, 0, cnt, gcols, nc, hx->range_types);
		og->rz = (SiftRangeZone *) rzb.data;
		og->nrz = (int) (rzb.len / sizeof(SiftRangeZone));
	}
	{
		SiftPartBuf exb = {0};

		for (int c = 0; c < nc; c++)
			if (gcols[c].tag != NULL)
			{
				SiftVariantExcSummary es = {.granule = 0,.col = c};
				int			nv = gcols[c].group1 > 0 ? (int) (gcols[gcols[c].group1 - 1].eoff[cnt] - gcols[gcols[c].group1 - 1].eoff[0]) : cnt;

				es.class_flags = sift_exc_classify_col(&gcols[c], nv, &es.n_entries);
				if (es.n_entries > 0)
					sift_part_buf_append(&exb, &es, sizeof(es));
			}
		og->excs = (SiftVariantExcSummary *) exb.data;
		og->nexcs = (int) (exb.len / sizeof(SiftVariantExcSummary));
	}
	if (hx->spec->time_col > 0)
	{
		const SiftColIn *tc = &gcols[hx->spec->time_col - 1];

		og->ntstrides = (cnt + SIFT_TSTRIDE_ROWS - 1) / SIFT_TSTRIDE_ROWS;
		og->tstrides = palloc(og->ntstrides * sizeof(SiftTimeStride));
		for (int t0 = 0, si = 0; t0 < cnt; t0 += SIFT_TSTRIDE_ROWS, si++)
		{
			SiftTimeStride st = {.time_min = PG_INT64_MAX,.time_max = PG_INT64_MIN};

			for (int r = t0; r < Min(t0 + SIFT_TSTRIDE_ROWS, cnt); r++)
				if (tc->isnull == NULL || !tc->isnull[r])
				{
					st.time_min = Min(st.time_min, tc->i[r]);
					st.time_max = Max(st.time_max, tc->i[r]);
				}
			og->tstrides[si] = st;
		}
	}
	if (!frozen)
	{
		bool		same_x = true;

		for (int r = 0; r < cnt && same_x; r++)
			same_x = TransactionIdIsNormal(rows.xmin[from + r]) && rows.xmin[from + r] == rows.xmin[from] && rows.cmin[from + r] == rows.cmin[from];
		if (same_x)
		{
			og->gd.flags |= SIFT_GDESC_SINGLE_XACT;
			og->gd.single_cmin = rows.cmin[from];
		}
		else
		{
			og->vers = palloc(cnt * sizeof(SiftRowVer));
			for (int r = 0; r < cnt; r++)
				og->vers[r] = (SiftRowVer) {rows.xmin[from + r], rows.cmin[from + r]};
		}
	}
	if (hx->has_preagg)
	{
		SiftPreaggBudget pab = {.slack = hx->slack};
		SiftPreaggBuild *pa = sift_preagg_v2_begin(&hx->pa_plan, 1, &pab);

		if (!sift_preagg_v2_add_granule(pa, 0, gcols, cnt, (const SiftDictEnc *const *) hx->dp.dicts, og->gd.data_len))
			og->gd.flags |= SIFT_GDESC_PREAGG_SKIP;
		og->gd.flags |= SIFT_GDESC_HAS_PREAGG;
		og->rew_pa_sec = sift_preagg_v2_finish(pa, &og->rew_pa_len);
	}
	{
		bool		want_skip = false;

		if (hx->spec->skip_decl != NULL)
			for (int c = 0; c < nc && !want_skip; c++)
				want_skip = hx->spec->skip_decl[c] != 0;
		for (int p = 0; p < hx->ngens && !want_skip; p++)
			want_skip = hx->in[p].skip_blob != NULL;
		if (want_skip)
		{
			SiftRows	grows = rows;
			int			gstart[2] = {0, cnt};
			SiftAuxBudget saux = {.cap = SIFT_AUX_SKIP_AGG_CAP,.rem = SIFT_AUX_SKIP_AGG_CAP,
				.d_total = og->gd.data_len,.d_comp = og->gd.data_len,
				.nrows = (uint32) Max(cnt, SIFT_AUX_SKIP_MIN_ROWS),.ng = 2,.level = SIFT_MAX_PART_LEVEL};
			SiftPartBuf sbuf = {0};

			grows.cols = gcols;
			grows.nrows = cnt;
			grows.skip_decl = hx->spec->skip_decl;
			if (sift_skip_build(&grows, gstart, 1, (const SiftDictEnc *const *) hx->dp.dicts, NULL, &saux, &sbuf))
			{
				og->rew_skip_sec = sbuf.data;
				og->rew_skip_len = sbuf.len;
			}
		}
	}
	if (hx->derived != NULL)
		sift_hybrid_lookup_encode(hx, gcols, og);
	for (int c = 0; c < nc; c++)
		if (dcodes[c] != NULL)
			pfree(dcodes[c]);
	pfree(dcodes);
	pfree(cols);
	pfree(gcols);
}
