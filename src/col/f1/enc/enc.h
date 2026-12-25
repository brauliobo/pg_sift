/*
 * col/f1/enc/enc.h - L1 of the column engine: dictionaries, batches (the decoded rows
 * of one superblock), the unit record and column chunk encodings, chunk filters and zone maps. No pages, no heap, no WAL: values and bytes,
 * so a table access method can reuse it. Portable (core/host.h only).
 */
#ifndef SIFT_COL_ENC_H
#define SIFT_COL_ENC_H

#include "core/host.h"
#include "core/damage.h"

#include "col/api/predicate.h"
#include "col/api/schema.h"
#include "col/codec/codec.h"

/* the kinds of strings the formula looked at, for the hook below */
#define SIFT_SCAN_INLINE	0
#define SIFT_SCAN_DICT		1
#define SIFT_SCAN_KINDS		2
extern void (*sift_cenc_scan_hook) (int leaf, int kind, const SiftCcScanSum *chosen, const SiftCcScanSum *kept);
#define DICT_PLAIN		0
#define DICT_STRS		1
#define DICT_LOOKUP		2
#define DICT_BLOCKS		3
#define DICT_LOOKUP_COUNT	4			/* form 2, then (4-aligned) the rows of the strings below each place in byte order, a block of DICT_BLOCK places at a time */
#define DICT_REF		5			/* column format minor 46 of 5.x: the strings are in the shared value store of the column (col/keystore/), the dictionary holds their codes */
#define DICT_HASHED		0x10		/* or'ed into form 2, 3 or 4: after everything of the form (4-aligned), a hash of the strings to their codes */
#define DICT_PERM_PACKED	0x20		/* or'ed into form 2 or 4: code[] holds its n codes in sift_cdict_perm_bits(n) bits each, lowest first, the bytes padded to 4 (column format minor 39) */
#define DICT_FLAGS		(DICT_HASHED | DICT_PERM_PACKED)
#define DICT_HEAD		(2 * sizeof(uint32))
#define DICT_HEAD_LOOKUP	(4 * sizeof(uint32))
#define DICT_BLOCK		64			/* strings in a block of the blocks forms: the unit of compression and of a read in place; 32 compress a dictionary of 20,000 titles 13% worse than the compact form, 64 as well */
#define DICT_BLOCK_RAW_MAX	(DICT_BLOCK * (SIFT_COL_DICT_MAX_ENTRY + 1))	/* the most bytes of a block before compression: a length and the string of each */
#define DICT_BLOCK_HEAD		4			/* u8 algorithm (0: raw, else SIFT_CC_ALG_*), u8 0, u16 raw bytes */
/*
 * DICTS section entry: u32 form, u32 n, then the plain dictionary (u32 off[n + 1], bytes) or, when the policy is not "none" and it is
 * smaller, the codec's string list (lengths as an integer cascade, bytes under the cold wrapper rule). pol NULL: plain. form: 0 for these, or the form that
 * is read in place: u32 form 3 (DICT_BLOCKS), u32 n, u32 length of every string (0: they differ), u32 bytes of the strings,
 * u32 boff[blocks + 1], the blocks of DICT_BLOCK strings each in code order (a length byte for each string unless they have one length, then the strings,
 * compressed when that is smaller; DICT_BLOCK_HEAD bytes of header); form 2 (DICT_LOOKUP) adds u32 code[n] in byte order of the strings (4-aligned; with DICT_PERM_PACKED sift_cdict_perm_bits(n) bits each),
 * which the search of a string reads; form 4 (DICT_LOOKUP_COUNT, d->rows set) adds after code[], for nb = n / DICT_BLOCK rounded up: {u32 base, u32 off}[nb + 1]
 * (the rows of the codes at the places below the block, and where its packed bytes start; the last entry is the total and the bytes in all), u8 cmin[nb] (padded to 4),
 * and the packed bytes: the rows of the codes of block b, less cmin[b] (the smaller of their least count and 255), as DICT_BLOCK values of w bits each, w = (off[b + 1] - off[b]) / 8,
 * lowest first (a block of one count, as a dictionary of unique strings has, takes no bytes)
 */
/* The bytes of the row counts of a form 4 dictionary of n strings before the packed bytes (the records and cmin), and the number of blocks */
/*
 * The hash of a dictionary of DICT_HASHED: SIFT_CDICT_HASH_SLOTS(n) u32 slots, linear probing from the position of the 64-bit hash of the string (its high half scaled to the slots), a slot
 * empty (0) or (fingerprint << cb) | (code + 1), cb the bits of n and the fingerprint the low bits of the hash that are left: an absent string meets an empty slot or a
 * fingerprint that differs, so the search of a segment that lacks it reads one slot and no block; a string that matches is checked against its code's string (a block).
 */
extern uint64 sift_cdict_hash(const char *s, uint32 len);
/*
 * The trigram signature (column format minor 29): after a blocks form (2, 3, 4), 8-aligned, u32 DICT_TSIG_MAGIC, u32 lg and, for each block of DICT_BLOCK strings,
 * 2^lg bits (lg 8 to 14, chosen from the distinct trigrams of a sample of blocks) with the bit sift_tsig_bit of every trigram of every string of the block. A literal of
 * three bytes or more can be in a block only if the bits of all its trigrams are set.
 */
#define DICT_TSIG_MAGIC		0x47495354
#define DICT_TSIG_HEAD		(2 * sizeof(uint32))
#define DICT_TSIG_LO_LG	8
#define DICT_TSIG_HI_LG	14
/* The signatures of all the blocks of d, 2^lg bits each, into sig (room for them): what the writer stores and sift.col_verify compares with */
extern void sift_cdict_tsig_fill(const SiftCDict *d, uint32 lg, uint8 *sig);
extern void sift_cdict_serialize(SiftCDict *d, const SiftCcPolicy *pol, uint32 form, StringInfo out);
/* The bytes the blocks form (DICT_BLOCKS) adds to the compact one, and the bytes of the compact form, estimated from a sample of the blocks and of the start of the dictionary: short strings that repeat their words compress across the dictionary and not within a block, ids, hashes and long strings alike in both */
extern Size sift_cdict_blocks_extra(SiftCDict *d, const SiftCcPolicy *pol, Size *compact_bytes);
/* Copy of a serialized dictionary; NULL when malformed. *used = bytes consumed */
extern SiftCDict *sift_cdict_plain_begin(MemoryContext mcxt, uint32 n);
extern bool sift_cdict_plain_bytes(SiftCDict *d, MemoryContext mcxt, uint64 room);
extern bool sift_cdict_plain_valid(const SiftCDict *d);
extern SiftCDict *sift_rs_cdict_parse(MemoryContext mcxt, const void *data, Size len, Size *used, SiftErrBuf *err);
static inline SiftCDict *
sift_cdict_parse(MemoryContext mcxt, const void *data, Size len, Size *used)
{
	SiftErrBuf	eb = {0};
	SiftCDict  *d = sift_rs_cdict_parse(mcxt, data, len, used, &eb);

	if (d == NULL && eb.status == SIFT_STATUS_ERR_UNSUPPORTED)
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("%s", eb.msg), errhint("%s", eb.hint)));
	return d;
}

/* Values of one leaf: key-domain integers (INT as is, F4/F8 order keys, STR codes into the batch's dictionary of the leaf) */
typedef struct SiftCVals
{
	uint32		n;				/* values: rows, or the elements of all rows for a child leaf */
	uint32		cap;
	int64	   *key;
	uint64	   *nulls;			/* NULL until the first NULL; bit set = NULL; capacity cap bits */
	uint64	   *ovf;			/* NULL until the first overflow value; bit set = overflow (also set in nulls) */
	uint8	   *otag;			/* NULL until the first slot with a tag: its SIFT_COLTAG_* (an overflow value's type, a kind, 0 elsewhere), cap bytes */
	uint32	   *eoff;			/* GROUP leaves: element offset of each row, nrows + 1 entries */
	/* VAR leaves: key[i] is the byte length of value i (0 for NULL), the bytes of all values follow each other in vb, voff[i] the start of value i */
	uint32	   *voff;			/* n + 1 entries once a value was added */
	char	   *vb;
	Size		vcap;
	uint64		str_bytes;		/* STR leaves: total non-null string bytes in this batch */
	bool		str_long;		/* STR leaves: some value exceeds SIFT_COL_DICT_MAX_ENTRY (encoded inline) */
	bool		noted;			/* the leaf went past the unit's byte budget and the NOTICE was raised for this batch */
} SiftCVals;

/* A batch of the write buffer as a scan reads it, encoded as a unit, kept with the batch until it changes (col/f1/wbuf/batches.c) */
typedef struct SiftColImage
{
	char	   *buf;			/* the allocation; the unit starts at off */
	Size		off,
				len;
	struct SiftCZone *zones;
} SiftColImage;

typedef struct SiftColBatch
{
	MemoryContext mcxt;
	const SiftColSchema *schema;
	uint32		sb;
	uint32		nrows;
	uint32		rowcap;
	SiftKey    *keys;			/* ascending, all in superblock sb (a keyed batch: any blocks, sb is the sequence number of the unit) */
	bool		keyed;			/* a key-cut unit: the rows are those of a range of the declared order key, whatever their pages */
	bool		unsorted;		/* the rows are in any order (the window of the cut of a key-cut merge, col/f1/order/order.c): not a unit to encode */
	bool		hasver;			/* xmin and cmin are set for every row (0 = frozen); false: every row is frozen and the arrays mean nothing */
	uint32	   *xmin;			/* [rowcap]: the transaction that inserted the row of a sift_table group (docs/COL-TAM.md section 7) */
	uint32	   *cmin;
	SiftCVals  *col;			/* [ncols] */
	SiftCDict **dict;			/* [ncols]: batch dictionary of each STR leaf, NULL for the others */
	SiftColImage *image;		/* the batch of a write buffer kept by a backend: what a scan made of it, NULL until one does */
	uint64	   *dead;			/* a kept batch of the write buffer: bit r set = the record of row r was flagged dead since the batch was made (the row is not read, sift_cbatch_dead) */
	uint32		deadrows;		/* the rows dead covers, a multiple of 64; the rows after it are not dead */
	uint32		ndead;
} SiftColBatch;

static inline bool
sift_cbatch_dead(const SiftColBatch *b, uint32 r)
{
	return b->ndead > 0 && r < b->deadrows && ((b->dead[r >> 6] >> (r & 63)) & 1) != 0;
}

/* Legacy write-buffer values carry UNSURE in memory; a writer must not certify them as complete kinds. */
extern bool sift_cbatch_kinds_exact(const SiftColBatch *b);
extern SiftColBatch *sift_cbatch_create(MemoryContext mcxt, const SiftColSchema *schema);
/* Empties the batch (memory kept) for superblock sb; the dictionaries restart */
extern void sift_cbatch_reset(SiftColBatch *b, uint32 sb);
extern void sift_cbatch_trim(SiftColBatch *b);
extern void sift_cbatch_release(SiftColBatch *b);
extern void sift_cbatch_reserve(SiftColBatch *b, uint32 rows);
extern Size sift_cbatch_bytes(const SiftColBatch *b);

/* The found flags of a connected index in a view of a batch (col/f1/batch/batch.c): the view shares the batch but for those leaves, which are empty and the view's own; put appends a value to a leaf (rows in order); done after the view was used */
typedef struct SiftColFoundView SiftColFoundView;
extern SiftColFoundView *sift_cfound_create(MemoryContext mcxt, const SiftColSchema *schema);
extern SiftColBatch *sift_cfound_view(SiftColFoundView *c, const SiftColBatch *src);
/* A row of a batch to copy: the batch and its row */
typedef struct SiftColRowRef
{
	const SiftColBatch *b;
	uint32		row;
} SiftColRowRef;
extern SiftStatus sift_rs_cfound_put(SiftColBatch *view, int leaf, const SiftColValue *v, SiftErrBuf *err);
extern SiftStatus sift_rs_cbatch_add_ver(SiftColBatch *b, const SiftColRow *row, uint32 xmin, uint32 cmin, SiftErrBuf *err);
extern SiftStatus sift_rs_cbatch_add_scoped_rows(SiftColBatch *dst, const SiftColRowRef *ref, Size stride, uint32 n, int scope_leaf, int64 scope_key, const bool *kept, SiftErrBuf *err);
extern SiftStatus sift_rs_cbatch_merge(SiftColBatch *dst, SiftColBatch *const *src, int nsrc, SiftErrBuf *err);
extern void sift_cfound_done(SiftColFoundView *c);
/* Sets the version of row r (< nrows or the row being added), makes the batch versioned on the first nonzero xmin */
extern void sift_cbatch_set_ver(SiftColBatch *b, uint32 r, uint32 xmin, uint32 cmin);
/* Marks the rows with these keys (ascending, n > 0) dead: their slots and the unit image stay, no reader takes them */
extern void sift_cbatch_mark_dead(SiftColBatch *b, const SiftKey *keys, int n);
/*
 * Fills row with row r of the batch; strings point into the dictionaries. A zeroed row is set up on the first call (its arrays are
 * palloc'd in the batch's context; elem has ncols + 1 entries, the last is private) and reused by the next ones.
 */
extern void sift_cbatch_row(const SiftColBatch *b, uint32 r, SiftColRow *row);
extern void sift_cbatch_row_free(SiftColRow *row);
/* The value of a leaf's slot as a SiftColValue (strings point into the dictionary) */
extern void sift_cbatch_value(const SiftColBatch *b, int col, uint32 slot, SiftColValue *v);

#define SIFT_COLZ_NOSUM		0x1		/* the integer sum overflowed int64 */
#define SIFT_COLZ_NAN		0x2		/* a float chunk holds a NaN */
#define SIFT_COLZ_CONST		0x4		/* every non-NULL value equal */
#define SIFT_COLZ_OVERFLOW	0x8		/* some value overflowed: the zone does not describe it */
#define SIFT_COLZ_INLINE	0x10	/* STR leaf stored inline (SIFT_COLENC_ISTR): min and max are the prefix keys of the smallest and largest value, set is all ones */
#define SIFT_COLZ_JNULL		0x20	/* some NULL slot is a JSON null: a cast of it raises before PostgreSQL 18. Set only where the chunk has kinds, informational: the zone's other fields do not depend on it */

typedef struct SiftCZone
{
	int64		min;
	int64		max;
	int64		sum_i;
	double		sum_f;
	uint32		nnull;
	uint32		nvals;
	uint32		flags;
	uint32		pad;
	uint64		set[4];			/* STR leaves: bit (code & 255) set for every code present */
} SiftCZone;

#define SIFT_COLC_NULLS		0x1
#define SIFT_COLC_OVF		0x2		/* an overflow bitmap follows the null bitmap */
#define SIFT_COLC_TAGS		0x4		/* minor 4, only with OVF: after the overflow bitmap one nibble (SIFT_COLTAG_*) per set overflow bit, in slot order, padded to 8 bytes */
#define SIFT_COLC_KINDS		0x8		/* minor 4: after the tags a word whose low byte has bit t set for each tag t that has a bitmap, then those bitmaps (n bits, padded to 8 bytes) in tag order: the slots that do not overflow with a type their leaf does not say (JSON null in a NULL slot, the number or boolean in an astext leaf) */
#define SIFT_COLENC_CONST	0
#define SIFT_COLENC_FOR		1
#define SIFT_COLENC_PACK	2
/* 3 is retired and never written */
#define SIFT_COLENC_CC		4		/* the payload is one blob of the chunk codec: bits and base are 0 */
#define SIFT_COLENC_STRS	5		/* VAR leaves: the payload is the codec's list of n strings (the NULL slots are empty strings); bits and base are 0 */
#define SIFT_COLENC_ISTR	6		/* STR leaves, inline: the same payload as STRS, the unit has no dictionary codes for this leaf */

typedef struct SiftCChunk
{
	uint8		enc;
	uint8		bits;
	uint8		flags;
	uint32		n;
	int64		base;
	const uint64 *nulls;		/* NULL without SIFT_COLC_NULLS */
	const uint64 *ovf;			/* NULL without SIFT_COLC_OVF */
	const uint8 *tags;			/* NULL without SIFT_COLC_TAGS: the nibbles, low nibble first */
	uint8		kmask;			/* SIFT_COLC_KINDS: bit t set when kind[t] is there */
	const uint64 *kind[8];		/* [SIFT_COLTAG_*] the slots of that kind, NULL when none */
	const uint8 *payload;
	uint32		paylen;
} SiftCChunk;

/* The JSON type tag of the overflow value at slot (SIFT_COLTAG_*); 0 for a chunk without tags. Walks the bitmap: for one slot, not for a loop */
extern uint8 sift_cchunk_ovf_tag(const SiftCChunk *c, uint32 slot);
/* The tag of every slot, a byte each (an overflow value's type, a kind; 0 for the other slots); dst has room for n bytes. False when the chunk has neither tags nor kinds (dst untouched) */
extern bool sift_cchunk_tags(const SiftCChunk *c, uint8 *dst);
/* bits = the slots with tag `tag`: overflow values of that type and the slots of that kind (padded words of c->n); tag 0: overflow values without a known type, also in a chunk without tags */
extern void sift_cchunk_tag_bits(const SiftCChunk *c, uint8 tag, uint64 *bits);

/*
 * Views a chunk; false when its bytes are inconsistent. p must be 8-byte aligned and, like every array a kernel reads,
 * have SIFT_COL_PAD readable bytes past len (the unit record's reader provides them).
 */
extern bool sift_cchunk_parse(const uint8 *p, uint32 len, SiftCChunk *c);

static inline void
sift_f1_enc_raise(SiftStatus st, const SiftErrBuf *eb)
{
	if (st == SIFT_STATUS_OK)
		return;
	if (st == SIFT_STATUS_ERR_UNSUPPORTED || st == SIFT_STATUS_ERR_LIMIT || st == SIFT_STATUS_ERR_OOM)
	{
		int			code = st == SIFT_STATUS_ERR_UNSUPPORTED ? ERRCODE_FEATURE_NOT_SUPPORTED :
						   st == SIFT_STATUS_ERR_LIMIT ? ERRCODE_PROGRAM_LIMIT_EXCEEDED : ERRCODE_OUT_OF_MEMORY;
		const char *fb = st == SIFT_STATUS_ERR_UNSUPPORTED ? "unsupported column encoding" :
						 st == SIFT_STATUS_ERR_LIMIT ? "column limit exceeded" : "out of memory";

		ereport(ERROR, (errcode(code),
						errmsg("%s", eb->msg[0] ? eb->msg : fb),
						(st != SIFT_STATUS_ERR_OOM && eb->hint[0]) ? errhint("%s", eb->hint) : 0));
	}
	SIFT_DAMAGE_DATA(NULL, errmsg("%s", eb->msg[0] ? eb->msg : "invalid column data"));
}

extern SiftStatus sift_rs_cchunk_decode(const SiftCChunk *c, int64 *dst, SiftErrBuf *err);
extern SiftStatus sift_rs_cchunk_decode_u32(const SiftCChunk *c, uint32 *dst, SiftErrBuf *err);
extern SiftStatus sift_rs_cchunk_decode_f8(const SiftCChunk *c, double *dst, SiftErrBuf *err);
extern SiftStatus sift_rs_cchunk_decode_codes(const SiftCChunk *c, uint32 ndict, uint32 *dst, SiftErrBuf *err);
extern SiftStatus sift_rs_cchunk_strs(const SiftCChunk *c, MemoryContext mcxt, uint32 **off, char **bytes, SiftErrBuf *err);
extern SiftStatus sift_rs_cchunk_decode_sel(const SiftCChunk *c, const uint32 *idx, uint32 m, int64 *dst, SiftErrBuf *err);
extern SiftStatus sift_rs_cchunk_istr_codes(const SiftCChunk *c, MemoryContext mcxt, const uint32 *idx, uint32 m, SiftCDict **dict, SiftCChunk *out, bool *hit_out, SiftErrBuf *err);

static inline void
sift_cchunk_decode(const SiftCChunk *c, int64 *dst)
{
	SiftErrBuf	eb = {0};

	sift_f1_enc_raise(sift_rs_cchunk_decode(c, dst, &eb), &eb);
}

static inline void
sift_cchunk_decode_u32(const SiftCChunk *c, uint32 *dst)
{
	SiftErrBuf	eb = {0};

	sift_f1_enc_raise(sift_rs_cchunk_decode_u32(c, dst, &eb), &eb);
}

static inline void
sift_cchunk_decode_f8(const SiftCChunk *c, double *dst)
{
	SiftErrBuf	eb = {0};

	sift_f1_enc_raise(sift_rs_cchunk_decode_f8(c, dst, &eb), &eb);
}

static inline void
sift_cchunk_decode_codes(const SiftCChunk *c, uint32 ndict, uint32 *dst)
{
	SiftErrBuf	eb = {0};

	sift_f1_enc_raise(sift_rs_cchunk_decode_codes(c, ndict, dst, &eb), &eb);
}

/* Raises ERRCODE_DATA_CORRUPTED unless codes[0..n) are all below limit (a kernel that indexes a table by them reads limit entries) */
extern SiftStatus sift_rs_ccodes_below(const uint32 *codes, uint32 n, uint32 limit, SiftErrBuf *err);
static inline void
sift_ccodes_below(const uint32 *codes, uint32 n, uint32 limit)
{
	SiftErrBuf	eb = {0};

	sift_f1_enc_raise(sift_rs_ccodes_below(codes, n, limit, &eb), &eb);
}

static inline void
sift_cfound_put(SiftColBatch *view, int leaf, const SiftColValue *v)
{
	SiftErrBuf	eb = {0};

	sift_f1_enc_raise(sift_rs_cfound_put(view, leaf, v, &eb), &eb);
}

static inline void
sift_cbatch_add_ver(SiftColBatch *b, const SiftColRow *row, uint32 xmin, uint32 cmin)
{
	SiftErrBuf	eb = {0};

	sift_f1_enc_raise(sift_rs_cbatch_add_ver(b, row, xmin, cmin, &eb), &eb);
}

static inline void
sift_cbatch_add(SiftColBatch *b, const SiftColRow *row)
{
	sift_cbatch_add_ver(b, row, 0, 0);
}

static inline void
sift_cbatch_add_scoped_rows(SiftColBatch *dst, const SiftColRowRef *ref, Size stride, uint32 n, int scope_leaf, int64 scope_key, const bool *kept)
{
	SiftErrBuf	eb = {0};

	sift_f1_enc_raise(sift_rs_cbatch_add_scoped_rows(dst, ref, stride, n, scope_leaf, scope_key, kept, &eb), &eb);
}

static inline void
sift_cbatch_add_from(SiftColBatch *dst, const SiftColBatch *src, uint32 r)
{
	SiftColRowRef ref = {src, r};

	sift_cbatch_add_scoped_rows(dst, &ref, sizeof(ref), 1, -1, 0, NULL);
}

static inline void
sift_cbatch_add_scoped(SiftColBatch *dst, const SiftColBatch *src, uint32 r, int scope_leaf, int64 scope_key, const bool *kept)
{
	SiftColRowRef ref = {src, r};

	sift_cbatch_add_scoped_rows(dst, &ref, sizeof(ref), 1, scope_leaf, scope_key, kept);
}

static inline void
sift_cbatch_merge(SiftColBatch *dst, SiftColBatch *const *src, int nsrc)
{
	SiftErrBuf	eb = {0};

	sift_f1_enc_raise(sift_rs_cbatch_merge(dst, src, nsrc, &eb), &eb);
}

static inline void
sift_cchunk_strs(const SiftCChunk *c, MemoryContext mcxt, uint32 **off, char **bytes)
{
	SiftErrBuf	eb = {0};

	sift_f1_enc_raise(sift_rs_cchunk_strs(c, mcxt, off, bytes, &eb), &eb);
}

static inline void
sift_cchunk_decode_sel(const SiftCChunk *c, const uint32 *idx, uint32 m, int64 *dst)
{
	SiftErrBuf	eb = {0};

	sift_f1_enc_raise(sift_rs_cchunk_decode_sel(c, idx, m, dst, &eb), &eb);
}

static inline bool
sift_cchunk_istr_codes(const SiftCChunk *c, MemoryContext mcxt, const uint32 *idx, uint32 m, SiftCDict **dict, SiftCChunk *out)
{
	SiftErrBuf	eb = {0};
	bool		hit = false;

	sift_f1_enc_raise(sift_rs_cchunk_istr_codes(c, mcxt, idx, m, dict, out, &hit, &eb), &eb);
	return hit;
}

/* bits = the non-NULL rows of a STRS or ISTR chunk whose byte length is in [lo, hi] (a column kernel over the decoded lengths), padded words of c->n rows */
extern SiftStatus sift_rs_cchunk_strs_length(const SiftCChunk *c, uint32 lo, uint32 hi, uint64 *bits, SiftErrBuf *err);
static inline void
sift_cchunk_strs_length(const SiftCChunk *c, uint32 lo, uint32 hi, uint64 *bits)
{
	SiftErrBuf	eb = {0};

	sift_f1_enc_raise(sift_rs_cchunk_strs_length(c, lo, hi, bits, &eb), &eb);
}

/* Can a unit with this zone hold a matching row (conservative) */
extern bool sift_ctest_zone(const SiftCTest *t, const SiftCZone *z);

/* bits &= rows of the chunk that satisfy the test (bits has the padded words of c->n rows) */
extern SiftStatus sift_rs_ctest_run(const SiftCTest *t, const SiftCChunk *c, uint64 *bits, SiftErrBuf *err);
static inline void
sift_ctest_run(const SiftCTest *t, const SiftCChunk *c, uint64 *bits)
{
	SiftErrBuf	eb = {0};

	sift_f1_enc_raise(sift_rs_ctest_run(t, c, bits, &eb), &eb);
}

/* ---------- units ---------- */

/*
 * Encodes the batch as one unit record appended to out (the record starts 8-byte aligned in out: padding is added first, *start gets its offset):
 * the row directory then one chunk per leaf (a leaf all of whose values are NULL still gets a CONST chunk with the NULL bitmap). zones[ncols]
 * receives the zones (may be NULL). dictmap[col] (NULL array or NULL entry: identity) translates the batch's STR codes into the segment's; inl[col]
 * (NULL array: none) stores that STR leaf inline, as strings (enc ISTR), and then dictmap[col] is not used.
 * SIFT_COL_PAD zero bytes stay readable after the record in out's buffer (not counted in out->len), so it can be parsed and filtered in place.
 * pol[ncols] (NULL: none) is the compression policy of each leaf: a chunk that is not constant is then a blob of the chunk codec
 * (SIFT_COLENC_CC); without it the chunk is the plain FOR or PACK form (in-memory units that are only scanned).
 * tabfirst: a key-cut unit has its chunk table before the arrays of its directory (column format minor 34), so that the head of the unit read for a scan ends with the table.
 * tags: every chunk with overflow values gets SIFT_COLC_TAGS and every chunk with kinds SIFT_COLC_KINDS (column format minor 4); without it the chunk is what minor 3 writes.
 * absent[col] (NULL array: none): the leaf has no chunk in this unit (its length is 0, which reads as all NULL) and its zone says all NULL, whatever the batch holds.
 */
extern SiftStatus sift_rs_cunit_encode(const SiftColBatch *b, uint32 *const *dictmap, const bool *inl, const SiftCcPolicy *pol, bool tags, bool tabfirst, const bool *absent, StringInfo out,
									   Size *start, SiftCZone *zones, SiftErrBuf *err);

static inline void
sift_cunit_encode(const SiftColBatch *b, uint32 *const *dictmap, const bool *inl, const SiftCcPolicy *pol, bool tags, bool tabfirst, const bool *absent, StringInfo out,
				  Size *start, SiftCZone *zones)
{
	SiftErrBuf	eb = {0};

	sift_f1_enc_raise(sift_rs_cunit_encode(b, dictmap, inl, pol, tags, tabfirst, absent, out, start, zones, &eb), &eb);
	enlargeStringInfo(out, SIFT_COL_PAD);
	memset(out->data + out->len, 0, SIFT_COL_PAD);
}

/*
 * Must the STR leaf col of the batch be stored inline in a segment whose dictionary of the leaf is seg: some string is over
 * SIFT_COL_DICT_MAX_ENTRY bytes, or the dictionary would exceed maxbytes with the strings the batch adds.
 */
extern bool sift_cbatch_str_inline(const SiftColBatch *b, int col, SiftCDict *seg, Size maxbytes);

typedef struct SiftCUnitView
{
	const uint8 *rec;
	uint32		len;
	const SiftColSchema *schema;
	uint32		nrows;
	uint32		npages;
	uint64		pagemask[SIFT_PAGEMASK_WORDS];
	uint8		page[SIFT_SB_PAGES];	/* page within the superblock of the p-th page of the unit: the set bits of pagemask, in order */
	bool		keyed;			/* explicit TIDs: blocks[p] is the heap block of the p-th page, koff[r] the offset of row r (pagemask, page, maxoff, sparse unused) */
	const BlockNumber *blocks;	/* [npages] ascending; NULL until sift_cunit_keyed_load (a scan that needs no TID never decodes the directory) */
	uint16	   *koff;			/* [nrows]: the offsets of the rows of the pages whose kdone is set (keyed_page_offsets) */
	bool	   *kdone;			/* [npages] */
	const uint8 *koff_bits;		/* the packed offsets of all rows, and the bytes from there to the end of the record */
	uint64		koff_left;
	const uint8 *kdir;			/* the packed directory (keyed) */
	uint32		kwidths;		/* bit widths of the block distances, the rows of a page and the offsets */
	uint32		kblk0;			/* the first block */
	uint32		kblk1;			/* the last block */
	uint32		kbody_at;		/* with the table first (column format minor 34) the arrays of the directory follow the chunk table, at kbody_at to kbody_end; 0: they follow the head */
	uint32		kbody_end;
	bool		kbody_here;		/* the bytes of the record up to kbody_end are present, else sift_cunit_keyed_load reads them by fill */
	void		(*fill)(void *seg, uint32 u, uint32 off, uint32 len);	/* reads the bytes [off, off + len) of the record of unit u of seg into place (a unit read by its head) */
	void	   *fill_seg;
	uint32		fill_u;
	const uint32 *rowstart;		/* npages + 1 (unaligned access is avoided by the parser copying when needed) */
	const uint16 *maxoff;
	const uint8 *sparse;
	const uint32 *chunk_off;
	const uint32 *chunk_len;
} SiftCUnitView;

_Static_assert(SIFT_SB_PAGES <= 256, "SiftCUnitView.page holds page numbers in a byte");

/* false when inconsistent (the caller raises ERRCODE_INDEX_CORRUPTED); rec must stay valid and be 8-byte aligned */
extern bool sift_cunit_parse(const uint8 *rec, uint32 len, const SiftColSchema *schema, SiftCUnitView *v);
extern uint32 sift_cunit_head_need(const uint8 *rec, uint32 avail, uint32 len, int ncols);

static inline void
sift_cunit_keyed_corrupt(void)
{
	SIFT_DAMAGE_DATA(NULL, errmsg("invalid column unit: the TID directory of a key-cut unit does not decode"));
}

static inline void
sift_cunit_keyed_ensure_body(const SiftCUnitView *cv)
{
	SiftCUnitView *v = (SiftCUnitView *) cv;

	if (v->keyed && v->kbody_at != 0 && !v->kbody_here)
	{
		SIFT_INVARIANT(v->fill != NULL, "sift_col: the directory of a key-cut unit is not read");
		v->fill(v->fill_seg, v->fill_u, v->kbody_at, v->kbody_end - v->kbody_at);
		v->kbody_here = true;
	}
}

extern SiftStatus sift_rs_cunit_keyed_load(const SiftCUnitView *v, SiftErrBuf *err);
static inline void
sift_cunit_keyed_load(const SiftCUnitView *v)
{
	SiftErrBuf	eb = {0};

	if (!v->keyed || v->blocks != NULL)
		return;
	sift_cunit_keyed_ensure_body(v);
	sift_f1_enc_raise(sift_rs_cunit_keyed_load(v, &eb), &eb);
}

/*
 * The pages of a key-cut unit in block order, read from its packed directory a page at a time, with none of its arrays decoded: a filter by heap address that most of the
 * pages of the unit fail walks them and decodes the offsets of the few it keeps (sift_cunit_keyed_walk_offs). Of the checks of sift_cunit_keyed_load, the offsets
 * are checked on the pages that are read, and the end of the walk checks the rest (sift_cunit_keyed_walk_end).
 */
typedef struct SiftCKeyedWalk
{
	const uint8 *dp;			/* the packed block distances, the rows a page holds less one, and the offsets of the rows */
	const uint8 *cp;
	const uint8 *op;
	uint64		dleft;			/* the bytes from each to the end of the record */
	uint64		cleft;
	uint64		oleft;
	uint32		bwd;
	uint32		bwc;
	uint32		bwo;
	uint64		dbit;			/* where the next page's distance and row count are, in bits from dp and cp */
	uint64		cbit;
	uint32		q;				/* the next page */
	uint32		np;
	uint32		nrows;
	uint32		row;			/* the first row of the next page */
	BlockNumber blk;
	BlockNumber last;
} SiftCKeyedWalk;

extern SiftStatus sift_rs_cunit_keyed_walk_begin(const SiftCUnitView *v, SiftCKeyedWalk *w, SiftErrBuf *err);
extern SiftStatus sift_rs_cunit_keyed_walk_batch(SiftCKeyedWalk *w, BlockNumber *blk, uint32 *row, uint32 *cnt, uint32 *n_out, SiftErrBuf *err);
extern SiftStatus sift_rs_cunit_keyed_walk_end(const SiftCKeyedWalk *w, SiftErrBuf *err);

static inline void
sift_cunit_keyed_walk_begin(const SiftCUnitView *v, SiftCKeyedWalk *w)
{
	SiftErrBuf	eb = {0};

	sift_cunit_keyed_ensure_body(v);
	sift_f1_enc_raise(sift_rs_cunit_keyed_walk_begin(v, w, &eb), &eb);
}

static inline void
sift_cunit_keyed_walk_end(const SiftCKeyedWalk *w)
{
	SiftErrBuf	eb = {0};

	sift_f1_enc_raise(sift_rs_cunit_keyed_walk_end(w, &eb), &eb);
}

/* the bits-wide value at bit position bitpos of a packed array of avail bytes; the last bytes of the record are read one at a time */
static inline uint32
sift_ckeyed_get(const uint8 *p, uint64 avail, uint64 bitpos, uint32 bits)
{
	uint64		w = 0;

	if ((bitpos >> 3) + 8 <= avail)
		memcpy(&w, p + (bitpos >> 3), sizeof(w));
	else
		for (uint64 b = bitpos >> 3, k = 0; b < avail; b++, k++)
			w |= (uint64) p[b] << (8 * k);
	return (uint32) ((w >> (bitpos & 7)) & ((UINT64CONST(1) << bits) - 1));
}

#define SIFT_CKEYED_BATCH	64

/* The next pages, at most SIFT_CKEYED_BATCH: their heap blocks, first rows and numbers of rows; 0 after the last */
static inline uint32
sift_cunit_keyed_walk_batch(SiftCKeyedWalk *w, BlockNumber *blk, uint32 *row, uint32 *cnt)
{
	SiftErrBuf	eb = {0};
	uint32		n = 0;

	sift_f1_enc_raise(sift_rs_cunit_keyed_walk_batch(w, blk, row, cnt, &n, &eb), &eb);
	return n;
}

/* The offsets (1 based) of the n rows from row of the page just walked; they must ascend below MaxHeapTuplesPerPage */
static inline void
sift_cunit_keyed_walk_offs(const SiftCKeyedWalk *w, uint32 row, uint32 n, uint16 *offs)
{
	uint32		prev = 0;

	for (uint32 k = 0; k < n; k++)
	{
		uint32		o = sift_ckeyed_get(w->op, w->oleft, (uint64) (row + k) * w->bwo, w->bwo);

		if (o >= MaxHeapTuplesPerPage || (k > 0 && o <= prev))
			sift_cunit_keyed_corrupt();
		offs[k] = (uint16) (o + 1);
		prev = o;
	}
}

/*
 * The same for a unit whose record is read lazily: only its first avail bytes (the row directory and the chunk table, which a bound of
 * SIFT_COL_UNIT_HEAD covers) are present, len is the full length; the chunks are not looked at. The caller makes the bytes of a chunk
 * present (v->chunk_off[col], v->chunk_len[col]) before sift_cunit_chunk(col).
 */
#define SIFT_COL_UNIT_HEAD		2048
extern bool sift_cunit_parse_head(const uint8 *rec, uint32 avail, uint32 len, const SiftColSchema *schema, SiftCUnitView *v);

/* The chunk of leaf col; false when the unit has none (all values NULL) */
extern SiftStatus sift_rs_cunit_chunk(const SiftCUnitView *v, int col, SiftCChunk *c, bool *present_out, SiftErrBuf *err);
static inline bool
sift_cunit_chunk(const SiftCUnitView *v, int col, SiftCChunk *c)
{
	SiftErrBuf	eb = {0};
	bool		present = false;

	sift_f1_enc_raise(sift_rs_cunit_chunk(v, col, c, &present, &eb), &eb);
	return present;
}

extern SiftStatus sift_rs_cunit_keys(const SiftCUnitView *v, uint32 sb, SiftKey *keys, SiftErrBuf *err);
extern SiftStatus sift_rs_cunit_page_offsets(const SiftCUnitView *v, uint32 p, uint16 *offs, SiftErrBuf *err);
extern SiftStatus sift_rs_cunit_page_offsets_all(const SiftCUnitView *v, SiftErrBuf *err);
extern SiftStatus sift_rs_cunit_find_hits(const SiftCUnitView *v, uint32 sb, const SiftKey *keys, uint32 n, uint32 *rows, SiftKey *at, uint32 *found_out, SiftErrBuf *err);

static inline void
sift_cunit_keys(const SiftCUnitView *v, uint32 sb, SiftKey *keys)
{
	SiftErrBuf	eb = {0};

	sift_cunit_keyed_ensure_body(v);
	sift_f1_enc_raise(sift_rs_cunit_keys(v, sb, keys, &eb), &eb);
}

static inline void
sift_cunit_page_offsets(const SiftCUnitView *v, uint32 p, uint16 *offs)
{
	SiftErrBuf	eb = {0};

	sift_cunit_keyed_ensure_body(v);
	sift_f1_enc_raise(sift_rs_cunit_page_offsets(v, p, offs, &eb), &eb);
}

static inline void
sift_cunit_page_offsets_all(const SiftCUnitView *v)
{
	SiftErrBuf	eb = {0};

	sift_cunit_keyed_ensure_body(v);
	sift_f1_enc_raise(sift_rs_cunit_page_offsets_all(v, &eb), &eb);
}

extern uint32 sift_cunit_find_rows(const SiftCUnitView *v, uint32 sb, const SiftKey *keys, uint32 n, uint32 *rows);

/*
 * The heap addresses of a statement (ascending, once each) indexed by heap block, for finding them in many units: the first address of each block from the first to the last that holds
 * one. A unit looks the block of each of its pages up in a step, where the walk of its pages and of the addresses steps over those it does not share with the other (the units of a key_cut
 * that is not the order of the heap each hold a page at nearly every block).
 */
typedef struct SiftAddrIdx
{
	const SiftKey *keys;
	uint32		n;
	BlockNumber blk0;
	BlockNumber blk1;
	const uint32 *first;		/* first[b] to first[b + 1]: the addresses of block blk0 + b; blk1 - blk0 + 2 entries */
} SiftAddrIdx;

#define SIFT_ADDR_IDX_SPAN 8

extern SiftAddrIdx *sift_addr_idx_make(const SiftKey *keys, uint32 n);
extern SiftStatus sift_rs_cunit_find_addrs(const SiftCUnitView *v, const SiftAddrIdx *idx, uint32 *rows, SiftKey *at, uint32 *found_out, SiftErrBuf *err);
extern SiftStatus sift_rs_cunit_row_keys(const SiftCUnitView *v, uint32 sb, const uint32 *ords, uint32 n, SiftKey *out, SiftErrBuf *err);
extern SiftStatus sift_rs_cunit_page_block(const SiftCUnitView *v, uint32 sb, uint32 p, BlockNumber *blk_out, SiftErrBuf *err);
extern SiftStatus sift_rs_cunit_page_offmask(const SiftCUnitView *v, uint32 p, uint64 *offmask, SiftErrBuf *err);
extern SiftStatus sift_rs_cunit_page_offmask_at(const SiftCUnitView *v, uint32 p, uint32 soff, uint64 *offmask, SiftErrBuf *err);
extern SiftStatus sift_rs_cunit_row_page(const SiftCUnitView *v, uint32 row, uint32 *page_out, SiftErrBuf *err);
extern SiftStatus sift_rs_cchunk_zone(const SiftCChunk *c, SiftColStore store, SiftCZone *z, SiftErrBuf *err);

static inline void
sift_cunit_row_keys(const SiftCUnitView *v, uint32 sb, const uint32 *ords, uint32 n, SiftKey *out)
{
	SiftErrBuf	eb = {0};

	sift_cunit_keyed_ensure_body(v);
	sift_f1_enc_raise(sift_rs_cunit_row_keys(v, sb, ords, n, out, &eb), &eb);
}

static inline BlockNumber
sift_cunit_page_block(const SiftCUnitView *v, uint32 sb, uint32 p)
{
	SiftErrBuf	eb = {0};
	BlockNumber blk = 0;

	sift_cunit_keyed_ensure_body(v);
	sift_f1_enc_raise(sift_rs_cunit_page_block(v, sb, p, &blk, &eb), &eb);
	return blk;
}

static inline void
sift_cunit_page_offmask(const SiftCUnitView *v, uint32 p, uint64 *offmask)
{
	SiftErrBuf	eb = {0};

	sift_cunit_keyed_ensure_body(v);
	sift_f1_enc_raise(sift_rs_cunit_page_offmask(v, p, offmask, &eb), &eb);
}

extern uint32 sift_cunit_page_sparse_len(const SiftCUnitView *v, uint32 p);

static inline void
sift_cunit_page_offmask_at(const SiftCUnitView *v, uint32 p, uint32 soff, uint64 *offmask)
{
	SiftErrBuf	eb = {0};

	sift_cunit_keyed_ensure_body(v);
	sift_f1_enc_raise(sift_rs_cunit_page_offmask_at(v, p, soff, offmask, &eb), &eb);
}

static inline uint32
sift_cunit_row_page(const SiftCUnitView *v, uint32 row)
{
	SiftErrBuf	eb = {0};
	uint32		pg = 0;

	sift_cunit_keyed_ensure_body(v);
	sift_f1_enc_raise(sift_rs_cunit_row_page(v, row, &pg, &eb), &eb);
	return pg;
}

extern uint32 sift_cunit_row_page_from(const SiftCUnitView *v, uint32 p, uint32 row);

extern SiftStatus sift_rs_cunit_decode(const SiftCUnitView *v, uint32 sb, SiftCDict *const *dicts, const uint64 *live, const uint32 *rows, uint32 m, const bool *want, SiftColBatch *dst, SiftErrBuf *err);
static inline void
sift_cunit_decode(const SiftCUnitView *v, uint32 sb, SiftCDict *const *dicts, const uint64 *live, const bool *want, SiftColBatch *dst)
{
	SiftErrBuf	eb = {0};

	sift_cunit_keyed_ensure_body(v);
	sift_f1_enc_raise(sift_rs_cunit_decode(v, sb, dicts, live, NULL, 0, want, dst, &eb), &eb);
}

/* The zone recomputed from a chunk (for verification: C4). set is meaningful for STR leaves only. */
static inline void
sift_cchunk_zone(const SiftCChunk *c, SiftColStore store, SiftCZone *z)
{
	SiftErrBuf	eb = {0};

	sift_f1_enc_raise(sift_rs_cchunk_zone(c, store, z, &eb), &eb);
}
/* ... of keys that are not in a chunk (the live rows of a unit) */
extern void sift_cchunk_zone_keys(const int64 *key, const uint64 *nulls, const uint64 *ovf, uint32 n, SiftColStore store, SiftCZone *z);

#endif							/* SIFT_COL_ENC_H */
