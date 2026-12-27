/*
 * col/f1/point.h - the point directory of a leaf in a segment: an open addressing table with a slot for each
 * distinct key of the leaf (the key of a row, the code of a dictionary leaf), holding the 32-bit fingerprint of the key and either its only row or where the
 * list of its rows is, so that an equality or a short IN list finds its rows (and the units that hold them) with a probe or two, where the zones and
 * small-set summaries only cut the units that cannot hold the value. The table does not say that a row holds the value, only that its fingerprint matches:
 * the scans that use it (the access method of sift_col) have the heap check the condition again. Portable (core/host.h only).
 */
#ifndef SIFT_COL_POINT_H
#define SIFT_COL_POINT_H

#include "col/f1/enc/enc.h"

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

#endif
