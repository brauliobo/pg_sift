#include "core/host.h"

#include "col/fsst.h"
#include "col/granule/filter.h"
#include "col/granule/int.h"
#include "core/span.h"

static bool
chunk_open(const SiftChunk *c, SiftFsstChunk *f)
{
	const uint8 *body = (const uint8 *) c->body;
	uint32		avail = c->body_len,
				at = 0,
				hdr[2],
				whole_raw;
	uint64		whole;

	*f = (SiftFsstChunk) {0};
	if (c->ref->enc & SIFT_ENC_PART_DICT)
	{
		const SiftPartDict *pd = sift_granule_part_dict(c->view, c->idx - 1, SIFT_DICT_KIND_FSST);

		if (pd == NULL)
			return false;
		f->t = pd->fsst;
	}
	else
	{
		f->t = f->own = sift_alloc(sizeof(SiftFsst));
		at = sift_fsst_read_table(f->own, body, avail);
		if (at == 0)
			return false;
	}
	if (avail - at < 16)
		return false;
	memcpy(hdr, body + at, 8);
	memcpy(&whole_raw, body + at + 8, 4);
	whole = 8 + MAXALIGN((uint64) whole_raw);
	at += 8;
	if (whole > avail - at || hdr[1] >= avail - at - whole || (uint64) hdr[1] > (uint64) hdr[0] * 2)
		return false;
	f->lens = sift_cc_blob_open((const char *) body + at, avail - at, c->nnonnull, NULL);
	f->coded = body + at + whole;
	f->coded_bytes = hdr[1];
	f->raw_bytes = hdr[0];
	{
		uint64		cat = at + whole + MAXALIGN((uint64) hdr[1] + 1);
		uint32		count = (c->nnonnull + SIFT_FSST_CHECKPOINT_ROWS - 1) / SIFT_FSST_CHECKPOINT_ROWS;

		if (count > 1 && cat + MAXALIGN((uint64) count * 4) == avail)
		{
			const uint32 *index = NULL;

			if (!sift_span_try_aligned_array(sift_span_make(body, avail), cat, count, sizeof(uint32), sizeof(uint32), (const void **) &index) ||
				index[0] != SIFT_FSST_CHECKPOINT_MAGIC)
				SIFT_FAIL_CORRUPT("sift: the string checkpoints of a chunk are damaged");
			for (uint32 k = 1, prev = 0; k < count; k++)
			{
				if (index[k] < prev || index[k] > f->coded_bytes)
					SIFT_FAIL_CORRUPT("sift: a string checkpoint is past the end of its chunk");
				prev = index[k];
			}
			f->checkpoint = index;
		}
	}
	return true;
}

bool
sift_fsst_chunk_open(const SiftChunk *c, SiftFsstChunk *f)
{
	if (chunk_open(c, f))
		return true;
	if (f->own != NULL)
		sift_free(f->own);
	f->own = NULL;
	return false;
}

/* The coded length of each string and where it starts: decoded once for the chunk */
void
sift_fsst_chunk_offsets(SiftFsstChunk *f, uint32 nn)
{
	if (f->off != NULL)
		return;
	f->clen = sift_alloc(sizeof(int64) * ((size_t) nn + SIFT_COL_PAD / 8));
	f->off = sift_alloc(sizeof(uint32) * ((size_t) nn + 1));
	sift_cc_decode(f->lens, f->clen);
	f->off[0] = 0;
	for (uint32 k = 0; k < nn; k++)
	{
		if (f->clen[k] < 0 || (uint64) f->clen[k] > f->coded_bytes - f->off[k])
			SIFT_FAIL_CORRUPT("sift: a coded string is past the end of its chunk");
		f->off[k + 1] = f->off[k] + (uint32) f->clen[k];
	}
	if (f->off[nn] != f->coded_bytes)
		SIFT_FAIL_CORRUPT("sift: the coded string lengths do not match their chunk");
}

void
sift_fsst_chunk_close(SiftFsstChunk *f)
{
	sift_cc_close(f->lens);
	if (f->own != NULL)
		sift_free(f->own);
	if (f->clen != NULL)
		sift_free(f->clen);
	if (f->off != NULL)
		sift_free(f->off);
}

static void
checkpoint_offsets(const SiftFsstChunk *f, uint32 base, uint32 n, uint32 *off)
{
	int64		len[SIFT_FSST_CHECKPOINT_ROWS];
	uint32		frame = base / SIFT_FSST_CHECKPOINT_ROWS;

	off[0] = frame == 0 ? 0 : f->checkpoint[frame];
	sift_cc_decode_range(f->lens, base, n, len);
	for (uint32 j = 0; j < n; j++)
	{
		if (len[j] < 0 || (uint64) len[j] > f->coded_bytes - off[j])
			SIFT_FAIL_CORRUPT("sift: a coded string is past the end of its chunk");
		off[j + 1] = off[j] + (uint32) len[j];
	}
}

static void
selected_offsets(SiftFsstChunk *f, uint32 nn, const uint32 *idx, int n, uint32 *start, uint32 *len)
{
	for (int i = 0; i < n; i++)
		if (idx[i] >= nn)
			SIFT_FAIL_CORRUPT("sift: string %u is read of a chunk that holds %u", idx[i], nn);
	if (f->checkpoint == NULL)
	{
		sift_fsst_chunk_offsets(f, nn);
		for (int i = 0; i < n; i++)
		{
			start[i] = f->off[idx[i]];
			len[i] = f->clen[idx[i]];
		}
		return;
	}
	for (int i = 0; i < n;)
	{
		uint32		base = idx[i] / SIFT_FSST_CHECKPOINT_ROWS * SIFT_FSST_CHECKPOINT_ROWS,
					top = idx[i];
		uint32		off[SIFT_FSST_CHECKPOINT_ROWS + 1];
		int			end = i + 1;

		for (; end < n && idx[end] >= base && idx[end] < base + SIFT_FSST_CHECKPOINT_ROWS; end++)
			top = Max(top, idx[end]);
		checkpoint_offsets(f, base, top - base + 1, off);
		for (; i < end; i++)
		{
			start[i] = off[idx[i] - base];
			len[i] = off[idx[i] - base + 1] - start[i];
		}
	}
}

void
sift_fsst_chunk_select(const SiftChunk *c, const uint32 *idx, int n, const char **out, uint32 *len, void **own)
{
	SiftFsstChunk f;
	uint32	   *start = sift_alloc(n * sizeof(uint32));
	uint64		cap = 0;
	uint8	   *bytes;
	uint32		at = 0;

	if (!sift_fsst_chunk_open(c, &f))
		SIFT_FAIL_CORRUPT("sift: the symbol table of a string chunk is damaged");
	selected_offsets(&f, c->nnonnull, idx, n, start, len);
	for (int i = 0; i < n; i++)
		cap += (uint64) len[i] * 8;
	cap = Min(cap, f.raw_bytes) + SIFT_FSST_SLACK;
	bytes = sift_alloc(cap);
	for (int i = 0; i < n; i++)
	{
		uint32		stored[2] = {0, len[i]},
					decoded[2];

		if (!sift_fsst_decode_strs(f.t, f.coded + start[i], stored, 1, bytes + at, cap - at, decoded))
			SIFT_FAIL_CORRUPT("sift: a coded string does not decode");
		out[i] = (const char *) bytes + at;
		len[i] = decoded[1];
		at += len[i];
	}
	if (own != NULL)
		*own = bytes;
	sift_free(start);
	sift_fsst_chunk_close(&f);
}

/* The strings of rows [k0, k1) are one run of the coded bytes: they are decoded by one call */
void
sift_fsst_chunk_range(const SiftChunk *c, int k0, int k1, const char **out, uint32 *len, void **own)
{
	const int	n = k1 - k0;
	SiftFsstChunk f;
	uint32	   *idx,
			   *start,
			   *off,
			   *outoff;
	uint64		cap;
	uint8	   *bytes;

	if (n <= 0)
		return;
	if (k0 < 0 || k1 > c->nnonnull)
		SIFT_FAIL_CORRUPT("sift: strings [%d, %d) are read of a chunk that holds %d", k0, k1, c->nnonnull);
	if (!sift_fsst_chunk_open(c, &f))
		SIFT_FAIL_CORRUPT("sift: the symbol table of a string chunk is damaged");
	idx = sift_alloc(n * sizeof(uint32));
	start = sift_alloc(n * sizeof(uint32));
	off = sift_alloc((n + 1) * sizeof(uint32));
	outoff = sift_alloc((n + 1) * sizeof(uint32));
	for (int k = 0; k < n; k++)
		idx[k] = k0 + k;
	selected_offsets(&f, c->nnonnull, idx, n, start, len);
	off[0] = 0;
	for (int k = 0; k < n; k++)
	{
		if ((uint64) start[0] + off[k] != start[k])
			SIFT_FAIL_CORRUPT("sift: the string checkpoints of a chunk do not follow its coded lengths");
		off[k + 1] = off[k] + len[k];
	}
	if ((uint64) start[0] + off[n] > f.coded_bytes)
		SIFT_FAIL_CORRUPT("sift: a coded string is past the end of its chunk");
	cap = Min((uint64) off[n] * 8, f.raw_bytes) + SIFT_FSST_SLACK;
	bytes = sift_alloc(cap);
	if (!sift_fsst_decode_strs(f.t, f.coded + start[0], off, n, bytes, cap, outoff))
		SIFT_FAIL_CORRUPT("sift: a coded string does not decode");
	for (int k = 0; k < n; k++)
	{
		out[k] = (const char *) bytes + outoff[k];
		len[k] = outoff[k + 1] - outoff[k];
	}
	if (own != NULL)
		*own = bytes;
	sift_free(idx);
	sift_free(start);
	sift_free(off);
	sift_free(outoff);
	sift_fsst_chunk_close(&f);
}
