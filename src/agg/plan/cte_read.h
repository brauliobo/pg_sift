/*
 * agg/plan/cte_read.h - whether planning a shared CTE inline keeps the errors of its shared copy. The copy computes every column of a row a reader takes, the inline plan only the
 * columns each reader evaluates: an expression of the body that may raise (a cast, a division) raises for the same rows both ways when every reader is an aggregate over the CTE alone
 * that takes all its rows and evaluates the column on each of them, or when the queries around the body keep all their rows and every reader computes the
 * column on each row it reads (SIFT_CTE_READERS_TAKE), in a part of its statement the planner keeps.
 */
#ifndef SIFT_AGG_PLAN_CTE_READ_H
#define SIFT_AGG_PLAN_CTE_READ_H

#include "postgres.h"

#include "nodes/parsenodes.h"

struct HTAB;

#define SIFT_CTE_READ_MAX_STEPS	4096

typedef enum SiftCteReaders
{
	SIFT_CTE_READERS_TAKE,
	SIFT_CTE_READERS_TAKE_OR_EVALUATE,
	SIFT_CTE_READERS_UNION,
	SIFT_CTE_READERS_DIMENSION
} SiftCteReaders;

/* top is the statement, owner holds cte, and max_copies caps the expanded reader count (0 omits the cap). On success copies_out receives the expanded count when capped.
 * True when the body raises nowhere but in its output columns (covered by readers) or WHERE (covered by an unconditional reader). */
extern bool sift_cte_readers_raise_alike(Query *top, const Query *owner, const CommonTableExpr *cte, struct HTAB *folded_cache, SiftCteReaders proof, int max_copies, int *copies_out, const List *safe_queries, bool force_where_raises, bool *serial_append_needed, bool *full_join_order_needed, List **mat_barriers_out, List **fence_rtes_out, List **deferred_fence_rtes_out);
/* Copy q with any RTE_CTE pointing to a pure constant VALUES CTE in outer_queries (ordered innermost-first) replaced by an RTE_VALUES for may-raise analysis */
extern Query *sift_cte_resolve_values_rtes(Query *q, const List *outer_queries);
/* True if CTE body query chk (with VALUES CTEs resolved) may raise, using chk->jointree->quals to bound targetList and havingQual */
extern bool sift_cte_body_may_raise(Query *chk);

/*
 * PostgreSQL plans the CTE inline as a sub-select (SS_process_ctes): NOT MATERIALIZED, or read once and not MATERIALIZED; not recursive, a SELECT that neither writes nor locks rows
 * anywhere below, read once or without an outer self-reference, and calls no volatile function
 */
extern bool sift_cte_inlined(const CommonTableExpr *cte);
extern bool sift_cte_union_all(const Node *n);

/* Prune unread rank inputs and return the materialized CTE filters the inliner must keep. */
extern List *sift_cte_prepare_filters(Query *q, bool prune_outputs);
/* Replace unread quiet outputs of materialized CTEs with typed NULLs when provably sound. */
extern bool sift_cte_prune_materialized_outputs(Query *q);

#endif							/* SIFT_AGG_PLAN_CTE_READ_H */
