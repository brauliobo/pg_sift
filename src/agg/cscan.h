/*
 * agg/cscan.h - common CustomScan state creation and rescan helpers.
 */
#ifndef SIFT_AGG_CSCAN_H
#define SIFT_AGG_CSCAN_H

#include "postgres.h"

#include "executor/executor.h"
#include "nodes/extensible.h"

#include "agg/rescan.h"

static inline Node *
sift_cscan_create_state(Size size, const CustomExecMethods *methods, const CustomScan *cscan, const TupleTableSlotOps *slot_ops)
{
	CustomScanState *css = (CustomScanState *) newNode(size, T_CustomScanState);

	css->methods = methods;
	css->flags = cscan->flags;
	css->slotOps = slot_ops;
	return (Node *) css;
}

#define SIFT_CSCAN_CREATE_STATE(fn, state_type, exec_methods, slot_ops_expr) \
	static Node * \
	fn(CustomScan *cscan) \
	{ \
		return sift_cscan_create_state(sizeof(state_type), &(exec_methods), cscan, (slot_ops_expr)); \
	}

static inline void
sift_cscan_rescan(CustomScanState *node)
{
	sift_agg_rescan_propagate(node);
	ExecScanReScan(&node->ss);
}

#endif							/* SIFT_AGG_CSCAN_H */
