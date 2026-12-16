/*
 * agg/fuse/fuse.h - SiftAggFuse: the arms of one statement that read the same index under the same snapshot (the branches of a CTE that was inlined, the sides of a UNION ALL) share one
 * pass of the scan. The first arm of a group that is asked for a tuple leads: it finds the other arms that have not started and can read with it (a cohort), runs the one scan, and every
 * batch the scan accepts goes to every arm, each folding it into its own groups; the others find their groups ready when they are asked.
 *
 * Which arms fuse is decided here, on plain descriptions (SiftAggFuseArm): a parallel-aware arm runs alone, as does one that depends on a parameter another node sets
 * or reads a pre-aggregate;
 * arms with the same scan keys share them as they are, and arms with other keys fuse only when the may_union of the arm says they can (a quals the arms have in common and the others a gate evaluates), the values of their lead keys unite into at most SIFT_FUSE_MAX_SPANS
 * ranges (each is probed apart, so the pass reads no granule that no arm asked for), and the windows of their time columns do not leave more than a quarter between them. Each such arm
 * takes of the rows of the pass those that its own quals not common to all arms allow (agg/fuse/keys.h).
 * The arms of a statement are kept in a registry of the executor state of the statement, which goes with the memory of the query.
 */
#ifndef SIFT_AGG_FUSE_FUSE_H
#define SIFT_AGG_FUSE_FUSE_H

#include "postgres.h"

#include "nodes/execnodes.h"
#include "nodes/pg_list.h"

#include "agg/budget.h"
#include "core/scan_types.h"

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

/*
 * The union of two sorted lists of bounded [ilo, ihi) lead-key ranges. An empty list means unrestricted. Returns false if the union exceeds the inline capacity.
 */

/* The window of both: the time columns every arm narrows, from the least lower bound to the greatest upper one; false when the gap that leaves between the arms is more than a quarter of what they ask for */

/* Partition list signature and equality check for SiftAggFuse cohorts over partitioned tables */
extern uint64 sift_agg_fuse_parts_sig(const struct SiftAggSpec *spec, int nsources);
extern bool sift_agg_fuse_same_parts(const struct SiftAggSpec *a, int na, const struct SiftAggSpec *b, int nb);

typedef struct SiftAggFuseRunScope
{
	struct SiftAggFuseRunScope *prev;
	const EState *estate;
	bool		bounded;
} SiftAggFuseRunScope;

/* Track active bounded ExecutorRun (count != 0) per active EState */
extern bool sift_agg_fuse_run_active(void);
extern void sift_agg_fuse_run_enter(SiftAggFuseRunScope *scope, const EState *estate, bool bounded);
extern void sift_agg_fuse_run_leave(const SiftAggFuseRunScope *scope);
extern bool sift_agg_fuse_run_bounded(const EState *estate);

/* The registry of the estate (made on first use, gone with the memory of the query) */
extern SiftAggFuseReg *sift_agg_fuse_reg(EState *estate);

/* The arm joins the registry of the estate and is not started */
extern void sift_agg_fuse_arm_add(EState *estate, SiftAggFuseArm *arm);
extern void sift_agg_fuse_dependencies(EState *estate, PlanState *root);
/* True when arm_plan runs unconditionally and every PARAM_EXEC in its extParam is a statement-constant uncorrelated InitPlan/CTE param */
extern bool sift_agg_fuse_const_params(EState *estate, const Plan *arm_plan);

/*
 * The arm is asked for its first tuple: the cohort it leads, with the arms that have not started and read with it (and marked started), or NULL when it runs alone. shared_keys_only: only
 * the arms of equal scan keys fuse (the node folds every batch with the same keys). explain_only: an EXPLAIN that runs nothing fuses nothing.
 */
extern SiftAggFuseCohort *sift_agg_fuse_lead(EState *estate, SiftAggFuseArm *arm, bool shared_keys_only, bool explain_only);

/* Keep the arms of a candidate cohort that share the pass. A cohort with fewer than two arms is discarded. */
extern bool sift_agg_fuse_keep(SiftAggFuseCohort *c, const Bitmapset *keep);

/* Exclude an unstarted arm from fusion. */
extern void sift_agg_fuse_detach(SiftAggFuseArm *arm);

/* Fused Arms, Fused Role (leader, follower), Fused Keys and Shared Rows Vetted of an arm of a cohort; nothing for a node that scans alone */
struct ExplainState;
extern void sift_agg_fuse_explain(const SiftAggFuseArm *arm, struct ExplainState *es);

/*
 * The batch of a pass to every arm of the cohort: arm_mask(ctx, i, live, out) puts in out the rows of the shared batch (live: those every arm may take) that arm i takes and returns how
 * many; an arm that takes none is not consumed for the batch. Returns the number of arms consumed. A batch of no live row is not given to any arm.
 */
typedef struct SiftAggFuseOps
{
	uint16		(*arm_mask) (void *ctx, int arm, const uint64 *live, uint64 *out);
	void		(*consume) (void *ctx, int arm, const uint64 *mask, uint16 n_active);
} SiftAggFuseOps;

extern int	sift_agg_fuse_dispatch(SiftAggFuseCohort *c, const SiftAggFuseOps *ops, void *ctx, const uint64 *live, uint16 n_live);

#endif							/* SIFT_AGG_FUSE_FUSE_H */
