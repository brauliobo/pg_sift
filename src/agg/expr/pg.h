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

/* length(text) of len bytes at p: the characters of a UTF-8 string, the bytes in a single-byte encoding */

/* The view of len bytes at p (the bytes of a short string are in the view, a long one is a pointer) */
extern SiftStrView sift_vx_strview(const uint8 *p, uint32 len);

/* The period of the unit of extract: the minutes of an hour, else the hours of a day */

/* extract(minute or hour FROM ts) of a timestamp: its unit of unit_us microseconds from the floor; false for an infinite timestamp */

/* The first key of a statement with elided keys is in the range where none of them overflows */

/* The vector a derived key or argument is, for the rows of bs: out is the room the vector's data and validity are in */
typedef struct SiftVxOut
{
	SiftVec		vec;
	void	   *data;
	uint64		valid[SIFT_VEC_WORDS];
	uint64		nan[SIFT_VEC_WORDS];	/* a numeric's NaN rows (vec.nan points here when there are any) */
} SiftVxOut;

extern void sift_vx_out_init(SiftVxOut *o, MemoryContext cx);
/* src is the vector of d->src, cond[i] that of d->cond[i] */
extern void sift_vx_derive(const SiftAggDerive *d, const SiftVec *src, SiftVec *const *cond, const SiftBatchSel *bs, SiftVxOut *out);

/* Returns false when any valid active row in key lies outside [lo, hi] */
extern bool sift_vx_affine_check_range(const SiftVec *key, const SiftBatchSel *bs, int64 lo, int64 hi);

/* The first key (of the keys left after an affine collapse) of every active row is in [aff_lo, aff_hi] of the spec: else one of the keys that were elided overflows, and raises as PostgreSQL does */
static inline void
sift_vx_affine_check(const SiftAggSpec *spec, const SiftVec *key, const SiftBatchSel *bs)
{
	if (!sift_vx_affine_check_range(key, bs, spec->aff_lo, spec->aff_hi))
		ereport(ERROR, (errcode(ERRCODE_NUMERIC_VALUE_OUT_OF_RANGE),
						errmsg(spec->aff_type == INT8OID ? "bigint out of range" : "integer out of range")));
}

#define SIFT_VN_MAX_FACTORS	3

/* The derivation d carries the NaN of its columns to its vector: the scan does not refuse it */
static inline bool
sift_vn_carries_nan(const SiftAggDerive *d)
{
	return d->kind == SVD_NUM_EXPR;
}

/* The derivation a is the first factors of the derivation b: b is a's vector times the others */
extern bool sift_vn_prefix_of(const SiftAggDerive *a, const SiftAggDerive *b);

/*
 * CASE WHEN cond THEN val [ELSE 0 | NULL] END as the argument of sum() or count() is the aggregate with FILTER (WHERE cond) over val: sum(CASE WHEN c THEN x ELSE NULL END) is sum(x) FILTER (WHERE c), the
 * same for count; with ELSE 0, sum(..) is sum(x) FILTER (WHERE c) except that it is 0, not NULL, for a group that has rows and none of them passes c (and NULL for no rows at all): the rewrite is
 * CASE WHEN count(*) = 0 THEN NULL ELSE coalesce(sum(x) FILTER (WHERE c), 0) END. The same tree gives the same copy, so that the plan can make it again (sift_agg_collapse_offset_sums).
 */

/* The expression of the statement as the planner and the plan of Sift Aggregate read it: when rewrite is true, CASE as FILTER, null-measure rewrites, and offset sums collapsed; when false, as written */
extern Node *sift_vn_rewrite_aggs_opts(Node *expr, bool rewrite);
/* the entries of a plan's tlist, and the expressions of a path's target, rewritten so but for the sorted ones (the expressions of their pathkeys) */
extern List *sift_vn_rewrite_tlist_opts(List *tlist, bool rewrite);

static inline Node *sift_vn_rewrite_aggs(Node *expr) { return sift_vn_rewrite_aggs_opts(expr, true); }
static inline List *sift_vn_rewrite_tlist(List *tlist) { return sift_vn_rewrite_tlist_opts(tlist, true); }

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

/* An input of the expression: the PostgreSQL type of its column and, for a numeric the scan holds as scaled integers, the digits after the point */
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

/* a key or argument computed from columns (SiftAggDerive): its vector for the batch */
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

/*
 * The expression can run over the native vectors: no volatile function, no set-returning function, no aggregate or window, and only the Vars of the inputs. A sub-plan or an executor parameter it holds
 * is one the scan may start when a row first needs it (lut_subplan_ok, initplan_ok of agg/engine.h), and only when root is given: the scan of a node that prepares them (sift_agg_exec_begin).
 * So is an external parameter, which the spec of the node has the value of (sift_agg_spec_unpack)
 */
extern bool sift_agg_pgexpr_plan_ok(PlannerInfo *root, const Expr *e);

/* The expression starts a sub-plan or reads an executor parameter: only the node that runs the scan can evaluate it */
extern bool sift_agg_pgexpr_exec(const Node *e);

/* The expression over the inputs in[0 .. nin - 1], in cx (the state lives as long as cx). With a node (ps), it is that node's own: its sub-plans are the node's, and cx has to live as long as the node */
extern SiftAggPgExpr *sift_agg_pgexpr_open(MemoryContext cx, PlanState *ps, Expr *e, int nin, const SiftAggPgIn *in);
extern void sift_agg_pgexpr_reset_cache(SiftAggPgExpr *x);

/* vals[r] and isnull[r] of every active row of bs (of the first row of its run for an expression of a calendar step); in[i] is the vector of input i. The Datums are valid until the next call */
extern void sift_agg_pgexpr_eval(SiftAggPgExpr *x, const SiftVec *const *in, const SiftBatchSel *bs);
extern void sift_agg_pgexpr_eval_one(SiftAggPgExpr *x, const SiftVec *const *in, uint16 r);

/* The same, as the vector of the expression's result: native when its type has a native vector, else a SVEC_DATUM */
extern void sift_agg_pgexpr_derive(SiftAggPgExpr *x, const SiftVec *const *in, const SiftBatchSel *bs, SiftVxOut *out);

/* The evaluator of the derivation d of a spec: col gives the vector of each column it reads (the scan decodes them), put in in[0 ..] */
extern SiftAggPgExpr *sift_agg_pgexpr_bind(MemoryContext cx, const SiftAggSpec *s, const SiftAggDerive *d, SiftAggBqCol col, void *arg, const SiftVec **in);

typedef struct SiftAggPgItem
{
	Expr	   *expr;
	Oid			restype;
	int			nin;
	SiftAggCol	col[SIFT_AGG_MAX_COLS];
} SiftAggPgItem;

/* The evaluator of derivation d of item it whose inputs are pin: the one the node prepared when the expression needs the executor, else one of its own in cx */
extern SiftAggPgExpr *sift_agg_pgexpr_of(MemoryContext cx, const SiftAggSpec *s, const SiftAggDerive *d, const SiftAggPgItem *it, const SiftAggPgIn *pin);

/* The derivation d reads no column of the scan: nothing to decode for it */
extern bool sift_agg_pgexpr_sourceless(const SiftAggSpec *s, const SiftAggDerive *d);
/* The item of the derivation d (SVD_PG_EXPR) of a spec, or the at-th of its items, and the type of the vector its result is in */
extern void sift_agg_pgexpr_item(const SiftAggSpec *s, const SiftAggDerive *d, SiftAggPgItem *out);
/* The type of the vector a derivation d of the spec gives, for those whose vector has one type for the whole scan (SVD_NUM_EXPR's is a NUM64 or a NUM128 by the batch, SVD_ARITH's an unnest's) */
extern SiftVecType sift_agg_derive_vec_type(const SiftAggSpec *s, const SiftAggDerive *d);
extern void sift_agg_pgexpr_item_at(const SiftAggSpec *s, int at, SiftAggPgItem *out);

/* The Vars of e of the range table entries relid and elem_relid (0: none), each once in the order met: their attnos and types; false when there are more than SIFT_AGG_MAX_COLS or e names a column of another range table entry */
extern bool sift_agg_pgexpr_vars(const Expr *e, Index relid, Index elem_relid, List **vars);
/* A copy of e whose Vars of relid and elem_relid are the Vars of SIFT_AGG_PGX_RELID numbered by their place in vars (as sift_agg_pgexpr_vars found them) */
extern Expr *sift_agg_pgexpr_renumber(const Expr *e, Index relid, Index elem_relid, const List *vars);

#include "nodes/primnodes.h"
#include "utils/memutils.h"

#include "agg/vexpr/vexpr.h"
#include "col/like/simd.h"

#pragma GCC visibility push(hidden)

extern void vx_ext_num_arith(MemoryContext bcx, SiftVec *d, uint64 *buf, const SiftVec *a, const SiftVec *b, SiftVecOpCode code, const uint64 *chk, uint16 n, Fail *f);
extern void vx_ext_cast_to_datum(MemoryContext bcx, SiftVec *d, const SiftVec *a, SiftVecType from, int scale_from, const uint64 *chk, uint16 n);
extern void vx_ext_cmp_str(const SiftVec *a, const SiftVec *b, const SiftStrView *bc, bool bk, SiftCmpOp cmp, Oid collid, const uint64 *act, uint16 n, uint64 *true_out);
extern void vx_ext_cmp_numeric(const SiftVec *a, const SiftVec *b, SiftCmpOp cmp, const uint64 *act, uint16 n, uint64 *true_out);
extern void vx_ext_op_run(MemoryContext bcx, SiftVec *regs, bool *own, uint64 (*valid)[SIFT_VEC_WORDS], uint8 *bufs, uint8 *scratch, size_t reg_bytes, const SiftVecOp *op, const uint64 *act, uint16 n, uint64 *m_v, uint64 *m_k, Fail *f);

#pragma GCC visibility pop

#endif	/* SIFT_AGG_EXPR_PG_H */
