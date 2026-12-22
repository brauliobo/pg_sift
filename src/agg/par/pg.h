/*
 * agg/par/pg.h - the parallel Sift Aggregate as a node of the executor: what the node keeps (SiftAggParNode), the five callbacks of a parallel custom scan it implements (agg/par/node.c), the engine
 * over the groups (agg/par/group_fold.c) and the paths the planner adds (agg/par/path.c).
 */
#ifndef SIFT_AGG_PAR_PG_H
#define SIFT_AGG_PAR_PG_H

#include "postgres.h"

#include "access/parallel.h"
#include "nodes/pathnodes.h"

#include "core/memtrack.h"
#include "agg/engine.h"
#include "agg/par/node.h"
#include "agg/par/par.h"
#include "agg/par/topk.h"

struct SiftAggAggPrice;

typedef struct SiftAggParReader SiftAggParReader;

extern Size sift_agg_par_leader_bytes(SiftAggParNode *pn);
extern Size sift_agg_par_stream_size(void);
extern uint64 sift_agg_par_stream_units(SiftAggParNode *pn, Size budget);
extern void sift_agg_par_stream_rebalance(SiftAggParDsmHdr *h, SiftMorselQueue *q);
extern SiftAggParReader *sift_agg_par_reader(SiftAggParDsmHdr *h);
extern void sift_agg_par_reader_close(SiftAggParReader *r);
extern void sift_agg_par_begin_unit(SiftAggParDsmHdr *h, SiftAggParReader *r, const SiftStoreParOps *ops, SiftAggScan *scan, uint32 child);
extern const SiftParPartHdr *sift_agg_par_read_unit(SiftAggParDsmHdr *h, SiftAggParReader *r, SiftMorsel *range, SiftMorsel *unit);
extern bool sift_agg_par_unit_excluded(const SiftAggParDsmHdr *h, const SiftAggParReader *r, const SiftF2Bound *b, bool *stop);

typedef struct SiftAggParOwner
{
	SiftMemGrant grant;
	ParallelContext *launch;
} SiftAggParOwner;

extern void sift_agg_par_launched(SiftAggParOwner *owner, MemoryContext cx, SiftParMemBudget *budget);

struct SiftAggParNode
{
	SiftAggParOwner owner;
	MemoryContextCallback cleanup;
	const SiftAggSpec *spec;
	TupleDesc	desc;
	const SiftAggScanSrc *base;	/* the relations of the scan: one, or a partition each */
	SiftAggScanSrc *sources;		/* the same, with the keys the lookup tables of the joins add */
	int			nsources;
	struct SiftAggStarRun *star;	/* the lookup tables of the joins (NULL: none): read by the leader, mapped from the shared block by a worker */
	bool		alone;			/* the leader runs the scan by itself (SiftAggParDsmHdr.alone) */
	bool		force_alone;	/* the leader runs serially before launching work (e.g. unsafe float8 path avg bounds) */
	bool		lookup_valid;	/* immutable shared lookup tables in hdr are valid for unchanged rescans */
	uint64		lookup_rows;	/* the rows of the lookup tables the leader put in the shared block */
	Snapshot	snap;
	MemoryContext mcx;			/* of the query */
	MemoryContext tuple_cx;		/* of the tuple the node returns */

	SiftAggParDsmHdr *hdr;		/* NULL: the node runs in one process with no shared memory, as a serial node */
	SiftAggParShape shape;
	Size		plan_window;
	SiftParPlan plan;			/* the units of every source, each tagged with its source (child_idx); staged_dead is the deletes of every source one after the other */
	uint64	   *staged_start;	/* [nsources + 1]: where the deletes of each source start in staged_dead */
	SiftAggParEngine eng;
	SiftAggParRun *run;
	MemoryContext run_cx;
	SiftAggParTopK *topk;		/* ORDER BY .. LIMIT of the groups: the participant gives its best K only */

	/* what the participants did, read from the shared block when the node shuts down */
	SiftAggParWorkerStats total;
	uint64		ring_recs;
	uint64		ring_bytes;
	uint32		radix_parts;
	bool		escalated;
	bool		have_total;
};

/* The parallel scan of a source: the unnest of the statement over its index, or its aggregate scan */
extern uint64 sift_agg_par_node_list_units(SiftAggParNode *pn);
extern Size sift_agg_par_node_estimate_planned(SiftAggParNode *pn, ParallelContext *pcxt);
extern const SiftStoreParOps *sift_agg_par_ops(const SiftAggSpec *spec, const SiftStoreOps *ops);
extern const SiftStoreParOps *sift_agg_src_par(const SiftAggScanSrc *src);
extern uint32 sift_agg_par_count_distinct(const SiftAggSpec *spec);
extern double sift_agg_par_participants(int nworkers);
extern void sift_agg_par_shape_fill(SiftAggParShape *sh, const SiftAggSpec *spec, SiftAggParStrategy strategy, int nworkers,
									uint32 n_parts, Size part_ref_bytes, uint32 n_children, uint32 n_staged_dead,
									double budget_bytes, Size lookup_bytes);

extern void sift_agg_par_engine_make(SiftAggParEngine *eng, const SiftAggSpec *spec, MemoryContext cx, MemoryContext tuple_cx, TupleDesc desc, SiftAggParDsmHdr *hdr, const SiftAggScanSrc *sources,
									struct SiftAggStarRun *star, Snapshot snap);
extern SiftAggGroup *sift_agg_par_local_group(void *local);
extern void sift_agg_par_merge_group(SiftAggParRun *r, SiftAggGroup *group);
extern void sift_agg_par_engine_end(SiftAggParEngine *eng);

/* The count(DISTINCT) of the statement keeps it in one process: beside an aggregate that keeps its values with no keys, or not split by group among the workers; NULL: it does not */
extern const char *sift_agg_par_distinct_why(const SiftAggSpec *spec);
/*
 * Adds the Gather of a parallel node next to the serial path of add_group_path, when sift_agg_par_choose_strategy picks a parallel strategy; the spec of the path carries it. Returns the rule that
 * keeps the scan in one process when none is added (NULL: one is, or the session allows no workers); child_paths: the plans of the lookup tables of its joins, read in passes passes of the
 * scan, once_total of serial_total the reads of them no participant shares; as_written: the node returns the expressions of the target as the statement writes them; scan: the price of
 * the scan of its index (agg/cost/card.h), which the workers split; NULL for a table or partitions
 */
extern const char *sift_agg_par_add_path(PlannerInfo *root, RelOptInfo *rel, RelOptInfo *output_rel, const SiftAggSpec *serial_spec, const struct SiftAggAggPrice *scan,
										const CustomPathMethods *methods, List *scan_tlist,
										List *having, double groups, Cost serial_total, Cost once_total, List *child_paths, double passes, bool as_written);
/* The rule that keeps a Top-N of the rows of rel in one process (NULL: the session allows no workers); joins: it reads the plans of lookup tables */
extern const char *sift_agg_par_rows_serial_why(PlannerInfo *root, const RelOptInfo *rel, bool joins);
extern const char *sift_agg_par_add_rows(PlannerInfo *root, RelOptInfo *rel, const SiftAggSpec *spec, const struct SiftAggAggPrice *scan_price, const CustomPath *path,
										 List *scan_tlist, Cost scan, Cost once);
/* Prices the serial path by the compute threads of the backend that run its scan, when the spec is one they take (agg/par/run.h, agg/par/pinrun.h) */
/* the rows of the granules the scan of the spec reads: those the zone maps leave to its quals */
extern double sift_agg_granule_rows(PlannerInfo *root, RelOptInfo *rel, const SiftAggSpec *spec, const struct SiftAggAggPrice *scan);
extern void sift_agg_threads_price(PlannerInfo *root, RelOptInfo *rel, const SiftAggSpec *spec, const struct SiftAggAggPrice *scan, double groups, Cost once, Path *path);
extern bool sift_agg_join_parallel_safe(PlannerInfo *root, const RelOptInfo *rel, const RelOptInfo *output_rel,
										const SiftAggSpec *spec, List *having, List *child_paths);

#endif							/* SIFT_AGG_PAR_PG_H */
