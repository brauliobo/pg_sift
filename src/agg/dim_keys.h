/*
 * agg/dim_keys.h - a dimension of a join of Sift Aggregate read through its own index by the keys the fact table lets through. When the fact table's filter is a list of constants on the
 * column a dimension is joined by (fact.col IN (...)), no fact row outside the list reaches the join, so no row of the dimension outside it can match one: the plan of the dimension is
 * PostgreSQL's own plan of the relation with that list as one more condition on the key, which an index on the key answers by one probe a key instead of a read of the whole table. It is
 * offered for the joins that keep only the dimension rows a fact row matches (inner, left, semi and anti) and priced by the B-tree entries it reads.
 * An unanalyzed non-unique key uses a bounded sample of those entries.
 *
 * The keys may also be those of another dimension: a fact row that an inner or semi join of a table on fact.col keeps has a key of that table, so a dimension joined on the same column is read
 * by the keys the other table holds under its own conditions, ARRAY(SELECT key FROM other WHERE ...), an initplan PostgreSQL runs once before the node reads the dimension.
 */
#ifndef SIFT_AGG_DIM_KEYS_H
#define SIFT_AGG_DIM_KEYS_H

#include "postgres.h"

#include "nodes/pathnodes.h"

#include "agg/star/star.h"

struct SiftAggExt;
struct SiftAggJoinShape;

/*
 * The plan the join reads dimension dim with: its cheapest plan that the process of the scan runs alone (no Gather), or the cheaper plan that probes it by the constant keys of
 * the fact table's filter. probe_attno[k] is the fact column (0: none) the column key[k] of the dimension is joined to. dim is a relation of the statement, not a join of relations.
 */
extern Path *sift_agg_dim_path(PlannerInfo *root, const RelOptInfo *fact, RelOptInfo *dim, SiftAggJoinMode mode, int nkeys, const AttrNumber *probe_attno, const Var *const *key);

/*
 * The plans of joinrel, the join of the relations of the plans a and b of two dimensions, that take no parameter: PostgreSQL's own and, when the two join as an inner join (inner; a semi
 * one joins as the distinct keys of its rows, which only PostgreSQL's plans give), the nested loops of one plan over the other or over a plan of the other's relation that probes its index by
 * the columns of the first (the keys of the rows one keeps), which PostgreSQL drops when it prices the pages of the probes as read from disk
 */
extern List *sift_agg_dim_join_paths(PlannerInfo *root, RelOptInfo *joinrel, Path *a, Path *b, bool inner);

/* The plan of each dimension of the join of a single key that is cheaper read by the keys of another dimension (the header): the dimensions planned (sift_agg_dim_path) are the input */
extern void sift_agg_dim_keys_join(PlannerInfo *root, struct SiftAggJoinShape *sh);

/* the initplans of the keys that the plans of the dimensions of a node read (sift_agg_dim_keys_join), made when the node is planned */
extern void sift_agg_dim_keys_plan(PlannerInfo *root, const List *dim_paths);

/* filter semi-join dim child plans by constant = / = ANY restrictions on the matching fact key */
extern void sift_agg_dim_keys_filter(PlannerInfo *root, Oid fact_oid, const struct SiftAggExt *x, List *custom_plans);

#endif							/* SIFT_AGG_DIM_KEYS_H */
