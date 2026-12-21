/*
 * agg/unique_key.h - whether a unique index of a table holds only given columns
 */
#ifndef SIFT_AGG_UNIQUE_KEY_H
#define SIFT_AGG_UNIQUE_KEY_H

#include "postgres.h"

#include "nodes/pathnodes.h"
#include "nodes/pg_list.h"

extern bool sift_agg_att_not_null(Oid relid, int att);
extern bool sift_agg_var_nonnull(PlannerInfo *root, const RelOptInfo *rel, const Var *v);

/*
 * a key of a unique test: a column or an expression of the table, and the equality the statement compares it with (opno, under collid). The index
 * proves the key only when that equality is one of its column's: a btree equality of its operator family, under its collation, none, or a deterministic
 * one (whose equal values are equal under any collation); a coarser equality (a nondeterministic collation) matches several rows of a unique column.
 */
typedef struct SiftAggKey
{
	const Node *expr;
	Oid			opno;
	Oid			collid;
	bool		null_safe;
} SiftAggKey;

/*
 * does a usable unique index of the table hold only keys (nkey compared with `=`, then nord of an ORDER BY, NOT NULL columns where the index holds them: it takes NULLs
 * for different)? A key is a column or an expression of the table as range table entry varno; an expression matches an expression of the index by its tree. Then a row
 * is the only one with its values of them.
 */
extern bool sift_agg_unique_key(Oid relid, Index varno, int nkey, int nord, const SiftAggKey *keys);

extern bool sift_agg_unique_column(Oid relid, AttrNumber attno, Oid opno);

#define SIFT_AGG_UNIQUE_KEYS	32

/*
 * the same for the rows of the table quals keep (conditions of range table entry varno): a column or an expression of it one of them ties to a non-NULL constant with an equality is a key
 * too, and a partial index counts when quals imply its predicate
 */
extern bool sift_agg_unique_key_under(Oid relid, Index varno, int nkey, const SiftAggKey *keys, const List *quals);

/*
 * does a unique index of base relation rel the planner may use hold only keys (columns or expressions of rel; a NULL expr: none) and columns its conditions pin to one non-NULL constant or parameter with
 * an equality of the index? A partial index counts when its conditions imply its predicate. Then a row of rel is the only one with its values of the keys.
 */
extern bool sift_agg_rel_unique_on(const RelOptInfo *rel, int n, const SiftAggKey *keys);

/* the sub-select gives one row at most whatever the data: one without FROM (the planner reads it from an RTE_RESULT), aggregates of no group, or a table read by equalities to constants
 * that hold a whole unique key */
extern bool sift_agg_query_one_row_at_most(const Query *q);

/* base relation rel has a constant col = ANY(array) clause that, with any pinned equality columns, covers a usable unique index; when max_rows != NULL, sets it to the tightest non-NULL element count */
extern bool sift_agg_rel_unique_in_bound(const RelOptInfo *rel, uint32 *max_rows);

#endif							/* SIFT_AGG_UNIQUE_KEY_H */
