#ifndef SIFT_DERIVED_LIST_DEPS_H
#define SIFT_DERIVED_LIST_DEPS_H

#include "postgres.h"
#include "access/attnum.h"
#include "col/api/journal.h"
#include "col/f2/lookup/sec.h"

/*
 * Compact per-granule dependency header stored at the front of each granule's
 * ref span when SIFT_DERIVED_LIST_DEPS is set in SiftDerivedListHdr.flags.
 * Followed by:
 *   int64  fks[n_fks]           (sorted ascending distinct entity IDs)
 *   uint64 map_hashes[n_maps]   (sorted ascending distinct composite mapping hashes, including misses)
 *   SiftDerivedListRef[...]     (exact probe records for candidate verification)
 */
typedef struct SiftDerivedGranDeps
{
	int64		fk_min;
	int64		fk_max;
	uint64		fk_bloom;
	uint64		map_bloom;
	uint32		n_fks;
	uint32		n_maps;
} SiftDerivedGranDeps;

/* Refresh-wide dirty-key view cached per (entity_stamp, lookup_stamp) pair. */
typedef struct SiftLookupDirtyKey
{
	SiftConnStamp entity_stamp;
	SiftConnStamp lookup_stamp;
} SiftLookupDirtyKey;

typedef struct SiftLookupDirtyView
{
	SiftLookupDirtyKey key;
	bool		entity_exact;
	bool		entity_unkeyed_add;
	bool		entity_unchanged;
	bool		lookup_exact;
	bool		lookup_unchanged;
	SiftConnKeys entity_ids;
	SiftConnKeys map_hashes;
} SiftLookupDirtyView;

/* Deterministic 24-bit signature of a mapping table's composite lookup key columns (1..0xFFFFFE). */
extern uint32 sift_lookup_spec_sig(AttrNumber lk_attr, AttrNumber key0, AttrNumber key1);

/* Deterministic 64-bit hash of a composite mapping probe key (attr, key0, [key1]). */
extern uint64 sift_map_key_hash(uint32 spec_sig,
								const char *p0, uint32 len0,
								const char *p1, uint32 len1,
								const char *p2, uint32 len2);

/* 64-bit 2-hash bloom filter bitmask for a 64-bit value. */
extern uint64 sift_lookup_bloom_mask(uint64 val);

/*
 * Check if a granule's compact dependency header + sorted sets can be pruned
 * against a dirty-key view. Returns true if the granule is provably unaffected
 * (no referenced entity ID and no probed composite mapping key is dirty).
 * Sets *refs_off to the byte offset past the dependency header/sets where
 * SiftDerivedListRef records begin (or 0 if legacy format without SIFT_DERIVED_LIST_DEPS).
 * Returns false on error/corruption if *corrupt is set to true.
 */
extern bool sift_lookup_deps_pruned(const SiftDerivedListPart *dlp, uint32 g,
									const SiftLookupDirtyView *dirty,
									uint64 *refs_off, bool *corrupt);

/* Check whether a sorted int64 array intersects a sorted SiftConnKeys set. */
extern bool sift_i64_sets_intersect(const uint8 *a, uint32 na, const SiftConnKeys *b);

/* Builder for compact per-granule dependency sets (entity IDs + composite mapping key hashes). */
typedef struct SiftGranDepsBuf
{
	int64	   *fks;
	uint32		n_fks;
	uint32		cap_fks;
	int64	   *maps;
	uint32		n_maps;
	uint32		cap_maps;
} SiftGranDepsBuf;

extern void sift_gran_deps_add_fk(SiftGranDepsBuf *buf, int64 fk);
extern void sift_gran_deps_add_map(SiftGranDepsBuf *buf, int64 map_hash);
extern uint64 sift_gran_deps_finish(SiftGranDepsBuf *buf, SiftDerivedGranDeps *hdr);

/* Check whether a base part's FK zone map or skip filter prunes all dirty entity IDs. */
struct SiftPart;
extern bool sift_deps_base_part_pruned(Relation base_rel, const struct SiftPart *base_part,
									   int fk_phys_leaf, const SiftLookupDirtyView *dirty);

/* Shared refresh-wide dirty-key view accessor (cached per stamp pair in cache->dirty_views). */
struct SiftDerivedListCache;
extern const SiftLookupDirtyView *sift_derived_list_dirty_view(struct SiftDerivedListCache *cache,
															   const SiftDerivedListHdr *h);

#endif
