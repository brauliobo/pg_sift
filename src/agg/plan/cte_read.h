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

#endif							/* SIFT_AGG_PLAN_CTE_READ_H */
