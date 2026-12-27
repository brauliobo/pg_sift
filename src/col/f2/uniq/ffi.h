#ifndef SIFT_COL_F2_UNIQ_FFI_H
#define SIFT_COL_F2_UNIQ_FFI_H

#include "postgres.h"
#include "access/transam.h"
#include "storage/itemptr.h"
#include "storage/relfilelocator.h"
#include "access/genam.h"
#include "access/tableam.h"
#include "nodes/execnodes.h"
#include "utils/rel.h"
#include "utils/tuplesort.h"
#include "col/f2/meta.h"
#include "utils/memutils.h"
#include "col/granule/granule.h"
#include "core/hash.h"

#define SIFT_UNIQ_SHM_STRIPES	256
#define SIFT_UNIQ_SHM_BUCKETS	65536
#define SIFT_UNIQ_SHM_SLOTS		131072
#define SIFT_UNIQ_INLINE_MAX	16			/* the canonical bytes of a key of at most this many are kept in the entry */

typedef struct SiftShmUniqEntry
{
	RelFileLocator locator;		/* 12 B: the unique index */
	uint32		key_hash;		/* 4 B: the hash of the key by the hash functions of its types (numeric 1.0 and 1.00 hash alike) */
	uint64		key_fp64;		/* 8 B: another 64-bit hash of the same key */
	TransactionId xid;			/* 4 B: the (sub)transaction that staged the row */
	uint32		prev_slot;			/* 4 B */
	uint64		heap_tid;		/* 8 B: the heap tuple of the row, packed (block << 16 | offset) */
	uint8		inline_key[SIFT_UNIQ_INLINE_MAX];	/* 16 B: the canonical bytes of the key when inline_len says so */
	uint16		inline_len;		/* 2 B: the length of inline_key, or SIFT_UNIQ_LEN_EXTERNAL */
	uint16		state;			/* 2 B: SiftUniqSlotState */
	uint32		next_slot;		/* 4 B: the next entry of the bucket, plus one; 0 ends it */
} SiftShmUniqEntry;

StaticAssertDecl(sizeof(SiftShmUniqEntry) == 64, "an entry of the unique key registry is one cache line");
StaticAssertDecl(offsetof(SiftShmUniqEntry, heap_tid) == 32, "heap_tid of an entry is at byte 32");
StaticAssertDecl(offsetof(SiftShmUniqEntry, inline_key) == 40, "inline_key of an entry is at byte 40");
StaticAssertDecl(SIFT_UNIQ_SHM_SLOTS % SIFT_UNIQ_SHM_STRIPES == 0 && SIFT_UNIQ_SHM_BUCKETS % SIFT_UNIQ_SHM_STRIPES == 0, "every stripe has the same entries and buckets");

/*
 * aminsert of a unique index with checkUnique other than UNIQUE_CHECK_NO: a duplicate of a live row, or of one a running transaction wrote, is 23505 (UNIQUE_CHECK_YES) or is reported by
 * the result false once the row is in (UNIQUE_CHECK_PARTIAL: the constraint is deferred or the statement is an ON CONFLICT); UNIQUE_CHECK_EXISTING only checks the row, which is in already. The result
 * is true when the key is known unique.
 */
extern bool sift_f2_unique_insert(Relation index, Relation heap, Datum *values, bool *isnull, ItemPointer heap_tid, IndexUniqueCheck check, IndexInfo *info);

typedef struct SiftF2UniqueBuild SiftF2UniqueBuild;
struct SiftF2Rel;
struct StageSliceCursor;

extern bool sift_f2_unique_order_matches(Relation index, const struct SiftF2Rel *f);

typedef struct SiftUniqFilterHdr
{
	uint32		magic;
	uint16		version;
	uint8		nprobes;
	uint8		flags;
	uint32		nblocks;
	uint32		nkeys;
} SiftUniqFilterHdr;

StaticAssertDecl(sizeof(SiftUniqFilterHdr) == 16, "SiftUniqFilterHdr must be 16 bytes");

typedef struct SiftUniqFilterBuild SiftUniqFilterBuild;

#endif	/* SIFT_COL_F2_UNIQ_FFI_H */
