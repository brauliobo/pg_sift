#ifndef SIFT_VAC_RUNS_H
#define SIFT_VAC_RUNS_H

#include "core/f2/manifest/source.h"
#include "core/spool.h"
#include "col/f2/store/store.h"

typedef struct SiftVacItem
{
	SiftPartDesc part;
	uint64		xid;
	uint64		gen;
} SiftVacItem;

typedef struct SiftVacKey
{
	uint64		xid;
	uint64		gen;
	uint64		part_xid;
	uint64		part_gen;
	uint8		lo[SIFT_BOUND_BYTES];
} SiftVacKey;

typedef struct SiftVacRuns
{
	SiftSpoolPool *pool;
	SiftSpool  *file[2];
	SiftVacKey last;
	uint32		runs;
	bool		by_key;
	bool		hosts;
	bool		strays;
	bool		maintenance;
} SiftVacRuns;

extern void sift_vac_runs_add(SiftVacRuns *runs, SiftSourcePage *page);
extern SiftSpool *sift_vac_runs_finish(SiftVacRuns *runs);

extern bool sift_vac_needs_compaction(const SiftPartDesc *d, FullTransactionId target, double dead_scale, bool keep_dead);
extern uint64 sift_vac_part_mem(const SiftPartDesc *d);
extern bool sift_vac_settle(Relation rel, SiftF2Store *store, const SiftPartitionEntry *cand, FullTransactionId oldest,
							FullTransactionId raw, FullTransactionId target, bool aggressive, bool keep_dead, uint64 *left);
extern bool sift_vac_stage(Relation rel, SiftF2Store *store, const SiftPartitionEntry *cand, FullTransactionId oldest,
						   FullTransactionId raw_oldest, FullTransactionId target, uint64 *left, bool *plan, bool *deferred);

#endif
