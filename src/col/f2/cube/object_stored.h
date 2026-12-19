/*
 * col/f2/cube/object_stored.h - the cubes of a scope summary object as its nodes store them, at the width they were written with;
 * col/f2/cube/object_fit.c gives readers these cubes at the current width.
 */
#ifndef SIFT_COL_F2_CUBE_OBJECT_STORED_H
#define SIFT_COL_F2_CUBE_OBJECT_STORED_H

#include "col/f2/cube/meta.h"

extern bool sift_scope_key_cube_mask_stored(const SiftScopeMeta *m, const SiftScopeL2Root *r, int32 month, SiftScopeNeedMask need, SiftScopeCubeAcc *out);
extern bool sift_scope_node_cube_needs_stored(const SiftScopeMeta *m, const SiftScopeL1Node *n, int32 month, bool distinct, bool dim_bins, SiftScopeCubeAcc *out);
extern bool sift_scope_slice_cube_needs_stored(const SiftScopeMeta *m, uint32 slice_id, bool distinct, bool dim_bins, SiftScopeCubeAcc *out);
extern bool sift_scope_key_year_cube_mask_stored(const SiftScopeMeta *m, uint32 key_ord, int32 year, SiftScopeNeedMask need, SiftScopeCubeAcc *out);
extern bool sift_scope_key_dayrange_cube_stored(const SiftScopeMeta *m, uint32 key_ord, int32 lo_day, int32 hi_day, SiftScopeCubeAcc *out);
extern bool sift_scope_key_days_cubes_stored(const SiftScopeMeta *m, uint32 key_ord, int32 lo_day, int32 hi_day, SiftScopeCubeAcc *day, bool *has);
extern bool sift_scope_excl_cube_mask_stored(const SiftScopeMeta *m, uint32 key_ord, int32 month, SiftScopeNeedMask need, SiftScopeCubeAcc *out);
extern bool sift_scope_excl_year_cube_mask_stored(const SiftScopeMeta *m, uint32 key_ord, int32 year, SiftScopeNeedMask need, SiftScopeCubeAcc *out);
extern bool sift_scope_excl_dayrange_cube_stored(const SiftScopeMeta *m, uint32 key_ord, int32 lo_day, int32 hi_day, SiftScopeCubeAcc *out);
extern bool sift_scope_excl_days_cubes_stored(const SiftScopeMeta *m, uint32 key_ord, int32 lo_day, int32 hi_day, SiftScopeCubeAcc *day, bool *has);
extern bool sift_scope_dayblocks_range_read(const SiftScopeSection *sec, uint64 entries_off, uint32 cnt, uint32 key_ord,
											int32 lo_day, int32 hi_day, SiftScopeCubeAcc *out, bool *any_or_has, bool per_day);

#endif
