/*
 * col/f2/build/stage.h - partitioned LZ4 slice staging (spill-only-on-overflow or direct-spill)
 * and per-partition cache-resident loser-tree merge for Format 2 builds.
 */
#ifndef SIFT_F2_BUILD_STAGE_H
#define SIFT_F2_BUILD_STAGE_H

#include "lib/stringinfo.h"
#include "port/atomics.h"
#include "storage/buffile.h"
#include "storage/sharedfileset.h"
#include "utils/dsa.h"

#include "col/f2/build/p1_summary.h"
#include "col/f2/build/par.h"
#include "col/f2/del/pend.h"
#include "col/f2/f2.h"

#define SIFT_STAGE_CHUNK_ROWS			8192
#define SIFT_STAGE_CHUNK_TARGET_RAW		(256 * 1024)
#define SIFT_STAGE_CURSOR_READAHEAD		(256 * 1024)
#define SIFT_STAGE_FANIN_CAP			64
#define SIFT_STAGE_DIRECT_BUCKETS		64

/* Per-participant descriptor array published in DSM for Phase 2 parallel merge. */
typedef struct SiftF2StageWorkerSlot
{
	dsa_pointer slices_dp;
	uint32		nslices;
	uint16		nbuckets;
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

/* Sizing helpers shared by Phase 0 sampling and Phase 1 pool setup. */
extern Size sift_f2_stage_pool_cap(Size budget);
extern bool sift_f2_stage_direct_spill(double est_comp_bytes, Size pool_cap);

/* Measure compressed bytes of a sorted SiftRowBuf using the exact Phase 1 slice codec. */
extern Size sift_f2_stage_measure_slice(const SiftRowBuf *rb, const SiftPartSpec *spec);

/* Encode rows [lo, hi) of a SiftRowBuf (or indirectly via perm[lo..hi)) plus sorted dels into out; returns the bytes its chunks decode to */
extern Size sift_f2_stage_append_slice_perm(const SiftRowBuf *rb, const int *perm, int lo, int hi,
											const SiftF2StageDel *dels, int ndels, StringInfo out);
extern void sift_f2_stage_encode_slice(const SiftRowBuf *rb, int lo, int hi, const SiftPartSpec *spec,
									   const SiftF2StageDel *dels, int ndels, StringInfo out);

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
extern bool sift_f2_stage_work_full(const SiftF2Stage *st, const SiftRowBuf *rb);
extern void sift_f2_stage_flush_work(SiftF2Stage *st, SiftRowBuf *rb, const SiftPendDelRec *ended, int nended);
extern void sift_f2_stage_scan_done(SiftF2Stage *st);
extern void sift_f2_stage_set_shared_codecs(SiftF2Stage *st, SiftBuildSharedCodecs *sc);
extern dsa_area *sift_f2_stage_dsa(const SiftF2Stage *st);
extern SiftP1WorkerSummary *sift_f2_stage_p1_summary(const SiftF2Stage *st);
extern bool sift_f2_stage_check_unique(SiftF2Stage *st, SiftF2Build *bs, pg_atomic_uint32 *next);
extern void sift_f2_stage_merge_serial(SiftF2Stage *st, SiftF2Build *bs);
extern void sift_f2_stage_plan_claims(const SiftF2Stage *st, SiftF2StageClaims *claims);
extern void sift_f2_stage_merge_parallel(SiftF2Stage *st, SiftF2Build *bs, SiftF2StageClaims *claims);
extern void sift_f2_stage_end(SiftF2Stage *st);
/* sift_f2_stage_end in a PG_CATCH after sift_error_take (core/tempfile.h): the spill files are closed quietly */
extern void sift_f2_stage_abort(SiftF2Stage *st);

/* Record finished partition part descriptor + pending deletes (batched at leader commit). */
/*
 * The summaries of the parts (col/f2/scope/scope.h sift_f2_scope_fuse_*) of a build: begun by the leader before its parallel mode, decided once the codecs are known (NULL: built after
 * the parts), attached by a worker, ended by each participant, the leader finishing them under the flags of the build (scopes_fused: the ones it published)
 */
struct SiftF2ScopeFuse;
extern void sift_f2_build_fuse_begin(SiftF2Build *bs);
extern struct SiftF2ScopeFuse *sift_f2_build_fuse_decide(SiftF2Build *bs, const SiftBuildSharedCodecs *sc, int nparticipants);
extern void sift_f2_build_fuse_attach(SiftF2Build *bs, void *at, FileSet *fs, int who);
extern void sift_f2_build_fuse_end(SiftF2Build *bs, bool leader, bool concurrent);
/* The summaries and the stage dropped unfinished; unwind: in a PG_CATCH after sift_error_take (core/tempfile.h), their files closed quietly */
extern void sift_f2_build_drop(SiftF2Build *bs, bool unwind);
extern void sift_f2_build_record_parts(SiftF2Build *bs, int range, const SiftPartDesc *descs, int nparts,
									   const SiftPendDelRec *ended, int nended);
extern bool sift_f2_build_commit_ranged(SiftF2Build *bs);
extern void sift_f2_build_abort_ranged(SiftF2Build *bs);

#endif							/* SIFT_F2_BUILD_STAGE_H */
