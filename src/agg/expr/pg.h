/*
 * agg/expr/pg.h - SVD_PG_EXPR: a key or an argument of the scan that is a PostgreSQL expression over columns the scan decodes (lower(x), CASE, COALESCE, x % 7, date_trunc('month', d), substr, a SQL function,
 * any operator), evaluated by the executor's own machinery (ExecInitExpr, ExecEvalExpr) for the active rows of a batch, after the native predicates have narrowed it.
 *
 * One reusable virtual slot (TTSOpsVirtual) takes the columns of the row, one dedicated ExprContext takes everything the evaluation allocates: its per-tuple memory is reset once for each batch of
 * SIFT_VEC_LEN rows, not for each row, so that the Datums of the batch (a text result a string view points into) stay valid until the batch is folded and nothing leaks past it. The expression
 * is over Vars of varno SIFT_AGG_PGX_RELID whose varattno k is the k-th input (1-based).
 */
#ifndef SIFT_AGG_EXPR_PG_H
#define SIFT_AGG_EXPR_PG_H

#include "postgres.h"

#include "executor/executor.h"
#include "nodes/pathnodes.h"
#include "nodes/pg_list.h"

#include "agg/qual/bqual.h"
#include "agg/expr/str.h"
#include "agg/qual/step.h"
#include "agg/plan/rewrite.h"

#define SIFT_AGG_PGX_RELID		1
#define SIFT_VAL_CACHE_INIT_CAP		64
#define SIFT_VAL_CACHE_MAX_ENTRIES	4096
#define SIFT_VAL_CACHE_MAX_CAP		8192	/* <= 50% load at MAX_ENTRIES */
#define SIFT_VAL_CACHE_MAX_KEY_LEN	256
#define SIFT_VAL_CACHE_MAX_BYTES	(1024 * 1024)	/* 1 MB hard cap */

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
	SiftAggStep	step;			/* an expression of the calendar step of its one timestamp input (agg/qual/step.h): evaluated for the first row of each run of one step */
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
 * is one the scan may start when a row first needs it (lut_subplan_ok, initplan_ok of agg/safety.h), and only when root is given: the scan of a node that prepares them (sift_agg_exec_begin).
 * So is an external parameter, which the spec of the node has the value of (sift_agg_spec_unpack)
 */
extern bool sift_agg_pgexpr_plan_ok(PlannerInfo *root, const Expr *e);
/* the same for a batch qual, whose $n the node binds as constants before it opens it (sift_agg_bind_params) */
extern bool sift_agg_pgexpr_plan_ok_bound(PlannerInfo *root, const Expr *e);

/* The function is the cast of a jsonb to a number (int2, int4, int8, float8), which raises for a JSON null before PostgreSQL 18 */
extern bool sift_agg_jsonb_number_cast(Oid funcid);

/* CASE WHEN pred THEN res END (sum: CASE WHEN pred THEN 1 ELSE 0 END of integers), which counts the rows pred holds for: pred and res; NULL: e is no such CASE */
extern const Node *sift_agg_case_count_pred(const Node *e, bool sum, const Node **res);
/* Unwrap no-op zero-interval additions like (d + interval '0 day')::date or ts + interval '0 day' */
extern const Node *sift_agg_strip_zero_interval(const Node *e);

/* The expression starts a sub-plan or reads an executor parameter: only the node that runs the scan can evaluate it */
extern bool sift_agg_pgexpr_exec(const Node *e);

/* The expression over the inputs in[0 .. nin - 1], in cx (the state lives as long as cx). With a node (ps), it is that node's own: its sub-plans are the node's, and cx has to live as long as the node */
extern SiftAggPgExpr *sift_agg_pgexpr_open(MemoryContext cx, PlanState *ps, Expr *e, int nin, const SiftAggPgIn *in);
extern void sift_agg_pgexpr_reset_cache(SiftAggPgExpr *x);

/* vals[r] and isnull[r] of every active row of bs (of the first row of its run for an expression of a calendar step); in[i] is the vector of input i. The Datums are valid until the next call */
extern void sift_agg_pgexpr_eval(SiftAggPgExpr *x, const SiftVec *const *in, const SiftBatchSel *bs);
extern void sift_agg_pgexpr_eval_one(SiftAggPgExpr *x, const SiftVec *const *in, uint16 r);
extern void sift_agg_pgexpr_eval_rows(SiftAggPgExpr *x, const SiftVec *const *in, const SiftBatchSel *bs);

/* agg/expr/coal.c: COALESCE vector fast paths & row-wise derive entrypoints */
extern void sift_agg_coal_plan_init(SiftAggPgExpr *x, const Expr *e);
extern void sift_agg_coal_eval(SiftAggPgExpr *x, const SiftVec *const *in, const SiftBatchSel *bs);
extern void sift_agg_coal_derive(SiftAggPgExpr *x, const SiftVec *const *in, const SiftBatchSel *bs, SiftVxOut *out);
extern void sift_agg_coal_put_const(const SiftAggPgExpr *x, Datum val, uint16 r, SiftVxOut *out);
extern void sift_agg_pgexpr_resolve(SiftAggPgExpr *x);
extern void sift_agg_pgexpr_derive_put(const SiftAggPgExpr *x, const uint64 *mask, uint16 nwords, SiftVxOut *out, bool *all_valid);

/* The same, as the vector of the expression's result: native when its type has a native vector, else a SVEC_DATUM */
extern void sift_agg_pgexpr_derive(SiftAggPgExpr *x, const SiftVec *const *in, const SiftBatchSel *bs, SiftVxOut *out);
/* Row-ordered derivation when multiple expressions may raise: begin once per batch, derive_row per active row in order, end once per batch */
extern void sift_agg_pgexpr_derive_begin(SiftAggPgExpr *x, SiftVxOut *out);
extern void sift_agg_pgexpr_derive_row(SiftAggPgExpr *x, const SiftVec *const *in, uint16 r, SiftVxOut *out, bool *all_valid);
extern void sift_agg_pgexpr_derive_end(SiftAggPgExpr *x, const SiftBatchSel *bs, bool all_valid, SiftVxOut *out);

/* The evaluator of the derivation d of a spec: col gives the vector of each column it reads (the scan decodes them), put in in[0 ..] */
extern SiftAggPgExpr *sift_agg_pgexpr_bind(MemoryContext cx, const SiftAggSpec *s, const SiftAggDerive *d, SiftAggBqCol col, void *arg, const SiftVec **in);

/*
 * The derivation of a key or an argument the scan evaluates with these: e is an expression (not a column) of at most SIFT_AGG_MAX_COLS columns of the range table entry relid, each one a
 * column rs resolves, and PostgreSQL can run it as it is (sift_agg_pgexpr_plan_ok of root). d is SVD_PG_EXPR with the first column as its source and the place of its item in *items as aux, *restype the base type of
 * the result. An item is the renumbered expression and the ints (result type, then attno, type and scale of each column).
 */
extern bool sift_agg_pgexpr_derive_of(PlannerInfo *root, const SiftAggResolver *rs, Index relid, Expr *e, bool needs_column, SiftAggDerive *d, Oid *restype, List **items);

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
extern SiftVecType sift_agg_pgexpr_vec_type(const SiftAggSpec *s, const SiftAggDerive *d);
/* The type of the vector a derivation d of the spec gives, for those whose vector has one type for the whole scan (SVD_NUM_EXPR's is a NUM64 or a NUM128 by the batch, SVD_ARITH's an unnest's) */
extern SiftVecType sift_agg_derive_vec_type(const SiftAggSpec *s, const SiftAggDerive *d);
extern bool sift_agg_derive_vec_typed(const SiftAggDerive *d);
extern void sift_agg_pgexpr_item_at(const SiftAggSpec *s, int at, SiftAggPgItem *out);
extern bool sift_agg_has_float_sum_avg(const SiftAggSpec *spec);
extern bool sift_agg_col_only_elem_slot0(const SiftAggSpec *spec, const SiftAggCol *c, bool reject_empty);
extern List *sift_agg_ext_exprs(const struct SiftAggExt *ext);
/* Why the workers of a parallel scan cannot run the statement (NULL: they can): its PostgreSQL expressions are parallel safe, and its groups are bytes the leader merges (a generic key's codes are the state of one backend, a constant group is a row of the one that read some, a percentile_cont's values are offsets into the arena of one backend) */
extern const char *sift_agg_spec_serial_why(PlannerInfo *root, const SiftAggSpec *s);
extern const char *sift_agg_spec_expr_serial_why(PlannerInfo *root, const SiftAggSpec *s);
/* The spec has derivations or batch quals PostgreSQL evaluates: the text columns they read are given as strings, never as the codes of a dictionary */
/* The columns the derivations of the spec read, the room the scan's column array needs for them */
extern int	sift_agg_spec_pg_inputs(const SiftAggSpec *s);

/* The Vars of e of the range table entries relid and elem_relid (0: none), each once in the order met: their attnos and types; false when there are more than SIFT_AGG_MAX_COLS or e names a column of another range table entry */
extern bool sift_agg_pgexpr_vars(const Expr *e, Index relid, Index elem_relid, List **vars);
/* A copy of e whose Vars of relid and elem_relid are the Vars of SIFT_AGG_PGX_RELID numbered by their place in vars (as sift_agg_pgexpr_vars found them) */
extern Expr *sift_agg_pgexpr_renumber(const Expr *e, Index relid, Index elem_relid, const List *vars);

#endif							/* SIFT_AGG_EXPR_PG_H */
