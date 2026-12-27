#ifndef SIFT_DERIVED_LIST_DEPS_H
#define SIFT_DERIVED_LIST_DEPS_H

#include "col/pg.h"
#include "col/f2/part/format.h"
#include "col/f2/preagg/v2.h"
#include "core/f2/meta.h"
#include "postgres.h"
#include "access/attnum.h"
#include "col/api/journal.h"
#include "col/f2/ffi.h"
#include "nodes/bitmapset.h"
#include "utils/relcache.h"
#include "col/api/predicate.h"

/*
 * DLST v1: offsets are relative to this header. The optional predicate is SQL
 * text without a terminator. A dictionary is a uint32 string count followed
 * by count + 1 uint32 offsets into its concatenated, bytewise-sorted strings.
 * The aligned space between the dictionaries and PAG2 can hold a bitmap of
 * granules that use a lookup. Without it the header flags apply to every granule.
 * With REFS it holds the bitmap, then one span per granule and the concatenated
 * lookup requests and their results. A zero-length span on a dependent granule
 * means its requests were not retained. The embedded PAG2 uses ordinary part
 * leaves except for its derived dims.
 */
typedef struct SiftDerivedListHdr
{
	uint32		magic;
	uint16		version;
	uint16		flags;
	Oid			entity_relid, entity_jrnl_oid;
	RelFileLocator entity_rel_loc, entity_jrnl_loc;
	SiftConnStamp entity_stamp;
	Oid			lookup_relid, lookup_jrnl_oid;
	RelFileLocator lookup_rel_loc, lookup_jrnl_loc;
	SiftConnStamp lookup_stamp;
	int16		fk_leaf, list_group1, bypass_leaf;
	uint16		n_out;
	int16		raw_key_leaf[2];
	AttrNumber	out_attnum[2];
	AttrNumber	entity_pk_attnum, entity_attr_attnum, lk_attr_attnum, lk_key_attnum[2];
	uint32		where_str_off, where_str_len;
	uint32		dict_off[2], dict_len[2];
	uint32		preagg_off, preagg_len;
} SiftDerivedListHdr;

StaticAssertDecl(sizeof(SiftDerivedListHdr) == 168, "SiftDerivedListHdr must be 168 bytes");
StaticAssertDecl(offsetof(SiftDerivedListHdr, magic) == 0, "SiftDerivedListHdr.magic at offset 0");
StaticAssertDecl(offsetof(SiftDerivedListHdr, version) == 4, "SiftDerivedListHdr.version at offset 4");
StaticAssertDecl(offsetof(SiftDerivedListHdr, preagg_off) == 156, "SiftDerivedListHdr.preagg_off at offset 156");
StaticAssertDecl(offsetof(SiftDerivedListHdr, preagg_len) == 160, "SiftDerivedListHdr.preagg_len at offset 160");

typedef struct SiftDerivedListRefSpan
{
	uint32		off;
	uint32		len;
} SiftDerivedListRefSpan;

struct SiftLookupDepsHdr;
struct SiftLookupDepsSlot;
struct SiftLookupRawCubePart;

typedef struct SiftDerivedListPart
{
	MemoryContext cx;
	Relation    source;
	const SiftPart *part;
	SiftDerivedListHdr hdr;
	SiftPartDict dict[2];
	SiftPreaggPart *preagg;
	struct SiftLookupRawCubePart *raw_cube;
	char	   *where;
	const uint8 *dependent;
	const SiftDerivedListRefSpan *refs;
	const char *ref_data;
	const struct SiftLookupDepsHdr *deps_v2_hdr;
	const struct SiftLookupDepsSlot *deps_v2_slots;
	const char *deps_v2_data;
	uint64		deps_v2_len;
	uint32		deps_pool_nstrings;
	const uint32 *deps_pool_offs;
	const char *deps_pool_bytes;
	const char *rdep_data;
	uint64		rdep_len;
	uint8	   *rdep_dirty_bm;
	bool		rdep_dirty_ready;
	bool		lookup_stale;
	bool		mvcc_cached;
	bool		has_raw_cube;
	bool		raw_cube_loaded;
	bool		deps_loaded;
} SiftDerivedListPart;

extern SiftDerivedListPart *sift_derived_list_open_query(Relation rel, const SiftPart *part);
extern void sift_derived_list_load_deps(SiftDerivedListPart *dlp);
extern void sift_derived_list_close(SiftDerivedListPart *dlp);

struct SiftDerivedListCache;
extern bool sift_derived_list_mvcc_bypass(const SiftDerivedListPart *dlp, Snapshot snap);

extern bool sift_derived_list_mvcc_ok(const SiftDerivedListPart *dlp, Snapshot snap);
extern void sift_derived_list_unlock(const SiftDerivedListPart *dlp);

static inline void
sift_derived_list_release(SiftDerivedListPart **slot)
{
	if (*slot == NULL)
		return;
	sift_derived_list_unlock(*slot);
	sift_derived_list_close(*slot);
	*slot = NULL;
}

#define SIFT_LDEP_HDR_BYPASS_ONLY	UINT16_C(1)
#define SIFT_LDEP_HDR_REFS_POOLED	UINT16_C(8)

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

/* Shared refresh-wide dirty-key view accessor (cached per stamp pair in cache->dirty_views). */
struct SiftDerivedListCache;
struct SiftDerivedListBuildView;
struct SiftListLookupSource;

/* SEC_LOOKUP_DEPS (0x021B) validation, serialization, lookup and route-safe slot copy. */
extern const char *sift_deps_sec_validate(const void *sec, uint64 len, uint32 ngranules);
extern const char *sift_deps_sec_validate_spec(const void *sec, uint64 len, uint32 ngranules, uint64 expected_spec);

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

extern bool sift_lookup_granule_current_rdep(const SiftDerivedListPart *src, uint32 g,
											 struct SiftDerivedListCache *cache);

/* Streaming SEC_LOOKUP_DEPS writer backed by SiftSpool + SiftSecFill (no 2 MiB / budget/4 truncation). */
typedef struct SiftLookupDepsWriter SiftLookupDepsWriter;
extern SiftLookupDepsWriter *sift_deps_writer_begin(uint32 ng, const SiftDerivedListHdr *h, uint64 mem_budget);
extern void sift_deps_writer_add(SiftLookupDepsWriter *w, uint32 g, const SiftDerivedGranDeps *gd,
								 const int64 *fks, const int64 *maps, const char *refs_data, uint32 refs_len);
extern void sift_deps_writer_finish(SiftLookupDepsWriter *w, uint32 ng,
									struct SiftRdepBuilder *rdep,
									SiftSecInput *sec_out, bool *has_refs_out);

typedef enum SiftLookupStatus
{
	SIFT_LOOKUP_OK,
	SIFT_LOOKUP_BUSY,
	SIFT_LOOKUP_BIND,
	SIFT_LOOKUP_PREDICATE,
	SIFT_LOOKUP_JOURNAL,
	SIFT_LOOKUP_SNAPSHOT,
	SIFT_LOOKUP_PROBE,
	SIFT_LOOKUP_CACHE
} SiftLookupStatus;

typedef struct SiftListLookupResolved
{
	Relation	heap[2];
	Relation	journal[2];
	Oid			unique;
	AttrNumber	entity_pk, entity_attr, lk_attr, key[2], out[2];
	int			fk, group, raw[2], bypass;
	List	   *qual;
	List	   *where_columns;
	Bitmapset  *where_value_atts;
	const char *where;
} SiftListLookupResolved;

typedef struct SiftListLookupSource
{
	Relation index;
	Relation base;
	const SiftColSchema *schema;
	const SiftListLookupDecl *decl;
} SiftListLookupSource;

extern bool sift_list_lookup_open_index(Oid oid, bool ddl, Relation *index);
extern bool sift_list_lookup_prepare_error(int code);
extern void sift_list_lookup_journal_alter(Relation index, Datum before);
extern void sift_list_lookup_ddl(const SiftListLookupSource *source);
extern bool sift_list_lookup_notnull_tautology(Relation lookup, const Node *clause);
extern Node *sift_list_lookup_simplify_notnull_coalesce(Relation lookup, Node *expr);
extern bool sift_list_lookup_predicate(Relation index, Relation lookup, const char *text, List **qual);

extern const char *sift_list_lookup_option(Relation index);
extern SiftListLookupSource sift_list_lookup_source(Relation index);
extern void sift_list_lookup_validate(const char *value);

#endif	/* SIFT_DERIVED_LIST_DEPS_H */
