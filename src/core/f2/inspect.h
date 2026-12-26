#ifndef SIFT_F2_INSPECT_H
#define SIFT_F2_INSPECT_H

#include "core/f2/manifest/manifest.h"

typedef struct SiftF2Counts
{
	int64		parts;
	int64		slabs;
	int			partitions;
} SiftF2Counts;

typedef bool (*SiftF2PartitionFn) (Relation rel, const SiftPartitionEntry *entry, const SiftPartTailView *tail, const SiftPartDesc *parts, int nparts, void *arg);

extern bool sift_f2_maintenance_busy(Relation rel);
extern bool sift_f2_l0_backlog_due(Relation rel);
extern bool sift_f2_quarantine_info(Relation index, int *sqlerrcode, char *reason, Size reason_len);

#endif
