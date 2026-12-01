/*
 * col/f2/build/stage_slice.c - compact columnar slice encoding and chunked cursor decoding
 * for Format 2 build staging.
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

#define STAGE_SLICE_MAGIC		0x53544732U /* "STG2" */

#define STAGE_CHUNK_ALL_FROZEN	(UINT8_C(1) << 0)

#define STAGE_COL_EMPTY			(UINT8_C(1) << 0)
#define STAGE_COL_ALL_NULL		(UINT8_C(1) << 1)
#define STAGE_COL_ALL_VALID		(UINT8_C(1) << 2)
#define STAGE_COL_HAS_TAG		(UINT8_C(1) << 3)
#define STAGE_COL_HAS_XPAY		(UINT8_C(1) << 4)
#define STAGE_COL_EMPTY_GROUP	(UINT8_C(1) << 5)

typedef struct StageSliceHdr
{
	uint32		magic;
	uint32		nchunks;
	uint32		nrows;
	uint32		ndels;
} StageSliceHdr;

typedef struct StageChunkHdr
{
	uint32		comp_len;
	uint32		raw_len;
	uint32		nrows;
	uint32		ndels;
	uint8		alg;
	uint8		pad[3];
} StageChunkHdr;

static int
pick_stage_alg(void)
{
	if (sift_colz_available(SIFT_CC_ALG_ZSTD))
		return SIFT_CC_ALG_ZSTD;
	if (sift_colz_available(SIFT_CC_ALG_LZ4))
		return SIFT_CC_ALG_LZ4;
	return SIFT_CC_ALG_NONE;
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
write_col_slice(const SiftRowBuf *rb, int c, uint32 v0, uint32 nvals, bool empty_group, StringInfo out)
{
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
	for (uint32 i = 0; i < nvals; i++)
	{
		uint32		idx = v0 + i;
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
		appendBinaryStringInfo(out, (const char *) (rb->isnull[c] + v0), (int) nvals);
	if (has_tag)
		appendBinaryStringInfo(out, (const char *) (rb->tag[c] + v0), (int) nvals);
	if (!all_null)
	{
		if (rb->kinds[c] == SIFT_CELL_INT)
			appendBinaryStringInfo(out, (const char *) (rb->i[c] + v0), (int) (nvals * sizeof(int64)));
		else if (rb->kinds[c] == SIFT_CELL_F8)
			appendBinaryStringInfo(out, (const char *) (rb->f[c] + v0), (int) (nvals * sizeof(double)));
		else
		{
			appendBinaryStringInfo(out, (const char *) (rb->slen[c] + v0), (int) (nvals * sizeof(uint32)));
			for (uint32 i = 0; i < nvals; i++)
			{
				uint32		idx = v0 + i;

				if (!rb->isnull[c][idx] && rb->slen[c][idx] > 0)
					appendBinaryStringInfo(out, rb->s[c][idx], (int) rb->slen[c][idx]);
			}
		}
	}
	if (has_xpay)
	{
		appendBinaryStringInfo(out, (const char *) (rb->xplen[c] + v0), (int) (nvals * sizeof(uint32)));
		for (uint32 i = 0; i < nvals; i++)
		{
			uint32		idx = v0 + i;

			if (rb->xplen[c][idx] > 0)
				appendBinaryStringInfo(out, rb->xpay[c][idx], (int) rb->xplen[c][idx]);
		}
	}
}

static void
encode_chunk(const SiftRowBuf *rb, int lo, int hi, int row_base, const SiftF2StageDel *dels, int ndels,
			 StringInfo raw, StringInfo comp_tmp, StageChunkHdr *hdr, StringInfo payloads)
{
	uint32		nrows = (uint32) (hi - lo);
	bool		all_frozen = true;
	uint8		cflags = 0;
	int			alg;

	resetStringInfo(raw);
	for (int r = lo; r < hi; r++)
	{
		if (rb->xmin[r] != FrozenTransactionId || rb->cmin[r] != 0)
		{
			all_frozen = false;
			break;
		}
	}
	if (all_frozen)
		cflags |= STAGE_CHUNK_ALL_FROZEN;
	appendStringInfoChar(raw, (char) cflags);
	appendBinaryStringInfo(raw, (const char *) rb->keys[lo], (int) (nrows * SIFT_BOUND_BYTES));
	appendBinaryStringInfo(raw, (const char *) (rb->tid + lo), (int) (nrows * sizeof(uint64)));
	if (!all_frozen)
	{
		appendBinaryStringInfo(raw, (const char *) (rb->xmin + lo), (int) (nrows * sizeof(uint32)));
		appendBinaryStringInfo(raw, (const char *) (rb->cmin + lo), (int) (nrows * sizeof(uint32)));
	}
	for (int c = 0; c < rb->ncols; c++)
	{
		if (!sift_rowbuf_is_child(rb, c))
		{
			bool		is_grp = sift_rowbuf_is_group(rb, c);
			bool		empty_grp = is_grp && rb->estart[c][hi] == rb->estart[c][lo];

			write_col_slice(rb, c, (uint32) lo, nrows, empty_grp, raw);
			if (is_grp && !empty_grp)
			{
				for (int r = lo; r < hi; r++)
				{
					uint32		cnt = rb->estart[c][r + 1] - rb->estart[c][r];

					appendBinaryStringInfo(raw, (const char *) &cnt, sizeof(uint32));
				}
			}
		}
		else
		{
			int			g = rb->parent[c];
			uint32		e0 = rb->estart[g][lo];
			uint32		e1 = rb->estart[g][hi];

			write_col_slice(rb, c, e0, e1 - e0, false, raw);
		}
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
	if (alg != SIFT_CC_ALG_NONE)
	{
		Size		bound = sift_colz_bound(alg, (Size) raw->len);
		Size		clen = 0;

		if (bound > 0 && bound <= MaxAllocSize)
		{
			enlargeStringInfo(comp_tmp, (int) bound);
			clen = sift_colz_compress(alg, 1, raw->data, (Size) raw->len, comp_tmp->data, bound);
			if (clen > 0 && clen < (Size) raw->len)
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
sift_f2_stage_encode_slice(const SiftRowBuf *rb, int lo, int hi, const SiftPartSpec *spec pg_attribute_unused(),
						   const SiftF2StageDel *dels, int ndels, StringInfo out)
{
	int			total_rows = hi - lo;
	int			max_chunks = Max(1, total_rows);
	StageChunkHdr *hdrs = palloc((Size) max_chunks * sizeof(StageChunkHdr)); /* check-memory: allow bounded by working SiftRowBuf cap */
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
			uint64		add = row_raw_est(rb, c_hi);

			if (c_hi > c_lo && est + add > SIFT_STAGE_CHUNK_TARGET_RAW)
				break;
			est += add;
			c_hi++;
		}
		while (d_at < ndels && dels[d_at].row_idx < (uint32) (c_hi - lo))
			d_at++;
		encode_chunk(rb, c_lo, c_hi, lo, dels + d_start, d_at - d_start, &raw, &comp_tmp, &hdrs[nchunks++], &payloads);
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
	encode_chunk(rb, 0, rb->n, 0, dels, ndels, &raw, &comp_tmp, &hdr, &payload);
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

/* ---- Chunked cursor for Phase 2 k-way merge ---- */

typedef struct StageColView
{
	const bool *isnull;
	const uint8 *tag;
	const int64 *i;
	const double *f;
	const char **s;
	const uint32 *slen;
	const char **xpay;
	const uint32 *xplen;
	uint32	   *estart;			/* nrows + 1 for group columns; NULL otherwise */
} StageColView;

typedef struct StageSliceCursor
{
	const SiftF2StageSlice *slice;
	const SiftPartSpec *spec;
	MemoryContext chunk_cx;
	const char *mem_base;		/* non-NULL for in-RAM/DSA slice */
	BufFile    *spill_file;		/* non-NULL for spilled slice */
	int			next_fileno;
	int64		next_offset;
	Size		mem_off;
	uint32		nchunks;
	uint32		chunk_idx;
	StageChunkHdr *chunk_hdrs;
	bool		streaming;

	/* Current decoded chunk */
	char	   *raw_buf;
	uint32		chunk_nrows;
	uint32		row;
	const uint8 (*keys)[SIFT_BOUND_BYTES];
	const uint64 *tid;
	const uint32 *xmin;
	const uint32 *cmin;
	StageColView *cols;
	uint32		ndels;
	uint32		del_at;
	const SiftF2StageDel *dels;
	bool		all_frozen;
	bool		done;
} StageSliceCursor;

static void
read_bytes(const char **p, const char *end, void *dst, Size n)
{
	SIFT_INVARIANT((Size) (end - *p) >= n, "sift: staged build chunk truncated");
	memcpy(dst, *p, n);
	*p += n;
}

static const char *
take_bytes(const char **p, const char *end, Size n)
{
	const char *res = *p;

	SIFT_INVARIANT((Size) (end - *p) >= n, "sift: staged build chunk truncated");
	*p += n;
	return res;
}

static void
decode_col_view(StageSliceCursor *cur, int c, uint32 nvals, const char **p, const char *end, bool *empty_group)
{
	StageColView *cv = &cur->cols[c];
	uint8		flags;
	bool	   *nu;
	uint8	   *tg;

	read_bytes(p, end, &flags, 1);
	*empty_group = (flags & STAGE_COL_EMPTY_GROUP) != 0;
	if ((flags & STAGE_COL_EMPTY) != 0 || nvals == 0)
		return;
	nu = MemoryContextAllocZero(cur->chunk_cx, nvals * sizeof(bool));	/* check-memory: allow bounded to one chunk */
	tg = MemoryContextAllocZero(cur->chunk_cx, nvals);
	if ((flags & STAGE_COL_ALL_NULL) != 0)
		memset(nu, 1, nvals);
	else if ((flags & STAGE_COL_ALL_VALID) == 0)
		memcpy(nu, take_bytes(p, end, nvals), nvals);
	if ((flags & STAGE_COL_HAS_TAG) != 0)
		memcpy(tg, take_bytes(p, end, nvals), nvals);
	cv->isnull = nu;
	cv->tag = tg;

	if ((flags & STAGE_COL_ALL_NULL) == 0)
	{
		if (cur->spec->kinds[c] == SIFT_CELL_INT)
			cv->i = (const int64 *) take_bytes(p, end, (Size) nvals * sizeof(int64));
		else if (cur->spec->kinds[c] == SIFT_CELL_F8)
			cv->f = (const double *) take_bytes(p, end, (Size) nvals * sizeof(double));
		else
		{
			const uint32 *lens = (const uint32 *) take_bytes(p, end, (Size) nvals * sizeof(uint32));
			const char **sp = MemoryContextAlloc(cur->chunk_cx, nvals * sizeof(char *));	/* check-memory: allow bounded to one chunk */

			for (uint32 i = 0; i < nvals; i++)
			{
				if (nu[i])
					sp[i] = NULL;
				else if (lens[i] == 0)
					sp[i] = "";
				else
					sp[i] = take_bytes(p, end, lens[i]);
			}
			cv->s = sp;
			cv->slen = lens;
		}
	}
	if ((flags & STAGE_COL_HAS_XPAY) != 0)
	{
		const uint32 *xlens = (const uint32 *) take_bytes(p, end, (Size) nvals * sizeof(uint32));
		const char **xp = MemoryContextAlloc(cur->chunk_cx, nvals * sizeof(char *));	/* check-memory: allow bounded to one chunk */

		for (uint32 i = 0; i < nvals; i++)
			xp[i] = xlens[i] > 0 ? take_bytes(p, end, xlens[i]) : NULL;
		cv->xpay = xp;
		cv->xplen = xlens;
	}
}

static bool
load_chunk(StageSliceCursor *cur)
{
	StageChunkHdr hdr;
	char	   *comp_src;
	const char *p;
	const char *end;
	uint8		cflags;
	uint32		nrows;

	if (!cur->streaming && cur->chunk_idx >= cur->nchunks)
	{
		cur->done = true;
		return false;
	}
	MemoryContextReset(cur->chunk_cx);
	if (cur->streaming)
	{
		if (BufFileSeek(cur->spill_file, cur->next_fileno, cur->next_offset, SEEK_SET) != 0)
			ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg("sift: staged build spill seek failed")));	/* check-errors: allow */
		BufFileReadExact(cur->spill_file, &hdr, sizeof(hdr));
		if (hdr.nrows == 0)
		{
			cur->done = true;
			return false;
		}
		comp_src = hdr.alg == SIFT_CC_ALG_NONE ? NULL : MemoryContextAlloc(cur->chunk_cx, hdr.comp_len);
		if (hdr.alg == SIFT_CC_ALG_NONE)
		{
			cur->raw_buf = MemoryContextAlloc(cur->chunk_cx, hdr.raw_len);
			BufFileReadExact(cur->spill_file, cur->raw_buf, hdr.raw_len);
		}
		else
			BufFileReadExact(cur->spill_file, comp_src, hdr.comp_len);
		BufFileTell(cur->spill_file, &cur->next_fileno, &cur->next_offset);
	}
	else
	{
		hdr = cur->chunk_hdrs[cur->chunk_idx++];
		if (cur->mem_base != NULL)
		{
			comp_src = unconstify(char *, cur->mem_base + cur->mem_off);
			cur->mem_off += hdr.comp_len;
		}
		else
		{
			comp_src = hdr.alg == SIFT_CC_ALG_NONE ? NULL : MemoryContextAlloc(cur->chunk_cx, hdr.comp_len);
			if (BufFileSeek(cur->spill_file, cur->next_fileno, cur->next_offset, SEEK_SET) != 0)
				ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg("sift: staged build spill seek failed")));	/* check-errors: allow */
			if (hdr.alg == SIFT_CC_ALG_NONE)
			{
				cur->raw_buf = MemoryContextAlloc(cur->chunk_cx, hdr.raw_len);
				BufFileReadExact(cur->spill_file, cur->raw_buf, hdr.raw_len);
			}
			else
				BufFileReadExact(cur->spill_file, comp_src, hdr.comp_len);
			BufFileTell(cur->spill_file, &cur->next_fileno, &cur->next_offset);
		}
	}
	if (hdr.alg == SIFT_CC_ALG_NONE)
	{
		if (cur->mem_base != NULL)
			cur->raw_buf = comp_src;
	}
	else
	{
		bool		decompressed;

		cur->raw_buf = MemoryContextAlloc(cur->chunk_cx, hdr.raw_len);
		decompressed = sift_colz_decompress(hdr.alg, comp_src, hdr.comp_len, cur->raw_buf, hdr.raw_len);
		SIFT_INVARIANT(decompressed, "sift: staged build chunk decompression failed");
		if (cur->mem_base == NULL)
			pfree(comp_src);
	}

	p = cur->raw_buf;
	end = cur->raw_buf + hdr.raw_len;
	nrows = hdr.nrows;
	cur->chunk_nrows = nrows;
	cur->row = 0;
	read_bytes(&p, end, &cflags, 1);
	cur->all_frozen = (cflags & STAGE_CHUNK_ALL_FROZEN) != 0;
	cur->keys = (const uint8 (*)[SIFT_BOUND_BYTES]) take_bytes(&p, end, (Size) nrows * SIFT_BOUND_BYTES);
	cur->tid = (const uint64 *) take_bytes(&p, end, (Size) nrows * sizeof(uint64));
	if (!cur->all_frozen)
	{
		cur->xmin = (const uint32 *) take_bytes(&p, end, (Size) nrows * sizeof(uint32));
		cur->cmin = (const uint32 *) take_bytes(&p, end, (Size) nrows * sizeof(uint32));
	}
	else
	{
		cur->xmin = NULL;
		cur->cmin = NULL;
	}
	cur->cols = MemoryContextAllocZero(cur->chunk_cx, (Size) cur->spec->ncols * sizeof(StageColView));
	for (int c = 0; c < cur->spec->ncols; c++)
	{
		bool		empty_grp = false;

		if (cur->spec->parent == NULL || cur->spec->parent[c] < 0)
		{
			bool		is_grp = false;

			if (cur->spec->parent != NULL)
			{
				for (int j = 0; j < cur->spec->ncols; j++)
					if (cur->spec->parent[j] == c)
					{
						is_grp = true;
						break;
					}
			}
			decode_col_view(cur, c, nrows, &p, end, &empty_grp);
			if (is_grp)
			{
				uint32	   *es = MemoryContextAlloc(cur->chunk_cx, (Size) (nrows + 1) * sizeof(uint32));	/* check-memory: allow bounded to one chunk */

				es[0] = 0;
				if (empty_grp)
					memset(es + 1, 0, (Size) nrows * sizeof(uint32));
				else
				{
					const uint32 *cnts = (const uint32 *) take_bytes(&p, end, (Size) nrows * sizeof(uint32));

					for (uint32 r = 0; r < nrows; r++)
						es[r + 1] = es[r] + cnts[r];
				}
				cur->cols[c].estart = es;
			}
		}
		else
		{
			int			g = cur->spec->parent[c];
			uint32		nelem = cur->cols[g].estart[nrows];

			decode_col_view(cur, c, nelem, &p, end, &empty_grp);
		}
	}
	read_bytes(&p, end, &cur->ndels, sizeof(uint32));
	cur->del_at = 0;
	cur->dels = cur->ndels > 0 ? (const SiftF2StageDel *) take_bytes(&p, end, (Size) cur->ndels * sizeof(SiftF2StageDel)) : NULL;
	return true;
}

StageSliceCursor *
sift_f2_stage_cursor_open(MemoryContext merge_cx, const SiftF2StageSlice *slice, const SiftPartSpec *spec,
						  const void *mem_base, BufFile *spill_file)
{
	StageSliceCursor *cur = MemoryContextAllocZero(merge_cx, sizeof(StageSliceCursor));
	StageSliceHdr shdr;

	cur->slice = slice;
	cur->spec = spec;
	cur->chunk_cx = AllocSetContextCreate(merge_cx, "sift f2 stage chunk", ALLOCSET_SMALL_SIZES);
	cur->mem_base = mem_base;
	cur->spill_file = spill_file;
	if (mem_base != NULL)
	{
		memcpy(&shdr, cur->mem_base, sizeof(shdr));
		cur->mem_off = sizeof(shdr);
	}
	else
	{
		if (BufFileSeek(spill_file, slice->fileno, slice->offset, SEEK_SET) != 0)
			ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg("sift: staged build spill seek failed")));	/* check-errors: allow */
		BufFileReadExact(spill_file, &shdr, sizeof(shdr));
	}
	SIFT_INVARIANT(shdr.magic == STAGE_SLICE_MAGIC, "sift: staged build slice header corrupt");
	cur->nchunks = shdr.nchunks;
	cur->streaming = shdr.nchunks == 0;
	if (!cur->streaming)
	{
		cur->chunk_hdrs = MemoryContextAlloc(merge_cx, (Size) shdr.nchunks * sizeof(StageChunkHdr));
		if (mem_base != NULL)
		{
			memcpy(cur->chunk_hdrs, cur->mem_base + cur->mem_off, (Size) shdr.nchunks * sizeof(StageChunkHdr));
			cur->mem_off += (Size) shdr.nchunks * sizeof(StageChunkHdr);
		}
		else
		{
			BufFileReadExact(spill_file, cur->chunk_hdrs, (Size) shdr.nchunks * sizeof(StageChunkHdr));
			BufFileTell(spill_file, &cur->next_fileno, &cur->next_offset);
		}
	}
	else
		BufFileTell(spill_file, &cur->next_fileno, &cur->next_offset);
	(void) load_chunk(cur);
	return cur;
}

void
sift_f2_stage_cursor_close(StageSliceCursor *cur)
{
	if (cur->chunk_cx != NULL)
		MemoryContextDelete(cur->chunk_cx);
	if (cur->chunk_hdrs != NULL)
		pfree(cur->chunk_hdrs);
	pfree(cur);
}

static int
cursor_cmp_col(const StageSliceCursor *a, uint32 ra, const StageSliceCursor *b, uint32 rb, int c)
{
	const StageColView *ca = &a->cols[c];
	const StageColView *cb = &b->cols[c];

	if (a->spec->kinds[c] == SIFT_CELL_INT)
		return ca->i[ra] < cb->i[rb] ? -1 : ca->i[ra] > cb->i[rb];
	if (a->spec->kinds[c] == SIFT_CELL_F8)
		return ca->f[ra] < cb->f[rb] ? -1 : ca->f[ra] > cb->f[rb];
	{
		int			m = memcmp(ca->s[ra], cb->s[rb], Min(ca->slen[ra], cb->slen[rb]));

		return m != 0 ? (m < 0 ? -1 : 1) : (ca->slen[ra] < cb->slen[rb] ? -1 : ca->slen[ra] > cb->slen[rb]);
	}
}

int
sift_f2_stage_cursor_cmp(const StageSliceCursor *a, const StageSliceCursor *b, bool keys_cover_order)
{
	uint32		ra = a->row;
	uint32		rb = b->row;
	int			c = memcmp(a->keys[ra], b->keys[rb], SIFT_BOUND_BYTES);

	if (c != 0 || keys_cover_order)
		return c;
	for (int k = 0; k < a->spec->nsort; k++)
	{
		int			col = a->spec->sort_cols[k];
		bool		n1 = a->cols[col].isnull == NULL || a->cols[col].isnull[ra];
		bool		n2 = b->cols[col].isnull == NULL || b->cols[col].isnull[rb];
		int			cmp;

		if (n1 || n2)
			cmp = n1 == n2 ? 0 : ((n1 ? 1 : -1) * ((a->spec->sort_flags[k] & SIFT_KEY_NULLS_FIRST) ? -1 : 1));
		else
			cmp = cursor_cmp_col(a, ra, b, rb, col) * ((a->spec->sort_flags[k] & SIFT_KEY_DESC) ? -1 : 1);
		if (cmp != 0)
			return cmp;
	}
	return a->tid[ra] < b->tid[rb] ? -1 : a->tid[ra] > b->tid[rb];
}

static SiftCell
col_view_cell(const StageColView *cv, SiftCellKind kind, uint32 idx)
{
	SiftCell	cell = {.isnull = cv->isnull ? cv->isnull[idx] : true,.tag = cv->tag ? cv->tag[idx] : 0};

	if (!cell.isnull)
	{
		if (kind == SIFT_CELL_INT)
			cell.i = cv->i[idx];
		else if (kind == SIFT_CELL_F8)
			cell.f = cv->f[idx];
		else
		{
			cell.s = cv->s[idx];
			cell.slen = cv->slen[idx];
		}
	}
	if (cv->xpay != NULL)
	{
		cell.xp = cv->xpay[idx];
		cell.xplen = cv->xplen[idx];
	}
	return cell;
}

void
sift_f2_stage_cursor_emit(StageSliceCursor *cur, SiftCell *cells, SiftCell **elem, uint32 *elem_cap,
						  MemoryContext scratch_cx, SiftRowBuf *dst_rb, SiftF2StageDel *del_out,
						  bool *has_del_out, SiftF2Build *bs)
{
	const SiftPartSpec *spec = cur->spec;
	uint32		r = cur->row;
	uint64		tid = cur->tid[r];
	uint32		xmin = cur->all_frozen ? FrozenTransactionId : cur->xmin[r];
	uint32		cmin = cur->all_frozen ? 0 : cur->cmin[r];
	SiftPendDelRec del = {0};
	bool		has_del = false;

	for (int c = 0; c < spec->ncols; c++)
	{
		if (spec->parent == NULL || spec->parent[c] < 0)
			cells[c] = col_view_cell(&cur->cols[c], spec->kinds[c], r);
		else
		{
			int			g = spec->parent[c];
			uint32		e0 = cur->cols[g].estart[r];
			uint32		cnt = cur->cols[g].estart[r + 1] - e0;

			if (cnt > elem_cap[c])
			{
				elem_cap[c] = Max(cnt, Max(16, elem_cap[c] * 2));
				elem[c] = elem[c] ? repalloc(elem[c], (Size) elem_cap[c] * sizeof(SiftCell))
					: MemoryContextAlloc(scratch_cx, (Size) elem_cap[c] * sizeof(SiftCell));
			}
			for (uint32 j = 0; j < cnt; j++)
				elem[c][j] = col_view_cell(&cur->cols[c], spec->kinds[c], e0 + j);
		}
	}
	if (cur->del_at < cur->ndels && cur->dels[cur->del_at].row_idx == r)
	{
		del = (SiftPendDelRec) {.tid = tid,.xmax = cur->dels[cur->del_at].xmax,.cmax = cur->dels[cur->del_at].cmax};
		cur->del_at++;
		has_del = true;
	}
	if (bs != NULL)
		sift_f2_build_emit_row(bs, tid, xmin, cmin, cur->keys[r], cells, (const SiftCell *const *) elem, has_del ? &del : NULL);
	else
	{
		if (has_del && del_out != NULL && has_del_out != NULL)
		{
			*del_out = (SiftF2StageDel) {.row_idx = (uint32) dst_rb->n,.xmax = del.xmax,.cmax = del.cmax};
			*has_del_out = true;
		}
		else if (has_del_out != NULL)
			*has_del_out = false;
		sift_rowbuf_add(dst_rb, tid, xmin, cmin, 0, cur->keys[r], cells, (const SiftCell *const *) elem);
	}
}

bool
sift_f2_stage_cursor_advance(StageSliceCursor *cur)
{
	cur->row++;
	if (cur->row < cur->chunk_nrows)
		return true;
	return load_chunk(cur);
}

const SiftF2StageSlice *
sift_f2_stage_cursor_slice(const StageSliceCursor *cur)
{
	return cur->slice;
}
