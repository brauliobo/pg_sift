/*
 * col/granule/put.c - the record of a granule of a part of format major 2 written from rows: its header, the table of its chunks and the chunks (col/granule.h). The chunks are
 * encoded by col/granule/enc.c and enc_str.c; reading one back is col/granule/granule.c.
 *
 * A chunk is encoded alone (sift_granule_chunk_put) and the record is laid from the chunks (sift_granule_assemble): the chunks of a granule do not depend on each other, so the compute
 * threads of the backend encode them (col/f2/f2_encode_pool.c) and the record is assembled in order. Nothing here reaches the server but through core/par/arena.h and core/par/sbuf.h
 * (and the checksum), so that a thread of the pool runs it in a scope.
 */
#include "core/host.h"

#include "col/granule/int.h"
#include "core/page_io.h"
#include "core/par/sbuf.h"

/* The values of a column in the granule: its rows, or the elements of its rows when it holds the elements of arrays */
static int
chunk_rows(const SiftGranuleIn *in, const SiftColIn *col)
{
	const SiftColIn *g;

	if (col->group1 <= 0)
		return in->nrows;
	if (col->group1 - 1 > SIFT_CHUNK_GROUP_MAX)
		SIFT_FAIL_LIMIT("Keep fewer arrays of objects in the paths of the index.",
						"sift: column %d holds the lengths of arrays whose elements are kept, past the %d columns a granule can name", col->group1 - 1, SIFT_CHUNK_GROUP_MAX);
	g = &in->cols[col->group1 - 1];
	return g->eoff[in->nrows] - g->eoff[0];
}

/* The most bytes a value takes in a chunk past its string and the payload of its tag, and a chunk past its values */
#define VALUE_BYTES_MAX	32
#define CHUNK_BYTES_MAX	(sizeof(SiftChunkRef) + 64)

/* The strings and payloads of all the chunks together reach what one StringInfo can lay the granule in */
bool
sift_granule_has_wide_str(const SiftGranuleIn *in)
{
	uint64		bytes = (uint64) in->nrows * VALUE_BYTES_MAX + CHUNK_BYTES_MAX;

	for (int c = 0; c < in->ncols; c++)
	{
		int			n = chunk_rows(in, &in->cols[c]);

		bytes += sift_chunk_payload(&in->cols[c], n) + (uint64) n * VALUE_BYTES_MAX + CHUNK_BYTES_MAX;
	}
	return bytes >= SIFT_CHUNK_WIDE_STR_MIN;
}

static void
granule_rows_check(const SiftGranuleIn *in)
{
	if (in->nrows < 1 || in->nrows > SIFT_GRANULE_ROWS)
		SIFT_FAIL_INVALID("sift: a granule holds 1 to %d rows, not %d", SIFT_GRANULE_ROWS, in->nrows);
}

static SiftChunkOpts
chunk_opts(const SiftGranuleIn *in, int c)
{
	SiftChunkOpts opt = {.tier = in->tier,.alg = in->compress_alg,.framed = in->framed};

	if (c == SIFT_COL_TID_IDX)
		return opt;
	opt.f8_codec = in->f8_codec != NULL ? in->f8_codec[c - 1] : 0;
	opt.dict = in->dicts != NULL ? in->dicts[c - 1] : NULL;
	opt.fsst = in->part_fsst != NULL ? in->part_fsst[c - 1] : NULL;
	opt.cdict = in->part_cdict != NULL ? in->part_cdict[c - 1] : NULL;
	return opt;
}

static void
chunk_mark_elems(SiftChunkRef *ref, const SiftColIn *col)
{
	if (col->group1 > 0)
		ref->flags |= SIFT_CHUNK_ELEMS | ((col->group1 - 1) << SIFT_CHUNK_GROUP_SHIFT);
}

void
sift_granule_chunk_put_buf(SiftPartBuf *body, SiftChunkRef *ref, const SiftGranuleIn *in, int c)
{
	const SiftColIn *col = c != SIFT_COL_TID_IDX ? &in->cols[c - 1] : NULL;
	StringInfoData tmp;

	granule_rows_check(in);
	sift_part_buf_reset(body);
	if (col != NULL && sift_chunk_payload(col, chunk_rows(in, col)) >= SIFT_CHUNK_WIDE_STR_MIN)
	{
		SiftChunkOpts opt = chunk_opts(in, c);

		*ref = (SiftChunkRef) {0};
		sift_chunk_put_spliced(body, col, chunk_rows(in, col), ref, &opt);
		chunk_mark_elems(ref, col);
		return;
	}
	sift_granule_chunk_put(&tmp, ref, in, c);
	sift_part_buf_append(body, tmp.data, tmp.len);
	sift_free(tmp.data);
}

void
sift_granule_chunk_put(StringInfo body, SiftChunkRef *ref, const SiftGranuleIn *in, int c)
{
	SiftChunkOpts opt = chunk_opts(in, c);

	granule_rows_check(in);
	*ref = (SiftChunkRef) {0};
	sift_sb_init(body);
	if (c == SIFT_COL_TID_IDX)
		sift_chunk_put_tids(body, in->tid, in->nrows, ref, &opt);
	else
	{
		sift_chunk_put(body, &in->cols[c - 1], chunk_rows(in, &in->cols[c - 1]), ref, &opt);
		chunk_mark_elems(ref, &in->cols[c - 1]);
	}
}

static void
granule_fill_desc(SiftGranuleDesc *d, const SiftGranuleIn *in, uint64 start, uint32 len, bool nulls)
{
	d->data_off = start;
	d->data_len = len;
	d->nrows = in->nrows;
	d->flags = (in->all_frozen ? SIFT_GDESC_ALL_FROZEN : 0) | (nulls ? SIFT_GDESC_HAS_NULLS : 0);
	d->min_xid = in->min_xid;
	d->max_xid = in->max_xid;
	d->tid_min = d->tid_max = in->tid[0];
	for (int i = 1; i < in->nrows; i++)
	{
		d->tid_min = Min(d->tid_min, in->tid[i]);
		d->tid_max = Max(d->tid_max, in->tid[i]);
	}
	d->row_base = in->row_base;
}

SiftGranuleDesc
sift_granule_assemble_buf(SiftPartBuf *out, const SiftGranuleIn *in, const SiftPartBuf *bodies, const SiftChunkRef *refs)
{
	int			nchunks = in->ncols + 1;
	uint32		hdrlen = offsetof(SiftGranuleHeader, chunks) + nchunks * sizeof(SiftChunkRef);
	uint64		start = out->len;
	SiftGranuleHeader *h;
	SiftGranuleDesc d = {0};
	bool		nulls = false;

	Assert(start % 8 == 0);
	sift_part_buf_zero(out, hdrlen);
	for (int c = 0; c < nchunks; c++)
	{
		SiftChunkRef ref = refs[c];

		if (out->len - start > PG_UINT32_MAX || bodies[c].len > PG_UINT32_MAX - (out->len - start))
			SIFT_FAIL_LIMIT("Keep fewer or smaller values per row.", "sift: a granule record exceeds 4 GiB");
		nulls |= ref.nnonnull != (uint32) in->nrows;
		ref.off = (uint32) (out->len - start);
		ref.len = (uint32) bodies[c].len;
		sift_part_buf_append(out, bodies[c].data, bodies[c].len);
		sift_part_buf_pad8(out);
		memcpy(out->data + start + offsetof(SiftGranuleHeader, chunks) + c * sizeof(SiftChunkRef), &ref, sizeof(ref));
	}
	if (out->len - start > PG_UINT32_MAX)
		SIFT_FAIL_LIMIT("Keep fewer or smaller values per row.", "sift: a granule record exceeds 4 GiB");
	h = (SiftGranuleHeader *) (out->data + start);
	h->magic = SIFT_GRANULE_MAGIC;
	h->nrows = in->nrows;
	h->nchunks = nchunks;
	d.crc32c = sift_crc32c(h, hdrlen);
	granule_fill_desc(&d, in, start, (uint32) (out->len - start), nulls);
	return d;
}

SiftGranuleDesc
sift_granule_assemble(StringInfo out, const SiftGranuleIn *in, const StringInfoData *bodies, const SiftChunkRef *refs)
{
	int			nchunks = in->ncols + 1;
	uint32		hdrlen = offsetof(SiftGranuleHeader, chunks) + nchunks * sizeof(SiftChunkRef);
	int			start = out->len;
	SiftGranuleHeader *h;
	SiftGranuleDesc d = {0};
	bool		nulls = false;

	Assert(start % 8 == 0);
	sift_sb_spaces(out, (int) hdrlen);
	for (int c = 0; c < nchunks; c++)
	{
		SiftChunkRef ref = refs[c];

		nulls |= ref.nnonnull != (uint32) in->nrows;
		ref.off = (uint32) (out->len - start);
		ref.len = (uint32) bodies[c].len;
		sift_sb_append(out, bodies[c].data, bodies[c].len);
		sift_sb_pad8(out);
		memcpy(out->data + start + offsetof(SiftGranuleHeader, chunks) + c * sizeof(SiftChunkRef), &ref, sizeof(ref));
	}
	h = (SiftGranuleHeader *) (out->data + start);
	h->magic = SIFT_GRANULE_MAGIC;
	h->nrows = in->nrows;
	h->nchunks = nchunks;
	d.crc32c = sift_crc32c(h, hdrlen);
	granule_fill_desc(&d, in, (uint64) start, (uint32) (out->len - start), nulls);
	return d;
}

SiftGranuleDesc
sift_granule_encode_buf(SiftPartBuf *out, const SiftGranuleIn *in)
{
	int			nchunks = in->ncols + 1;
	SiftPartBuf *bodies = sift_alloc0(nchunks * sizeof(SiftPartBuf));
	SiftChunkRef *refs = sift_alloc(nchunks * sizeof(SiftChunkRef));
	SiftGranuleDesc d;

	for (int c = 0; c < nchunks; c++)
		sift_granule_chunk_put_buf(&bodies[c], &refs[c], in, c);
	d = sift_granule_assemble_buf(out, in, bodies, refs);
	for (int c = 0; c < nchunks; c++)
		if (bodies[c].data != NULL)
			sift_free(bodies[c].data);
	sift_free(bodies);
	sift_free(refs);
	return d;
}

SiftGranuleDesc
sift_granule_encode(StringInfo out, const SiftGranuleIn *in)
{
	int			nchunks = in->ncols + 1;
	StringInfoData *bodies = sift_alloc0(nchunks * sizeof(StringInfoData));
	SiftChunkRef *refs = sift_alloc(nchunks * sizeof(SiftChunkRef));
	SiftGranuleDesc d;

	SIFT_INVARIANT(!sift_granule_has_wide_str(in), "a granule laid in a StringInfo holds no wide string chunk");
	for (int c = 0; c < nchunks; c++)
		sift_granule_chunk_put(&bodies[c], &refs[c], in, c);
	d = sift_granule_assemble(out, in, bodies, refs);
	for (int c = 0; c < nchunks; c++)
		sift_free(bodies[c].data);
	sift_free(bodies);
	sift_free(refs);
	return d;
}
