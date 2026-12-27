#ifndef SIFT_SKIP_INDEX_H
#define SIFT_SKIP_INDEX_H
extern void (*const sift_vtbl_f2_scope_host_pg[])(void);
extern void (*const sift_vtbl_f2_storage_host_pg[])(void);
#include "postgres.h"
#include "utils/memutils.h"
#include "col/f2/cube/int.h"
#include "utils/rel.h"
#include "col/f2/del/pend.h"
#include "col/f2/preagg/ffi.h"
#include "core/f2/meta.h"
#include "col/f2/cube/record.h"
#include "col/f2/meta.h"
#include "core/f2/meta.h"
#include "core/sift.h"
#include "core/store/ops.h"
#include "storage/buffile.h"
#include "storage/sharedfileset.h"
#include "utils/dsa.h"
#include "core/cachebudget.h"
#include "col/f2/tier/ffi.h"
#include "col/f2/journal.h"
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
#define sift_scope_cow_key ((void (*)(const struct ScopeCowDir *dir, uint64 off, uint64 len, ScopeHotSubKey *key)) sift_vtbl_f2_scope_host_pg[170])
#ifndef PGSHIM_H
extern uint32 sift_scope_root_read(Relation rel, const SiftPart *part, const SiftSecDirEntry *sec, ScopeChunkExtent **out, uint32 *count);
extern SiftPart *sift_scope_extent_open(Relation rel, const ScopeChunkExtent *ext);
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
#define sift_scope_cow_size ((uint64 (*)(uint32 n)) sift_vtbl_f2_scope_host_pg[171])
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
SIFT_META_INLINE_MAX_PARTS * sizeof(SiftPartitionEntry) + sizeof(SiftScopePlanSynopsis) <= SIFT_PAGE_PAYLOAD, "scope plan synopsis must fit on block 0");
typedef struct SiftScopeInput SiftScopeInput;
typedef struct SiftScopeLeafStats SiftScopeLeafStats;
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
struct SiftDerivedLedger;
struct SiftUncommittedGuard;
extern bool sift_scope_relocate_tail(Relation index, const struct SiftDerivedLedger *previous, struct SiftUncommittedGuard *guard, uint64 skip_gen_from);
struct SiftScopeDimPlan;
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
typedef struct SiftLineageEvent SiftLineageEvent;
typedef struct SiftLineageLog
{
	SiftLineageLogHdr hdr;
	uint32		nevents;
	SiftLineageEvent *events;
	char	   *raw;
} SiftLineageLog;
#define sift_f2s_lineage_parse_bytes ((bool (*)(char *raw, uint64 len, SiftLineageLog *log)) sift_vtbl_f2_scope_host_pg[51])
#include "access/parallel.h"
#include "access/xact.h"
#include "access/xlog.h"
#include "fmgr.h"
#include "lib/stringinfo.h"
#include "miscadmin.h"
#include "postmaster/autovacuum.h"
#include "postmaster/bgworker.h"
#include "storage/lmgr.h"
#include "utils/snapmgr.h"
#include "col/ffi.h"
#include "col/f2/f2.h"
#include "col/f2/part/ffi.h"
#include "core/cachebudget.h"
#include "core/runtime.h"
#include "core/ffi.h"
#include "core/f2/meta.h"
#include "core/ffi.h"
#include "core/maint/ffi.h"
#include "core/sift.h"
#include "postgres/ffi.h"
StaticAssertDecl(sizeof(RelFileLocator) == 12, "RelFileLocator Rust ABI parity");
StaticAssertDecl(sizeof(SiftScopeSection) == 40, "SiftScopeSection Rust ABI parity");
StaticAssertDecl(sizeof(ScopePlaneSpan) == 12, "ScopePlaneSpan Rust ABI parity");
StaticAssertDecl(sizeof(ScopeEmSpan) == 40, "ScopeEmSpan Rust ABI parity");
StaticAssertDecl(sizeof(SiftScopeEntityMonthEntry) == 32, "SiftScopeEntityMonthEntry Rust ABI parity");
StaticAssertDecl(sizeof(ScopeDeltaJournalHdr) == 64, "ScopeDeltaJournalHdr Rust ABI parity");
StaticAssertDecl(sizeof(SiftScopePlanSynopsisHdr) == 496, "SiftScopePlanSynopsisHdr Rust ABI parity");
StaticAssertDecl(sizeof(SiftScopePlanSynopsisKey) == 24, "SiftScopePlanSynopsisKey Rust ABI parity");
StaticAssertDecl(sizeof(SiftScopePlanSynopsis) == 2032, "SiftScopePlanSynopsis Rust ABI parity");
StaticAssertDecl(sizeof(SiftScopeExecStats) == 360, "SiftScopeExecStats Rust ABI parity");
StaticAssertDecl(sizeof(SiftDeltaStats) == 128, "SiftDeltaStats Rust ABI parity");
StaticAssertDecl(sizeof(ScopeKeyLayout) == 48, "ScopeKeyLayout Rust ABI parity");
StaticAssertDecl(sizeof(ScopeStreamSeg) == 32, "ScopeStreamSeg Rust ABI parity");
StaticAssertDecl(sizeof(SiftScopePck2Cursor) == 216, "SiftScopePck2Cursor Rust ABI parity");
StaticAssertDecl(sizeof(SiftScopeMultiKeyList) == 40, "SiftScopeMultiKeyList Rust ABI parity");
StaticAssertDecl(sizeof(SiftScopeReadMask) == 24, "SiftScopeReadMask Rust ABI parity");
StaticAssertDecl(sizeof(SiftBridgeUnnamed) == 328, "SiftBridgeUnnamed Rust ABI parity");
StaticAssertDecl(sizeof(SiftScopeImpactPlan) == 56, "SiftScopeImpactPlan Rust ABI parity");
StaticAssertDecl(sizeof(SiftScopeDirty) == 40, "SiftScopeDirty Rust ABI parity");
StaticAssertDecl(sizeof(SiftF2MemberRead) == 192, "SiftF2MemberRead Rust ABI parity");
StaticAssertDecl(sizeof(SiftF2MemberRow) == 16, "SiftF2MemberRow Rust ABI parity");
StaticAssertDecl(sizeof(SiftScopeMembers) == 24, "SiftScopeMembers Rust ABI parity");
typedef struct CParBgPolicyEnv
{
	bool		standalone;
	bool		blocked;
	bool		paced;
	int32		max_parallel_maint;
	int32		max_parallel;
	int32		rel_pw;
	bool		maint_async_enabled;
	int32		diag_configured_max;
	int32		diag_effective_max;
} CParBgPolicyEnv;
extern void sift_rs_f2b_unnamed_xact_end(bool is_abort);
extern void sift_rs_f2b_unnamed_subxact_end(bool is_abort_sub, bool is_commit_sub, SubTransactionId my_subid, SubTransactionId parent_subid);
extern void sift_rs_f2b_xs_add(SiftScopeExecStats *into, const SiftScopeExecStats *x);
extern void sift_rs_f2b_bridge_xact_end(void);
extern void sift_rs_f2b_bridge_subxact_end(bool is_abort, bool is_commit, SubTransactionId my_subid, SubTransactionId parent_subid);
extern void sift_rs_f2b_bridge_unlink(const void *owner);
StaticAssertDecl(sizeof(ScopeOptSubEntry) == 32, "ScopeOptSubEntry Rust ABI parity");
StaticAssertDecl(sizeof(ScopeCowSpan) == 56, "ScopeCowSpan Rust ABI parity");
StaticAssertDecl(sizeof(ScopeCowDir) == 16, "ScopeCowDir Rust ABI parity");
StaticAssertDecl(sizeof(ScopeHotSubKey) == 32, "ScopeHotSubKey Rust ABI parity");
StaticAssertDecl(sizeof(SiftManifestScopeRef) == 16, "SiftManifestScopeRef Rust ABI parity");
StaticAssertDecl(sizeof(ScopeChunkReader) == 31368, "ScopeChunkReader Rust ABI parity");
StaticAssertDecl(sizeof(ScopeSubLruSlot) == 32, "ScopeSubLruSlot Rust ABI parity");
StaticAssertDecl(sizeof(ScopeSubIdxWin) == 1048, "ScopeSubIdxWin Rust ABI parity");
StaticAssertDecl(sizeof(ScopeOptCache) == 4256, "ScopeOptCache Rust ABI parity");
StaticAssertDecl(sizeof(ScopeStreamChunkPlan) == 48, "ScopeStreamChunkPlan Rust ABI parity");
#ifdef SIFT_TESTING
StaticAssertDecl(sizeof(SiftScopeChunkStats) == 232, "SiftScopeChunkStats Rust ABI parity");
#endif
StaticAssertDecl(sizeof(SiftScopeMemberKey) == 16, "SiftScopeMemberKey Rust ABI parity");
StaticAssertDecl(sizeof(SiftScopeSpill) == 1376, "SiftScopeSpill Rust ABI parity");
StaticAssertDecl(sizeof(SiftHandoffLen) == 24, "SiftHandoffLen Rust ABI parity");
StaticAssertDecl(sizeof(SiftScopePoolBudget) == 32, "SiftScopePoolBudget Rust ABI parity");
StaticAssertDecl(sizeof(SiftHandoffWriter) == 1456, "SiftHandoffWriter Rust ABI parity");
#ifdef SIFT_TESTING
StaticAssertDecl(sizeof(SiftHandoffReader) == 1456, "SiftHandoffReader Rust ABI parity");
#endif
#include "utils/inval.h"
#include "utils/syscache.h"
StaticAssertDecl(sizeof(SiftScopeNeedMask) == 48, "SiftScopeNeedMask Rust ABI parity");
StaticAssertDecl(sizeof(SiftDvDeltaKey) == 136, "SiftDvDeltaKey Rust ABI parity");
StaticAssertDecl(sizeof(SiftSlabCacheKey) == 216, "SiftSlabCacheKey Rust ABI parity");
StaticAssertDecl(sizeof(SiftLiveCubeKey) == 128, "SiftLiveCubeKey Rust ABI parity");
StaticAssertDecl(sizeof(SiftScopeSpan) == 24, "SiftScopeSpan Rust ABI parity");
typedef struct CProbeEnv
{
	Oid			relid;
	Oid			ix_oid;
	RelFileLocator rel_loc;
	RelFileLocator ix_loc;
	uint32		rel_hash;
	uint32		ix_hash;
	CommandId	curcid;
	CommandId	cmd_id;
	int32		nest_level;
	SubTransactionId sub_xid;
	TransactionId top_xid;
	bool		is_mvcc;
	bool		is_serializable;
} CProbeEnv;
#define sift_rs_f2b_probe_cache_inval ((void (*)(uint32 hash)) sift_vtbl_f2_scope_host_pg[148])
#include "col/f2/preagg/v2.h"
StaticAssertDecl(sizeof(SiftMeasMask) == 16, "SiftMeasMask Rust ABI parity");
StaticAssertDecl(sizeof(SiftScopeShape) == 72, "SiftScopeShape Rust ABI parity");
StaticAssertDecl(sizeof(SiftF2sSink) == 104, "SiftF2sSink Rust ABI parity");
StaticAssertDecl(sizeof(SiftScopeNewest) == 16, "SiftScopeNewest Rust ABI parity");
StaticAssertDecl(sizeof(SiftF2ScopeAdded) == 24, "SiftF2ScopeAdded Rust ABI parity");
StaticAssertDecl(sizeof(SiftF2ScopeCell) == 32, "SiftF2ScopeCell Rust ABI parity");
StaticAssertDecl(sizeof(SiftPendDelIndex) == 64, "SiftPendDelIndex Rust ABI parity");
StaticAssertDecl(sizeof(MapDispatch) == 4096, "MapDispatch Rust ABI parity");
StaticAssertDecl(sizeof(SiftScopeMapMeasure) == 88, "SiftScopeMapMeasure Rust ABI parity");
StaticAssertDecl(sizeof(SiftMapProjection) == 56, "SiftMapProjection Rust ABI parity");
StaticAssertDecl(sizeof(SiftGranuleDict) == 40, "SiftGranuleDict Rust ABI parity");
StaticAssertDecl(sizeof(SiftScopeOwners) == 24, "SiftScopeOwners Rust ABI parity");
StaticAssertDecl(sizeof(SiftScopeQueryNeeds) == 72, "SiftScopeQueryNeeds Rust ABI parity");
StaticAssertDecl(sizeof(SiftScopeDeltaStats) == 32, "SiftScopeDeltaStats Rust ABI parity");
StaticAssertDecl(sizeof(SiftScopeCubeAcc) == 664, "SiftScopeCubeAcc Rust ABI parity");
#include "col/f2/portable.h"
#include "core/host.h"
#include "col/granule/granule.h"
#define SIFT_SKIP_MAGIC			0x534B5032U		/* "SKP2" */
#define SIFT_SKIP_VERSION		1
typedef enum SiftSkipKind
{
	SIFT_SKIP_DICT_BITSET = 1,
	SIFT_SKIP_INT_BITSET64 = 2,
	SIFT_SKIP_EXACT_SET = 3,
	SIFT_SKIP_BLOOM_SB = 4,
	SIFT_SKIP_TRIGRAM_SB = 5
} SiftSkipKind;
#define SIFT_SKIP_NKINDS		5
#define sift_skip_decl_take ((uint8 (*)(const char **pp)) sift_vtbl_f2_storage_host_pg[358])
#define SIFT_SKIP_FILTER_MIN_ROWS	2048
#define SIFT_SKIP_MAX_OFF		PG_UINT32_MAX
#define SIFT_SKIP_GRAN_PRESENT	0
#define SIFT_SKIP_GRAN_EMPTY	1	/* every row of the granule is null in the column: no value can match */
#define SIFT_SKIP_GRAN_NONE		2	/* nothing is kept for the granule in this entry */
typedef struct SiftSkipIndexHeader
{
	uint32		magic;
	uint16		version;
	uint16		flags;
	uint32		nentries;
	uint32		ngranules;
	uint32		reserved[4];
} SiftSkipIndexHeader;
StaticAssertDecl(sizeof(SiftSkipIndexHeader) == 32, "SiftSkipIndexHeader must be 32 bytes");
typedef struct SiftSkipColDesc
{
	uint16		col;
	uint8		kind;
	uint8		flags;
	uint16		param;			/* DICT_BITSET: words of 64 bits; EXACT_SET: SIFT_SKIP_EXACT_HASHES or 0; the filters: bits for each key */
	uint16		pad;
	uint32		meta_off;		/* from the start of the section: ngranules + 1 payload offsets, then a flag for each granule */
	uint32		data_off;
} SiftSkipColDesc;
StaticAssertDecl(sizeof(SiftSkipColDesc) == 16, "SiftSkipColDesc must be 16 bytes");
#define sift_skip_build ((bool (*)(const SiftRows *rows, const int *gstart, int ng, const SiftDictEnc *const *dicts, const SiftColPromo *promos, const SiftAuxBudget *aux, SiftPartBuf *out)) sift_vtbl_f2_storage_host_pg[356])
extern bool sift_skip_join(Relation rel, SiftPart *const *src, int n, const SiftAuxBudget *aux, SiftPartBuf *out);
typedef enum SiftSkipVerdict
{
	SIFT_SKIP_PRUNE,			/* no row of the granule passes the predicate */
	SIFT_SKIP_MAY_MATCH,
	SIFT_SKIP_ALL_MATCH			/* every row of the granule passes it (it holds no null): the predicate is not tested */
} SiftSkipVerdict;
typedef struct SiftSkipReader SiftSkipReader;
#define sift_skip_open ((SiftSkipReader *(*)(Relation rel, const SiftPart *part)) sift_vtbl_f2_storage_host_pg[359])
#define sift_skip_check ((void (*)(Relation rel, const SiftPart *part)) sift_vtbl_f2_storage_host_pg[357])
typedef struct SiftSkipQuery SiftSkipQuery;
struct SiftPredSet;
struct SiftDictPredCache;
#define sift_skip_query ((SiftSkipQuery *(*)(const SiftSkipReader *r, const SiftColDef *def, const SiftColPred *p, const struct SiftDictPredCache *dict, struct SiftPredSet *ps)) sift_vtbl_f2_storage_host_pg[361])
#define sift_skip_probe ((SiftSkipVerdict (*)(Relation rel, const SiftPart *part, SiftSkipReader *r, const SiftSkipQuery *q, uint32 g, bool no_nulls)) sift_vtbl_f2_storage_host_pg[360])
#endif /* SIFT_SKIP_INDEX_H */
