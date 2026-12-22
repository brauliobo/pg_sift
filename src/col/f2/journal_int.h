/*
 * col/f2/journal_int.h - the page access of the key journal shared by col/f2/journal.c and col/f2/journal_trim.c.
 */
#ifndef SIFT_F2_JOURNAL_INT_H
#define SIFT_F2_JOURNAL_INT_H

#include "col/f2/journal_slot.h"

typedef struct SiftJrnlSummaryCache
{
	TransactionId max_xid;
	TransactionId max_trim;
	uint64		attrs;
} SiftJrnlSummaryCache;

extern Buffer sift_f2_journal_lock_page(Relation index, BlockNumber blk, int lockmode);
extern BlockNumber sift_f2_journal_anchor(Relation index);
extern bool sift_f2_journal_read_header(Relation index, SiftKeyJrnlHeader *out);
extern SiftKeyJrnlPage *sift_f2_journal_read_slot(Relation index, const SiftKeyJrnlHeader *h, int slot);
extern bool sift_f2_journal_shm_lookup(Relation index, uint64 lineage, SiftJrnlSummaryCache *out,
									   uint64 *seq_out, bool *can_publish);
extern void sift_f2_journal_shm_publish(Relation index, uint64 lineage, uint64 seq0,
										const SiftJrnlSummaryCache *val);
extern void sift_f2_journal_shm_invalidate(const RelFileLocator *loc);

#endif
