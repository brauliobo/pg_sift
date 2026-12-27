/*
 * col/f2/cube/part_contrib.h - partition ownership lookups and per-(key, partition)
 * full-shape contribution cubes (SEC_SCOPE_PART_OWNER, SEC_SCOPE_PART_CONTRIB).
 */
#ifndef SIFT_COL_CUBE_PART_CONTRIB_H
#define SIFT_COL_CUBE_PART_CONTRIB_H

#include "col/f2/cube/int.h"
#include "core/memtrack.h"

static inline void *
sift_scope_grow_array(void *data, uint32 *cap, Size width, const char *what)
{
	const Size bytes = sift_alloc_grow(*cap * width, ((Size) *cap + 1) * width, what);

	SIFT_REGROW_IN(CurrentMemoryContext, data, bytes);
	*cap = bytes / width;
	return data;
}

static inline bool
sift_scope_is_native_v3(const SiftScopeMeta *m)
{
	return m != NULL &&
		m->hdr.version == SIFT_SCOPE_META_VER_V3 &&
		(m->hdr.flags & SIFT_SMETA_NATIVE_V3) != 0 &&
		m->part_dir.len >= sizeof(ScopeRootV3);
}

/* Whether id leaves distinct set d of the cube of month (SIFT_SCOPE_NO_MONTH: of every month) of partition part_id (0: of every partition) */
typedef struct SiftDsetGone
{
	bool		(*fn) (const void *arg, uint32 d, int64 id, int32 month, uint64 part_id);
	const void *arg;
} SiftDsetGone;

/* A level-0 slice a kept node still names, written again with the rows it keeps (entry.cube_len bytes) */
typedef struct SiftSliceSwap
{
	uint32		slice_id;
	SiftScopeL0SliceEntry entry;
	char	   *bytes;
} SiftSliceSwap;

struct SiftPartSubCtx;
/* The rows of state g into dst, of the same shape */
#ifdef SIFT_TESTING
extern bool sift_test_scope_fail_cold_contrib;
#endif

#endif							/* SIFT_COL_CUBE_PART_CONTRIB_H */
