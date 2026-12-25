#ifndef SIFT_F2_VACUUM_PARALLEL_H
#define SIFT_F2_VACUUM_PARALLEL_H

#include "col/f2/vacuum/run.h"

#define SIFT_MAINT_WINDOW 64

typedef struct SiftMaintWindow
{
	FullTransactionId horizon;
	FullTransactionId raw, target;
	bool		aggressive, keep_dead;
	SiftCompactCut cut;
	bool		backpressure;
	int			n;
	SiftPartitionEntry entries[SIFT_MAINT_WINDOW];
	SiftMaintStep steps[SIFT_MAINT_WINDOW];
	uint64		written[SIFT_MAINT_WINDOW];
} SiftMaintWindow;

extern bool sift_maint_window(Relation rel, SiftMaintWindow *window);
extern bool sift_maint_index_window(Relation rel, SiftMaintWindow *window, const SiftPartitionEntry *entries, int remaining);
/* Serializes cross-partition commits (lineage/split page locks) across participants of a parallel maintenance lock group. */
extern bool sift_maint_par_commit_lock(void);
extern void sift_maint_par_commit_unlock(uint32 holdoff);
extern SiftMaintStep sift_compact_foreground(Relation rel, const SiftPartSpec *spec, const SiftPartitionEntry *initial,
											FullTransactionId horizon, SiftCompactCut cut, MemoryContext cx, uint64 budget,
											uint64 *written, bool all, bool l0_only, uint64 *cd_written);

#endif
