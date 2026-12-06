/*
 * col/granule.c - decode the granules of a part of format major 2 and the helpers of a part written from rows (col/granule.h). The record of a granule is written by col/granule/put.c,
 * the encoders of its chunks are in col/granule_enc.c, their decoders in col/granule_dec.c and the vector decoder in col/granule_vec.c; the parts built and read from granules are in col/granule/.
 */
#include "core/host.h"

#include "access/transam.h"
#include "lib/stringinfo.h"

#include "col/granule/int.h"
#include "col/f2/preagg/delta.h"
#include "core/cmp.h"
#include "core/page_io.h"

SiftGranuleView
sift_granule_open(Relation rel, const char *rec, uint32 len, const SiftGranuleDesc *desc)
{
	const SiftGranuleHeader *h = (const SiftGranuleHeader *) rec;
	SiftGranuleView v = {.rec = rec,.len = len,.hdr = h};
	uint32		hdrlen;

	if (len < sizeof(SiftGranuleHeader) || h->magic != SIFT_GRANULE_MAGIC || h->nrows == 0 || h->nrows > SIFT_GRANULE_ROWS || h->nchunks == 0 ||
		(desc != NULL && h->nrows != desc->nrows))
		SIFT_CORRUPT(rel, "A granule does not start with its header.");
	hdrlen = offsetof(SiftGranuleHeader, chunks) + h->nchunks * sizeof(SiftChunkRef);
	if (hdrlen > len || (desc != NULL && sift_crc32c(rec, hdrlen) != desc->crc32c))
		SIFT_CORRUPT(rel, "The header or the chunk table of a granule does not match its checksum.");
	for (int c = 0; c < h->nchunks; c++)
		if (h->chunks[c].off % 8 != 0 || (uint64) h->chunks[c].off + h->chunks[c].len > len || h->chunks[c].off < hdrlen)
			SIFT_CORRUPT(rel, "Chunk %d of a granule lies outside it.", c);
	return v;
}

SiftGranuleView
sift_granule_open_part(Relation rel, const SiftPart *part, const char *rec, uint32 len, const SiftGranuleDesc *desc)
{
	SiftGranuleView v = sift_granule_open(rel, rec, len, desc);

	v.dict_rel = rel;
	v.dict_part = part;
	v.load_dict = sift_part_dict_load;
	return v;
}

void
sift_granule_prepare_dicts(SiftGranuleView *v, const bool *want)
{
	for (int c = 1; c < v->hdr->nchunks; c++)
	{
		const uint16 enc = v->hdr->chunks[c].enc;
		SiftDictKind kind;

		if (!want[c - 1] || !(enc & SIFT_ENC_PART_DICT))
			continue;
		switch (enc & SIFT_ENC_MASK)
		{
			case SIFT_CENC_DICT_CODE:
				kind = SIFT_DICT_KIND_STR;
				break;
			case SIFT_CENC_STR_FSST:
				kind = SIFT_DICT_KIND_FSST;
				break;
			default:
				kind = SIFT_DICT_KIND_ZSTD;
				break;
		}
		(void) sift_granule_part_dict(v, c - 1, kind);
	}
	v->dicts = v->dict_part->dicts;
	v->load_dict = NULL;
}

void
sift_granule_tids_head(const SiftGranuleView *v, int w, uint64 *out)
{
	SiftChunk	c;

	sift_chunk_open(v, SIFT_COL_TID_IDX, &c);
	sift_chunk_tids_head(&c, v->hdr->nrows, w, out);
	sift_chunk_close(&c);
}

void
sift_granule_tids(const SiftGranuleView *v, uint64 *out)
{
	sift_granule_tids_head(v, v->hdr->nrows, out);
}

void
sift_granule_ints(const SiftGranuleView *v, int col, int64 *out, bool *isnull)
{
	SiftChunk	c;
	int			k;

	sift_chunk_open_col(v, col, &c);
	k = c.nnonnull;
	sift_chunk_ints(&c, 0, k, out);
	for (int i = c.nrows - 1; i >= 0; i--)
	{
		isnull[i] = !sift_chunk_row_valid(&c, i);
		out[i] = isnull[i] ? 0 : out[--k];
	}
	sift_chunk_close(&c);
}

/* The nonnull index of each of the ascending rows that holds a value; false in isnull[j] for it, true for a row that holds none; returns how many hold one */
static int
valid_ranks(const SiftChunk *c, const uint16 *rows, uint16 nrows, uint32 *idx, bool *isnull)
{
	int			word = 0,
				rank = 0,
				m = 0;

	for (int j = 0; j < nrows; j++)
	{
		isnull[j] = !sift_chunk_row_valid(c, rows[j]);
		if (!isnull[j])
			idx[m++] = (uint32) sift_chunk_rank_advance(c, &word, &rank, rows[j]);
	}
	return m;
}

void
sift_granule_point_ints(const SiftGranuleView *v, int col, const uint16 *rows, uint16 nrows, int64 *out, bool *isnull)
{
	SiftChunk	c;
	uint32	   *idx = sift_alloc(Max(nrows, 1) * sizeof(uint32));
	int64	   *vals = sift_alloc(Max(nrows, 1) * sizeof(int64));
	int			m;

	sift_chunk_open_col(v, col, &c);
	m = valid_ranks(&c, rows, nrows, idx, isnull);
	sift_chunk_ints_sel(&c, idx, m, vals);
	for (int j = 0, k = 0; j < nrows; j++)
		out[j] = isnull[j] ? 0 : vals[k++];
	sift_free(idx);
	sift_free(vals);
	sift_chunk_close(&c);
}

void
sift_granule_point_f8(const SiftGranuleView *v, int col, const uint16 *rows, uint16 nrows, double *out, bool *isnull)
{
	SiftChunk	c;
	uint32	   *idx = sift_alloc(Max(nrows, 1) * sizeof(uint32));
	double	   *vals = sift_alloc(Max(nrows, 1) * sizeof(double));
	int			m;

	sift_chunk_open_col(v, col, &c);
	m = valid_ranks(&c, rows, nrows, idx, isnull);
	sift_chunk_f8_sel(&c, idx, m, vals);
	for (int j = 0, k = 0; j < nrows; j++)
		out[j] = isnull[j] ? 0 : vals[k++];
	sift_free(idx);
	sift_free(vals);
	sift_chunk_close(&c);
}

void
sift_granule_f8(const SiftGranuleView *v, int col, double *out, bool *isnull)
{
	SiftChunk	c;
	int			n,
				k = 0;
	double	   *vals;

	sift_chunk_open_col(v, col, &c);
	n = c.nrows;
	vals = sift_alloc(Max(c.nnonnull, 1) * sizeof(double));
	sift_chunk_f8(&c, 0, c.nnonnull, vals);
	for (int i = 0; i < n; i++)
	{
		isnull[i] = !sift_chunk_row_valid(&c, i);
		out[i] = isnull[i] ? 0 : vals[k++];
	}
	sift_free(vals);
	sift_chunk_close(&c);
}

static void
read_strs(SiftChunk *c, int from, int to, SiftStrCell *out)
{
	int			k0 = sift_chunk_rank(c, from);
	int			k1 = to == c->nrows ? c->nnonnull : sift_chunk_rank(c, to);
	const char **p = sift_alloc(Max(k1 - k0, 1) * sizeof(char *));
	uint32	   *len = sift_alloc(Max(k1 - k0, 1) * sizeof(uint32));

	sift_chunk_strs(c, k0, k1, p, len);
	for (int i = from, k = 0; i < to; i++, out++)
	{
		out->isnull = !sift_chunk_row_valid(c, i);
		out->p = out->isnull ? NULL : p[k];
		out->len = out->isnull ? 0 : len[k];
		k += !out->isnull;
	}
	sift_free(p);
	sift_free(len);
}

void
sift_granule_strs(const SiftGranuleView *v, int col, SiftStrCell *out)
{
	SiftChunk	c;

	sift_chunk_open_col(v, col, &c);
	read_strs(&c, 0, c.nrows, out);
	sift_chunk_release_strs(&c);
}

void
sift_granule_strs_range(const SiftGranuleView *v, int col, int from, int to, SiftStrCell *out)
{
	SiftChunk	c;

	sift_chunk_open_col(v, col, &c);
	read_strs(&c, from, to, out);
	sift_chunk_release_strs(&c);
}

void
sift_granule_dict_codes(const SiftGranuleView *v, int col, const uint32 *map, uint32 nmap, int64 *out, bool *isnull)
{
	SiftChunk	c;
	int64	   *codes;
	int			k = 0;

	sift_chunk_open_col(v, col, &c);
	if (c.enc != SIFT_CENC_ALL_NULL && !(c.enc == SIFT_CENC_DICT_CODE && (c.ref->enc & SIFT_ENC_PART_DICT)))
		SIFT_FAIL_CORRUPT("sift: column %d is not coded by the dictionary of its part", col);
	codes = sift_alloc(Max(c.nnonnull, 1) * sizeof(int64));
	if (c.enc == SIFT_CENC_DICT_CODE)
		sift_cc_blob_ints(c.body, c.body_len, c.nnonnull, 0, c.nnonnull, codes);
	for (int i = 0; i < c.nrows; i++)
	{
		isnull[i] = !sift_chunk_row_valid(&c, i);
		if (isnull[i])
			out[i] = 0;
		else if ((uint64) codes[k] >= nmap)
			SIFT_FAIL_CORRUPT("sift: a dictionary code is past its dictionary");
		else
			out[i] = map[codes[k++]];
	}
	sift_free(codes);
	sift_chunk_close(&c);
}

int
sift_granule_tags(const SiftGranuleView *v, int col, uint8 *tag)
{
	SiftChunk	c;
	int			n;

	sift_granule_check_col(v, col);
	if (!(v->hdr->chunks[col + 1].flags & (SIFT_CHUNK_HAS_OVERFLOW | SIFT_CHUNK_HAS_KINDS)))
	{
		n = sift_granule_chunk_len(v, col);
		memset(tag, 0, n);
		return n;
	}
	sift_chunk_open_col(v, col, &c);
	n = c.nrows;
	memset(tag, 0, c.nrows);
	if (c.exc != NULL)
	{
		const SiftVariantExcEntry *e = sift_exc_entries(c.exc);

		for (int i = 0; i < c.exc->n_entries; i++)
			tag[e[i].row_idx] = e[i].reserved;
	}
	sift_chunk_close(&c);
	return n;
}

bool
sift_granule_visit_wide(const SiftGranuleView *v, int c0, int c1, const bool *cols, int r0, int r1, SiftGranuleWideVisit visit, void *arg)
{
	const int	ncols = (int) v->hdr->nchunks - 1;
	uint8	   *tag = NULL;
	bool		stopped = false;

	c0 = Max(c0, 0);
	c1 = Min(c1, ncols);
	r0 = Max(r0, 0);
	r1 = Min(r1, (int) v->hdr->nrows);
	if (c0 >= c1 || r0 >= r1)
		return false;
	for (int c = c0; c < c1 && !stopped; c++)
	{
		const SiftChunkRef *ref = &v->hdr->chunks[c + 1];
		SiftExcReader er = {0};

		if ((cols != NULL && !cols[c]) ||
			(ref->flags & SIFT_CHUNK_ELEMS) != 0 ||
			(ref->flags & (SIFT_CHUNK_HAS_OVERFLOW | SIFT_CHUNK_HAS_KINDS)) == 0)
			continue;
		if (tag == NULL)
			tag = sift_alloc(v->hdr->nrows);
		sift_granule_tags(v, c, tag);
		for (int r = r0; r < r1; r++)
		{
			if (tag[r] == SIFT_COLTAG_WIDE_BLOB)
			{
				uint32		len;
				const char *pay = sift_granule_exc_payload_in(v, c, r, &er, &len);

				if (visit(v, c, (uint16) r, pay, len, arg))
				{
					stopped = true;
					break;
				}
			}
		}
		sift_exc_reader_close(&er);
	}
	if (tag != NULL)
		sift_free(tag);
	return stopped;
}

int
sift_granule_chunk_len(const SiftGranuleView *v, int col)
{
	SiftChunk	c;
	int			n;

	sift_granule_check_col(v, col);
	if (!(v->hdr->chunks[col + 1].flags & SIFT_CHUNK_ELEMS))
		return v->hdr->nrows;
	sift_chunk_open(v, col + 1, &c);
	n = c.nrows;
	sift_chunk_close(&c);
	return n;
}

static const uint64 *
exc_mask_of(const SiftExcHeader *h)
{
	return (h->flags & SIFT_EXC_MASKED) ? (const uint64 *) ((const char *) h + sizeof(SiftExcHeader)) : NULL;
}

static bool
exc_row_maybe(const uint64 *mask, uint32 row)
{
	return mask == NULL || (row < SIFT_GRANULE_ROWS && ((mask[row >> 6] >> (row & 63)) & 1));
}

void
sift_exc_reader_open(const SiftGranuleView *v, int col, SiftExcReader *er)
{
	*er = (SiftExcReader) {0};
	sift_granule_check_col(v, col);
	if (!(v->hdr->chunks[col + 1].flags & (SIFT_CHUNK_HAS_OVERFLOW | SIFT_CHUNK_HAS_KINDS)))
		return;
	sift_chunk_open(v, col + 1, &er->chunk);
	er->open = true;
	if (er->chunk.exc == NULL)
		return;
	er->entries = sift_exc_entries(er->chunk.exc);
	er->n_entries = er->chunk.exc->n_entries;
	er->payloads = (const char *) (er->entries + er->n_entries + 1);
	er->mask = exc_mask_of(er->chunk.exc);
}

/* The entry of a row, found from the last one the reader found (a gallop ahead of it, a bisection behind it), or NULL */
static const SiftVariantExcEntry *
exc_seek(SiftExcReader *er, uint32 row)
{
	const SiftVariantExcEntry *e = er->entries;
	uint32		n = er->n_entries,
				lo = 0,
				hi = n;

	if (e == NULL || n == 0 || !exc_row_maybe(er->mask, row))
		return NULL;
	if (er->cursor < n && e[er->cursor].row_idx < row)
	{
		uint32		step = 1;

		for (lo = er->cursor + 1; lo + step - 1 < n && e[lo + step - 1].row_idx < row; step <<= 1)
			lo += step;
		hi = Min(n, lo + step);
	}
	else if (er->cursor < n)
		hi = er->cursor + 1;
	SIFT_BISECT(uint32, m, lo, hi, e[m].row_idx < row);
	er->cursor = lo;
	if (lo >= n || e[lo].row_idx != row)
		return NULL;
	er->cursor = lo + 1;
	return &e[lo];
}

static const char *
sift_exc_reader_at(SiftExcReader *er, uint32 row, uint32 *len)
{
	const SiftVariantExcEntry *e = exc_seek(er, row);

	*len = e == NULL ? 0 : e[1].payload_off - e[0].payload_off;
	return *len == 0 ? NULL : er->payloads + e->payload_off;
}

uint8
sift_exc_reader_tag(SiftExcReader *er, uint32 row)
{
	const SiftVariantExcEntry *e = exc_seek(er, row);

	return e == NULL ? 0 : e->reserved;
}

void
sift_exc_reader_close(SiftExcReader *er)
{
	if (er->open)
		sift_chunk_close(&er->chunk);
	*er = (SiftExcReader) {0};
}

/* The exceptions of a chunk stored uncompressed, read in place of the record: no allocation and no decompression */
static const char *
exc_payload_stored(const SiftGranuleView *v, int idx, const SiftChunkRef *ref, int row, uint32 *len)
{
	uint32		vlen = sift_chunk_validity_len(ref, v->hdr->nrows);
	const SiftExcHeader *h = (const SiftExcHeader *) (sift_granule_chunk_ptr(v, idx) + vlen);
	const SiftVariantExcEntry *e;
	uint32		lo = 0,
				hi;

	if ((uint64) vlen + sizeof(SiftExcHeader) > ref->len || h->n_entries > SIFT_GRANULE_ROWS || (uint64) vlen + SIFT_EXC_BLOCK_LEN(h) > ref->len)
		SIFT_FAIL_CORRUPT("sift: the exceptions of a chunk do not fit it");
	e = sift_exc_entries(h);
	hi = h->n_entries;
	if ((h->flags & SIFT_EXC_KINDS_PACKED) || !exc_row_maybe(exc_mask_of(h), row))
		return NULL;
	SIFT_BISECT(uint32, m, lo, hi, e[m].row_idx < (uint32) row);
	if (lo >= h->n_entries || e[lo].row_idx != row)
		return NULL;
	if (e[lo + 1].payload_off < e[lo].payload_off || e[lo + 1].payload_off > h->payload_bytes)
		SIFT_FAIL_CORRUPT("sift: the payloads of the exceptions of a chunk do not fit their %u bytes", h->payload_bytes);
	*len = e[lo + 1].payload_off - e[lo].payload_off;
	return *len == 0 ? NULL : (const char *) (e + h->n_entries + 1) + e[lo].payload_off;
}

const char *
sift_granule_exc_payload_in(const SiftGranuleView *v, int col, int i, SiftExcReader *er, uint32 *len)
{
	const SiftChunkRef *ref;
	const char *p;

	*len = 0;
	sift_granule_check_col(v, col);
	ref = &v->hdr->chunks[col + 1];
	if (!(ref->flags & (SIFT_CHUNK_HAS_OVERFLOW | SIFT_CHUNK_HAS_KINDS)))
		return NULL;
	if (!(ref->flags & (SIFT_CHUNK_COMPRESSED | SIFT_CHUNK_ELEMS)))
		return exc_payload_stored(v, col + 1, ref, i, len);
	if (!er->open)
		sift_exc_reader_open(v, col, er);
	p = sift_exc_reader_at(er, i, len);
	if (p != NULL && (er->chunk.owned & SIFT_CHUNK_OWN_RAW))
	{
		char	   *copy = sift_alloc(*len);

		memcpy(copy, p, *len);
		p = copy;
	}
	return p;
}

const char *
sift_granule_exc_payload(const SiftGranuleView *v, int col, int i, uint32 *len)
{
	SiftExcReader er = {0};
	const char *p = sift_granule_exc_payload_in(v, col, i, &er, len);

	sift_exc_reader_close(&er);
	return p;
}

/* Writing a part from rows */

FullTransactionId
sift_xid_to_fxid(TransactionId xid)
{
	if (!TransactionIdIsNormal(xid))
		return FullTransactionIdFromEpochAndXid(0, FrozenTransactionId);
	return FullTransactionIdFromAllowableAt(ReadNextFullTransactionId(), xid);
}

SiftColIn
sift_colin_slice(const SiftColIn *c, int from)
{
	SiftColIn s = *c;

	s.i = c->i ? c->i + from : NULL;
	s.f = c->f ? c->f + from : NULL;
	s.s = c->s ? c->s + from : NULL;
	s.slen = c->slen ? c->slen + from : NULL;
	s.dcode = c->dcode ? c->dcode + from : NULL;
	s.isnull = c->isnull ? c->isnull + from : NULL;
	s.tag = c->tag ? c->tag + from : NULL;
	s.eoff = c->eoff ? c->eoff + from : NULL;
	s.xpay = c->xpay ? c->xpay + from : NULL;
	s.xplen = c->xplen ? c->xplen + from : NULL;
	return s;
}
