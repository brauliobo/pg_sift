/*
 * agg/vexpr/ext.h - PG-only extensions for vectorized TEXT, JSONB ->>, LIKE/ILIKE, regex, and unconstrained NUMERIC ops (ext_exec.c, ext_node.c).
 */
#ifndef SIFT_AGG_VEXPR_EXT_H
#define SIFT_AGG_VEXPR_EXT_H

#include "postgres.h"
#include "nodes/primnodes.h"
#include "utils/memutils.h"

#include "agg/vexpr/vexpr.h"
#include "agg/vexpr/kern.h"
#include "col/like/simd.h"

#pragma GCC visibility push(hidden)

typedef struct SiftVexprPat
{
	Oid			collid;
	int			cflags;			/* REG_ADVANCED [| REG_ICASE] when regex */
	bool		is_regex;
	bool		icase;
	bool		ascii_fast;		/* LIKE/ILIKE pure ASCII literal under ASCII-lowering collation */
	bool		c_ctype;
	SiftLikeShape shape;
	SiftLikeNeedle nd;
	uint8	   *lit;			/* lowercased literal for LIKE/ILIKE */
	uint32		litlen;
	text	   *pat_text;		/* original PG text pattern (regex or LIKE fallback) */
} SiftVexprPat;

typedef struct SiftVexprAstCtx
{
	MemoryContext cxt;
	MemoryContext keep;
	void	   *comp;
	SiftVexprNode *(*conv_fn) (void *comp, const Node *e);
} SiftVexprAstCtx;

/* Compile-time helpers (ext_node.c) */
extern const SiftStrView *vx_ext_str_const(MemoryContext keep, Datum val);
extern const SiftStrView *vx_ext_str_const_cstr(MemoryContext keep, const char *s);
extern SiftVexprNode *vx_ext_op_node(SiftVexprAstCtx *ac, const OpExpr *op, const char *name);
extern SiftVexprNode *vx_ext_func_node(SiftVexprAstCtx *ac, const FuncExpr *f, const char *name);

/*
 * The source of an operation that writes elements of to_size into dst, which may be the buffer of its source of elements of from_size (a register computed in place):
 * a wider element would overwrite the rows after it before they are read, so the n source elements are read from a copy in scratch (one register's bytes)
 */
static inline const void *
vx_source_of(void *scratch, const void *src, const void *dst, uint16 n, size_t from_size, size_t to_size)
{
	if (src != dst || to_size <= from_size)
		return src;
	memcpy(scratch, src, (size_t) n * from_size);
	return scratch;
}

/* Runtime helpers (ext_exec.c) */
extern Datum vx_ext_numeric_from_i128(SiftI128 v, int scale);
extern void vx_ext_load_str_col(SiftVec *d, const SiftVec *src, uint16 n);
extern void vx_ext_load_str_const(SiftVec *d, const SiftStrView *sv, uint16 n);
extern void vx_ext_arith_i16(int32 *o, const int32 *x, const int32 *y, int32 c, bool bk, SiftVecOpCode code, const uint64 *chk, uint16 n, Fail *f);
extern void vx_ext_arith_f32(double *o, const double *x, const double *y, double c, bool bk, SiftVecOpCode code, const uint64 *chk, uint16 n, Fail *f);
extern void vx_ext_num_arith(MemoryContext bcx, SiftVec *d, uint64 *buf, const SiftVec *a, const SiftVec *b, SiftVecOpCode code, const uint64 *chk, uint16 n, Fail *f);
extern void vx_ext_drop_dead(SiftVec *d, uint64 *buf, const Fail *f, uint16 n);
extern void vx_ext_cast_to_datum(MemoryContext bcx, SiftVec *d, const SiftVec *a, SiftVecType from, int scale_from, const uint64 *chk, uint16 n);
extern void vx_ext_cmp_str(const SiftVec *a, const SiftVec *b, const SiftStrView *bc, bool bk, SiftCmpOp cmp, Oid collid, const uint64 *act, uint16 n, uint64 *true_out);
extern void vx_ext_cmp_numeric(const SiftVec *a, const SiftVec *b, SiftCmpOp cmp, const uint64 *act, uint16 n, uint64 *true_out);
extern void vx_ext_op_run(MemoryContext bcx, SiftVec *regs, bool *own, uint64 (*valid)[SIFT_VEC_WORDS], uint8 *bufs, uint8 *scratch, size_t reg_bytes, const SiftVecOp *op, const uint64 *act, uint16 n, uint64 *m_v, uint64 *m_k, Fail *f);
extern bool vx_ext_unit_of(const char *s, int *unit);
extern bool vx_ext_field_of(const char *s, int *field);
extern void vx_ext_str_unary(MemoryContext bcx, SiftVec *d, const SiftVec *a, bool upper, Oid collid, const uint64 *chk, uint16 n, Fail *f);
extern void vx_ext_str_substr(SiftVec *d, const SiftVec *a, const SiftVec *start, const SiftVec *cnt, bool has_cnt, const uint64 *chk, uint16 n, Fail *f);
extern void vx_ext_str_concat(MemoryContext bcx, SiftVec *d, const SiftVec *a, const SiftVec *b, bool strict, const uint64 *act, uint16 n, Fail *f);
extern void vx_ext_jsonb_text(MemoryContext bcx, SiftVec *d, const SiftVec *doc, const SiftVec *key, const uint64 *act, uint16 n, Fail *f);
extern void vx_ext_str_match(MemoryContext bcx, const SiftVec *a, const SiftVexprPat *pat, uint16 flags, const uint64 *act, uint16 n, uint64 *true_out, uint64 *known_out, Fail *f);

/* Shared collation check for UTF-8 ASCII casefold */
extern bool vx_ext_collation_ascii_lower(Oid collid);

#pragma GCC visibility pop

#endif							/* SIFT_AGG_VEXPR_EXT_H */
