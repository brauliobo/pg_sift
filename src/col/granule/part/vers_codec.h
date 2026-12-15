/*
 * col/granule/part/vers_codec.h - Format 2.4 compact palette + bit-packed codec for mixed-txn SEC_VERS.
 *
 * Layout when SIFT_PART_F24_COMPACT_VERS is set in SiftPartHeaderData.fmt21_flags:
 *   SiftVersV2Hdr                 (16 bytes)
 *   SiftRowVer palette[palette_n] (palette_n * 8 bytes, distinct (xmin, cmin) pairs)
 *   uint8      packed[idx_bytes]  (ceil(total_rows * bit_width / 8) bytes, LSB-first)
 *
 * bit_width is one of {0, 1, 2, 4, 8, 16}, so no packed index crosses a byte boundary and
 * random access to granule g at row offset `before` reads only its packed slice.
 */
#ifndef SIFT_COL_VERS_CODEC_H
#define SIFT_COL_VERS_CODEC_H

#include "core/host.h"
#include "col/granule/granule.h"

#define SIFT_VERS_V2_MAGIC			UINT32_C(0x43565232)	/* "CVR2" */
#define SIFT_VERS_V2_VERSION		1
#define SIFT_VERS_V2_PALETTE_MAX	65536U

typedef struct SiftVersV2Hdr
{
	uint32		magic;
	uint16		version;
	uint8		bit_width;		/* 0, 1, 2, 4, 8, or 16 */
	uint8		flags;			/* 0 */
	uint32		palette_n;		/* 1..SIFT_VERS_V2_PALETTE_MAX */
	uint32		total_rows;		/* sum of nrows of granules stored in SEC_VERS */
} SiftVersV2Hdr;

StaticAssertDecl(sizeof(SiftVersV2Hdr) == 16, "SiftVersV2Hdr must be 16 bytes");

static inline uint64
sift_vers_v2_idx_bytes(uint64 nrows, uint8 bit_width)
{
	return bit_width == 0 ? 0 : (nrows * (uint64) bit_width + 7) / 8;
}

static inline uint64
sift_vers_v2_indices_off(uint32 palette_n)
{
	return sizeof(SiftVersV2Hdr) + (uint64) palette_n * sizeof(SiftRowVer);
}

/* Encode raw SiftRowVer[nrows] into compact palette+bit-packed form if strictly smaller; returns true on encode. */
extern bool sift_vers_v2_encode(const SiftRowVer *rows, uint64 nrows, char **out_buf, uint64 *out_len);

/* Validate header against section length and expected row count; returns NULL when valid, else error message. */
extern const char *sift_vers_v2_validate_hdr(const void *hdr_bytes, uint64 sec_len, uint64 expect_rows, SiftVersV2Hdr *out_hdr);

/* Full section validation (header + every packed index < palette_n); returns NULL when valid. */
extern const char *sift_vers_v2_validate(const void *sec, uint64 len, uint64 expect_rows);

/* Decode a contiguous slice of nrows starting at bit_off (0..7) in packed_bytes into out[0..nrows-1]. Returns false if any index >= palette_n. */
extern bool sift_vers_v2_decode_slice(const SiftRowVer *palette, uint32 palette_n, uint8 bit_width,
									  const uint8 *packed_bytes, uint32 bit_off, uint32 nrows, SiftRowVer *out);

/* Replace vers with compact v2 encoding when allow_compact is true and it shrinks the section; sets SIFT_PART_F24_COMPACT_VERS in *fmt21_flags. */
extern bool sift_vers_v2_maybe_compact(bool allow_compact, SiftPartBuf *vers, uint32 *fmt21_flags);

#endif							/* SIFT_COL_VERS_CODEC_H */
