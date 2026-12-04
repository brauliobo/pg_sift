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
 * does a usable unique index of the table hold only columns among atts (nkey compared with `=`, then nord of an ORDER BY, NOT NULL where the index
 * holds them: it takes NULLs for different)? Then a row is the only one with its values of them. *cols, when given, gets the columns of that index.
 */
extern bool sift_agg_unique_key(Oid relid, int nkey, int nord, const int *atts, List **cols);

/*
 * does a unique index of base relation rel the planner may use hold only columns among atts (compared with `=`) and columns its conditions pin to one non-NULL constant or parameter with
 * an equality of the index? A partial index counts when its conditions imply its predicate. Then a row of rel is the only one with its values of atts.
 */
extern bool sift_agg_rel_unique_on(const RelOptInfo *rel, int n, const AttrNumber *atts);

#endif							/* SIFT_AGG_UNIQUE_KEY_H */
