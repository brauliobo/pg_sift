/*
 * core/f1/tomb/int.h - what tomb.c, tomb_write.c and tomb_iter.c share of the tombstone log: the reset of the cache, the merge of its recent entries into the main array and the lookup of a key in one array
 */
#ifndef SIFT_CORE_TOMB_INT_H
#define SIFT_CORE_TOMB_INT_H

#include "core/damage.h"
#include "core/f1/tomb/tomb.h"

extern PairJournalPageSummaryV1 tomb_journal_make_summary(BlockNumber block, BlockNumber next, const SiftTomb *entries, uint32 n);
extern void tomb_journal_dir_init_page(Page page, bool v2);
extern void tomb_journal_dir_append(Relation rel, SiftTombLog *log, uint64 gen, BlockNumber header_blk, const PairJournalPageSummaryV1 *sum);
extern void tomb_reset(SiftTombLog *t, const SiftSegEntry *e);
extern void tomb_flatten(SiftTombLog *t);
typedef struct SiftTombPageRead
{
	BlockNumber next;
	uint32		nent;
	SiftTomb	entries[SIFT_TOMB_CAP];
} SiftTombPageRead;

extern void tomb_read_page(Relation rel, uint64 gen, BlockNumber blk, uint32 from,
						   bool published, uint64 remaining, SiftTombPageRead *read);
extern bool tomb_table_count(Relation rel, const SiftSegEntry *e, const SiftTombLog *t, uint64 *n);
/* The run of entries for key in the sorted array a: its first element and length */
extern const SiftTomb *tomb_find_run(const SiftTomb *a, uint32 na, uint64 key, uint32 *n);

/* Sets the bit of the heap offset of key in the page mask; an offset no heap page holds is damage */
static inline void
tomb_mask_offset(Relation rel, uint64 *mask, uint64 key)
{
	uint32		off = key & 0xFFFF;

	if (off == 0 || off > SIFT_MAX_OFFSET)
		SIFT_DAMAGE_DATA(rel, errmsg("relation \"%s\" has a corrupted tombstone log", RelationGetRelationName(rel)),
						 errdetail("The log names the heap offset %u of block %u.", off, (BlockNumber) (key >> 16)));
	mask[(off - 1) / 64] |= UINT64CONST(1) << ((off - 1) % 64);
}

#endif							/* SIFT_CORE_TOMB_INT_H */
