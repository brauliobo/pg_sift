/*
 * col/f2/build/stage_slice.c - zero-permute 256 KiB LZ4 slice encoding and
 * permutation/delete-hash helpers for Format 2 build staging.
 */
#include "postgres.h"

#include "access/transam.h"
#include "lib/stringinfo.h"
#include "miscadmin.h"
#include "storage/buffile.h"
#include "utils/memutils.h"

#include "col/codec/codec.h"
#include "col/compress.h"
#include "col/f2/build/stage_int.h"
#include "core/hash.h"

static int
pick_stage_alg(void)
{
	if (sift_colz_available(SIFT_CC_ALG_ZSTD))
		return SIFT_CC_ALG_ZSTD;
	if (sift_colz_available(SIFT_CC_ALG_LZ4))
		return SIFT_CC_ALG_LZ4;
	return SIFT_CC_ALG_NONE;
}

static inline int
row_at(const int *perm, int pos)
{
	return perm != NULL ? perm[pos] : pos;
}

static uint64
row_raw_est(const SiftRowBuf *rb, int r)
{
	uint64		bytes = SIFT_BOUND_BYTES + 16 + (uint64) rb->ncols * 10;

	for (int c = 0; c < rb->ncols; c++)
	{
		if (sift_rowbuf_is_child(rb, c))
			continue;
		if (rb->kinds[c] == SIFT_CELL_STR && !rb->isnull[c][r])
			bytes += rb->slen[c][r] + 4;
		if (rb->xpay[c] != NULL)
			bytes += rb->xplen[c][r] + 4;
	}
	for (int gi = 0; gi < rb->ngroups; gi++)
	{
		int			g = rb->groups[gi];
		uint32		e0 = rb->estart[g][r];
		uint32		e1 = rb->estart[g][r + 1];

		for (int k = rb->child_off[gi]; k < rb->child_off[gi + 1]; k++)
		{
			int			c = rb->children[k];

			bytes += (uint64) (e1 - e0) * 10;
			if (rb->kinds[c] == SIFT_CELL_STR)
			{
				for (uint32 j = e0; j < e1; j++)
					if (!rb->isnull[c][j])
						bytes += rb->slen[c][j] + 4;
			}
			if (rb->xpay[c] != NULL)
			{
				for (uint32 j = e0; j < e1; j++)
					bytes += rb->xplen[c][j] + 4;
			}
		}
	}
	return bytes;
}

static void
write_compact_u32s(const uint32 *vals, const bool *isnull, const int *perm, int lo, int hi, StringInfo out)
{
	uint32		nvals = (uint32) (hi - lo);
	uint32		first = 0,
				max_v = 0;
	bool		have = false,
				same = true;

	for (int k = lo; k < hi; k++)
	{
		int			idx = row_at(perm, k);

		if (isnull != NULL && isnull[idx])
			continue;
		if (!have)
		{
			first = vals[idx];
			have = true;
		}
		else if (vals[idx] != first)
			same = false;
		if (vals[idx] > max_v)
			max_v = vals[idx];
	}
	if (same)
	{
		appendStringInfoChar(out, STAGE_ENC_CONST);
		appendBinaryStringInfo(out, (const char *) &first, sizeof(uint32));
	}
	else if (max_v <= PG_UINT8_MAX)
	{
		appendStringInfoChar(out, STAGE_ENC_U8);
		enlargeStringInfo(out, (int) nvals);
		for (int k = lo; k < hi; k++)
			out->data[out->len++] = (char) ((uint8) vals[row_at(perm, k)]);
	}
	else if (max_v <= PG_UINT16_MAX)
	{
		appendStringInfoChar(out, STAGE_ENC_U16);
		enlargeStringInfo(out, (int) (nvals * sizeof(uint16)));
		for (int k = lo; k < hi; k++)
		{
			uint16		v = (uint16) vals[row_at(perm, k)];

			memcpy(out->data + out->len, &v, sizeof(uint16));
			out->len += sizeof(uint16);
		}
	}
	else
	{
		appendStringInfoChar(out, STAGE_ENC_RAW);
		if (perm == NULL)
			appendBinaryStringInfo(out, (const char *) (vals + lo), (int) (nvals * sizeof(uint32)));
		else
		{
			enlargeStringInfo(out, (int) (nvals * sizeof(uint32)));
			for (int k = lo; k < hi; k++)
			{
				memcpy(out->data + out->len, &vals[perm[k]], sizeof(uint32));
				out->len += sizeof(uint32);
			}
		}
	}
}

static void
write_compact_ints(const int64 *vals, const bool *isnull, const int *perm, int lo, int hi, StringInfo out)
{
	uint32		nvals = (uint32) (hi - lo);
	int64		min_v = PG_INT64_MAX,
				max_v = PG_INT64_MIN;
	uint64		span;

	for (int k = lo; k < hi; k++)
	{
		int			idx = row_at(perm, k);

		if (isnull != NULL && isnull[idx])
			continue;
		if (vals[idx] < min_v)
			min_v = vals[idx];
		if (vals[idx] > max_v)
			max_v = vals[idx];
	}
	if (min_v > max_v)
		min_v = max_v = 0;
	span = (uint64) max_v - (uint64) min_v;
	if (span == 0)
	{
		appendStringInfoChar(out, STAGE_ENC_CONST);
		appendBinaryStringInfo(out, (const char *) &min_v, sizeof(int64));
	}
	else if (span <= PG_UINT8_MAX)
	{
		appendStringInfoChar(out, STAGE_ENC_U8);
		appendBinaryStringInfo(out, (const char *) &min_v, sizeof(int64));
		enlargeStringInfo(out, (int) nvals);
		for (int k = lo; k < hi; k++)
		{
			int			idx = row_at(perm, k);
			uint64		d = (isnull != NULL && isnull[idx]) ? 0 : (uint64) vals[idx] - (uint64) min_v;

			out->data[out->len++] = (char) ((uint8) d);
		}
	}
	else if (span <= PG_UINT16_MAX)
	{
		appendStringInfoChar(out, STAGE_ENC_U16);
		appendBinaryStringInfo(out, (const char *) &min_v, sizeof(int64));
		enlargeStringInfo(out, (int) (nvals * sizeof(uint16)));
		for (int k = lo; k < hi; k++)
		{
			int			idx = row_at(perm, k);
			uint16		d = (uint16) ((isnull != NULL && isnull[idx]) ? 0 : (uint64) vals[idx] - (uint64) min_v);

			memcpy(out->data + out->len, &d, sizeof(uint16));
			out->len += sizeof(uint16);
		}
	}
	else if (span <= PG_UINT32_MAX)
	{
		appendStringInfoChar(out, STAGE_ENC_U32);
		appendBinaryStringInfo(out, (const char *) &min_v, sizeof(int64));
		enlargeStringInfo(out, (int) (nvals * sizeof(uint32)));
		for (int k = lo; k < hi; k++)
		{
			int			idx = row_at(perm, k);
			uint32		d = (uint32) ((isnull != NULL && isnull[idx]) ? 0 : (uint64) vals[idx] - (uint64) min_v);

			memcpy(out->data + out->len, &d, sizeof(uint32));
			out->len += sizeof(uint32);
		}
	}
	else
	{
		appendStringInfoChar(out, STAGE_ENC_RAW);
		if (perm == NULL)
			appendBinaryStringInfo(out, (const char *) (vals + lo), (int) (nvals * sizeof(int64)));
		else
		{
			enlargeStringInfo(out, (int) (nvals * sizeof(int64)));
			for (int k = lo; k < hi; k++)
			{
				memcpy(out->data + out->len, &vals[perm[k]], sizeof(int64));
				out->len += sizeof(int64);
			}
		}
	}
}

static void
write_col_slice_perm(const SiftRowBuf *rb, const int *perm, int lo, int hi, int c, bool empty_group, StringInfo out)
{
	uint32		nvals = (uint32) (hi - lo);
	uint8		flags = empty_group ? STAGE_COL_EMPTY_GROUP : 0;
	bool		all_null = true;
	bool		all_valid = true;
	bool		has_tag = false;
	bool		has_xpay = false;

	if (nvals == 0)
	{
		appendStringInfoChar(out, (char) (flags | STAGE_COL_EMPTY));
		return;
	}
	for (int k = lo; k < hi; k++)
	{
		int			idx = row_at(perm, k);
		bool		nu = rb->isnull[c][idx];

		all_null &= nu;
		all_valid &= !nu;
		has_tag |= rb->tag[c][idx] != 0;
		if (rb->xpay[c] != NULL && rb->xplen[c][idx] > 0)
			has_xpay = true;
	}
	if (all_null)
		flags |= STAGE_COL_ALL_NULL;
	else if (all_valid)
		flags |= STAGE_COL_ALL_VALID;
	if (has_tag)
		flags |= STAGE_COL_HAS_TAG;
	if (has_xpay)
		flags |= STAGE_COL_HAS_XPAY;
	appendStringInfoChar(out, (char) flags);
	if (!all_null && !all_valid)
	{
		if (perm == NULL)
			appendBinaryStringInfo(out, (const char *) (rb->isnull[c] + lo), (int) nvals);
		else
		{
			enlargeStringInfo(out, (int) nvals);
			for (int k = lo; k < hi; k++)
				out->data[out->len++] = (char) rb->isnull[c][perm[k]];
		}
	}
	if (has_tag)
	{
		if (perm == NULL)
			appendBinaryStringInfo(out, (const char *) (rb->tag[c] + lo), (int) nvals);
		else
		{
			enlargeStringInfo(out, (int) nvals);
			for (int k = lo; k < hi; k++)
				out->data[out->len++] = (char) rb->tag[c][perm[k]];
		}
	}
	if (!all_null)
	{
		if (rb->kinds[c] == SIFT_CELL_INT)
			write_compact_ints(rb->i[c], all_valid ? NULL : rb->isnull[c], perm, lo, hi, out);
		else if (rb->kinds[c] == SIFT_CELL_F8)
		{
			if (perm == NULL)
				appendBinaryStringInfo(out, (const char *) (rb->f[c] + lo), (int) (nvals * sizeof(double)));
			else
			{
				enlargeStringInfo(out, (int) (nvals * sizeof(double)));
				for (int k = lo; k < hi; k++)
				{
					memcpy(out->data + out->len, &rb->f[c][perm[k]], sizeof(double));
					out->len += sizeof(double);
				}
			}
		}
		else
		{
			write_compact_u32s(rb->slen[c], all_valid ? NULL : rb->isnull[c], perm, lo, hi, out);
			for (int k = lo; k < hi; k++)
			{
				int			idx = row_at(perm, k);

				if (!rb->isnull[c][idx] && rb->slen[c][idx] > 0)
					appendBinaryStringInfo(out, rb->s[c][idx], (int) rb->slen[c][idx]);
			}
		}
	}
	if (has_xpay)
	{
		if (perm == NULL)
			appendBinaryStringInfo(out, (const char *) (rb->xplen[c] + lo), (int) (nvals * sizeof(uint32)));
		else
		{
			enlargeStringInfo(out, (int) (nvals * sizeof(uint32)));
			for (int k = lo; k < hi; k++)
			{
				memcpy(out->data + out->len, &rb->xplen[c][perm[k]], sizeof(uint32));
				out->len += sizeof(uint32);
			}
		}
		for (int k = lo; k < hi; k++)
		{
			int			idx = row_at(perm, k);

			if (rb->xplen[c][idx] > 0)
				appendBinaryStringInfo(out, rb->xpay[c][idx], (int) rb->xplen[c][idx]);
		}
	}
}

static void
write_child_raw(const SiftRowBuf *rb, const int *perm, int lo, int hi, int g, const void *base, Size elem_sz, StringInfo out)
{
	const char *p = (const char *) base;

	for (int k = lo; k < hi; k++)
	{
		int			r = perm[k];
		uint32		e0 = rb->estart[g][r],
					e1 = rb->estart[g][r + 1];

		if (e1 > e0)
			appendBinaryStringInfo(out, p + (Size) e0 * elem_sz, (int) ((Size) (e1 - e0) * elem_sz));
	}
}

static void
write_child_compact_ints(const SiftRowBuf *rb, const int *perm, int lo, int hi, int c, int g,
						 uint32 nvals, bool all_valid, int64 min_v, int64 max_v, StringInfo out)
{
	const int64 *iv = rb->i[c];
	const bool *nu = all_valid ? NULL : rb->isnull[c];
	uint64		span = min_v <= max_v ? (uint64) max_v - (uint64) min_v : 0;
	uint8		enc;
	Size		w;

	if (min_v > max_v)
		min_v = 0;
	if (span == 0)
	{
		appendStringInfoChar(out, STAGE_ENC_CONST);
		appendBinaryStringInfo(out, (const char *) &min_v, sizeof(int64));
		return;
	}
	if (span > PG_UINT32_MAX)
	{
		appendStringInfoChar(out, STAGE_ENC_RAW);
		write_child_raw(rb, perm, lo, hi, g, iv, sizeof(int64), out);
		return;
	}
	enc = span <= PG_UINT8_MAX ? STAGE_ENC_U8 : (span <= PG_UINT16_MAX ? STAGE_ENC_U16 : STAGE_ENC_U32);
	w = enc == STAGE_ENC_U8 ? 1 : (enc == STAGE_ENC_U16 ? 2 : 4);
	appendStringInfoChar(out, (char) enc);
	appendBinaryStringInfo(out, (const char *) &min_v, sizeof(int64));
	enlargeStringInfo(out, (int) ((Size) nvals * w));
	for (int k = lo; k < hi; k++)
	{
		int			r = perm[k];

		for (uint32 j = rb->estart[g][r]; j < rb->estart[g][r + 1]; j++)
		{
			uint32		d = (uint32) ((nu != NULL && nu[j]) ? 0 : (uint64) iv[j] - (uint64) min_v);

			memcpy(out->data + out->len, &d, w);
			out->len += (int) w;
		}
	}
}

static void
write_child_compact_lens(const SiftRowBuf *rb, const int *perm, int lo, int hi, int c, int g,
						 uint32 nvals, bool all_valid, uint32 first_l, uint32 max_l, bool same_l, StringInfo out)
{
	const uint32 *lv = rb->slen[c];
	const bool *nu = all_valid ? NULL : rb->isnull[c];
	Size		w;

	if (same_l)
	{
		appendStringInfoChar(out, STAGE_ENC_CONST);
		appendBinaryStringInfo(out, (const char *) &first_l, sizeof(uint32));
		return;
	}
	if (max_l > PG_UINT16_MAX)
	{
		appendStringInfoChar(out, STAGE_ENC_RAW);
		write_child_raw(rb, perm, lo, hi, g, lv, sizeof(uint32), out);
		return;
	}
	w = max_l <= PG_UINT8_MAX ? 1 : 2;
	appendStringInfoChar(out, (char) (w == 1 ? STAGE_ENC_U8 : STAGE_ENC_U16));
	enlargeStringInfo(out, (int) ((Size) nvals * w));
	for (int k = lo; k < hi; k++)
	{
		int			r = perm[k];

		for (uint32 j = rb->estart[g][r]; j < rb->estart[g][r + 1]; j++)
		{
			uint32		v = (nu != NULL && nu[j]) ? 0 : lv[j];

			memcpy(out->data + out->len, &v, w);
			out->len += (int) w;
		}
	}
}

static void
write_child_slice_perm(const SiftRowBuf *rb, const int *perm, int lo, int hi, int c, int g, StringInfo out)
{
	uint32		nvals = 0;
	bool		all_null = true,
				all_valid = true,
				has_tag = false,
				has_xpay = false;
	uint8		flags = 0;
	int64		min_v = PG_INT64_MAX,
				max_v = PG_INT64_MIN;
	uint32		first_l = 0,
				max_l = 0;
	bool		have_l = false,
				same_l = true;

	if (perm == NULL)
	{
		write_col_slice_perm(rb, NULL, (int) rb->estart[g][lo], (int) rb->estart[g][hi], c, false, out);
		return;
	}
	for (int k = lo; k < hi; k++)
	{
		int			r = perm[k];
		uint32		e0 = rb->estart[g][r],
					e1 = rb->estart[g][r + 1];

		nvals += e1 - e0;
		for (uint32 j = e0; j < e1; j++)
		{
			bool		nu = rb->isnull[c][j];

			all_null &= nu;
			all_valid &= !nu;
			has_tag |= rb->tag[c][j] != 0;
			if (rb->xpay[c] != NULL && rb->xplen[c][j] > 0)
				has_xpay = true;
			if (!nu && rb->kinds[c] == SIFT_CELL_INT)
			{
				int64		v = rb->i[c][j];

				if (v < min_v)
					min_v = v;
				if (v > max_v)
					max_v = v;
			}
			else if (!nu && rb->kinds[c] == SIFT_CELL_STR)
			{
				uint32		lv = rb->slen[c][j];

				if (!have_l)
				{
					first_l = lv;
					have_l = true;
				}
				else if (lv != first_l)
					same_l = false;
				if (lv > max_l)
					max_l = lv;
			}
		}
	}
	if (nvals == 0)
	{
		appendStringInfoChar(out, (char) STAGE_COL_EMPTY);
		return;
	}
	flags |= all_null ? STAGE_COL_ALL_NULL : (all_valid ? STAGE_COL_ALL_VALID : 0);
	flags |= (has_tag ? STAGE_COL_HAS_TAG : 0) | (has_xpay ? STAGE_COL_HAS_XPAY : 0);
	appendStringInfoChar(out, (char) flags);
	if (!all_null && !all_valid)
		write_child_raw(rb, perm, lo, hi, g, rb->isnull[c], 1, out);
	if (has_tag)
		write_child_raw(rb, perm, lo, hi, g, rb->tag[c], 1, out);
	if (!all_null)
	{
		if (rb->kinds[c] == SIFT_CELL_INT)
			write_child_compact_ints(rb, perm, lo, hi, c, g, nvals, all_valid, min_v, max_v, out);
		else if (rb->kinds[c] == SIFT_CELL_F8)
			write_child_raw(rb, perm, lo, hi, g, rb->f[c], sizeof(double), out);
		else
		{
			write_child_compact_lens(rb, perm, lo, hi, c, g, nvals, all_valid, first_l, max_l, same_l, out);
			for (int k = lo; k < hi; k++)
			{
				int			r = perm[k];

				for (uint32 j = rb->estart[g][r]; j < rb->estart[g][r + 1]; j++)
					if (!rb->isnull[c][j] && rb->slen[c][j] > 0)
						appendBinaryStringInfo(out, rb->s[c][j], (int) rb->slen[c][j]);
			}
		}
	}
	if (has_xpay)
	{
		write_child_raw(rb, perm, lo, hi, g, rb->xplen[c], sizeof(uint32), out);
		for (int k = lo; k < hi; k++)
		{
			int			r = perm[k];

			for (uint32 j = rb->estart[g][r]; j < rb->estart[g][r + 1]; j++)
				if (rb->xplen[c][j] > 0)
					appendBinaryStringInfo(out, rb->xpay[c][j], (int) rb->xplen[c][j]);
		}
	}
}

static void
encode_chunk(const SiftRowBuf *rb, const int *perm, int lo, int hi, int row_base,
			 const SiftF2StageDel *dels, int ndels,
			 StringInfo raw, StringInfo comp_tmp, StageChunkHdr *hdr, StringInfo payloads)
{
	uint32		nrows = (uint32) (hi - lo);
	bool		all_frozen = true;
	uint8		cflags = 0;
	int			alg;

	SIFT_STAGE_COUNT(chunks_encoded);
	resetStringInfo(raw);
	for (int k = lo; k < hi; k++)
	{
		int			r = row_at(perm, k);

		if (rb->xmin[r] != FrozenTransactionId || rb->cmin[r] != 0)
		{
			all_frozen = false;
			break;
		}
	}
	if (all_frozen)
		cflags |= STAGE_CHUNK_ALL_FROZEN;
	appendStringInfoChar(raw, (char) cflags);
	write_compact_ints((const int64 *) rb->tid, NULL, perm, lo, hi, raw);
	if (perm == NULL)
	{
		if (!all_frozen)
		{
			appendBinaryStringInfo(raw, (const char *) (rb->xmin + lo), (int) (nrows * sizeof(uint32)));
			appendBinaryStringInfo(raw, (const char *) (rb->cmin + lo), (int) (nrows * sizeof(uint32)));
		}
	}
	else
	{
		if (!all_frozen)
		{
			enlargeStringInfo(raw, (int) (nrows * sizeof(uint32) * 2));
			for (int k = lo; k < hi; k++)
			{
				memcpy(raw->data + raw->len, &rb->xmin[perm[k]], sizeof(uint32));
				raw->len += sizeof(uint32);
			}
			for (int k = lo; k < hi; k++)
			{
				memcpy(raw->data + raw->len, &rb->cmin[perm[k]], sizeof(uint32));
				raw->len += sizeof(uint32);
			}
		}
	}
	for (int c = 0; c < rb->ncols; c++)
	{
		if (!sift_rowbuf_is_child(rb, c))
		{
			bool		is_grp = sift_rowbuf_is_group(rb, c);
			bool		empty_grp = is_grp;

			if (is_grp)
			{
				if (perm == NULL)
					empty_grp = rb->estart[c][hi] == rb->estart[c][lo];
				else
				{
					for (int k = lo; k < hi; k++)
					{
						int			r = perm[k];

						if (rb->estart[c][r + 1] > rb->estart[c][r])
						{
							empty_grp = false;
							break;
						}
					}
				}
			}
			write_col_slice_perm(rb, perm, lo, hi, c, empty_grp, raw);
			if (is_grp && !empty_grp)
			{
				uint32		first_c = 0,
							max_c = 0;
				bool		same_c = true;

				for (int k = lo; k < hi; k++)
				{
					int			r = row_at(perm, k);
					uint32		cnt = rb->estart[c][r + 1] - rb->estart[c][r];

					if (k == lo)
						first_c = cnt;
					else if (cnt != first_c)
						same_c = false;
					if (cnt > max_c)
						max_c = cnt;
				}
				if (same_c)
				{
					appendStringInfoChar(raw, STAGE_ENC_CONST);
					appendBinaryStringInfo(raw, (const char *) &first_c, sizeof(uint32));
				}
				else if (max_c <= PG_UINT8_MAX)
				{
					appendStringInfoChar(raw, STAGE_ENC_U8);
					enlargeStringInfo(raw, (int) nrows);
					for (int k = lo; k < hi; k++)
					{
						int			r = row_at(perm, k);

						raw->data[raw->len++] = (char) ((uint8) (rb->estart[c][r + 1] - rb->estart[c][r]));
					}
				}
				else if (max_c <= PG_UINT16_MAX)
				{
					appendStringInfoChar(raw, STAGE_ENC_U16);
					enlargeStringInfo(raw, (int) (nrows * sizeof(uint16)));
					for (int k = lo; k < hi; k++)
					{
						int			r = row_at(perm, k);
						uint16		cnt = (uint16) (rb->estart[c][r + 1] - rb->estart[c][r]);

						memcpy(raw->data + raw->len, &cnt, sizeof(uint16));
						raw->len += sizeof(uint16);
					}
				}
				else
				{
					appendStringInfoChar(raw, STAGE_ENC_RAW);
					enlargeStringInfo(raw, (int) (nrows * sizeof(uint32)));
					for (int k = lo; k < hi; k++)
					{
						int			r = row_at(perm, k);
						uint32		cnt = rb->estart[c][r + 1] - rb->estart[c][r];

						memcpy(raw->data + raw->len, &cnt, sizeof(uint32));
						raw->len += sizeof(uint32);
					}
				}
			}
		}
		else
			write_child_slice_perm(rb, perm, lo, hi, c, rb->parent[c], raw);
	}
	appendBinaryStringInfo(raw, (const char *) &ndels, sizeof(uint32));
	for (int i = 0; i < ndels; i++)
	{
		SiftF2StageDel rel_del = {
			.row_idx = dels[i].row_idx - (uint32) (lo - row_base),
			.xmax = dels[i].xmax,
			.cmax = dels[i].cmax
		};

		appendBinaryStringInfo(raw, (const char *) &rel_del, sizeof(rel_del));
	}

	alg = pick_stage_alg();
	*hdr = (StageChunkHdr) {.raw_len = (uint32) raw->len,.nrows = nrows,.ndels = (uint32) ndels,.alg = SIFT_CC_ALG_NONE};
	if (alg != SIFT_CC_ALG_NONE && raw->len >= 64)
	{
		Size		bound = sift_colz_bound(alg, (Size) raw->len);

		if (bound > 0 && bound <= MaxAllocSize)
		{
			Size		clen;

			enlargeStringInfo(comp_tmp, (int) bound);
			clen = sift_colz_compress(alg, 1, raw->data, (Size) raw->len, comp_tmp->data, bound);
			if (clen > 0 && clen * 20 < (Size) raw->len * 19)
			{
				hdr->alg = (uint8) alg;
				hdr->comp_len = (uint32) clen;
				appendBinaryStringInfo(payloads, comp_tmp->data, (int) clen);
				return;
			}
		}
	}
	hdr->comp_len = (uint32) raw->len;
	appendBinaryStringInfo(payloads, raw->data, raw->len);
}

void
sift_f2_stage_encode_slice_perm(const SiftRowBuf *rb, const int *perm, int lo, int hi, const SiftPartSpec *spec pg_attribute_unused(),
								const SiftF2StageDel *dels, int ndels, StringInfo out)
{
	int			total_rows = hi - lo;
	int			hdr_cap = Max(16, total_rows / 64);
	StageChunkHdr *hdrs = palloc((Size) hdr_cap * sizeof(StageChunkHdr)); /* check-memory: allow bounded by working SiftRowBuf cap */
	StringInfoData raw;
	StringInfoData comp_tmp;
	StringInfoData payloads;
	StageSliceHdr shdr = {.magic = STAGE_SLICE_MAGIC,.nrows = (uint32) total_rows,.ndels = (uint32) ndels};
	int			nchunks = 0;
	int			d_at = 0;

	initStringInfo(&raw);
	initStringInfo(&comp_tmp);
	initStringInfo(&payloads);
	for (int c_lo = lo; c_lo < hi;)
	{
		int			c_hi = c_lo;
		uint64		est = 0;
		int			d_start = d_at;

		while (c_hi < hi && (c_hi - c_lo) < SIFT_STAGE_CHUNK_ROWS)
		{
			uint64		add = row_raw_est(rb, row_at(perm, c_hi));

			if (c_hi > c_lo && est + add > SIFT_STAGE_CHUNK_TARGET_RAW)
				break;
			est += add;
			c_hi++;
		}
		while (d_at < ndels && dels[d_at].row_idx < (uint32) (c_hi - lo))
			d_at++;
		if (nchunks == hdr_cap)
		{
			hdr_cap = Max(hdr_cap * 2, nchunks + 1);
			hdrs = repalloc(hdrs, (Size) hdr_cap * sizeof(StageChunkHdr));
		}
		encode_chunk(rb, perm, c_lo, c_hi, lo, dels + d_start, d_at - d_start, &raw, &comp_tmp, &hdrs[nchunks++], &payloads);
		c_lo = c_hi;
	}
	shdr.nchunks = (uint32) nchunks;
	resetStringInfo(out);
	appendBinaryStringInfo(out, (const char *) &shdr, sizeof(shdr));
	appendBinaryStringInfo(out, (const char *) hdrs, (int) ((Size) nchunks * sizeof(StageChunkHdr)));
	appendBinaryStringInfo(out, payloads.data, payloads.len);
	pfree(hdrs);
	pfree(raw.data);
	pfree(comp_tmp.data);
	pfree(payloads.data);
}

void
sift_f2_stage_encode_slice(const SiftRowBuf *rb, int lo, int hi, const SiftPartSpec *spec,
						   const SiftF2StageDel *dels, int ndels, StringInfo out)
{
	sift_f2_stage_encode_slice_perm(rb, NULL, lo, hi, spec, dels, ndels, out);
}

Size
sift_f2_stage_measure_slice(const SiftRowBuf *rb, const SiftPartSpec *spec)
{
	StringInfoData out;
	Size		len;

	if (rb->n == 0)
		return 0;
	initStringInfo(&out);
	sift_f2_stage_encode_slice(rb, 0, rb->n, spec, NULL, 0, &out);
	len = (Size) out.len;
	pfree(out.data);
	return len;
}

Size
sift_f2_stage_stream_begin(BufFile *out, int *fileno, int64 *offset)
{
	StageSliceHdr shdr = {.magic = STAGE_SLICE_MAGIC,.nchunks = 0};

	BufFileTell(out, fileno, offset);
	BufFileWrite(out, &shdr, sizeof(shdr));
	return sizeof(shdr);
}

Size
sift_f2_stage_stream_chunk(const SiftRowBuf *rb, const SiftF2StageDel *dels, int ndels, BufFile *out)
{
	StringInfoData raw;
	StringInfoData comp_tmp;
	StringInfoData payload;
	StageChunkHdr hdr;
	Size		written;

	if (rb->n == 0)
		return 0;
	initStringInfo(&raw);
	initStringInfo(&comp_tmp);
	initStringInfo(&payload);
	encode_chunk(rb, NULL, 0, rb->n, 0, dels, ndels, &raw, &comp_tmp, &hdr, &payload);
	BufFileWrite(out, &hdr, sizeof(hdr));
	BufFileWrite(out, payload.data, payload.len);
	written = sizeof(hdr) + (Size) payload.len;
	pfree(raw.data);
	pfree(comp_tmp.data);
	pfree(payload.data);
	return written;
}

Size
sift_f2_stage_stream_end(BufFile *out)
{
	StageChunkHdr sentinel = {0};

	BufFileWrite(out, &sentinel, sizeof(sentinel));
	return sizeof(sentinel);
}

/* ---- Phase 1 permutation sort & delete-routing helpers ---- */

StageDelHash
sift_stage_del_hash_build(const SiftPendDelRec *ended, int nended)
{
	size_t		size = pg_nextpower2_64(2 * (uint64) Max(nended, 1));
	StageDelHash dh = {.ended = ended,.slots = palloc0(size * sizeof(uint32)),.mask = size - 1}; /* check-memory: allow bounded by working SiftRowBuf cap */

	for (int i = 0; i < nended; i++)
	{
		size_t		h = sift_fmix64(ended[i].tid) & dh.mask;

		while (dh.slots[h] != 0)
			h = (h + 1) & dh.mask;
		dh.slots[h] = (uint32) (i + 1);
	}
	return dh;
}

const SiftPendDelRec *
sift_stage_del_hash_find(const StageDelHash *dh, uint64 tid)
{
	size_t		h = sift_fmix64(tid) & dh->mask;

	while (dh->slots[h] != 0)
	{
		uint32		idx = dh->slots[h] - 1;

		if (dh->ended[idx].tid == tid)
			return &dh->ended[idx];
		h = (h + 1) & dh->mask;
	}
	return NULL;
}

typedef struct PermSortCtx
{
	const SiftRowBuf *rb;
	const uint16 *cols;
	const uint8 *flags;
	int			ncols;
} PermSortCtx;

typedef struct PermKeyed
{
	int64		key;
	int			row;
} PermKeyed;

static int
perm_row_cmp(const void *a, const void *b, void *arg)
{
	const PermSortCtx *x = arg;
	const SiftRowBuf *rb = x->rb;
	int			r1 = *(const int *) a,
				r2 = *(const int *) b;

	for (int k = 0; k < x->ncols; k++)
	{
		int			c = x->cols[k];
		bool		n1 = rb->isnull[c][r1],
					n2 = rb->isnull[c][r2];
		int			cmp = 0;

		if (n1 || n2)
			cmp = n1 == n2 ? 0 : ((n1 ? 1 : -1) * ((x->flags[k] & SIFT_KEY_NULLS_FIRST) ? -1 : 1));
		else
			cmp = sift_rowbuf_cmp_val(rb, c, r1, r2) * ((x->flags[k] & SIFT_KEY_DESC) ? -1 : 1);
		if (cmp != 0)
			return cmp;
	}
	return rb->tid[r1] < rb->tid[r2] ? -1 : rb->tid[r1] > rb->tid[r2];
}

static int
perm_keyed_cmp(const PermKeyed *a, const PermKeyed *b, const PermSortCtx *ctx)
{
	if (a->key != b->key)
		return a->key < b->key ? -1 : 1;
	return perm_row_cmp(&a->row, &b->row, (void *) ctx);
}

#define ST_SORT sort_perm_keyed
#define ST_ELEMENT_TYPE PermKeyed
#define ST_COMPARE_ARG_TYPE PermSortCtx
#define ST_COMPARE(a, b, ctx) perm_keyed_cmp((a), (b), (ctx))
#define ST_SCOPE static
#define ST_DEFINE
#include "lib/sort_template.h"

void
sift_stage_sort_perm(const SiftRowBuf *rb, const SiftPartSpec *spec, int *perm)
{
	PermSortCtx ctx = {rb, spec->sort_cols, spec->sort_flags, spec->nsort};

	if (ctx.ncols > 0 && rb->kinds[ctx.cols[0]] == SIFT_CELL_INT)
	{
		/* check-memory: allow bounded by working SiftRowBuf cap */
		PermKeyed  *keyed = MemoryContextAllocHuge(CurrentMemoryContext, (Size) rb->n * sizeof(PermKeyed));
		int			c0 = ctx.cols[0];
		bool		nf = (ctx.flags[0] & SIFT_KEY_NULLS_FIRST) != 0;
		bool		desc = (ctx.flags[0] & SIFT_KEY_DESC) != 0;

		for (int r = 0; r < rb->n; r++)
		{
			int64		k = rb->isnull[c0][r] ? (nf ? PG_INT64_MIN : PG_INT64_MAX) : (desc ? ~rb->i[c0][r] : rb->i[c0][r]);

			keyed[r] = (PermKeyed) {k, r};
		}
		sort_perm_keyed(keyed, rb->n, &ctx);
		for (int r = 0; r < rb->n; r++)
			perm[r] = keyed[r].row;
		pfree(keyed);
		return;
	}
	for (int r = 0; r < rb->n; r++)
		perm[r] = r;
	qsort_arg(perm, rb->n, sizeof(int), perm_row_cmp, &ctx);
}

int
sift_stage_find_split_perm(const SiftRowBuf *rb, const int *perm, int lo, int hi, const uint8 *bound)
{
	while (lo < hi)
	{
		int			mid = lo + (hi - lo) / 2;

		if (memcmp(rb->keys[perm[mid]], bound, SIFT_BOUND_BYTES) < 0)
			lo = mid + 1;
		else
			hi = mid;
	}
	return lo;
}
