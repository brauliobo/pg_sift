/*
 * col/f2/compact/hybrid_point.c - the point directory (SEC_POINT) of a part written by hybrid compaction, rebuilt from the keys of its granules.
 * check-memory: allow-allocs bounded to tracked compaction memory context
 */
#include "core/host.h"

#include "col/f2/compact/hybrid.h"
#include "col/f2/point_dir.h"
#include "col/granule/int.h"
#include "col/granule/part/int.h"

static bool
point_leaf_has_exc(const SiftHybridCtx *hx, const SiftHybridOutGran *grans, uint32 ng, int leaf)
{
	for (uint32 g = 0; g < ng; g++)
	{
		const SiftHybridOutGran *og = &grans[g];

		if (og->is_pass)
		{
			const SiftHybridIn *hin = &hx->in[og->src_part];

			for (int e = 0; e < hin->nexcs; e++)
				if (hin->excs[e].granule == og->src_g && hin->excs[e].col == leaf)
					return true;
		}
		else
		{
			for (int e = 0; e < og->nexcs; e++)
				if (og->excs[e].col == leaf)
					return true;
		}
	}
	return false;
}

static SiftPartDicts *
build_point_rew_dicts(const SiftHybridCtx *hx, const SiftPointDir *pd, MemoryContext cx)
{
	const SiftHybridDictPlan *dp = &hx->dp;
	int			dom = dp->dominant;
	bool		seen[128] = {false};
	bool	   *seenp = hx->spec->ncols <= lengthof(seen) ? seen : palloc0(hx->spec->ncols);
	int			n = 0;
	SiftPartDicts *ds;
	MemoryContext old = MemoryContextSwitchTo(cx);

	for (int k = 0; k < pd->hdr.ncols; k++)
		for (int i = 0; i < pd->cols[k].nleaves; i++)
		{
			int			c = pd->cols[k].leaves[i];

			if (c < hx->spec->ncols && !seenp[c] && hx->spec->kinds[c] == SIFT_CELL_STR &&
				(dp->dicts[c] != NULL || dp->fsst_raw[c] != NULL))
			{
				seenp[c] = true;
				n++;
			}
		}
	if (n == 0)
	{
		MemoryContextSwitchTo(old);
		if (seenp != seen)
			pfree(seenp);
		return NULL;
	}
	ds = palloc0(sizeof(SiftPartDicts));
	ds->d = palloc0(n * sizeof(SiftPartDict));
	for (int c = 0; c < hx->spec->ncols; c++)
	{
		if (!seenp[c])
			continue;
		if (dp->dicts[c] != NULL)
		{
			const SiftDictEnc *enc = dp->dicts[c];
			SiftPartDict *d = &ds->d[ds->n++];
			uint64		total = 0;

			d->col = (uint16) c;
			d->kind = SIFT_DICT_KIND_STR;
			d->n = enc->n;
			/* check-memory: allow the offsets of the union dictionary of one output part */
			d->off = MemoryContextAllocHuge(CurrentMemoryContext, ((Size) enc->n + 1) * sizeof(uint32));
			for (uint32 i = 0; i < enc->n; i++)
				total += enc->len[i];
			/* check-memory: allow the strings of the union dictionary of one output part */
			d->bytes = MemoryContextAllocHuge(CurrentMemoryContext, Max(total, 1));
			total = 0;
			for (uint32 i = 0; i < enc->n; i++)
			{
				d->off[i] = (uint32) total;
				if (enc->len[i] > 0)
					memcpy(d->bytes + total, enc->p[i], enc->len[i]);
				total += enc->len[i];
			}
			d->off[enc->n] = (uint32) total;
		}
		else if (dp->fsst_raw[c] != NULL)
		{
			SiftDictKind kind = dp->is_zstd[c] ? SIFT_DICT_KIND_ZSTD : SIFT_DICT_KIND_FSST;
			const SiftPartDict *src = sift_part_dict_load(hx->rel, hx->in[dom].part, c, kind);

			if (src != NULL)
				ds->d[ds->n++] = *src;
		}
	}
	MemoryContextSwitchTo(old);
	if (seenp != seen)
		pfree(seenp);
	return ds->n > 0 ? ds : NULL;
}

bool
sift_hybrid_rebuild_point_dir(const SiftHybridCtx *hx, const SiftHybridOutGran *grans, uint32 ng,
							  uint64 nrows, uint64 part_bytes, SiftPartBuf *out)
{
	int			dom = hx->dp.dominant;
	int			nc = hx->spec->ncols;
	SiftPointDir *pd = sift_point_dir_open(hx->rel, hx->in[dom].part, CurrentMemoryContext);
	SiftPointCol kept[SIFT_POINT_MAX_COLS];
	int			nkeep = 0;
	uint64		spent = sizeof(SiftPointHdr);
	StringInfoData body;
	MemoryContext pcx,
				dcx;
	SiftPartDicts *rew_dicts;
	bool	   *want;

	if (pd == NULL || nrows < SIFT_POINT_MIN_ROWS || nrows > PG_UINT32_MAX || ng == 0 ||
		(uint64) ng > (UINT64CONST(1) << (32 - SIFT_POINT_ROW_BITS)))
	{
		if (pd != NULL)
			pfree(pd);
		return false;
	}
	dcx = sift_mem_allocset_create(CurrentMemoryContext, "sift hybrid point dicts");
	pcx = sift_mem_allocset_create(CurrentMemoryContext, "sift hybrid point gran");
	rew_dicts = build_point_rew_dicts(hx, pd, dcx);
	want = palloc0(Max(nc, 1));
	initStringInfo(&body);
	for (int k = 0; k < pd->hdr.ncols && nkeep < SIFT_POINT_MAX_COLS; k++)
	{
		const SiftPointCol *src = &pd->cols[k];
		bool		valid = src->nleaves > 0 && src->nleaves <= SIFT_POINT_MAX_COMP;
		uint64	   *raw_h;
		uint32	   *raw_r;
		uint32		nseen = 0;

		for (int i = 0; i < src->nleaves && valid; i++)
		{
			int			leaf = src->leaves[i];

			if (leaf >= nc || (hx->spec->kinds[leaf] != SIFT_CELL_INT && hx->spec->kinds[leaf] != SIFT_CELL_STR) ||
				point_leaf_has_exc(hx, grans, ng, leaf))
				valid = false;
		}
		if (!valid)
			continue;
		memset(want, 0, Max(nc, 1));
		for (int i = 0; i < src->nleaves; i++)
			want[src->leaves[i]] = true;
		/* check-memory: allow precomputed hashes of one key of the point directory, bounded by the part */
		raw_h = MemoryContextAllocHuge(CurrentMemoryContext, (Size) nrows * sizeof(uint64));
		/* check-memory: allow row refs of one key of the point directory, bounded by the part */
		raw_r = MemoryContextAllocHuge(CurrentMemoryContext, (Size) nrows * sizeof(uint32));
		for (uint32 g = 0; g < ng; g++)
		{
			const SiftHybridOutGran *og = &grans[g];
			uint32		gr_rows = og->gd.nrows;
			MemoryContext old = MemoryContextSwitchTo(pcx);
			char	   *rec;
			SiftGranuleView v;
			int64	   *ints[SIFT_POINT_MAX_COMP] = {0};
			const char **sp[SIFT_POINT_MAX_COMP] = {0};
			uint32	   *slen[SIFT_POINT_MAX_COMP] = {0};
			bool	   *nulls[SIFT_POINT_MAX_COMP] = {0};
			SiftChunk	chs[SIFT_POINT_MAX_COMP] = {{0}};
			SiftStrOwn	own[SIFT_POINT_MAX_COMP] = {{{0}}};
			bool		ch_open[SIFT_POINT_MAX_COMP] = {false};
			int			nn_pos[SIFT_POINT_MAX_COMP] = {0};

			if (og->rec != NULL)
			{
				v = sift_granule_open(hx->rel, og->rec, og->gd.data_len, &og->gd);
				v.dicts = rew_dicts;
			}
			else
			{
				SiftGranuleDesc gd;
				const SiftPart *part = hx->in[og->src_part].part;

				rec = sift_part_read_granule_cols(hx->rel, part, og->src_g, want, &gd);
				v = sift_granule_open_part(hx->rel, part, rec, gd.data_len, &gd);
			}
			for (int i = 0; i < src->nleaves; i++)
			{
				int			leaf = src->leaves[i];

				nulls[i] = palloc0(Max(gr_rows, 1));
				if (hx->spec->kinds[leaf] == SIFT_CELL_INT)
				{
					ints[i] = palloc(Max(gr_rows, 1) * sizeof(int64));
					sift_granule_ints(&v, leaf, ints[i], nulls[i]);
				}
				else
				{
					sift_chunk_open(&v, leaf + 1, &chs[i]);
					ch_open[i] = true;
					if (chs[i].ref->flags & SIFT_CHUNK_ALL_NULL)
						memset(nulls[i], 1, gr_rows);
					else
					{
						if (!(chs[i].ref->flags & SIFT_CHUNK_ALL_VALID) && chs[i].validity != NULL)
							for (uint32 r = 0; r < gr_rows; r++)
								nulls[i][r] = (chs[i].validity[r >> 3] & (1U << (r & 7))) == 0;
						if (chs[i].nnonnull > 0)
						{
							sp[i] = palloc((Size) chs[i].nnonnull * sizeof(char *));
							slen[i] = palloc((Size) chs[i].nnonnull * sizeof(uint32));
							sift_chunk_strs_own(&chs[i], 0, chs[i].nnonnull, sp[i], slen[i], &own[i]);
						}
					}
				}
			}
			for (uint32 r = 0; r < gr_rows; r++)
			{
				uint64		h = 0;
				bool		ok = true;

				for (int i = 0; i < src->nleaves; i++)
				{
					int			leaf = src->leaves[i];
					uint64		x = 0;

					if (nulls[i][r])
					{
						ok = false;
						continue;
					}
					if (hx->spec->kinds[leaf] == SIFT_CELL_INT)
						x = sift_point_hash_i64(ints[i][r]);
					else
					{
						int			idx = nn_pos[i]++;

						x = sift_point_hash_bytes(sp[i][idx], slen[i][idx]);
					}
					if (ok)
						h = i == 0 ? x : sift_point_hash_combine(h, x);
				}
				if (ok)
				{
					raw_h[nseen] = h;
					raw_r[nseen++] = (g << SIFT_POINT_ROW_BITS) | r;
				}
			}
			for (int i = 0; i < src->nleaves; i++)
			{
				sift_str_own_free(&own[i]);
				if (ch_open[i])
					sift_chunk_close(&chs[i]);
			}
			MemoryContextSwitchTo(old);
			MemoryContextReset(pcx);
		}
		if (nseen > 0 && nkeep < SIFT_POINT_MAX_COLS)
		{
			uint64		cost = sift_point_col_bytes(nseen);

			if (sift_point_dir_fits(spent, cost, part_bytes, 0))
			{
				SiftPointCol col = *src;

				sift_point_col_put(raw_h, raw_r, nseen, &body, &col);
				kept[nkeep++] = col;
				spent += cost;
			}
		}
		pfree(raw_r);
		pfree(raw_h);
	}
	pfree(want);
	MemoryContextDelete(pcx);
	MemoryContextDelete(dcx);
	pfree(pd);
	if (nkeep == 0)
	{
		pfree(body.data);
		return false;
	}
	{
		SiftPointHdr hdr = {.magic = SIFT_POINT_MAGIC,.version = SIFT_POINT_VERSION,.ncols = (uint16) nkeep};
		uint32		hdr_bytes = (uint32) (sizeof(hdr) + (Size) nkeep * sizeof(SiftPointCol));

		for (int i = 0; i < nkeep; i++)
		{
			kept[i].off_buckets += hdr_bytes;
			kept[i].off_entries += hdr_bytes;
		}
		sift_part_buf_append(out, &hdr, sizeof(hdr));
		sift_part_buf_append(out, kept, (uint64) nkeep * sizeof(SiftPointCol));
		sift_part_buf_append(out, body.data, (uint64) body.len);
		pfree(body.data);
	}
	return true;
}
