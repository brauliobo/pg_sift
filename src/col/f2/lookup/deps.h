#ifndef SIFT_DERIVED_LIST_DEPS_H
#define SIFT_DERIVED_LIST_DEPS_H

#include "postgres.h"
#include "access/attnum.h"
#include "col/api/journal.h"
#include "col/f2/lookup/sec.h"
#include "col/f2/rdep.h"

#define SIFT_LDEP_HDR_BYPASS_ONLY	UINT16_C(1)
#define SIFT_LDEP_HDR_HAS_RDEP		UINT16_C(4)
#define SIFT_LDEP_HDR_REFS_POOLED	UINT16_C(8)

#define SIFT_LDEP_CODEC_NONE		UINT16_C(0)
#define SIFT_LDEP_CODEC_FIXED64		UINT16_C(1)
#define SIFT_LDEP_CODEC_PACKED_OFF	UINT16_C(2)

#define SIFT_LDEP_SLOT_BYPASS		UINT32_C(1)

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
 * Trailer placed at the end of data_bytes when SIFT_LDEP_HDR_REFS_POOLED is set.
 * Points to the 4-byte-aligned part-level string pool:
 *   uint32 nstrings
 *   uint32 offs[nstrings + 1]
 *   char   bytes[offs[nstrings]]
 */
typedef struct SiftLookupDepsPoolTrailer
{
	uint64		pool_off;
	uint64		pool_len;
} SiftLookupDepsPoolTrailer;

StaticAssertDecl(sizeof(SiftLookupDepsPoolTrailer) == 16, "SiftLookupDepsPoolTrailer must be 16 bytes");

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
	uint64		entity_bloom_union;
	uint64		map_bloom_union;
} SiftLookupDirtyView;

/* Deterministic 24-bit signature of a mapping table's composite lookup key columns (1..0xFFFFFE). */
extern uint32 sift_lookup_spec_sig(AttrNumber lk_attr, AttrNumber key0, AttrNumber key1);

/* Deterministic 64-bit hash of a composite mapping probe key (attr, key0, [key1]). */
extern uint64 sift_map_key_hash(uint32 spec_sig,
								const char *p0, uint32 len0,
								const char *p1, uint32 len1,
								const char *p2, uint32 len2);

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
struct SiftDerivedListBuildView;
struct SiftListLookupSource;
extern const SiftLookupDirtyView *sift_derived_list_dirty_view(struct SiftDerivedListCache *cache,
															   const SiftDerivedListHdr *h);
extern const SiftLookupDirtyView *sift_derived_list_dirty_view_for_view(const struct SiftListLookupSource *source,
																		int ncols,
																		const struct SiftDerivedListBuildView *view,
																		const SiftDerivedListHdr *h,
																		int *fk_out,
																		MemoryContext cx);

/* SEC_LOOKUP_DEPS (0x021B) validation, serialization, lookup and route-safe slot copy. */
extern const char *sift_deps_sec_validate_header(const void *sec, uint64 len, uint32 ngranules, uint64 expected_spec);
extern const char *sift_deps_sec_validate(const void *sec, uint64 len, uint32 ngranules);
extern const char *sift_deps_sec_validate_spec(const void *sec, uint64 len, uint32 ngranules, uint64 expected_spec);
extern bool sift_lookup_deps_has_map(const SiftDerivedListPart *dlp, uint32 g, int64 map_hash);

typedef struct SiftDepsRefRec
{
	int64		fk;
	const char *key[2];
	uint32		key_len[2];		/* PG_UINT32_MAX when NULL */
	const char *out[2];
	uint32		out_len[2];		/* PG_UINT32_MAX when NULL */
} SiftDepsRefRec;

typedef struct SiftDepsRefIter
{
	const uint8 *ptr;
	const uint8 *end;
	bool		pooled;
	uint16		n_out;
	int64		prev_fk;
	uint32		pool_nstrings;
	const uint32 *pool_offs;
	const char *pool_bytes;
} SiftDepsRefIter;

extern const char *sift_deps_pool_parse(const void *sec, uint64 dir_end, uint64 data_bytes,
										bool check_monotonic, uint64 *pool_off_out,
										uint32 *nstrings_out, const uint32 **offs_out,
										const char **bytes_out);
extern void sift_deps_ref_iter_init(SiftDepsRefIter *it, const char *refs_ptr, uint32 refs_len,
									bool pooled, uint16 n_out, uint32 pool_nstrings,
									const uint32 *pool_offs, const char *pool_bytes);
extern bool sift_deps_ref_iter_next(SiftDepsRefIter *it, SiftDepsRefRec *rec, bool *corrupt);
extern const char *sift_deps_pooled_refs_validate(const char *refs_ptr, uint32 refs_len, uint32 pool_nstrings);

extern bool sift_deps_replay_refs(const SiftDerivedListPart *src, const char *refs_ptr, uint32 refs_len,
								  struct SiftDerivedListCache *cache, uint32 spec_sig,
								  SiftRdepBuilder *rdep, uint32 dst_slot, SiftGranDepsBuf *gbuf);
extern bool sift_lookup_deps_has_slot_refs(const SiftDerivedListPart *dlp, uint32 g);
extern void sift_lookup_deps_note_written(Relation index, bool has_rdep);
extern bool sift_lookup_rdep_dirty_granules(const SiftDerivedListPart *dlp, uint32 ng,
											const SiftLookupDirtyView *dirty,
											uint8 **dirty_bm_out, uint32 *nchanged_out);
extern bool sift_lookup_granule_current_rdep(const SiftDerivedListPart *src, uint32 g,
											 struct SiftDerivedListCache *cache);
extern bool sift_lookup_refs_current_rdep(const SiftDerivedListPart *src,
										  uint32 first_slot, uint32 nslots,
										  struct SiftDerivedListCache *cache,
										  bool require_same_route);

/* Streaming SEC_LOOKUP_DEPS writer backed by SiftSpool + SiftSecFill (no 2 MiB / budget/4 truncation). */
typedef struct SiftLookupDepsWriter SiftLookupDepsWriter;
extern SiftLookupDepsWriter *sift_deps_writer_begin(uint32 ng, const SiftDerivedListHdr *h, uint64 mem_budget);
extern uint64 sift_deps_writer_max_bytes(const SiftLookupDepsWriter *w);
extern uint64 sift_deps_writer_used_bytes(const SiftLookupDepsWriter *w);
extern void sift_deps_writer_add(SiftLookupDepsWriter *w, uint32 g, const SiftDerivedGranDeps *gd,
								 const int64 *fks, const int64 *maps, const char *refs_data, uint32 refs_len);
extern void sift_deps_writer_mark_candidate(SiftLookupDepsWriter *w, uint32 g);
extern bool sift_deps_writer_copy_slot(SiftLookupDepsWriter *w, uint32 dst_g,
									   const SiftDerivedListPart *src, uint32 src_g,
									   struct SiftDerivedListCache *cache, uint32 spec_sig,
									   struct SiftRdepBuilder *rdep, bool recompute_routes);
extern void sift_deps_writer_finish(SiftLookupDepsWriter *w, uint32 ng,
									struct SiftRdepBuilder *rdep,
									SiftSecInput *sec_out, bool *has_refs_out);
extern bool sift_deps_writer_has_rdep(const SiftLookupDepsWriter *w);
extern void sift_deps_writer_close(SiftLookupDepsWriter *w);

#endif
