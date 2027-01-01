#ifndef SIFT_L0_SHARD_DIR_H
#define SIFT_L0_SHARD_DIR_H
extern void (*const sift_vtbl_f2_storage_host_pg[])(void);
#include "col/f2/f2.h"
#include "col/f2/preagg/v2.h"
#include "col/col.h"
#include "col/granule/filter.h"
#include "access/genam.h"
#include "access/tableam.h"
#include "nodes/execnodes.h"
#include "utils/rel.h"
#include "utils/tuplesort.h"
#include "port/atomics.h"
#include "storage/lwlock.h"
#include "storage/sharedfileset.h"
#include "utils/dsa.h"
#include "col/f2/meta.h"
#include "lib/stringinfo.h"
#include "storage/buffile.h"
#include "col/f2/del/pend.h"
#include "col/f2/agg/ffi.h"
#include "col/f2/portable.h"
#include "col/f2/ffi.h"
#include "core/f2/ffi.h"
typedef struct SiftDictLookup SiftDictLookup;
typedef struct SiftBuildSharedCodecs SiftBuildSharedCodecs;
typedef struct SiftF2Build SiftF2Build;
typedef struct SiftF2BuildRange
{
	uint8		lo[SIFT_BOUND_BYTES];
	uint64		id;
} SiftF2BuildRange;
typedef struct SiftF2BuildRangeOut SiftF2BuildRangeOut;
struct SiftF2StageStats;
#ifdef SIFT_TESTING
extern void sift_f2_build_stats_reset(void);
extern void sift_f2_build_stats_monotonic(void);
extern void sift_f2_build_set_stats(const struct SiftF2StageStats *stage, int32 partitions, int32 parts_written, int32 workers_launched);
#endif
#define SIFT_STAGE_FANIN_CAP			64
#ifdef SIFT_TESTING
typedef struct SiftF2StageStats
{
	pg_atomic_uint64 cur_bytes;
	pg_atomic_uint64 peak_bytes;
	pg_atomic_uint64 temp_bytes;
	pg_atomic_uint64 temp_files;
	pg_atomic_uint64 spilled_slices;
	pg_atomic_uint64 buf_file_seeks;
	pg_atomic_uint64 chunks_encoded;
	pg_atomic_uint64 chunks_decoded;
	pg_atomic_uint64 evictions;
	pg_atomic_uint64 reduce_passes;
	pg_atomic_uint64 validation_payload_bytes_decoded;
	pg_atomic_uint64 validation_temp_bytes;
	pg_atomic_uint64 write_payload_rows;
	pg_atomic_uint64 stream_parts_written;
	pg_atomic_uint64 first_claim;	/* the partition a parallel merge claims first */
} SiftF2StageStats;
extern SiftF2StageStats *sift_f2_stage_stats_cur;
extern void sift_f2_build_unique_stats_error(const SiftF2StageStats *stage);
#define SIFT_STAGE_COUNT(field) \
	do { if (sift_f2_stage_stats_cur != NULL) (void) pg_atomic_fetch_add_u64(&sift_f2_stage_stats_cur->field, 1); } while (0)
#else
#define SIFT_STAGE_COUNT(field) ((void) 0)
#endif
struct SiftF2ScopeFuse;
typedef struct SiftPartStreamWriter SiftPartStreamWriter;
#define sift_part_stream_abort ((void (*)(SiftPartStreamWriter *w)) sift_vtbl_f2_storage_host_pg[194])
typedef struct SkipStreamCol
{
	uint16		col;
	uint8		kind;
	bool		is_explicit;
	uint16		param;
	SiftPartBuf data;
	uint32	   *plen;
	uint8	   *flags;
	uint32		gcap;
} SkipStreamCol;
typedef struct PointStreamCol
{
	uint16		col;
	uint8		key_kind;
	bool		dropped;
	uint64	   *hashes;
	uint32	   *refs;
	uint32		n;
	uint32		cap;
} PointStreamCol;
#include "col/f2/journal.h"
struct SiftPartStreamWriter
{
	SiftF2Build *bs;
	Relation	rel;
	const SiftF2Rel *f;
	uint32		part_id;
	uint64		part_gen;
	uint16		level;
	SiftCompressTier tier;
	Size		budget;
	const SiftBuildSharedCodecs *shared;
	MemoryContext cx;
	MemoryContext granule_cx;
	SiftRowBuf *gbuf;
	uint64		gbuf_str_bytes;
	SiftPartBuf granule_enc;
	SiftPartBuf *chunk_bodies;
	SiftChunkRef *chunk_refs;
	SiftColIn  *gcols;
	SiftPartBuf *dcodes;		/* per column: the shared dictionary codes of the granule's values */
	uint64	  **dict_seen;		/* per shared dictionary column: the codes the part holds, for the NDV of SEC_COL_STATS */
	SiftClusterGate cluster_gate;
	SiftPartBuf stream_buf;
	bool		streaming_started;
	bool		split_epochs;
	SiftExtent *extents;
	int			nextents;
	int			ext_cap;
	SiftExtent	cur_ext;
	uint32		cur_ext_blk;
	SiftBulkRun *bulk_run;
	SiftPartBulkWriter fallback_w;
	bool		fallback_open;
	uint64		stream_off;
	uint64		gdata_bytes;
	uint64		gdata_comp_bytes;
	uint64		pages_written;
	uint64		est_rows;
	uint64		est_pages;
	uint32		extra_part_flags;
	BlockNumber extlist_blk;
	int			extlist_n;
	BlockNumber hdr_blk;
	uint32		ngranules;
	uint32		gcap;
	uint64		total_rows;
	SiftGranuleDesc *dir;
	SiftTidIndexEntry *tix;
	uint32	   *tid_end;		/* SEC_TID_OFFSETS */
	SiftZone   *zones;
	SiftPartBuf range_zones;
	const Oid  *range_types;
	SiftPartBuf tstride;
	uint32	   *tstride_off;
	SiftPartBuf excs;
	SiftPartBuf vers;
	bool		unfrozen;
	FullTransactionId pmin;
	FullTransactionId pmax;
	uint64		tid_min;
	uint64		tid_max;
	bool		want_preagg;
	SiftPreaggBuild *pa;
	SiftDerivedListBuild *derived;
	uint32		pa_cap;
	SiftColStatsBuilder *col_stats;
	SiftMStatsBuilder *mstats;
	SiftDaymaskBuilder *daymask;
	struct SiftAggTotalsBuilder *agg_totals;
	SiftKeySpec km_spec;
	bool		has_km_spec;
	SiftKeyMarksBuilder *km_builder;
	bool		km_broken;
	bool		has_prev_km;
	SiftKeyVal	prev_km[SIFT_KEY_COLS_MAX];
	SiftPartBuf prev_km_buf;
	bool		want_skip;
	bool		has_explicit_skip;
	uint64	   *skip_tab;
	uint32	   *skip_tab_gen;
	uint32		skip_gen;
	uint32	   *skip_tri_tab;
	uint32	   *skip_tris;
	SkipStreamCol *skip_streams;
	int			nskip_streams;
	int			skip_cap;
	int		   *skip_sidx;
	uint64		skip_filter_bytes;
	uint64		skip_explicit_bytes;
	bool		want_point;
	bool		point_inited;
	PointStreamCol pt_cols[SIFT_POINT_MAX_COLS];
	int			npt_cols;
	Size		pt_mem_used;
	Size		pt_mem_cap;
	SiftF2KllBuild *kll;
	SiftF2KllCols kll_cols;
	bool		has_kll;
	SiftUniqFilterBuild *uniq_filter;
	uint8		kmin[SIFT_BOUND_BYTES];
	uint8		kmax[SIFT_BOUND_BYTES];
	bool		has_kmin;
	int64		tmin[SIFT_MANIFEST_TIME_COLS];
	int64		tmax[SIFT_MANIFEST_TIME_COLS];
	uint32		time_flags;
	SiftPendDelRec *ended;
	int			nended;
	int			ended_cap;
};
#define SKIP_TAB_N				16384
#define sift_stream_skip_add ((void (*)(SiftPartStreamWriter *w, uint32 g, const SiftColIn *gcols, int cnt)) sift_vtbl_f2_storage_host_pg[271])
#define sift_stream_skip_finish ((bool (*)(SiftPartStreamWriter *w, const SiftAuxBudget *aux, SiftPartBuf *out)) sift_vtbl_f2_storage_host_pg[272])
#include "access/transam.h"
#include "storage/bufpage.h"
#define SIFT_L0_SHARD_ABS_MAX		SIFT_L0_GC_MAX_SHARDS
#define SIFT_L0_FRESH_MAX			(SIFT_L0_SHARD_ABS_MAX + 4)	/* the pages a directory and its shard slabs take together, and the successor pages of a record */
typedef struct SiftL0ShardDirData
{
	uint32		dir_magic;
	uint16		nshards;
	uint16		dir_flags;
	uint64		dir_gen;
	BlockNumber draining_slab_blk;
	uint32		pad;
	BlockNumber slab_tail[SIFT_L0_SHARD_ABS_MAX];
	uint16		slab_pages[SIFT_L0_SHARD_ABS_MAX];
	uint32		slab_rows[SIFT_L0_SHARD_ABS_MAX];
	BlockNumber reserved_blk[SIFT_L0_SHARD_ABS_MAX];	/* always InvalidBlockNumber */
	uint16		reserved_pages[SIFT_L0_SHARD_ABS_MAX];	/* always 0 */
} SiftL0ShardDirData;
StaticAssertDecl(sizeof(SiftL0ShardDirData) == 152, "SiftL0ShardDirData is 152 bytes");
StaticAssertDecl(sizeof(SiftL0SlabPageData) + sizeof(SiftL0ShardDirData) <= SIFT_PAGE_PAYLOAD,
				 "SiftL0ShardDirData must fit on one SIFT_PT_L0_SLAB page");
typedef struct pg_attribute_aligned(PG_CACHE_LINE_SIZE) SiftL0ShardShm
{
	RelFileLocator locator;
	uint64		part_id;
	pg_atomic_uint64 write_epoch;
	pg_atomic_uint32 dir_blk;
	pg_atomic_uint32 nshards;
	pg_atomic_uint32 tail[SIFT_L0_SHARD_ABS_MAX];
	pg_atomic_uint32 flush_wanted;	/* SIFT_L0_FLUSH_* */
	pg_atomic_uint32 claimed;		/* the generation of the key above: 0 for an entry never used, odd while the key is being set */
	pg_atomic_uint32 heapref;		/* the shard slabs hold SiftL0HeapRef[] (SIFT_L0_DIR_HEAPREF), not batch records */
	pg_atomic_uint32 active;		/* the backends that hold the entry (sift_l0_hot_find, sift_l0_hot_claim): it is given to no other partition meanwhile */
} SiftL0ShardShm;
StaticAssertDecl(sizeof(SiftL0ShardShm) == PG_CACHE_LINE_SIZE, "SiftL0ShardShm is one cache line");
#define SIFT_L0_HOT_SLOTS			2048
typedef struct SiftL0HotTable
{
	SiftShmLock claim_lock;
	SiftL0ShardShm shm[SIFT_L0_HOT_SLOTS];
} SiftL0HotTable;
#define sift_l0_hot_init ((void (*)(SiftL0HotTable *t, int tranche)) sift_vtbl_f2_storage_host_pg[174])
typedef struct SiftL0Totals
{
	uint64		rows;
	uint32		pages;
} SiftL0Totals;
#ifndef SIFT_HREF_STANDALONE
#define sift_l0_dir_pages ((void (*)(Relation rel, uint64 part_id, BlockNumber anchor, void (*visit) (void *ctx, BlockNumber blk, const char *pg), void *ctx)) sift_vtbl_f2_storage_host_pg[172])
typedef enum SiftL0Event
{
	SIFT_L0_EV_SLAB_FLUSH,		/* a slab or directory written out as a part */
	SIFT_L0_EV_HREF_FLUSH,		/* of those, a chain of heap references */
	SIFT_L0_EV_COLD_HREF_FLUSH,	/* a full cold chain of references a writer flushed before its append */
	SIFT_L0_EV_DIRECT_L1,		/* rows enough for level 1 written there, not to level 0 */
	SIFT_L0_EV_STORM_DEFER,		/* a writer that found the hard-cap flush of a directory run by another and went on */
	SIFT_L0_NEVENTS
} SiftL0Event;
#ifdef SIFT_TESTING
extern int64 sift_l0_events[SIFT_L0_NEVENTS];
#define SIFT_L0_NOTE_IF(cond, ev)	((cond) ? (void) sift_l0_events[ev]++ : (void) 0)
#else
#define SIFT_L0_NOTE_IF(cond, ev)	((void) 0)
#endif
#define SIFT_L0_NOTE(ev)			SIFT_L0_NOTE_IF(true, ev)
#endif							/* !SIFT_HREF_STANDALONE */
#include "core/host.h"
#include "core/runtime.h"
#ifndef SIFT_HREF_STANDALONE
#include "utils/snapshot.h"
#endif							/* !SIFT_HREF_STANDALONE */
#endif /* SIFT_L0_SHARD_DIR_H */
