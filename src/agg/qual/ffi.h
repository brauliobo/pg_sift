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
extern int	sift_agg_qual_private_strategy(Oid opno, Oid opfamily);
extern void sift_agg_qual_scankeys(PlanState *ps, List *jsonqual, Relation index, List *quals, int extra, ScanKey *keys, int *nkeys, IndexRuntimeKeyInfo **rtkeys, int *nrt);
extern void sift_agg_json_append_scankeys(List *jsonqual, Oid reloid, bool is_table, ScanKey keys, int *nkeys);
#define JQ_LENGTH	3
struct SiftAggSpec;
extern bool sift_agg_expr_has_jsonb(Node *n);
extern bool sift_agg_qual_specialize_optional(struct SiftAggSpec *spec, Relation index, bool allow_ext_where);
extern bool sift_agg_qual_plan_optional(const struct SiftAggSpec *spec, Relation index, List **indexqual_out, List **vqual_out, int *prune_n_out);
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
extern bool sift_agg_time_bound_of(const Node *clause, Index relid, ParamListInfo params, SiftTimeBound *out);
extern bool sift_agg_pgqual_plan_ok(PlannerInfo *root, const SiftAggInput *in, const Expr *clause);
extern SiftAggPgExpr *sift_agg_pgqual_prepare(MemoryContext cx, PlanState *ps, const List *quals, bool ordered);
#endif
