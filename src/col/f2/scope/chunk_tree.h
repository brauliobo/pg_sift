#ifndef SIFT_F2_SCOPE_CHUNK_TREE_H
#define SIFT_F2_SCOPE_CHUNK_TREE_H

#include "postgres.h"
#include "utils/memutils.h"
#include "col/f2/scope/ffi.h"
#include "utils/rel.h"
#include "col/f2/cube/meta.h"
#include "col/f2/derived/derived.h"
#include "core/f2/manifest/manifest.h"
#include "col/f2/cube/record.h"
#include "col/f2/meta.h"
#include "core/f2/meta.h"
#include "core/sift.h"
#include "core/store/ops.h"
#include "storage/buffile.h"
#include "storage/sharedfileset.h"
#include "utils/dsa.h"
#include "core/memtrack.h"
#include "col/f2/cube/int.h"
#include "col/f2/scope/int.h"
#include "col/f2/compact/transform_log.h"

#define SIFT_SCOPE_SUB_LRU_SLOTS	24
#define SIFT_SCOPE_IDX_WIN_SLOTS	8
#define SIFT_SCOPE_IDX_WIN_LEN		64

#define SIFT_SCOPE_EXTENT_BIT		(UINT64CONST(1) << 63)

typedef struct ScopeChunkExtent
{
	uint64		chunk_gen;
	uint64		len;
	BlockNumber header_blk;
	uint32		extent_count;
} ScopeChunkExtent;

typedef struct ScopeChunkDirEntry
{
	ScopeChunkExtent hot;
	ScopeChunkExtent cold;
} ScopeChunkDirEntry;

StaticAssertDecl(sizeof(ScopeChunkExtent) == 24, "ScopeChunkExtent size");
StaticAssertDecl(offsetof(ScopeChunkExtent, chunk_gen) == 0, "ScopeChunkExtent.chunk_gen at offset 0");
StaticAssertDecl(offsetof(ScopeChunkExtent, header_blk) == 16, "ScopeChunkExtent.header_blk at offset 16");
StaticAssertDecl(sizeof(ScopeChunkDirEntry) == 48, "ScopeChunkDirEntry size");
StaticAssertDecl(offsetof(ScopeChunkDirEntry, cold) == 24, "ScopeChunkDirEntry.cold at offset 24");

typedef struct ScopeHotSubKey
{
	RelFileLocator locator;
	uint64		chunk_gen;
	uint32		stream_id;
	uint32		sub_idx;
} ScopeHotSubKey;

/* The index entry of one SIFT_SCOPE_CHUNK_BYTES sub-chunk of a packed range: where its bytes are in the blob, their length, the checksum of the raw bytes */
typedef struct ScopeSubChunk
{
	uint64		off;
	uint32		len;			/* high bit SIFT_SCOPE_SUB_PLANES if transposed */
	uint32		crc;
} ScopeSubChunk;

typedef struct ScopeOptSubEntry
{
	uint64		raw_off;
	uint64		blob_off;
	uint32		raw_len;
	uint32		comp_len;		/* high bit SIFT_SCOPE_OPT_RAW_BIT if stored uncompressed */
	uint32		crc;
	uint32		pad;
} ScopeOptSubEntry;

StaticAssertDecl(sizeof(ScopeSubChunk) == 16, "ScopeSubChunk size");
StaticAssertDecl(offsetof(ScopeSubChunk, crc) == 12, "ScopeSubChunk.crc at offset 12");
StaticAssertDecl(sizeof(ScopeOptSubEntry) == 32, "ScopeOptSubEntry size");
StaticAssertDecl(offsetof(ScopeOptSubEntry, blob_off) == 8, "ScopeOptSubEntry.blob_off at offset 8");
StaticAssertDecl(offsetof(ScopeOptSubEntry, crc) == 24, "ScopeOptSubEntry.crc at offset 24");

typedef struct ScopeKeyRangeChunk
{
	int64		key_lo;
	int64		key_hi;
	uint64		hot_off;		/* offsets in SEC_SCOPE_HDR, each within one page when it fits one */
	uint64		cold_off;
	uint32		key_first;
	uint32		key_count;
	uint32		l1_first;
	uint32		l1_count;
	uint32		l0_first;
	uint32		l0_count;
	uint32		hot_len;		/* ZSTD + chunk_planes bytes */
	uint32		hot_raw_len;
	uint32		hot_crc;
	uint32		cold_len;		/* ZSTD + chunk_planes bytes */
	uint32		cold_raw_len;
	uint32		cold_crc;
} ScopeKeyRangeChunk;

StaticAssertDecl(sizeof(ScopeKeyRangeChunk) == 80, "ScopeKeyRangeChunk size");
StaticAssertDecl(offsetof(ScopeKeyRangeChunk, hot_off) == 16, "ScopeKeyRangeChunk.hot_off at offset 16");
StaticAssertDecl(offsetof(ScopeKeyRangeChunk, cold_off) == 24, "ScopeKeyRangeChunk.cold_off at offset 24");

typedef struct ScopeChunkTreeHdr
{
	uint32		magic;
	uint16		version;
	uint16		nchunks;
	uint32		hot_hdr_off;
	uint32		hot_hdr_len;
	uint32		hot_hdr_raw_len;
	uint32		hot_hdr_crc;
	uint64		cold_stream_off;
	uint64		raw_total_len;
	uint64		chunks_off;
	uint64		reserved[2];
} ScopeChunkTreeHdr;

StaticAssertDecl(sizeof(ScopeChunkTreeHdr) == 64, "ScopeChunkTreeHdr size");
StaticAssertDecl(offsetof(ScopeChunkTreeHdr, magic) == 0, "ScopeChunkTreeHdr.magic at offset 0");
StaticAssertDecl(offsetof(ScopeChunkTreeHdr, version) == 4, "ScopeChunkTreeHdr.version at offset 4");
StaticAssertDecl(offsetof(ScopeChunkTreeHdr, chunks_off) == 40, "ScopeChunkTreeHdr.chunks_off at offset 40");

typedef struct ScopePackedRange
{
	uint64		raw_off;
	uint64		raw_len;
	uint64		blob_off;
	uint64		blob_len;
} ScopePackedRange;

typedef struct ScopeEmSpan
{
	uint64		raw_off;
	uint64		blob_off;
	uint64		cube_base;
	uint32		raw_len;
	uint32		blob_len;
	uint32		encoded_len;
	uint32		entries;
} ScopeEmSpan;

typedef struct ScopeChunkReader ScopeChunkReader;

/* Plane transposition helper shared with pack.c */
typedef struct ScopePlaneSpan
{
	uint32		off;
	uint32		nrec;
	uint32		width;
} ScopePlaneSpan;

typedef struct ScopeSubLruSlot
{
	uint32		stream_id;
	uint32		sub_idx;
	uint32		len;			/* of the sub-chunk, which bytes holds exactly */
	uint64		used;
	char	   *bytes;
} ScopeSubLruSlot;

typedef struct ScopeSubIdxWin
{
	uint32		stream_id;
	uint32		first_idx;
	uint32		count;
	uint32		nsub;
	uint64		used;
	ScopeSubChunk entries[SIFT_SCOPE_IDX_WIN_LEN];
} ScopeSubIdxWin;

typedef struct ScopeExtentReader
{
	MemoryContext cx;
	SiftPart   *part;
	uint32		slot;
} ScopeExtentReader;

#define SIFT_SCOPE_OPT_INLINE_ENTS 128
#define SIFT_SCOPE_OPT_LRU_SLOTS 4

typedef struct ScopeOptSubSlot
{
	bool		valid;
	uint32		sub_idx;
	uint32		sub_len;
	uint32		sub_cap;
	uint64		used;
	char	   *sub_bytes;
} ScopeOptSubSlot;

typedef struct ScopeOptCache
{
	bool		checked;
	bool		is_var;
	bool		has_entries;
	uint32		cnt;
	uint64		idx_off;
	uint64		lru_clock;
	ScopeOptSubEntry *ext_entries;
	ScopeOptSubEntry entries[SIFT_SCOPE_OPT_INLINE_ENTS];
	ScopeOptSubSlot lru[SIFT_SCOPE_OPT_LRU_SLOTS];
} ScopeOptCache;

struct ScopeChunkReader
{
	Relation	rel;
	RelFileLocator locator;
	uint32		relhash;
	const SiftPart *part;
	const SiftSecDirEntry *sec;
	const struct ScopeCowDir *cow;
	SiftPart  **cow_parts;
	uint64	   *cow_ends;
	SiftPartReadPage *cow_read_page;
	uint32		root_prefix;
	uint32		nextents;
	ScopeChunkExtent *extents;
	ScopeExtentReader extent_readers[2];
	MemoryContext cx;
	ScopeChunkTreeHdr hdr;
	ScopeKeyRangeChunk *chunks;
	uint16	   *key_chunks;
	int64	   *key_chunk_max_hi;
	uint16		nkey_chunks;
	uint64	   *hot_start;
	uint64	   *cold_start;
	ScopePlaneSpan spans[SIFT_SCOPE_SECTIONS_CAP];
	uint32		nspans;
	uint64		cold_end;
	uint64		hot_hdr_start;
	uint64		dict_start;
	uint64		dict_off;
	uint64		dict_len;
	uint64		em_start;
	uint64		em_off;
	uint64		em_len;
	ScopePackedRange monthmap;
	ScopePackedRange dset_stream;
	ScopePackedRange lazy_groups;
	ScopePackedRange opt_dir;
	ScopeEmSpan *em_spans;
	uint32		nem_spans;
	uint32		em_cached;
	char	   *em_entries;
	uint64		route_start;
	uint64		tail_start;
	uint64		rawlen;
	/* Fallback hot_hdr copy when hot_cache declines, plus bounded per-reader 64 KiB LRU and index windows */
	char	   *hot_hdr_raw;
	bool		verify;			/* sift.check: every byte is read from the pages and checked, none from the cache of the server */
	bool		no_put;			/* maintenance refresh: read from cache on hit, do not insert and evict query-warmed entries */
	uint64		lru_clock;
	uint64		trim_clock;		/* lru_clock at the last trim: a slot used at or before it was not read since */
	uint64		idx_clock;
	uint32		nlru;			/* the slots of lru in use */
	ScopeSubLruSlot lru[SIFT_SCOPE_SUB_LRU_SLOTS];
	ScopeSubIdxWin idx_win[SIFT_SCOPE_IDX_WIN_SLOTS];
	ScopeOptCache opt_cache[5];
};

extern void sift_scope_cow_key(const struct ScopeCowDir *dir, uint64 off, uint64 len, ScopeHotSubKey *key);
extern void sift_scope_cow_read(ScopeChunkReader *r, uint64 off, uint64 len, void *dst);

static inline uint32
sift_scope_extent_slot(uint64 off)
{
	return (uint32) ((off & ~SIFT_SCOPE_EXTENT_BIT) >> 32);
}

#ifndef PGSHIM_H
extern uint32 sift_scope_root_read(Relation rel, const SiftPart *part, const SiftSecDirEntry *sec,
								  ScopeChunkExtent **out, uint32 *count);
extern SiftPart *sift_scope_extent_open(Relation rel, const ScopeChunkExtent *ext);
extern void sift_scope_extent_read(ScopeChunkReader *r, uint64 off, uint64 len, void *dst);
#endif

#ifdef SIFT_TESTING
typedef struct SiftScopeChunkStats
{
	int64		last_reused_chunks;
	int64		last_total_chunks;
	int64		decompressed_bytes;
	int64		packed_read_blocks;
	int64		extent_writes;
	int64		extent_reuses;
	int64		reused_bytes_written;
	int64		extent_payload_written;
	int64		root_payload_written;
	int64		extent_bytes_written;
	int64		reused_decompressed_bytes;
	int64		reused_hot_hits;
	int64		reused_hot_misses;
	int64		hot_packed_bytes;
	int64		cold_packed_bytes;
	int64		header_packed_bytes;
	int64		route_packed_bytes;
	int64		entity_month_packed_bytes;
	int64		dict_packed_bytes;
	int64		monthmap_packed_bytes;
	int64		scope_chunks_rewritten;
	int64		clean_payload_bytes_reencoded;
	int64		cow_spans_reused_early;
	int64		cow_spans_deduped_late;
	int64		em_spans_reused_early;
	int64		em_spans_rebuilt;
	int64		em_cubes_reencoded;
	int64		packed_temp_bytes;
	int64		cow_bytes_written;
} SiftScopeChunkStats;

extern SiftScopeChunkStats sift_f2_scope_chunk_stats;
#endif

static inline void
sift_scope_ctree_packed_read(ScopeChunkReader *r, uint64 off, uint64 len, void *dst)
{
#if defined(SIFT_TESTING) && !defined(PGSHIM_H)
	if (len > 0)
	{
		const uint64 lo = (off & SIFT_SCOPE_EXTENT_BIT) ? (uint64) (uint32) off : off + r->root_prefix;

		sift_f2_scope_chunk_stats.packed_read_blocks += (int64) ((lo + len - 1) / BLCKSZ - lo / BLCKSZ + 1);
	}
#endif
#ifndef PGSHIM_H
	if (off & SIFT_SCOPE_EXTENT_BIT)
	{
		sift_scope_extent_read(r, off, len, dst);
		return;
	}
#endif
	if (r->cow != NULL)
		sift_scope_cow_read(r, off, len, dst);
	else
		sift_part_read_section_bytes(r->rel, r->part, r->sec, off + r->root_prefix, len, dst);
}

static inline ScopeHotSubKey
sift_scope_sub_key(const ScopeChunkReader *r, uint64 off, uint64 len, uint32 stream, uint32 sub)
{
	ScopeHotSubKey key = {.locator = r->locator,.chunk_gen = r->part->hdr.part_gen,.stream_id = stream,.sub_idx = sub};

	if ((off & SIFT_SCOPE_EXTENT_BIT) && sift_scope_extent_slot(off) < r->nextents)
	{
		const ScopeChunkExtent *ext = &r->extents[sift_scope_extent_slot(off)];

		key.chunk_gen = ext->chunk_gen;
		key.stream_id = 0;
	}
	else if (r->cow != NULL)
		sift_scope_cow_key(r->cow, off, len, &key);
	return key;
}

/* In-memory plan entry for one chunk in a hot or cold stream */
typedef struct ScopeStreamChunkPlan
{
	uint64		off;
	uint32		rlen;
	uint64		old_off;
	uint32		old_len;
	uint32		old_crc;
	bool		can_reuse;
	bool		borrowed;
	uint8		action;
	uint32		job_idx;
	uint32		crc;
} ScopeStreamChunkPlan;

/* Key-range stream partitioner (chunk_part.c) */
typedef struct ScopeKeyLayout
{
	const SiftScopeSection *obj;
	uint32		nkeys;
	uint64		l2_roots_base;
	uint64		l1_descs_base;
	uint64		l1_hi_base;
	uint32		l1_nnodes;
	bool		l1_off64;
} ScopeKeyLayout;

typedef struct ScopeStreamSeg
{
	uint64		off;
	uint64		len;
	uint32		k0;
	uint32		k1;
	bool		has_keys;
	uint16		reused;			/* old stream slot plus one */
} ScopeStreamSeg;

typedef struct SiftScopeImpactPlan
{
	bool		valid;
	bool		delta_only_exempt;
	bool		can_handoff;
	bool		metadata_only_handoff;
	bool		pairs_dirty;
	bool		pairs_lock_busy;
	uint32		dirty_parts;
	uint64		dirty_granules;
	uint64		dirty_rows;
	uint64		est_rewrite_bytes;
	uint32		changed_members;
	uint32		dirty_chunks;
	uint32		total_chunks;
} SiftScopeImpactPlan;

struct SiftDerivedBuild;

typedef struct ScopeCowSpan
{
	uint64		off;
	uint64		len;
	uint64		part_gen;
	uint64		part_bytes;
	BlockNumber header_blk;
	uint32		crc;
	uint16		tag;
	uint16		pad;
	uint32		part_off;
	uint32		part_slot;
	uint32		part_len;
} ScopeCowSpan;

typedef struct ScopeCowDir
{
	uint64		len;
	uint32		n;
	uint32		version;
	ScopeCowSpan spans[FLEXIBLE_ARRAY_MEMBER];
} ScopeCowDir;

extern void sift_scope_cow_dead_bytes(Relation rel, const SiftPartDesc *root, uint64 *dead_bytes, uint64 *total_bytes);
extern uint64 sift_scope_cow_size(uint32 n);

#define SIFT_SCOPE_SYNOPSIS_MAX_TOP_KEYS	64
#define SIFT_SCOPE_SYNOPSIS_MAX_BASE_BINS	8

typedef struct SiftScopePlanSynopsisHdr
{
	uint32		magic;
	uint16		version;
	uint16		ntop_keys;
	uint32		flags;					/* SIFT_SSYN_* */
	uint32		crc32c;					/* CRC32C from derived_link_gen through end */
	uint64		derived_link_gen;		/* must match meta->derived_link_gen */
	BlockNumber derived_link_blk;		/* must match meta->derived_link_blk */
	uint32		nderived_links;			/* must match meta->nderived_links */
	SiftDerivedLinkHeader link_hdr;		/* 48 bytes: ledger header snapshot */
	uint64		summary_gen;			/* active summary part_gen */
	uint64		covered_base_rows;		/* exact stored_share numerator */
	uint64		schema_hash;			/* base schema hash stamped on summary */
	uint64		total_granules;			/* total base granules indexed by summary */
	uint64		total_keys;				/* total published scope keys */
	uint64		median_key_rows;		/* median rows per key */
	uint64		p90_key_rows;			/* p90 rows per key */
	int64		key_min;				/* minimum published scope key */
	int64		key_max;				/* maximum published scope key */
	int64		day_min;				/* minimum time_min across keys */
	int64		day_max;				/* maximum time_max across keys */
	SiftScopeStampImage stamps[3];		/* 72 bytes: pair journal stamps */
	uint64		key_bloom[8];			/* 512-bit bloom filter of published keys */
	uint8		ndims;
	uint8		nrollups;
	uint8		nrings;
	uint8		njournals;
	uint16		topk;
	int16		time_leaf;
	int16		ring_leaf[3];
	uint16		pad0;
	int16		dim_leaf[SIFT_SCOPE_LAYOUT_DIMS];
	uint8		dim_kind[SIFT_SCOPE_LAYOUT_DIMS];
	SiftScopeLayoutRollup rollups[SIFT_SCOPE_LAYOUT_ROLLUPS];
	uint32		base_bin_meas;
	uint32		pad1;
	double		base_bin_cut[SIFT_SCOPE_SYNOPSIS_MAX_BASE_BINS][2];
} SiftScopePlanSynopsisHdr;

StaticAssertDecl(offsetof(SiftScopePlanSynopsisHdr, derived_link_gen) == 16, "scope synopsis CRC starts at derived_link_gen");

typedef struct SiftScopePlanSynopsisKey
{
	int64		scope_key;
	uint64		row_count;
	uint32		granule_count;
	uint32		member_count;
} SiftScopePlanSynopsisKey;

StaticAssertDecl(sizeof(SiftScopePlanSynopsisKey) == 24, "SiftScopePlanSynopsisKey must be 24 bytes");

typedef struct SiftScopePlanSynopsis
{
	SiftScopePlanSynopsisHdr hdr;
	SiftScopePlanSynopsisKey top_keys[SIFT_SCOPE_SYNOPSIS_MAX_TOP_KEYS];
} SiftScopePlanSynopsis;

StaticAssertDecl(sizeof(SiftColMetaPageData) + sizeof(SiftOwnerRoot) + sizeof(SiftMetaInlineHeader) +
				 SIFT_META_INLINE_MAX_PARTS * sizeof(SiftPartitionEntry) +
				 sizeof(SiftScopePlanSynopsis) <= SIFT_PAGE_PAYLOAD,
				 "scope plan synopsis must fit on block 0");

typedef struct SiftScopeInputPart
{
	SiftPartDesc d;
	uint64		part_id;
	uint32		base;
} SiftScopeInputPart;

typedef struct SiftScopeInput
{
	FileSet		files;
	SiftScopeInputPart local[12];
	bool		has_l0;
	uint32		nparts;
	uint32		granules;
	uint32		ndistinct_parts;
	uint64		first_part_id;
	uint64		last_part_id;
	uint64		rows;
	uint64		pages;
	uint64		max_gen;
	bool		multi_part_ids;
	const struct SiftScopeInput *frontier;	/* a staged build summarizes this prefix of frontier and takes its shape from all of it */
} SiftScopeInput;

typedef struct SiftScopeLeafStats
{
	SiftF2LeafShape shape;
	int64		prev;
	int64		min;
	int64		max;
	bool		dimension;
	bool		shape_needed;
	bool		range;
	bool		started;
	bool		inexact;
	bool		present;
	bool		absent;
} SiftScopeLeafStats;

typedef struct SiftScopeCursor
{
	SiftScopeInput *input;
	BufFile    *file;
	MemoryContext cx;
	Relation	rel;
	Relation	heap;
	SiftF2Store *store;
	const SiftF2ScopeCfg *cfg;
	Snapshot	snap;
	SiftScopePairMap *pm;
	SiftF2ScopeParts *part;
	SiftScopeLeafStats *stats;
	SiftScopePartSource source;
	Size		peak;
#ifdef SIFT_TESTING
	uint32		descriptors;
	uint32		max_parts;
	uint64		granule_visits;
#endif
	uint32		samples;
	uint64		dim_zones;
	uint32		opened;
	uint32		windows;
	uint32		max_window;
	uint64		directory_bytes;
	uint64		zone_bytes;
	uint32		index;
	uint32		next;
} SiftScopeCursor;

#ifdef SIFT_TESTING
static inline void
sift_f2s_note_window(SiftScopeCursor *scan)
{
	const Size	used = MemoryContextMemAllocated(scan->cx, true);

	scan->peak = Max(scan->peak, used);
}
#endif

struct SiftScopeDimPlan;

/* The parts of the manifest against those a summary names: the named ones that are gone, the ones added since, and their rows */
typedef struct SiftF2PartDiff
{
	uint64	   *retired;
	uint32		nretired;
	uint32		nbridged;
	SiftScopeNewPart *added;
	uint64	   *added_bytes;
	uint32		nadded;
	uint32		min_added;
	uint32		nkept;
	uint64		added_rows;
	uint64		bridged_rows;
	uint64		kept_rows;
	uint64		unmerged_rows;
	uint64		absorbable_rows;	/* the deleted rows of kept parts no snapshot sees that the summary counts (sift_f2s_absorbable_rows) */
	uint64	   *absorbing;		/* the partitions of those rows and of the column deltas below, ascending */
	uint32		nabsorbing;
	uint32		delta_partitions;	/* the partitions with settled column deltas the summary has not read (sift_f2s_diff_deltas) */
	bool		partial;
	bool		no_v3_skip;
} SiftF2PartDiff;

struct SiftDerivedLedger;
struct SiftUncommittedGuard;
extern bool sift_scope_relocate_tail(Relation index, const struct SiftDerivedLedger *previous,
									 struct SiftUncommittedGuard *guard, uint64 skip_gen_from);

struct SiftScopeDimPlan;

/* build_fused_par.c: Phase 3 parallel scope merge barrier inside parallel ranged index builds */
struct SiftF2BuildRange;
struct SiftF2BuildRangeOut;

#define SIFT_LINEAGE_MAGIC			0x534C4E47U	/* "SLNG" */
#define SIFT_LINEAGE_VERSION		1

#define SIFT_LINEAGE_F_PURE			(UINT32_C(1) << 0)	/* granule-preserving, 0 folded deletes/deltas */
#define SIFT_LINEAGE_F_GRANULE_MAP	(UINT32_C(1) << 1)	/* gran_map[] maps every old granule 1-to-1 */
#define SIFT_LINEAGE_F_FOLDED_DEL	(UINT32_C(1) << 2)	/* dead/aborted rows dropped during compaction */
#define SIFT_LINEAGE_F_FOLDED_DELTA	(UINT32_C(1) << 3)	/* column-delta updates folded during compaction */

#define SIFT_LINEAGE_ROW_DEL		(UINT16_C(1) << 0)
#define SIFT_LINEAGE_ROW_DELTA		(UINT16_C(1) << 1)

typedef struct SiftLineageLogHdr
{
	uint32		magic;
	uint16		version;
	uint16		nevents;
	uint64		next_seq;
} SiftLineageLogHdr;

typedef struct SiftLineagePartRef
{
	uint64		part_gen;
	uint32		ngranules;
	uint32		pad;
	uint64		nrows;
	uint64		ndead;
} SiftLineagePartRef;

typedef struct SiftLineageGranMap
{
	uint64		old_gen;
	uint32		old_granule;
	uint32		ngranules;
	uint64		new_gen;
	uint32		new_granule;
	uint32		flags;
} SiftLineageGranMap;

typedef struct SiftLineageFoldedRow
{
	uint64		old_gen;
	uint64		tid;
	uint32		old_granule;
	uint16		old_row;
	uint16		flags;
} SiftLineageFoldedRow;

typedef struct SiftLineageEventHdr
{
	uint64		seq;
	uint64		base_manifest_version;
	uint64		part_id;
	uint32		flags;
	uint16		nold;
	uint16		nnew;
	uint16		nmap;
	uint16		nfolded_del;
	uint16		nfolded_upd;
	uint16		pad;
} SiftLineageEventHdr;

typedef struct SiftLineageEvent
{
	SiftLineageEventHdr hdr;
	SiftLineagePartRef *old_parts;
	uint64	   *old_fold;		/* of each old part: the digest of the cells column deltas folded into its new granules, 0: none; NULL: none */
	uint64		folded_att_bloom;	/* attnum bloom of folded column deltas when has_folded_bloom is true */
	bool		has_folded_bloom;	/* true when folded_att_bloom comes from SIFT_XFORM_STATE_PART_FOLD */
	SiftLineagePartRef *new_parts;
	SiftLineageGranMap *gran_map;
	SiftLineageFoldedRow *folded;
} SiftLineageEvent;

typedef struct SiftLineageLog
{
	SiftLineageLogHdr hdr;
	uint32		nevents;
	SiftLineageEvent *events;
	char	   *raw;
} SiftLineageLog;

typedef struct SiftLineageFoldBuf
{
	MemoryContext cx;
	SiftLineageFoldedRow *rows;
	uint32		n;
	uint32		cap;
	uint32		ndel;
	uint32		nupd;
	bool		overflow;
} SiftLineageFoldBuf;

extern bool sift_f2s_lineage_parse_bytes(char *raw, uint64 len, SiftLineageLog *log);

#endif	/* SIFT_F2_SCOPE_CHUNK_TREE_H */
