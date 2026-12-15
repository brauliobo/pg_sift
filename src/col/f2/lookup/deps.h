#ifndef SIFT_DERIVED_LIST_DEPS_H
#define SIFT_DERIVED_LIST_DEPS_H

#include "postgres.h"
#include "access/attnum.h"
#include "col/api/journal.h"
#include "col/f2/lookup/sec.h"

#define SIFT_LOOKUP_DEPS_MAGIC		UINT32_C(0x5045444C)	/* "LDEP" */
#define SIFT_LOOKUP_DEPS_VERSION	1
#define SIFT_LOOKUP_DEPS_VERSION_V2	2

#define SIFT_LDEP_HDR_BYPASS_ONLY	UINT16_C(1)
#define SIFT_LDEP_HDR_HAS_REFS		UINT16_C(2)

#define SIFT_LDEP_CODEC_NONE		UINT16_C(0)
#define SIFT_LDEP_CODEC_FIXED64		UINT16_C(1)
#define SIFT_LDEP_CODEC_PACKED_OFF	UINT16_C(2)
#define SIFT_LDEP_CODEC_BLOOM_ONLY	UINT16_C(3)

#define SIFT_LDEP_SLOT_BYPASS		UINT32_C(1)
#define SIFT_LDEP_SLOT_FK_COMPLETE	UINT32_C(2)
#define SIFT_LDEP_SLOT_MAP_COMPLETE	UINT32_C(4)
#define SIFT_LDEP_SLOT_HAS_REFS		UINT32_C(8)
#define SIFT_LDEP_SLOT_CANDIDATE_ONLY UINT32_C(16)

typedef struct SiftLookupDepsHdr
{
	uint32		magic;
	uint16		version;
	uint16		flags;
	uint32		ngranules;
	uint32		directory_off;
	uint64		spec;
	uint64		data_bytes;
} SiftLookupDepsHdr;

typedef struct SiftLookupDepsSlot
{
	int64		fk_min;
	int64		fk_max;
	uint64		fk_bloom;
	uint64		map_bloom;
	uint32		nfks;
	uint32		nmaps;
	uint32		fk_off;
	uint32		map_off;
	uint32		refs_off;
	uint32		refs_len;
	uint16		fk_codec;
	uint16		map_codec;
	uint32		flags;
} SiftLookupDepsSlot;

StaticAssertDecl(sizeof(SiftLookupDepsHdr) == 32, "SiftLookupDepsHdr must be 32 bytes");
StaticAssertDecl(offsetof(SiftLookupDepsHdr, magic) == 0, "SiftLookupDepsHdr.magic at offset 0");
StaticAssertDecl(offsetof(SiftLookupDepsHdr, version) == 4, "SiftLookupDepsHdr.version at offset 4");
StaticAssertDecl(offsetof(SiftLookupDepsHdr, directory_off) == 12, "SiftLookupDepsHdr.directory_off at offset 12");
StaticAssertDecl(sizeof(SiftLookupDepsSlot) == 64, "SiftLookupDepsSlot must be 64 bytes");
StaticAssertDecl(offsetof(SiftLookupDepsSlot, fk_bloom) == 16, "SiftLookupDepsSlot.fk_bloom at offset 16");
StaticAssertDecl(offsetof(SiftLookupDepsSlot, flags) == 60, "SiftLookupDepsSlot.flags at offset 60");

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
/* Check whether a base + bit-packed offset entity set intersects a sorted SiftConnKeys set. */
extern bool sift_i64_packed_sets_intersect(const uint8 *p, int64 fk_min, uint32 na, const SiftConnKeys *b);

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

/* SEC_LOOKUP_DEPS (0x021B) validation, serialization, lookup and route-safe slot copy. */
extern const char *sift_deps_sec_validate(const void *sec, uint64 len, uint32 ngranules);
extern const char *sift_deps_sec_validate_spec(const void *sec, uint64 len, uint32 ngranules, uint64 expected_spec);
extern void *sift_deps_sec_serialize_ver(const SiftDerivedListHdr *h, const uint8 *dependent,
										 const SiftDerivedListRefSpan *ref_spans, const char *ref_data,
										 uint32 ng, uint16 version, uint64 *len_out, bool *has_refs_out);
extern void *sift_deps_sec_serialize(const SiftDerivedListHdr *h, const uint8 *dependent,
									 const SiftDerivedListRefSpan *ref_spans, const char *ref_data,
									 uint32 ng, uint64 *len_out, bool *has_refs_out);
extern bool sift_lookup_deps_has_map(const SiftDerivedListPart *dlp, uint32 g, int64 map_hash);
extern bool sift_deps_copy_slot(const SiftDerivedListPart *src, uint32 g,
								struct SiftDerivedListCache *cache, uint32 spec_sig,
								SiftPartBuf *dst_refs, uint64 ref_cap,
								SiftDerivedListRefSpan *slot_span);
extern bool sift_lookup_deps_has_slot_refs(const SiftDerivedListPart *dlp, uint32 g);
extern void sift_lookup_deps_note_written(Relation index);

#endif
