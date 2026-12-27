#ifndef SIFT_GRANULE_H
#define SIFT_GRANULE_H
#include "core/host.h"
#include "core/scan_types.h"
#include "core/sift.h"
#include "agg/vec.h"
#include "col/ffi.h"
#include "col/f2/part/format.h"
#define SIFT_TSTRIDE_ROWS		256
typedef struct SiftTimeStride
{
	int64		time_min;
	int64		time_max;
} SiftTimeStride;
StaticAssertDecl(sizeof(SiftTimeStride) == 16, "SiftTimeStride is 16 bytes");
typedef struct SiftTStrideHeader
{
	uint32		ngranules;
	uint32		total_strides;
} SiftTStrideHeader;
static inline const char *
sift_tstride_check(const char *sec, uint64 len, uint32 ngranules)
{
	SiftTStrideHeader h;
	uint32		prev = 0;
	if (len < sizeof(h))
		return "the time strides are shorter than their header";
	memcpy(&h, sec, sizeof(h));
	if (h.ngranules != ngranules || len != MAXALIGN(sizeof(h) + ((uint64) h.ngranules + 1) * sizeof(uint32)) + (uint64) h.total_strides * sizeof(SiftTimeStride))
		return "the time strides are not of the granules of the part";
	for (uint64 g = 0; g < (uint64) h.ngranules + 1; g++)
	{
		uint32		off;
		memcpy(&off, sec + sizeof(h) + g * sizeof(off), sizeof(off));
		if (off < prev || off > h.total_strides || (g == 0 && off != 0) || (g == h.ngranules && off != h.total_strides))
			return "the time strides of the granules do not ascend from 0 to their total";
		prev = off;
	}
	return NULL;
}
#define SIFT_GRANULE_MAGIC		0x47524E32U		/* "GRN2" */
#define SIFT_COL_TID_IDX		0
#define SIFT_GDESC_ALL_FROZEN	(UINT32_C(1) << 0)
#define SIFT_GDESC_HAS_PREAGG	(UINT32_C(1) << 1)
#define SIFT_GDESC_SINGLE_XACT	(UINT32_C(1) << 4)	/* every row was inserted by one transaction (min_xid) at one command (single_cmin): the granule keeps no bytes in SEC_VERS */
typedef struct SiftGranuleDesc
{
	uint64		data_off;
	uint32		data_len;
	uint16		nrows;
	uint16		flags;
	uint32		crc32c;			/* of the granule header and its chunk table */
	uint32		single_cmin;	/* SIFT_GDESC_SINGLE_XACT: the command of every row; else 0 */
	FullTransactionId min_xid;
	FullTransactionId max_xid;
	uint64		tid_min;
	uint64		tid_max;
	uint64		row_base;
} SiftGranuleDesc;
StaticAssertDecl(sizeof(SiftGranuleDesc) == 64, "SiftGranuleDesc must be 64 bytes");
typedef enum SiftCompressTier
{
	SIFT_TIER_HOT_SLAB = 0,
	SIFT_TIER_HOT_L0 = 1,
	SIFT_TIER_WARM_L1 = 2,		/* parts of level 1: every codec, the codec of a chunk chosen by what it saves */
	SIFT_TIER_COLD_L2 = 3		/* parts of level 2: as warm, and the chunks that a codec wraps are wrapped in zstd, written once and read rarely */
} SiftCompressTier;
typedef enum SiftChunkEnc
{
	SIFT_CENC_TID_DELTA = 1,	/* retired: the _tid of every granule is SIFT_CENC_TID_BLOCK */
	SIFT_CENC_INT_FOR = 2,
	SIFT_CENC_INT_DELTA = 3,
	SIFT_CENC_INT_CONST = 4,
	SIFT_CENC_DICT_CODE = 5,	/* a dictionary (its own, or the part's with SIFT_ENC_PART_DICT) and the codes as a cascade */
	SIFT_CENC_STR_INLINE = 6,	/* the strings as they are, behind their offsets (the lightweight tiers) */
	SIFT_CENC_FLOAT_RAW = 7,
	SIFT_CENC_LIST_LEN = 8,		/* the lengths of arrays: 64-row blocks with the first element of each (SiftArrayLayout) */
	SIFT_CENC_ALL_NULL = 9,
	SIFT_CENC_BOOL_BITS = 10,	/* a bit per value */
	SIFT_CENC_NUM64 = 11,		/* numeric(p <= 18, s): the scale and the cascade of the scaled int64 */
	SIFT_CENC_NUM128 = 12,		/* numeric(p <= 38, s): SiftI128 as it is, or its two halves as cascades, or a dictionary */
	SIFT_CENC_UUID16 = 13,		/* the 16 bytes of a uuid */
	SIFT_CENC_INTERVAL16 = 14,	/* SiftInterval16 as it is, or in halves */
	SIFT_CENC_RLE = 15,			/* runs */
	SIFT_CENC_ALP = 16,
	SIFT_CENC_STR_VIEW = 18,	/* SiftStrView of every value, the long ones in a heap behind them */
	SIFT_CENC_TID_BLOCK = 19,	/* _tid: a header (SiftTidBlockHeader) that names how the heap blocks are held (steps, a dictionary, frames of 128 rows), the blocks, the offsets of the rows as a cascade */
	SIFT_CENC_FLOAT_BSS = 20,	/* doubles with the bytes of each value split into planes, which LZ4 or zstd wraps */
	SIFT_CENC_STR_FSST = 21,	/* strings in a table of symbols of 1 to 8 bytes, each string apart */
	SIFT_CENC_STR_BLOCK = 22,	/* strings as the codec's list: the lengths as a cascade and the bytes wrapped when that pays */
	SIFT_CENC_FIXED16 = 23,		/* 16-byte values (SiftI128, SiftInterval16) as the cascades of their two halves */
	SIFT_CENC_KEY_PRESENT = 24,	/* a leaf that holds no value, only that the key of a jsonb document is there: its validity is the answer (a value reads as 1) */
	SIFT_CENC_ALP_RD = 25,		/* doubles split into a left part of 16 bits or fewer (at most 8 distinct, as codes) and the right bits, packed at their exact width */
	SIFT_CENC_STR_PROMO = 26	/* the text of an astext leaf that is, but for a few rows, one canonical type (SiftColPromo): the values as that type's chunk, the other rows as text */
} SiftChunkEnc;
typedef enum SiftPromoKind
{
	SIFT_PROMO_NONE = 0,
	SIFT_PROMO_BOOL = 1,		/* true, false */
	SIFT_PROMO_INT64 = 2,		/* an integer of at most 18 digits */
	SIFT_PROMO_NUM64 = 3,		/* a decimal of exactly `param` fractional digits (1..9), at most 18 digits in all */
	SIFT_PROMO_DATE = 5,		/* YYYY-MM-DD, held as the days since 1970-01-01 */
	SIFT_PROMO_TIMESTAMPTZ = 6,	/* YYYY-MM-DD[T ]HH:MM:SS[.fff[fff]](Z|+00:00), held as microseconds since 1970-01-01; `param` fractional digits (0, 3 or 6) */
	SIFT_PROMO_FLOAT64 = 7,		/* a number of any digits that is the shortest text of the double it is, held as that double (as an integer that orders as it does): the decimals NUM64 cannot hold */
	SIFT_PROMO_PREFIX_INT = 8	/* a short ASCII prefix and a decimal number, the number held as an integer and the prefix said once in the chunk (col/granule/promo_prefix.c) */
} SiftPromoKind;
typedef struct SiftColPromo
{
	uint16		col;			/* the column of the part (0 in a chunk) */
	uint8		kind;			/* SiftPromoKind */
	uint8		flags;			/* SIFT_PROMO_FLAG_* */
	uint8		param;			/* NUM64: the scale; TIMESTAMPTZ: the fractional digits */
	uint8		orig_tag;		/* SIFT_COLTAG_* the rows that are of the type carry (a number, a boolean, a string) */
	uint16		reserved;
} SiftColPromo;
StaticAssertDecl(sizeof(SiftColPromo) == 8, "SiftColPromo must be 8 bytes");
#define SIFT_SCHEMA_EXT_PROMO		UINT16_C(0x0100)	/* uint16 npromo, padded to 8 bytes, then SiftColPromo[npromo] ascending by col */
#define SIFT_SCHEMA_EXT_ATTNUM		UINT16_C(0x0400)	/* padded to 8 bytes, then SiftPartColIdentity[ncols]: the attribute each column of the part holds (a sift_table part) */
typedef struct SiftPartColIdentity
{
	int16		attnum;
	uint8		phys_kind;
	uint8		phys_hint;
	uint8		phys_scale;
	uint8		flags;
	uint16		path_hash16;
} SiftPartColIdentity;
StaticAssertDecl(sizeof(SiftPartColIdentity) == 8, "SiftPartColIdentity must be 8 bytes");
#define SIFT_ENC_MASK			UINT16_C(0x00FF)
#define SIFT_ENC_NULL_SPARSE	UINT16_C(0x0100)	/* the rows without a value are a list of 16-bit indexes, not a bit per row */
#define SIFT_ENC_PART_DICT		UINT16_C(0x0200)	/* DICT_CODE: the strings are the dictionary of this column in SEC_DICTS of the part */
#define SIFT_ENC_NONNULL_SPARSE	UINT16_C(0x0400)	/* the rows with a value are a list of 16-bit indexes, not a bit per row: a column that is null but for a few rows */
#define SIFT_ENC_KEY_ALL_PRESENT UINT16_C(0x0800)	/* the key is on every row: no byte */
#define SIFT_ENC_KEY_ALL_ABSENT	UINT16_C(0x1000)	/* the key is on no row: no byte */
#define SIFT_ENC_KEY_EQ_VALID	UINT16_C(0x2000)	/* the key is on the rows that have a value, and on no other: no byte */
#define SIFT_ENC_KEY_HAS_MASK	UINT16_C(0x4000)	/* a SiftKeyPresentHdr and the rows of the key follow the exceptions */
#define SIFT_ENC_KEY_ANY		(SIFT_ENC_KEY_ALL_PRESENT | SIFT_ENC_KEY_ALL_ABSENT | SIFT_ENC_KEY_EQ_VALID | SIFT_ENC_KEY_HAS_MASK)
/*
 * The body of a SIFT_ENC_FRAMED chunk (a STR_BLOCK or FLOAT_BSS of a sift_table part): the header, nframes + 1 offsets (uint32, from the end of the table, ascending), then the frames, each of
 * SIFT_FRAME_ROWS nonnull values (the last the rest) coded and compressed by itself, so that a value is read by inflating its frame and not the whole chunk.
 */
typedef struct SiftChunkFrameHdr
{
	uint32		nframes;
	uint32		frame_rows;		/* SIFT_FRAME_ROWS */
} SiftChunkFrameHdr;
StaticAssertDecl(sizeof(SiftChunkFrameHdr) == 8, "SiftChunkFrameHdr must be 8 bytes");
typedef enum SiftKeyPresentMode
{
	SIFT_KP_ARRAY16 = 1,		/* the rows with the key as ascending 16-bit indexes (while at most 1/16 of the rows) */
	SIFT_KP_NEG_ARRAY16 = 2,	/* the rows without it (while at most 1/16 of the rows) */
	SIFT_KP_BITMAP = 3			/* a bit per row */
} SiftKeyPresentMode;
typedef struct SiftKeyPresentHdr
{
	uint16		mode;			/* SiftKeyPresentMode */
	uint16		count;			/* the indexes that follow (ARRAY16: the rows with the key, NEG_ARRAY16: the rows without it); the rows of the chunk for the bitmap */
	uint32		npresent;		/* the rows with the key */
} SiftKeyPresentHdr;
StaticAssertDecl(sizeof(SiftKeyPresentHdr) == 8, "SiftKeyPresentHdr must be 8 bytes");
#define SIFT_CHUNK_ALL_VALID	(UINT16_C(1) << 0)
#define SIFT_CHUNK_ALL_NULL		(UINT16_C(1) << 1)
#define SIFT_CHUNK_HAS_KINDS	(UINT16_C(1) << 2)
#define SIFT_CHUNK_COMPRESSED	(UINT16_C(1) << 3)
#define SIFT_CHUNK_HAS_OVERFLOW	(UINT16_C(1) << 4)
#define SIFT_CHUNK_ELEMS		(UINT16_C(1) << 5)
typedef struct SiftChunkRef
{
	uint32		off;			/* from the start of the granule record */
	uint32		len;
	uint16		enc;
	uint16		flags;
	uint32		nnonnull;
} SiftChunkRef;
StaticAssertDecl(sizeof(SiftChunkRef) == 16, "SiftChunkRef must be 16 bytes");
typedef struct SiftGranuleHeader
{
	uint32		magic;
	uint16		nrows;
	uint16		nchunks;		/* ncols + 1 */
	uint32		flags;
	uint32		pad;
	SiftChunkRef chunks[FLEXIBLE_ARRAY_MEMBER];
} SiftGranuleHeader;
StaticAssertDecl(offsetof(SiftGranuleHeader, chunks) == 16, "SiftGranuleHeader fixed prefix is 16 bytes");
typedef struct SiftColIn
{
	SiftCellKind kind;
	const int64 *i;
	const double *f;
	const char *const *s;
	const uint32 *slen;
	const bool *isnull;
	const uint8 *tag;			/* NULL, or per row the SIFT_COLTAG_* of a value the column cannot hold (the row is null: an overflow), of a JSON null, or the kind of a value it holds (a number or boolean in an astext leaf), kept in the exceptions of the chunk */
	uint8		hint;			/* SiftChunkHint */
	bool		key_leaf;		/* the leaf of a top-level key of a jsonb document: the chunk keeps on which rows the key exists (SIFT_ENC_KEY_*): a row has it when it holds a value or its tag says the key is there */
	uint8		scale;			/* of SIFT_CHINT_NUM64 */
	uint16		group1;
	const uint32 *eoff;
	const char *const *xpay;
	const uint32 *xplen;
	const uint32 *dcode;
	struct SiftDictEnc *pdict;
	bool		astext;			/* a STR column that is an astext leaf of a jsonb path: its text may be held as a type (promo) */
	const struct SiftColPromo *promo;	/* the type the part holds this column in, or NULL */
} SiftColIn;
typedef struct SiftGranuleIn
{
	int			nrows;
	int			ncols;
	const uint64 *tid;
	const SiftColIn *cols;
	FullTransactionId min_xid;
	FullTransactionId max_xid;
	uint64		row_base;
	bool		all_frozen;
	int			compress_alg;	/* SIFT_CC_ALG_LZ4 or _ZSTD: a chunk that shrinks by an eighth is wrapped; 0: none */
	SiftCompressTier tier;
	const struct SiftDictEnc *const *dicts;	/* per column, the dictionary of the part it is coded by, or NULL */
	const struct SiftFsst *const *part_fsst;	/* per column, the table of symbols the whole part is coded by, or NULL (the array too: none) */
	void *const *part_cdict;	/* per column, the zstd dictionary (sift_colz_zstd_create_cdict) the string bytes of the part are compressed with, or NULL (the array too: none) */
	bool		framed;			/* a part of a sift_table: the cold blocks of strings and split-bit doubles are framed (SIFT_ENC_FRAMED) */
	bool		framed_large;	/* Format 2.5 sift_col: frame large (>= 16 KB) string, float, and integer chunks for partial frame I/O */
} SiftGranuleIn;
extern FullTransactionId sift_xid_to_fxid(TransactionId xid);
extern SiftColIn sift_colin_slice(const SiftColIn *c, int from);
extern SiftGranuleDesc sift_granule_encode(StringInfo out, const SiftGranuleIn *in);
extern SiftGranuleDesc sift_granule_encode_buf(SiftPartBuf *out, const SiftGranuleIn *in);
typedef enum SiftDictKind
{
	SIFT_DICT_KIND_STR = 0,
	SIFT_DICT_KIND_FSST = 1,
	SIFT_DICT_KIND_ZSTD = 2
} SiftDictKind;
typedef struct SiftGranuleView
{
	const char *rec;
	uint32		len;
	const SiftGranuleHeader *hdr;
	const char *const *chunks;	/* optional per-chunk buffers [hdr->nchunks]; NULL: rec + hdr->chunks[idx].off */
	const struct SiftPartDicts *dicts;	/* the dictionaries of the part the granule is in, when a chunk is coded by them */
	Relation	dict_rel;
	const SiftPart *dict_part;
	const struct SiftPartDict *(*load_dict) (Relation rel, const SiftPart *part, int col, SiftDictKind kind);
} SiftGranuleView;
extern SiftGranuleView sift_granule_open(Relation rel, const char *rec, uint32 len, const SiftGranuleDesc *desc);
extern SiftGranuleView sift_granule_open_part(Relation rel, const SiftPart *part, const char *rec, uint32 len, const SiftGranuleDesc *desc);
extern void sift_granule_tids(const SiftGranuleView *v, uint64 *out);
extern void sift_granule_tids_head(const SiftGranuleView *v, int w, uint64 *out);
extern void sift_granule_ints(const SiftGranuleView *v, int col, int64 *out, bool *isnull);
extern void sift_granule_point_ints(const SiftGranuleView *v, int col, const uint16 *rows, uint16 nrows, int64 *out, bool *isnull);
extern void sift_granule_point_f8(const SiftGranuleView *v, int col, const uint16 *rows, uint16 nrows, double *out, bool *isnull);
extern void sift_granule_f8(const SiftGranuleView *v, int col, double *out, bool *isnull);
extern bool sift_granule_point_str(const SiftGranuleView *v, int col, uint16 row, const char **p, uint32 *len);
extern uint8 sift_granule_point_tag(const SiftGranuleView *v, int col, uint16 row);
extern int	sift_granule_tags(const SiftGranuleView *v, int col, uint8 *tag);
typedef bool (*SiftGranuleWideVisit) (const SiftGranuleView *v, int col, uint16 row, const char *ref, uint32 len, void *arg);
extern bool sift_granule_visit_wide(const SiftGranuleView *v, int c0, int c1, const bool *cols, int r0, int r1, SiftGranuleWideVisit visit, void *arg);
extern bool sift_key_row_present(bool isnull, uint8 tag);
extern uint16 sift_granule_nonnull_rows(const SiftGranuleView *v, int col, uint16 *out, uint16 cap);
extern uint16 sift_part_read_nonnull_rows(Relation rel, const SiftPart *part, const SiftGranuleDesc *gdesc, int col, uint16 *out, uint16 cap);
extern int	sift_granule_chunk_len(const SiftGranuleView *v, int col);
extern void sift_granule_decode_vec(const SiftGranuleView *v, int col, uint16 row_off, uint16 nrows, SiftVec *dst, const SiftVariantExcStream **exc_out);
typedef enum SiftMaskState
{
	SIFT_MASK_ALL_ZERO,
	SIFT_MASK_ALL_ONE,
	SIFT_MASK_BITS				/* out_mask holds the rows */
} SiftMaskState;
typedef struct SiftExcHeader
{
	uint16		n_entries;
	uint16		flags;			/* SIFT_EXC_MASKED, SIFT_EXC_KINDS_PACKED */
	uint32		payload_bytes;
} SiftExcHeader;
#define SIFT_EXC_MASK_WORDS		(SIFT_GRANULE_ROWS / 64)
#define SIFT_EXC_SPARSE_MAX		511
#define SIFT_EXC_MASKED			UINT16_C(1)
/* Every entry is a bare kind (no payload): the block is the header and the kind of each row of the chunk as a cascade of the codec (payload_bytes: its bytes), the entries and the mask are made when the chunk is opened */
#define SIFT_EXC_KINDS_PACKED	UINT16_C(1 << 1)
#define SIFT_EXC_MASK_BYTES(h)	(((h)->flags & SIFT_EXC_MASKED) ? SIFT_EXC_MASK_WORDS * 8 : 0)
typedef struct SiftChunk
{
	const SiftChunkRef *ref;
	const SiftGranuleView *view;
	int			idx;			/* the chunk of the granule: 0 is the _tid, column c is chunk c + 1 */
	uint16		enc;			/* ref->enc without the modifiers */
	uint8		owned;			/* SIFT_CHUNK_OWN_* */
	const char *raw;
	const uint8 *validity;		/* NULL: every row is valid (or none, with ALL_NULL) */
	const SiftExcHeader *exc;	/* NULL: no exceptions; the block as stored, or made of the packed kinds (exc_len is what the chunk holds of it) */
	uint32		exc_len;
	const SiftKeyPresentHdr *keyp;	/* NULL: no rows of a key are listed (SIFT_ENC_KEY_HAS_MASK); the list or the bitmap follows the header */
	const char *body;
	uint32		body_len;
	int			nrows;
	int			nnonnull;
} SiftChunk;
#define SIFT_CHUNK_OWN_EXC		UINT8_C(4)		/* exc is the block made of packed kinds */
extern const char *sift_granule_exc_payload(const SiftGranuleView *v, int col, int i, uint32 *len);
typedef struct SiftStrOwn
{
	void	   *a[3];
} SiftStrOwn;
/*
 * The rows of a column of one granule decoded batch after batch (sift_granule_decode_vec for each batch opens the chunk again, and decodes what it holds before the batch again): the chunk is
 * opened once and the state of the decode (the rank of the validity, the codec, a dictionary, the strings of a block) is kept. What a batch points to (string views, dst->dict, *exc_out) lives until
 * sift_vec_cursor_close. A cursor of the rows of a key (sift_vec_cursor_open_key_present) walks the list of rows once.
 */
typedef struct SiftGranVecCursor
{
	SiftChunk	chunk;
	SiftVecType vtype;
	MemoryContext cx;			/* the context it was opened in: what its batches decode lives there, whatever context the caller of a batch is in */
	bool		open;
	bool		prepared;
	bool		windowed;		/* one batch is asked of the cursor (sift_granule_decode_vec): the strings of the range are decoded, not those of the granule */
	uint8		keyp_const;		/* 0: the chunk says; 1: no row has the key; 2: every row has it */
	int			rank_word;
	int			rank_sum;
	uint32		keyp_idx;
	struct SiftCc *cc;
	SiftGranuleDict dict;
	bool		dict_ready;
	uint32	   *dict_codes;
	double	   *alp_all;
	const char **str_p;			/* all the strings of a block, a symbol-table or a dictionary chunk */
	uint32	   *str_len;
	SiftStrOwn	str_own;
	SiftVariantExcStream *exc;
	uint64	   *exc_mask_own;
	void	   *num;			/* the values of one batch */
	const char **batch_p;
	uint32	   *batch_len;
} SiftGranVecCursor;
extern void sift_vec_cursor_open(const SiftGranuleView *v, int col, SiftVecType vtype, SiftGranVecCursor *cur);
extern void sift_vec_cursor_decode(SiftGranVecCursor *cur, uint32 row_off, uint16 nrows, SiftVec *dst, const SiftVariantExcStream **exc_out);
extern void sift_vec_cursor_open_key_present(const SiftGranuleView *v, int col, SiftGranVecCursor *cur);
extern SiftMaskState sift_vec_cursor_key_present(SiftGranVecCursor *cur, uint16 row_off, uint16 nrows, uint64 *out_mask);
extern void sift_vec_cursor_close(SiftGranVecCursor *cur);
/* The lengths of an array column as the layout the array kernels read (one block of 64 parent rows after the other), an empty one when no row holds an array; false when the chunk holds no lengths */
extern bool sift_granule_array_layout(const SiftGranuleView *v, int col, SiftArrayLayout *out);
extern bool sift_granule_array_layout_valid(const SiftGranuleView *v, int col, SiftArrayLayout *out, uint64 *doc_valid);
extern void sift_array_layout_from_lengths(const int64 *len, const bool *isnull, uint32 n, SiftArrayLayout *out);
typedef struct SiftStrCell
{
	const char *p;
	uint32		len;
	bool		isnull;
} SiftStrCell;
extern void sift_granule_strs(const SiftGranuleView *v, int col, SiftStrCell *out);
extern void sift_granule_point_strs(const SiftGranuleView *v, int col, const uint16 *rows, uint16 nrows, SiftStrCell *out);
extern bool sift_granule_point_str_codes(const SiftGranuleView *v, int col, const uint16 *rows, uint16 nrows, uint32 *codes, bool *isnull, SiftGranuleDict *dict);
extern uint32 sift_granule_dict_code(int64 v, const SiftGranuleDict *d);
extern bool sift_granule_str_codes(const SiftGranuleView *v, int col, uint32 *codes, bool *isnull, SiftGranuleDict *dict);
extern bool sift_granule_str_codes_runs(const SiftGranuleView *v, int col, const uint32 (*runs)[2], int nruns,
										uint32 *codes, uint64 *valid, SiftGranuleDict *dict);
struct SiftF2KllCols;
typedef struct SiftGranuleSource
{
	uint64 gen;
	uint32 count;
	const uint16 *rows;
} SiftGranuleSource;
typedef struct SiftRows
{
	int			nrows;
	int			ncols;
	const uint64 *tid;
	const uint32 *xmin;
	const uint32 *cmin;
	const SiftColIn *cols;
	const uint8 (*keys)[SIFT_BOUND_BYTES];
	const uint16 *sort_cols;
	const uint8 *sort_flags;	/* of each: SIFT_KEY_DESC, SIFT_KEY_NULLS_FIRST (nsort entries); NULL: all ascending, NULLs last */
	int			nsort;
	const uint8 *key_lo;		/* the key range of the part when keys is NULL */
	const uint8 *key_hi;
	bool		preagg;			/* a part of level 1 and up gets SEC_PREAGG: the cubes of preagg_decl (SiftPreaggDecl), or chosen from the data */
	bool		defer_preagg;
	const struct SiftPreaggDecl *preagg_decl;
	struct SiftDerivedListBuildView *derived;
	struct SiftPreaggShare *preagg_share;	/* the plan and the budget of the cubes the part shares with the parts written before it (NULL: its own) */
	const bool *map_key;		/* per column: the `#key` leaf of a map, whose elements the cubes of SEC_PREAGG group by (NULL: none) */
	int			time_col;		/* 1 + the integer column the part keeps a time stride index of (SEC_GRANULE_TSTRIDE), 0: none */
	int			time_cols[SIFT_MANIFEST_TIME_COLS];	/* 1 + the integer column the part's time bounds are of (SiftPartDesc.time_min), 0: none */
	uint32		part_flags;		/* SIFT_PART_FLAG_TIME_HOT or _TIME_COLD: the tier of the part, set by the compaction that splits rows by time; SIFT_PART_FLAG_BUILT, set by a build */
	int			compress_alg;	/* of SiftGranuleIn */
	const struct SiftPartDicts *adopt_dicts;	/* the dictionaries of a part that holds most of these rows, whose tables the part may keep (NULL: train them) */
	bool		adopt_str_dicts;	/* also adopt string dictionaries from adopt_dicts when writing joinable compaction slices */
	const struct SiftF2KllCols *kll;	/* the columns a part of level 1 and up keeps a quantile sketch of (SEC_KLL), NULL: none */
	const uint8 *skip_decl;		/* per-column SIFT_SKIP_DECL_* bitmask declared via skip_index DDL, NULL: auto only */
	const SiftPartColIdentity *col_ids;	/* ncol_ids == ncols of them: written in SEC_SCHEMA with SIFT_SCHEMA_EXT_ATTNUM (NULL: none) */
	int			ncol_ids;
	const SiftGranuleSource *sources;
	bool        source_order;
	int         nsource_gens;
	const uint32 *granule_ends;	/* optional ascending source-part row boundaries to cut granules at */
	int			ngranule_ends;
	const void *compact_lineage;
	uint64      compact_lineage_len;
	const void *transform_event;
	uint64      transform_event_len;
	const void *granule_state;
	uint64      granule_state_len;
	bool		bulk_tail;		/* SiftPartIn.bulk_tail of the part written (a direct write of the cold tier) */
	const void *defaults;		/* SEC_SCHEMA_DEFAULTS of the part, defaults_len bytes (NULL: the table has no fast default and no dropped column) */
	uint64		defaults_len;
	uint32		defaults_stamp;	/* its stamp, which SEC_SCHEMA names */
	const SiftPartAdmission *admission;
} SiftRows;
typedef struct SiftDictEnc
{
	uint32		n;
	const char **p;
	uint32	   *len;
	uint32	   *row_codes;		/* NULL, or the code of each of the nrows values in the dictionary (0 for a null): kept by sift_dict_enc_build so that no string is searched for again */
	int			nrows;
} SiftDictEnc;
struct SiftFsst;
typedef struct SiftPartDict
{
	uint16		col;
	uint8		kind;			/* SiftDictKind */
	uint32		n;				/* STR: the strings; FSST: the symbols; ZSTD: the bytes of the dictionary */
	uint32	   *off;			/* STR: n + 1 */
	char	   *bytes;			/* STR: the strings; ZSTD: the dictionary as stored */
	struct SiftFsst *fsst;		/* FSST */
	const void *zstd_ddict;		/* ZSTD: the handle of sift_colz_zstd_create_ddict, owned by the dictionary context */
} SiftPartDict;
typedef struct SiftPartDicts
{
	int			n;
	SiftPartDict *d;
	struct SiftDictsEntry *dir;
} SiftPartDicts;
extern const SiftPartDict *sift_granule_part_dict(const SiftGranuleView *v, int col, SiftDictKind kind);
extern const SiftPartDict *sift_part_dict_load(Relation rel, const SiftPart *part, int col, SiftDictKind kind);
extern void sift_granule_prepare_dicts(SiftGranuleView *v, const bool *want);
extern SiftPartDesc sift_part_write_rows(Relation rel, uint32 part_id, uint64 part_gen, uint16 level, SiftCompressTier tier, const SiftRows *rows);
extern SiftPart *sift_part_rows_in_memory(Relation rel, uint32 part_id, SiftCompressTier tier, const SiftRows *rows, SiftPartDesc *d);
extern char *sift_part_read_granule(Relation rel, const SiftPart *part, uint32 g, SiftGranuleDesc *desc);
extern char *sift_part_read_granule_cols(Relation rel, const SiftPart *part, uint32 g, const bool *want, SiftGranuleDesc *desc);
extern void sift_part_read_granule_into(Relation rel, const SiftPart *part, uint32 g, const bool *want, const SiftGranuleDesc *d, char *rec);
typedef struct SiftLazyGranule
{
	const SiftPart *part;
	SiftGranuleDesc gd;
	char	   *rec;
	bool	   *loaded;
	uint64		base;
	uint32		prefix_len;
	uint32		nchunks;
} SiftLazyGranule;
extern void sift_lazy_granule_open(Relation rel, const SiftPart *part, uint32 g, SiftLazyGranule *lg);
extern void sift_lazy_granule_open_desc(Relation rel, const SiftPart *part, uint32 g, const SiftGranuleDesc *gd, SiftLazyGranule *lg);
#define SIFT_GRANULE_READ_BATCH 8
extern void sift_lazy_granule_open_batch(Relation rel, const SiftPart *part, const SiftGranuleDesc *dir, const uint32 *granules, int n, SiftLazyGranule *batch);
extern uint64 sift_lazy_granule_load(Relation rel, SiftLazyGranule *lg, const int *chunks, int n);
extern uint64 sift_lazy_granule_load_framed(Relation rel, SiftLazyGranule *lg, const int *chunks, int n,
											const uint16 *rows, int nrows, uint64 *sparse_decodes);
extern uint64 *sift_part_read_tids(Relation rel, const SiftPart *part, const SiftGranuleDesc *dir, uint32 g);
/* The same for granules [g0, g0 + n), in windows of at most SIFT_TID_VISIT_BATCH_GRANULES: the reads of a window go together, so a stream of the blocks looks ahead over them instead of one read after another */
typedef void (*SiftGranuleTidsVisit) (void *arg, uint32 granule, const uint64 *tids, uint16 nrows);
extern SiftGranuleDesc *sift_part_granule_dir(Relation rel, const SiftPart *part);
#ifdef SIFT_TESTING
extern uint64 sift_test_granule_dir_loads;	/* the granule directories this backend read: a test resets it */
#endif
typedef struct SiftRowVer
{
	uint32		xmin;
	uint32		cmin;
} SiftRowVer;
extern SiftRowVer *sift_part_read_vers(Relation rel, const SiftPart *part, const SiftGranuleDesc *dir, uint32 g);
typedef struct SiftTidIndexEntry
{
	uint64		tid_min;
	uint64		tid_max;
	uint64		blk_bloom;		/* a bit of the 64 for each heap block that has a row in the granule */
} SiftTidIndexEntry;
static inline uint64
sift_tid_block_bit(uint64 tid)
{
	return UINT64CONST(1) << (((tid >> 16) * UINT64CONST(0x9E3779B97F4A7C15)) >> 58);
}
extern SiftTimeStride *sift_part_read_tstride(Relation rel, const SiftPart *part, uint32 g, int *n);
typedef struct SiftVariantExcSummary
{
	uint32		granule;
	uint16		col;
	uint16		class_flags;
	uint32		n_entries;
	uint32		pad2;
} SiftVariantExcSummary;
StaticAssertDecl(sizeof(SiftVariantExcSummary) == 16, "SiftVariantExcSummary is 16 bytes");
typedef struct SiftZone
{
	union
	{
		int64		min;
		double		fmin;
	};
	union
	{
		int64		max;
		double		fmax;
	};
	uint32		nnull;
	uint32		flags;			/* SIFT_ZONE_* */
} SiftZone;
StaticAssertDecl(sizeof(SiftZone) == 24, "SiftZone must be 24 bytes");
#define SIFT_ZONE_NONE			(UINT32_C(1) << 0)	/* no least and greatest: a column that is no integer or holds only nulls */
#define SIFT_ZONE_KEY_ALL_ABSENT (UINT32_C(1) << 1)	/* the leaf of a key of a document: the key is on no row of the granule (SIFT_ENC_KEY_ALL_ABSENT) */
#define SIFT_ZONE_KEY_ALL_PRESENT (UINT32_C(1) << 2)	/* the key is on every row (SIFT_ENC_KEY_ALL_PRESENT) */
#define SIFT_ZONE_PROMO			(UINT32_C(1) << 3)
#define SIFT_ZONE_KEY_EXACT		(UINT32_C(1) << 7)	/* the key presence of the granule (SIFT_ZONE_KEY_ALL_*) is exact regardless of value-type exceptions */
static inline uint32
sift_part_zones_time_bounds(const SiftZone *zones, uint32 ng, size_t cstride, size_t gstride, const int *time_cols, int64 *tmin, int64 *tmax)
{
	uint32		flags = 0;
	for (int s = 0; s < SIFT_MANIFEST_TIME_COLS; s++)
	{
		if (time_cols[s] <= 0)
			continue;
		tmin[s] = PG_INT64_MAX;
		tmax[s] = PG_INT64_MIN;
		for (uint32 g = 0; g < ng; g++)
		{
			const SiftZone *z = &zones[(size_t) (time_cols[s] - 1) * cstride + g * gstride];
			if (!(z->flags & SIFT_ZONE_NONE))
			{
				tmin[s] = Min(tmin[s], z->min);
				tmax[s] = Max(tmax[s], z->max);
			}
		}
		flags |= SIFT_PART_FLAG_HAS_TIME(s);
	}
	return flags;
}
extern bool sift_promo_literal(uint32 zone_flags, const char *s, uint32 len, int64 *v);
#endif	/* SIFT_GRANULE_H */
