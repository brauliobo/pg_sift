#ifndef SIFT_GRANULE_FILTER_H
#define SIFT_GRANULE_FILTER_H
#include "core/host.h"
#include "col/codec/codec.h"
#include "core/par/portable.h"
#include "col/granule/granule.h"
#include "col/col.h"
#define SIFT_GRANULE_BYTES_MAX	((uint64) MaxAllocSize / 4)
#define SIFT_FSST_CHECKPOINT_ROWS 256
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
extern void sift_chunk_close(SiftChunk *c);
extern uint32 sift_chunk_validity_len(const SiftChunkRef *ref, int nrows);
extern uint16 sift_chunk_nonnull_rows(const SiftChunkRef *ref, const char *p, uint32 len, int nrows, uint16 *out, uint16 cap);
extern const uint64 *sift_chunk_exc_mask(const SiftChunk *c);
extern void sift_chunk_f8(const SiftChunk *c, int k0, int k1, double *out);
extern void sift_chunk_f8_sel(const SiftChunk *c, const uint32 *idx, int m, double *out);
extern void sift_fsst_chunk_range(const SiftChunk *c, int k0, int k1, const char **out, uint32 *len, void **own);
extern void sift_chunk_strs(const SiftChunk *c, int k0, int k1, const char **p, uint32 *len);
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
extern bool sift_chunk_framed(const SiftChunk *c);
extern int	sift_put_cc_ints(StringInfo s, const int64 *vals, int n, const SiftChunkOpts *opt);
extern void sift_alp_put(StringInfo s, const StringInfoData *blob, const double *vals, const int64 *keys, int nn, uint32 npatch);
extern void sift_chunk_put(StringInfo body, const SiftColIn *col, int n, SiftChunkRef *ref, const SiftChunkOpts *opt);
extern void sift_chunk_put_tids(StringInfo s, const uint64 *tid, int n, SiftChunkRef *ref, const SiftChunkOpts *opt);
extern bool sift_promo_infer(const SiftColIn *col, int n, const SiftDictEnc *dict, SiftColPromo *out);
extern void sift_promo_zone(const SiftColPromo *pm, const SiftColIn *col, int n, SiftZone *z);
extern void sift_promo_strs(const SiftChunk *c, int k0, int k1, const char **p, uint32 *len);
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
extern void sift_cc_policy_tier(SiftCcPolicy *pol, SiftCompressTier tier, int alg);
extern uint32 sift_part_dict_max(uint64 nn);
extern SiftDictEnc *sift_dict_enc_build(const SiftColIn *col, int n);
extern bool sift_chunk_open_a(SiftArena *a, SiftErr *err, const SiftGranuleView *v, int idx, SiftChunk *c);
extern bool sift_chunk_close_a(SiftArena *a, SiftErr *err, SiftChunk *c);
extern bool sift_granule_ints_a(SiftArena *a, SiftErr *err, const SiftGranuleView *v, int col, int64 *out, bool *isnull);
extern bool sift_granule_f8_a(SiftArena *a, SiftErr *err, const SiftGranuleView *v, int col, double *out, bool *isnull);
extern bool sift_granule_strs_a(SiftArena *a, SiftErr *err, const SiftGranuleView *v, int col, SiftStrCell *out);
extern bool sift_granule_str_codes_a(SiftArena *a, SiftErr *err, const SiftGranuleView *v, int col, uint32 *codes, bool *isnull, SiftGranuleDict *dict, bool *coded);
extern bool sift_granule_tags_a(SiftArena *a, SiftErr *err, const SiftGranuleView *v, int col, uint8 *tag);
extern bool sift_granule_chunk_len_a(SiftArena *a, SiftErr *err, const SiftGranuleView *v, int col, int *len);
extern bool sift_granule_nonnull_rows_a(SiftArena *a, SiftErr *err, const SiftGranuleView *v, int col, uint16 *out, uint16 cap, uint16 *count);
extern bool sift_granule_point_ints_a(SiftArena *a, SiftErr *err, const SiftGranuleView *v, int col, const uint16 *rows, uint16 nrows, int64 *out, bool *isnull);
extern bool sift_granule_point_f8_a(SiftArena *a, SiftErr *err, const SiftGranuleView *v, int col, const uint16 *rows, uint16 nrows, double *out, bool *isnull);
extern bool sift_granule_point_strs_a(SiftArena *a, SiftErr *err, const SiftGranuleView *v, int col, const uint16 *rows, uint16 nrows, SiftStrCell *out);
extern bool sift_granule_point_str_codes_a(SiftArena *a, SiftErr *err, const SiftGranuleView *v, int col, const uint16 *rows, uint16 nrows, uint32 *codes, bool *isnull,
										   SiftGranuleDict *dict, bool *coded);
extern bool sift_granule_point_str_a(SiftArena *a, SiftErr *err, const SiftGranuleView *v, int col, uint16 row, const char **p, uint32 *len, bool *valid);
extern bool sift_granule_point_tag_a(SiftArena *a, SiftErr *err, const SiftGranuleView *v, int col, uint16 row, uint8 *tag);
typedef enum SiftCfiltResult
{
	SIFT_CFILT_ALL_FALSE,		/* no row passes: out_mask is not written */
	SIFT_CFILT_ALL_TRUE,		/* every row of the granule passes: out_mask is not written */
	SIFT_CFILT_BITS,			/* out_mask holds the rows */
	SIFT_CFILT_UNSUPPORTED		/* the chunk or the predicate is one the decoder must take */
} SiftCfiltResult;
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
extern SiftDictPredCache *sift_dict_pred_prepare(const SiftColPred *p, uint32 n, const uint32 *off, const char *bytes);
typedef struct SiftFsstNeedle
{
	uint8	   *enc;
	uint32		elen;
	uint32		raw;
} SiftFsstNeedle;
typedef struct SiftFsstHashSlot
{
	uint32		hash;
	uint32		idx;			/* 1 + the needle; 0: empty */
} SiftFsstHashSlot;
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
extern bool sift_cfilt_compile(SiftCfiltPred *cp, const SiftColDef *def, const SiftColPred *p);
typedef struct SiftStrMemo SiftStrMemo;
#define SIFT_CFILT_WORDS		(SIFT_GRANULE_ROWS / 64)
extern SiftCfiltResult sift_granule_filter_compressed(const SiftGranuleView *v, const SiftCfiltPred *cp, uint64 *out_mask);
extern SiftCfiltResult sift_granule_filter_compressed_live(const SiftGranuleView *v, const SiftCfiltPred *cp, const uint64 *live, uint64 *out_mask);
extern SiftCfiltResult sift_granule_filter_compressed_live_ex(const SiftGranuleView *v, const SiftCfiltPred *cp, const uint64 *live, uint64 *out_mask, uint64 *recheck_mask, bool *has_recheck);
extern bool sift_granule_filter_compressed_live_a(SiftArena *a, SiftErr *err, SiftStrMemo *memo, const SiftGranuleView *v, const SiftCfiltPred *cp, const uint64 *live, uint64 *out_mask, SiftCfiltResult *res);
#ifdef SIFT_TESTING
extern void sift_cfilt_shm_ensure(void);
#endif
#include "core/cpu.h"
#include "col/granule/cfilt/kern.h"
#include "col/ffi.h"
typedef struct SiftCfSimdOps
{
	void		(*range_w8) (const uint8 *p, uint32 n, uint8 a, uint8 span, uint64 *out);
	uint32		(*range_hpack) (const uint8 *packed, uint32 bits, uint32 n, uint32 a, uint32 span, uint64 *out);
	uint32		(*bitmap_hpack) (const uint8 *packed, uint32 bits, uint32 n, const uint64 *bm, uint64 lim, uint64 *out);
	uint32		(*set_hpack) (const uint8 *packed, uint32 bits, uint32 n, const uint32 *vals, uint32 nset, uint64 *out);
	void		(*vblock_set) (const uint8 *src, uint32 W, uint32 rows, const uint32 *vals, uint32 nset, uint64 *out);
	void		(*vblock_bitmap) (const uint8 *src, uint32 W, uint32 rows, const uint64 *bm, uint64 lim, uint64 *out);
} SiftCfSimdOps;
extern const SiftCfSimdOps *sift_cf_simd;
extern const SiftCfSimdOps *sift_cf_simd_for(SiftSimdLevel level);
extern void sift_cf_simd_init(void);
typedef struct SiftCfCcStats
{
	uint64		node[10];		/* by node tag of the codec (SIFT_CCN_*), the root under its wrappers */
	uint64		declined;
} SiftCfCcStats;
extern _Thread_local SiftCfCcStats sift_cf_cc_stats;
extern bool sift_cf_cc_filter(const SiftCc *cc, const SiftCfTest *t, uint64 *dense);
extern bool sift_cf_cc_filter_a(SiftArena *a, SiftErr *err, const SiftCc *cc, const SiftCfTest *t, uint64 *dense, bool *handled);
/*
 * The bits of the rows of a string chunk that pass a <>, LIKE '%lit%', ILIKE '%lit%' or NOT LIKE '%lit%' predicate, for the values of dense_live (a bit for each value of the chunk, live_nn of them set;
 * NULL: all): the strings of the others are not decoded or tested and their bits are not defined; the chunks of strings that sit in the bytes of the record are tested in place and allocate nothing, and
 * a block or a FSST chunk keeps what it decoded in the memo (the live strings of a FSST chunk are decoded alone when they are few). false: the predicate or the chunk is one the caller decodes row by row.
 */
extern bool sift_cfstr_bits_live(const SiftCfiltPred *cp, const SiftChunk *c, const uint64 *dense_live, uint32 live_nn, uint64 *dense);
/*
 * The strings a filter decoded whole (a block or a FSST chunk) are kept for the view of the same granule. A memo is the leader's (sift_cfstr_memo_open makes it in cx, and it is gone when cx is reset or
 * deleted; the functions without _in find it, and only on the backend thread) or a worker's: a SiftStrMemo the worker owns, zeroed, passed to the *_in and *_a functions, whose strings are the arena's, so a worker zeroes it whenever it
 * rewinds the arena. sift_cfstr_memo_strs_in gives the strings of the rows (ascending; NULL: the first nrows rows) of column col of v from the memo, false when the filter kept nothing for the column.
 */
#define SIFT_STR_MEMO_MAX	8
typedef struct SiftStrMemoEnt
{
	const char *rec;
	int			col;
	const uint32 *offs;
	const char *bytes;
	const uint64 *live;			/* the ranks that were decoded (the others are empty in offs), NULL: all */
} SiftStrMemoEnt;
struct SiftStrMemo
{
	MemoryContext cx;			/* the strings are chunks of cx; NULL: they are the arena's */
	int			n;
	SiftStrMemoEnt e[SIFT_STR_MEMO_MAX];
};
extern void sift_cfstr_memo_open(MemoryContext cx);
extern SiftStrMemo *sift_cfstr_memo_active(void);
extern bool sift_cfstr_memo_strs_in(const SiftStrMemo *m, const SiftGranuleView *v, int col, const uint16 *rows, uint16 nrows, SiftStrCell *out);
extern bool sift_cfstr_bits_live_in(SiftStrMemo *m, const SiftCfiltPred *cp, const SiftChunk *c, const uint64 *dense_live, uint32 live_nn, uint64 *dense);
extern bool sift_cfstr_bits_live_a(SiftArena *a, SiftErr *err, SiftStrMemo *m, const SiftCfiltPred *cp, const SiftChunk *c, const uint64 *dense_live, uint32 live_nn, uint64 *dense, bool *handled);
#include "postgres.h"
#include "utils/relcache.h"
#define SIFT_DICT_KIND_SHIFT		12
#define SIFT_DICT_NCHUNKS_MASK		0x0FFFu
#define SIFT_DICT_PACK_NC(kind, nc)	((uint16) (((uint16) (kind) << SIFT_DICT_KIND_SHIFT) | ((nc) & SIFT_DICT_NCHUNKS_MASK)))
typedef struct SiftDictsEntry
{
	uint16		col;
	uint16		nchunks;			/* SIFT_DICT_PACK_NC */
	uint32		n;
	uint64		off;
	uint64		len;
} SiftDictsEntry;
StaticAssertDecl(sizeof(SiftDictsEntry) == 24, "SiftDictsEntry must be 24 bytes");
struct SiftFsst;
typedef struct SiftPartCodecs
{
	MemoryContext cx;
	int			ncols;
	int			nentries;		/* the columns with raw bytes: the entries these add to SEC_DICTS */
	struct SiftFsst **fsst;
	void	  **cdict;
	uint8	  **raw;
	uint32	   *rawlen;
} SiftPartCodecs;
extern SiftPartCodecs *sift_part_codecs_train(const SiftRows *rows, SiftCompressTier tier, SiftDictEnc *const *dicts, const SiftColPromo *promos, const SiftPartDicts *adopt);
static inline uint32
sift_part_granule_hdrlen(const SiftPart *part)
{
	return offsetof(SiftGranuleHeader, chunks) + (part->hdr.ncols + 1) * sizeof(SiftChunkRef);
}
struct SiftColStatsBuilder;
struct SiftMStatsBuilder;
struct SiftAggTotalsBuilder;
typedef struct SiftGranuleSummaryState
{
	FullTransactionId pmin;
	FullTransactionId pmax;
	bool		unfrozen;
	SiftPartBuf *range_zones;
	SiftPartBuf *tstride;
	SiftPartBuf *excs;
	SiftPartBuf *vers;
	struct SiftColStatsBuilder *col_stats;
	struct SiftMStatsBuilder *mstats;
	struct SiftAggTotalsBuilder *agg_totals;
	uint64		comp_bytes;
} SiftGranuleSummaryState;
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
extern bool sift_vers_v2_encode(const SiftRowVer *rows, uint64 nrows, char **out_buf, uint64 *out_len);
extern const char *sift_vers_v2_validate_hdr(const void *hdr_bytes, uint64 sec_len, uint64 expect_rows, SiftVersV2Hdr *out_hdr);
extern const char *sift_vers_v2_validate(const void *sec, uint64 len, uint64 expect_rows);
extern bool sift_vers_v2_decode_slice(const SiftRowVer *palette, uint32 palette_n, uint8 bit_width,
									  const uint8 *packed_bytes, uint32 bit_off, uint32 nrows, SiftRowVer *out);
extern bool sift_vers_v2_maybe_compact(bool allow_compact, SiftPartBuf *vers, uint32 *fmt21_flags);
struct SiftColIn;
struct SiftPart;
struct SiftRows;
typedef struct SiftRangeZone
{
	uint32		granule;
	uint16		col;
	uint16		pad;
	uint32		type;
	uint32		nvalues;
	int64		min[2];
	int64		max[2];
} SiftRangeZone;
StaticAssertDecl(sizeof(SiftRangeZone) == 48, "range zone must be 48 bytes");
extern Oid *sift_range_zone_types(Relation rel, const struct SiftRows *rows);
extern const SiftRangeZone *sift_range_zone_read(Relation rel, const struct SiftPart *part, int *n);
static inline const SiftVariantExcEntry *
sift_exc_entries(const SiftExcHeader *h)
{
	return (const SiftVariantExcEntry *) ((const char *) h + sizeof(SiftExcHeader) + SIFT_EXC_MASK_BYTES(h));
}
#endif	/* SIFT_GRANULE_FILTER_H */
