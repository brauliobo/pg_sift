#ifndef SIFT_STORE_DELTA_H
#define SIFT_STORE_DELTA_H

#include "postgres.h"
#include "utils/relcache.h"
#include "utils/snapshot.h"

typedef struct SiftDeltaStats
{
	uint64		direct, parts, granules, residual, updates, ignored, deletes, inserts, peak;
	uint64		partitions, pages;
	char		reason[40];
} SiftDeltaStats;

static inline void
sift_delta_stats_merge(SiftDeltaStats *total, const SiftDeltaStats *part)
{
	total->direct += part->direct;
	total->parts += part->parts;
	total->partitions += part->partitions;
	total->pages += part->pages;
	total->granules += part->granules;
	total->residual += part->residual;
	total->updates += part->updates;
	total->ignored += part->ignored;
	total->deletes += part->deletes;
	total->inserts += part->inserts;
	total->peak = Max(total->peak, part->peak);
	if (total->reason[0] == 0 && part->reason[0])
		strlcpy(total->reason, part->reason, sizeof(total->reason));
}

typedef struct SiftDeltaWriterOps
{
	void		(*stage) (void *txn, uint64 partition, const uint8 *key, uint64 manifest_gen, const uint8 *record, uint64 anchor);
	void		(*flush) (Relation rel, void *txn, bool pressure, bool at_end);
	void		(*subxact) (void *txn, SubTransactionId sub, SubTransactionId parent, bool commit);
	void		(*finish) (void *txn);
} SiftDeltaWriterOps;

/* The baseline and the snapshot stay valid through close. Units and their changes are borrowed. */
typedef struct SiftDeltaReader
{
	Snapshot	snapshot;
	void	   *source;
	uint32		position;
} SiftDeltaReader;

typedef struct SiftDeltaOps
{
	void		(*open) (SiftDeltaReader *reader, const void *baseline);
	const void *(*next) (SiftDeltaReader *reader);
	const void *(*changes) (const void *source, uint32 unit);
	void		(*close) (SiftDeltaReader *reader);
	const SiftDeltaWriterOps *writer;
} SiftDeltaOps;

#endif
