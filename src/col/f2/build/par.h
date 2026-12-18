/*
 * col/f2/build/par.h - a parallel build of format major 2: the participants stage sorted slices of the key ranges and merge each range into its parts, so the parts are as full as
 * those of a serial build; the generations of the parts come from a range the leader reserved, so that a run does not lock the metapage for its own.
 */
#ifndef SIFT_F2_BUILD_PAR_H
#define SIFT_F2_BUILD_PAR_H

#include "port/atomics.h"
#include "storage/sharedfileset.h"
#include "utils/dsa.h"

#include "col/f2/build/build.h"
#include "col/f2/part/format.h"

typedef struct SiftF2BuildGens
{
	pg_atomic_uint64 next;
	uint64		end;
	uint64		first;			/* a staged build: the first part of range r takes first + r, whoever merges it, so the generations follow the key order */
} SiftF2BuildGens;

/* The participant takes the generations of its parts from gens */
extern void sift_f2_build_share(SiftF2Build *bs, SiftF2BuildGens *gens);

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

extern void sift_f2_build_use_ranges(SiftF2Build *bs, const SiftF2BuildRange *ranges, int n);
extern void sift_f2_build_use_range_out(SiftF2Build *bs, SiftF2BuildRangeOut *out);
extern void sift_f2_build_refresh_budget(SiftF2Build *bs, int nparticipants);
extern void sift_f2_build_stage_begin(SiftF2Build *bs, bool parallel, bool direct_spill, Size est_stage_bytes,
									  int worker_id, int nparticipants,
									  dsa_area *dsa, SharedFileSet *fileset, struct SiftF2StageWorkerSlot *slots,
									  pg_atomic_uint64 *shared_pool_used
#ifdef SIFT_TESTING
									  ,struct SiftF2StageStats *stats
#endif
);
extern struct SiftP1WorkerSummary *sift_f2_build_stage_p1_summary(const SiftF2Build *bs);
extern void sift_f2_build_stage_set_shared_codecs(SiftF2Build *bs, struct SiftBuildSharedCodecs *sc);
extern void sift_f2_build_stage_plan_claims(const SiftF2Build *bs, struct SiftF2StageClaims *claims);
extern void sift_f2_build_stage_merge(SiftF2Build *bs, struct SiftF2StageClaims *claims);
extern void sift_f2_build_stage_end(SiftF2Build *bs);

extern bool sift_f2_build_tiny(const SiftF2Build *bs);
extern void sift_f2_build_note_tiny(SiftF2Build *bs, bool tiny);

#ifdef SIFT_TESTING
extern int	sift_f2_build_parts_written(const SiftF2Build *bs);
extern void sift_f2_build_stats_reset(void);
extern void sift_f2_build_stats_monotonic(void);
extern void sift_f2_build_set_stats(const struct SiftF2StageStats *stage, int32 partitions, int32 parts_written, int32 workers_launched);
#endif

#endif							/* SIFT_F2_BUILD_PAR_H */
