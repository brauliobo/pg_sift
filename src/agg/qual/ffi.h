#ifndef SIFT_AGG_QUAL_FFI_H
#define SIFT_AGG_QUAL_FFI_H

#include "postgres.h"
#include "nodes/primnodes.h"
#include "access/skey.h"
#include "nodes/execnodes.h"
#include "utils/rel.h"
#include "nodes/params.h"
#include "agg/qual/bqual.h"
#include "agg/expr/pg.h"

/*
 * The cells (SIFT_AGG_CELL_*) every value e takes is constant over: each Var of relid it reads is one date, timestamp or timestamptz column, read only through calendar calls on the clock its
 * cells are counted on (the days of a date or a timestamp; the UTC days of a timestamptz, read AT TIME ZONE or in a zone of UTC); 0 for any other expression
 */
extern int	sift_agg_calendar_grains(const Node *e, Index relid);

/* COL_STRAT_NE or COL_STRAT_NOT_LIKE when opno is the negator of an equality or of LIKE of the opfamily, else 0 */
extern int	sift_agg_qual_private_strategy(Oid opno, Oid opfamily);

/*
 * The scan keys of the quals (clauses of the form index var op constant, over INDEX_VAR attributes of index) of the aggregate scan, as an index scan holds them, then those of the jsonb quals
 * (SiftAggSpec.jsonqual), in one array: the keys that read a parameter are in rtkeys, which point into it
 */
extern void sift_agg_qual_scankeys(PlanState *ps, List *jsonqual, Relation index, List *quals, int extra, ScanKey *keys, int *nkeys, IndexRuntimeKeyInfo **rtkeys, int *nrt);

/* The scan keys of the jsonb quals of the index or the sift_table reloid written at keys[*nkeys], which has room for list_length(jsonqual) more (agg/qual/jsonb.c) */
extern void sift_agg_json_append_scankeys(List *jsonqual, Oid reloid, bool is_table, ScanKey keys, int *nkeys);

#define JQ_LENGTH	3

struct SiftAggSpec;

/* Fast AST check: whether n mentions any jsonb value or virtual/system Var attribute. */
extern bool sift_agg_expr_has_jsonb(Node *n);

/*
 * Specialize bound optional-parameter OR clauses (e.g. ($1 IS NULL OR col = ANY($1))) in the leading non-raising prefix of spec->vqual (before vqual_prune_n):
 * drops clauses whose constant null-test guard is true, and promotes clauses whose guard is false into indexqual / ext->where when indexable. Returns true if spec->vqual changed.
 */
extern bool sift_agg_qual_specialize_optional(struct SiftAggSpec *spec, Relation index, bool allow_ext_where);

/*
 * Plan-time counterpart of sift_agg_qual_specialize_optional: projects unbound optional-parameter OR clauses
 * (e.g. ($1 IS NULL OR col = ANY($1))) from spec->vqual (before vqual_prune_n) into *indexqual_out and *vqual_out
 * so derived preagg costing can see the resulting index quals for generic plans.
 */
extern bool sift_agg_qual_plan_optional(const struct SiftAggSpec *spec, Relation index, List **indexqual_out, List **vqual_out, int *prune_n_out);

/*
 * Inverse half-open bound [lo, hi) (or closed [lo, hi] when converted by callers) on a DATE, TIMESTAMP, or TIMESTAMPTZ Var.
 *
 * When empty is true, no finite or infinite non-null value of the column satisfies the clause (given domain safety).
 * When may_raise is true, the original expression can raise (e.g. 22008 overflow on extreme dates/timestamps) for some
 * values in the column's full type domain:
 *   - Zone pruning / preagg binding MUST verify that every value in the granule/part lies in [safe_lo, safe_hi]
 *     (the non-raising domain of the expression), or otherwise skip pruning/preagg for that granule/part so the
 *     executor evaluates the original clause and raises identically to PostgreSQL.
 *   - When safe_allow_inf is true, -infinity/+infinity values of the column do not raise.
 * When exact is true, the half-open interval [lo, hi) (or empty) is semantically equivalent to the clause on all
 * non-null values in [safe_lo, safe_hi], so stored preagg can answer directly without a residual check.
 * When tz_dependent is true, the derived [lo, hi) depends on the current session_timezone.
 */
typedef struct SiftTimeBound
{
	int			attno;			/* attribute number of Var (on SIFT_AGG_BQ_RELID) */
	Oid			vartype;		/* DATEOID, TIMESTAMPOID, or TIMESTAMPTZOID */
	bool		empty;			/* true: unsatisfiable (0 matching rows) */
	bool		has_lo;			/* true: col >= lo (inclusive) */
	bool		has_hi;			/* true: col < hi (exclusive) */
	int64		lo;				/* inclusive lower bound in column's int64 representation */
	int64		hi;				/* exclusive upper bound in column's int64 representation */
	bool		exact;			/* true: exact equivalence on non-raising domain */
	bool		tz_dependent;	/* true: depends on session_timezone */
	bool		may_raise;		/* true: requires domain proof [safe_lo, safe_hi] before pruning/preagg */
	bool		safe_allow_inf; /* true: +/-infinity does not raise */
	int64		safe_lo;		/* minimum finite column value that cannot raise */
	int64		safe_hi;		/* maximum finite column value that cannot raise */
} SiftTimeBound;

/*
 * Derive a safe inverse half-open bound [lo, hi) from a WHERE clause over relid (typically SIFT_AGG_BQ_RELID).
 * Supports date_trunc, ::date, ::timestamp, ::timestamptz, BETWEEN (AND of two comparisons),
 * EXTRACT(YEAR ...), date_bin(stride, col, origin), and simple constant date/timestamp shifts.
 * Returns true if a usable bound (or empty proof) was derived.
 */
extern bool sift_agg_time_bound_of(const Node *clause, Index relid, ParamListInfo params, SiftTimeBound *out);

/* The clause is a Boolean PostgreSQL expression whose columns the input decodes (each one a column of a class the scan reads) */
extern bool sift_agg_pgqual_plan_ok(PlannerInfo *root, const SiftAggInput *in, const Expr *clause);

/* The conjunction of the clauses of quals that need the executor (sift_agg_pgexpr_exec), made under ps in cx, which lives as long as the node; NULL when no clause does */
extern SiftAggPgExpr *sift_agg_pgqual_prepare(MemoryContext cx, PlanState *ps, const List *quals, bool ordered);

#endif
