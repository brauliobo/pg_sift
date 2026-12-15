/*
 * col/granule/part/vers_codec.c - Format 2.4 compact palette + bit-packed codec for mixed-txn SEC_VERS.
 */
#include "core/host.h"
#include "col/f2/part/format.h"
#include "col/granule/part/vers_codec.h"

static inline uint64
vers_key(SiftRowVer rv)
{
	return ((uint64) rv.xmin << 32) | (uint64) rv.cmin;
}

static inline uint32
vers_hash(uint64 k)
{
	k ^= k >> 33;
	k *= UINT64CONST(0xff51afd7ed558ccd);
	k ^= k >> 33;
	return (uint32) k;
}

static inline uint8
vers_bit_width(uint32 palette_n)
{
	if (palette_n <= 1)
		return 0;
	if (palette_n <= 2)
		return 1;
	if (palette_n <= 4)
		return 2;
	if (palette_n <= 16)
		return 4;
	if (palette_n <= 256)
		return 8;
	return 16;
}

typedef struct VersPalTab
{
	uint64	   *keys;
	uint16	   *vals;
	uint8	   *used;
	uint32		cap;			/* power of two */
	SiftRowVer *palette;
	uint32		n;
	uint32		pcap;
} VersPalTab;

static void
pal_tab_init(VersPalTab *t, uint32 init_cap)
{
	t->cap = init_cap;
	t->keys = palloc_array(uint64, init_cap);
	t->vals = palloc_array(uint16, init_cap);
	t->used = palloc0_array(uint8, init_cap);
	t->pcap = 64;
	t->palette = palloc_array(SiftRowVer, t->pcap);
	t->n = 0;
}

static void
pal_tab_free(VersPalTab *t)
{
	pfree(t->keys);
	pfree(t->vals);
	pfree(t->used);
	pfree(t->palette);
}

static void
pal_tab_grow(VersPalTab *t)
{
	uint32		ncap = t->cap * 2;
	uint64	   *nkeys = palloc_array(uint64, ncap);
	uint16	   *nvals = palloc_array(uint16, ncap);
	uint8	   *nused = palloc0_array(uint8, ncap);
	uint32		mask = ncap - 1;

	for (uint32 i = 0; i < t->cap; i++)
	{
		if (!t->used[i])
			continue;
		uint32		slot = vers_hash(t->keys[i]) & mask;

		while (nused[slot])
			slot = (slot + 1) & mask;
		nused[slot] = 1;
		nkeys[slot] = t->keys[i];
		nvals[slot] = t->vals[i];
	}
	pfree(t->keys);
	pfree(t->vals);
	pfree(t->used);
	t->keys = nkeys;
	t->vals = nvals;
	t->used = nused;
	t->cap = ncap;
}

/* Returns palette index [0..SIFT_VERS_V2_PALETTE_MAX-1], or -1 if palette would exceed max. */
static int32
pal_tab_insert(VersPalTab *t, SiftRowVer rv)
{
	uint64		k = vers_key(rv);
	uint32		mask = t->cap - 1;
	uint32		slot = vers_hash(k) & mask;

	while (t->used[slot])
	{
		if (t->keys[slot] == k)
			return (int32) t->vals[slot];
		slot = (slot + 1) & mask;
	}
	if (t->n >= SIFT_VERS_V2_PALETTE_MAX)
		return -1;
	if ((t->n + 1) * 2 >= t->cap)
	{
		pal_tab_grow(t);
		mask = t->cap - 1;
		slot = vers_hash(k) & mask;
		while (t->used[slot])
			slot = (slot + 1) & mask;
	}
	if (t->n == t->pcap)
	{
		t->pcap = Min(t->pcap * 2, SIFT_VERS_V2_PALETTE_MAX);
		t->palette = repalloc_array(t->palette, SiftRowVer, t->pcap);
	}
	uint16		idx = (uint16) t->n;

	t->palette[t->n++] = rv;
	t->used[slot] = 1;
	t->keys[slot] = k;
	t->vals[slot] = idx;
	return (int32) idx;
}

bool
sift_vers_v2_encode(const SiftRowVer *rows, uint64 nrows, char **out_buf, uint64 *out_len)
{
	VersPalTab	tab;
	uint16	   *idxs;
	uint8		bw;
	uint64		idx_bytes,
				total_len,
				raw_len;
	char	   *buf;
	SiftVersV2Hdr hdr;
	uint8	   *packed;

	*out_buf = NULL;
	*out_len = 0;
	if (rows == NULL || nrows == 0 || nrows > UINT32_MAX)
		return false;
	raw_len = nrows * sizeof(SiftRowVer);
	pal_tab_init(&tab, 256);
	/* check-memory: allow bounded to one granule's version stream */
	idxs = palloc_array(uint16, nrows);
	for (uint64 r = 0; r < nrows; r++)
	{
		int32		idx = pal_tab_insert(&tab, rows[r]);

		if (idx < 0)
		{
			pfree(idxs);
			pal_tab_free(&tab);
			return false;
		}
		idxs[r] = (uint16) idx;
	}
	bw = vers_bit_width(tab.n);
	idx_bytes = sift_vers_v2_idx_bytes(nrows, bw);
	total_len = sift_vers_v2_indices_off(tab.n) + idx_bytes;
	if (total_len >= raw_len)
	{
		pfree(idxs);
		pal_tab_free(&tab);
		return false;
	}
	buf = palloc0(total_len);
	hdr = (SiftVersV2Hdr) {
		.magic = SIFT_VERS_V2_MAGIC,
		.version = SIFT_VERS_V2_VERSION,
		.bit_width = bw,
		.flags = 0,
		.palette_n = tab.n,
		.total_rows = (uint32) nrows
	};
	memcpy(buf, &hdr, sizeof(hdr));
	memcpy(buf + sizeof(hdr), tab.palette, (Size) tab.n * sizeof(SiftRowVer));
	packed = (uint8 *) (buf + sift_vers_v2_indices_off(tab.n));
	if (bw == 1 || bw == 2 || bw == 4)
	{
		for (uint64 r = 0; r < nrows; r++)
		{
			uint64		bit = r * bw;

			packed[bit >> 3] |= (uint8) (idxs[r] << (bit & 7));
		}
	}
	else if (bw == 8)
	{
		for (uint64 r = 0; r < nrows; r++)
			packed[r] = (uint8) idxs[r];
	}
	else if (bw == 16)
	{
		for (uint64 r = 0; r < nrows; r++)
		{
			uint16		v = idxs[r];

			memcpy(packed + r * 2, &v, sizeof(v));
		}
	}
	pfree(idxs);
	pal_tab_free(&tab);
	*out_buf = buf;
	*out_len = total_len;
	return true;
}

const char *
sift_vers_v2_validate_hdr(const void *hdr_bytes, uint64 sec_len, uint64 expect_rows, SiftVersV2Hdr *out_hdr)
{
	SiftVersV2Hdr h;
	uint64		expect_len;

	if (sec_len < sizeof(h))
		return "the compact row versions header is truncated";
	memcpy(&h, hdr_bytes, sizeof(h));
	if (h.magic != SIFT_VERS_V2_MAGIC || h.version != SIFT_VERS_V2_VERSION || h.flags != 0)
		return "the compact row versions header has invalid magic, version, or flags";
	if (h.bit_width != 0 && h.bit_width != 1 && h.bit_width != 2 &&
		h.bit_width != 4 && h.bit_width != 8 && h.bit_width != 16)
		return "the compact row versions header has an invalid bit width";
	if (h.palette_n == 0 || h.palette_n > SIFT_VERS_V2_PALETTE_MAX)
		return "the compact row versions palette size is out of range";
	if ((h.bit_width == 0 && h.palette_n != 1) ||
		(h.bit_width > 0 && h.bit_width < 16 && h.palette_n > (1U << h.bit_width)))
		return "the compact row versions palette size exceeds its bit width";
	if ((uint64) h.total_rows != expect_rows)
		return "the compact row versions row count does not match the granule directory";
	expect_len = sift_vers_v2_indices_off(h.palette_n) + sift_vers_v2_idx_bytes(h.total_rows, h.bit_width);
	if (sec_len != expect_len)
		return "the compact row versions section length does not match its header";
	if (out_hdr != NULL)
		*out_hdr = h;
	return NULL;
}

const char *
sift_vers_v2_validate(const void *sec, uint64 len, uint64 expect_rows)
{
	SiftVersV2Hdr h;
	const char *err = sift_vers_v2_validate_hdr(sec, len, expect_rows, &h);
	const uint8 *packed;

	if (err != NULL)
		return err;
	if (h.bit_width == 0)
		return NULL;
	packed = (const uint8 *) sec + sift_vers_v2_indices_off(h.palette_n);
	if (h.bit_width == 1 || h.bit_width == 2 || h.bit_width == 4)
	{
		uint32		mask = (1U << h.bit_width) - 1U;

		for (uint64 r = 0; r < h.total_rows; r++)
		{
			uint64		bit = r * h.bit_width;
			uint32		idx = (packed[bit >> 3] >> (bit & 7)) & mask;

			if (idx >= h.palette_n)
				return "a compact row version index is past the palette";
		}
	}
	else if (h.bit_width == 8)
	{
		for (uint64 r = 0; r < h.total_rows; r++)
			if ((uint32) packed[r] >= h.palette_n)
				return "a compact row version index is past the palette";
	}
	else
	{
		for (uint64 r = 0; r < h.total_rows; r++)
		{
			uint16		idx;

			memcpy(&idx, packed + r * 2, sizeof(idx));
			if ((uint32) idx >= h.palette_n)
				return "a compact row version index is past the palette";
		}
	}
	return NULL;
}

bool
sift_vers_v2_decode_slice(const SiftRowVer *palette, uint32 palette_n, uint8 bit_width,
						  const uint8 *packed_bytes, uint32 bit_off, uint32 nrows, SiftRowVer *out)
{
	if (bit_width == 0)
	{
		if (palette_n < 1)
			return false;
		for (uint32 r = 0; r < nrows; r++)
			out[r] = palette[0];
		return true;
	}
	if (bit_width == 1 || bit_width == 2 || bit_width == 4)
	{
		uint32		mask = (1U << bit_width) - 1U;

		for (uint32 r = 0; r < nrows; r++)
		{
			uint64		bit = (uint64) bit_off + (uint64) r * bit_width;
			uint32		idx = (packed_bytes[bit >> 3] >> (bit & 7)) & mask;

			if (idx >= palette_n)
				return false;
			out[r] = palette[idx];
		}
		return true;
	}
	if (bit_width == 8)
	{
		for (uint32 r = 0; r < nrows; r++)
		{
			uint32		idx = packed_bytes[r];

			if (idx >= palette_n)
				return false;
			out[r] = palette[idx];
		}
		return true;
	}
	if (bit_width == 16)
	{
		for (uint32 r = 0; r < nrows; r++)
		{
			uint16		idx;

			memcpy(&idx, packed_bytes + (Size) r * 2, sizeof(idx));
			if ((uint32) idx >= palette_n)
				return false;
			out[r] = palette[idx];
		}
		return true;
	}
	return false;
}

bool
sift_vers_v2_maybe_compact(bool allow_compact, SiftPartBuf *vers, uint32 *fmt21_flags)
{
	char	   *enc = NULL;
	uint64		enc_len = 0;

	if (!allow_compact || vers == NULL || vers->len == 0 || (vers->len % sizeof(SiftRowVer)) != 0)
		return false;
	if (!sift_vers_v2_encode((const SiftRowVer *) vers->data, vers->len / sizeof(SiftRowVer), &enc, &enc_len))
		return false;
	if (vers->data != NULL)
		pfree(vers->data);
	vers->data = enc;
	vers->len = enc_len;
	vers->cap = enc_len;
	if (fmt21_flags != NULL)
		*fmt21_flags |= SIFT_PART_F24_COMPACT_VERS;
	return true;
}
