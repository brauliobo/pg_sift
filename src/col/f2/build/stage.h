/*
 * col/f2/build/stage.h - shred-first compressed in-RAM granule staging (spill-only-on-overflow)
 * and per-partition k-way merge for Format 2 builds.
 */
#ifndef SIFT_F2_BUILD_STAGE_H
#define SIFT_F2_BUILD_STAGE_H

#include "lib/stringinfo.h"
#include "port/atomics.h"
#include "storage/buffile.h"
#include "storage/sharedfileset.h"
#include "utils/dsa.h"

#include "col/f2/build/par.h"
#include "col/f2/del/pend.h"
#include "col/f2/f2.h"

#define SIFT_STAGE_CHUNK_ROWS			512
#define SIFT_STAGE_CHUNK_TARGET_RAW		(16 * 1024)

/* Per-participant descriptor array published in DSM for Phase 2 parallel merge. */
typedef struct SiftF2StageWorkerSlot
{
	dsa_pointer slices_dp;
	uint32		nslices;
	bool		spilled;
} SiftF2StageWorkerSlot;

typedef struct SiftF2StageSlice
{
	uint32		part_idx;		/* 0 .. nparts - 1 */
	uint32		worker_id;		/* 0 .. nparticipants - 1 */
	uint32		nrows;
	uint32		ndels;
	uint32		raw_len;
	uint32		comp_len;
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

#ifdef SIFT_TESTING
typedef struct SiftF2StageStats
{
	pg_atomic_uint64 cur_bytes;
	pg_atomic_uint64 peak_bytes;
	pg_atomic_uint64 temp_bytes;
	pg_atomic_uint64 temp_files;
	pg_atomic_uint64 spilled_slices;
} SiftF2StageStats;
#endif

/* Sizing helpers shared by Phase 0 sampling and Phase 1 pool setup. */
extern Size sift_f2_stage_work_cap(Size budget);
extern Size sift_f2_stage_pool_cap(Size budget);

/* Measure compressed bytes of a sorted SiftRowBuf using the exact Phase 1 slice codec. */
extern Size sift_f2_stage_measure_slice(const SiftRowBuf *rb, const SiftPartSpec *spec);

/* Encode rows [lo, hi) of a sorted SiftRowBuf (plus sorted row-relative dels) into out. */
extern void sift_f2_stage_encode_slice(const SiftRowBuf *rb, int lo, int hi, const SiftPartSpec *spec,
									   const SiftF2StageDel *dels, int ndels, StringInfo out);

/* Serial and parallel lifecycle. */
extern SiftF2Stage *sift_f2_stage_begin(const SiftF2Rel *f, const SiftF2BuildRange *splits, int nparts,
										Size budget, bool parallel, int worker_id, int nparticipants,
										dsa_area *dsa, SharedFileSet *fileset, SiftF2StageWorkerSlot *slots,
										pg_atomic_uint64 *shared_pool_used
#ifdef SIFT_TESTING
										,SiftF2StageStats *stats
#endif
);
extern bool sift_f2_stage_work_full(const SiftF2Stage *st, const SiftRowBuf *rb);
extern void sift_f2_stage_flush_work(SiftF2Stage *st, SiftRowBuf *rb, const SiftPendDelRec *ended, int nended);
extern void sift_f2_stage_scan_done(SiftF2Stage *st);
extern void sift_f2_stage_merge_serial(SiftF2Stage *st, SiftF2Build *bs);
extern void sift_f2_stage_merge_parallel(SiftF2Stage *st, SiftF2Build *bs, pg_atomic_uint32 *next_part);
extern void sift_f2_stage_end(SiftF2Stage *st);

/* Build callbacks invoked by Phase 2 k-way merge when streaming rows into bs->rb. */
extern void sift_f2_build_begin_range(SiftF2Build *bs, int range);
extern void sift_f2_build_emit_row(SiftF2Build *bs, uint64 tid, uint32 xmin, uint32 cmin, const uint8 *key,
								   const SiftCell *cells, const SiftCell *const *elem, const SiftPendDelRec *del);
extern void sift_f2_build_finish_range(SiftF2Build *bs);

#endif							/* SIFT_F2_BUILD_STAGE_H */
