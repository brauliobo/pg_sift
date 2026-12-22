/*
 * col/granule/enc_frame.c - the framed chunks (SIFT_ENC_FRAMED, col/granule/granule.h): the frames of 256 values a writer cuts a STR_BLOCK or FLOAT_BSS chunk of a sift_table part into, and the
 * readers of a range of values or of one value that inflate only the frames they touch.
 */
#include "postgres.h"

#include "col/cfilt_stats.h"
#include "col/codec/codec.h"
#include "col/compress.h"
#include "col/granule/filter.h"
#include "col/granule/granule.h"
#include "col/granule/int.h"
#include "core/par/sbuf.h"
#include "core/damage.h"
#include "core/popcount.h"

#define FRAME_HDR_BYTES		8

void
sift_frames_put(StringInfo s, int nn, SiftFramePut put, void *arg)
{
	SiftChunkFrameHdr hdr = {(uint32) ((nn + SIFT_FRAME_ROWS - 1) / SIFT_FRAME_ROWS), SIFT_FRAME_ROWS};
	uint32	   *off = sift_alloc0((hdr.nframes + 1) * sizeof(uint32));
	StringInfoData frames;
	uint32		table = MAXALIGN((hdr.nframes + 1) * sizeof(uint32));

	sift_sb_init(&frames);
	for (uint32 f = 0; f < hdr.nframes; f++)
	{
		put(&frames, (int) (f * SIFT_FRAME_ROWS), Min(SIFT_FRAME_ROWS, nn - (int) (f * SIFT_FRAME_ROWS)), arg);
		sift_sb_pad8(&frames);
		off[f + 1] = frames.len;
	}
	sift_sb_append(s, (char *) &hdr, sizeof(hdr));
	sift_sb_append(s, (char *) off, (hdr.nframes + 1) * sizeof(uint32));
	sift_sb_spaces(s, table - (hdr.nframes + 1) * sizeof(uint32));
	sift_sb_append(s, frames.data, frames.len);
	sift_free(off);
	sift_free(frames.data);
}

bool
sift_chunk_framed(const SiftChunk *c)
{
	return (c->ref->enc & SIFT_ENC_FRAMED) != 0;
}

/* Frame f of the chunk: its bytes and their length, and how many values it holds */
static const char *
frame_at(const SiftChunk *c, uint32 f, uint32 *len, int *cnt)
{
	SiftChunkFrameHdr hdr;
	uint32		lo,
				hi,
				table;

	if (c->body_len < FRAME_HDR_BYTES)
		SIFT_FAIL_CORRUPT("sift: a framed chunk is shorter than its header");
	memcpy(&hdr, c->body, sizeof(hdr));
	if (hdr.frame_rows != SIFT_FRAME_ROWS || hdr.nframes != (uint32) ((c->nnonnull + SIFT_FRAME_ROWS - 1) / SIFT_FRAME_ROWS) || f >= hdr.nframes)
		SIFT_FAIL_CORRUPT("sift: a framed chunk of %d values has %u frames of %u", c->nnonnull, hdr.nframes, hdr.frame_rows);
	table = FRAME_HDR_BYTES + MAXALIGN((hdr.nframes + 1) * sizeof(uint32));
	if (c->body_len < table)
		SIFT_FAIL_CORRUPT("sift: a framed chunk is shorter than its table of frames");
	memcpy(&lo, c->body + FRAME_HDR_BYTES + f * sizeof(uint32), 4);
	memcpy(&hi, c->body + FRAME_HDR_BYTES + (f + 1) * sizeof(uint32), 4);
	if (lo > hi || hi > c->body_len - table)
		SIFT_FAIL_CORRUPT("sift: a frame of a framed chunk is past its end");
	*len = hi - lo;
	*cnt = Min(SIFT_FRAME_ROWS, c->nnonnull - (int) (f * SIFT_FRAME_ROWS));
	return c->body + table + lo;
}

static const uint8 *
frame_str_blob(const SiftChunk *c, uint32 f, uint32 *len, int *cnt)
{
	uint32		avail;
	const char *p = frame_at(c, f, &avail, cnt);

	if (avail < 8)
		SIFT_FAIL_CORRUPT("sift: a frame of strings is shorter than its length");
	memcpy(len, p, 4);
	if (*len > avail - 8)
		SIFT_FAIL_CORRUPT("sift: a frame of strings of %u bytes does not fit its chunk of %u", *len, avail);
	return (const uint8 *) p + 8;
}

int
sift_frame_strs(const SiftChunk *c, uint32 f, uint32 **off, char **bytes)
{
	uint32		len;
	int			cnt;
	const uint8 *blob = frame_str_blob(c, f, &len, &cnt);

	sift_cc_decode_strs_dict(NULL, blob, len, cnt, cnt, 0, off, bytes, NULL);
	return cnt;
}

void
sift_frames_strs(const SiftChunk *c, int k0, int k1, const char **p, uint32 *len, void **bytes_out)
{
	const uint32 f0 = k0 / SIFT_FRAME_ROWS,
				f1 = (k1 - 1) / SIFT_FRAME_ROWS;
	uint64		total = 0;
	char	   *all;

	if (k1 <= k0)
		return;
	for (uint32 f = f0; f <= f1; f++)
	{
		uint32		len;
		int			cnt;
		const uint8 *blob = frame_str_blob(c, f, &len, &cnt);

		total += sift_cc_strs_bytes(blob, len, cnt);
	}
	if (total > UINT32_MAX || total >= SIZE_MAX)
		SIFT_DAMAGE_DATA(NULL, errmsg("sift: the strings of %u frames are %llu bytes, more than a chunk holds", f1 - f0 + 1, (unsigned long long) total));
	all = sift_alloc_huge(total + 1);
	for (uint32 f = f0, at = 0; f <= f1; f++)
	{
		const int	base = (int) (f * SIFT_FRAME_ROWS);
		uint32		blob_len,
					off[SIFT_FRAME_ROWS + 1];
		int			cnt;
		const uint8 *blob = frame_str_blob(c, f, &blob_len, &cnt);

		sift_cc_decode_strs_into(blob, blob_len, cnt, off, all + at, total - at + 1);
		for (int k = Max(k0 - base, 0); k < Min(k1 - base, cnt); k++)
		{
			p[base + k - k0] = all + at + off[k];
			len[base + k - k0] = off[k + 1] - off[k];
		}
		at += off[cnt];
	}
	if (bytes_out != NULL)
		*bytes_out = all;
}

void
sift_frames_strs_sel(const SiftChunk *c, const uint32 *idx, int n, const char **p, uint32 *len)
{
	for (int i = 0; i < n;)
	{
		uint32		frame = idx[i] / SIFT_FRAME_ROWS,
					base = frame * SIFT_FRAME_ROWS;
		uint32	   *off;
		char	   *bytes;
		int			cnt = sift_frame_strs(c, frame, &off, &bytes);

		do
		{
			uint32		k = idx[i] - base;

			if (k >= (uint32) cnt)
				SIFT_FAIL_CORRUPT("sift: a string rank is past its frame");
			p[i] = bytes + off[k];
			len[i] = off[k + 1] - off[k];
			i++;
		} while (i < n && idx[i] / SIFT_FRAME_ROWS == frame);
		sift_free(off);
	}
}

void
sift_frames_block_strs(const SiftChunk *c, uint32 **offs, char **bytes)
{
	const int	nn = c->nnonnull;
	const char **p = sift_alloc(Max(nn, 1) * sizeof(char *));
	uint32	   *len = sift_alloc(Max(nn, 1) * sizeof(uint32));
	uint32	   *o = sift_alloc((nn + 1) * sizeof(uint32));
	void	   *all = NULL;

	if (nn > 0)
		sift_frames_strs(c, 0, nn, p, len, &all);
	else
		all = sift_alloc0(1);
	for (int k = 0; k < nn; k++)
		o[k] = p[k] - (char *) all;
	o[nn] = nn > 0 ? o[nn - 1] + len[nn - 1] : 0;
	*offs = o;
	*bytes = all;
	sift_free(p);
	sift_free(len);
}

void
sift_frame_f8_put(StringInfo s, const double *vals, int cnt, int alg)
{
	uint8	   *planes = sift_alloc((Size) cnt * 8);
	uint32		hdr[3] = {0, (uint32) cnt * 8, (uint32) cnt * 8};
	Size		cap = alg > 0 ? sift_colz_bound(alg, (Size) cnt * 8) : 0,
				clen = 0;
	char	   *buf = cap > 0 ? sift_alloc(cap) : NULL;

	for (int i = 0; i < cnt; i++)
		for (int b = 0; b < 8; b++)
			planes[b * cnt + i] = ((const uint8 *) &vals[i])[b];
	if (buf != NULL)
		clen = sift_colz_compress(alg, 0, planes, (Size) cnt * 8, buf, cap);
	if (clen != 0 && clen < (Size) cnt * 8)
	{
		hdr[0] = alg;
		hdr[2] = (uint32) clen;
		sift_sb_append(s, (char *) hdr, sizeof(hdr));
		sift_sb_append(s, buf, clen);
	}
	else
	{
		sift_sb_append(s, (char *) hdr, sizeof(hdr));
		sift_sb_append(s, (char *) planes, (Size) cnt * 8);
	}
	sift_free(planes);
	if (buf != NULL)
		sift_free(buf);
}

void
sift_frames_f8(const SiftChunk *c, int k0, int k1, double *out)
{
	if (k1 <= k0)
		return;
	for (uint32 f = k0 / SIFT_FRAME_ROWS; f <= (uint32) ((k1 - 1) / SIFT_FRAME_ROWS); f++)
	{
		uint32		len,
					hdr[3];
		int			cnt;
		const char *p = frame_at(c, f, &len, &cnt);
		const int	base = (int) (f * SIFT_FRAME_ROWS);
		uint8	   *planes;

		if (len < sizeof(hdr))
			SIFT_FAIL_CORRUPT("sift: a frame of doubles is shorter than its header");
		memcpy(hdr, p, sizeof(hdr));
		if (hdr[1] != (uint32) cnt * 8 || hdr[2] > len - sizeof(hdr) || (hdr[0] == 0 && hdr[2] != hdr[1]))
			SIFT_FAIL_CORRUPT("sift: a frame of %d doubles claims %u bytes in %u", cnt, hdr[1], hdr[2]);
		planes = sift_alloc(hdr[1] + 8);
		if (hdr[0] == 0)
			memcpy(planes, p + sizeof(hdr), hdr[1]);
		else
		{
			if (hdr[0] != SIFT_CC_ALG_LZ4 && hdr[0] != SIFT_CC_ALG_ZSTD)
				SIFT_FAIL_CORRUPT("sift: a frame of doubles has unknown compression algorithm %u", hdr[0]);
			if (!sift_colz_available((int) hdr[0]))
			{
				sift_free(planes);
				sift_colz_require((int) hdr[0], "double frame");
			}
			if (!sift_colz_decompress(hdr[0], p + sizeof(hdr), hdr[2], planes, hdr[1]))
				SIFT_FAIL_CORRUPT("sift: a frame of doubles does not inflate to its length");
		}
		{
			const int	lo = Max(k0 - base, 0);
			const int	hi = Min(k1 - base, cnt);

			if (hi > lo)
				sift_cck->bss_decode_f8(planes, (uint32) cnt, (uint32) lo, (uint32) (hi - lo),
										out + base + lo - k0);
		}
		sift_free(planes);
	}
}

void
sift_frames_f8_sel(const SiftChunk *c, const uint32 *idx, int m, double *out)
{
	double		fbuf[SIFT_FRAME_ROWS];

	for (int i = 0; i < m;)
	{
		uint32		frame = idx[i] / SIFT_FRAME_ROWS;
		int			base = (int) (frame * SIFT_FRAME_ROWS);
		int			cnt = Min(SIFT_FRAME_ROWS, c->nnonnull - base);

		sift_frames_f8(c, base, base + cnt, fbuf);
		do
		{
			uint32		k = idx[i] - (uint32) base;

			if (k >= (uint32) cnt)
				SIFT_FAIL_CORRUPT("sift: a double rank is past its frame");
			out[i] = fbuf[k];
			i++;
		} while (i < m && idx[i] / SIFT_FRAME_ROWS == frame);
	}
}

void
sift_frames_ints(const SiftChunk *c, int k0, int k1, int64 *out)
{
	if (k1 <= k0)
		return;
	for (uint32 f = (uint32) (k0 / SIFT_FRAME_ROWS); f <= (uint32) ((k1 - 1) / SIFT_FRAME_ROWS); f++)
	{
		uint32		len;
		int			cnt;
		const char *p = frame_at(c, f, &len, &cnt);
		const int	base = (int) (f * SIFT_FRAME_ROWS);
		const int	lo = Max(k0 - base, 0);
		const int	hi = Min(k1 - base, cnt);

		sift_cc_blob_ints(p, len, cnt, lo, hi, out + (base + lo - k0));
	}
}

void
sift_frames_ints_sel(const SiftChunk *c, const uint32 *idx, int m, int64 *out)
{
	int64		fbuf[SIFT_FRAME_ROWS];

	for (int i = 0; i < m;)
	{
		uint32		frame = idx[i] / SIFT_FRAME_ROWS;
		uint32		base = frame * SIFT_FRAME_ROWS;
		uint32		len;
		int			cnt;
		const char *p = frame_at(c, frame, &len, &cnt);

		sift_cc_blob_ints(p, len, cnt, 0, cnt, fbuf);
		do
		{
			uint32		k = idx[i] - base;

			if (k >= (uint32) cnt)
				SIFT_FAIL_CORRUPT("sift: an integer rank is past its frame");
			out[i] = fbuf[k];
			i++;
		} while (i < m && idx[i] / SIFT_FRAME_ROWS == frame);
	}
}

bool
sift_frames_int_filter(const SiftChunk *c, const uint64 *live, uint64 *dense, SiftFrameCcFn fn, void *arg)
{
	uint32		nn = c->nnonnull;
	uint32		nframes = (nn + SIFT_FRAME_ROWS - 1) / SIFT_FRAME_ROWS;
	uint64		fdense[SIFT_GRANULE_ROWS / 64];
	bool		ok = true;

	StaticAssertStmt(SIFT_FRAME_ROWS % 64 == 0, "a frame of ints must fill whole words of the dense mask");
	memset(dense, 0, (nn + 63) / 64 * sizeof(uint64));
	SIFT_CFSTAT_FRAMED_BEGIN();
	for (uint32 f = 0; f < nframes; f++)
	{
		uint32		base = f * SIFT_FRAME_ROWS;
		uint32		w0 = base >> 6;
		uint32		len;
		int			cnt;
		uint32		fw,
					flive_nn;
		const char *p;
		SiftCc	   *cc;
		int			fres;

		p = frame_at(c, f, &len, &cnt);
		fw = ((uint32) cnt + 63) / 64;
		if (live != NULL)
		{
			flive_nn = 0;
			for (uint32 w = 0; w < fw; w++)
				flive_nn += sift_pc64(live[w0 + w]);
			if (flive_nn == 0)
			{
				SIFT_CFSTAT_ADD(SIFT_CFSTAT_BLOCKS_SKIPPED, 1);
				continue;
			}
		}
		else
			flive_nn = (uint32) cnt;
		cc = sift_cc_blob_open(p, len, (uint32) cnt, NULL);
		fres = fn(cc, (uint32) cnt, live != NULL ? live + w0 : NULL, flive_nn, fdense, arg);
		sift_cc_close(cc);
		if (fres == SIFT_CFILT_UNSUPPORTED)
		{
			ok = false;
			break;
		}
		if (fres == SIFT_CFILT_ALL_TRUE)
		{
			for (uint32 w = 0; w < fw; w++)
				dense[w0 + w] = live != NULL ? live[w0 + w] : ~UINT64CONST(0);
			if ((uint32) cnt & 63)
				dense[w0 + fw - 1] &= (UINT64CONST(1) << ((uint32) cnt & 63)) - 1;
		}
		else if (fres == SIFT_CFILT_BITS)
			memcpy(dense + w0, fdense, fw * sizeof(uint64));
	}
	SIFT_CFSTAT_FRAMED_END();
	return ok;
}
