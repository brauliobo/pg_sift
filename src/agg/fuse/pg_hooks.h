/*
 * agg/fuse/pg_hooks.h - FFI prototypes for Round-3 Rust `r3_apc_ffi::fuse_safety`.
 */
#ifndef SIFT_AGG_FUSE_PG_HOOKS_H
#define SIFT_AGG_FUSE_PG_HOOKS_H

#include "postgres.h"

extern bool sift_rs_fuse_safe_pct_directarg(double v);
extern int	sift_rs_jsonb_col_raising_read(int jmember, int jleaf, bool jtype, bool jint, bool jsonb_cast, Oid typid, int member_read_id);

#endif
