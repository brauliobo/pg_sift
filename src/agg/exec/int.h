/*
 * agg/exec/int.h - the state of the executor node of Sift Aggregate (agg/exec.c), shared by the files of its node.
 */
#ifndef SIFT_AGG_EXEC_INT_H
#define SIFT_AGG_EXEC_INT_H

#include "postgres.h"

#include "nodes/execnodes.h"

#include "agg/budget.h"
#include "agg/engine.h"
#include "agg/fuse/fuse.h"
#include "agg/gpu.h"
#include "agg/group/order.h"
#include "agg/par/node.h"
#include "agg/scan_src.h"
#include "agg/star/run.h"
#include "agg/sweep.h"
#include "agg/topn/rows.h"
#include "agg/topn/topk_run.h"
#include "agg/topn/win_batch.h"

typedef struct SiftAggState
{
	CustomScanState css;
	SiftAggSpec *spec;
	ExprState  *skip;			/* the OFFSET of a row Top-N (spec->skip), evaluated at each run */
	PlanState *fallback;
	PlanState *pg_fallback;
	int			eflags;
	int			path_avgs;
	bool		path_avgs_checked;
	bool		path_avgs_unsafe;
	int			nsources;
	SiftAggScanSrc *sources;		/* the index of the plan, or the index of each live partition of a partitioned table */
	MemoryContext gcx;
	MemoryContext rcx;
	MemoryContext pcx;			/* SiftAggSpec.part_finish: the groups of the partition part_at, given before the next one is read */
	MemoryContext rtkeys_cx;	/* runtime scan keys: reset on each bind_params so they outlive ExecScan's ResetExprContext without leaking per rescan */
	int			part_at;
	SiftAggGroup *group;
	SiftAggBudget budget;
	SiftAggBudget *exec_budget;
	SiftAggScanStats stats;
	SiftAggGpu	gpu;
	SiftAggStarRun *star;		/* the dimensions of a star join */
	uint32		star_passes;
	uint32		star_shared;
	bool		star_multipass;
	bool		star_preopened;
	SiftAggTopKRun *topk;
	SiftAggOrder *order;		/* the groups sorted for the pathkeys of the path (agg/group/order.h) */
	SiftAggSweep *sweep;		/* the groups read in the order of the zones of the first order key, a band at a time (agg/sweep.h) */
	SiftAggRows *rows;
	SiftAggRowBatch *row_batch;
	Datum	   *totals;			/* a row Top-N with aggregates of the whole set: their values, which every row it gives carries */
	bool	   *totals_null;
	bool		ran;
	bool		explain_only;
	bool		source_entered;
	bool		route_deferred;
	SiftAggFuseArm arm;			/* in the registry of the statement: arms of one index and one set of keys scan once */
	SiftAggParNode *par;			/* a parallel node: the participants' scan of the units of the index (agg/par/node.c) */
	int64		dict_shared0[2];	/* the backend's counts of shared dictionaries hit and missed when the node began */
} SiftAggState;

/* The hits of the text query of the plan, NULL without one */
extern SiftAggText *exec_text_begin(const SiftAggState *st);
extern void exec_text_end(SiftAggText *text);
/* The counts of the dimensions EXPLAIN shows, kept before their tables are freed */
extern void exec_star_finish(SiftAggState *st);
/* The scan of the node's sources into its groups */
extern void exec_agg_explain(CustomScanState *node, List *ancestors, ExplainState *es);
extern void exec_agg_scan(SiftAggState *st, Snapshot snap);
extern bool exec_agg_path_avgs_ok(SiftAggState *st, Snapshot snap);
extern void exec_agg_use_postgres(SiftAggState *st);
extern void exec_agg_bind_params(SiftAggState *st);
extern void exec_agg_par_initialize(CustomScanState *node, ParallelContext *pcxt, void *coordinate);
extern void exec_agg_par_reinitialize(CustomScanState *node, ParallelContext *pcxt, void *coordinate);
extern void exec_agg_par_worker(CustomScanState *node, shm_toc *toc, void *coordinate);
extern void exec_agg_shutdown(CustomScanState *node);
/* The groups of the next partition once those of the last were given (SiftAggSpec.part_finish); false after the last */
extern bool exec_next_part(SiftAggState *st);

extern void exec_agg_enter_sources(SiftAggState *st, EState *estate);
extern void sift_agg_exec_detach_bypassed(PlanState *ps);

#endif							/* SIFT_AGG_EXEC_INT_H */
