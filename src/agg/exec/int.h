/*
 * agg/exec/int.h - the state of the executor node of SiftAggV6 (agg/exec.c), shared by the files of its node.
 */
#ifndef SIFT_AGG_EXEC_INT_H
#define SIFT_AGG_EXEC_INT_H

#include "postgres.h"

#include "nodes/execnodes.h"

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

typedef struct V6State
{
	CustomScanState css;
	SiftV6Spec *spec;
	int			nsources;
	SiftV6ScanSrc *sources;		/* the index of the plan, or the index of each live partition of a partitioned table */
	MemoryContext gcx;
	MemoryContext rcx;
	MemoryContext pcx;			/* SiftV6Spec.part_finish: the groups of the partition part_at, given before the next one is read */
	int			part_at;
	SiftV6Group *group;
	SiftV6ScanStats stats;
	SiftProjResult proj;
	const SiftProjOps *proj_ops;	/* the format that served the statement from a projection */
	SiftV6Gpu	gpu;
	SiftV6StarRun *star;		/* the dimensions of a star join */
	uint32		star_passes;
	uint32		star_shared;
	uint32		star_key_filters;
	SiftV6TopKRun *topk;
	SiftV6Order *order;		/* the groups sorted for the pathkeys of the path (agg/group/order.h) */
	SiftV6Sweep *sweep;		/* the groups read in the order of the zones of the first order key, a band at a time (agg/sweep.h) */
	SiftV6Rows *rows;
	Datum	   *totals;			/* a row Top-N with aggregates of the whole set: their values, which every row it gives carries */
	bool	   *totals_null;
	bool		ran;
	bool		explain_only;
	SiftV6FuseArm arm;			/* in the registry of the statement: arms of one index and one set of keys scan once */
	SiftV6ParNode *par;			/* a parallel node: the participants' scan of the units of the index (v6_par_node.c) */
	int64		dict_shared0[2];	/* the backend's counts of shared dictionaries hit and missed when the node began */
} V6State;

/* The hits of the text query of the plan, NULL without one */
extern SiftV6Text *exec_text_begin(const V6State *st);
extern void exec_text_end(SiftV6Text *text);
/* The counts of the dimensions EXPLAIN shows, kept before their tables are freed */
extern void exec_star_finish(V6State *st);
/* The scan of the node's sources into its groups */
extern void exec_v6_scan(V6State *st, Snapshot snap);
/* The groups of the next partition once those of the last were given (SiftV6Spec.part_finish); false after the last */
extern bool exec_next_part(V6State *st);

#endif							/* SIFT_AGG_EXEC_INT_H */
