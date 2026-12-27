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
#define SIFT_P1_INT_CARD_CAP	32
typedef struct SiftP1ColSummary
{
	uint8		kind;
	uint8		hint;
	uint8		group1;
	bool		astext;
	bool		dict_overflow;
	bool		has_exc;
	bool		any_key_present;
	bool		any_key_absent;
	bool		has_int_range;
	bool		int_overflow;
	uint8		int_ndist;
	int64		int_min;
	int64		int_max;
	int64		int_seen[SIFT_P1_INT_CARD_CAP];
	uint64		non_null_count;
	uint64		total_str_bytes;
	uint64		distinct_est_hll[64];
	StringInfoData dict_bytes;
	uint32	   *dict_off;
	uint32	   *dict_len;
	uint64	   *dict_freq;
	int32	   *dict_slots;
	uint32		dict_n;
	uint32		dict_cap;
	uint32		dict_slot_cap;
	uint32		dict_max;
	uint32		dict_bytes_max;
	uint32		nsamples;
	uint32		sample_cap;
	uint64		seen;
	char	  **str_samp;
	uint32	   *str_samp_len;
	uint8	   *str_samp_tag;
	uint64		str_samp_bytes;
	double	   *f8_samp;
} SiftP1ColSummary;
typedef struct SiftP1WorkerSummary
{
	MemoryContext cx;
	const SiftF2Rel *f;
	Size		budget;
	int			ncols;
	uint64		total_rows;
	SiftP1ColSummary *cols;
	SiftRowBuf *preagg_rb;
	uint32		preagg_cap;
	Size		preagg_mem_cap;
	uint64		prng_state;
} SiftP1WorkerSummary;
typedef struct SiftDictLookup SiftDictLookup;
typedef struct SiftP1ScopeCol
{
	bool		dict_overflow;
	bool		has_exc;
	bool		any_key_present;
	bool		any_key_absent;
	bool		has_int_range;
	bool		int_overflow;
	uint8		int_ndist;
	int64		int_min;
	int64		int_max;
	int64		int_seen[SIFT_P1_INT_CARD_CAP];
	uint32		dict_n;
	const char **dict_str;
	uint32	   *dict_len;
	uint64	   *dict_freq;
} SiftP1ScopeCol;
typedef struct SiftBuildSharedCodecs
{
	MemoryContext cx;
	int			ncols;
	SiftDictEnc **dicts;
	SiftDictLookup *dict_hash;
	SiftColPromo *promos;
	int			npromo;
	SiftPartCodecs *codecs;
	uint8	   *int_card;
	bool		has_preagg_plan;
	SiftPreaggPlan preagg_plan;
	uint64		point_dir_colmask;
	uint64		skip_colmask;
	SiftPartBuf dictsec;		/* pre-encoded SEC_DICTS payload shared across partitions */
	bool		has_dictsec;
	uint64		total_rows;		/* the rows every participant staged, and of each column those that are not NULL: what the parts will hold (the leader's merge only) */
	uint64	   *non_null;
	SiftP1ScopeCol *scope_cols;	/* per-column exact scope inference stats (the leader's merge only) */
} SiftBuildSharedCodecs;
#define sift_p1_summary_begin ((SiftP1WorkerSummary *(*)(const SiftF2Rel *f, Size budget, uint64 seed)) sift_vtbl_f2_storage_host_pg[256])
extern void sift_p1_summary_observe_rowbuf(SiftP1WorkerSummary *sum, const SiftRowBuf *rb);
extern void sift_p1_summary_free(SiftP1WorkerSummary *sum);
#define sift_p1_summary_serialize ((void *(*)(const SiftP1WorkerSummary *sum, Size *out_len)) sift_vtbl_f2_storage_host_pg[257])
#define sift_p1_build_shared_codecs ((SiftBuildSharedCodecs *(*)(const SiftF2Rel *f, SiftCompressTier tier, SiftP1WorkerSummary *const *local_sums, const void *const *blobs, const Size *blob_lens, int n)) sift_vtbl_f2_storage_host_pg[255])
#define sift_shared_codecs_serialize ((void *(*)(const SiftBuildSharedCodecs *sc, Size *out_len)) sift_vtbl_f2_storage_host_pg[355])
#define sift_shared_codecs_deserialize ((SiftBuildSharedCodecs *(*)(const SiftF2Rel *f, const void *blob, Size len)) sift_vtbl_f2_storage_host_pg[353])
#define sift_shared_codecs_free ((void (*)(SiftBuildSharedCodecs *sc)) sift_vtbl_f2_storage_host_pg[354])
extern uint32 sift_shared_dict_code(const SiftBuildSharedCodecs *sc, int col, const char *s, uint32 len);
typedef struct SiftF2Build SiftF2Build;
typedef struct SiftF2BuildGens SiftF2BuildGens;
typedef struct SiftF2BuildHand SiftF2BuildHand;
typedef struct SiftF2BuildRange
{
	uint8		lo[SIFT_BOUND_BYTES];
	uint64		id;
} SiftF2BuildRange;
typedef struct SiftF2BuildRangeOut SiftF2BuildRangeOut;
struct SiftBuildSharedCodecs;
struct SiftP1WorkerSummary;
struct SiftF2StageStats;
struct SiftF2StageWorkerSlot;
extern void sift_f2_build_stage_begin(SiftF2Build *bs, bool parallel, bool direct_spill, Size est_stage_bytes,
									  int worker_id, int nparticipants,
									  dsa_area *dsa, SharedFileSet *fileset, struct SiftF2StageWorkerSlot *slots,
									  pg_atomic_uint64 *shared_pool_used
#ifdef SIFT_TESTING
									  ,struct SiftF2StageStats *stats
#endif
);
#ifdef SIFT_TESTING
extern void sift_f2_build_stats_reset(void);
extern void sift_f2_build_stats_monotonic(void);
extern void sift_f2_build_set_stats(const struct SiftF2StageStats *stage, int32 partitions, int32 parts_written, int32 workers_launched);
#endif
#define SIFT_STAGE_CHUNK_ROWS			8192
#define SIFT_STAGE_CURSOR_READAHEAD		(256 * 1024)
#define SIFT_STAGE_FANIN_CAP			64
#define SIFT_STAGE_DIRECT_BUCKETS		64
typedef struct SiftF2StageWorkerSlot SiftF2StageWorkerSlot;
typedef struct SiftF2StageSlice
{
	uint32		part_idx;		/* 0 .. nparts - 1 */
	uint32		worker_id;		/* 0 .. nparticipants - 1 */
	uint16		bucket_id;		/* 0 .. nbuckets - 1 */
	uint32		nrows;
	uint32		ndels;
	uint32		raw_len;
	uint32		comp_len;
	uint32		key_raw_len;
	uint32		key_comp_len;
	bool		keys_only;
	bool		in_spill;
	int			fileno;
	int64		offset;
	dsa_pointer dp;				/* parallel in-RAM slice */
	void	   *local_ptr;		/* serial in-RAM slice */
} SiftF2StageSlice;
typedef struct SiftF2StageDel SiftF2StageDel;
typedef struct SiftF2Stage SiftF2Stage;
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
extern bool sift_f2_stage_in_validation;
extern void sift_f2_build_unique_stats_error(const SiftF2StageStats *stage);
#define SIFT_STAGE_ADD(field, count) \
	do { if (sift_f2_stage_stats_cur != NULL) (void) pg_atomic_fetch_add_u64(&sift_f2_stage_stats_cur->field, (count)); } while (0)
#else
#define SIFT_STAGE_ADD(field, count) ((void) 0)
#endif
#define SIFT_STAGE_COUNT(field) SIFT_STAGE_ADD(field, 1)
extern SiftF2Stage *sift_f2_stage_begin(Relation index, const SiftF2Rel *f, const SiftF2BuildRange *splits, int nparts,
										Size budget, bool parallel, bool direct_spill, Size est_stage_bytes,
										int worker_id, int nparticipants,
										dsa_area *dsa, SharedFileSet *fileset, SiftF2StageWorkerSlot *slots,
										pg_atomic_uint64 *shared_pool_used
#ifdef SIFT_TESTING
										,SiftF2StageStats *stats
#endif
);
#define sift_f2_stage_flush_work ((void (*)(SiftF2Stage *st, SiftRowBuf *rb, const SiftPendDelRec *ended, int nended)) sift_vtbl_f2_storage_host_pg[164])
struct SiftF2ScopeFuse;
extern void sift_f2_build_drop(SiftF2Build *bs, bool unwind);
typedef struct StageSliceHdr
{
	uint32		magic;
	uint32		nchunks;
	uint32		nrows;
	uint32		ndels;
} StageSliceHdr;
typedef struct StageChunkHdr
{
	uint32		comp_len;
	uint32		raw_len;
	uint32		nrows;
	uint32		ndels;
	uint8		alg;
	uint8		pad[3];
} StageChunkHdr;
typedef struct StageColView
{
	bool		all_null;
	const bool *isnull;
	const uint8 *tag;
	const int64 *i;
	const double *f;
	const char **s;
	const uint32 *slen;
	const char **xpay;
	const uint32 *xplen;
	uint32	   *estart;			/* nrows + 1 for group columns; NULL otherwise */
} StageColView;
typedef struct StageScratchSlab StageScratchSlab;
typedef struct StageSliceCursor
{
	const SiftF2StageSlice *slice;
	const SiftPartSpec *spec;
	const bool *is_group_parent;
	const char *mem_base;
	BufFile    *spill_file;
	bool		owns_file;
	int			next_fileno;
	int64		next_offset;
	Size		mem_off;
	uint32		nchunks;
	uint32		chunk_idx;
	StageChunkHdr *chunk_hdrs;
	bool		streaming;
	char	   *io_buf;
	uint32		io_pos;
	uint32		io_len;
	uint32		io_cap;
	char	   *comp_buf;
	uint32		comp_cap;
	StringInfo	comp_scratch;
	char	   *raw_buf;
	uint32		raw_cap;
	char	   *scratch_buf;
	Size		scratch_used;
	Size		scratch_cap;
	StageScratchSlab *scratch_ovf;
	Size		scratch_ovf_bytes;
	uint32		chunk_nrows;
	uint32		row;
	const uint8 (*keys)[SIFT_BOUND_BYTES];
	const uint64 *tid;
	const uint32 *xmin;
	const uint32 *cmin;
	StageColView *cols;
	uint32		ndels;
	uint32		del_at;
	const SiftF2StageDel *dels;
	bool		all_frozen;
	bool		done;
	uint64		key_hi;
	uint64		key_lo;
} StageSliceCursor;
#define sift_f2_stage_cursor_open ((StageSliceCursor *(*)(MemoryContext merge_cx, const SiftF2StageSlice *slice, const SiftPartSpec *spec, const bool *is_group_parent, uint32 io_cap, const void *mem_base, BufFile *spill_file, bool owns_file, StringInfo comp_scratch)) sift_vtbl_f2_storage_host_pg[163])
#define sift_f2_stage_cursor_close ((void (*)(StageSliceCursor *cur)) sift_vtbl_f2_storage_host_pg[162])
#define sift_f2_stage_cursor_advance ((bool (*)(StageSliceCursor *cur)) sift_vtbl_f2_storage_host_pg[161])
typedef struct StageReduce
{
	BufFile    *files[2];
	int			end_fileno[2];
	int64		end_offset[2];
} StageReduce;
typedef union StageLink
{
	dsa_pointer shared;
	void	   *local;
} StageLink;
typedef struct StagePosition
{
	int64		offset;
	int			fileno;
} StagePosition;
typedef struct StageHead
{
	StageLink	ram;
	StagePosition disk;
	uint64		weight;
	Size		resident;
	uint32		spilled;
} StageHead;
struct SiftF2Stage
{
	const SiftF2Rel *f;
	SiftCompactCut cut;
	int			epoch_rows;
	const SiftF2BuildRange *splits;
	int			nparts;
	Size		budget;
	Size		work_cap;
	Size		pool_cap;
	Size		pool_used;
	uint64		spilled_slices;
	pg_atomic_uint64 *shared_pool_used;
	bool		parallel;
	bool		direct_spill;
	bool		keys_cover_order;
	SiftPartSpec key_spec;
	SiftCellKind key_kinds[INDEX_MAX_KEYS];
	uint16		key_order[INDEX_MAX_KEYS];
	int			worker_id;
	int			nparticipants;
	dsa_area   *dsa;
	SharedFileSet *fileset;
	SiftF2StageWorkerSlot *slots;
	MemoryContext cx;
	MemoryContext pool_cx;
	int			nbuckets;
	BufFile   **spill_buckets;
	int		   *perm;
	int			perm_cap;
	StringInfoData slice_buf;
	SiftF2StageDel *dels_tmp;
	int			dels_cap;
	StageHead  *heads;
	StageReduce reduce;
	SiftP1WorkerSummary *p1;
	SiftBuildSharedCodecs *shared_codecs;
#ifdef SIFT_TESTING
	SiftF2StageStats *stats;
#endif
};
#define sift_stage_spill_bucket_name ((void (*)(char *buf, Size len, int bucket_id, int worker_id)) sift_vtbl_f2_storage_host_pg[369])
#define sift_f2_stage_claim_order ((void (*)(const SiftF2Stage *st, uint32 *order, uint32 *rem)) sift_vtbl_f2_storage_host_pg[160])
typedef struct StageSliceIter
{
	int			part;
	int			worker;
	StageHead	head;
	BufFile    *file;
	SiftF2StageSlice slice;
} StageSliceIter;
#define sift_stage_next ((const SiftF2StageSlice *(*)(const SiftF2Stage *st, StageSliceIter *it)) sift_vtbl_f2_storage_host_pg[367])
#define sift_f2_stage_merge_fanin ((int (*)(const SiftF2Stage *st, const SiftF2StageSlice *slices, int k, bool any_spilled)) sift_vtbl_f2_storage_host_pg[165])
#define sift_f2_stage_own_fds ((int (*)(Size budget, int k)) sift_vtbl_f2_storage_host_pg[166])
extern int sift_f2_stage_reduce(SiftF2Stage *st, MemoryContext merge_cx, SiftF2StageSlice *slices, int k, int fanin, const bool *is_group_parent, StageReduce *rd);
typedef struct SiftPartStreamWriter SiftPartStreamWriter;
#define sift_part_stream_push_cursor_row ((void (*)(SiftPartStreamWriter *w, StageSliceCursor *cur)) sift_vtbl_f2_storage_host_pg[269])
#define sift_part_stream_abort ((void (*)(SiftPartStreamWriter *w)) sift_vtbl_f2_storage_host_pg[268])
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
#define sift_stream_skip_add ((void (*)(SiftPartStreamWriter *w, uint32 g, const SiftColIn *gcols, int cnt)) sift_vtbl_f2_storage_host_pg[374])
#define sift_stream_skip_finish ((bool (*)(SiftPartStreamWriter *w, const SiftAuxBudget *aux, SiftPartBuf *out)) sift_vtbl_f2_storage_host_pg[375])
#include "access/transam.h"
#include "storage/bufpage.h"
#define SIFT_L0_SHARD_ABS_MAX		SIFT_L0_GC_MAX_SHARDS
#define SIFT_L0_FRESH_MAX			(SIFT_L0_SHARD_ABS_MAX + 4)	/* the pages a directory and its shard slabs take together, and the successor pages of a record */
#define SIFT_L0_PAGE_DATA_OFFSET	SIFT_PAGE_DATA_OFFSET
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
	BlockNumber pd_tail[SIFT_L0_SHARD_ABS_MAX];
	uint16		pd_pages[SIFT_L0_SHARD_ABS_MAX];
} SiftL0ShardDirData;
StaticAssertDecl(sizeof(SiftL0ShardDirData) == 152, "SiftL0ShardDirData is 152 bytes");
StaticAssertDecl(sizeof(SiftL0SlabPageData) + sizeof(SiftL0ShardDirData) <= SIFT_PAGE_PAYLOAD,
				 "SiftL0ShardDirData must fit on one SIFT_PT_L0_SLAB page");
#define SIFT_L0_SL(pg)		((SiftL0SlabPageData *) ((char *) (pg) + SIFT_L0_PAGE_DATA_OFFSET))
#define SIFT_L0_PD(pg)		((SiftPendDelPageData *) ((char *) (pg) + SIFT_L0_PAGE_DATA_OFFSET))
typedef struct SiftL0PageIO
{
	void	   *ctx;
	BlockNumber (*alloc) (void *ctx);	/* a block from the local metadata batch (no Block-0 lock); its page is not formatted */
	bool		(*alloc_pooled) (void *ctx, BlockNumber *blks, int n);	/* n blocks from the pool of the file, all or none (false): no allocator, Block 0 or extension, for a writer under a shared lock */
	void		(*release) (void *ctx, const BlockNumber *blocks, int n);	/* to the FSM quarantine: readers of an older manifest may still hold it */
	void		(*record_begin) (void *ctx);
	char	   *(*record_page) (void *ctx, BlockNumber blk, SiftPageType type, bool full_image);	/* exclusively locked working copy (a full image is a page of type); at most SIFT_L0_REC_PAGES per record */
	void		(*record_done) (void *ctx);	/* one WAL record for every page of the record; unlocks them */
	void		(*record_abort) (void *ctx);
	const char *(*read_lock) (void *ctx, BlockNumber blk, SiftPageType type);	/* SIFT_BUF_LOCK_SHARE */
	void		(*read_unlock) (void *ctx, BlockNumber blk);
} SiftL0PageIO;
typedef struct pg_attribute_aligned(PG_CACHE_LINE_SIZE) SiftL0ShardShm
{
	RelFileLocator locator;
	uint64		part_id;
	pg_atomic_uint64 write_epoch;
	pg_atomic_uint32 dir_blk;
	pg_atomic_uint32 nshards;
	pg_atomic_uint32 tail[SIFT_L0_SHARD_ABS_MAX];
	pg_atomic_uint32 pd_tail[SIFT_L0_SHARD_ABS_MAX];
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
#define sift_l0_hot_init ((void (*)(SiftL0HotTable *t, int tranche)) sift_vtbl_f2_storage_host_pg[238])
typedef struct SiftL0ScanVisitor
{
	void		(*batch) (void *ctx, const SiftL0BatchHeader *rec);
	void		(*dels) (void *ctx, const SiftL0GcDel *dels, uint32 n);
	void		(*refs) (void *ctx, const SiftL0HeapRef *refs, uint32 n);	/* the references of a SIFT_L0_SLAB_HEAPREF page, oldest page last */
	void		(*page) (void *ctx, BlockNumber blk, const char *pg);
	void		(*after_page) (void *ctx, BlockNumber blk);
	void		(*slab) (void *ctx, BlockNumber head);	/* visit slab anchors without walking their data or delete chains */
	bool		(*stop) (void *ctx);
	void	   *ctx;
} SiftL0ScanVisitor;
extern void sift_l0_scan(const SiftL0PageIO *io, BlockNumber anchor, const SiftL0ScanVisitor *v, bool follow_draining);
typedef struct SiftL0Totals
{
	uint64		rows;
	uint32		pages;
	uint32		pd_pages;
} SiftL0Totals;
typedef void (*SiftL0AnchorFn) (void *ctx, BlockNumber new_anchor, SiftL0Totals totals);
#ifndef SIFT_HREF_STANDALONE
#define sift_l0_dir_pages ((void (*)(Relation rel, uint64 part_id, BlockNumber anchor, void (*visit) (void *ctx, BlockNumber blk, const char *pg), void *ctx)) sift_vtbl_f2_storage_host_pg[236])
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
typedef struct SiftHrefVis
{
	void	   *ctx;
	SiftXidStatus (*xid_status) (void *ctx, TransactionId xid);
	bool		(*pend_deleted) (void *ctx, const SiftL0HeapRef *ref);
} SiftHrefVis;
typedef struct SiftHrefTuple SiftHrefTuple;
typedef struct SiftHrefHeap
{
	void	   *ctx;
	bool		(*fetch) (void *ctx, const SiftL0HeapRef *ref, SiftHrefTuple *out);	/* a version of the chain at ref->ctid is there for the snapshot */
	bool		(*is_current) (void *ctx, TransactionId xid);	/* the transaction or one of its subtransactions */
	void		(*hit) (void *ctx, const SiftL0HeapRef *ref, TransactionId xmin, uint32 cmin);	/* called with the tuple current, before the next fetch */
} SiftHrefHeap;
#ifndef SIFT_HREF_STANDALONE
#include "access/genam.h"
#include "utils/snapshot.h"
#include "col/f2/del/pend.h"
#include "col/f2/preagg/v2.h"
typedef struct SiftHrefIo
{
	Relation	rel;
	uint32		part_id;
	SiftXlog	x;
	Buffer		rd;
	SiftMetaNew fresh[SIFT_L0_FRESH_MAX];	/* the pages handed out and not published yet */
	int			nfresh;
	SiftMetaNew spare[SIFT_L0_FRESH_MAX];	/* pages and generations taken outside the stripe of a shard, which an apply of this backend takes before the pool */
	int			nspare;
	BlockNumber bare[SIFT_L0_FRESH_MAX];	/* pages taken from the pool when the chunk of generations had none for them: numbered outside the stripe */
	int			nbare;
	SiftL0PageIO io;
} SiftHrefIo;
#define sift_href_io_init ((void (*)(SiftHrefIo *h, Relation rel, uint32 part_id)) sift_vtbl_f2_storage_host_pg[231])
#endif							/* !SIFT_HREF_STANDALONE */
#endif /* SIFT_L0_SHARD_DIR_H */
