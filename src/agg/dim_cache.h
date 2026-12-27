/*
 * agg/dim_cache.h - the dimension of a star join kept for the next statement (agg/star/star.h).
 *
 * A dimension is the rows of a plain scan of a table that keeps a key journal (col/am/conn_route.h: a parent of a connection, of either format). The tables of a statement are kept, backend
 * local, under the budget of core/cachebudget.h. A later statement reads one as it is when the journal vouches for its snapshot, and no row was inserted into the table and no key changed in it
 * since the horizon the table was read under (the protocol of col/f1/conn/conn.h, taken before the read and asked again after it). Any change, committed or not, the statement's own included,
 * makes the next statement read the plan again. What the plan reads is part of what an entry stands for: the table, the user, the columns and the filters of the scan.
 * Row level security and mutable expressions preclude caching. A plain scan must have no parameters. A keyed dimension keeps individual results of a
 * LIMIT 1 index scan, whose parameters are all bound by the lookup's nested loop.
 */
#ifndef SIFT_AGG_DIM_CACHE_H
#define SIFT_AGG_DIM_CACHE_H

#include "postgres.h"

#include "executor/executor.h"

#include "agg/ext.h"

typedef struct SiftDimTry SiftDimTry;
typedef struct SiftKeyedDim SiftKeyedDim;

extern char *sift_dimcache_keyed_identity(const PlanState *scan, const List *params);

#endif							/* SIFT_AGG_DIM_CACHE_H */
