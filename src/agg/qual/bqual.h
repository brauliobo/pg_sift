/*
 * agg/qual/bqual.h - the quals of the scan of Sift Aggregate that no scan key says (SiftAggSpec.vqual): a column against a column (l_commitdate < l_receiptdate), an OR of quals, a numeric against a
 * constant of its own or another scale, any Boolean of the columns the machine of agg/vexpr/vexpr.h runs. The scan decodes the columns the clauses read for each batch and narrows its rows to those for
 * which every clause is true (an unknown is not), as PostgreSQL's executor does for a filter: a dense int4 or date column is handed to the machine as int32, a numeric as its scaled integer.
 * The clauses are over the columns of the relation as Vars of varno 1.
 */
#ifndef SIFT_AGG_QUAL_BQUAL_H
#define SIFT_AGG_QUAL_BQUAL_H

#include "postgres.h"

#include "agg/vexpr.h"

#define SIFT_AGG_BQ_RELID	1

typedef struct SiftAggBq SiftAggBq;
struct SiftAggExec;

/* Execution stages for WHERE batch quals; scan keys / table predicates run before all of them, heap_decides after */
typedef enum SiftBqStage
{
	SIFT_BQ_SCAN = 0,
	SIFT_BQ_VX = 1,
	SIFT_BQ_STEP = 2,
	SIFT_BQ_TEXT = 3,
	SIFT_BQ_PG = 4,
	SIFT_BQ_PGX = 5,
	SIFT_BQ_HEAP = 6
} SiftBqStage;

/* The clause is one the machine runs over the columns of the input (a relation as the planner or the executor opened it): true */
extern bool sift_agg_bq_plan_ok(PlannerInfo *root, const SiftAggInput *in, const Expr *clause);
extern int	sift_agg_bq_plan_stage(PlannerInfo *root, const SiftAggInput *in, const Expr *clause);
extern int	sift_agg_bq_clause_stage(const SiftAggInput *in, const Expr *clause);
extern bool sift_agg_bq_vx_stable(const SiftAggInput *in, const List *quals);

/* The step of a clause of a calendar step of a timestamp column (agg/qual/step.h) that the batch quals evaluate once for each run of rows in one step; 0 for any other clause */
extern int64 sift_agg_bq_step(const Expr *clause);

/* The clause is one PostgreSQL's executor evaluates row by row (agg/qual/pg.h): neither a text qual of the bytes nor one the machine runs */
extern bool sift_agg_bq_runs_pg(const SiftAggInput *in, const Expr *clause);
extern List *sift_agg_bq_pg_clauses(const IndexOptInfo *ix, const List *vqual);

/* The vector of a column of the input for the batches of the scan, or NULL when the scan does not decode it */
typedef const SiftVec *(*SiftAggBqCol) (void *arg, const SiftAggInCol *col);

/* exec: what the node prepared of the clauses that need the executor (agg/pg_exec.h); NULL when it has none */
extern SiftAggBq *sift_agg_bq_open(MemoryContext cx, const List *quals, const SiftAggInput *in, SiftAggBqCol col, void *arg, const struct SiftAggExec *exec, bool ordered);

extern List *sift_agg_bq_uncast(const List *quals);
extern SiftAggBq *sift_agg_bq_open_uncast(MemoryContext cx, const List *quals, const SiftAggInput *in, SiftAggBqCol col, void *arg, const struct SiftAggExec *exec, bool ordered);

/* The rows of bs the clauses leave: its mask, n_active and all_active are set */
extern void sift_agg_bq_filter(SiftAggBq *bq, SiftBatchSel *bs);

/* Only the safe prefix and the residual scan quals after the batch quals can prune via the dictionary. */
extern void sift_agg_bq_limit_text_pruning(SiftAggBq *bq, int safe_prefix, int nquals);
struct SiftTextQual;
extern const struct SiftTextQual *sift_agg_bq_text(const SiftAggBq *bq, int *next, AttrNumber *attno);

#endif							/* SIFT_AGG_QUAL_BQUAL_H */
