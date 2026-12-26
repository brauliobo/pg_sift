/*
 * col/granule_int.h - what the files of a granule share: the pieces of a chunk (validity, exception block, body), the codec blobs the bodies are made of and the decoders of a body.
 */
#ifndef SIFT_GRANULE_INT_H
#define SIFT_GRANULE_INT_H

#include "core/host.h"

#include "col/codec/codec.h"
#include "core/par/sbuf.h"
#include "col/granule/granule.h"
#include "core/par/arena.h"

static inline int
bits_for(uint64 v)
{
	return v == 0 ? 0 : 64 - __builtin_clzll(v);
}

/* The most bytes a chunk has raw when it is wrapped: what one palloc holds with the 8 bytes its reader adds, the most a writer can make one of in a StringInfo */
#define SIFT_CHUNK_RAW_MAX	((uint64) MaxAllocSize - 8)
/* The most bytes of strings that a granule takes besides its first row: its record is buffered in SiftPartBuf, while batching avoids huge multi-row granules */
#define SIFT_GRANULE_BYTES_MAX	((uint64) MaxAllocSize / 4)
/* A chunk whose strings and payloads take this many bytes or more is laid straight from its values, unwrapped (its strings inline): below it the bound of a compressor (LZ4 and zstd add 1/255 at most) and the chunk's lengths and prefix fit one allocation */
#define SIFT_CHUNK_WIDE_STR_MIN	((uint64) MaxAllocSize / 256 * 255 - 65536)
#define SIFT_DICT_GRANULE_MAX	65536
#define SIFT_ALP_RD_DICT		8
#define SIFT_ALP_RD_MIN_LEFT	8
#define SIFT_ALP_RD_MAX_LEFT	16
#define SIFT_ALPRD_HAS_EXC		UINT8_C(1)
#define SIFT_ALPRD_MAX_TZ		48

/* The header of an ALP_RD chunk, read and checked once (col/granule/dec_alprd.c) */
typedef struct SiftAlpRd
{
	const uint8 *codes,
			   *rights,
			   *exc;
	uint64		clen,
				rlen;
	uint32		nn,
				n_exc;
	int			nd,
				rb,
				tz;
	uint16		dict[SIFT_ALP_RD_DICT];
} SiftAlpRd;
#define SIFT_FSST_CHECKPOINT_ROWS 256
#define SIFT_FSST_CHECKPOINT_MAGIC UINT32_C(0x46534350)

static inline const SiftVariantExcEntry *
sift_exc_entries(const SiftExcHeader *h)
{
	return (const SiftVariantExcEntry *) ((const char *) h + sizeof(SiftExcHeader) + SIFT_EXC_MASK_BYTES(h));
}

static inline const char *
sift_granule_chunk_ptr(const SiftGranuleView *v, int idx)
{
	if (v->chunks != NULL)
	{
		if (v->hdr->chunks[idx].len == 0)
			return v->rec;
		if (v->chunks[idx] == NULL)
			SIFT_FAIL_INVALID("sift: chunk %d is not loaded in the granule view", idx);
		return v->chunks[idx];
	}
	return v->rec + v->hdr->chunks[idx].off;
}

extern void sift_chunk_open(const SiftGranuleView *v, int idx, SiftChunk *c);

static inline void
sift_granule_check_col(const SiftGranuleView *v, int col)
{
	if (col < 0 || col + 1 >= v->hdr->nchunks)
		SIFT_FAIL_INVALID("sift: column %d is not in the granule", col);
}

static inline void
sift_chunk_open_col(const SiftGranuleView *v, int col, SiftChunk *c)
{
	sift_granule_check_col(v, col);
	sift_chunk_open(v, col + 1, c);
}

/* Frees the buffers a chunk owns (idempotent); the release for strings keeps the decompressed bytes when the strings point into them */
extern void sift_chunk_close(SiftChunk *c);
extern void sift_chunk_release_strs(SiftChunk *c);

/* How many of the rows [0, target_row) hold a value, from the state of the ascending calls before it (*cur_word, *cur_rank: start at 0; a target before the word of the state starts over) */
extern int	sift_chunk_rank_advance(const SiftChunk *c, int *cur_word, int *cur_rank, int target_row);

static inline bool
sift_chunk_row_valid(const SiftChunk *c, int row)
{
	if (c->ref->flags & SIFT_CHUNK_ALL_NULL)
		return false;
	return c->validity == NULL || ((c->validity[row >> 3] >> (row & 7)) & 1);
}

/* How many of the rows [0, row) hold a value */
extern int	sift_chunk_rank(const SiftChunk *c, int row);

/* The bytes of the validity of an unwrapped chunk, and the rows of its nrows that hold a value read from them (p, len: the chunk as stored): the count if it is at most cap, else cap + 1 */
extern uint32 sift_chunk_validity_len(const SiftChunkRef *ref, int nrows);
extern uint16 sift_chunk_nonnull_rows(const SiftChunkRef *ref, const char *p, uint32 len, int nrows, uint16 *out, uint16 cap);

/* The mask of the exception rows of a chunk: the stored one, or one made from its entries (a palloc'd 1024 bytes) */
extern const uint64 *sift_chunk_exc_mask(const SiftChunk *c);

/* The values of the body of an integer-class chunk, nonnull indexes [k0, k1) */
extern void sift_chunk_ints(const SiftChunk *c, int k0, int k1, int64 *out);
extern void sift_chunk_f8(const SiftChunk *c, int k0, int k1, double *out);
/* The values at the nonnull indexes idx[0..m) (ascending), decoded together */
extern void sift_chunk_f8_sel(const SiftChunk *c, const uint32 *idx, int m, double *out);
/* The bytes of the patches an ALP chunk of n patched values holds after its blob (the positions padded to 8, then the bits) */

/* The doubles [k0, k0 + n) and the rows idx[0..m) (ascending) of an ALP chunk (col/granule/dec_alp.c) */
extern void sift_alp_f8(const SiftChunk *c, int k0, int n, double *out);
extern void sift_alp_f8_sel(const SiftChunk *c, const uint32 *idx, int m, double *out);
extern void sift_alp_rd_open(const SiftChunk *c, SiftAlpRd *rd);
extern void sift_alp_rd_f8(const SiftAlpRd *rd, int k0, int k1, double *out);
/* The rows idx[0..m): an ascending selection walks the exceptions once */
extern void sift_alp_rd_f8_sel(const SiftAlpRd *rd, const uint32 *idx, int m, double *out);

/* The strings of a string-class chunk: the nonnull indexes [k0, k1) as pointers into the chunk and lengths */
extern void sift_fsst_chunk_range(const SiftChunk *c, int k0, int k1, const char **out, uint32 *len, void **own);
extern void sift_chunk_strs(const SiftChunk *c, int k0, int k1, const char **p, uint32 *len);

/* The same, keeping what it allocated for the strings in own, which sift_str_own_free frees */
extern void sift_chunk_strs_own(const SiftChunk *c, int k0, int k1, const char **p, uint32 *len, SiftStrOwn *own);
extern void sift_str_own_free(SiftStrOwn *own);

/* The dictionary of a DICT_CODE chunk: its strings, and where its codes are (a cascade at *codes, *codes_len bytes) */
extern void sift_chunk_dict(const SiftChunk *c, SiftGranuleDict *d, const char **codes, uint32 *codes_len);

/* The values of a cascade held in the body at p (nvals of them), indexes [k0, k1) */
extern void sift_cc_blob_ints(const char *p, uint32 avail, uint32 nvals, int k0, int k1, int64 *out);

#define SIFT_TID_OFFS_GUESSED	UINT8_C(1)	/* the offsets are the miss of the row after the one before on the same page */

typedef struct SiftTidBlockHeader
{
	uint8		mode;			/* SiftTidMode */
	uint8		flags;			/* SIFT_TID_OFFS_GUESSED, SIFT_TID_PFOR_ZSTD */
	uint16		param0;			/* BLK_DICT, BLK_BITMAP: the distinct blocks; PFOR_MINI: the rows of a frame; LINEAR: the largest offset */
	uint32		n_patches;		/* PFOR_MINI: the rows held apart */
} SiftTidBlockHeader;

StaticAssertDecl(sizeof(SiftTidBlockHeader) == 8, "SiftTidBlockHeader must be 8 bytes");

/* The _tid chunk (SIFT_CENC_TID_BLOCK) of a granule of n rows, for the first w of them: out[w..n) is not written */
extern void sift_chunk_tids_head(const SiftChunk *c, int n, int w, uint64 *out);

/* Encoding of one column (granule_enc.c) */
typedef struct SiftChunkOpts
{
	SiftCompressTier tier;
	int			alg;
	const SiftDictEnc *dict;	/* the part's dictionary of the column, or NULL */
	const struct SiftFsst *fsst;	/* the table of symbols of the column over the whole part, or NULL */
	const void *cdict;			/* the zstd dictionary of the column over the whole part, or NULL */
	bool		framed;			/* the strings of a block and the doubles of a split-bits chunk go in frames of SIFT_FRAME_ROWS values (SIFT_ENC_FRAMED): a part of a sift_table */
	bool		framed_large;	/* Format 2.5 sift_col: frame large chunks (>= 16 KB) for partial frame I/O */
} SiftChunkOpts;

/* Framed chunks (enc_frame.c) */
extern bool sift_chunk_framed(const SiftChunk *c);

extern int	sift_put_cc_ints(StringInfo s, const int64 *vals, int n, const SiftChunkOpts *opt);
/* The NaNs of vals whose bits their keys do not give back, and the blob of the keys of an ALP chunk followed by them (col/granule/enc_alp.c) */
extern void sift_alp_put(StringInfo s, const StringInfoData *blob, const double *vals, const int64 *keys, int nn, uint32 npatch);
extern void sift_chunk_put(StringInfo body, const SiftColIn *col, int n, SiftChunkRef *ref, const SiftChunkOpts *opt);

/* Bytes of a chunk kept out of the StringInfo it is encoded in, for a chunk too wide for one: each goes into the part at offset at of that StringInfo (p NULL: zeros) */
typedef struct SiftChunkSplice
{
	uint32		at;
	uint32		len;
	const char *p;
} SiftChunkSplice;

/* The splices of a chunk, in order (room for two per value); bytes is their sum */
typedef struct SiftChunkSplices
{
	SiftChunkSplice *v;
	int			n;
	uint64		bytes;
} SiftChunkSplices;

/* The bytes of the strings and of the payloads of the tags of the n values of a column */
extern uint64 sift_chunk_payload(const SiftColIn *col, int n);
/* The strings with a value alone are too wide for a StringInfo: such a chunk is held inline */
extern void sift_chunk_put_tids(StringInfo s, const uint64 *tid, int n, SiftChunkRef *ref, const SiftChunkOpts *opt);

/* Text held as a type (granule/promo.c): whether the rows of an astext column are mostly one, the body of a granule's chunk of it (false: the granule is mostly not, keep the text), the zone of a granule, the text of ranks [k0, k1) of such a chunk */
extern bool sift_promo_infer(const SiftColIn *col, int n, const SiftDictEnc *dict, SiftColPromo *out);
extern void sift_promo_zone(const SiftColPromo *pm, const SiftColIn *col, int n, SiftZone *z);
extern void sift_promo_strs(const SiftChunk *c, int k0, int k1, const char **p, uint32 *len);

/* SIFT_PROMO_PREFIX_INT (promo_prefix.c): the prefix a chunk of it says, a row's number under it, the rows' text written back; whether the part holds a column so (against the dictionary of the part, or the text) */
#define SIFT_PROMO_PREFIX_MAX		31
#define SIFT_PROMO_PREFIX_DIGITS	18
typedef struct SiftPromoPrefix
{
	uint8		plen;
	uint8		min_digits;		/* the width a padded number has, else 0 */
	char		prefix[SIFT_PROMO_PREFIX_MAX + 1];
} SiftPromoPrefix;

extern bool sift_prefix_derive(const SiftColIn *col, int n, SiftPromoPrefix *cx);
extern void sift_prefix_put_head(StringInfo s, const SiftPromoPrefix *cx);
extern Size sift_prefix_get_head(const char *b, const char *end, SiftPromoPrefix *cx);
extern bool sift_promo_prefix_infer(const SiftColIn *col, int n, const SiftDictEnc *dict, SiftColPromo *out);

/* The policy of the codec for a tier */
extern void sift_cc_policy_tier(SiftCcPolicy *pol, SiftCompressTier tier, int alg);

/* The most distinct strings a column of nn values may have for the dictionary of its part to pay (35% of them, 64 values at least, at most 1M); 0: none */
extern uint32 sift_part_dict_max(uint64 nn);

/* The dictionary of the strings of a column over the whole part: NULL when a dictionary does not pay */
#define SIFT_DICT_PART_MAX (1 << 20)

extern SiftDictEnc *sift_dict_enc_build(const SiftColIn *col, int n);
/* the code of a string in the dictionary, PG_UINT32_MAX when it is not there; sift_dict_code raises instead */
extern uint32 sift_dict_find(const SiftDictEnc *d, const char *s, uint32 len);
extern uint32 sift_dict_code(const SiftDictEnc *d, const char *s, uint32 len);

#endif							/* SIFT_GRANULE_INT_H */
