#ifndef SIFT_F2_SCOPE_SPOOL_H
#define SIFT_F2_SCOPE_SPOOL_H

#include "col/f2/cube/meta.h"
#include "core/memtrack.h"

/* Initial/fallback run size; spools grow up to their SiftMemTracker budget before spilling. */
#define SIFT_PAIR_RUN_ROWS (32 * 1024 / sizeof(SiftScopeMemberKey))
#define SIFT_PAIR_INIT_ROWS (4 * 1024 / sizeof(SiftScopeMemberKey))

typedef struct SiftScopeSpool SiftScopeSpool;

typedef enum SiftScopeRun
{
	SIFT_RUN_READ,
	SIFT_RUN_READ_INDEXED,
	SIFT_RUN_BUILD,
	SIFT_RUN_INDEXED
} SiftScopeRun;

extern SiftScopeSpool *sift_scope_spool_new(SiftMemTracker *mem, SiftScopeRun kind);
extern void sift_scope_spool_put(SiftScopeSpool *s, int64 a, int64 b);
/* Has the array left for the sort: its rows are read with sift_scope_spool_next only */
extern bool sift_scope_spool_spilled(const SiftScopeSpool *s);
/* The array of a spool that has not spilled (not sorted): its rows and their number */
extern SiftScopeMemberKey *sift_scope_spool_rows(SiftScopeSpool *s, uint32 *n);
/* Returns the borrowed key stream of an indexed spill, otherwise NULL. */
extern SiftScopeSpool *sift_scope_spool_sort(SiftScopeSpool *s);
extern void sift_scope_spool_seek(SiftScopeSpool *s, uint64 row);
extern bool sift_scope_spool_next(SiftScopeSpool *s, int64 *a, int64 *b);
extern void sift_scope_spool_free(SiftScopeSpool *s);

#endif							/* SIFT_F2_SCOPE_SPOOL_H */
