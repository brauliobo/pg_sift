/*
 * col/granule/codes.c - the codes of a dictionary coded string column of a granule, for a consumer that groups by them and needs a string once for each distinct value.
 */
#include "core/host.h"

#include "col/dict_stats.h"
#include "col/granule/int.h"
#include "core/damage.h"

static const SiftPartDict *
sift_part_dict_find(const SiftPartDicts *ds, int col, SiftDictKind kind)
{
	for (int i = 0; ds != NULL && i < ds->n; i++)
		if (ds->d[i].col == col && ds->d[i].kind == kind && ds->d[i].n != 0)
			return &ds->d[i];
	return NULL;
}

const SiftPartDict *
sift_granule_part_dict(const SiftGranuleView *v, int col, SiftDictKind kind)
{
	if (v->load_dict != NULL)
		return v->load_dict(v->dict_rel, v->dict_part, col, kind);
	return sift_part_dict_find(v->dicts, col, kind);
}

bool
sift_chunk_open_dict_codes(const SiftGranuleView *v, int col, SiftChunk *c, SiftGranuleDict *d, const char **codes, uint32 *codes_len)
{
	sift_chunk_open_col(v, col, c);
	if (c->enc != SIFT_CENC_DICT_CODE)
	{
		sift_chunk_close(c);
		return false;
	}
	sift_chunk_dict(c, d, codes, codes_len);
	return true;
}

uint32
sift_granule_dict_code(int64 v, const SiftGranuleDict *d)
{
	if (v < 0 || v >= d->n)
		SIFT_FAIL_CORRUPT("sift: a dictionary code is past its dictionary");
	return (uint32) v;
}

void
sift_cc_blob_u32(const char *p, uint32 avail, uint32 nvals, uint32 max_val, uint32 *out)
{
	SiftCc	   *cc = sift_cc_blob_open(p, avail, nvals, NULL);

	if (nvals > 0)
	{
		uint32		hi = 0;

		if (sift_cc_min(cc) < 0 || sift_cc_max(cc) >= (int64) max_val)
		{
			sift_cc_close(cc);
			SIFT_FAIL_CORRUPT("sift: a dictionary code is past its dictionary");
		}
		SIFT_EXEC_DICT_STAT_INC(code_u32_decodes);
		sift_cc_decode_u32(cc, out);
		for (uint32 i = 0; i < nvals; i++)
			if (out[i] > hi)
				hi = out[i];
		if (hi >= max_val)
		{
			sift_cc_close(cc);
			SIFT_FAIL_CORRUPT("sift: a dictionary code is past its dictionary");
		}
	}
	sift_cc_close(cc);
}

bool
sift_granule_str_codes_cap(const SiftGranuleView *v, int col, uint32 *codes, uint32 cap, bool *isnull, SiftGranuleDict *dict)
{
	SiftChunk	c;
	const char *blob;
	uint32		blob_len;
	const uint32 need = (uint32) SIFT_CC_CAP32(0);

	if (!sift_chunk_open_dict_codes(v, col, &c, dict, &blob, &blob_len))
		return false;
	if (c.nnonnull == 0)
	{
		if (c.nrows > 0)
		{
			memset(isnull, 1, (size_t) c.nrows);
			memset(codes, 0, (size_t) c.nrows * sizeof(uint32));
		}
		sift_chunk_close(&c);
		return true;
	}
	if (cap >= (uint32) SIFT_CC_CAP32(c.nnonnull) && cap >= need)
	{
		sift_cc_blob_u32(blob, blob_len, c.nnonnull, dict->n, codes);
		if (c.nnonnull == c.nrows)
			memset(isnull, 0, (size_t) c.nrows);
		else
		{
			int			k = c.nnonnull;

			for (int r = c.nrows - 1; r >= 0; r--)
			{
				isnull[r] = !sift_chunk_row_valid(&c, r);
				codes[r] = isnull[r] ? 0 : codes[--k];
			}
		}
	}
	else
	{
		uint32	   *vals = sift_alloc(SIFT_CC_CAP32(c.nnonnull) * sizeof(uint32));

		sift_cc_blob_u32(blob, blob_len, c.nnonnull, dict->n, vals);
		if (c.nnonnull == c.nrows)
		{
			memset(isnull, 0, (size_t) c.nrows);
			memcpy(codes, vals, (size_t) c.nrows * sizeof(uint32));
		}
		else
		{
			int			k = 0;

			for (int r = 0; r < c.nrows; r++)
			{
				isnull[r] = !sift_chunk_row_valid(&c, r);
				codes[r] = isnull[r] ? 0 : vals[k++];
			}
		}
		sift_free(vals);
	}
	sift_chunk_close(&c);
	return true;
}

bool
sift_granule_str_codes(const SiftGranuleView *v, int col, uint32 *codes, bool *isnull, SiftGranuleDict *dict)
{
	return sift_granule_str_codes_cap(v, col, codes, 0, isnull, dict);
}

static inline void
put_dict_code(SiftCc *cc, SiftChunk *c, uint32 dict_n, uint32 pos, int64 val, uint32 *codes, uint64 *valid)
{
	if (val < 0 || val >= (int64) dict_n)
	{
		sift_cc_close(cc);
		sift_chunk_close(c);
		SIFT_FAIL_CORRUPT("sift: a dictionary code is past its dictionary");
	}
	codes[pos] = (uint32) val;
	valid[pos >> 6] |= UINT64CONST(1) << (pos & 63);
}

bool
sift_granule_str_codes_runs(const SiftGranuleView *v, int col, const uint32 (*runs)[2], int nruns,
							uint32 *codes, uint64 *valid, SiftGranuleDict *dict)
{
	SiftChunk	c;
	const char *blob;
	uint32		blob_len;
	SiftCc	   *cc;
	int64		tmp[1024 + 16];
	int			cur_word = 0;
	int			cur_rank = 0;

	if (!sift_chunk_open_dict_codes(v, col, &c, dict, &blob, &blob_len))
		return false;
	if (c.nnonnull == 0 || nruns <= 0)
	{
		sift_chunk_close(&c);
		return true;
	}
	cc = sift_cc_blob_open(blob, blob_len, c.nnonnull, NULL);
	if (sift_cc_min(cc) < 0 || sift_cc_max(cc) >= (int64) dict->n)
	{
		sift_cc_close(cc);
		sift_chunk_close(&c);
		SIFT_FAIL_CORRUPT("sift: a dictionary code is past its dictionary");
	}
	for (int r = 0; r < nruns; r++)
	{
		const uint32 start = runs[r][0];
		const uint32 end = runs[r][1];

		if (start >= end)
			continue;
		if (end > (uint32) c.nrows)
		{
			sift_cc_close(cc);
			sift_chunk_close(&c);
			SIFT_FAIL_CORRUPT("sift: element run is past its chunk");
		}
		for (uint32 at = start; at < end; at += 1024)
		{
			const uint32 cnt = Min((uint32) 1024, end - at);

			if (c.nnonnull == c.nrows)
			{
				sift_cc_decode_range(cc, at, cnt, tmp);
				for (uint32 i = 0; i < cnt; i++)
					put_dict_code(cc, &c, dict->n, at + i, tmp[i], codes, valid);
			}
			else
			{
				const int	k0 = sift_chunk_rank_advance(&c, &cur_word, &cur_rank, (int) at);
				const int	k1 = sift_chunk_rank_advance(&c, &cur_word, &cur_rank, (int) (at + cnt));

				if (k1 > k0)
				{
					uint32		j = 0;

					sift_cc_decode_range(cc, (uint32) k0, (uint32) (k1 - k0), tmp);
					for (uint32 i = 0; i < cnt; i++)
						if (sift_chunk_row_valid(&c, (int) (at + i)))
							put_dict_code(cc, &c, dict->n, at + i, tmp[j++], codes, valid);
				}
			}
		}
	}
	sift_cc_close(cc);
	sift_chunk_close(&c);
	return true;
}
