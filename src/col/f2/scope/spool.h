#ifndef SIFT_F2_SCOPE_SPOOL_H
#define SIFT_F2_SCOPE_SPOOL_H

#include "col/f2/cube/meta.h"
#include "core/memtrack.h"

#define SIFT_PAIR_RUN_ROWS 1024

typedef struct SiftScopeSpool SiftScopeSpool;

extern SiftScopeSpool *sift_scope_spool_new(SiftMemTracker *mem);
extern void sift_scope_spool_index(SiftScopeSpool *s, SiftScopeSpool *keys);
extern void sift_scope_spool_put(SiftScopeSpool *s, int64 a, int64 b);
/* Has the array left for the sort: its rows are read with sift_scope_spool_next only */
extern bool sift_scope_spool_spilled(const SiftScopeSpool *s);
/* The array of a spool that has not spilled (not sorted): its rows and their number */
extern SiftScopeMemberKey *sift_scope_spool_rows(SiftScopeSpool *s, uint32 *n);
/* Sorts the rows, and starts the reads at the first; sift_scope_spool_rewind starts them again */
extern void sift_scope_spool_sort(SiftScopeSpool *s);
extern void sift_scope_spool_rewind(SiftScopeSpool *s);
extern bool sift_scope_spool_next(SiftScopeSpool *s, int64 *a, int64 *b);
extern void sift_scope_spool_free(SiftScopeSpool *s);

#endif							/* SIFT_F2_SCOPE_SPOOL_H */
