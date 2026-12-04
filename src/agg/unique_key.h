/*
 * agg/unique_key.h - whether a unique index of a table holds only given columns
 */
#ifndef SIFT_AGG_UNIQUE_KEY_H
#define SIFT_AGG_UNIQUE_KEY_H

#include "postgres.h"

#include "nodes/pathnodes.h"
#include "nodes/pg_list.h"

extern bool sift_agg_att_not_null(Oid relid, int att);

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
} SiftAggKey;

/* the key expr compared by the default equality of its type, as the lookups of a join compare it (bytes for a text) */
extern SiftAggKey sift_agg_key_default(const Node *expr, Oid collid);

/*
 * does a usable unique index of the table hold only keys (nkey compared with `=`, then nord of an ORDER BY, NOT NULL columns where the index holds them: it takes NULLs
 * for different)? A key is a column or an expression of the table as range table entry varno; an expression matches an expression of the index by its tree. Then a row
 * is the only one with its values of them.
 */
extern bool sift_agg_unique_key(Oid relid, Index varno, int nkey, int nord, const SiftAggKey *keys);

/*
 * does a unique index of base relation rel the planner may use hold only keys (columns or expressions of rel; a NULL expr: none) and columns its conditions pin to one non-NULL constant or parameter with
 * an equality of the index? A partial index counts when its conditions imply its predicate. Then a row of rel is the only one with its values of the keys.
 */
extern bool sift_agg_rel_unique_on(const RelOptInfo *rel, int n, const SiftAggKey *keys);

#endif							/* SIFT_AGG_UNIQUE_KEY_H */
