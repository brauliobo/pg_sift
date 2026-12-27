#ifndef SIFT_AGG_FUSE_FFI_H
#define SIFT_AGG_FUSE_FFI_H
#include "postgres.h"
#include "nodes/execnodes.h"
#include "nodes/pg_list.h"
#include "agg/ffi.h"
#include "core/scan_types.h"
#include "nodes/plannodes.h"
#include "optimizer/clauses.h"
#include "agg/engine.h"
#include "utils/rel.h"
struct SiftAggSpec;
struct SiftAggQualSet;
struct SiftAggFuseCohort;
typedef struct SiftAggFuseArm
{
	void	   *owner;			/* the node of the arm, its PlanState first */
	Oid			indexoid;
	bool		is_table;		/* the arm scans a sift_table directly (no index) */
	int			nparts;			/* partitioned table source count (0: non-partitioned) */
	uint64		parts_sig;		/* hash of partition OIDs and is_table flags */
	const void *snap;			/* compared as a pointer: the arms of one statement share the snapshot of its estate */
	uint64		scan_sig;		/* of the scan keys: equal signatures are equal keys */
	bool		ordered;		/* the arm reads its rows in the order of the index */
	bool		unnest;			/* the arm unnests an array of the rows: it shares a pass only with arms that unnest too (SiftJsonbOps.unnest_arms) */
	bool		parallel;		/* a parallel-aware node */
	bool		param_exec;		/* depends on a parameter another node sets: it scans again for each value */
	bool		cube_served;	/* reads a pre-aggregate, which is cheaper than any shared pass */
	bool		dependency;		/* a Sift aggregate reads this arm as a child or CTE producer */
	bool		started;
	bool		detached;
	uint8		raise_mask;		/* bitmask of execution-time raising classes (FUSE_RAISE_*) */
	SiftScanSpans key_set;
	SiftF2TimeWin time_win;
	int			lead_att;		/* the lead key column as the index numbers it, 0 when the arm has none to unite */
	List	   *quals;			/* the quals of the scan of the arm */
	List	   *jsonqual;		/* its quals on the keys of jsonb documents (SiftAggSpec.jsonqual): a pass applies the leader's, so the arms of one have equal ones */
	struct SiftAggQualSet *qset;	/* the same quals by hash (agg/fuse/keys.c) */
	const struct SiftAggSpec *spec;	/* the spec of the node */
	bool		(*may_union) (const struct SiftAggFuseArm *lead, const struct SiftAggFuseArm *other);	/* NULL: arms of other keys fuse by their key sets alone */
	struct SiftAggFuseCohort *cohort;
} SiftAggFuseArm;
typedef struct SiftAggFuseCohort
{
	int			narms;
	bool		same_keys;		/* every arm has the scan keys of the leader */
	SiftScanSpans union_keys;
	SiftF2TimeWin union_time;
	uint64		granules_scanned;
	uint64		granules_pruned;
	uint64		rows_shared_vetted;
	SiftAggBudget budget;
	bool		ran;
	SiftAggFuseArm *arms[FLEXIBLE_ARRAY_MEMBER];	/* the leader first */
} SiftAggFuseCohort;
typedef struct SiftAggFuseReg
{
	List	   *arms;			/* of SiftAggFuseArm *, in the memory of the query */
} SiftAggFuseReg;
typedef struct SiftAggFuseRunScope
{
	struct SiftAggFuseRunScope *prev;
	const EState *estate;
	bool		bounded;
} SiftAggFuseRunScope;
extern bool sift_agg_fuse_run_active(void);
extern void sift_agg_fuse_run_enter(SiftAggFuseRunScope *scope, const EState *estate, bool bounded);
extern void sift_agg_fuse_run_leave(const SiftAggFuseRunScope *scope);
extern SiftAggFuseReg *sift_agg_fuse_reg(EState *estate);
extern void sift_agg_fuse_arm_add(EState *estate, SiftAggFuseArm *arm);
extern bool sift_agg_fuse_const_params(EState *estate, const Plan *arm_plan);
extern SiftAggFuseCohort *sift_agg_fuse_lead(EState *estate, SiftAggFuseArm *arm, bool shared_keys_only, bool explain_only);
extern bool sift_agg_fuse_keep(SiftAggFuseCohort *c, const Bitmapset *keep);
struct ExplainState;
extern void sift_agg_fuse_explain(const SiftAggFuseArm *arm, struct ExplainState *es);
typedef struct SiftAggFuseOps
{
	uint16		(*arm_mask) (void *ctx, int arm, const uint64 *live, uint64 *out);
	void		(*consume) (void *ctx, int arm, const uint64 *mask, uint16 n_active);
} SiftAggFuseOps;
extern int	sift_agg_fuse_dispatch(SiftAggFuseCohort *c, const SiftAggFuseOps *ops, void *ctx, const uint64 *live, uint16 n_live);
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
extern bool sift_agg_fuse_cursor_exec(const EState *estate, int eflags);
extern bool sift_agg_fuse_arm_ok(const SiftAggSpec *spec, const struct SiftAggScanSrc *sources, int nsources,
								 PlanState *arm, int eflags, uint8 *raise_mask_out);
extern void sift_agg_fuse_describe(SiftAggFuseArm *arm, Relation rel, bool is_table, const SiftAggSpec *spec);
extern ScanKey sift_agg_fuse_prep_pass(SiftAggFuseCohort *c, SiftAggScanArm *arms, PlanState *ps, MemoryContext cx, const struct SiftAggScanSrc *src, bool is_part, int *nkeys);
extern bool sift_agg_fuse_gates_fit(const SiftAggFuseCohort *cohort);
#endif	/* SIFT_AGG_FUSE_FFI_H */
