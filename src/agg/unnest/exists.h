/*
 * agg/unnest/exists.h - tests of the elements of an array column of the fact table as part of the aggregate scan of an unnest (col/f2/agg/unnest/run.c): WHERE [NOT] EXISTS (SELECT 1 FROM
 * jsonb_to_recordset(col) AS i(c1 t1, ..) WHERE <quals of the element>), the same inside an aggregate's FILTER, jsonb_path_exists and containment (agg/unnest/path.h). The quals of the element are
 * decided on the leaves of the elements, all on the same element, with the comparisons of an element with a column of its row; the result is a boolean of the row, which the WHERE keeps or a FILTER
 * reads as the virtual column SIFT_AGG_XFLAG_VATT + the test, with no document read. PostgreSQL keeps an EXISTS as a correlated sub-plan (it has no equality to make a semi join of); its sub-select is
 * read from the root the sub-plan was planned under.
 *
 * Other quals of the table are those of any unnest (agg/unnest/plan.c); keys and aggregates name columns of the table only (the element has no name outside the test).
 */
#ifndef SIFT_AGG_UNNEST_EXISTS_H
#define SIFT_AGG_UNNEST_EXISTS_H

#include "postgres.h"

#include "nodes/pathnodes.h"

#include "agg/plan/int.h"
#include "agg/plan/unnest.h"
#include "agg/unnest/jsonb.h"

/* The arrays whose elements the tests of a plan read: rte[s] is stream s of its Ext (sift_agg_ext_stream), the first nfixed of them the plan's own (a lateral relation's), which no test joins */
typedef struct SiftAggTestStreams
{
	int			n;
	int			nfixed;
	SiftAggElemRte rte[SIFT_AGG_XSTREAMS];
} SiftAggTestStreams;

/*
 * The tests among the quals of the table, the FILTERs of a statement whose lateral relation p seeded (own, its stream 0) and the splits of its join (SiftAggExistsSplit): each reads a stream of
 * its own after it, its flags the columns of the pairs of its row. When one of them is no test the scan decides, there are none: such a clause stays the table's, which the compile of the statement takes or refuses
 */
extern void sift_agg_unnest_tests_beside(AggPlan *p, const SiftAggElemRte *own, RelOptInfo *out, GroupPathExtraData *extra, const List *splits);
/* Element column resolution and residual compilation for EXISTS (LATERAL ... JOIN ...) beside an outer unnest (test_dim.c). */
struct SiftAggJoinShape;
extern bool sift_agg_unnest_test_elem_col(const AggPlan *p, int dim, const Var *v, SiftAggCol *out);
extern bool sift_agg_unnest_seed_test_dims(AggPlan *p, const struct SiftAggJoinShape *sh);
extern bool sift_agg_unnest_test_info(const AggPlan *p, int at, bool by_dim, RelOptInfo **elem_rel, const int **elem_map, int *stream, const void **td, List ***tq);
/* The tests of the quals of the table and of the FILTERs of the statement p is bound to, seeded as the streams of an unnest of the rows (SiftAggExt.row_tests): p->xseed stays NULL when
 * the statement has none; false when one is not a test the scan decides */
extern bool sift_agg_unnest_tests_seed(AggPlan *p, GroupPathExtraData *extra, const List *splits);
/* The flag of the test of the split EXISTS sp with the constant value (the virtual attribute SIFT_AGG_XFLAG_VATT + it); -1: the plan has none */
extern int	sift_agg_unnest_split_flag(const AggPlan *p, const SubPlan *sp, const Const *value);
/* The tests of sift_agg_unnest_tests_seed when the statement has some the scan decides; false, with no Ext, otherwise. A plan so seeded compiles with sift_agg_unnest_exists_compile, and
 * its scan costs sift_agg_unnest_exists_cost more: the operators its tests take for each row of the table the scan reads (sift_agg_unnest_read_share) */
extern bool sift_agg_unnest_exists_seed(AggPlan *p, GroupPathExtraData *extra);
extern bool sift_agg_unnest_exists_compile(AggPlan *p, GroupPathExtraData *extra, List *group_exprs);
extern Cost sift_agg_unnest_exists_cost(const AggPlan *p);
/* A column the scan of an unnest matches rows on (a key of a join, the member of a scope, an input of the residual of a join) is of a native class and no numeric: the NaN of a numeric
 * matches no row there, where PostgreSQL matches NaN = NaN, so such a statement keeps the normal plan */
extern bool sift_agg_unnest_match_type(Oid typid);
/* The path of the scan of the statement over one table when a qual of the table or a FILTER is such a test; nothing when the statement is not of that shape */
extern void sift_agg_unnest_exists_paths(PlannerInfo *root, RelOptInfo *rel, RelOptInfo *out, GroupPathExtraData *extra, List *group_exprs);
/* Move adopted EXISTS InitPlans from ext->test_inits onto root->init_plans and clear ext->test_inits. */
extern void sift_agg_exists_adopt_inits(PlannerInfo *root, SiftAggExt *ext);

#endif							/* SIFT_AGG_UNNEST_EXISTS_H */
