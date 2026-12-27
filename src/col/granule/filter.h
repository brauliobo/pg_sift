#ifndef SIFT_GRANULE_FILTER_H
#define SIFT_GRANULE_FILTER_H

#include "core/host.h"
#include "col/codec/codec.h"
#include "core/par/portable.h"
#include "col/granule/granule.h"
#include "col/api/predicate.h"
#include "col/col.h"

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

extern bool sift_chunk_open_a(SiftArena *a, SiftErr *err, const SiftGranuleView *v, int idx, SiftChunk *c);
/* Does nothing a rewind of the arena does not: a worker closes a chunk by rewinding to the mark it took before opening it */
extern bool sift_chunk_close_a(SiftArena *a, SiftErr *err, SiftChunk *c);

extern bool sift_granule_ints_a(SiftArena *a, SiftErr *err, const SiftGranuleView *v, int col, int64 *out, bool *isnull);
extern bool sift_granule_f8_a(SiftArena *a, SiftErr *err, const SiftGranuleView *v, int col, double *out, bool *isnull);
extern bool sift_granule_strs_a(SiftArena *a, SiftErr *err, const SiftGranuleView *v, int col, SiftStrCell *out);
/* *coded: the chunk is a dictionary of strings and codes, isnull and *dict are set; false: nothing is written */
extern bool sift_granule_str_codes_a(SiftArena *a, SiftErr *err, const SiftGranuleView *v, int col, uint32 *codes, bool *isnull, SiftGranuleDict *dict, bool *coded);
extern bool sift_granule_tags_a(SiftArena *a, SiftErr *err, const SiftGranuleView *v, int col, uint8 *tag);
extern bool sift_granule_chunk_len_a(SiftArena *a, SiftErr *err, const SiftGranuleView *v, int col, int *len);
extern bool sift_granule_nonnull_rows_a(SiftArena *a, SiftErr *err, const SiftGranuleView *v, int col, uint16 *out, uint16 cap, uint16 *count);

extern bool sift_granule_point_ints_a(SiftArena *a, SiftErr *err, const SiftGranuleView *v, int col, const uint16 *rows, uint16 nrows, int64 *out, bool *isnull);
extern bool sift_granule_point_f8_a(SiftArena *a, SiftErr *err, const SiftGranuleView *v, int col, const uint16 *rows, uint16 nrows, double *out, bool *isnull);
extern bool sift_granule_point_strs_a(SiftArena *a, SiftErr *err, const SiftGranuleView *v, int col, const uint16 *rows, uint16 nrows, SiftStrCell *out);
extern bool sift_granule_point_str_codes_a(SiftArena *a, SiftErr *err, const SiftGranuleView *v, int col, const uint16 *rows, uint16 nrows, uint32 *codes, bool *isnull,
										   SiftGranuleDict *dict, bool *coded);
/* *valid: the row holds a value, *p and *len are its string */
extern bool sift_granule_point_str_a(SiftArena *a, SiftErr *err, const SiftGranuleView *v, int col, uint16 row, const char **p, uint32 *len, bool *valid);
extern bool sift_granule_point_tag_a(SiftArena *a, SiftErr *err, const SiftGranuleView *v, int col, uint16 row, uint8 *tag);

typedef enum SiftCfiltResult
{
	SIFT_CFILT_ALL_FALSE,		/* no row passes: out_mask is not written */
	SIFT_CFILT_ALL_TRUE,		/* every row of the granule passes: out_mask is not written */
	SIFT_CFILT_BITS,			/* out_mask holds the rows */
	SIFT_CFILT_UNSUPPORTED		/* the chunk or the predicate is one the decoder must take */
} SiftCfiltResult;

/* The rows of the dictionary of a part (or of a granule) that satisfy a predicate: a bit for each code, and the bit past the last (a clamp for a code that is not one) is 0 */
typedef struct SiftDictPredCache
{
	uint32		dict_n;
	uint32		n_matches;		/* 0 with n_maybe 0: no row of the part can pass */
	uint32		n_maybe;		/* an extended predicate (SIFT_COLOP_IS_EXT): the codes the stored bytes cannot decide, bits of maybe_bits; the matches of bits are exact */
	uint32		min_match;
	uint32		max_match;
	bool		is_contiguous;	/* the matches are min_match .. max_match, as they are for a comparison and a prefix of the sorted dictionary */
	bool		is_all;
	uint32		nwords64;
	uint64	   *bits;
	uint64	   *maybe_bits;		/* NULL unless the predicate is an extended one */
} SiftDictPredCache;

/* The cache of a string predicate over a dictionary of n strings in byte order (off: n + 1 offsets into bytes) */
extern SiftDictPredCache *sift_dict_pred_prepare(const SiftColPred *p, uint32 n, const uint32 *off, const char *bytes);

/* A needle of a string predicate as the bytes the table of symbols of a part codes it to (a prefix: the codes of the part of it that its continuations cannot change, and the bytes of it they stand for) */
typedef struct SiftFsstNeedle
{
	uint8	   *enc;
	uint32		elen;
	uint32		raw;
} SiftFsstNeedle;

/* An IN list of the needles as a set: the lengths the coded needles have and a table of their hashes, so that a chunk is read once for all of them */
typedef struct SiftFsstHashSlot
{
	uint32		hash;
	uint32		idx;			/* 1 + the needle; 0: empty */
} SiftFsstHashSlot;

/* The needles of a predicate (an equality, an IN list or a prefix) over the table of symbols of a part, made once for the part: the chunks of a part share the table */
typedef struct SiftFsstPredCache
{
	const struct SiftFsst *fsst;
	int			n;
	SiftFsstNeedle *needles;
	uint32		min_elen;
	uint32		max_elen;
	uint64		len_mask;		/* bit L: some needle is L coded bytes long (L < 64) */
	bool		has_long;		/* some needle is 64 or more coded bytes long */
	SiftFsstHashSlot *ht;		/* an IN or NOT IN list of more than 4 needles: open addressing, ht_mask + 1 slots; else NULL */
	uint32		ht_mask;
} SiftFsstPredCache;

/* A chunk of SIFT_CENC_STR_FSST opened for a filter: the table, the coded lengths as a cascade, and (sift_fsst_chunk_offsets) as a list with the offset of each string in the coded bytes */
typedef struct SiftFsstChunk
{
	const struct SiftFsst *t;
	struct SiftFsst *own;		/* the table of the chunk when it keeps one */
	SiftCc	   *lens;
	const uint8 *coded;			/* the coded strings, one after the other */
	uint32		coded_bytes;
	uint32		raw_bytes;		/* what they decode to */
	int64	   *clen;			/* NULL until sift_fsst_chunk_offsets / _for */
	uint32	   *off;			/* nn + 1 */
	const uint32 *checkpoint;
	uint64		frame_ready;	/* bit fr set: checkpoint frame fr's clen/off are decoded */
	bool		all_offsets;	/* true when all nn offsets were decoded */
} SiftFsstChunk;

extern bool sift_fsst_chunk_open(const SiftChunk *c, SiftFsstChunk *f);
extern void sift_fsst_chunk_close(SiftFsstChunk *f);

typedef struct SiftCfiltPred
{
	const SiftColDef *def;
	const SiftColPred *pred;
	bool		nulltest;		/* IS NULL, IS NOT NULL */
	bool		key_exists;		/* SIFT_COLOP_KEY_EXISTS */
	bool		numeric;		/* ct: the predicate as a test of the keys of the leaf */
	SiftCTest	ct;
	bool		str;
	bool		utf8_ic;		/* SIFT_COLOP_ICONTAINS on a non-C UTF-8 collation */
	const SiftDictPredCache *part;	/* of the dictionary of the part of the leaf, when the scan has made it */
	const SiftFsstPredCache *fsst_part;	/* of the table of symbols of the part of the leaf, when the scan has made it */
} SiftCfiltPred;

/* Whether the predicate can run on a chunk as it is stored; false: the scan decodes the leaf for it */
extern bool sift_cfilt_compile(SiftCfiltPred *cp, const SiftColDef *def, const SiftColPred *p);

/* What the filters of strings keep of the strings they decode, for the view of the same granule (col/granule/cfilt/ffi.h) */
typedef struct SiftStrMemo SiftStrMemo;

/* The rows of the granule that pass; out_mask: SIFT_GRANULE_ROWS / 64 words */
#define SIFT_CFILT_WORDS		(SIFT_GRANULE_ROWS / 64)
extern SiftCfiltResult sift_granule_filter_compressed(const SiftGranuleView *v, const SiftCfiltPred *cp, uint64 *out_mask);

/*
 * The same for the rows in live (SIFT_CFILT_WORDS words; NULL: all of them) that an earlier predicate left: the result is right for those rows (ALL_FALSE: none of them passes, ALL_TRUE: all of them
 * pass), the bits of the others are not defined, and a chunk of strings decodes and tests the live rows only when they are few.
 */
extern SiftCfiltResult sift_granule_filter_compressed_live(const SiftGranuleView *v, const SiftCfiltPred *cp, const uint64 *live, uint64 *out_mask);

/*
 * Extended compressed filter: when recheck_mask != NULL and a dictionary predicate has uncertain entries (n_maybe > 0) hit by live rows, emits exact matches in out_mask and uncertain rows in
 * recheck_mask (setting *has_recheck = true) instead of returning SIFT_CFILT_UNSUPPORTED.
 */
extern SiftCfiltResult sift_granule_filter_compressed_live_ex(const SiftGranuleView *v, const SiftCfiltPred *cp, const uint64 *live, uint64 *out_mask, uint64 *recheck_mask, bool *has_recheck);

/*
 * On a worker (core/par/portable.h): the sift_granule_filter_in of a granule whose live rows (NULL: all) are filtered into *res. false, with err filled: a damaged chunk or an arena that is full (the leader
 * filters the granule); the arena holds what the memo keeps and is rewound by the caller.
 */
extern bool sift_granule_filter_compressed_live_a(SiftArena *a, SiftErr *err, SiftStrMemo *memo, const SiftGranuleView *v, const SiftCfiltPred *cp, const uint64 *live, uint64 *out_mask, SiftCfiltResult *res);

#ifdef SIFT_TESTING
extern void sift_cfilt_shm_ensure(void);
#endif

#endif	/* SIFT_GRANULE_FILTER_H */
