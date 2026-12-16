/*
 * col/f2/scope/impact.h - scope refresh key/chunk impact helpers.
 */
#ifndef SIFT_F2_SCOPE_IMPACT_H
#define SIFT_F2_SCOPE_IMPACT_H

#include "postgres.h"

#include "col/f2/scope/chunk_tree.h"

extern uint32 sift_f2s_sorted_members(int64 *v, uint32 n);
extern bool sift_f2s_chunk_has_dirty_key(const ScopeKeyRangeChunk *chunk, const int64 *part_keys,
										 const SiftScopeDirty *edits, uint32 nkeys);

#endif							/* SIFT_F2_SCOPE_IMPACT_H */
