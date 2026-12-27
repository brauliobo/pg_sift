#ifndef SIFT_AGG_QUAL_BQUAL_H
#define SIFT_AGG_QUAL_BQUAL_H
#include "postgres.h"
#include "agg/ext.h"
#include "nodes/primnodes.h"
#include "agg/vec.h"
#include "core/ffi.h"
#define SIFT_AGG_BQ_RELID	1
typedef struct SiftAggBq SiftAggBq;
struct SiftAggExec;
extern bool sift_agg_bq_plan_ok(PlannerInfo *root, const SiftAggInput *in, const Expr *clause);
extern int	sift_agg_bq_plan_stage(PlannerInfo *root, const SiftAggInput *in, const Expr *clause);
extern int	sift_agg_bq_clause_stage(const SiftAggInput *in, const Expr *clause);
extern bool sift_agg_bq_vx_stable(const SiftAggInput *in, const List *quals);
extern int64 sift_agg_bq_step(const Expr *clause);
extern bool sift_agg_bq_runs_pg(const SiftAggInput *in, const Expr *clause);
typedef const SiftVec *(*SiftAggBqCol) (void *arg, const SiftAggInCol *col);
extern SiftAggBq *sift_agg_bq_open(MemoryContext cx, const List *quals, const SiftAggInput *in, SiftAggBqCol col, void *arg, const struct SiftAggExec *exec, bool ordered);
extern List *sift_agg_bq_uncast(const List *quals);
extern SiftAggBq *sift_agg_bq_open_uncast(MemoryContext cx, const List *quals, const SiftAggInput *in, SiftAggBqCol col, void *arg, const struct SiftAggExec *exec, bool ordered);
extern void sift_agg_bq_filter(SiftAggBq *bq, SiftBatchSel *bs);
extern void sift_agg_bq_limit_text_pruning(SiftAggBq *bq, int safe_prefix, int nquals);
/* The step of an expression: its microseconds, and the clock the steps are counted on (zone: the session's, opened in the caller's context; NULL: the stored values) */
typedef struct SiftAggStep
{
	int64		us;
	ZoneOff    *zone;
} SiftAggStep;
/*
 * The microseconds e keeps its value for: every Var of relid it reads is one timestamp column (*col) read only as the argument of a calendar call, and the step is the finest of those calls
 * (a calendar call over another one the coarser of the two, a date_bin over one or one over a date_bin the inner step). *local: the steps are on the clock of the session's zone (a calendar call of
 * a timestamptz). 0 for any other expression, or one that mixes the two clocks.
 */
extern int64 sift_agg_calendar_step(const Node *e, Index relid, const Var **col, bool *local);
/*
 * The runs of the active rows of bs over the timestamps v: heads the first row of each (the rows of bs in heads->mask), head_of[r] the head of row r's run. A run is the rows in a row of one
 * step and, on the session's clock, of one offset; a NULL or an infinite timestamp is a run of its own.
 */
extern void sift_agg_step_runs(const SiftAggStep *st, const SiftVec *v, const SiftBatchSel *bs, SiftBatchSel *heads, uint16 *head_of);
extern pg_tz *sift_agg_resolve_tz(const char *name);
extern const char *sift_agg_step_text(int64 us);
#endif	/* SIFT_AGG_QUAL_BQUAL_H */
