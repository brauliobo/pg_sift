/*
 * agg/plan/host_cb.h - PG callback shapes shared by the safe Rust planner engines: the callback types,
 * the SIFT_HOST_TRY trampoline for module callbacks, and the entry calls.
 */
#ifndef SIFT_AGG_PLAN_HOST_CB_H
#define SIFT_AGG_PLAN_HOST_CB_H

#include "postgres.h"

#include "core/sift_rs_ffi.h"
#include "host_pg/ffi_pg.h"

/* tail passes (sift_cost::plan_tail) */
#define SIFT_PT_CB_PARAMS void *ctx, uint32 op, uint64 a, uint64 b, uint64 c, int d, const uint64 *in_u64, int n_u64
#define SIFT_PT_EXT_PARAMS SIFT_PT_CB_PARAMS, const int32 *in_i32, int n_i32, uint64 *out

/* AST passes (plan rewrites, CTE and join engines) */
#define SIFT_AST_CB_PARAMS void *ctx, uint32 op, uint64 a, uint64 b, int c

typedef SiftStatus (*SiftPtPgCb) (SIFT_PT_CB_PARAMS, uint64 *out, SiftErrBuf *err);
typedef SiftStatus (*SiftPtExtCb) (SIFT_PT_EXT_PARAMS, SiftErrBuf *err);

extern SiftStatus sift_pt_pg_cb(void *ctx, uint32 op, uint64 a, uint64 b, uint64 c, int d,
								const uint64 *in_u64, int n_u64, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_cte_pg_cb(SIFT_AST_CB_PARAMS, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_rs_pt_run(uint32 entry, void *ctx, SiftPtPgCb pg_cb, SiftPtExtCb ext_cb,
								 const uint64 *args, int n_args, uint64 *out, int out_cap, SiftErrBuf *err);

#define SIFT_U64(x) ((uint64) (uintptr_t) (x))

#endif
