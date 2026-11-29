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
/* do the values of the parameters pick the partitions as the scan begins? Else it reads every live partition, at each rescan too (a parameter of the execution prunes nothing) */
extern bool sift_agg_part_prune_at_start(const SiftAggSpec *spec);

#endif
