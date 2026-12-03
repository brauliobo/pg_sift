/*
 * agg/star/radix.c - Single-pass radix-partitioned external dimension store (agg/star/radix.h).
 */
/* check-memory: allow-allocs allocations scale with partition count and one spill record buffer */
#include "postgres.h"

#include "utils/memutils.h"

#include "agg/star/radix.h"
#include "core/memtrack.h"

SiftStarRadix *
sift_star_radix_new(MemoryContext cx)
{
	SiftStarRadix *rx = MemoryContextAllocZero(cx, sizeof(SiftStarRadix));

	rx->cx = cx;
	rx->nparts = 1;
	sift_bytes_init(&rx->rec, cx);
	return rx;
}

void
sift_star_radix_free(SiftStarRadix *rx)
{
	if (rx == NULL)
		return;
	if (rx->parts != NULL)
		sift_spill_free(rx->parts);
	if (rx->nulls != NULL)
		sift_spill_free(rx->nulls);
	if (rx->scan_buf != NULL)
		pfree(rx->scan_buf);
	if (rx->pend_cx != NULL)
		MemoryContextDelete(rx->pend_cx);
	if (rx->matched_parts != NULL)
	{
		for (uint32 i = 0; i < rx->matched_cap; i++)
			if (rx->matched_parts[i] != NULL)
				pfree(rx->matched_parts[i]);
		pfree(rx->matched_parts);
		pfree(rx->matched_words);
	}
	sift_bytes_free(&rx->rec);
	pfree(rx);
}

static void
encode_row(SiftBytes *buf, const SiftStarShape *sh, const SiftStarRow *row)
{
	sift_bytes_reset(buf);
	for (int k = 0; k < sh->nkeys; k++)
	{
		const uint8 isnull = row->key_null[k] ? 1 : 0;

		sift_bytes_put(buf, &isnull, 1);
		if (isnull)
			continue;
		if (sh->kcls[k] == SSC_STR)
		{
			sift_bytes_put(buf, &row->key_len[k], sizeof(uint32));
			if (row->key_len[k] > 0)
				sift_bytes_put(buf, row->key_p[k], row->key_len[k]);
		}
		else
			sift_bytes_put(buf, &row->key_i[k], sizeof(int64));
	}
	if (sift_star_period(sh->mode))
	{
		const uint8 ln = row->lo_null ? 1 : 0;
		const uint8 hn = row->hi_null ? 1 : 0;

		sift_bytes_put(buf, &ln, 1);
		sift_bytes_put(buf, &hn, 1);
		sift_bytes_put(buf, &row->lo, sizeof(int64));
		sift_bytes_put(buf, &row->hi, sizeof(int64));
	}
	for (int c = 0; c < sh->npay; c++)
	{
		const uint8 isnull = row->pay_null[c] ? 1 : 0;

		sift_bytes_put(buf, &isnull, 1);
		if (isnull)
			continue;
		if (sh->pcls[c] == SSC_STR)
		{
			sift_bytes_put(buf, &row->pay_len[c], sizeof(uint32));
			if (row->pay_len[c] > 0)
				sift_bytes_put(buf, row->pay_p[c], row->pay_len[c]);
		}
		else
			sift_bytes_put(buf, &row->pay_i[c], sizeof(int64));
	}
}

static void
decode_row(const uint8 *p, const SiftStarShape *sh, SiftStarRow *row)
{
	*row = (SiftStarRow) {0};
	for (int k = 0; k < sh->nkeys; k++)
	{
		row->key_null[k] = (*p++ != 0);
		if (row->key_null[k])
			continue;
		if (sh->kcls[k] == SSC_STR)
		{
			uint32		len;

			memcpy(&len, p, sizeof(uint32));
			p += sizeof(uint32);
			row->key_len[k] = len;
			row->key_p[k] = (const char *) p;
			p += len;
		}
		else
		{
			memcpy(&row->key_i[k], p, sizeof(int64));
			p += sizeof(int64);
		}
	}
	if (sift_star_period(sh->mode))
	{
		row->lo_null = (*p++ != 0);
		row->hi_null = (*p++ != 0);
		memcpy(&row->lo, p, sizeof(int64));
		p += sizeof(int64);
		memcpy(&row->hi, p, sizeof(int64));
		p += sizeof(int64);
	}
	for (int c = 0; c < sh->npay; c++)
	{
		row->pay_null[c] = (*p++ != 0);
		if (row->pay_null[c])
			continue;
		if (sh->pcls[c] == SSC_STR)
		{
			uint32		len;

			memcpy(&len, p, sizeof(uint32));
			p += sizeof(uint32);
			row->pay_len[c] = len;
			row->pay_p[c] = (const char *) p;
			p += len;
		}
		else
		{
			memcpy(&row->pay_i[c], p, sizeof(int64));
			p += sizeof(int64);
		}
	}
}

void
sift_star_radix_put(SiftStarRadix *rx, const SiftStarShape *sh, const SiftStarRow *row, bool is_null)
{
	encode_row(&rx->rec, sh, row);
	if (is_null)
	{
		if (rx->nulls == NULL)
			rx->nulls = sift_spill_create(rx->cx, 2);
		sift_spill_put(rx->nulls, 0, 0, rx->rec.buf, rx->rec.len);
		rx->nnull++;
		return;
	}
	else
	{
		const uint32 part = rx->nparts > 1 ? sift_star_row_part(sh, row, rx->nparts) : 0;

		sift_spill_put(rx->parts, part, part, rx->rec.buf, rx->rec.len);
		rx->nrows++;
		rx->bytes += rx->rec.len;
	}
}

static int64
dense_int_at(const void *base, uint8 width, uint32 slot)
{
	switch (width)
	{
		case 1:
			return ((const int8 *) base)[slot];
		case 2:
			return ((const int16 *) base)[slot];
		case 4:
			return ((const int32 *) base)[slot];
		default:
			return ((const int64 *) base)[slot];
	}
}

/* Drain all rows already buffered in dim (either dense or hash layout) into rx->parts */
void
sift_star_radix_spill_dim(SiftStarRadix *rx, const SiftStarDim *dim, uint32 nparts)
{
	const SiftStarShape *sh = &dim->shape;
	SiftStarRow row;

	rx->nparts = Max(nparts, 1);
	rx->parts = sift_spill_create(rx->cx, Max(rx->nparts, 2));
	rx->nrows = 0;
	rx->bytes = 0;

	if (dim->dense)
	{
		for (uint32 s = 0; s < dim->dcap; s++)
		{
			if (!((dim->dhas[s >> 6] >> (s & 63)) & 1))
				continue;
			row = (SiftStarRow) {0};
			row.key_i[0] = dim->dbase + (int64) s;
			for (int c = 0; c < sh->npay; c++)
			{
				row.pay_null[c] = ((dim->dnull[c][s >> 6] >> (s & 63)) & 1) != 0;
				if (row.pay_null[c])
					continue;
				if (sh->pcls[c] == SSC_STR)
				{
					const uint64 off = ((const uint64 *) dim->dpay[c])[s];

					row.pay_p[c] = dim->arena + off;
					row.pay_len[c] = dim->dlen[c][s];
				}
				else if (sh->pcls[c] == SSC_F64)
					row.pay_i[c] = ((const int64 *) dim->dpay[c])[s];
				else
					row.pay_i[c] = dense_int_at(dim->dpay[c], sh->pwidth[c], s);
			}
			sift_star_radix_put(rx, sh, &row, false);
		}
		return;
	}

	for (uint32 i = 0; i < dim->nrows; i++)
	{
		row = (SiftStarRow) {0};
		for (int k = 0; k < sh->nkeys; k++)
		{
			row.key_null[k] = dim->null[k][i] != 0;
			if (row.key_null[k])
				continue;
			if (sh->kcls[k] == SSC_STR)
			{
				row.key_p[k] = dim->arena + dim->col[k][i];
				row.key_len[k] = dim->len[k][i];
			}
			else
				row.key_i[k] = (int64) dim->col[k][i];
		}
		if (sift_star_period(sh->mode))
		{
			row.lo = dim->lo[i];
			row.hi = dim->hi[i];
			row.lo_null = row.hi_null = !dim->period_ok[i];
		}
		for (int c = 0; c < sh->npay; c++)
		{
			const int	col = sh->nkeys + c;

			row.pay_null[c] = dim->null[col][i] != 0;
			if (row.pay_null[c])
				continue;
			if (sh->pcls[c] == SSC_STR)
			{
				row.pay_p[c] = dim->arena + dim->col[col][i];
				row.pay_len[c] = dim->len[col][i];
			}
			else
				row.pay_i[c] = (int64) dim->col[col][i];
		}
		sift_star_radix_put(rx, sh, &row, false);
	}
}

bool
sift_star_radix_get(SiftStarRadix *rx, SiftSpillSet *set, uint32 part, const SiftStarShape *sh, SiftStarRow *row)
{
	uint64		tag;
	uint32		len;

	if (set == NULL || !sift_spill_get(set, part, &tag, &rx->scan_buf, &rx->scan_cap, &len))
		return false;
	decode_row(rx->scan_buf, sh, row);
	return true;
}

static void
save_radix_pending(SiftStarRadix *rx, const SiftStarShape *sh, const SiftStarRow *row)
{
	MemoryContext old;

	rx->pend_cx = rx->pend_cx ? (MemoryContextReset(rx->pend_cx), rx->pend_cx) : sift_mem_allocset_create(rx->cx, "sift star radix pending");
	old = MemoryContextSwitchTo(rx->pend_cx);
	rx->pend_row = *row;
	for (int k = 0; k < sh->nkeys; k++)
		if (sh->kcls[k] == SSC_STR && !row->key_null[k] && row->key_len[k] > 0)
			rx->pend_row.key_p[k] = memcpy(palloc(row->key_len[k]), row->key_p[k], row->key_len[k]);
	for (int c = 0; c < sh->npay; c++)
		if (sh->pcls[c] == SSC_STR && !row->pay_null[c] && row->pay_len[c] > 0)
			rx->pend_row.pay_p[c] = memcpy(palloc(row->pay_len[c]), row->pay_p[c], row->pay_len[c]);
	MemoryContextSwitchTo(old);
	rx->has_pending = true;
}

bool
sift_star_radix_load(SiftStarRadix *rx, uint32 part, const SiftStarShape *sh, SiftStarDim *dim,
					 bool chunked, bool rewind, bool in_keys, bool *chunk_more)
{
	SiftStarRow row;
	bool		fits = true;

	if (rewind)
	{
		sift_spill_rewind(rx->parts, part);
		rx->has_pending = false;
	}
	sift_star_dim_init(dim, sh);
	if (chunked)
	{
		if (rx->has_pending)
		{
			rx->has_pending = false;
			if (!sift_star_dim_add(dim, &rx->pend_row))
				ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
								errmsg("a row of a dimension of the star join does not fit one allocation"),
								errhint("Run the statement with sift.enable_agg = off.")));
		}
		*chunk_more = false;
		while (sift_star_radix_get(rx, rx->parts, part, sh, &row))
		{
			CHECK_FOR_INTERRUPTS();
			if (!sift_star_dim_add(dim, &row))
			{
				if (dim->nrows == 0)
					ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
									errmsg("a row of a dimension of the star join does not fit one allocation"),
									errhint("Run the statement with sift.enable_agg = off.")));
				save_radix_pending(rx, sh, &row);
				*chunk_more = true;
				break;
			}
		}
		sift_star_dim_finish(dim);
		dim->nnull = rx->nnull;
		return true;
	}
	while (fits && sift_star_radix_get(rx, rx->parts, part, sh, &row))
	{
		CHECK_FOR_INTERRUPTS();
		fits = in_keys ? sift_star_dim_add_key(dim, &row) : sift_star_dim_add(dim, &row);
	}
	if (fits)
		sift_star_dim_finish(dim);
	dim->nnull = rx->nnull;
	return fits;
}

static void
radix_repart(SiftStarRadix *rx, const SiftStarShape *sh, uint32 new_nparts)
{
	SiftSpillSet *old_parts = rx->parts;
	const uint32 old_nparts = rx->nparts;
	SiftStarRow row;

	rx->nparts = Max(new_nparts, 1);
	rx->parts = sift_spill_create(rx->cx, Max(rx->nparts, 2));
	rx->nrows = 0;
	rx->bytes = 0;
	rx->has_pending = false;
	for (uint32 p = 0; p < old_nparts; p++)
	{
		sift_spill_rewind(old_parts, p);
		while (sift_star_radix_get(rx, old_parts, p, sh, &row))
		{
			CHECK_FOR_INTERRUPTS();
			sift_star_radix_put(rx, sh, &row, false);
		}
	}
	sift_spill_free(old_parts);
}

bool
sift_star_radix_fit(SiftStarRadix *rx, uint32 part, const SiftStarShape *sh, SiftStarDim *dim,
					uint32 max_parts, bool can_repart, uint32 *nparts_io, bool *chunk_more)
{
	bool		fits;

	if (can_repart && *nparts_io < max_parts && sift_star_parts_split(sh))
	{
		const uint64 est = Max(rx->bytes * 2, rx->nrows * 64);
		uint32		want = *nparts_io;

		while (want < max_parts && est * 2 > sh->budget * (uint64) want)
			want <<= 1;
		if (want > *nparts_io)
		{
			radix_repart(rx, sh, want);
			*nparts_io = want;
		}
	}
	for (;;)
	{
		fits = sift_star_radix_load(rx, part, sh, dim, false, true, false, chunk_more);
		if ((fits && dim->bytes <= sh->budget / 2) || !can_repart || *nparts_io >= max_parts ||
			!sift_star_parts_split(sh) || !sift_star_dim_splits(dim, *nparts_io * 2))
			return fits;
		sift_star_dim_free(dim);
		*nparts_io *= 2;
		radix_repart(rx, sh, *nparts_io);
	}
}

void
sift_star_radix_accum_matched(SiftStarRadix *rx, uint32 slot_id, const SiftStarDim *dim)
{
	const uint32 words = (dim->nrows + 63) / 64;
	MemoryContext old;

	if (dim->matched == NULL || words == 0)
		return;
	old = MemoryContextSwitchTo(rx->cx);
	if (slot_id >= rx->matched_cap)
	{
		const uint32 ncap = Max(slot_id + 1, Max(rx->matched_cap * 2, 16));
		uint64	  **np = MemoryContextAllocZero(rx->cx, (Size) ncap * sizeof(uint64 *));
		uint32	   *nw = MemoryContextAllocZero(rx->cx, (Size) ncap * sizeof(uint32));

		if (rx->matched_parts != NULL)
		{
			memcpy(np, rx->matched_parts, (Size) rx->matched_cap * sizeof(uint64 *));
			memcpy(nw, rx->matched_words, (Size) rx->matched_cap * sizeof(uint32));
			pfree(rx->matched_parts);
			pfree(rx->matched_words);
		}
		rx->matched_parts = np;
		rx->matched_words = nw;
		rx->matched_cap = ncap;
	}
	if (rx->matched_parts[slot_id] == NULL)
	{
		rx->matched_parts[slot_id] = MemoryContextAllocZero(rx->cx, (Size) words * sizeof(uint64));
		rx->matched_words[slot_id] = words;
	}
	for (uint32 w = 0; w < Min(words, rx->matched_words[slot_id]); w++)
		rx->matched_parts[slot_id][w] |= dim->matched[w];
	MemoryContextSwitchTo(old);
}

void
sift_star_radix_merge_matched(const SiftStarRadix *rx, uint32 slot_id, SiftStarDim *dim)
{
	const uint32 words = (dim->nrows + 63) / 64;

	if (dim->matched == NULL || rx->matched_parts == NULL || slot_id >= rx->matched_cap || rx->matched_parts[slot_id] == NULL)
		return;
	for (uint32 w = 0; w < Min(words, rx->matched_words[slot_id]); w++)
		dim->matched[w] |= rx->matched_parts[slot_id][w];
}

void
sift_star_radix_stream_nulls(SiftStarRadix *rx, const SiftStarShape *sh, int d, SiftStarUnmatchedFn emit, void *ctx)
{
	MemoryContext cx = sift_mem_allocset_create(rx->cx, "sift agg star NULL keys");
	MemoryContext old = MemoryContextSwitchTo(cx);
	SiftStarDim batch;
	SiftStarRow row;
	bool		more;

	sift_spill_rewind(rx->nulls, 0);
	sift_star_dim_init(&batch, sh);
	do
	{
		more = sift_star_radix_get(rx, rx->nulls, 0, sh, &row);
		if (more && sift_star_dim_add(&batch, &row))
			continue;
		sift_star_dim_finish(&batch);
		MemoryContextSwitchTo(old);
		emit(ctx, d, &batch);
		MemoryContextSwitchTo(cx);
		MemoryContextReset(cx);
		sift_star_dim_init(&batch, sh);
		if (more && !sift_star_dim_add(&batch, &row))
			ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
							errmsg("a row of a dimension of the star join does not fit one allocation"),
							errhint("Run the statement with sift.enable_agg = off.")));
	} while (more);
	MemoryContextSwitchTo(old);
	MemoryContextDelete(cx);
}
