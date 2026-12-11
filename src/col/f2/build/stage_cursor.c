/*
 * col/f2/build/stage_cursor.c - 256 KiB read-ahead buffered cursor decoder for
 * staged 256 KiB LZ4 slices in Phase 2 loser-tree merge.
 */
#include "postgres.h"

#include <math.h>
#include "access/transam.h"
#include "lib/stringinfo.h"
#include "miscadmin.h"
#include "port/pg_bswap.h"
#include "storage/buffile.h"
#include "utils/memutils.h"

#include "col/codec/codec.h"
#include "col/compress.h"
#include "col/f2/build/stage_int.h"

typedef struct StageSliceCursorExt
{
	StageSliceCursor pub;
	SiftCell   *emit_cells;
	SiftCell  **emit_elem;
	SiftCell  **emit_elem_buf;
	uint32	   *emit_elem_cap;
	int			emit_ncols;
} StageSliceCursorExt;

bool *
sift_stage_group_parents(MemoryContext cx, const SiftPartSpec *spec)
{
	bool	   *is_grp = MemoryContextAllocZero(cx, (Size) Max(spec->ncols, 1) * sizeof(bool));

	if (spec->parent != NULL)
	{
		for (int j = 0; j < spec->ncols; j++)
			if (spec->parent[j] >= 0)
				is_grp[spec->parent[j]] = true;
	}
	return is_grp;
}

static void
cursor_free_ovf(StageSliceCursor *cur)
{
	StageScratchSlab *slab = cur->scratch_ovf;

	while (slab != NULL)
	{
		StageScratchSlab *next = slab->next;

		pfree(slab);
		slab = next;
	}
	cur->scratch_ovf = NULL;
	cur->scratch_ovf_bytes = 0;
}

static void *
cursor_arena_alloc(StageSliceCursor *cur, Size bytes)
{
	Size		need = MAXALIGN(bytes);

	if (cur->scratch_used + need <= cur->scratch_cap)
	{
		void	   *ptr = cur->scratch_buf + cur->scratch_used;

		cur->scratch_used += need;
		return ptr;
	}
	/* Overflow into chained slab without invalidating pointers already issued for this chunk */
	if (cur->scratch_ovf == NULL || cur->scratch_ovf->used + need > cur->scratch_ovf->cap)
	{
		Size		slab_cap = Max(need, Max((Size) 65536, cur->scratch_cap / 2));
		StageScratchSlab *slab;

		/* check-memory: allow bounded to decoded arrays of one 256 KiB chunk */
		slab = MemoryContextAllocHuge(GetMemoryChunkContext(cur), offsetof(StageScratchSlab, data) + slab_cap);
		slab->next = cur->scratch_ovf;
		slab->cap = slab_cap;
		slab->used = 0;
		cur->scratch_ovf = slab;
	}
	{
		void	   *ptr = cur->scratch_ovf->data + cur->scratch_ovf->used;

		cur->scratch_ovf->used += need;
		cur->scratch_ovf_bytes += need;
		return ptr;
	}
}

static void
cursor_seek(StageSliceCursor *cur)
{
	if (cur->owns_file)
		return;
	SIFT_STAGE_COUNT(buf_file_seeks);
	if (BufFileSeek(cur->spill_file, cur->next_fileno, cur->next_offset, SEEK_SET) != 0)
		ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg("sift: staged build spill seek failed")));	/* check-errors: allow */
}

static void
cursor_read_spill(StageSliceCursor *cur, void *dst, Size n)
{
	char	   *out = dst;

	while (n > 0)
	{
		uint32		avail = cur->io_len - cur->io_pos;

		if (avail > 0)
		{
			Size		take = Min(n, (Size) avail);

			memcpy(out, cur->io_buf + cur->io_pos, take);
			cur->io_pos += (uint32) take;
			out += take;
			n -= take;
		}
		else if (cur->io_buf == NULL || n >= cur->io_cap)
		{
			cursor_seek(cur);
			BufFileReadExact(cur->spill_file, out, n);
			if (!cur->owns_file)
				BufFileTell(cur->spill_file, &cur->next_fileno, &cur->next_offset);
			return;
		}
		else
		{
			size_t		got;

			cursor_seek(cur);
			got = BufFileRead(cur->spill_file, cur->io_buf, cur->io_cap);
			if (!cur->owns_file)
				BufFileTell(cur->spill_file, &cur->next_fileno, &cur->next_offset);
			SIFT_INVARIANT(got > 0, "sift: staged build spill truncated");
			cur->io_pos = 0;
			cur->io_len = (uint32) got;
		}
	}
}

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

static inline void
cursor_set_key_prefix(StageSliceCursor *cur)
{
	const uint8 *k = cur->keys[cur->row];
	uint64		hi,
				lo;

	memcpy(&hi, k, 8);
	memcpy(&lo, k + 8, 8);
	cur->key_hi = pg_ntoh64(hi);
	cur->key_lo = pg_ntoh64(lo);
}

static int64 *
decode_compact_ints(StageSliceCursor *cur, uint32 nvals, const char **p, const char *end)
{
	uint8		enc;
	int64	   *iv = cursor_arena_alloc(cur, (Size) nvals * sizeof(int64));

	read_bytes(p, end, &enc, 1);
	if (enc == STAGE_ENC_CONST)
	{
		int64		v;

		read_bytes(p, end, &v, sizeof(int64));
		for (uint32 i = 0; i < nvals; i++)
			iv[i] = v;
	}
	else if (enc == STAGE_ENC_U8)
	{
		int64		base;
		const uint8 *d;

		read_bytes(p, end, &base, sizeof(int64));
		d = (const uint8 *) take_bytes(p, end, nvals);
		for (uint32 i = 0; i < nvals; i++)
			iv[i] = (int64) ((uint64) base + d[i]);
	}
	else if (enc == STAGE_ENC_U16)
	{
		int64		base;
		const char *raw;

		read_bytes(p, end, &base, sizeof(int64));
		raw = take_bytes(p, end, (Size) nvals * sizeof(uint16));
		for (uint32 i = 0; i < nvals; i++)
		{
			uint16		d;

			memcpy(&d, raw + (Size) i * sizeof(uint16), sizeof(uint16));
			iv[i] = (int64) ((uint64) base + d);
		}
	}
	else if (enc == STAGE_ENC_U32)
	{
		int64		base;
		const char *raw;

		read_bytes(p, end, &base, sizeof(int64));
		raw = take_bytes(p, end, (Size) nvals * sizeof(uint32));
		for (uint32 i = 0; i < nvals; i++)
		{
			uint32		d;

			memcpy(&d, raw + (Size) i * sizeof(uint32), sizeof(uint32));
			iv[i] = (int64) ((uint64) base + d);
		}
	}
	else
	{
		const char *raw = take_bytes(p, end, (Size) nvals * sizeof(int64));

		memcpy(iv, raw, (Size) nvals * sizeof(int64));
	}
	return iv;
}

static void
decode_compact_u32s(uint32 *dst, uint32 nvals, const char **p, const char *end)
{
	uint8		enc;

	read_bytes(p, end, &enc, 1);
	if (enc == STAGE_ENC_CONST)
	{
		uint32		v;

		read_bytes(p, end, &v, sizeof(uint32));
		for (uint32 i = 0; i < nvals; i++)
			dst[i] = v;
	}
	else if (enc == STAGE_ENC_U8)
	{
		const uint8 *d = (const uint8 *) take_bytes(p, end, nvals);

		for (uint32 i = 0; i < nvals; i++)
			dst[i] = d[i];
	}
	else if (enc == STAGE_ENC_U16)
	{
		const char *raw = take_bytes(p, end, (Size) nvals * sizeof(uint16));

		for (uint32 i = 0; i < nvals; i++)
		{
			uint16		v;

			memcpy(&v, raw + (Size) i * sizeof(uint16), sizeof(uint16));
			dst[i] = v;
		}
	}
	else
	{
		const char *raw = take_bytes(p, end, (Size) nvals * sizeof(uint32));

		memcpy(dst, raw, (Size) nvals * sizeof(uint32));
	}
}

static void
decode_col_view(StageSliceCursor *cur, int c, uint32 nvals, const char **p, const char *end, bool *empty_group)
{
	StageColView *cv = &cur->cols[c];
	uint8		flags;

	read_bytes(p, end, &flags, 1);
	*empty_group = (flags & STAGE_COL_EMPTY_GROUP) != 0;
	if ((flags & STAGE_COL_EMPTY) != 0 || nvals == 0)
	{
		cv->all_null = true;
		return;
	}
	cv->all_null = (flags & STAGE_COL_ALL_NULL) != 0;
	if (!cv->all_null && (flags & STAGE_COL_ALL_VALID) == 0)
		cv->isnull = (const bool *) take_bytes(p, end, nvals);
	if ((flags & STAGE_COL_HAS_TAG) != 0)
		cv->tag = (const uint8 *) take_bytes(p, end, nvals);

	if (!cv->all_null)
	{
		if (cur->spec->kinds[c] == SIFT_CELL_INT)
			cv->i = decode_compact_ints(cur, nvals, p, end);
		else if (cur->spec->kinds[c] == SIFT_CELL_F8)
		{
			double	   *fv = cursor_arena_alloc(cur, (Size) nvals * sizeof(double));
			const char *raw = take_bytes(p, end, (Size) nvals * sizeof(double));

			memcpy(fv, raw, (Size) nvals * sizeof(double));
			cv->f = fv;
		}
		else
		{
			uint32	   *lens = cursor_arena_alloc(cur, (Size) nvals * sizeof(uint32));
			const char **sp = cursor_arena_alloc(cur, (Size) nvals * sizeof(char *));
			const bool *nu = cv->isnull;

			decode_compact_u32s(lens, nvals, p, end);
			for (uint32 i = 0; i < nvals; i++)
			{
				if (nu != NULL && nu[i])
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
		const char *xraw = take_bytes(p, end, (Size) nvals * sizeof(uint32));
		uint32	   *xlens = cursor_arena_alloc(cur, (Size) nvals * sizeof(uint32));
		const char **xp = cursor_arena_alloc(cur, (Size) nvals * sizeof(char *));

		memcpy(xlens, xraw, (Size) nvals * sizeof(uint32));
		for (uint32 i = 0; i < nvals; i++)
			xp[i] = xlens[i] > 0 ? take_bytes(p, end, xlens[i]) : NULL;
		cv->xpay = xp;
		cv->xplen = xlens;
	}
}

static inline void
cursor_ensure_raw(StageSliceCursor *cur, uint32 need)
{
	if (need > cur->raw_cap)
	{
		MemoryContext cx_old = MemoryContextSwitchTo(GetMemoryChunkContext(cur));

		cur->raw_cap = Max(need, Max((uint32) 1024, cur->raw_cap * 2));
		cur->raw_buf = cur->raw_buf ? repalloc(cur->raw_buf, cur->raw_cap) : palloc(cur->raw_cap);
		MemoryContextSwitchTo(cx_old);
	}
}

static char *
cursor_ensure_comp(StageSliceCursor *cur, uint32 need)
{
	if (cur->comp_scratch != NULL)
	{
		resetStringInfo(cur->comp_scratch);
		enlargeStringInfo(cur->comp_scratch, (int) need);
		return cur->comp_scratch->data;
	}
	if (need > cur->comp_cap)
	{
		MemoryContext cx_old = MemoryContextSwitchTo(GetMemoryChunkContext(cur));

		cur->comp_cap = Max(need, Max((uint32) 1024, cur->comp_cap * 2));
		cur->comp_buf = cur->comp_buf ? repalloc(cur->comp_buf, cur->comp_cap) : palloc(cur->comp_cap);
		MemoryContextSwitchTo(cx_old);
	}
	return cur->comp_buf;
}

Size
sift_f2_stage_chunk_scratch(const SiftPartSpec *spec, uint32 nrows, uint32 ndels, uint32 raw_len)
{
	return MAXALIGN((Size) spec->ncols * sizeof(StageColView)) +
		MAXALIGN((Size) nrows * SIFT_BOUND_BYTES) +
		MAXALIGN((Size) nrows * sizeof(uint64)) +
		MAXALIGN((Size) nrows * sizeof(uint32)) * 2 +
		MAXALIGN((Size) ndels * sizeof(SiftF2StageDel)) +
		(Size) spec->ncols * (MAXALIGN(((Size) nrows + 1) * sizeof(uint32)) + MAXALIGN((Size) nrows * 24) + 64) +
		(spec->parent != NULL ? (Size) raw_len * 2 : 0) + 512;
}

static bool
load_chunk(StageSliceCursor *cur)
{
	StageChunkHdr hdr;
	const char *comp_src = NULL;
	const char *p;
	const char *end;
	uint8		cflags;
	uint32		nrows;
	Size		need_scratch;

	if (!cur->streaming && cur->chunk_idx >= cur->nchunks)
	{
		cur->done = true;
		return false;
	}
	if (cur->streaming)
	{
		cursor_read_spill(cur, &hdr, sizeof(hdr));
		if (hdr.nrows == 0)
		{
			cur->done = true;
			return false;
		}
		if (hdr.alg == SIFT_CC_ALG_NONE)
		{
			cursor_ensure_raw(cur, hdr.raw_len);
			cursor_read_spill(cur, cur->raw_buf, hdr.raw_len);
		}
		else
		{
			char	   *cbuf = cursor_ensure_comp(cur, hdr.comp_len);

			cursor_read_spill(cur, cbuf, hdr.comp_len);
			comp_src = cbuf;
		}
	}
	else
	{
		hdr = cur->chunk_hdrs[cur->chunk_idx++];
		if (cur->mem_base != NULL)
		{
			comp_src = cur->mem_base + cur->mem_off;
			cur->mem_off += hdr.comp_len;
		}
		else if (hdr.alg == SIFT_CC_ALG_NONE)
		{
			cursor_ensure_raw(cur, hdr.raw_len);
			cursor_read_spill(cur, cur->raw_buf, hdr.raw_len);
		}
		else
		{
			char	   *cbuf = cursor_ensure_comp(cur, hdr.comp_len);

			cursor_read_spill(cur, cbuf, hdr.comp_len);
			comp_src = cbuf;
		}
	}
	if (hdr.alg == SIFT_CC_ALG_NONE)
		p = cur->mem_base != NULL ? comp_src : cur->raw_buf;
	else
	{
		bool		decompressed;

		cursor_ensure_raw(cur, hdr.raw_len);
		decompressed = sift_colz_decompress(hdr.alg, comp_src, hdr.comp_len, cur->raw_buf, hdr.raw_len);
		SIFT_INVARIANT(decompressed, "sift: staged build chunk decompression failed");
		p = cur->raw_buf;
		if (!cur->streaming && cur->chunk_idx >= cur->nchunks && cur->comp_buf != NULL)
		{
			pfree(cur->comp_buf);
			cur->comp_buf = NULL;
			cur->comp_cap = 0;
		}
	}

	end = p + hdr.raw_len;
	nrows = hdr.nrows;
	{
		Size		prev_demand = cur->scratch_used + cur->scratch_ovf_bytes;

		cursor_free_ovf(cur);
		need_scratch = Max(sift_f2_stage_chunk_scratch(cur->spec, nrows, hdr.ndels, hdr.raw_len), prev_demand);
	}
	if (need_scratch > cur->scratch_cap)
	{
		cur->scratch_cap = Max(need_scratch, cur->scratch_cap * 2);
		/* check-memory: allow bounded to one 256 KiB chunk */
		cur->scratch_buf = cur->scratch_buf ? repalloc_huge(cur->scratch_buf, cur->scratch_cap) : MemoryContextAllocHuge(GetMemoryChunkContext(cur), cur->scratch_cap);
	}
	cur->scratch_used = 0;

	cur->chunk_nrows = nrows;
	cur->row = 0;
	read_bytes(&p, end, &cflags, 1);
	cur->all_frozen = (cflags & STAGE_CHUNK_ALL_FROZEN) != 0;
	cur->tid = (const uint64 *) decode_compact_ints(cur, nrows, &p, end);
	if (!cur->all_frozen)
	{
		uint32	   *xm = cursor_arena_alloc(cur, (Size) nrows * sizeof(uint32));
		uint32	   *cm = cursor_arena_alloc(cur, (Size) nrows * sizeof(uint32));

		memcpy(xm, take_bytes(&p, end, (Size) nrows * sizeof(uint32)), (Size) nrows * sizeof(uint32));
		memcpy(cm, take_bytes(&p, end, (Size) nrows * sizeof(uint32)), (Size) nrows * sizeof(uint32));
		cur->xmin = xm;
		cur->cmin = cm;
	}
	else
	{
		cur->xmin = NULL;
		cur->cmin = NULL;
	}
	cur->cols = cursor_arena_alloc(cur, (Size) cur->spec->ncols * sizeof(StageColView));
	memset(cur->cols, 0, (Size) cur->spec->ncols * sizeof(StageColView));
	for (int c = 0; c < cur->spec->ncols; c++)
	{
		bool		empty_grp = false;

		if (cur->spec->parent == NULL || cur->spec->parent[c] < 0)
		{
			bool		is_grp = cur->is_group_parent[c];

			decode_col_view(cur, c, nrows, &p, end, &empty_grp);
			if (is_grp)
			{
				uint32	   *es = cursor_arena_alloc(cur, (Size) (nrows + 1) * sizeof(uint32));

				es[0] = 0;
				if (empty_grp)
					memset(es + 1, 0, (Size) nrows * sizeof(uint32));
				else
				{
					decode_compact_u32s(es + 1, nrows, &p, end);
					for (uint32 r = 0; r < nrows; r++)
						es[r + 1] += es[r];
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
	{
		uint8	  (*keys)[SIFT_BOUND_BYTES] = cursor_arena_alloc(cur, (Size) nrows * SIFT_BOUND_BYTES);

		if (cur->spec->nsort == 0)
			memset(keys, 0, (Size) nrows * SIFT_BOUND_BYTES);
		else
		{
			int			ncomp = Min(sift_spec_int_keys(cur->spec), SIFT_BOUND_COMPS);

			for (uint32 r = 0; r < nrows; r++)
			{
				SiftBound	b;

				sift_bound_clear(&b);
				for (int k = 0; k < ncomp; k++)
				{
					int			col = cur->spec->sort_cols[k];
					uint8		sf = cur->spec->sort_flags[k];
					const StageColView *cv = &cur->cols[col];

					if (cv->all_null || (cv->isnull != NULL && cv->isnull[r]))
						sift_bound_push_key_null(&b, sf);
					else
						sift_bound_push_key_i64(&b, cv->i[r], sf);
				}
				if (ncomp == cur->spec->nsort && !cur->spec->sort_without_tid)
					sift_bound_push_tid(&b, cur->tid[r]);
				sift_bound_pack(&b, keys[r]);
			}
		}
		cur->keys = (const uint8 (*)[SIFT_BOUND_BYTES]) keys;
	}
	read_bytes(&p, end, &cur->ndels, sizeof(uint32));
	cur->del_at = 0;
	if (cur->ndels > 0)
	{
		SiftF2StageDel *ds = cursor_arena_alloc(cur, (Size) cur->ndels * sizeof(SiftF2StageDel));

		memcpy(ds, take_bytes(&p, end, (Size) cur->ndels * sizeof(SiftF2StageDel)), (Size) cur->ndels * sizeof(SiftF2StageDel));
		cur->dels = ds;
	}
	else
		cur->dels = NULL;
	cursor_set_key_prefix(cur);
#ifdef SIFT_TESTING
	if (sift_f2_stage_in_validation && !cur->slice->keys_only)
		SIFT_STAGE_ADD(validation_payload_bytes_decoded, hdr.raw_len);
#endif
	SIFT_STAGE_COUNT(chunks_decoded);
	return true;
}

StageSliceCursor *
sift_f2_stage_cursor_open(MemoryContext merge_cx, const SiftF2StageSlice *slice, const SiftPartSpec *spec,
						  const bool *is_group_parent, uint32 io_cap,
						  const void *mem_base, BufFile *spill_file, bool owns_file,
						  StringInfo comp_scratch)
{
	MemoryContext old = MemoryContextSwitchTo(merge_cx);
	StageSliceCursorExt *ext = palloc0(sizeof(StageSliceCursorExt));
	StageSliceCursor *cur = &ext->pub;
	StageSliceHdr shdr;

	cur->slice = slice;
	cur->spec = spec;
	cur->is_group_parent = is_group_parent;
	cur->mem_base = mem_base != NULL ? (const char *) mem_base + slice->offset : NULL;
	cur->spill_file = spill_file;
	cur->owns_file = owns_file;
	cur->comp_scratch = comp_scratch;
	if (mem_base != NULL)
	{
		memcpy(&shdr, cur->mem_base, sizeof(shdr));
		cur->mem_off = sizeof(shdr);
		SIFT_INVARIANT(shdr.magic == STAGE_SLICE_MAGIC, "sift: staged build slice header corrupt");
		cur->nchunks = shdr.nchunks;
		cur->streaming = shdr.nchunks == 0;
		if (!cur->streaming)
		{
			cur->chunk_hdrs = palloc((Size) shdr.nchunks * sizeof(StageChunkHdr));
			memcpy(cur->chunk_hdrs, cur->mem_base + cur->mem_off, (Size) shdr.nchunks * sizeof(StageChunkHdr));
			cur->mem_off += (Size) shdr.nchunks * sizeof(StageChunkHdr);
		}
	}
	else
	{
		SIFT_STAGE_COUNT(buf_file_seeks);
		if (BufFileSeek(spill_file, slice->fileno, slice->offset, SEEK_SET) != 0)
			ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg("sift: staged build spill seek failed")));	/* check-errors: allow */
		if (!owns_file)
			BufFileTell(spill_file, &cur->next_fileno, &cur->next_offset);
		cursor_read_spill(cur, &shdr, sizeof(shdr));
		SIFT_INVARIANT(shdr.magic == STAGE_SLICE_MAGIC, "sift: staged build slice header corrupt");
		cur->nchunks = shdr.nchunks;
		cur->streaming = shdr.nchunks == 0;
		if (!cur->streaming)
		{
			cur->chunk_hdrs = palloc((Size) shdr.nchunks * sizeof(StageChunkHdr));
			cursor_read_spill(cur, cur->chunk_hdrs, (Size) shdr.nchunks * sizeof(StageChunkHdr));
		}
		if (cur->streaming || cur->nchunks > 1)
		{
			uint32		cap = Max((uint32) 4096, io_cap);

			if (slice->comp_len > 0 && slice->comp_len < cap)
				cap = Max((uint32) sizeof(StageSliceHdr), slice->comp_len);
			cur->io_cap = cap;
			cur->io_buf = palloc(cur->io_cap);
		}
	}
	(void) load_chunk(cur);
	MemoryContextSwitchTo(old);
	return cur;
}

void
sift_f2_stage_cursor_close(StageSliceCursor *cur)
{
	StageSliceCursorExt *ext = (StageSliceCursorExt *) cur;

	if (cur->owns_file && cur->spill_file != NULL)
		BufFileClose(cur->spill_file);
	if (cur->io_buf != NULL)
		pfree(cur->io_buf);
	if (cur->comp_buf != NULL)
		pfree(cur->comp_buf);
	if (cur->raw_buf != NULL)
		pfree(cur->raw_buf);
	cursor_free_ovf(cur);
	if (cur->scratch_buf != NULL)
		pfree(cur->scratch_buf);
	if (cur->chunk_hdrs != NULL)
		pfree(cur->chunk_hdrs);
	if (ext->emit_elem_buf != NULL)
	{
		for (int c = 0; c < ext->emit_ncols; c++)
			if (ext->emit_elem_buf[c] != NULL)
				pfree(ext->emit_elem_buf[c]);
		pfree(ext->emit_elem_buf);
	}
	if (ext->emit_elem_cap != NULL)
		pfree(ext->emit_elem_cap);
	if (ext->emit_elem != NULL)
		pfree(ext->emit_elem);
	if (ext->emit_cells != NULL)
		pfree(ext->emit_cells);
	pfree(ext);
}

static int
cursor_cmp_col(const StageSliceCursor *a, uint32 ra, const StageSliceCursor *b, uint32 rb, int c)
{
	const StageColView *ca = &a->cols[c];
	const StageColView *cb = &b->cols[c];

	if (a->spec->kinds[c] == SIFT_CELL_INT)
		return ca->i[ra] < cb->i[rb] ? -1 : ca->i[ra] > cb->i[rb];
	if (a->spec->kinds[c] == SIFT_CELL_F8)
	{
		double		va = ca->f[ra];
		double		vb = cb->f[rb];

		if (isnan(va))
			return isnan(vb) ? 0 : 1;
		if (isnan(vb))
			return -1;
		return va < vb ? -1 : va > vb;
	}
	{
		int			m = memcmp(ca->s[ra], cb->s[rb], Min(ca->slen[ra], cb->slen[rb]));

		return m != 0 ? (m < 0 ? -1 : 1) : (ca->slen[ra] < cb->slen[rb] ? -1 : ca->slen[ra] > cb->slen[rb]);
	}
}

int
sift_f2_stage_cursor_cmp_tail(const StageSliceCursor *a, const StageSliceCursor *b, bool keys_cover_order)
{
	uint32		ra = a->row;
	uint32		rb = b->row;
	int			c = memcmp(a->keys[ra] + 16, b->keys[rb] + 16, SIFT_BOUND_BYTES - 16);

	if (c != 0 || keys_cover_order)
		return c;
	for (int k = 0; k < a->spec->nsort; k++)
	{
		int			col = a->spec->sort_cols[k];
		bool		n1 = a->cols[col].all_null || (a->cols[col].isnull != NULL && a->cols[col].isnull[ra]);
		bool		n2 = b->cols[col].all_null || (b->cols[col].isnull != NULL && b->cols[col].isnull[rb]);
		int			cmp;

		if (n1 || n2)
			cmp = n1 == n2 ? 0 : ((n1 ? 1 : -1) * ((a->spec->sort_flags[k] & SIFT_KEY_NULLS_FIRST) ? -1 : 1));
		else
			cmp = cursor_cmp_col(a, ra, b, rb, col) * ((a->spec->sort_flags[k] & SIFT_KEY_DESC) ? -1 : 1);
		if (cmp != 0)
			return cmp;
	}
	return a->spec->sort_without_tid ? 0 : (a->tid[ra] < b->tid[rb] ? -1 : a->tid[ra] > b->tid[rb]);
}

static SiftCell
col_view_cell(const StageColView *cv, SiftCellKind kind, uint32 idx)
{
	SiftCell	cell = {
		.isnull = cv->all_null || (cv->isnull != NULL && cv->isnull[idx]),
		.tag = cv->tag != NULL ? cv->tag[idx] : 0
	};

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
sift_f2_stage_cursor_emit(StageSliceCursor *cur, SiftRowBuf *dst_rb, SiftF2StageDel *del_out, bool *has_del_out)
{
	StageSliceCursorExt *ext = (StageSliceCursorExt *) cur;
	const SiftPartSpec *spec = cur->spec;
	uint32		r = cur->row;
	uint64		tid = cur->tid[r];
	uint32		xmin = cur->all_frozen ? FrozenTransactionId : cur->xmin[r];
	uint32		cmin = cur->all_frozen ? 0 : cur->cmin[r];
	SiftCell   *cells;
	SiftCell  **elem;

	if (ext->emit_cells == NULL)
	{
		int			nc = Max(spec->ncols, 1);
		MemoryContext old = MemoryContextSwitchTo(GetMemoryChunkContext(cur));

		ext->emit_ncols = nc;
		ext->emit_cells = (SiftCell *) palloc((Size) nc * sizeof(SiftCell));
		ext->emit_elem = (SiftCell **) palloc0((Size) nc * sizeof(SiftCell *));
		ext->emit_elem_buf = (SiftCell **) palloc0((Size) nc * sizeof(SiftCell *));
		ext->emit_elem_cap = (uint32 *) palloc0((Size) nc * sizeof(uint32));
		MemoryContextSwitchTo(old);
	}
	cells = ext->emit_cells;
	elem = ext->emit_elem;

	for (int c = 0; c < spec->ncols; c++)
	{
		if (spec->parent == NULL || spec->parent[c] < 0)
			cells[c] = col_view_cell(&cur->cols[c], spec->kinds[c], r);
		else
		{
			int			g = spec->parent[c];
			uint32		e0 = cur->cols[g].estart[r];
			uint32		cnt = cur->cols[g].estart[r + 1] - e0;

			if (cnt == 0)
				elem[c] = NULL;
			else
			{
				if (cnt > ext->emit_elem_cap[c])
				{
					MemoryContext old = MemoryContextSwitchTo(GetMemoryChunkContext(cur));
					uint32		ncap = Max(cnt, Max((uint32) 16, ext->emit_elem_cap[c] * 2));

					/* check-memory: allow bounded to elements of one row in reusable cursor scratch */
					ext->emit_elem_buf[c] = ext->emit_elem_buf[c]
						? repalloc(ext->emit_elem_buf[c], (Size) ncap * sizeof(SiftCell))
						: palloc((Size) ncap * sizeof(SiftCell));
					ext->emit_elem_cap[c] = ncap;
					MemoryContextSwitchTo(old);
				}
				elem[c] = ext->emit_elem_buf[c];
				for (uint32 j = 0; j < cnt; j++)
					elem[c][j] = col_view_cell(&cur->cols[c], spec->kinds[c], e0 + j);
			}
		}
	}
	if (cur->del_at < cur->ndels && cur->dels[cur->del_at].row_idx == r)
	{
		if (del_out != NULL && has_del_out != NULL)
		{
			*del_out = (SiftF2StageDel) {
				.row_idx = (uint32) dst_rb->n,
				.xmax = cur->dels[cur->del_at].xmax,
				.cmax = cur->dels[cur->del_at].cmax
			};
			*has_del_out = true;
		}
		cur->del_at++;
	}
	else if (has_del_out != NULL)
		*has_del_out = false;
	sift_rowbuf_add(dst_rb, tid, xmin, cmin, 0, cur->keys[r], cells, (const SiftCell *const *) elem);
}

bool
sift_f2_stage_cursor_advance(StageSliceCursor *cur)
{
	cur->row++;
	if (cur->row < cur->chunk_nrows)
	{
		cursor_set_key_prefix(cur);
		return true;
	}
	return load_chunk(cur);
}

const SiftF2StageSlice *
sift_f2_stage_cursor_slice(const StageSliceCursor *cur)
{
	return cur->slice;
}
