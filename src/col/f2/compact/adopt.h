/*
 * col/f2/compact/adopt.h - the deletes that reach the inputs of a compaction while it writes its outputs (compact.c): found in the outputs and put into their deletion vectors under the
 * locks of the commit, which a cancel interrupts, in allocations of what they hold however many deletes there are.
 */
#ifndef SIFT_COMPACT_ADOPT_H
#define SIFT_COMPACT_ADOPT_H

#include "col/f2/compact/compact.h"
#include "col/f2/compact/dead.h"
#include "col/f2/del/pend.h"

/* The deletes that reached the inputs: at most SIFT_COMPACT_ADOPT_MAX, so that their paired probes count in an int */
typedef struct SiftCompactDeletes
{
	SiftPendDelRec *recs;
	int			n;
} SiftCompactDeletes;

#define SIFT_COMPACT_ADOPT_MAX	(INT_MAX / 2)

/* del grown to hold more deletes, at their size */
extern void sift_compact_deletes_reserve(SiftCompactDeletes *del, int64 more);
extern void sift_compact_collect_settled_dead(Relation rel, uint64 part_id, const SiftPartDesc *d, uint32 ngranules, const uint16 *grows,
											  uint64 *const *settled, void (*row_tids) (void *fold, uint64 part_gen, uint32 granule_id, uint64 *tids, uint32 n),
											  void *fold, SiftCompactDeletes *del);
/*
 * The rows of input d whose deletion was unsettled (committed after horizon or still running) when the compaction read it: their addresses in the outputs and original (xmax, cmax)
 * metadata so a lossless merge can keep those versions and remap their deletion vectors without discarding anything.
 */
extern void sift_compact_collect_unsettled_dead(Relation rel, uint64 part_id, const SiftPartDesc *d, uint32 ngranules, const uint16 *grows,
												const DeadBits all, const DeadBits settled, SiftXidHorizonCache *hc,
												void (*row_tids) (void *fold, uint64 part_gen, uint32 granule_id, uint64 *tids, uint32 n),
												void *fold, SiftCompactDeletes *del);
/*
 * The rows the vector now of the input d holds dead that were not committed dead when the compaction read it (committed) and whose deleter did not abort: their addresses in the outputs
 * and their deleters
 */
extern void sift_compact_collect_meanwhile(Relation rel, uint32 part_id, const SiftPartDesc *d, const DeadBits committed, const SiftDv *now, void *fold,
										   SiftCompactDeletes *del);
extern bool sift_compact_adopt_deletes(Relation rel, uint64 part_id, const SiftCompactDeletes *del, SiftPartDesc *out, int nout);

#ifdef SIFT_TESTING
/* Whether the deletes made meanwhile are this transaction's (a normal deleter) rather than settled ones */
extern bool sift_test_compact_delete_xid;
/* The first rows of the input d, deleted through the bulk path, as a deleter that reaches the partition while a compaction writes its outputs */
extern void sift_compact_test_delete_meanwhile(Relation rel, uint64 part_id, const uint8 *key_lo, const SiftPartDesc *d, const SiftPartSpec *spec);
/* The first n rows of the input of generation gen deleted by a subtransaction that rolls back: a vector that names rows whose deleter aborted */
extern void sift_compact_test_delete_aborted(Relation rel, uint64 part_id, const uint8 *key_lo, uint64 gen, const SiftPartSpec *spec, int n);
#endif

#endif
