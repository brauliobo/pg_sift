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

extern void sift_scope_spool_put(SiftScopeSpool *s, int64 a, int64 b);
/* Returns the borrowed key stream of an indexed spill, otherwise NULL. */
extern SiftScopeSpool *sift_scope_spool_sort(SiftScopeSpool *s);
extern bool sift_scope_spool_next(SiftScopeSpool *s, int64 *a, int64 *b);

#endif							/* SIFT_F2_SCOPE_SPOOL_H */
