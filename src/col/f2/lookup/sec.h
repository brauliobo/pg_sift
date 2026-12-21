#ifndef SIFT_DERIVED_LIST_SEC_H
#define SIFT_DERIVED_LIST_SEC_H

#include "col/pg.h"
#include "col/f2/part/format.h"
#include "col/f2/preagg/v2.h"
#include "core/f2/meta.h"

#define SIFT_DERIVED_MAGIC UINT32_C(0x54534c44)
#define SIFT_DERIVED_VERSION 1
#define SIFT_DERIVED_LIST_BYPASS_ONLY UINT16_C(1)
#define SIFT_DERIVED_LIST_REFS UINT16_C(2)
#define SIFT_DERIVED_LIST_DEPS UINT16_C(4)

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

typedef struct SiftDerivedListRef
{
	int64		fk;
	uint32		key_len[2];
	uint32		out_len[2];
} SiftDerivedListRef;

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

extern SiftDerivedListPart *sift_derived_list_open(Relation rel, const SiftPart *part);
extern SiftDerivedListPart *sift_derived_list_open_query(Relation rel, const SiftPart *part);
extern SiftDerivedListPart *sift_derived_list_open_plan(Relation rel, const SiftPart *part);
extern void sift_derived_list_load_deps(SiftDerivedListPart *dlp);
extern struct SiftLookupRawCubePart *sift_derived_list_raw_cube(const SiftDerivedListPart *dlp);
extern void sift_derived_list_close(SiftDerivedListPart *dlp);
static inline uint64
sift_derived_list_dependency_bytes(uint32 ng)
{
	return ((uint64) ng + 7) / 8;
}

/* The link flags of a record whose payload is this section (NULL: none) */
static inline uint32
sift_derived_list_link_flags(const void *section)
{
	return section != NULL && (((const SiftDerivedListHdr *) section)->flags & SIFT_DERIVED_LIST_REFS) ? SIFT_DERIVED_LOOKUP_REFS : 0;
}

struct SiftDerivedListCache;
extern bool sift_derived_list_refs_current(const SiftDerivedListPart *src, uint32 first_slot, uint32 nslots, struct SiftDerivedListCache *cache, bool require_same_route);
extern bool sift_derived_list_refs_match(const SiftDerivedListPart *dlp, uint32 g, struct SiftDerivedListCache *cache, bool *route_changed);
extern bool sift_derived_list_granule_dependent(const SiftDerivedListPart *dlp, uint32 g);
extern bool sift_derived_list_mvcc_bypass(const SiftDerivedListPart *dlp, Snapshot snap);
struct SiftColSchema;
extern bool sift_derived_list_slots_current(SiftDerivedListPart *lookup, uint32 first_slot, uint32 nslots, Relation base,
											const struct SiftColSchema *schema, Snapshot snap);
static inline SiftDerivedListPart
sift_derived_list_stamp_part(const SiftDerivedListHdr *hdr, Relation source, char *where,
							 const SiftConnStamp *entity_stamp, const SiftConnStamp *lookup_stamp)
{
	SiftDerivedListPart dlp = {
		.source = source,
		.hdr = *hdr,
		.where = where,
	};

	if (where != NULL)
		dlp.hdr.where_str_len = (uint32) strlen(where);
	if (entity_stamp != NULL)
		dlp.hdr.entity_stamp = *entity_stamp;
	if (lookup_stamp != NULL)
		dlp.hdr.lookup_stamp = *lookup_stamp;
	return dlp;
}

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
extern const SiftPartDict *sift_derived_list_dict(const SiftDerivedListPart *dlp, int out_idx);
extern const char *sift_derived_list_decode(const void *section, uint64 len, int ncols, SiftDerivedListHdr *h, SiftPartDict *dict);

#endif
