/*
 * col/f2/cube/native_v3.h - Format 2.3 native partition-local ScopeRootV3
 * (SEC_SCOPE_PART_DIR 0x041C, SEC_SCOPE_PART_CUBES 0x041D,
 *  SEC_SCOPE_KEY_PART_ROUTE 0x0422).
 */
#ifndef SIFT_COL_CUBE_NATIVE_V3_H
#define SIFT_COL_CUBE_NATIVE_V3_H

#include "col/f2/cube/int.h"
#include "col/f2/cube/part_contrib.h"

/* Key-to-partition route lookup and on-demand partition cube readers */
static inline bool
sift_v3_key_is_part_local(const SiftScopeMeta *m, uint32 key_ord)
{
	return sift_scope_is_native_v3(m) && key_ord < m->hdr.nkeys &&
		(sift_scope_root_at(m, key_ord, &(SiftScopeL2Root) {0})->flags & SIFT_L2_PART_LOCAL) != 0;
}

#endif							/* SIFT_COL_CUBE_NATIVE_V3_H */
