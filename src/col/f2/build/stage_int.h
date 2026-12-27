#ifndef SIFT_F2_BUILD_STAGE_INT_H
#define SIFT_F2_BUILD_STAGE_INT_H

#include "col/f2/f2.h"
#include "col/f2/preagg/v2.h"
#include "col/fsst.h"
#include "col/granule/part/int.h"
#include "access/genam.h"
#include "access/tableam.h"
#include "nodes/execnodes.h"
#include "utils/rel.h"
#include "utils/tuplesort.h"
#include "port/atomics.h"
#include "storage/lwlock.h"
#include "storage/sharedfileset.h"
#include "utils/dsa.h"
#include "col/f2/part/format.h"
#include "lib/stringinfo.h"
#include "storage/buffile.h"
#include "col/f2/del/pend.h"
#include "col/f2/agg/ffi.h"
#include "col/f2/portable.h"
#include "col/f2/ffi.h"
#include "col/f2/kll/kll.h"
#include "col/f2/uniq/ffi.h"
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

	/* Bounded distinct string table (open-addressed offsets into dict_bytes) */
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

	/* Reservoir samples for FSST/ZDICT/promo or float8 codec selection */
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

typedef struct SiftDictLookup
{
	int32	   *slots;
	uint32		mask;
} SiftDictLookup;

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

extern SiftP1WorkerSummary *sift_p1_summary_begin(const SiftF2Rel *f, Size budget, uint64 seed);
extern void sift_p1_summary_observe_rowbuf(SiftP1WorkerSummary *sum, const SiftRowBuf *rb);
extern void sift_p1_summary_free(SiftP1WorkerSummary *sum);

extern void *sift_p1_summary_serialize(const SiftP1WorkerSummary *sum, Size *out_len);
extern SiftBuildSharedCodecs *sift_p1_build_shared_codecs(const SiftF2Rel *f, SiftCompressTier tier,
														  SiftP1WorkerSummary *const *local_sums,
														  const void *const *blobs, const Size *blob_lens, int n);

extern void *sift_shared_codecs_serialize(const SiftBuildSharedCodecs *sc, Size *out_len);
extern SiftBuildSharedCodecs *sift_shared_codecs_deserialize(const SiftF2Rel *f, const void *blob, Size len);
extern void sift_shared_codecs_free(SiftBuildSharedCodecs *sc);

extern uint32 sift_shared_dict_code(const SiftBuildSharedCodecs *sc, int col, const char *s, uint32 len);

typedef struct SiftF2Build SiftF2Build;

typedef struct SiftF2BuildGens
{
	pg_atomic_uint64 next;
	uint64		end;
	uint64		first;			/* a staged build: the first part of range r takes first + r, whoever merges it, so the generations follow the key order */
} SiftF2BuildGens;

/* The parts of one participant that no commit has taken yet, and whether any of them is small enough to be packed (sift_compact_pack_tails) */
typedef struct SiftF2BuildHand
{
	uint32		n;
	bool		tiny;
	SiftPartDesc parts[SIFT_PARTLIST_CAP];
} SiftF2BuildHand;

/* The leader: the parts of the hands[0 .. n) and its own are committed together; whether any of them is tiny is the answer of sift_f2_build_tiny */
typedef struct SiftF2BuildRange
{
	uint8		lo[SIFT_BOUND_BYTES];
	uint64		id;
} SiftF2BuildRange;

typedef struct SiftF2BuildRangeOut
{
	bool		has_part;
	int			nparts;
	SiftPartDesc desc;
	union
	{
		dsa_pointer parts_dp;
		void	   *local_parts;
	};
	union
	{
		dsa_pointer dels_dp;
		void	   *local_dels;
	};
	Size		parts_cap;
	Size		dels_cap;
	int			ndels;
} SiftF2BuildRangeOut;

struct SiftBuildSharedCodecs;
struct SiftP1WorkerSummary;
struct SiftF2StageStats;
struct SiftF2StageWorkerSlot;
struct SiftF2StageClaims;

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

/* One directory head per partition, published at the scan barrier. */
typedef struct SiftF2StageWorkerSlot
{
	dsa_pointer heads_dp;
	bool		spilled;
	dsa_pointer p1_dp;
	Size		p1_len;
} SiftF2StageWorkerSlot;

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

typedef struct SiftF2StageDel
{
	uint32		row_idx;
	TransactionId xmax;
	CommandId	cmax;
} SiftF2StageDel;

typedef struct SiftF2Stage SiftF2Stage;

/*
 * The partitions of a parallel merge in shared memory: claimed heaviest first (order, nparts uint32 in the DSA of the build), so the largest merges do not
 * start last; a bucket's spill files are deleted when the last of its partitions is merged
 */
typedef struct SiftF2StageClaims
{
	pg_atomic_uint32 next;
	pg_atomic_uint32 bucket_rem[SIFT_STAGE_DIRECT_BUCKETS];
	dsa_pointer order;
} SiftF2StageClaims;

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

/* The counters of the stage this process runs (NULL outside a build): staging code without the stage at hand counts into them */
extern SiftF2StageStats *sift_f2_stage_stats_cur;
extern bool sift_f2_stage_in_validation;
extern void sift_f2_build_unique_stats_error(const SiftF2StageStats *stage);
#define SIFT_STAGE_ADD(field, count) \
	do { if (sift_f2_stage_stats_cur != NULL) (void) pg_atomic_fetch_add_u64(&sift_f2_stage_stats_cur->field, (count)); } while (0)
#else
#define SIFT_STAGE_ADD(field, count) ((void) 0)
#endif
#define SIFT_STAGE_COUNT(field) SIFT_STAGE_ADD(field, 1)

/* Serial and parallel lifecycle. */
extern SiftF2Stage *sift_f2_stage_begin(Relation index, const SiftF2Rel *f, const SiftF2BuildRange *splits, int nparts,
										Size budget, bool parallel, bool direct_spill, Size est_stage_bytes,
										int worker_id, int nparticipants,
										dsa_area *dsa, SharedFileSet *fileset, SiftF2StageWorkerSlot *slots,
										pg_atomic_uint64 *shared_pool_used
#ifdef SIFT_TESTING
										,SiftF2StageStats *stats
#endif
);
extern void sift_f2_stage_flush_work(SiftF2Stage *st, SiftRowBuf *rb, const SiftPendDelRec *ended, int nended);

/* Record finished partition part descriptor + pending deletes (batched at leader commit). */
/*
 * The summaries of the parts (col/f2/scope/ffi.h sift_f2_scope_fuse_*) of a build: begun by the leader before its parallel mode, decided once the codecs are known (NULL: built after
 * the parts), attached by a worker, ended by each participant, the leader finishing them under the flags of the build (scopes_fused: the ones it published)
 */
struct SiftF2ScopeFuse;
/* The summaries and the stage dropped unfinished; unwind: in a PG_CATCH after sift_error_take (core/ffi.h), their files closed quietly */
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

typedef struct StageScratchSlab
{
	struct StageScratchSlab *next;
	Size		cap;
	Size		used;
	char		data[FLEXIBLE_ARRAY_MEMBER];
} StageScratchSlab;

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

extern StageSliceCursor *sift_f2_stage_cursor_open(MemoryContext merge_cx, const SiftF2StageSlice *slice,
												   const SiftPartSpec *spec, const bool *is_group_parent,
												   uint32 io_cap, const void *mem_base, BufFile *spill_file, bool owns_file,
												   StringInfo comp_scratch);
extern void sift_f2_stage_cursor_close(StageSliceCursor *cur);
extern bool sift_f2_stage_cursor_advance(StageSliceCursor *cur);

/* The two temp files the merges of a participant wider than their fan-in reduce into, pass after pass, and where each pass of a partition ends */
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

	/* Per-partition (or per-bucket if nparts > 64) spill files */
	int			nbuckets;
	BufFile   **spill_buckets;

	/* Reusable Phase 1 sort/flush scratch (eliminates per-flush allocations & permute) */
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

extern void sift_stage_spill_bucket_name(char *buf, Size len, int bucket_id, int worker_id);
extern void sift_f2_stage_claim_order(const SiftF2Stage *st, uint32 *order, uint32 *rem);

typedef struct StageSliceIter
{
	int			part;
	int			worker;
	StageHead	head;
	BufFile    *file;
	SiftF2StageSlice slice;
} StageSliceIter;

extern const SiftF2StageSlice *sift_stage_next(const SiftF2Stage *st, StageSliceIter *it);
extern int	sift_f2_stage_merge_fanin(const SiftF2Stage *st, const SiftF2StageSlice *slices, int k, bool any_spilled);
extern int	sift_f2_stage_own_fds(Size budget, int k);
extern int	sift_f2_stage_reduce(SiftF2Stage *st, MemoryContext merge_cx, SiftF2StageSlice *slices, int k, int fanin, const bool *is_group_parent,
								 StageReduce *rd);

typedef struct SiftPartStreamWriter SiftPartStreamWriter;

extern void sift_part_stream_push_cursor_row(SiftPartStreamWriter *w, StageSliceCursor *cur);
extern void sift_part_stream_abort(SiftPartStreamWriter *w);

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

#include "col/f2/lookup/ffi.h"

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

	/* Streaming extent writer */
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

	/* Per-granule metadata */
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

	/* Preagg, col_stats, key_marks, skip, point_dir, kll */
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

	/* Skip streaming */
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

	/* Point dir streaming */
	bool		want_point;
	bool		point_inited;
	PointStreamCol pt_cols[SIFT_POINT_MAX_COLS];
	int			npt_cols;
	Size		pt_mem_used;
	Size		pt_mem_cap;

	/* KLL */
	SiftF2KllBuild *kll;
	SiftF2KllCols kll_cols;
	bool		has_kll;
	SiftUniqFilterBuild *uniq_filter;

	/* Key & time bounds */
	uint8		kmin[SIFT_BOUND_BYTES];
	uint8		kmax[SIFT_BOUND_BYTES];
	bool		has_kmin;
	int64		tmin[SIFT_MANIFEST_TIME_COLS];
	int64		tmax[SIFT_MANIFEST_TIME_COLS];
	uint32		time_flags;

	/* Pending deletes routed from stage slices */
	SiftPendDelRec *ended;
	int			nended;
	int			ended_cap;
};

#define SKIP_TAB_N				16384

/* stream_aux.c */
extern void sift_stream_skip_add(SiftPartStreamWriter *w, uint32 g, const SiftColIn *gcols, int cnt);
extern bool sift_stream_skip_finish(SiftPartStreamWriter *w, const SiftAuxBudget *aux, SiftPartBuf *out);

#endif	/* SIFT_F2_BUILD_STAGE_INT_H */
