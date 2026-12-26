#ifndef SIFT_AGG_REFUSE_INT_H
#define SIFT_AGG_REFUSE_INT_H

#include "postgres.h"
#include "access/tupdesc.h"
#include "nodes/plannodes.h"
#include "utils/memutils.h"
#include "utils/tuplestore.h"

#include "agg/refuse.h"

/* an arm of the aggregate that priced a path for the statement sift.explain_why plans: the cheapest of its paths, of the normal plan beside it, and whether the plan takes it */
typedef struct ArmPrice
{
	const char *name;
	double		scan;
	double		normal;
	bool		used;
	AggRefusal	why;
	const char *detail;			/* what the arm refused: an expression of the statement, a capability; NULL: none named */
	double		spill;			/* of the cheapest scan, the cost of the spill of its groups (sift_agg_arm_priced_spill) */
	const char *spill_detail;
	bool		of_shape;		/* why is about the shape of one form of the statement: the reason a planning of another form names replaces it */
	bool		placed;			/* why is the plan's (why_scope_placed): whatever the arm priced, it is the reason */
	const char *cost_note;		/* what the cheapest scan was priced from (sift_agg_arm_cost_note), for EXPLAIN (SIFT) */
	double		why_rows;		/* the rows of the table whose scan why refused (0: not named) */
	double		scan_rows;		/* the most rows of a table whose scan the arm priced (0: not named) */
	int			level;			/* PlannerInfo.query_level of the query that recorded this arm */
	Oid			candidate_oid;	/* InvalidOid for generic arms; candidate index OID for competing derived/preagg arms */
	Oid			candidate_am;	/* access method OID of candidate_oid */
	int			cube_ordinal;	/* matched cube ordinal (-1 if unset) */
	double		coverage;		/* estimated effective coverage fraction in [0, 1] (< 0 if unset) */
	double		linked_ratio;	/* linked_rows / rows ratio in [0, 1] (< 0 if unset) */
} ArmPrice;

typedef struct TrialRefusal
{
	const char *arm, *detail;
	AggRefusal	why;
	double		scan, normal;
} TrialRefusal;

typedef struct SavedArms
{
	List	   *arms;
	List	   *deferred;
} SavedArms;

/* PostgreSQL's fuzz factor of path costs (STD_FUZZ_FACTOR, optimizer/util/pathnode.c): add_path takes paths this close as costing the same */
#define PG_COST_FUZZ	1.01

typedef struct WhyLayout
{
	int			natts;
	const Oid  *types;
	int			cost_col;
	int			index_col;
} WhyLayout;

extern bool sift_refuse_notice;
extern bool sift_refuse_count;
extern bool sift_refuse_explaining;
extern List *sift_refuse_explained;
extern MemoryContext sift_refuse_explain_cx;
extern Tuplestorestate *sift_refuse_why_store;
extern TupleDesc sift_refuse_why_desc;
extern bool sift_refuse_noticing;
extern MemoryContext sift_refuse_arms_cx;
extern MemoryContext sift_refuse_watched_cx;
extern List *sift_refuse_arms;
extern List *sift_refuse_trial_refusals;
extern int	sift_refuse_trial_depth;
extern int	sift_refuse_cur_query_level;

/* emit.c */
extern const WhyLayout *sift_refuse_why_layout_for(int natts);
extern void sift_refuse_agg_report_arm(const char *name, AggRefusal why, const char *detail, bool used, double scan, double normal, const ArmPrice *a, const ArmPrice *winner);
extern void sift_refuse_agg_report(const char *name, AggRefusal why, const char *detail, bool used, double scan, double normal);
extern void sift_refuse_lookup_row(int i, const char **slug, const char **text, const char **action, bool *limit);

/* arms.c */
extern bool sift_refuse_noting_arms(void);
extern void sift_refuse_flush_trials(void);
extern ArmPrice *arm_of(const char *name);
extern void why_scope_placed(const PlannedStmt *ps);
extern void why_scope_arm(const PlannedStmt *ps);
extern bool sift_refuse_why_arms(const PlannedStmt *ps);

/* explain.c */
extern void sift_refuse_set_explain(void);
extern void sift_refuse_reset_arms_state(void);
extern MemoryContext sift_refuse_watched(void);
extern bool plan_has(const Plan *p, const List *subplans, bool (*test) (const Plan *, Oid), Oid amoid);

#endif
