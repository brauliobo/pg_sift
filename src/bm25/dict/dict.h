/*
 * bm25/dict/dict.h - per-segment term dictionary.
 *
 * DICT: front-coded blocks of SIFT_DICT_BLOCK terms in byte order. Block:
 *   u16 block bytes, u8 nterms (| SIFT_DICT_PACKED in segment format 3), varint post_base (offset of the block's first
 *   term blob), then per term: u8 shared prefix, u8 suffix length, suffix,
 *   varint df, u8 flags, u8 max_bound, and either the inline postings
 *   (varint key0 [, varint key1 - key0], tf bytes unless SIFT_TERM_ALL_TF1,
 *   then if SIFT_TERM_POS varint pos_len and the position records of the postings)
 *   or varint post_len, varint post_len - codec_len, [varint nnib unless
 *   SIFT_TERM_ALL_TF1] [varint pos_len if SIFT_TERM_POS]. Term blobs follow each other in term
 *   order, each at the next 4-byte aligned offset, so post_off is implied.
 *   A PACKED block's head is u8 shared | (suffix length - 1) << 4 (a nibble of 15: a byte with the value follows), suffix,
 *   u8 flags | min(df, 15) << 4 (15: varint df - 15 follows), u8 max_bound, and the inline keys are
 *   (blk << 9 | off - 1) in the two varints; the rest is as above.
 * DICTIDX: SiftDictIdx per block (slot_base: the number of terms with a counter slot before the block, see SiftTermInfo.slot; 0 in
 * segments written before format 2, whose terms have no slot); every 256th prefix forms the root array
 * (u64[dictroot_n]) kept in memory with the opened dictionary. A lookup
 * touches the root array, <= 1 DICTIDX page (binary search) and one block.
 */
#ifndef SIFT_DICT_H
#define SIFT_DICT_H

#include "core/sift.h"
#include "bm25/query/query.h"
#include "core/f1/store/store.h"

#define SIFT_DICT_BLOCK_MAX_BYTES	PG_UINT16_MAX	/* the length of a block is the first two bytes of it */
#define SIFT_INLINE_MAX			2	/* df <= this: postings inline in the entry */

#define SIFT_TERM_INLINE		0x02	/* postings in inline_keys/inline_tf */
#define SIFT_TERM_POS			0x08	/* the postings have position records (bm25/posting/posting.h): at the end of the term blob, or inline */

/* A segment's DICT section starts its last block within this many bytes (32-bit in formats 1..9, 64-bit in Format 2.1) */
#ifdef SIFT_TESTING
extern PGDLLIMPORT int sift_test_dict_max;
#define SIFT_DICT_MAX		((uint64) (sift_test_dict_max > 0 ? sift_test_dict_max : PG_UINT32_MAX))
#define SIFT_DICT_MAX_64	((uint64) (sift_test_dict_max > 0 ? sift_test_dict_max : (UINT64CONST(256) << 30)))
#else
#define SIFT_DICT_MAX		((uint64) PG_UINT32_MAX)
#define SIFT_DICT_MAX_64	(UINT64CONST(256) << 30)
#endif
#define sift_dict_max(fmt64)	((fmt64) ? SIFT_DICT_MAX_64 : SIFT_DICT_MAX)

typedef struct SiftTermInfo
{
	uint32		df;
	uint32		ldf;			/* df of the live docs: the dictionary's df until sift_seg_term_stats takes the vacuumed postings off */
	uint64		post_off;		/* term blob in the POSTINGS section */
	uint64		post_len;
	uint64		codec_len;		/* codec blob at the start of the term blob */
	uint32		nnib;			/* L1 members (tf > 1) */
	uint64		pos_len;		/* SIFT_TERM_POS: bytes at the end of the term blob, or of inline_pos */
	const uint8 *inline_pos;	/* inline term: its records back to back, in the dictionary block or the writer */
	SiftKey		inline_keys[SIFT_INLINE_MAX];
	uint8		inline_tf[SIFT_INLINE_MAX];
	uint8		flags;
	uint8		max_bound;		/* u8 bound over all postings */
	int32		slot;			/* of the term in the segment's dead-postings table, -1 for an inline term (see sift_dict_track_slots) */
} SiftTermInfo;

/* Reader, opened per segment by sift_seg_open() (allocates in mcxt) */
typedef struct SiftDict SiftDict;

/*
 * Visits terms in [lo, hi) (lo NULL = from the start, hi NULL = unbounded)
 * in byte order; return false from fn to stop. fn may use the stream
 * reader (blocks are copied before the visit).
 */
typedef bool (*SiftDictVisit) (void *arg, const char *term, int len, const SiftTermInfo *info);
extern void sift_dict_scan(SiftDict *d, const char *lo, int lolen, const char *hi, int hilen,
						   SiftDictVisit fn, void *arg);

/*
 * Term matchers for expansion leaves (SQ_PREFIX, SQ_WILDCARD, SQ_REGEX,
 * SQ_FUZZY, also SQ_TERM). bounds give the byte range implied by the
 * literal prefix (NULL: unbounded); allocates in CurrentMemoryContext.
 */

typedef struct SiftTermMatcher SiftTermMatcher;

#endif							/* SIFT_DICT_H */
