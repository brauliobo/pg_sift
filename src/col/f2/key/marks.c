/*
 * col/f2/key/marks.c - the writer and the reader of SEC_KEY_MARKS (col/f2/key/marks.h).
 */
#include "core/host.h"

#include "col/f2/key/marks.h"

struct SiftKeyMarksBuilder
{
	SiftKeySpec spec;
	bool		has_hi;
	bool		exact;
	uint32		n;
	uint32		cap;
	uint8	   *bytes;			/* n marks of (has_hi ? 2 : 1) * key_bytes */

	/* Format 2.5 v2 sub-granule marks (256-row frames) */
	bool		has_sub;
	uint16		sub_time_col;
	uint32		sub_stride;
	uint32		nsub;
	uint32		sub_cap;
	uint32	   *sub_off;		/* cap + 1 entries */
	uint8	   *sub_bytes;		/* nsub records of sub_stride bytes */
};

static uint64
sift_key_marks_base_size(uint32 n, uint8 key_bytes, bool has_hi)
{
	return sizeof(SiftKeyMarksHdr) + (uint64) n * key_bytes * (has_hi ? 2 : 1);
}

static uint64
sift_key_marks_sub_off_bytes(uint32 n)
{
	return MAXALIGN(((uint64) n + 1) * sizeof(uint32));
}

static uint32
sift_key_marks_sub_stride(uint8 key_bytes, uint16 time_col)
{
	return (uint32) key_bytes * 2 + (time_col > 0 ? 2 * sizeof(int64) : 0);
}

SiftKeyMarksBuilder *
sift_key_marks_begin(const SiftKeySpec *spec, bool has_hi)
{
	SiftKeyMarksBuilder *b;

	SIFT_INVARIANT(sift_key_spec_valid(spec), "the key of the marks has %d columns and a stride of %d bytes", spec->ncols, spec->key_bytes);
	b = palloc0(sizeof(SiftKeyMarksBuilder));
	b->spec = *spec;
	b->has_hi = has_hi;
	b->exact = true;
	return b;
}

void
sift_key_marks_enable_subgran(SiftKeyMarksBuilder *b, uint16 time_col)
{
	if (b == NULL || !b->has_hi)
		return;
	b->has_sub = true;
	b->sub_time_col = time_col;
	b->sub_stride = sift_key_marks_sub_stride(b->spec.key_bytes, time_col);
}

void
sift_key_marks_cap_subgran(SiftKeyMarksBuilder *b, uint64 max_sub_bytes)
{
	uint64		sub_bytes;

	if (b == NULL || !b->has_sub)
		return;
	sub_bytes = sizeof(SiftKeySubMarksHdr) + sift_key_marks_sub_off_bytes(b->n) + (uint64) b->nsub * b->sub_stride;
	if (sub_bytes > max_sub_bytes)
		b->has_sub = false;
}

void
sift_key_marks_add_sub(SiftKeyMarksBuilder *b, const SiftKeyVal *first, const SiftKeyVal *last, int64 time_min, int64 time_max)
{
	uint32		kb;
	uint8	   *dst;
	bool		cut = false;

	if (b == NULL || !b->has_sub)
		return;
	kb = b->spec.key_bytes;
	if (b->nsub == b->sub_cap)
	{
		uint32		ncap = b->sub_cap ? b->sub_cap * 2 : 256;

		b->sub_bytes = b->sub_bytes ?
			repalloc(b->sub_bytes, (Size) ncap * b->sub_stride) :
			palloc((Size) ncap * b->sub_stride);
		b->sub_cap = ncap;
	}
	dst = b->sub_bytes + (Size) b->nsub * b->sub_stride;
	sift_key_enc_tuple(&b->spec, first, b->spec.ncols, dst, &cut);
	sift_key_enc_tuple(&b->spec, last, b->spec.ncols, dst + kb, &cut);
	if (b->sub_time_col > 0)
	{
		memcpy(dst + (Size) kb * 2, &time_min, sizeof(int64));
		memcpy(dst + (Size) kb * 2 + sizeof(int64), &time_max, sizeof(int64));
	}
	b->exact &= !cut;
	b->nsub++;
}

void
sift_key_marks_add(SiftKeyMarksBuilder *b, const SiftKeyVal *first, const SiftKeyVal *last)
{
	uint32		kb = b->spec.key_bytes,
				stride = kb * (b->has_hi ? 2 : 1);
	bool		cut = false;

	if (b->n == b->cap)
	{
		uint32		ncap = b->cap ? b->cap * 2 : 64;

		if ((uint64) ncap * stride > MaxAllocSize)
			ncap = (uint32) (MaxAllocSize / stride);
		b->bytes = b->bytes ? repalloc(b->bytes, (Size) ncap * stride) : palloc((Size) ncap * stride);
		if (b->has_sub)
		{
			b->sub_off = b->sub_off ?
				repalloc(b->sub_off, ((Size) ncap + 1) * sizeof(uint32)) :
				palloc0(((Size) ncap + 1) * sizeof(uint32));
		}
		b->cap = ncap;
	}
	sift_key_enc_tuple(&b->spec, first, b->spec.ncols, b->bytes + (Size) b->n * stride, &cut);
	if (b->has_hi)
		sift_key_enc_tuple(&b->spec, last, b->spec.ncols, b->bytes + (Size) b->n * stride + kb, &cut);
	b->exact &= !cut;
	b->n++;
	if (b->has_sub)
		b->sub_off[b->n] = b->nsub;
}

uint64
sift_key_marks_aux_bytes(const void *buf, uint64 len)
{
	SiftKeyMarksHdr hdr;

	if (buf == NULL || len < sizeof(hdr))
		return len;
	memcpy(&hdr, buf, sizeof(hdr));
	if (hdr.magic != SIFT_KEY_MARKS_MAGIC || !(hdr.flags & SIFT_KEY_MARKS_SUBGRAN))
		return len;
	return Min(len, sift_key_marks_base_size(hdr.ngranules, hdr.key_bytes, (hdr.flags & SIFT_KEY_MARKS_HAS_HI) != 0));
}

void *
sift_key_marks_finish(SiftKeyMarksBuilder *b, uint64 *len)
{
	uint64		body = sift_key_marks_base_size(b->n, b->spec.key_bytes, b->has_hi) - sizeof(SiftKeyMarksHdr);
	bool		emit_sub = b->has_sub && b->has_hi && b->nsub > 0 && b->sub_off != NULL;
	uint64		sub_off_len = emit_sub ? sift_key_marks_sub_off_bytes(b->n) : 0;
	uint64		sub_body_len = emit_sub ? (uint64) b->nsub * b->sub_stride : 0;
	uint64		total = sizeof(SiftKeyMarksHdr) + body + (emit_sub ? sizeof(SiftKeySubMarksHdr) + sub_off_len + sub_body_len : 0);
	SiftKeyMarksHdr hdr = {
		.magic = SIFT_KEY_MARKS_MAGIC,
		.version = emit_sub ? SIFT_KEY_MARKS_VERSION_V2 : SIFT_KEY_MARKS_VERSION,
		.nkey_cols = b->spec.ncols,
		.key_bytes = b->spec.key_bytes,
		.ngranules = b->n,
		.flags = (b->has_hi ? SIFT_KEY_MARKS_HAS_HI : 0) |
			(b->exact ? SIFT_KEY_MARKS_EXACT : 0) |
			(emit_sub ? SIFT_KEY_MARKS_SUBGRAN : 0),
	};
	uint8	   *out = palloc0((Size) total);

	memcpy(out, &hdr, sizeof(hdr));
	if (body > 0)
		memcpy(out + sizeof(hdr), b->bytes, (Size) body);
	if (emit_sub)
	{
		SiftKeySubMarksHdr sh = {
			.total_sub = b->nsub,
			.frame_rows = SIFT_KEY_SUBGRAN_ROWS,
			.time_col = b->sub_time_col,
		};
		uint64		at = sizeof(hdr) + body;

		memcpy(out + at, &sh, sizeof(sh));
		at += sizeof(sh);
		memcpy(out + at, b->sub_off, ((Size) b->n + 1) * sizeof(uint32));
		at += sub_off_len;
		memcpy(out + at, b->sub_bytes, (Size) sub_body_len);
	}
	*len = total;
	if (b->bytes != NULL)
		pfree(b->bytes);
	if (b->sub_off != NULL)
		pfree(b->sub_off);
	if (b->sub_bytes != NULL)
		pfree(b->sub_bytes);
	pfree(b);
	return out;
}

const char *
sift_key_marks_open(const void *blob, uint64 len, const SiftKeySpec *spec, uint32 ngranules, SiftKeyMarks *km)
{
	SiftKeyMarksHdr hdr;
	bool		has_hi;
	bool		has_sub;
	uint64		base_len;

	if (len < sizeof(hdr))
		return "the key marks are shorter than their header";
	memcpy(&hdr, blob, sizeof(hdr));
	if (hdr.magic != SIFT_KEY_MARKS_MAGIC ||
		(hdr.version != SIFT_KEY_MARKS_VERSION && hdr.version != SIFT_KEY_MARKS_VERSION_V2))
		return "the key marks have another magic or version";
	if (hdr.version == SIFT_KEY_MARKS_VERSION &&
		(hdr.flags & ~(SIFT_KEY_MARKS_HAS_HI | SIFT_KEY_MARKS_EXACT)) != 0)
		return "the key marks have flags this build does not know";
	if (hdr.version == SIFT_KEY_MARKS_VERSION_V2 &&
		(hdr.flags & ~(SIFT_KEY_MARKS_HAS_HI | SIFT_KEY_MARKS_EXACT | SIFT_KEY_MARKS_SUBGRAN)) != 0)
		return "the key marks have flags this build does not know";
	if (hdr.nkey_cols != spec->ncols || hdr.key_bytes != spec->key_bytes || !sift_key_spec_valid(spec))
		return "the key marks are of another key than the index's";
	if (hdr.ngranules != ngranules)
		return "the key marks are for another number of granules than the part has";
	has_hi = (hdr.flags & SIFT_KEY_MARKS_HAS_HI) != 0;
	has_sub = hdr.version == SIFT_KEY_MARKS_VERSION_V2 && (hdr.flags & SIFT_KEY_MARKS_SUBGRAN) != 0;
	base_len = sift_key_marks_base_size(hdr.ngranules, hdr.key_bytes, has_hi);
	*km = (SiftKeyMarks) {
		.base = (const uint8 *) blob + sizeof(hdr),
		.ngranules = hdr.ngranules,
		.nkey = hdr.nkey_cols,
		.key_bytes = hdr.key_bytes,
		.has_hi = has_hi,
		.exact = (hdr.flags & SIFT_KEY_MARKS_EXACT) != 0,
	};
	if (!has_sub)
	{
		if (len != base_len)
			return "the key marks are not the size their header says";
		return NULL;
	}
	if (!has_hi)
		return "sub-granule key marks require high bounds";
	{
		SiftKeySubMarksHdr sh;
		uint64		off_bytes = sift_key_marks_sub_off_bytes(hdr.ngranules);
		uint32		stride;
		const uint32 *offs;
		uint32		prev = 0;

		if (len < base_len + sizeof(sh) + off_bytes)
			return "the sub-granule key marks are shorter than their header";
		memcpy(&sh, (const uint8 *) blob + base_len, sizeof(sh));
		if (sh.frame_rows != SIFT_KEY_SUBGRAN_ROWS)
			return "the sub-granule key marks have an unsupported frame size";
		stride = sift_key_marks_sub_stride(hdr.key_bytes, sh.time_col);
		if (len != base_len + sizeof(sh) + off_bytes + (uint64) sh.total_sub * stride)
			return "the sub-granule key marks are not the size their header says";
		offs = (const uint32 *) ((const uint8 *) blob + base_len + sizeof(sh));
		const uint64 n = (uint64) hdr.ngranules + 1;

		for (uint64 g = 0; g < n; g++)
		{
			uint32		o = offs[g];

			if (o < prev || o > sh.total_sub || (g == 0 && o != 0) || (g == hdr.ngranules && o != sh.total_sub))
				return "the sub-granule mark offsets do not ascend from 0 to total";
			prev = o;
		}
		km->has_sub = true;
		km->sub_frame_rows = sh.frame_rows;
		km->sub_time_col = sh.time_col;
		km->total_sub = sh.total_sub;
		km->sub_stride = stride;
		km->sub_off = offs;
		km->sub_base = (const uint8 *) blob + base_len + sizeof(sh) + off_bytes;
	}
	return NULL;
}

const char *
sift_key_marks_check(const SiftKeyMarks *km)
{
	for (uint32 g = 0; g < km->ngranules; g++)
	{
		const uint8 *lo = sift_key_marks_lo(km, g),
				   *hi = sift_key_marks_hi(km, g);

		if (hi != NULL && memcmp(lo, hi, km->key_bytes) > 0)
			return "a granule's first key is above its last";
		if (g + 1 < km->ngranules && memcmp(hi != NULL ? hi : lo, sift_key_marks_lo(km, g + 1), km->key_bytes) > 0)
			return "a granule's last key is above the next one's first";
		if (km->has_sub)
		{
			uint32		nf = sift_key_marks_sub_count(km, g);

			for (uint32 f = 0; f < nf; f++)
			{
				const uint8 *slo = sift_key_marks_sub_lo(km, g, f);
				const uint8 *shi = sift_key_marks_sub_hi(km, g, f);

				if (memcmp(slo, shi, km->key_bytes) > 0)
					return "a sub-granule's first key is above its last";
				if (f == 0 && memcmp(slo, lo, km->key_bytes) != 0)
					return "a granule's first sub-granule key does not match its first key";
				if (f + 1 == nf && hi != NULL && memcmp(shi, hi, km->key_bytes) != 0)
					return "a granule's last sub-granule key does not match its last key";
				if (f + 1 < nf && memcmp(shi, sift_key_marks_sub_lo(km, g, f + 1), km->key_bytes) > 0)
					return "a sub-granule's last key is above the next sub-granule's first";
			}
		}
	}
	return NULL;
}

const char *
sift_key_marks_verify(const void *blob, uint64 len, const SiftKeySpec *spec, uint32 ngranules)
{
	SiftKeyMarks km;
	const char *err = sift_key_marks_open(blob, len, spec, ngranules, &km);

	return err != NULL ? err : sift_key_marks_check(&km);
}

void *
sift_key_marks_sound(void *blob, uint64 len, const SiftKeySpec *spec, uint32 ngranules)
{
	if (sift_key_marks_verify(blob, len, spec, ngranules) == NULL)
		return blob;
	pfree(blob);
	return NULL;
}

void *
sift_key_marks_concat(const void *const *blobs, const uint64 *lens, int n, uint64 *len)
{
	SiftKeyMarksHdr first,
				out_hdr;
	uint64		total_base = sizeof(SiftKeyMarksHdr);
	uint64		at;
	uint32		ng = 0;
	uint8	   *out;
	bool		exact = true;
	bool		has_hi;
	bool		all_sub = true;
	uint16		sub_time_col = 0;
	uint64		total_sub = 0;

	if (n <= 0 || lens[0] < sizeof(first))
		return NULL;
	memcpy(&first, blobs[0], sizeof(first));
	has_hi = (first.flags & SIFT_KEY_MARKS_HAS_HI) != 0;
	for (int i = 0; i < n; i++)
	{
		SiftKeyMarksHdr h;
		uint64		base_len;
		bool		i_sub;

		if (lens[i] < sizeof(h))
			return NULL;
		memcpy(&h, blobs[i], sizeof(h));
		if (h.magic != SIFT_KEY_MARKS_MAGIC ||
			(h.version != SIFT_KEY_MARKS_VERSION && h.version != SIFT_KEY_MARKS_VERSION_V2) ||
			h.nkey_cols != first.nkey_cols || h.key_bytes != first.key_bytes ||
			((h.flags & SIFT_KEY_MARKS_HAS_HI) != 0) != has_hi)
			return NULL;
		base_len = sift_key_marks_base_size(h.ngranules, h.key_bytes, has_hi);
		i_sub = h.version == SIFT_KEY_MARKS_VERSION_V2 && (h.flags & SIFT_KEY_MARKS_SUBGRAN) != 0;
		if (!i_sub)
		{
			if (lens[i] != base_len)
				return NULL;
			all_sub = false;
		}
		else
		{
			SiftKeySubMarksHdr sh;
			uint64		off_bytes = sift_key_marks_sub_off_bytes(h.ngranules);
			uint32		stride;

			if (!has_hi || lens[i] < base_len + sizeof(sh) + off_bytes)
				return NULL;
			memcpy(&sh, (const uint8 *) blobs[i] + base_len, sizeof(sh));
			stride = sift_key_marks_sub_stride(h.key_bytes, sh.time_col);
			if (sh.frame_rows != SIFT_KEY_SUBGRAN_ROWS ||
				lens[i] != base_len + sizeof(sh) + off_bytes + (uint64) sh.total_sub * stride)
				return NULL;
			if (i == 0)
				sub_time_col = sh.time_col;
			else if (sh.time_col != sub_time_col)
				all_sub = false;
			total_sub += sh.total_sub;
		}
		exact &= (h.flags & SIFT_KEY_MARKS_EXACT) != 0;
		ng += h.ngranules;
		total_base += base_len - sizeof(h);
	}
	if (total_sub > PG_UINT32_MAX)
		all_sub = false;
	{
		uint32		sub_stride = all_sub ? sift_key_marks_sub_stride(first.key_bytes, sub_time_col) : 0;
		uint64		sub_off_len = all_sub ? sift_key_marks_sub_off_bytes(ng) : 0;
		uint64		total = total_base + (all_sub ? sizeof(SiftKeySubMarksHdr) + sub_off_len + total_sub * sub_stride : 0);

		out = palloc0((Size) total);
		out_hdr = first;
		out_hdr.version = all_sub ? SIFT_KEY_MARKS_VERSION_V2 : SIFT_KEY_MARKS_VERSION;
		out_hdr.ngranules = ng;
		out_hdr.flags = (has_hi ? SIFT_KEY_MARKS_HAS_HI : 0) |
			(exact ? SIFT_KEY_MARKS_EXACT : 0) |
			(all_sub ? SIFT_KEY_MARKS_SUBGRAN : 0);
		memcpy(out, &out_hdr, sizeof(out_hdr));
		at = sizeof(out_hdr);
		for (int i = 0; i < n; i++)
		{
			SiftKeyMarksHdr h;
			uint64		gbytes;

			memcpy(&h, blobs[i], sizeof(h));
			gbytes = sift_key_marks_base_size(h.ngranules, h.key_bytes, has_hi) - sizeof(h);
			if (gbytes > 0)
			{
				memcpy(out + at, (const uint8 *) blobs[i] + sizeof(h), (Size) gbytes);
				at += gbytes;
			}
		}
		if (all_sub)
		{
			SiftKeySubMarksHdr sh = {
				.total_sub = (uint32) total_sub,
				.frame_rows = SIFT_KEY_SUBGRAN_ROWS,
				.time_col = sub_time_col,
			};
			uint32	   *dst_off = (uint32 *) (out + at + sizeof(sh));
			uint8	   *dst_sub = out + at + sizeof(sh) + sub_off_len;
			uint32		gbase = 0;
			uint32		sbase = 0;

			memcpy(out + at, &sh, sizeof(sh));
			for (int i = 0; i < n; i++)
			{
				SiftKeyMarksHdr h;
				SiftKeySubMarksHdr ish;
				uint64		iv1;
				uint64		ioff_bytes;
				const uint32 *src_off;
				const uint8 *src_sub;

				memcpy(&h, blobs[i], sizeof(h));
				iv1 = sift_key_marks_base_size(h.ngranules, h.key_bytes, has_hi);
				ioff_bytes = sift_key_marks_sub_off_bytes(h.ngranules);
				memcpy(&ish, (const uint8 *) blobs[i] + iv1, sizeof(ish));
				src_off = (const uint32 *) ((const uint8 *) blobs[i] + iv1 + sizeof(ish));
				src_sub = (const uint8 *) blobs[i] + iv1 + sizeof(ish) + ioff_bytes;
				for (uint32 g = 0; g < h.ngranules; g++)
					dst_off[gbase + g] = sbase + src_off[g];
				if (ish.total_sub > 0)
					memcpy(dst_sub + (Size) sbase * sub_stride, src_sub, (Size) ish.total_sub * sub_stride);
				gbase += h.ngranules;
				sbase += ish.total_sub;
			}
			dst_off[ng] = sbase;
		}
		{
			SiftKeyMarks km = {
				.base = out + sizeof(out_hdr),
				.ngranules = ng,
				.nkey = first.nkey_cols,
				.key_bytes = first.key_bytes,
				.has_hi = has_hi,
				.exact = exact,
				.has_sub = all_sub,
				.sub_frame_rows = all_sub ? SIFT_KEY_SUBGRAN_ROWS : 0,
				.sub_time_col = all_sub ? sub_time_col : 0,
				.total_sub = all_sub ? (uint32) total_sub : 0,
				.sub_stride = sub_stride,
				.sub_off = all_sub ? (const uint32 *) (out + total_base + sizeof(SiftKeySubMarksHdr)) : NULL,
				.sub_base = all_sub ? out + total_base + sizeof(SiftKeySubMarksHdr) + sub_off_len : NULL,
			};

			if (sift_key_marks_check(&km) != NULL)
			{
				pfree(out);
				return NULL;
			}
		}
		*len = total;
		return out;
	}
}
