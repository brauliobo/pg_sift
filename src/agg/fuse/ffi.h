#ifndef SIFT_AGG_FUSE_FFI_H
#define SIFT_AGG_FUSE_FFI_H

#include "postgres.h"
#include "nodes/execnodes.h"
#include "nodes/plannodes.h"
#include "optimizer/clauses.h"
#include "agg/engine.h"
#include "agg/safety.h"
#include "utils/rel.h"
#include "agg/fuse/fuse.h"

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
extern bool sift_agg_fuse_plan_exec_unconditional(PlanRaiseWalk *w, const Plan *plan, const Plan *target,
												  uint8 target_raise_mask, bool check_siblings);

struct SiftAggScanSrc;

/* True when executing under a cursor or rescannable partial-fetch context */
extern bool sift_agg_fuse_cursor_exec(const EState *estate, int eflags);

/* Exec-time check: true when the arm may safely share a scan pass (no raising expression, cast, or unnest element) */
extern bool sift_agg_fuse_arm_ok(const SiftAggSpec *spec, const struct SiftAggScanSrc *sources, int nsources,
								 PlanState *arm, int eflags, uint8 *raise_mask_out);

/* Fills the key set and the quals of the arm from the quals of the spec, and the check of arms that may fuse with different keys */
extern void sift_agg_fuse_describe(SiftAggFuseArm *arm, Relation rel, bool is_table, const SiftAggSpec *spec);

/* Common quals, ScanKeys, and per-arm gates for one source of a fused cohort (arms[i].spec must already hold each arm's source spec) */
extern ScanKey sift_agg_fuse_prep_pass(SiftAggFuseCohort *c, SiftAggScanArm *arms, PlanState *ps, MemoryContext cx, const struct SiftAggScanSrc *src, bool is_part, int *nkeys);

/* The spec of an arm for the pass (the spec with the columns its gate reads added) and its gate: the quals of the arm that are not common; false when the arm has none */
extern bool sift_agg_fuse_gates_fit(const SiftAggFuseCohort *cohort);

#endif
