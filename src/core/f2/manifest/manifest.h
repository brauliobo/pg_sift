/*
 * core/manifest.h - the manifest of format major 2: two levels of immutable, copy on write pages.
 *
 * Every part belongs to exactly one partition (part_id >= 1); an unkeyed index has the one partition 1, a keyed one tiles the key space with partitions [key_lo, key_hi).
 * Level 1 (SIFT_PT_PARTDIR) is a tree of at most 4 pages deep over SiftPartitionEntry, ordered by key_lo; level 2 (SIFT_PT_PARTLIST) is the chain of SiftPartDesc of one partition.
 * A commit writes the new pages of one partition's list and of the path to its entry (all taken from the metadata slabs), then one record of generic WAL switches the
 * root in block 0, bumps the manifest version and queues the replaced pages and the extents the edit releases (P1, P2, P4). No page is changed after it is published, and no state
 * outside the pages exists: a reader that has the root has the manifest.
 *
 * Commits of different partitions run side by side up to the switch; the version of the manifest, read again under block 0, sends the one that lost to build its pages
 * anew. A partition's heavyweight change lock serializes the writers of the same partition: slab and delete buffer appends included.
 */
#ifndef SIFT_MANIFEST_H
#define SIFT_MANIFEST_H

#include "core/host.h"

#include "core/f2/col_delta_anchor.h"
#include "core/f2/fsm/fsm.h"
#include "core/f2/manifest/tail.h"
#include "core/f2/meta.h"
#include "core/f2/tier.h"
#include "core/range.h"

#define SIFT_PARTDIR_MAGIC		0x50444952U		/* "PDIR" */
#define SIFT_PARTLIST_MAGIC		0x504C5354U		/* "PLST" */
#define SIFT_PARTDIR_MAX_LEVEL	3

/* The time columns of an index (the first two date or timestamp columns, the key's first): every part, partition and directory node keeps the exact least and greatest value of each */
#define SIFT_MANIFEST_TIME_COLS		2
#define SIFT_PARTITION_MERGE_BYTES	(UINT64_C(48) << 20)	/* neighbouring partitions merge while they hold less than this together */

#define SIFT_PARTENTRY_SPLITTING	(UINT32_C(1) << 1)
#define SIFT_PARTENTRY_HAS_TIME0	(UINT32_C(1) << 2)	/* time_min[0] and time_max[0] bound every part of the partition (an empty range when it has none) */
#define SIFT_PARTENTRY_HAS_TIME1	(UINT32_C(1) << 3)
#define SIFT_PARTENTRY_HOT_ACTIVE	(UINT32_C(1) << 4)	/* the partition has a hot part or a slab: rows newer than the bounds may be there */
#define SIFT_PARTENTRY_PACK_SHIFT	6
#define SIFT_PARTENTRY_PACK_MASK	(UINT32_C(3) << SIFT_PARTENTRY_PACK_SHIFT)
#define SIFT_PARTENTRY_L1_SUMMARY	(UINT32_C(1) << 9)
#define SIFT_PARTENTRY_HAS_HOT_PART	(UINT32_C(1) << 10)
#define SIFT_PARTENTRY_SMALL_L1_SHIFT	11
#define SIFT_PARTENTRY_SMALL_L1_MAX	UINT32_C(3)	/* the small L1 parts (sift_part_small) are counted up to this */
#define SIFT_PARTENTRY_SMALL_L1_MASK	(SIFT_PARTENTRY_SMALL_L1_MAX << SIFT_PARTENTRY_SMALL_L1_SHIFT)
#define SIFT_PARTENTRY_L1_HIGH_MASK	UINT32_C(0xffff0000)

/*
 * The summary part of one scope: a scope has no replicated partitions, its part is anchored in the scope directory (a chain of SIFT_PT_SCOPEDIR pages the metapage names) and the
 * directory is swapped by the same commit as the entity parts. The number of scopes is not limited by the format.
 */
typedef struct SiftManifestScopeRef
{
	uint16		scope_ord;		/* 0..SIFT_SCOPE_ORD_MAX */
	uint8		flags;			/* SIFT_SCOPEREF_ACTIVE, SIFT_SCOPEREF_PREBUILT or 0 */
	uint8		pad;
	BlockNumber header_blk;		/* the header page of the SIFT_PART_FLAG_SCOPE part, or InvalidBlockNumber */
	uint64		meta_gen;		/* part_gen of that part */
} SiftManifestScopeRef;

StaticAssertDecl(sizeof(SiftManifestScopeRef) == 16, "SiftManifestScopeRef is 16 bytes");

#define SIFT_SCOPEREF_ACTIVE	1
#define SIFT_SCOPEREF_PREBUILT	2		/* built by the first pass of a concurrent build: no read opens it, the validation pass patches it into the active one */
#define SIFT_SCOPEREF_LINEAGE	4		/* durable compaction lineage log part (scope_ord == SIFT_SCOPE_LINEAGE_ORD) */
#define SIFT_SCOPEREF_LIVE		(SIFT_SCOPEREF_ACTIVE | SIFT_SCOPEREF_LINEAGE)	/* live extent in scope dir considered by tail relocation */
#define SIFT_SCOPEREF_HELD		(SIFT_SCOPEREF_ACTIVE | SIFT_SCOPEREF_PREBUILT | SIFT_SCOPEREF_LINEAGE)	/* the ref owns the blocks of its part */
#define SIFT_SCOPE_ORD_MAX		65534
#define SIFT_SCOPE_LINEAGE_ORD	SIFT_SCOPE_ORD_MAX

#define SIFT_SCOPEDIR_MAGIC		0x53435044U		/* "SCPD" */

/* One page of the scope directory: the scope refs in ascending scope_ord, the next page of the chain after them */
typedef struct SiftScopeDirPageData
{
	uint32		magic;
	uint16		nentries;
	uint16		flags;			/* reserved, 0 */
	uint32		crc32c;
	BlockNumber next_blk;		/* the next SIFT_PT_SCOPEDIR page, or InvalidBlockNumber */
	uint64		manifest_version;
	uint64		scope_dir_gen;
	SiftManifestScopeRef entries[FLEXIBLE_ARRAY_MEMBER];
} SiftScopeDirPageData;

StaticAssertDecl(offsetof(SiftScopeDirPageData, entries) == 32, "SiftScopeDirPageData header is 32 bytes");

#define SIFT_SCOPEDIR_CAP		((SIFT_PAGE_PAYLOAD - offsetof(SiftScopeDirPageData, entries)) / sizeof(SiftManifestScopeRef))

/* What a chain of pages (a slab, pending deletes) holds, read from its page headers: it changes with every append or rewrite of a page */
typedef struct SiftChainStamp
{
	uint64		lsn;			/* sum of the page LSNs */
	uint64		count;			/* rows or records of the pages */
	uint32		pages;
	FullTransactionId max_xid;
} SiftChainStamp;

/*
 * The key of the end of the key space is all zero bytes in key_hi, as the lower bound of the first partition is in key_lo. The time bounds are those of the immutable parts of its list, not of the
 * rows of its slab (the slab is always read): a partition with no part has the empty range [INT64_MAX, INT64_MIN].
 */
typedef struct SiftPartitionEntry
{
	uint64		part_id;
	uint8		key_lo[SIFT_BOUND_BYTES];
	uint8		key_hi[SIFT_BOUND_BYTES];

	BlockNumber manifest_blk;	/* head of the PartList chain, or InvalidBlockNumber */
	uint32		nparts;
	uint64		manifest_gen;

	BlockNumber l0_slab_blk;
	BlockNumber pend_del_blk;
	uint32		flags;			/* SIFT_PARTENTRY_* */
	uint16		l1_count_low;	/* low bits of L1 count, or legacy hot part count */
	uint16		l0_count;

	uint64		total_rows;
	uint64		total_dead;
	uint64		total_bytes;
	FullTransactionId min_xid;
	FullTransactionId max_xid;

	int64		time_min[SIFT_MANIFEST_TIME_COLS];
	int64		time_max[SIFT_MANIFEST_TIME_COLS];
} SiftPartitionEntry;

StaticAssertDecl(sizeof(SiftPartitionEntry) == 192, "SiftPartitionEntry must be 192 bytes");
StaticAssertDecl(offsetof(SiftPartitionEntry, manifest_blk) == 88, "SiftPartitionEntry.manifest_blk at 88");
StaticAssertDecl(offsetof(SiftPartitionEntry, l0_slab_blk) == 104, "SiftPartitionEntry.l0_slab_blk at 104");
StaticAssertDecl(offsetof(SiftPartitionEntry, pend_del_blk) == 108, "SiftPartitionEntry.pend_del_blk at 108");
StaticAssertDecl(offsetof(SiftPartitionEntry, flags) == 112, "SiftPartitionEntry.flags at 112");
StaticAssertDecl(offsetof(SiftPartitionEntry, l1_count_low) == 116, "SiftPartitionEntry.l1_count_low at 116");
StaticAssertDecl(offsetof(SiftPartitionEntry, l0_count) == 118, "SiftPartitionEntry.l0_count at 118");

static inline bool
sift_partentry_has_l1_count(const SiftPartitionEntry *e)
{
	return (e->flags & SIFT_PARTENTRY_L1_SUMMARY) != 0;
}

static inline uint32
sift_partentry_l1_count(const SiftPartitionEntry *e)
{
	Assert(sift_partentry_has_l1_count(e));
	return (e->flags & SIFT_PARTENTRY_L1_HIGH_MASK) | e->l1_count_low;
}

static inline uint32
sift_partentry_small_l1_count(const SiftPartitionEntry *e)
{
	Assert(sift_partentry_has_l1_count(e));
	return (e->flags & SIFT_PARTENTRY_SMALL_L1_MASK) >> SIFT_PARTENTRY_SMALL_L1_SHIFT;
}

/* Explicit disk encode/decode boundary for tail-backed vs legacy entries. */
static inline bool
sift_partentry_is_tail_backed(const SiftPartitionEntry *e)
{
	return (e->flags & SIFT_PARTENTRY_TAIL_BACKED) != 0;
}

static inline BlockNumber
sift_partentry_disk_tail_blk(const SiftPartitionEntry *e)
{
	return sift_partentry_is_tail_backed(e) ? e->pend_del_blk : InvalidBlockNumber;
}

static inline void
sift_partentry_encode_tail(SiftPartitionEntry *e, BlockNumber tail_blk)
{
	e->flags |= SIFT_PARTENTRY_TAIL_BACKED;
	e->l0_slab_blk = InvalidBlockNumber;
	e->pend_del_blk = tail_blk;
}

/* time_min[0] and time_max[0] bound every row of the partition: it knows the bounds of its parts and has no slab or mutable tail */
#define sift_partentry_bounds_time0(e) \
	((!sift_partentry_is_tail_backed(e) ? (e)->l0_slab_blk == InvalidBlockNumber : sift_partentry_disk_tail_blk(e) == InvalidBlockNumber) && \
	 ((e)->flags & SIFT_PARTENTRY_HAS_TIME0))

static inline BlockNumber
sift_part_l0_head(Relation rel, const SiftPartitionEntry *e)
{
	SiftPartTailView tv;

	if (!sift_partentry_is_tail_backed(e))
		return e->l0_slab_blk;
	sift_part_tail_read(rel, e, &tv);
	return tv.l0_head;
}

static inline BlockNumber
sift_part_pd_head(Relation rel, const SiftPartitionEntry *e)
{
	SiftPartTailView tv;

	if (!sift_partentry_is_tail_backed(e))
		return e->pend_del_blk;
	sift_part_tail_read(rel, e, &tv);
	return tv.pd_head;
}

static inline bool
sift_part_has_col_delta(Relation rel, const SiftPartitionEntry *e)
{
	SiftPartTailView tv;

	if ((e->flags & SIFT_PARTENTRY_HAS_COL_DELTA) == 0)
		return false;
	if (!sift_partentry_is_tail_backed(e))
		return true;
	sift_part_tail_read(rel, e, &tv);
	return tv.has_col_delta;
}

/* The subtree's bounds of the first time column: those of its partitions' parts, and everything for a partition that has a slab */
typedef struct SiftPartDirKey
{
	BlockNumber child_blk;
	uint32		pack_count;	/* encoded candidate count, previously the subtree partition count */
	uint8		key_lo[SIFT_BOUND_BYTES];
	int64		time0_min;
	int64		time0_max;
} SiftPartDirKey;

StaticAssertDecl(sizeof(SiftPartDirKey) == 64, "SiftPartDirKey must be 64 bytes");

typedef struct SiftPartDirPageData
{
	uint32		magic;
	uint16		level;			/* 0: leaf (SiftPartitionEntry), 1..3: interior (SiftPartDirKey) */
	uint16		nentries;
	uint32		crc32c;
	uint32		pack_count;		/* sum of the candidate counts of the entries plus one, zero on old pages */
	uint64		manifest_version;
} SiftPartDirPageData;

StaticAssertDecl(sizeof(SiftPartDirPageData) == 24, "SiftPartDirPageData header is 24 bytes");

#define SIFT_PARTDIR_LEAF_CAP	((SIFT_PAGE_PAYLOAD - sizeof(SiftPartDirPageData)) / sizeof(SiftPartitionEntry))
#define SIFT_PARTDIR_INT_CAP	((SIFT_PAGE_PAYLOAD - sizeof(SiftPartDirPageData)) / sizeof(SiftPartDirKey))

#define SIFT_PART_EXT_REMOTE		(UINT8_C(1) << 0)	/* the payload lives in remote storage (the directory of SIFT_PT_TIERDIR); header_blk is InvalidBlockNumber while it is evicted */
#define SIFT_PART_EXT_KEY_MARKS		(UINT8_C(1) << 1)	/* the part carries SEC_KEY_MARKS (col/f2/part/format.h) */
#define SIFT_PART_EXT_COL_STATS		(UINT8_C(1) << 2)	/* the part carries SEC_COL_STATS (col/f2/part/format.h) */
#define SIFT_PART_EXT_EXPIRED		(UINT8_C(1) << 3)	/* the time to live of the part is over; a manifest commit drops it */
#define SIFT_PART_EXT_SLAB			(UINT8_C(1) << 4)	/* of a descriptor made in memory, never stored: the micro-slab at header_blk of nrows rows, as a part a standby reads (col/f2/slab_view.h) */
#define SIFT_PART_EXT_PREAGG		(UINT8_C(1) << 5)	/* the part carries SEC_PREAGG v2 cubes */
#define SIFT_PART_EXT_TID_HASH		(UINT8_C(1) << 6)	/* the part carries SEC_TID_HASH for O(1) ctid locate on key-ordered parts */
#define SIFT_PART_EXT_ROW_PACK		(UINT8_C(1) << 7)	/* the part carries SEC_ROW_PACK 64-row LZ4 micro-blocks */

typedef struct SiftPartDesc
{
	uint64		part_gen;
	uint8		level;			/* 0: an L0 micro-part, 1 and up: compacted */
	uint8		ext_flags;		/* SIFT_PART_EXT_*: what the part carries or where it lives, beyond the flags of its header */
	uint16		flags;			/* the flags of the part header (col/part_format.h) */
	BlockNumber header_blk;

	BlockNumber dv_blk;			/* the deletion vector, or InvalidBlockNumber */
	uint32		dv_nblocks;
	uint64		dv_gen;

	FullTransactionId min_xid;
	FullTransactionId max_xid;
	FullTransactionId dv_max_xid;

	uint64		nrows;
	uint64		ndead;
	uint64		nbytes;

	uint8		key_lo[SIFT_BOUND_BYTES];	/* the least and the greatest sort key of the part */
	uint8		key_hi[SIFT_BOUND_BYTES];

	int64		time_min[SIFT_MANIFEST_TIME_COLS];	/* valid with SIFT_PART_FLAG_HAS_TIME0 / _TIME1 (col/part_format.h) */
	int64		time_max[SIFT_MANIFEST_TIME_COLS];

	uint64		tid_min;		/* the least and the greatest address of the rows of the part (SEC_TID_INDEX); tid_max 0: no envelope is known */
	uint64		tid_max;

	BlockNumber col_delta_blk;	/* the SIFT_PT_COL_DELTA chain of the part, or InvalidBlockNumber */
	uint32		col_delta_nblocks;
	uint64		col_delta_gen;
	uint32		ngranules;		/* 0 in an older manifest */
	uint32		section_flags;

	uint64		dv_nrows;		/* dead rows counted in dv_blk when SIFT_PART_DESC_DV_META */
	int64		dv_time_min;	/* time envelope of dead rows in dv_blk */
	int64		dv_time_max;
	uint64		variant_exact_mask; /* bit c (0..63): leaf c is direct and exact when SIFT_PART_DESC_EXACT_MASK */
	int64		member_min;		/* member range & 256-bit entity Bloom when SIFT_PART_DESC_MEMBER_BLOOM */
	int64		member_max;
	uint64		member_bloom[4];
} SiftPartDesc;

#define SIFT_PART_DESC_KNOWN_SECTIONS (UINT32_C(1) << 0)
#define SIFT_PART_DESC_VARIANT_EXC (UINT32_C(1) << 1)
#define SIFT_PART_DESC_EXACT_MASK (UINT32_C(1) << 2)
#define SIFT_PART_DESC_MEMBER_BLOOM (UINT32_C(1) << 3)
#define SIFT_PART_DESC_DV_META (UINT32_C(1) << 4)
#define SIFT_PART_DESC_DV_TAIL_KNOWN (UINT32_C(1) << 5)
#define SIFT_PART_DESC_HAS_DELTA_TAIL (UINT32_C(1) << 6)
/* Format 2.1 per-part descriptor capability bits (0 on Format 2.0 parts; mixed 2.0 + 2.1 parts coexist in one manifest) */
#define SIFT_PART_DESC_F21_FORMAT21 (UINT32_C(1) << 8)
#define SIFT_PART_DESC_F21_WIDE (UINT32_C(1) << 9)
#define SIFT_PART_DESC_F21_DYN_JSONB (UINT32_C(1) << 10)
#define SIFT_PART_DESC_F21_COPART_HYBRID (UINT32_C(1) << 11)
/* Format 2.3 per-part descriptor capability bits */
#define SIFT_PART_DESC_FORMAT23 (UINT32_C(1) << 12)
#define SIFT_PART_DESC_AGG_TOTALS (UINT32_C(1) << 13)
#define SIFT_PART_DESC_UNIQUE_FILTER (UINT32_C(1) << 14)
/* Format 2.4 per-part descriptor capability bit */
#define SIFT_PART_DESC_FORMAT24 (UINT32_C(1) << 15)

#define SIFT_PARTLIST_FLAG_GRANULES (UINT16_C(1) << 1)
#define SIFT_PARTLIST_FLAG_DELTA	(UINT16_C(1) << 2)	/* Format 2.1 append-only manifest delta page (SIFT_F21_LOG_MANIFEST) */
#define SIFT_PARTLIST_DELTA_MAX_DEPTH 64

typedef struct SiftPartListDeltaHdr
{
	uint64		prev_gen;		/* manifest_gen of next_blk (0 when next_blk == InvalidBlockNumber) */
	uint16		delta_depth;	/* 1 for first delta over checkpoint, +1 per prepended delta */
	uint16		ndrop;			/* dropped part_gen count following this header */
	uint16		nadd;			/* added SiftPartDesc count following drops */
	uint16		nupdate;		/* updated SiftPartDesc count following adds */
	uint32		pad[4];
} SiftPartListDeltaHdr;

StaticAssertDecl(sizeof(SiftPartListDeltaHdr) == 32, "SiftPartListDeltaHdr must be 32 bytes");

StaticAssertDecl(sizeof(SiftPartDesc) == 312, "SiftPartDesc must be 312 bytes");
StaticAssertDecl(offsetof(SiftPartDesc, part_gen) == 0, "SiftPartDesc.part_gen at offset 0");
StaticAssertDecl(offsetof(SiftPartDesc, section_flags) == 228, "SiftPartDesc.section_flags at offset 228");
StaticAssertDecl(offsetof(SiftPartDesc, variant_exact_mask) == 256, "SiftPartDesc.variant_exact_mask at offset 256");
StaticAssertDecl(sizeof(((SiftPartDesc *) 0)->section_flags) == 4, "SiftPartDesc.section_flags must be 32 bits");

/* No row of the part has an address in [lo, hi]: an address has an offset, so a part with tid_max 0 has no envelope and is never excluded */
static inline bool
sift_part_tid_excludes(const SiftPartDesc *d, uint64 lo, uint64 hi)
{
	return d->tid_max != 0 && (d->tid_max < lo || d->tid_min > hi);
}

typedef struct SiftPartListPageData
{
	uint32		magic;
	uint16		nparts;
	uint16		flags;
	uint32		crc32c;
	BlockNumber next_blk;
	uint64		part_id;
	uint64		manifest_gen;
	SiftPartDesc parts[FLEXIBLE_ARRAY_MEMBER];
} SiftPartListPageData;

StaticAssertDecl(offsetof(SiftPartListPageData, parts) == 32, "SiftPartListPageData header is 32 bytes");

/* The parts of a list page: what the page holds in front of the anchor of the partition's column delta chain (core/f2/col_delta_anchor.h), which the first page of a list keeps behind its parts */
#define SIFT_PARTLIST_CAP		((SIFT_PAGE_PAYLOAD - offsetof(SiftPartListPageData, parts) - sizeof(SiftColDeltaAnchor)) / sizeof(SiftPartDesc))

/* An edit of one partition (named by part_id and its key_lo, as a reader got them): the parts dropped by generation, added, and replaced by generation (a new deletion vector) */
typedef struct SiftManifestEdit
{
	uint64		part_id;
	const uint8 *key_lo;
	const uint64 *drop_gens;
	int			ndrop;
	const SiftPartDesc *add_parts;
	int			nadd;
	uint32		key_sig;		/* the key the added parts are in (col/f2/key_sig.h); 0 only for an index */
	const SiftPartDesc *update_parts;
	int			nupdate;
	const SiftPartDesc *expect_parts;	/* NULL, or nupdate descriptors as the caller read them under the partition lock: the commit fails when the manifest holds others */
	BlockNumber new_l0_slab_blk;
	uint32		new_l0_pages;
	uint64		new_l0_rows;
	bool		set_l0_slab;
	bool		set_l0_bounds;
	SiftL0Bounds new_l0_bounds;
	BlockNumber new_pend_del_blk;
	uint32		new_pend_del_pages;
	uint64		new_pend_del_recs;
	bool		set_pend_del;
	bool		relist;			/* the list of the partition is written again, whatever the edit changes: a page of it has to come down from the end of the file */
	bool		set_col_delta;	/* new_col_delta replaces the anchor of the partition's column delta chain; no chain (delta_head_blkno invalid) clears SIFT_PARTENTRY_HAS_COL_DELTA */
	SiftColDeltaAnchor new_col_delta;
	const SiftExtent *release;	/* the extents of the dropped parts and replaced deletion vectors, queued for reuse */
	int			nrelease;
	const BlockNumber *struct_release;	/* retired PartTail / CDDIR pages routed to structural reclaim (struct_q) */
	int			nstruct_release;
	const SiftManifestScopeRef *update_scopes;	/* swapped into the metapage by scope_ord in the same record */
	int			nupdate_scopes;
	const SiftManifestScopeRef *expect_scopes;	/* NULL, or nupdate_scopes refs that must match current scope dir (for online tail moves) */
	volatile bool *scope_applied;	/* if non-NULL with expect_scopes, set to whether every expected ref matched */
	volatile bool *committed;	/* if non-NULL, set to true as soon as WAL commit succeeds */
	bool		relist_scopes;	/* rewrite the scope directory chain in place even if refs are unchanged (for slab rehoming) */
	const SiftTierPartRef *set_tier;	/* added to the tier directory, or replacing the ref of their part_gen, in the same record */
	int			nset_tier;
	const uint64 *drop_tier_gens;	/* removed from the tier directory in the same record */
	int			ndrop_tier;
} SiftManifestEdit;

/* The entries of the partitions that overlap [lo, hi) (NULL: unbounded), in key order, and the pages the descent read */
typedef struct SiftManifestRead
{
	SiftPartitionEntry *entries;
	int			n;
	int			pages;
	uint64		version;
	BlockNumber path_hi;
} SiftManifestRead;

/* One relation per cursor. Only the fences and owner remain useful until revalidation. */
typedef struct SiftManifestRoute
{
	SiftPartitionEntry entry;
	uint64		version;
} SiftManifestRoute;

static inline void
sift_manifest_route_reset(SiftManifestRoute *route)
{
	route->entry.part_id = 0;
}

typedef struct SiftRouteStats
{
	uint64		entries;
	uint64		descents;
	uint64		pages;
	uint64		misses;
	uint64		checks;
	uint64		moved;
	uint64		stages;
	uint64		deletes;
} SiftRouteStats;

extern SiftRouteStats sift_route_stats;
extern const SiftPartitionEntry *sift_manifest_route(Relation rel, SiftManifestRoute *route, const uint8 *key);
extern bool sift_manifest_route_check(Relation rel, uint64 part_id, const uint8 *lo, const uint8 *hi, SiftPartitionEntry *out);
extern bool sift_manifest_contains(const uint8 *lo, const uint8 *hi, const uint8 *key);

/* Whether the key range [lo, hi) meets [qlo, qhi); NULL bounds are unbounded */
extern bool sift_manifest_overlaps(const uint8 *lo, const uint8 *hi, const uint8 *qlo, const uint8 *qhi);

/* Whether the closed range [lo, hi] meets the bounds [tmin, tmax] of time column slot (a range that is empty meets none) */
static inline bool
sift_time_meets(int64 tmin, int64 tmax, int64 lo, int64 hi)
{
	return tmin <= tmax && lo <= tmax && hi >= tmin;
}

typedef struct SiftManifestPublish
{
	LWLock	   *lock;
	uint32		holdoff;
} SiftManifestPublish;

extern SiftManifestPublish sift_manifest_publish_lock(Relation rel, LWLockMode mode);
extern void sift_manifest_publish_unlock(SiftManifestPublish publish);

typedef struct SiftStructRead
{
	Relation rel;
	Buffer meta;
	uint32 holdoff;
	struct SiftStructRead *outer;
} SiftStructRead;

extern void sift_struct_read_begin(Relation rel, SiftStructRead *read);
/* A struct read that holds Block 0 share-locked to its end; the struct reads nested in it reuse that lock */
extern void sift_struct_read_lock(Relation rel, SiftStructRead *read);
extern void sift_struct_read_end(SiftStructRead *read);
/* Block 0 of rel when a struct read of this backend holds it share-locked, else InvalidBuffer: a reader nested in that read reads the held page */
extern Buffer sift_struct_read_meta(Relation rel);
/* True when this backend has an open SiftStructRead (either epoch-protected or Block 0 share-locked) */
extern bool sift_struct_read_active(void);

struct SiftColMetaPageData;
extern SiftManifestRead sift_manifest_read_directory(Relation rel, struct SiftColMetaPageData *page, SiftManifestScopeRef **scopes, int *nscopes);
extern SiftManifestRead sift_manifest_read_range(Relation rel, const uint8 *lo, const uint8 *hi);
extern SiftManifestRead sift_manifest_read_packable(Relation rel);
extern bool sift_manifest_pack_due(Relation rel);
extern SiftManifestRead sift_manifest_read_leaf_from(Relation rel, const uint8 *lo);

typedef bool (*SiftManifestMatch)(Relation rel, const SiftPartitionEntry *entry, void *arg);

/* Search in key order, keeping only the directory pages on the current path. */
extern bool sift_manifest_any_partition(Relation rel, SiftManifestMatch match, void *arg);

/*
 * Takes the change lock of the partition (part_id, key_lo) and returns its entry, read under the lock, with *mr the read it is in. A split or a merge that ran since the caller read the manifest may have
 * moved the partition (a merge drops one of two and may move the lower bound of the other): the lock is then let go and taken for the partition that holds key_lo now, and *part_id and *key_lo name it.
 * The caller releases the change lock for *part_id.
 */
extern void sift_manifest_lock_part(Relation rel, uint64 *part_id, const uint8 **key_lo, SiftPartitionEntry *entry);
extern void sift_manifest_find_key(Relation rel, const uint8 *key, SiftPartitionEntry *out);
extern uint64 sift_manifest_find_key_ver(Relation rel, const uint8 *key, SiftPartitionEntry *out);

/* The live entry of a partition, read now: false when the manifest has no such partition (a split or merge took it); call it under the partition's lock, never from an earlier read */
extern bool sift_manifest_find_entry(Relation rel, uint64 part_id, const uint8 *key_lo, SiftPartitionEntry *out);
extern bool sift_manifest_find_entry_ver(Relation rel, uint64 part_id, const uint8 *key_lo, SiftPartitionEntry *out, uint64 *ver_out);

static inline bool
sift_manifest_entry_unchanged(const SiftPartitionEntry *a, const SiftPartitionEntry *b)
{
	return a->part_id == b->part_id &&
		a->manifest_gen == b->manifest_gen &&
		a->manifest_blk == b->manifest_blk &&
		a->l0_slab_blk == b->l0_slab_blk &&
		a->pend_del_blk == b->pend_del_blk &&
		a->flags == b->flags;
}

/* True while the targeted partition entry is still live and structurally unchanged; advances *ver_out on unrelated publications. */
extern bool sift_manifest_entry_current(Relation rel, const SiftPartitionEntry *entry, uint64 version, uint64 *ver_out);

/* The parts of a partition, in the order of their list */
extern SiftPartDesc *sift_manifest_read_parts(Relation rel, const SiftPartitionEntry *entry, int *nparts);
/* Returns NULL if the complete list does not fit in the remaining page budget. */
extern SiftPartDesc *sift_manifest_read_parts_bounded(Relation rel, const SiftPartitionEntry *entry, int *nparts, int *left, BlockNumber *highest);

/* The anchor of the column delta chain of the partition, read from the first page of its part list; no chain when the entry does not say it has one (no page is read) */
extern SiftColDeltaAnchor sift_manifest_read_col_delta(Relation rel, const SiftPartitionEntry *entry);
/* The anchors read so far go: a file truncated in place (ON COMMIT DELETE ROWS, a TRUNCATE of a relation made in the transaction) gives its part lists the same generations and blocks again */
extern void sift_manifest_anchor_forget(void);

/* The scope refs the metapage's directory chain holds, ascending by scope_ord; NULL and *nscopes = 0 without reading a page when the index has no scope */
extern SiftManifestScopeRef *sift_manifest_read_scopes(Relation rel, const struct SiftColMetaPageData *meta, int *nscopes);

/* The refs of the tier directory the metapage names, ascending by part_gen; NULL and *ntier = 0 without reading a page when no part is in object storage */
extern BlockNumber *sift_manifest_tier_blocks(Relation rel, const struct SiftColMetaPageData *meta, int *nblocks);
extern SiftTierPartRef *sift_manifest_read_tier(Relation rel, const struct SiftColMetaPageData *meta, int *ntier);
/* O(log N) point and batch lookup in the CoW tier directory B+tree (no full-directory copy) */
extern bool sift_manifest_find_tier(Relation rel, const struct SiftColMetaPageData *meta, uint64 part_gen, SiftTierPartRef *out, int *pages_read);
extern int	sift_manifest_find_tier_batch(Relation rel, const struct SiftColMetaPageData *meta, const uint64 *part_gens, int n, SiftTierPartRef *out, bool *found, int *pages_read);

/* Applies the edit to its partition atomically; returns the version of the manifest it made */
extern uint64 sift_manifest_commit(Relation rel, const SiftManifestEdit *edit);

/*
 * The same for an edit of the directories only (scopes, projections), which names no partition: it is committed as an edit of the first partition, found under that partition's change lock,
 * so that a merge that dropped the partition first seen meanwhile never makes it fail; edit->part_id and edit->key_lo are set
 */
extern uint64 sift_manifest_commit_directory(Relation rel, SiftManifestEdit *edit);

/* Applies the edits of several partitions, whose locks the caller holds, atomically in one commit; returns the version of the manifest it made */
extern uint64 sift_manifest_commit_many(Relation rel, const SiftManifestEdit *edits, int n);

/*
 * The partitions whose pages lie at or above block lo, so that an edit that changes nothing (a commit writes the pages of the part list of its partition and of the path from its leaf to the root
 * anew, in the lowest free pages of the slabs) brings them below it: the partitions whose part list is there, and for each page of the directory there the first partition under it
 */
extern bool sift_manifest_scopedir_from(Relation rel, BlockNumber lo);

/* Cuts the new partition [split_key, key_hi) off the end of a partition none of whose parts reaches split_key; returns its id */
extern uint64 sift_manifest_split(Relation rel, uint64 part_id, const uint8 *key_lo, const uint8 *split_key);

/* Set the sorted split bounds of a newly initialized manifest before build workers start. Returns the first new partition ID. */
extern uint64 sift_manifest_split_empty(Relation rel, const uint8 (*keys)[SIFT_BOUND_BYTES], int n);

/* Merges an empty partition into its neighbour that comes just before or after it: the neighbour's range grows over it */
extern void sift_manifest_merge(Relation rel, uint64 keep_id, const uint8 *keep_lo, uint64 drop_id, const uint8 *drop_lo);
/* Takes (acquire) or lets go the locks of two partitions in the order a split or a merge takes them: a merge judged under them sees every commit of a writer to either */
extern void sift_manifest_lock_pair(Relation rel, uint64 a, uint64 b, bool acquire);

/* Reserves n generations of parts, deletion vectors and manifest pages (P6): the first of them; and one partition id */
extern uint64 sift_manifest_new_gen(Relation rel, uint32 n);
extern uint64 sift_manifest_new_part_id(Relation rel);
extern uint64 sift_manifest_new_part_ids(Relation rel, int n);

/* The empty root leaf of a new index: partition 1, the whole key space */
extern void sift_partdir_build_root(Page page, bool tail_backed);

/* Walks the whole manifest and checks it: ranges tile the key space, counts and sums match the metapage; ERROR otherwise */
extern uint64 sift_manifest_check(Relation rel);
extern void sift_mf_combine_init(void);

#endif							/* SIFT_MANIFEST_H */
