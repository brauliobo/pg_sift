/*
 * host_pg/agg_plan_leaf.h - Shared thin PG leaf protocol (`S1Io`) for Slice 1
 * Rust-driven planner/executor subsystems (`star`, `hybrid`, `qual`, `expr`, `filter`, `gen`).
 */
#ifndef SIFT_HOST_PG_AGG_PLAN_LEAF_H
#define SIFT_HOST_PG_AGG_PLAN_LEAF_H

#include "host_pg/ffi_pg.h"

typedef struct S1Io
{
	uint64		a[6];
	int64		i[4];
	double		f[4];
	uint64		out[4];
} S1Io;

extern SiftStatus sift_rs_s1_expr(uint32 entry, S1Io *io, SiftErrBuf *err);
extern SiftStatus sift_rs_s1_gen(uint32 entry, S1Io *io, SiftErrBuf *err);
extern SiftStatus sift_rs_s1_qual(uint32 entry, S1Io *io, SiftErrBuf *err);
extern SiftStatus sift_rs_s1_qual_jsonb(uint32 entry, S1Io *io, SiftErrBuf *err);
extern SiftStatus sift_rs_s1_star_leaves(uint32 entry, S1Io *io, SiftErrBuf *err);
extern SiftStatus sift_rs_s1_star_plan(uint32 entry, S1Io *io, SiftErrBuf *err);
extern SiftStatus sift_rs_s1_hybrid_plan(uint32 entry, S1Io *io, SiftErrBuf *err);
extern SiftStatus sift_rs_s1_hybrid_store(uint32 entry, S1Io *io, SiftErrBuf *err);
extern SiftStatus sift_rs_s1_hybrid_exec(uint32 entry, S1Io *io, SiftErrBuf *err);

static inline SiftStatus
sift_rs_s1_dispatch(uint32 entry, S1Io *io, SiftErrBuf *err)
{
	if (entry <= 59)
		return sift_rs_s1_expr(entry, io, err);
	if (entry <= 89)
		return sift_rs_s1_gen(entry, io, err);
	if (entry <= 119)
		return sift_rs_s1_qual(entry, io, err);
	if (entry <= 149)
		return sift_rs_s1_qual_jsonb(entry, io, err);
	if (entry <= 154)
		return sift_rs_s1_star_leaves(entry, io, err);
	if (entry <= 179)
		return sift_rs_s1_star_plan(entry, io, err);
	if (entry <= 229)
		return sift_rs_s1_hybrid_plan(entry, io, err);
	if (entry <= 249)
		return sift_rs_s1_hybrid_store(entry, io, err);
	return sift_rs_s1_hybrid_exec(entry, io, err);
}

extern SiftStatus sift_s1_ast_leaf(uint32 op, S1Io *io, SiftErrBuf *err);
extern SiftStatus sift_s1_exec_leaf(uint32 op, S1Io *io, SiftErrBuf *err);
extern void sift_s1_hyb_plan_leaf(S1Io *io);
extern void sift_s1_hyb_exec_leaf(uint32 op, S1Io *io);

typedef union S1F64
{
	double		f;
	uint64		u;
} S1F64;

static inline uint64 s1_f64_u64(double d) { return ((S1F64) {.f = d}).u; }
static inline double s1_u64_f64(uint64 b) { return ((S1F64) {.u = b}).f; }

#define S1_U(p) ((uint64) (uintptr_t) (p))
#define S1_P(T, v) ((T) (uintptr_t) (v))
#define S1_V(...) ((__VA_ARGS__), 0ULL)

static inline uint64
s1_call(uint32 entry, uint64 a0, uint64 a1, uint64 a2, uint64 a3, uint64 a4, uint64 a5)
{
	S1Io		io = {.a = {a0, a1, a2, a3, a4, a5}};

	SIFT_RS_CALL(NULL, sift_rs_s1_dispatch(entry, &io, &_sift_eb));
	return io.out[0];
}

static inline uint64
s1_call_i(uint32 entry, uint64 a0, uint64 a1, uint64 a2, uint64 a3, int64 i0, int64 i1)
{
	S1Io		io = {.a = {a0, a1, a2, a3}, .i = {i0, i1}};

	SIFT_RS_CALL(NULL, sift_rs_s1_dispatch(entry, &io, &_sift_eb));
	return io.out[0];
}

static inline uint64
s1_call_6i(uint32 entry, uint64 a0, uint64 a1, uint64 a2, uint64 a3, uint64 a4, uint64 a5, int64 i0, int64 i1)
{
	S1Io		io = {.a = {a0, a1, a2, a3, a4, a5}, .i = {i0, i1}};

	SIFT_RS_CALL(NULL, sift_rs_s1_dispatch(entry, &io, &_sift_eb));
	return io.out[0];
}

#endif							/* SIFT_HOST_PG_AGG_PLAN_LEAF_H */
