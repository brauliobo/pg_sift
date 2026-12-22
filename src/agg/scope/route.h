/*
 * agg/scope/route.h - the scope route of a scan of Sift Aggregate: a dimension of its join is the pairs relation of a scope of the scanned index, joined by the declared member column with its
 * scope key bound, so the summary of the scope names the granules that may hold a fact of the keys and the scan reads no other (SiftScopeOps.build_router). The join itself still runs as the
 * planner made it (an inner join once for each pair of the member, a semi join once), beside a star, an unnest, grouping sets or the arms of a two-level aggregate: the route only prunes.
 */
#ifndef SIFT_AGG_SCOPE_ROUTE_H
#define SIFT_AGG_SCOPE_ROUTE_H

#include "postgres.h"

#include "commands/explain.h"
#include "nodes/execnodes.h"

#include "agg/engine.h"

struct AggPlan;
struct SiftAggScanSrc;
struct SiftAggStarRun;
struct SiftScopeRouter;
struct SiftStoreOps;

typedef struct SiftAggScopeRoute
{
	Oid			summary_oid;
	int			ord;			/* the scope of the index whose summary routes the scan */
	Expr	   *keys;			/* the key the statement binds the pairs to, or an array of keys: integers */
	int			dim;
	bool		joined;
	bool		once;			/* a semi join: a fact counts once, whatever the pairs of its member */
	int			member_col;		/* the planner's: 1-based index column of the member (not packed) */
	double		share;			/* the planner's: kept granule share; < 0 before computed */
	const char *why;			/* the planner's: why the route keeps every granule (not packed) */
	const struct SiftScopeRouter *router;	/* the run's: NULL when the summary cannot route */
	Oid			active_summary_oid;	/* the run's: sibling summary that built router (InvalidOid: summary_oid) */
	int			active_ord;
	int64		kept;
	int64		total;
	struct SiftAggScopeRoute *next; /* additional scope routes to intersect with this route */
} SiftAggScopeRoute;

/* route_plan.c: the route of p->spec from a dimension of its join that is the pairs of a scope of p->index (NULL: none) */
extern void sift_agg_scope_route_attach(struct AggPlan *p);
extern void sift_agg_scope_route_price(struct AggPlan *p, double input_rows);
extern double sift_agg_scope_route_share_summary(const struct SiftStoreOps *ops, Oid relid, bool is_table, Oid summary_oid, int ord, const Expr *keys, int member_col, double join_share);
extern double sift_agg_scope_plan_route_share(const struct AggPlan *p, double join_share);
/* EXPLAIN (SIFT): why the last share sift_agg_scope_route_share_summary priced keeps every granule (NULL: it cuts them) */
extern List *sift_agg_scope_route_pack(const SiftAggScopeRoute *r);
extern SiftAggScopeRoute *sift_agg_scope_route_unpack(const List *l);

/* route.c: the router of the keys an expression of the run gives (one integer or an array of them) for scope ord of index, in cx; NULL when the summary cannot route */
extern void sift_agg_scope_route_free(SiftAggScopeRoute *r);
extern bool sift_agg_scope_route_same(const SiftAggScopeRoute *a, const SiftAggScopeRoute *b);
extern int sift_agg_route_keys(Oid type, Datum value, int64 *stack, int capacity, int64 **out);
extern const struct SiftScopeRouter *sift_agg_scope_route_build(const struct SiftStoreOps *ops, Relation index, Oid summary_oid, int ord, ExprState *keys, ExprContext *econtext, Snapshot snap,
															  MemoryContext cx);
extern bool sift_agg_defer_route_init;
extern void sift_agg_scope_route_begin(SiftAggSpec *spec, PlanState *ps, int eflags);
extern void sift_agg_scope_route_bind_star(SiftAggSpec *spec, struct SiftAggScanSrc *sources, int nsources,
										   struct SiftAggStarRun *star, Snapshot snap, MemoryContext cx);
extern void sift_agg_scope_route_clear_star(SiftAggSpec *spec, struct SiftAggScanSrc *sources, int nsources);
extern bool sift_agg_scope_routers_equal(const struct SiftAggScanSrc *a, const struct SiftAggScanSrc *b);
/* the router of the scan of spec: of its scope conjunct (agg/scope/marker.h), else of its route; NULL: every granule */
extern const struct SiftScopeRouter *sift_agg_scope_router(const SiftAggSpec *spec);
extern void sift_agg_scope_route_explain(const SiftAggScopeRoute *r, Oid indexoid, ExplainState *es);

/* path.c: detach/reattach scope summary paths around Sift Aggregate path generation so they can embed a cheaper Sift Aggregate fallback child */
extern List *sift_agg_scope_detach_summary_paths(RelOptInfo *out, const RelOptInfo **prev_skip_out);
extern void sift_agg_scope_reattach_summary_paths(PlannerInfo *root, RelOptInfo *out, List *detached, const RelOptInfo *prev_skip_out);
extern void sift_agg_scope_restore_skip_preagg(const RelOptInfo *prev_skip_out);
extern bool sift_agg_scope_out_has_summary_path(const RelOptInfo *out);

#endif							/* SIFT_AGG_SCOPE_ROUTE_H */
