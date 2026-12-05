/*
 * col/f2/build/stream_write.c - streaming granule-by-granule cold part writer (1 part/partition)
 * with adaptive SiftColCodecPlan and reusable single-granule buffer.
 *
 * check-memory: allow-allocs bounded by one 8192-row granule and per-partition metadata arrays
 */
#include "postgres.h"

#include "access/transam.h"
#include "lib/stringinfo.h"
#include "utils/memutils.h"

#include "col/f2/build/stream_int.h"
#include "col/f2/compact/compact.h"
#include "col/granule/int.h"
#include "col/skip/int.h"
#include "core/memtrack.h"

static inline uint64
cursor_row_str_bytes(const StageSliceCursor *cur, uint32 r)
{
	const SiftPartSpec *spec = cur->spec;
	uint64		bytes = 0;

	for (int c = 0; c < spec->ncols; c++)
	{
		const StageColView *cv = &cur->cols[c];

		if (spec->parent != NULL && spec->parent[c] >= 0)
		{
			int			g = spec->parent[c];
			uint32		e0 = cur->cols[g].estart[r];
			uint32		e1 = cur->cols[g].estart[r + 1];

			if (spec->kinds[c] == SIFT_CELL_STR && !cv->all_null)
				for (uint32 j = e0; j < e1; j++)
					if (cv->isnull == NULL || !cv->isnull[j])
						bytes += cv->slen[j];
			if (cv->xpay != NULL)
				for (uint32 j = e0; j < e1; j++)
					bytes += cv->xplen[j];
		}
		else
		{
			if (spec->kinds[c] == SIFT_CELL_STR && !cv->all_null && (cv->isnull == NULL || !cv->isnull[r]))
				bytes += cv->slen[r];
			if (cv->xpay != NULL)
				bytes += cv->xplen[r];
		}
	}
	return bytes;
}

void
sift_build_rowbuf_reset(SiftRowBuf *rb)
{
	sift_str_arena_free(&rb->strs);
	for (int c = 0; c < rb->ncols; c++)
	{
		if (rb->xpay[c] != NULL)
		{
			uint32		nv = sift_rowbuf_values(rb, c);

			for (uint32 i = 0; i < nv; i++)
				if (rb->xpay[c][i] != NULL)
					pfree((void *) rb->xpay[c][i]);
			pfree(rb->xpay[c]);
			pfree(rb->xplen[c]);
			rb->xpay[c] = NULL;
			rb->xplen[c] = NULL;
		}
	}
	rb->n = 0;
	for (int gi = 0; gi < rb->ngroups; gi++)
	{
		int			g = rb->groups[gi];

		rb->estart[g][0] = 0;
		rb->nelem[g] = 0;
	}
	rb->mem_bytes = (uint64) rb->max * rb->row_slot_bytes;
}

/* A granule's buffer kept in the writer's context for the next granule, unless one wide granule grew it */
static void
buf_recycle(SiftPartBuf *b)
{
	if (b->cap > STREAM_KEEP_BUF_BYTES)
	{
		pfree(b->data);
		*b = (SiftPartBuf) {0};
	}
	sift_part_buf_reset(b);
	sift_part_buf_reserve(b, 1);
}

static const SiftDictEnc *
shared_dict_col(const SiftPartStreamWriter *w, int c)
{
	const SiftColIn *col = &w->gcols[c];

	return w->shared != NULL && col->kind == SIFT_CELL_STR && col->s != NULL ? w->shared->dicts[c] : NULL;
}

/* The codes of the values of column c in the shared dictionary (0 for a null), each noted seen by the part */
static uint32 *
dict_codes(SiftPartStreamWriter *w, int c, int cnt)
{
	const SiftColIn *col = &w->gcols[c];
	int			nv = col->group1 > 0 ? (int) w->gcols[col->group1 - 1].eoff[cnt] : cnt;
	uint32	   *dc;
	uint64	   *seen;

	if (w->dict_seen[c] == NULL)
		w->dict_seen[c] = palloc0((Size) (w->shared->dicts[c]->n + 63) / 64 * sizeof(uint64));
	seen = w->dict_seen[c];
	sift_part_buf_reset(&w->dcodes[c]);
	sift_part_buf_reserve(&w->dcodes[c], (uint64) Max(nv, 1) * sizeof(uint32));
	dc = (uint32 *) w->dcodes[c].data;
	for (int i = 0; i < nv; i++)
	{
		dc[i] = col->isnull != NULL && col->isnull[i] ? 0 : sift_shared_dict_code(w->shared, c, col->s[i], col->slen[i]);
		if (col->isnull == NULL || !col->isnull[i])
			seen[dc[i] >> 6] |= UINT64CONST(1) << (dc[i] & 63);
	}
	return dc;
}

static bool
single_xact(const SiftRowBuf *rb, int cnt)
{
	for (int r = 0; r < cnt; r++)
		if (!TransactionIdIsNormal(rb->xmin[r]) || rb->xmin[r] != rb->xmin[0] || rb->cmin[r] != rb->cmin[0])
			return false;
	return true;
}

void
sift_stream_flush_granule(SiftPartStreamWriter *w)
{
	MemoryContext old = MemoryContextSwitchTo(w->cx);
	SiftRowBuf *rb = w->gbuf;
	int			cnt = rb->n,
				nc = w->f->ncols;
	uint32		g = w->ngranules;
	SiftGranuleIn gi;
	SiftRows	rows0;
	TransactionId lo = InvalidTransactionId,
				hi = InvalidTransactionId;
	bool		frozen = true;

	if (cnt == 0)
	{
		MemoryContextSwitchTo(old);
		return;
	}
	if (!w->has_kmin)
	{
		memcpy(w->kmin, rb->keys[0], SIFT_BOUND_BYTES);
		w->has_kmin = true;
	}
	memcpy(w->kmax, rb->keys[cnt - 1], SIFT_BOUND_BYTES);
	if (cnt >= 64)
		(void) sift_rowbuf_cluster_gated(rb, &w->f->spec, w->tier, &w->cluster_gate);

	sift_stream_ensure_gran_arrays(w, g);
	rows0 = sift_rowbuf_rows(rb, w->gcols, &w->f->spec);
	for (int c = 0; c < nc; c++)
	{
		w->gcols[c].promo = (w->shared != NULL && w->shared->promos[c].kind != SIFT_PROMO_NONE) ? &w->shared->promos[c] : NULL;
		if (shared_dict_col(w, c) != NULL)
			w->gcols[c].dcode = dict_codes(w, c, cnt);
	}
	if (w->want_preagg && w->pa == NULL && g == 0)
	{
		SiftPreaggPlan pa_plan;
		int			gs0[2] = {0, cnt};

		if (sift_preagg_v2_plan(&rows0, w->shared != NULL ? (const SiftDictEnc *const *) w->shared->dicts : NULL, gs0, 1, &pa_plan))
			w->pa = sift_preagg_v2_begin(&pa_plan, w->pa_cap, NULL);
	}
	for (int r = 0; r < cnt; r++)
	{
		TransactionId x = rb->xmin[r];

		if (TransactionIdIsNormal(x))
		{
			frozen = false;
			lo = TransactionIdIsValid(lo) && TransactionIdPrecedes(lo, x) ? lo : x;
			hi = TransactionIdIsValid(hi) && TransactionIdFollows(hi, x) ? hi : x;
		}
	}
	gi = (SiftGranuleIn) {
		.nrows = cnt,.ncols = nc,.tid = rb->tid,.cols = w->gcols,
		.f8_codec = w->shared != NULL ? w->shared->f8_codec : NULL,
		.row_base = w->total_rows,.compress_alg = w->f->spec.compress_alg,.tier = w->tier,
		.dicts = w->shared != NULL ? (const SiftDictEnc *const *) w->shared->dicts : NULL,
		.part_fsst = w->shared != NULL ? (const SiftFsst *const *) w->shared->codecs->fsst : NULL,
		.part_cdict = w->shared != NULL ? w->shared->codecs->cdict : NULL,
		.framed = w->f->spec.ncol_ids > 0 && SIFT_TIER_IS_COLD(w->tier),
		.all_frozen = frozen,
		.min_xid = frozen ? sift_xid_to_fxid(FrozenTransactionId) : sift_xid_to_fxid(lo),
		.max_xid = frozen ? sift_xid_to_fxid(FrozenTransactionId) : sift_xid_to_fxid(hi)
	};

	{
		MemoryContext g_old = MemoryContextSwitchTo(w->granule_cx);
		int			nchunks = nc + 1;

		PG_TRY();
		{
			for (int c = 0; c < nchunks; c++)
			{
				SiftColCodecPlan *cp = &w->codec_plans[c == 0 ? nc : c - 1];
				bool		probe = cp->probe_count < 2 || cp->granules_since_probe >= 128;
				int			nv = c == 0 ? cnt : (w->gcols[c - 1].group1 > 0 ? (int) w->gcols[w->gcols[c - 1].group1 - 1].eoff[cnt] : cnt);
				bool		use_cc = c > 0 && (w->gcols[c - 1].kind == SIFT_CELL_INT || (gi.dicts != NULL && gi.dicts[c - 1] != NULL));
				bool		use_str = c > 0 && w->gcols[c - 1].kind == SIFT_CELL_STR && (gi.dicts == NULL || gi.dicts[c - 1] == NULL);

				if (c == 0)
					sift_tid_plan_begin(probe ? 0 : cp->tid_mode, cp->tid_off_guessed);
				else if (use_cc)
					sift_cc_plan_begin(probe ? 0 : cp->int_outer_mode, probe ? 0 : cp->int_leaf_mode);
				else if (use_str)
					sift_str_plan_begin(probe ? 0 : cp->str_mode);

				sift_granule_chunk_put_buf(&w->chunk_bodies[c], &w->chunk_refs[c], &gi, c);

				if (c == 0)
					sift_tid_plan_end(&cp->tid_mode, &cp->tid_off_guessed);
				else if (use_cc)
					sift_cc_plan_end(&cp->int_outer_mode, &cp->int_leaf_mode);
				else if (use_str)
					sift_str_plan_end(&cp->str_mode);

				{
					float		bpr = nv > 0 ? (float) w->chunk_bodies[c].len / (float) nv : 0.0f;

					if (probe)
					{
						cp->baseline_bpr = bpr;
						cp->granules_since_probe = 0;
						cp->probe_count++;
					}
					else
					{
						cp->granules_since_probe++;
						if (cp->baseline_bpr > 0.5f && bpr > cp->baseline_bpr * 1.15f)
							cp->granules_since_probe = 128;
					}
				}
			}
		}
		PG_CATCH();
		{
			sift_tid_plan_end(NULL, NULL);
			sift_cc_plan_end(NULL, NULL);
			sift_str_plan_end(NULL);
			PG_RE_THROW();
		}
		PG_END_TRY();
		sift_part_buf_reset(&w->granule_enc);
		w->dir[g] = sift_granule_assemble_buf(&w->granule_enc, &gi, w->chunk_bodies, w->chunk_refs);
		MemoryContextSwitchTo(g_old);
	}
	w->dir[g].data_off = w->gdata_bytes;
	w->gdata_bytes += w->granule_enc.len;
	sift_stream_write_bytes(w, w->granule_enc.data, w->granule_enc.len, false, 0);

	if (w->pa != NULL)
	{
		if (g >= w->pa_cap)
		{
			uint32		new_cap = w->pa_cap > (PG_UINT32_MAX / 2) ? Max(g + 1, w->pa_cap) : Max(w->pa_cap * 2, g + 1);

			sift_preagg_v2_grow(w->pa, new_cap);
			w->pa_cap = new_cap;
		}
		w->dir[g].flags |= SIFT_GDESC_HAS_PREAGG |
			(sift_preagg_v2_add_granule(w->pa, g, w->gcols, cnt, gi.dicts, w->granule_enc.len) ? 0 : SIFT_GDESC_PREAGG_SKIP);
	}
	if (!FullTransactionIdIsValid(w->pmin) || FullTransactionIdPrecedes(gi.min_xid, w->pmin))
		w->pmin = gi.min_xid;
	if (!FullTransactionIdIsValid(w->pmax) || FullTransactionIdFollows(gi.max_xid, w->pmax))
		w->pmax = gi.max_xid;
	w->tid_min = g == 0 ? w->dir[g].tid_min : Min(w->tid_min, w->dir[g].tid_min);
	w->tid_max = g == 0 ? w->dir[g].tid_max : Max(w->tid_max, w->dir[g].tid_max);
	w->tix[g].tid_min = w->dir[g].tid_min;
	w->tix[g].tid_max = w->dir[g].tid_max;
	w->tid_end[g] = sift_granule_tid_end(w->granule_enc.data);
	for (int r = 0; r < cnt; r++)
		w->tix[g].blk_bloom |= sift_tid_block_bit(rb->tid[r]);

	{
		const SiftGranuleHeader *gh = (const SiftGranuleHeader *) w->granule_enc.data;

		for (int c = 0; c < nc; c++)
		{
			SiftZone   *z = &w->zones[(Size) g * nc + c];
			int			nv = w->gcols[c].group1 > 0 ? (int) (w->gcols[w->gcols[c].group1 - 1].eoff[cnt] - w->gcols[w->gcols[c].group1 - 1].eoff[0]) : cnt;
			const SiftChunkRef *ref = &gh->chunks[c + 1];

			sift_stream_zone_of_values(z, &w->gcols[c], nv);
			if (w->gcols[c].promo != NULL && w->gcols[c].promo->kind != SIFT_PROMO_PREFIX_INT &&
				(ref->enc & SIFT_ENC_MASK) == SIFT_CENC_STR_PROMO)
				sift_promo_zone(w->gcols[c].promo, &w->gcols[c], cnt, z);
			if (ref->enc & SIFT_ENC_KEY_ALL_ABSENT)
				z->flags |= SIFT_ZONE_KEY_ALL_ABSENT;
			if (ref->enc & SIFT_ENC_KEY_ALL_PRESENT)
				z->flags |= SIFT_ZONE_KEY_ALL_PRESENT;
			if (w->gcols[c].key_leaf && (ref->enc & SIFT_ENC_KEY_ANY))
			{
				bool		key_exact = true;

				for (int r = 0; w->gcols[c].tag != NULL && r < nv; r++)
					if (w->gcols[c].tag[r] == SIFT_COLTAG_UNSURE)
					{
						key_exact = false;
						break;
					}
				if (key_exact)
					z->flags |= SIFT_ZONE_KEY_EXACT;
			}
			sift_f2_col_stats_granule(w->col_stats, c, &w->gcols[c], nv, z->nnull, ref, shared_dict_col(w, c));
			if (w->gcols[c].kind == SIFT_CELL_STR && w->gcols[c].hint == SIFT_CHINT_UUID)
				w->gdata_comp_bytes += 0;
			else
				w->gdata_comp_bytes += ref->len;
		}
	}
	if (w->range_types != NULL)
		sift_range_zone_build(&w->range_zones, g, cnt, w->gcols, nc, w->range_types);
	w->tstride_off[g] = (uint32) (w->tstride.len / sizeof(SiftTimeStride));
	if (w->f->spec.time_col > 0)
		sift_stream_put_strides(&w->tstride, &w->gcols[w->f->spec.time_col - 1], cnt);
	for (int c = 0; c < nc; c++)
		if (w->gcols[c].tag != NULL)
		{
			SiftVariantExcSummary es = {.granule = g,.col = (uint16) c};
			int			nv = w->gcols[c].group1 > 0 ? (int) (w->gcols[w->gcols[c].group1 - 1].eoff[cnt] - w->gcols[w->gcols[c].group1 - 1].eoff[0]) : cnt;

			for (int r = 0; r < nv; r++)
				es.n_entries += w->gcols[c].tag[r] != 0;
			if (es.n_entries > 0)
				sift_part_buf_append(&w->excs, &es, sizeof(es));
		}
	if (!frozen)
	{
		w->unfrozen = true;
		if (single_xact(rb, cnt))
		{
			w->dir[g].flags |= SIFT_GDESC_SINGLE_XACT;
			w->dir[g].single_cmin = rb->cmin[0];
		}
		else
			for (int r = 0; r < cnt; r++)
			{
				SiftRowVer	rv = {rb->xmin[r], rb->cmin[r]};

				sift_part_buf_append(&w->vers, &rv, sizeof(rv));
			}
	}
	sift_stream_km_add(w, w->gcols, cnt);
	sift_stream_skip_add(w, g, w->gcols, cnt);
	sift_stream_point_add(w, g, w->gcols, cnt);
	if (w->has_kll)
		for (int s = 0; s < w->kll_cols.n; s++)
			sift_f2_kll_add_col(w->kll, s, &w->gcols[w->kll_cols.col[s]], (uint32) cnt);

	w->ngranules++;
	w->total_rows += (uint64) cnt;
	MemoryContextReset(w->granule_cx);
	for (int c = 0; c <= nc; c++)
		buf_recycle(&w->chunk_bodies[c]);
	buf_recycle(&w->granule_enc);
	sift_build_rowbuf_reset(rb);
	w->gbuf_str_bytes = 0;
	MemoryContextSwitchTo(old);
}

void
sift_part_stream_push_cursor_row(SiftPartStreamWriter *w, StageSliceCursor *cur)
{
	SiftRowBuf *rb = w->gbuf;
	uint32		r = cur->row;
	uint64		row_str = cursor_row_str_bytes(cur, r);
	bool		need_flush = false;
	int			dst;
	int			grows = sift_f2_granule_rows();

	for (int gi = 0; gi < rb->ngroups; gi++)
	{
		int			g = rb->groups[gi];
		uint64		add_e = cur->cols[g].estart[r + 1] - cur->cols[g].estart[r];

		sift_row_elems_fit(add_e);
		need_flush |= rb->n > 0 && rb->nelem[g] + add_e > (uint64) grows;
	}
	if (rb->n > 0 && (need_flush || rb->n >= grows || w->gbuf_str_bytes + row_str > SIFT_GRANULE_BYTES_MAX))
		sift_stream_flush_granule(w);

	if (cur->del_at < cur->ndels && cur->dels[cur->del_at].row_idx == r)
	{
		if (w->nended == w->ended_cap)
		{
			MemoryContext old = MemoryContextSwitchTo(w->cx);

			w->ended_cap = Max(256, w->ended_cap * 2);
			w->ended = w->ended ? repalloc(w->ended, (Size) w->ended_cap * sizeof(SiftPendDelRec))
				: palloc((Size) w->ended_cap * sizeof(SiftPendDelRec));
			MemoryContextSwitchTo(old);
		}
		w->ended[w->nended++] = (SiftPendDelRec) {
			.tid = cur->tid[r],.xmax = cur->dels[cur->del_at].xmax,.cmax = cur->dels[cur->del_at].cmax
		};
		cur->del_at++;
	}

	if (rb->n >= rb->max)
	{
		sift_f2_stage_cursor_emit(cur, rb, NULL, NULL);
		w->gbuf_str_bytes += row_str;
		return;
	}
	dst = rb->n;
	rb->tid[dst] = cur->tid[r];
	rb->xmin[dst] = cur->all_frozen ? FrozenTransactionId : cur->xmin[r];
	rb->cmin[dst] = cur->all_frozen ? 0 : cur->cmin[r];
	rb->subxid[dst] = 0;
	memcpy(rb->keys[dst], cur->keys[r], SIFT_BOUND_BYTES);
	for (int c = 0; c < rb->ncols; c++)
	{
		const StageColView *cv;
		bool		nu;
		uint8		tg;

		if (sift_rowbuf_is_child(rb, c))
			continue;
		cv = &cur->cols[c];
		nu = cv->all_null || (cv->isnull != NULL && cv->isnull[r]);
		tg = cv->tag != NULL ? cv->tag[r] : 0;
		rb->isnull[c][dst] = nu;
		rb->tag[c][dst] = tg;
		if (rb->kinds[c] == SIFT_CELL_INT)
			rb->i[c][dst] = nu ? 0 : cv->i[r];
		else if (rb->kinds[c] == SIFT_CELL_F8)
			rb->f[c][dst] = nu ? 0 : cv->f[r];
		else if (nu)
		{
			rb->s[c][dst] = NULL;
			rb->slen[c][dst] = 0;
		}
		else
		{
			rb->s[c][dst] = sift_str_arena_copy(&rb->strs, cv->s[r], cv->slen[r]);
			rb->slen[c][dst] = cv->slen[r];
		}
		if (cv->xpay != NULL && cv->xplen[r] > 0)
		{
			MemoryContext old = MemoryContextSwitchTo(rb->cx);

			if (rb->xpay[c] == NULL)
			{
				rb->xpay[c] = palloc0((Size) rb->max * sizeof(char *));
				rb->xplen[c] = palloc0((Size) rb->max * sizeof(uint32));
			}
			rb->xpay[c][dst] = memcpy(palloc(cv->xplen[r]), cv->xpay[r], cv->xplen[r]);
			rb->xplen[c][dst] = cv->xplen[r];
			MemoryContextSwitchTo(old);
		}
		else if (rb->xpay[c] != NULL)
		{
			rb->xpay[c][dst] = NULL;
			rb->xplen[c][dst] = 0;
		}
	}
	for (int gi = 0; gi < rb->ngroups; gi++)
	{
		int			g = rb->groups[gi];
		uint32		e0 = cur->cols[g].estart[r];
		uint32		cnt = cur->cols[g].estart[r + 1] - e0;
		uint32		edst = rb->nelem[g];

		rb->estart[g][dst] = edst;
		if (edst + cnt > rb->ecap[g])
		{
			MemoryContext old = MemoryContextSwitchTo(rb->cx);
			uint32		oldcap = rb->ecap[g];
			uint32		newcap = Max(edst + cnt, Max(256, oldcap * 2));

			for (int k = rb->child_off[gi]; k < rb->child_off[gi + 1]; k++)
			{
				int			c = rb->children[k];

				rb->isnull[c] = rb->isnull[c] ? repalloc(rb->isnull[c], (Size) newcap * sizeof(bool)) : palloc0((Size) newcap * sizeof(bool));
				rb->tag[c] = rb->tag[c] ? repalloc(rb->tag[c], (Size) newcap) : palloc0((Size) newcap);
				if (rb->kinds[c] == SIFT_CELL_INT)
					rb->i[c] = rb->i[c] ? repalloc(rb->i[c], (Size) newcap * sizeof(int64)) : palloc0((Size) newcap * sizeof(int64));
				else if (rb->kinds[c] == SIFT_CELL_F8)
					rb->f[c] = rb->f[c] ? repalloc(rb->f[c], (Size) newcap * sizeof(double)) : palloc0((Size) newcap * sizeof(double));
				else
				{
					rb->s[c] = rb->s[c] ? repalloc(rb->s[c], (Size) newcap * sizeof(char *)) : palloc0((Size) newcap * sizeof(char *));
					rb->slen[c] = rb->slen[c] ? repalloc(rb->slen[c], (Size) newcap * sizeof(uint32)) : palloc0((Size) newcap * sizeof(uint32));
				}
				if (rb->xpay[c] != NULL)
				{
					rb->xpay[c] = repalloc(rb->xpay[c], (Size) newcap * sizeof(char *));
					rb->xplen[c] = repalloc(rb->xplen[c], (Size) newcap * sizeof(uint32));
					if (newcap > oldcap)
					{
						memset(rb->xpay[c] + oldcap, 0, (Size) (newcap - oldcap) * sizeof(char *));
						memset(rb->xplen[c] + oldcap, 0, (Size) (newcap - oldcap) * sizeof(uint32));
					}
				}
			}
			rb->ecap[g] = newcap;
			MemoryContextSwitchTo(old);
		}
		for (int k = rb->child_off[gi]; k < rb->child_off[gi + 1]; k++)
		{
			int			c = rb->children[k];
			const StageColView *cv = &cur->cols[c];

			for (uint32 j = 0; j < cnt; j++)
			{
				bool		nu = cv->all_null || (cv->isnull != NULL && cv->isnull[e0 + j]);

				rb->isnull[c][edst + j] = nu;
				rb->tag[c][edst + j] = cv->tag != NULL ? cv->tag[e0 + j] : 0;
				if (rb->kinds[c] == SIFT_CELL_INT)
					rb->i[c][edst + j] = nu ? 0 : cv->i[e0 + j];
				else if (rb->kinds[c] == SIFT_CELL_F8)
					rb->f[c][edst + j] = nu ? 0 : cv->f[e0 + j];
				else if (nu)
				{
					rb->s[c][edst + j] = NULL;
					rb->slen[c][edst + j] = 0;
				}
				else
				{
					rb->s[c][edst + j] = sift_str_arena_copy(&rb->strs, cv->s[e0 + j], cv->slen[e0 + j]);
					rb->slen[c][edst + j] = cv->slen[e0 + j];
				}
				if (cv->xpay != NULL && cv->xplen[e0 + j] > 0)
				{
					MemoryContext old = MemoryContextSwitchTo(rb->cx);

					if (rb->xpay[c] == NULL)
					{
						rb->xpay[c] = palloc0((Size) rb->ecap[g] * sizeof(char *));
						rb->xplen[c] = palloc0((Size) rb->ecap[g] * sizeof(uint32));
					}
					rb->xpay[c][edst + j] = memcpy(palloc(cv->xplen[e0 + j]), cv->xpay[e0 + j], cv->xplen[e0 + j]);
					rb->xplen[c][edst + j] = cv->xplen[e0 + j];
					MemoryContextSwitchTo(old);
				}
				else if (rb->xpay[c] != NULL)
				{
					rb->xpay[c][edst + j] = NULL;
					rb->xplen[c][edst + j] = 0;
				}
			}
		}
		rb->nelem[g] = edst + cnt;
		rb->estart[g][dst + 1] = rb->nelem[g];
	}
	rb->n++;
	w->gbuf_str_bytes += row_str;
}

SiftPartStreamWriter *
sift_part_stream_begin(SiftF2Build *bs, int part_idx, const SiftBuildSharedCodecs *shared, uint64 est_rows, uint64 est_bytes)
{
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift f2 stream writer");
	MemoryContext old = MemoryContextSwitchTo(cx);
	SiftPartStreamWriter *w = palloc0(sizeof(SiftPartStreamWriter));
	const SiftF2Rel *f = sift_f2_build_rel(bs);
	int			nc = Max(f->ncols, 1);

	w->bs = bs;
	w->rel = sift_f2_build_index(bs);
	w->f = f;
	w->part_id = (uint32) sift_f2_build_part_id(bs, part_idx);
	w->part_gen = sift_f2_build_part_gen(bs, part_idx);
	w->level = SIFT_MAX_PART_LEVEL;
	w->tier = SIFT_TIER_COLD_L2;
	w->budget = sift_f2_build_worker_budget(bs);
	w->shared = shared;
	w->cx = cx;
	w->granule_cx = sift_mem_allocset_create(cx, "sift f2 stream granule");
	/* check-memory: allow bounded to one granule */
	w->gbuf = sift_rowbuf_new(&f->spec);
	w->chunk_bodies = palloc0((Size) (nc + 1) * sizeof(SiftPartBuf));
	w->chunk_refs = palloc0((Size) (nc + 1) * sizeof(SiftChunkRef));
	w->gcols = palloc0((Size) nc * sizeof(SiftColIn));
	w->codec_plans = palloc0((Size) (nc + 1) * sizeof(SiftColCodecPlan));
	w->dcodes = palloc0((Size) nc * sizeof(SiftPartBuf));
	w->dict_seen = palloc0((Size) nc * sizeof(uint64 *));
	for (int c = 0; c <= nc; c++)
		buf_recycle(&w->chunk_bodies[c]);
	buf_recycle(&w->granule_enc);
	w->est_pages = Max(UINT64CONST(64), SIFT_PAYLOAD_PAGES(est_bytes) + 64);
	w->extlist_blk = InvalidBlockNumber;
	w->hdr_blk = InvalidBlockNumber;

	{
		SiftRows	dummy = {.ncols = f->ncols,.ncol_ids = f->spec.ncol_ids,.col_ids = f->spec.col_ids};

		w->range_types = sift_range_zone_types(w->rel, &dummy);
	}
	w->col_stats = sift_col_stats_begin((uint16) f->ncols);
	w->has_km_spec = sift_f2_rel_key_spec(f, &w->km_spec);
	if (w->has_km_spec)
		w->km_builder = sift_key_marks_begin(&w->km_spec, true);
	w->want_preagg = f->spec.preagg;
	if (w->want_preagg)
	{
		uint32		grows = (uint32) Max(sift_f2_granule_rows(), 1);

		w->pa_cap = (uint32) Max(64, (est_rows / Max(grows / 2, 1)) + 64);
		if (shared != NULL && shared->has_preagg_plan)
			w->pa = sift_preagg_v2_begin(&shared->preagg_plan, w->pa_cap, NULL);
	}
	{
		bool		exp_trigram = false;

		for (int c = 0; f->spec.skip_decl != NULL && c < f->ncols; c++)
		{
			w->has_explicit_skip |= f->spec.skip_decl[c] != 0;
			exp_trigram |= (f->spec.skip_decl[c] & SIFT_SKIP_DECL_TRIGRAM) != 0;
		}
		w->want_skip = w->has_explicit_skip || est_rows >= SIFT_AUX_SKIP_MIN_ROWS;
		if (w->want_skip)
		{
			w->skip_tab = palloc0(SKIP_TAB_N * sizeof(uint64));
			w->skip_tab_gen = palloc0(SKIP_TAB_N * sizeof(uint32));
			w->skip_sidx = palloc((Size) nc * (SIFT_SKIP_NKINDS + 1) * sizeof(int));
			memset(w->skip_sidx, 0xFF, (Size) nc * (SIFT_SKIP_NKINDS + 1) * sizeof(int));
			if (exp_trigram)
			{
				w->skip_tri_tab = palloc0(32768 * sizeof(uint32));
				w->skip_tris = palloc((SIFT_TRIGRAM_SATURATE + 1) * sizeof(uint32));
			}
		}
	}
	w->want_point = f->spec.ncol_ids == 0 && est_rows >= SIFT_POINT_MIN_ROWS;
	w->pt_mem_cap = Min((Size) (64 << 20), Max((Size) (128 << 10), w->budget / 4));
	if (f->spec.kll != NULL && est_rows >= SIFT_AUX_KLL_MIN_ROWS)
	{
		w->kll_cols = *f->spec.kll;
		for (int s = 0; s < w->kll_cols.n; s++)
			w->kll_cols.k[s] = (uint16) Min(w->kll_cols.k[s],
											(uint16) (est_rows < SIFT_AUX_KLL_FULL_ROWS ? SIFT_AUX_KLL_SMALL_K : UINT16_MAX));
		w->kll = sift_f2_kll_begin(cx, &w->kll_cols, w->part_gen);
		w->has_kll = true;
	}
	MemoryContextSwitchTo(old);
	return w;
}

void
sift_part_stream_set_flags(SiftPartStreamWriter *w, uint32 flags)
{
	w->extra_part_flags = flags;
}

uint64
sift_part_stream_bytes(const SiftPartStreamWriter *w)
{
	return w->stream_off + w->gbuf_str_bytes;
}

uint64
sift_part_stream_rows(const SiftPartStreamWriter *w)
{
	return w->total_rows + (uint64) w->gbuf->n;
}

void
sift_part_stream_free(SiftPartStreamWriter *w)
{
	Size		freed;

	if (w == NULL)
		return;
	if (w->bulk_run != NULL)
	{
		sift_bulk_run_abort(w->bulk_run);
		w->bulk_run = NULL;
	}
	if (w->fallback_open)
	{
		sift_bulk_end(&w->fallback_w);
		w->fallback_open = false;
	}
	freed = MemoryContextMemAllocated(w->cx, true);
	if (w->gbuf != NULL)
	{
		freed += MemoryContextMemAllocated(w->gbuf->cx, true);
		sift_rowbuf_free(w->gbuf);
		w->gbuf = NULL;
	}
	MemoryContextDelete(w->cx);
	sift_mem_release_os(freed);
}
