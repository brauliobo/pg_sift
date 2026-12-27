#ifndef SIFT_COL_F1_PORTABLE_H
#define SIFT_COL_F1_PORTABLE_H

#include "col/f1/enc/enc.h"
#include "core/host.h"
#include "core/cpu.h"
#include "col/f1/preagg/preagg.h"

/*
 * The packed table of a leaf (column format minor 35): the entries (key, row or address) of the leaf, one for each row with a value, sorted by k and the code of
 * the payload, in buckets of about SIFT_CPOINT_PK_BUCKET entries. k is the key less kmin (dense: the keys lie in a range as wide as the rows, and k is the key
 * itself, no entry lists a wrong key) or the top bits of the hash of the key. The bucket of an entry is k >> rbits and an entry keeps k's low rbits and the
 * payload code, pbits in all, one after the other, so that a lookup reads the two directory words of its bucket and the entries between them: two blocks.
 * Block: u32 start[nbuckets + 1] (the index of the first entry of each bucket), padded to 8 bytes, then the entries as bits (rbits of k, pbits of code), padded
 * to 8 bytes. The payload code is the row, or (block - pbase) * pmul + offset of a heap address. Portable.
 */
typedef struct SiftCPackPar
{
	uint8		dense;			/* k is key - kmin; else the top bits of the hash */
	uint8		rbits;
	uint8		pbits;
	uint8		zero0;
	uint32		nbuckets;
	int64		kmin;
	uint64		pbase;			/* the first block of the addresses (0 for rows) */
	uint32		pmul;			/* the offset numbers of an address are below this (1 for rows) */
	uint32		zero1;
} SiftCPackPar;

/* The slots of a table of n keys, at most 3/4 full: exactly enough (exact), or the next power of two */

/* A slot is the fingerprint (the low 32 bits of the hash) over the row of a key with one row, or SIFT_CPOINT_LIST and the word offset of its list; it starts at the position the high 32 bits give */

/* The slot after p, wrapping at the end of the table */

/*
 * A table of heap addresses has the same slots with a 16 bit fingerprint over the 48 bit address of the key's only row (block << 16 | offset, the document key of
 * the units), or over SIFT_CPOINT_TID_LIST and the word offset of its list; a list is {u32 count (2 or more), u32 bytes, the bytes: the first address as a code
 * (block << 9 | offset) in LEB128, then the differences of the addresses after it}, padded to a word. A lookup returns addresses, so no unit is read.
 */

#define SIFT_GQ_MB		32			/* entries of a mini-block */

/* Appends the blob of key[0..m) (ascending) to out and returns its bytes; q buckets per mean gap */
extern uint32 sift_gq_encode(const int64 *key, uint32 m, uint32 q, StringInfo out);
/* kmin[0..m) of a blob of len bytes whose chunk starts at first, and its shift; false when the blob is malformed */
typedef bool (*SiftGqDecode) (const uint8 *b, uint32 len, uint32 m, int64 first, int64 *kmin, uint32 *sh);
/* The decoder of a SIMD level (scalar, AVX2 or NEON; the levels above it run its decoder), for the tests that compare them */
extern SiftGqDecode sift_gq_decode_for(SiftSimdLevel level);
/* The largest key of the bucket that starts at kmin (saturating at INT64_MAX) */
extern int64 sift_gq_kmax(int64 kmin, uint32 sh);

#define SIFT_ESET_ROWS		16384		/* the entries a set holds in memory before it writes a run (256 kB) */

/* Appends the vector of n >= 1 values */
extern void sift_cver_encode(const uint32 *v, uint32 n, StringInfo out);
/* Decodes the n values of a vector that is exactly len bytes; false when it is malformed */
extern bool sift_cver_decode(const uint8 *p, Size len, uint32 n, uint32 *out);

/* Xids compare as the server does for normal ones (wraparound); the summary of a unit and of a segment are in that order */

typedef struct SiftCRun
{
	uint8		kind;
	uint8		width;			/* bytes of an entry: 1, 2 or 4 (ORD only) */
	uint32		n;				/* rows of the unit */
	uint32		nvals;			/* rows with a value: the first entries, then nnull NULL rows ascending, then the rows that overflowed ascending */
	uint32		nnull;
	uint8		heads;			/* H: the unit also stores its first and last H keys of the run with the heap addresses of their rows (0: none) */
} SiftCRun;

/* The key a row sorts by: the chunk's key, with -0 and +0 of a float the same key (PostgreSQL compares them equal) */
static inline int64
sift_crun_key(const SiftColDef *def, int64 key)
{
	return (def->store == SIFT_COLS_F4 || def->store == SIFT_COLS_F8) && key == -1 ? 0 : key;
}

#endif	/* SIFT_COL_F1_PORTABLE_H */
