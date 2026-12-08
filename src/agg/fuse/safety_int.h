/*
 * agg/fuse/safety_int.h - internal helpers shared between agg/fuse/safety.c and agg/fuse/safety_plan.c.
 */
#ifndef SIFT_AGG_FUSE_SAFETY_INT_H
#define SIFT_AGG_FUSE_SAFETY_INT_H

#include "postgres.h"

#include "nodes/execnodes.h"
#include "nodes/plannodes.h"
#include "optimizer/clauses.h"

#include "agg/engine.h"
#include "agg/safety.h"

typedef struct PlanRaiseWalk
{
	EState	   *estate;
	const PlannedStmt *planned;
	uint8		target_mask;
	bool		reject_volatile;
	bool		allow_cte_subplan;
	Bitmapset  *visiting;
	uint8	   *sub_memo;		/* per subplan: 0x10/0x20 = valid/raises for mask 0; 0x01/0x02 = valid/raises for target_mask */
} PlanRaiseWalk;

static inline bool
sift_agg_fuse_expr_may_raise(PlannerInfo *root, const Node *n)
{
	if (n == NULL)
		return false;
	return root != NULL ? agg_planned_expr_may_raise(root, unconstify(Node *, n)) :
		(agg_node_may_raise(unconstify(Node *, n)) || contain_subplans(unconstify(Node *, n)));
}

static inline bool
sift_agg_fuse_virtual_expr_may_raise(PlannerInfo *root, const Node *n)
{
	return n != NULL && agg_planned_virtual_expr_may_raise_opt(root, unconstify(Node *, n), false);
}

extern bool sift_agg_fuse_session_dependent(PlanState *arm);
extern bool sift_agg_fuse_spec_may_raise(const SiftAggSpec *spec, uint8 target_raise_mask, bool *skip_kids);
extern bool sift_agg_fuse_probe_spec_may_raise(const SiftAggSpec *spec, const struct SiftAggScanSrc *fact);
extern bool sift_agg_fuse_plan_may_raise(PlanRaiseWalk *w, const Plan *plan, uint8 target_raise_mask);
extern bool sift_agg_subplan_is_quiet(const PlannedStmt *planned, const Plan *plan);
extern bool sift_agg_fuse_plan_exec_unconditional(PlanRaiseWalk *w, const Plan *plan, const Plan *target,
												  uint8 target_raise_mask, bool check_siblings);

#endif							/* SIFT_AGG_FUSE_SAFETY_INT_H */
