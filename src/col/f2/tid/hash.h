/*
 * col/f2/tid/hash.h - SEC_TID_HASH (0x0103), an optional section of a part of level 1 and up of a sift_table that has an index: a hash table from an address (the ctid of a row) to the
 * row that holds it, so that a lookup of one address reads two pages of the section and then the granule or the row-pack block of the row, and not every granule whose envelope of addresses
 * covers it (a part in key order has granules whose envelopes all cover the same range). A reader that does not know the section ignores it, and a part that holds it is not joined as it is
 * (col/granule/part/join.c).
 *
 *   SiftTidHashHdr, then nbuckets + 1 entry numbers, then nrows entries (the rows, ascending in a bucket)
 *
 * Version 2 (what is written): an entry is SiftTidHashSlotV2, the row of the part with a 16-bit tag of the address and its granule, a bucket holds SIFT_TID_HASH_V2_LOAD rows on average, and
 * the tag drops the other rows of the bucket, so a lookup names the granule and the row, not a bucket of granules. Version 1 (an entry is granule << 13 | row in it, load 4, no tag) is
 * still read. The buckets are a power of two, which the header names; the hash is sift_fmix64 of the address and never changes. The tag is never trusted alone: a reader checks the address
 * in the row it names.
 */
#ifndef SIFT_F2_TID_HASH_H
#define SIFT_F2_TID_HASH_H

#include "postgres.h"

#include "lib/stringinfo.h"
#include "port/pg_bitutils.h"
#include "utils/rel.h"

#include "col/ffi.h"
#include "col/f2/part/format.h"
#include "col/granule/granule.h"
#include "core/hash.h"

typedef struct SiftTidHashHdr
{
	uint32		magic;
	uint16		version;
	uint16		flags;
	uint32		log2_buckets;
	uint32		nrows;
} SiftTidHashHdr;

StaticAssertDecl(sizeof(SiftTidHashHdr) == 16, "the address hash header is 16 bytes");
StaticAssertDecl(offsetof(SiftTidHashHdr, log2_buckets) == 8, "log2_buckets is at byte 8");

typedef struct SiftTidHashSlotV2
{
	uint32		row_idx;		/* the row of the part, from 0 */
	uint16		fp16;			/* the low 16 bits of the hash of the address */
	uint16		granule_id;
} SiftTidHashSlotV2;

StaticAssertDecl(sizeof(SiftTidHashSlotV2) == 8, "an address hash entry is 8 bytes");
StaticAssertDecl(offsetof(SiftTidHashSlotV2, fp16) == 4, "fp16 is at byte 4");
StaticAssertDecl(offsetof(SiftTidHashSlotV2, granule_id) == 6, "granule_id is at byte 6");

typedef struct SiftTidHashSlotV3
{
	uint32		row_idx;		/* the row of the part, from 0 */
	uint32		granule_id;
	uint16		fp16;			/* the low 16 bits of the hash of the address */
	uint16		pad;
} SiftTidHashSlotV3;

StaticAssertDecl(sizeof(SiftTidHashSlotV3) == 12, "a v3 address hash entry is 12 bytes");
StaticAssertDecl(offsetof(SiftTidHashSlotV3, granule_id) == 4, "granule_id is at byte 4");
StaticAssertDecl(offsetof(SiftTidHashSlotV3, fp16) == 8, "fp16 is at byte 8");

typedef struct SiftTidHashHit
{
	uint32		row_idx;		/* the row of the part, from 0 */
	uint32		granule_id;
} SiftTidHashHit;

extern char *sift_tid_hash_build(const SiftRows *rows, uint16 level, const int *gstart, int ng, bool rpack, uint64 *len);

/* The section of a part whose addresses come granule after granule in the order of the rows (compaction, a join of parts): begin, add the addresses of each granule, end with the
 * directory of the granules. The bucket and the tag of each row are kept, so the addresses are read once */
typedef struct SiftTidHashBuild
{
	SiftTidHashHdr *hdr;
	uint32	   *bkt;
	uint16	   *fp;
	uint64		pos;
} SiftTidHashBuild;

extern void sift_tid_hash_build_begin(SiftTidHashBuild *b, uint64 nrows, uint32 ng, uint64 *len);
extern void sift_tid_hash_build_add(SiftTidHashBuild *b, const uint64 *tids, uint32 n);
extern char *sift_tid_hash_build_end(SiftTidHashBuild *b, const SiftGranuleDesc *dir, uint32 ng);

#endif							/* SIFT_F2_TID_HASH_H */
