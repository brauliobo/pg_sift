/*
 * host_pg/agg_plan_pg.h - Shared flat SIFT_HOST_TRY-guarded PG leaf protocol
 * (`SiftApArgs`, `sift_ap_query`, `sift_ap_op`) for the unified planner &
 * plan-bridge host modules (`agg_plan_pg_{a,b,c,d,e}.c`).
 */
#ifndef SIFT_HOST_PG_AGG_PLAN_PG_H
#define SIFT_HOST_PG_AGG_PLAN_PG_H

#include "host_pg/ffi_pg.h"

#ifndef SIFT_U64_PTR
#define SIFT_U64_PTR(p) ((uint64) (uintptr_t) (p))
#endif

typedef struct SiftApArgs
{
	void	   *p[8];
	uint64		u[8];
	int64		i[4];
	double		d[6];
} SiftApArgs;

static inline uint64
ap_f64_u64(double v)
{
	uint64		u = 0;

	memcpy(&u, &v, sizeof(u));
	return u;
}

static inline double
ap_u64_f64(uint64 u)
{
	double		v = 0.0;

	memcpy(&v, &u, sizeof(v));
	return v;
}

typedef struct S1Io
{
	uint64		a[6];
	int64		i[4];
	double		f[4];
	uint64		out[4];
} S1Io;

extern SiftStatus sift_rs_s1_call(uint32 entry, S1Io *io, SiftErrBuf *err);
extern uint64 sift_ap_query(uint32 op, SiftApArgs *a);
extern SiftStatus sift_ap_op(uint32 op, SiftApArgs *a, SiftErrBuf *err);

/* Sub-dispatchers invoked inside sift_ap_op()'s single SIFT_HOST_TRY block */
extern void sift_ap_b_op(uint32 op, SiftApArgs *a);
extern void sift_ap_c_op(uint32 op, SiftApArgs *a);
extern void sift_ap_d_op(uint32 op, SiftApArgs *a);
extern void sift_ap_e_op(uint32 op, SiftApArgs *a);
extern uint64 sift_ap_try_fn_ext(uint32 sig, void *fn, const uint64 *a, uint64 *out);
extern uint64 sift_ap_try_fn_e(uint32 sig, void *fn, const uint64 *a, uint64 *out);

/* Shared S1 & PlanBridge callback/method accessors */
extern void *sift_ap_s1_cb(uint32 idx);
extern bool sift_ap_semi_planning(void);
extern void sift_ap_s1_call(uint32 entry, S1Io *io);
extern void *sift_ap_pb_cb(uint32 idx);
extern SiftStatus sift_rs_pb_call(uint32 op, SiftApArgs *a, SiftErrBuf *err);
extern SiftStatus sift_rs_pb_cb(uint32 cb, SiftApArgs *a, SiftErrBuf *err);

#endif							/* SIFT_HOST_PG_AGG_PLAN_PG_H */
