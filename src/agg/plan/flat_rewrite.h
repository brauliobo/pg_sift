/*
 * agg/plan/flat_rewrite.h - the rewrites of a statement before it is planned that let the aggregate scan take it (agg/plan/flat_rewrite.c, agg/plan/invert.c, agg/plan/left_partials.c)
 */
#ifndef SIFT_AGG_PLAN_FLAT_REWRITE_H
#define SIFT_AGG_PLAN_FLAT_REWRITE_H

#include "nodes/bitmapset.h"
#include "nodes/parsenodes.h"

/* in place, at every level: collapse contiguous runs of homogeneous same-key constant OR equalities into = ANY(...) (agg/plan/prednorm.c) */
extern bool sift_agg_query_has_or(const Query *q);
extern void sift_agg_normalize_or_membership(Query *q);

/* in place, at every level of a SELECT: the LEFT JOIN LATERAL (.. LIMIT 1) that nothing reads is its left side */
extern void sift_agg_drop_unused_laterals(Query *q);

/* in place, at every level: GROUP BY GROUPING SETS of one non-empty set that no GROUPING() reads is that GROUP BY (agg/plan/gsets.c) */
extern void sift_agg_plain_grouping_sets(Query *q);
/* in place, across CTEs and subqueries: prune grouping sets whose omitted grouping key is strictly demanded non-NULL by every consumer (agg/plan/gsets.c) */
extern bool sift_agg_prune_grouping_sets(Query *q);
/* agg/plan/gsets_safe.c: HAVING and bounded-arithmetic soundness proofs for GROUPING SETS pruning */
extern bool sift_gset_having_safe(const Query *q);
extern Node *sift_gset_strip_bounded_arith(Query *q, Node *n);

/*
 * The rewrites the caller plans against the statement as written; whether the statement has one. The HAVING conditions of the rows moved to WHERE and the
 * WHERE conditions of the groups to HAVING, the plan
 * taken whenever it runs the aggregate scan (the rows form reads less in every shape measured, where the estimates may say otherwise) ...
 */
extern bool sift_agg_having_to_where(Query *q);
extern bool sift_agg_having_filter_push(Query *q);
extern bool sift_agg_distinct_key_presence(Query *q);

/* ... a one-row sub-select without FROM joined LATERAL, its columns made the expressions it computes, or the outputs that may raise of one with FROM computed by the query, taken the same way ... */
extern bool sift_agg_inline_laterals(Query *q);

extern bool sift_agg_inline_mappings(Query *q);
extern bool sift_agg_place_dimension_unnests(Query *q);

/* ... a <> ALL (SELECT ..) sub-select made NOT (x = ANY (SELECT ..)) or NOT EXISTS (when correlated and non-nullable) (agg/plan/all_rewrite.c) */
extern bool sift_agg_all_sublink_rewrite(Query *q);

/* ... a scalar sub-select of one aggregate, an EXISTS or a LATERAL sub-select of aggregates tied to the query by equalities of columns made a join to the table grouped by them, taken when it costs less */
extern bool sift_agg_flat_decorrelate(Query *q);

/* ... the count of the parents that have (or lack) a child of a unique key counted as the distinct keys of the children, taken when it costs less */
extern bool sift_agg_invert_parents(Query *q);

/* ... and the aggregates of a LEFT JOIN of a sub-select grouped by the keys of the left side taken over the sub-select grouped by its keys first (agg/plan/left_partials.c), taken when it costs less */
extern bool sift_agg_left_join_partials(Query *q);

/* A sum of a numeric column times a value asked once becomes the sum of the column times that value. */
extern bool sift_agg_factor_constants(Query *q);

/*
 * lateral_inline.c, for agg/plan/lateral_union.c: may the columns raising (attnos) of the LATERAL entry rti move to where q reads them: the lateral is joined to the one table of a
 * grouped q for every row of it, no condition reads them and a key or an aggregate of every row does, so both plans evaluate them for the same rows
 */
extern bool sift_agg_lateral_raising_ok(Query *q, Index rti, Bitmapset *raising);

/* flat_rewrite.c, for agg/plan/invert.c: a query of one table whose rows only its WHERE and GROUP BY pick, whose WHERE cannot raise */
extern bool sift_agg_one_table(const Query *s);
/* the WHERE of s split into the equalities that tie it to the query a level up and the rest, which reads only its table */
extern bool sift_agg_split_ties(const Query *s, List **eqs, List **rest);
/* `table.column = outer column` of one type, by the equality that groups the type (in: the column of the table, out: the outer one) */
extern bool sift_agg_key_equality(Node *c, Var **in, Var **out);
/* the expression with the columns of the grouping entry of 18 as the expressions they group by (in a sub-select of it too), as 17 parses it */
extern Node *sift_agg_ungroup_expr(Query *q, Node *n);
/* the expressions of the grouping entry of 18, NULL for none */
extern List **sift_agg_group_exprs(const Query *q);
/* add added to varnullingrels of every Var referencing target_rti across q (including JoinExpr->quals, joinaliasvars, SubLinks, and RTE_SUBQUERY) */
extern void sift_agg_add_nulling_relids(Query *q, Index target_rti, Bitmapset *added);

#endif							/* SIFT_AGG_PLAN_FLAT_REWRITE_H */
