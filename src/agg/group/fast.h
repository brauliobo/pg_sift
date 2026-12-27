/*
 * agg/group/fast.h - the fast paths of the groups of Sift Aggregate (CB-2):
 *   - a key of several fixed-width integer columns of at most 12 bytes in all (Q30, Q31, Q32, Q40, Q41) is packed into the 16 bytes of one inline slot key, so that the batch of a set of such keys
 *     takes the 16-ahead prefetching upsert of agg/ht/ht.h and builds no bytes, no arena and no hash of bytes;
 *   - the keys with a text column (Q10..Q18, Q33..Q39) build the bytes of the rows of a batch into one buffer, hash them in one pass, and upsert with the group and slot of a row SIFT_HT_PREFETCH
 *     rows ahead in the cache.
 */
#ifndef SIFT_AGG_GROUP_FAST_H
#define SIFT_AGG_GROUP_FAST_H

#include "postgres.h"

#include "agg/ht/ht.h"
#include "agg/kern/kern.h"
#include "agg/vec.h"
#include "core/scan_types.h"

/* The dictionary of a key column whose rows are codes (SVEC_DICT32): gen names the part it is of when it is the dictionary of the part (it is the same strings for every granule of the part), else 0 */
typedef struct SiftKeyDict
{
	SiftGranuleDict d;
	uint64		gen;
} SiftKeyDict;

#define SIFT_PACK_MAX_BYTES		12
#define SIFT_PACK_MAX_KEYS		12

typedef struct SiftPackSpec
{
	int			nk;
	uint8		width[SIFT_PACK_MAX_KEYS];
	bool		sign[SIFT_PACK_MAX_KEYS];
	uint8		shift[SIFT_PACK_MAX_KEYS];
} SiftPackSpec;

/* The hash of a packed key */
static inline uint64
sift_pack_hash(const SiftInlineKey16 *k)
{
	return sift_aggk_hash1(k->u64[0] ^ sift_aggk_hash1(k->u64[1]));
}

typedef struct SiftWideDictCache SiftWideDictCache;

typedef struct SiftWideBatch
{
	uint8	   *buf;
	size_t		cap;
	uint32	   *off;
	uint32	   *len;
	uint64	   *nulls;
	uint64	   *hash;
	uint16		cap_rows;
	SiftWideDictCache *dcache;
} SiftWideBatch;

#endif							/* SIFT_AGG_GROUP_FAST_H */
