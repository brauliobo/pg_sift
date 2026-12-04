/*
 * agg/rescan.h - a rescan of a custom node handed to its children (scripts/check/rescan.sh: no node calls UpdateChangedParamSet itself).
 */
#ifndef SIFT_AGG_RESCAN_H
#define SIFT_AGG_RESCAN_H

#include "postgres.h"

#include "nodes/execnodes.h"

/* A rescan of node handed to its child: the child takes the changed parameters of node and rescans now, or on its next ExecProcNode when they change it */
extern void sift_agg_rescan_child(PlanState *node, PlanState *child);
extern void sift_agg_rescan_propagate(CustomScanState *node);

#endif							/* SIFT_AGG_RESCAN_H */
