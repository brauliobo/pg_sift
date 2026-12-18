/*
 * col/f2/journal_int.h - the page access of the key journal shared by col/f2/journal.c and col/f2/journal_trim.c.
 */
#ifndef SIFT_F2_JOURNAL_INT_H
#define SIFT_F2_JOURNAL_INT_H

#include "col/f2/journal_slot.h"

extern Buffer sift_f2_journal_lock_page(Relation index, BlockNumber blk, int lockmode);
extern BlockNumber sift_f2_journal_anchor(Relation index);
extern bool sift_f2_journal_read_header(Relation index, SiftKeyJrnlHeader *out);
extern SiftKeyJrnlPage *sift_f2_journal_read_slot(Relation index, const SiftKeyJrnlHeader *h, int slot);

#endif
