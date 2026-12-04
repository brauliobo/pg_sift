/*
 * The partitions of a generic plan that the values of its parameters rule out, by PostgreSQL's pruning steps (partitioning/partprune.c), as an Append prunes its subplans
 */
#ifndef SIFT_AGG_PART_PRUNE_H
#define SIFT_AGG_PART_PRUNE_H

#include "postgres.h"

#include "nodes/execnodes.h"
#include "nodes/pathnodes.h"

#include "agg/engine.h"

extern void sift_agg_part_prune_plan(PlannerInfo *root, RelOptInfo *parent, List *leaves, SiftAggSpec *spec);
extern void sift_agg_part_prune_exec(SiftAggSpec *spec, PlanState *ps, int eflags);
/* the steps of spec as a node list, and back (NIL: none) */
extern List *sift_agg_part_prune_pack(const SiftAggSpec *spec);
extern void sift_agg_part_prune_unpack(List *packed, SiftAggSpec *spec);
/* the partitions of nparts the packed steps keep as the scan begins, the first one when they keep none (its quals then pass no row); NULL: every one */
extern Bitmapset *sift_agg_part_prune_packed(List *packed, int nparts, PlanState *ps, int eflags);
/* do the values of the parameters pick the partitions as the scan begins? Else it reads every live partition, at each rescan too (a parameter of the execution prunes nothing) */
extern bool sift_agg_part_prune_at_start(const SiftAggSpec *spec);
/* the share of nparts partitions the parameters keep as the scan begins: one for an equality on the key, a third for a range (DEFAULT_INEQ_SEL); 1 without pruning at start */
extern double sift_agg_part_prune_start_share(PlannerInfo *root, const SiftAggSpec *spec, int nparts);

#endif
