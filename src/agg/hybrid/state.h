/*
 * agg/hybrid/state.h - the state the executors of Sift Hybrid Scan (hybrid_exec.c) and Sift Hybrid Aggregate (hybrid_agg_exec.c) share, and the steps they take the same way (hybrid_store.c): the
 * indexes and the quals opened, the right hand sides of the query and of the quals bound, the direction chosen once the query is known, the checks the heap makes of a TID.
 */
#ifndef SIFT_HYBRID_STATE_H
#define SIFT_HYBRID_STATE_H

#include "postgres.h"

#include "access/genam.h"
#include "access/skey.h"
#include "catalog/index.h"
#include "executor/executor.h"
#include "executor/nodeIndexscan.h"
#include "executor/tuptable.h"
#include "nodes/execnodes.h"
#include "utils/tuplestore.h"
#include "core/u64set.h"

#include "agg/hybrid/int.h"
#include "agg/hybrid/quals.h"
#include "bm25/planner/planner.h"
#include "col/am.h"
#include "core/store/ops.h"

typedef enum HybridColKind
{
	HC_VAR,
	HC_CTID,
	HC_SCORE
} HybridColKind;

typedef struct HybridCol
{
	HybridColKind kind;
	int			attno;				/* heap column of a HC_VAR */
	Oid			typid;
	int			scale;
	int			leaf;				/* B: its leaf in the store, -1 when the store does not give the column back */
} HybridCol;

#endif							/* SIFT_HYBRID_STATE_H */
