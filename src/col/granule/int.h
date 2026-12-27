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

/* The most bytes of strings that a granule takes besides its first row: its record is buffered in SiftPartBuf, while batching avoids huge multi-row granules */
#define SIFT_GRANULE_BYTES_MAX	((uint64) MaxAllocSize / 4)

#define SIFT_FSST_CHECKPOINT_ROWS 256

static inline const SiftVariantExcEntry *
sift_exc_entries(const SiftExcHeader *h)
{
	return (const SiftVariantExcEntry *) ((const char *) h + sizeof(SiftExcHeader) + SIFT_EXC_MASK_BYTES(h));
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

static inline bool
sift_chunk_row_valid(const SiftChunk *c, int row)
{
	if (c->ref->flags & SIFT_CHUNK_ALL_NULL)
		return false;
	return c->validity == NULL || ((c->validity[row >> 3] >> (row & 7)) & 1);
}

/* The bytes of the validity of an unwrapped chunk, and the rows of its nrows that hold a value read from them (p, len: the chunk as stored): the count if it is at most cap, else cap + 1 */
extern uint32 sift_chunk_validity_len(const SiftChunkRef *ref, int nrows);
extern uint16 sift_chunk_nonnull_rows(const SiftChunkRef *ref, const char *p, uint32 len, int nrows, uint16 *out, uint16 cap);

/* The mask of the exception rows of a chunk: the stored one, or one made from its entries (a palloc'd 1024 bytes) */
extern const uint64 *sift_chunk_exc_mask(const SiftChunk *c);

extern void sift_chunk_f8(const SiftChunk *c, int k0, int k1, double *out);
/* The values at the nonnull indexes idx[0..m) (ascending), decoded together */
extern void sift_chunk_f8_sel(const SiftChunk *c, const uint32 *idx, int m, double *out);

/* The strings of a string-class chunk: the nonnull indexes [k0, k1) as pointers into the chunk and lengths */
extern void sift_fsst_chunk_range(const SiftChunk *c, int k0, int k1, const char **out, uint32 *len, void **own);
extern void sift_chunk_strs(const SiftChunk *c, int k0, int k1, const char **p, uint32 *len);

/* The dictionary of a DICT_CODE chunk: its strings, and where its codes are (a cascade at *codes, *codes_len bytes) */
extern void sift_chunk_dict(const SiftChunk *c, SiftGranuleDict *d, const char **codes, uint32 *codes_len);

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

/* The strings with a value alone are too wide for a StringInfo: such a chunk is held inline */
extern void sift_chunk_put_tids(StringInfo s, const uint64 *tid, int n, SiftChunkRef *ref, const SiftChunkOpts *opt);

/* Text held as a type (granule/promo.c): whether the rows of an astext column are mostly one, the body of a granule's chunk of it (false: the granule is mostly not, keep the text), the zone of a granule, the text of ranks [k0, k1) of such a chunk */
extern bool sift_promo_infer(const SiftColIn *col, int n, const SiftDictEnc *dict, SiftColPromo *out);
extern void sift_promo_zone(const SiftColPromo *pm, const SiftColIn *col, int n, SiftZone *z);
extern void sift_promo_strs(const SiftChunk *c, int k0, int k1, const char **p, uint32 *len);

/* SIFT_PROMO_PREFIX_INT (promo_prefix.c): the prefix a chunk of it says, a row's number under it, the rows' text written back; whether the part holds a column so (against the dictionary of the part, or the text) */
#define SIFT_PROMO_PREFIX_MAX		31
typedef struct SiftPromoPrefix
{
	uint8		plen;
	uint8		min_digits;		/* the width a padded number has, else 0 */
	char		prefix[SIFT_PROMO_PREFIX_MAX + 1];
} SiftPromoPrefix;

extern void sift_prefix_put_head(StringInfo s, const SiftPromoPrefix *cx);
extern Size sift_prefix_get_head(const char *b, const char *end, SiftPromoPrefix *cx);
extern bool sift_promo_prefix_infer(const SiftColIn *col, int n, const SiftDictEnc *dict, SiftColPromo *out);

/* The policy of the codec for a tier */
extern void sift_cc_policy_tier(SiftCcPolicy *pol, SiftCompressTier tier, int alg);

/* The most distinct strings a column of nn values may have for the dictionary of its part to pay (35% of them, 64 values at least, at most 1M); 0: none */
extern uint32 sift_part_dict_max(uint64 nn);

extern SiftDictEnc *sift_dict_enc_build(const SiftColIn *col, int n);
extern uint32 sift_dict_code(const SiftDictEnc *d, const char *s, uint32 len);

#endif							/* SIFT_GRANULE_INT_H */
