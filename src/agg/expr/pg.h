#ifndef SIFT_AGG_EXPR_PG_H
#define SIFT_AGG_EXPR_PG_H
#include "postgres.h"
#include "agg/engine.h"
#include "agg/vec.h"
#include "agg/plan/ffi.h"
#include "executor/executor.h"
#include "nodes/pathnodes.h"
#include "nodes/pg_list.h"
#include "agg/qual/bqual.h"
extern SiftStrView sift_vx_strview(const uint8 *p, uint32 len);
typedef struct SiftVxOut
{
	SiftVec		vec;
	void	   *data;
	uint64		valid[SIFT_VEC_WORDS];
	uint64		nan[SIFT_VEC_WORDS];	/* a numeric's NaN rows (vec.nan points here when there are any) */
} SiftVxOut;
extern void sift_vx_out_init(SiftVxOut *o, MemoryContext cx);
extern void sift_vx_derive(const SiftAggDerive *d, const SiftVec *src, SiftVec *const *cond, const SiftBatchSel *bs, SiftVxOut *out);
extern bool sift_vx_affine_check_range(const SiftVec *key, const SiftBatchSel *bs, int64 lo, int64 hi);
static inline void
sift_vx_affine_check(const SiftAggSpec *spec, const SiftVec *key, const SiftBatchSel *bs)
{
	if (!sift_vx_affine_check_range(key, bs, spec->aff_lo, spec->aff_hi))
		ereport(ERROR, (errcode(ERRCODE_NUMERIC_VALUE_OUT_OF_RANGE),
						errmsg(spec->aff_type == INT8OID ? "bigint out of range" : "integer out of range")));
}
#define SIFT_VN_MAX_FACTORS	3
extern bool sift_vn_prefix_of(const SiftAggDerive *a, const SiftAggDerive *b);
extern Node *sift_vn_rewrite_aggs_opts(Node *expr, bool rewrite);
extern List *sift_vn_rewrite_tlist_opts(List *tlist, bool rewrite);
#define SIFT_AGG_PGX_RELID		1
typedef struct SiftValSlot
{
	uint64		hash;			/* 0 means empty slot; computed hashes forced nonzero via | 1 */
	int64		ikey;			/* DATE / INT2 / INT4 / INT8 key */
	const char *sptr;			/* TEXT / VARCHAR / BPCHAR key bytes in cache_cx */
	uint32		slen;
	bool		isnull;			/* result is NULL */
	Datum		val;			/* result Datum (if !eval_byval, datumCopy'd in cache_cx) */
} SiftValSlot;
typedef struct SiftValCache
{
	MemoryContext cache_cx;		/* child AllocSet via sift_mem_allocset_create(cx, "sift expr cache") */
	SiftValSlot *slots;
	uint32		cap;			/* power of two: 64 .. 8192 */
	uint32		n_entries;
	size_t		mem_bytes;
	uint32		probes;
	uint32		hits;
	bool		is_text;
	bool		null_valid;
	bool		null_isnull;
	Datum		null_val;
	bool		frozen;			/* cap or byte budget reached: still read hits, stop inserting */
	bool		disabled;		/* <10% hit rate after 4096 probes: free on next batch & bypass */
} SiftValCache;
typedef struct SiftAggPgIn
{
	Oid			typid;
	int			scale;
} SiftAggPgIn;
typedef struct SiftCoalesceArg
{
	bool		is_const;
	bool		constisnull;
	int			in_idx;
	Datum		constval;
} SiftCoalesceArg;
typedef struct SiftCoalescePlan
{
	bool		active;
	bool		all_simple;
	int			nargs;
	SiftCoalesceArg arg[SIFT_AGG_MAX_COLS];
} SiftCoalescePlan;
typedef struct SiftAggPgExpr
{
	MemoryContext cx;
	MemoryContext result_cx;
	Oid			restype;		/* the base type of the result of a derivation (sift_agg_pgexpr_bind) */
	Oid			res_of;			/* the restype the next three were resolved for, the first time a derivation ran (the length of a type no native vector holds) */
	bool		res_native;
	int16		eval_typlen;
	bool		eval_byval;
	int16		res_typlen;
	bool		res_typbyval;
	ExprState  *state;
	ExprContext *econtext;
	TupleTableSlot *slot;
	int			nin;
	SiftAggPgIn	in[SIFT_AGG_MAX_COLS];
	SiftAggStep	step;			/* an expression of the calendar step of its one timestamp input (agg/qual/bqual.h): evaluated for the first row of each run of one step */
	SiftValCache *val_cache;	/* memoization cache for pure or hashed-subplan 1-input scalar/text expressions */
	SiftCoalescePlan coal;
	Datum		vals[SIFT_VEC_LEN];
	bool		isnull[SIFT_VEC_LEN];
} SiftAggPgExpr;
struct SiftAggDerived
{
	const SiftAggDerive *d;
	const SiftVec *src;
	SiftVec    *cond[SIFT_AGG_MAX_CASE];
	const SiftAggDerived *prefix;	/* SVD_NUM_EXPR: the derivation of the first factors of this one, whose vector it multiplies */
	SiftAggPgExpr *pg;			/* SVD_PG_EXPR: the evaluator, and the vectors of the columns it reads */
	const SiftVec *pgin[SIFT_AGG_MAX_COLS];
	SiftVxOut	out;
};
extern bool sift_agg_pgexpr_plan_ok(PlannerInfo *root, const Expr *e);
extern bool sift_agg_pgexpr_exec(const Node *e);
extern SiftAggPgExpr *sift_agg_pgexpr_open(MemoryContext cx, PlanState *ps, Expr *e, int nin, const SiftAggPgIn *in);
extern void sift_agg_pgexpr_reset_cache(SiftAggPgExpr *x);
extern void sift_agg_pgexpr_eval(SiftAggPgExpr *x, const SiftVec *const *in, const SiftBatchSel *bs);
extern void sift_agg_pgexpr_eval_one(SiftAggPgExpr *x, const SiftVec *const *in, uint16 r);
extern void sift_agg_pgexpr_derive(SiftAggPgExpr *x, const SiftVec *const *in, const SiftBatchSel *bs, SiftVxOut *out);
extern SiftAggPgExpr *sift_agg_pgexpr_bind(MemoryContext cx, const SiftAggSpec *s, const SiftAggDerive *d, SiftAggBqCol col, void *arg, const SiftVec **in);
typedef struct SiftAggPgItem
{
	Expr	   *expr;
	Oid			restype;
	int			nin;
	SiftAggCol	col[SIFT_AGG_MAX_COLS];
} SiftAggPgItem;
extern SiftAggPgExpr *sift_agg_pgexpr_of(MemoryContext cx, const SiftAggSpec *s, const SiftAggDerive *d, const SiftAggPgItem *it, const SiftAggPgIn *pin);
extern bool sift_agg_pgexpr_sourceless(const SiftAggSpec *s, const SiftAggDerive *d);
extern void sift_agg_pgexpr_item(const SiftAggSpec *s, const SiftAggDerive *d, SiftAggPgItem *out);
extern SiftVecType sift_agg_derive_vec_type(const SiftAggSpec *s, const SiftAggDerive *d);
extern void sift_agg_pgexpr_item_at(const SiftAggSpec *s, int at, SiftAggPgItem *out);
extern bool sift_agg_pgexpr_vars(const Expr *e, Index relid, Index elem_relid, List **vars);
extern Expr *sift_agg_pgexpr_renumber(const Expr *e, Index relid, Index elem_relid, const List *vars);
#include "nodes/primnodes.h"
#include "utils/memutils.h"
#include "agg/vexpr/vexpr.h"
#include "col/col.h"
#pragma GCC visibility push(hidden)
extern void vx_ext_num_arith(MemoryContext bcx, SiftVec *d, uint64 *buf, const SiftVec *a, const SiftVec *b, SiftVecOpCode code, const uint64 *chk, uint16 n, Fail *f);
extern void vx_ext_cast_to_datum(MemoryContext bcx, SiftVec *d, const SiftVec *a, SiftVecType from, int scale_from, const uint64 *chk, uint16 n);
extern void vx_ext_cmp_str(const SiftVec *a, const SiftVec *b, const SiftStrView *bc, bool bk, SiftCmpOp cmp, Oid collid, const uint64 *act, uint16 n, uint64 *true_out);
extern void vx_ext_cmp_numeric(const SiftVec *a, const SiftVec *b, SiftCmpOp cmp, const uint64 *act, uint16 n, uint64 *true_out);
extern void vx_ext_op_run(MemoryContext bcx, SiftVec *regs, bool *own, uint64 (*valid)[SIFT_VEC_WORDS], uint8 *bufs, uint8 *scratch, size_t reg_bytes, const SiftVecOp *op, const uint64 *act, uint16 n, uint64 *m_v, uint64 *m_k, Fail *f);
#pragma GCC visibility pop
#endif	/* SIFT_AGG_EXPR_PG_H */
