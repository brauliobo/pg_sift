/*
 * col/f2/cube/mask.h - the granules of a summary that a scan for some of its keys has to read: a bit for each granule that may hold a row of a member of the keys. Portable.
 */
#ifndef SIFT_COL_SCOPE_RMASK_H
#define SIFT_COL_SCOPE_RMASK_H

#include "core/host.h"

#include "col/f2/cube/meta.h"

typedef struct SiftScopeReadMask
{
	uint32		n;				/* the granules of the summary; a granule at n or past it is one the summary does not know: it is read */
	uint64	   *want;
	uint64		kept;			/* granules with want set */
} SiftScopeReadMask;

/* The granules of exactly keys (ascending, distinct; none when nkeys is 0) and every granule whose member zone holds one of members (ascending; src gives the zones, NULL when there are none) */
extern void sift_scope_rmask_members(const SiftScopeMeta *m, const int64 *keys, uint32 nkeys, const int64 *members, uint32 nmembers, const SiftScopeGranSource *src, SiftScopeReadMask *out);

#endif							/* SIFT_COL_SCOPE_RMASK_H */
