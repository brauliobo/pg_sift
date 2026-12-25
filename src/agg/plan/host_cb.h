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
#define SIFT_PT_EXT_ARGS ctx, op, a, b, c, d, in_u64, n_u64, in_i32, n_i32, out

/* AST passes (plan rewrites, CTE and join engines) */
#define SIFT_AST_CB_PARAMS void *ctx, uint32 op, uint64 a, uint64 b, int c
#define SIFT_AST_EXT_PARAMS \
	SIFT_AST_CB_PARAMS, const uint64 *in_u64, int n_u64, const int32 *in_i32, int n_i32, uint8 *io_u8, int n_u8, uint64 *out
#define SIFT_AST_EXT_ARGS ctx, op, a, b, c, in_u64, n_u64, in_i32, n_i32, io_u8, n_u8, out

typedef SiftStatus (*SiftPtPgCb) (SIFT_PT_CB_PARAMS, uint64 *out, SiftErrBuf *err);
typedef SiftStatus (*SiftPtExtCb) (SIFT_PT_EXT_PARAMS, SiftErrBuf *err);
typedef SiftStatus (*SiftAstCb) (SIFT_AST_CB_PARAMS, uint64 *out, SiftErrBuf *err);
typedef SiftStatus (*SiftAstExtCb) (SIFT_AST_EXT_PARAMS, SiftErrBuf *err);

extern SiftStatus sift_pt_pg_cb(void *ctx, uint32 op, uint64 a, uint64 b, uint64 c, int d,
								const uint64 *in_u64, int n_u64, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_cte_pg_cb(SIFT_AST_CB_PARAMS, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_plan_bridge_cb(void *ctx, uint32 op, uint64 a, uint64 b, int c,
									  const uint64 *in_u64, int n_u64, const int32 *in_i32, int n_i32,
									  uint8 *io_u8, int n_u8, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_rs_pt_run(uint32 entry, void *ctx, SiftPtPgCb pg_cb, SiftPtExtCb ext_cb,
								 const uint64 *args, int n_args, uint64 *out, int out_cap, SiftErrBuf *err);
extern SiftStatus sift_rs_plan_rewrite_run(uint32 entry, void *ctx, SiftAstCb pg_cb, SiftAstExtCb br_cb, SiftAstExtCb ext_cb,
										   const uint64 *args, int n_args, uint64 *out, int out_cap, SiftErrBuf *err);

extern SiftStatus sift_agg_join_shared_ext_cb(SIFT_AST_EXT_PARAMS, SiftErrBuf *err);
extern void sift_agg_join_run_rs(uint32 entry, void *ctx, SiftAstExtCb ext_cb, const uint64 *args, int n_args, uint64 *out, int out_cap);
extern uint64 sift_agg_join_call(uint32 entry, SiftAstExtCb ext_cb, uint64 a0, uint64 a1, uint64 a2, uint64 a3, uint64 a4);

/* The body that follows runs inside SIFT_HOST_TRY and may return early. */
#define SIFT_HOST_EXT_CB(name, params, args, ...) \
	static void name##_body(params); \
	static SiftStatus \
	name(params, SiftErrBuf *err) \
	{ \
		SiftStatus	st = SIFT_STATUS_OK; \
		__VA_ARGS__; \
		SIFT_HOST_TRY(err, st) \
		{ \
			name##_body(args); \
		} \
		SIFT_HOST_CATCH(); \
		return st; \
	} \
	static void name##_body(params)

#define SIFT_AST_OUT_PARAMS SIFT_AST_CB_PARAMS, uint64 *out
#define SIFT_AST_OUT_ARGS ctx, op, a, b, c, out
#define SIFT_AST_CB(name) SIFT_HOST_EXT_CB(name, SIFT_AST_OUT_PARAMS, SIFT_AST_OUT_ARGS, )
#define SIFT_PT_EXT_CB(name) SIFT_HOST_EXT_CB(name, SIFT_PT_EXT_PARAMS, SIFT_PT_EXT_ARGS, )
#define SIFT_AST_EXT_CB(name) SIFT_HOST_EXT_CB(name, SIFT_AST_EXT_PARAMS, SIFT_AST_EXT_ARGS, )
/* ops outside [first, last] belong to the shared join callback */
#define SIFT_JOIN_EXT_CB(name, first, last) \
	SIFT_HOST_EXT_CB(name, SIFT_AST_EXT_PARAMS, SIFT_AST_EXT_ARGS, \
					 if (op < (first) || op > (last)) return sift_agg_join_shared_ext_cb(SIFT_AST_EXT_ARGS, err))

#define SIFT_U64(x) ((uint64) (uintptr_t) (x))
#define SIFT_U64S(...) (const uint64[]) {__VA_ARGS__}, lengthof(((const uint64[]) {__VA_ARGS__}))

static inline uint64
sift_pt_run(uint32 entry, void *ctx, SiftPtExtCb ext_cb, const uint64 *args, int n_args)
{
	uint64		out[2] = {0};

	SIFT_RS_CALL(NULL, sift_rs_pt_run(entry, ctx, sift_pt_pg_cb, ext_cb, args, n_args, out, 2, &_sift_eb));
	return out[0];
}

static inline uint64
sift_plan_rewrite(uint32 entry, void *ctx, SiftAstExtCb ext_cb, const uint64 *args, int n_args)
{
	uint64		out[1] = {0};

	SIFT_RS_CALL(NULL, sift_rs_plan_rewrite_run(entry, ctx, sift_cte_pg_cb, sift_plan_bridge_cb, ext_cb, args, n_args, out, 1, &_sift_eb));
	return out[0];
}

#endif
