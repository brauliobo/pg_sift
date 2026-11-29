/*
 * col/v1_engine/gorder_walk.h - ORDER BY k0 [, k1 ..] LIMIT n OFFSET m of one Format 1 index answered by the global order of k0 (gorder_cursor.h): the cut takes the front of the OFFSET off the
 * order, the walk reads the rest a group of ties of k0 at a time. A group wholly before the OFFSET is counted, its rows not read (the tie order within it decides nothing); the rows of the
 * groups after are the winners, with the keys after the first. A row live on a page every snapshot sees has those keys, and the columns of the conditions of the query, read from its unit
 * when the group is large enough to pay for the units; any other row is the heap's.
 */
#ifndef SIFT_COL_V1_ENGINE_GORDER_WALK_H
#define SIFT_COL_V1_ENGINE_GORDER_WALK_H

#include "postgres.h"

#include "nodes/pg_list.h"
#include "utils/relcache.h"
#include "utils/snapshot.h"

#include "agg/engine.h"
#include "col/v1_engine/gorder_cursor.h"

/* The sort of a Top-N over the columns of an index */
typedef struct SiftV1GWalkShape
{
	int			nkeys;
	const SiftAggCol *key;		/* the columns of the index the rows are given with */
	int			lead;			/* the first sort key: the one whose global order is walked */
	Oid			collid;			/* its collation, for a text key */
	bool		desc;
	bool		nulls_first;
	bool		ties;			/* the rows that tie on the first key are all read (more sort keys, or WITH TIES): else any of them will do */
	uint64		rows;			/* OFFSET + LIMIT */
	uint64		skip;			/* the OFFSET rows the caller passes over: the walk counts those it can (SiftV1GWinners.skipped) */
	const List *clauses;		/* the conditions of the query, over the Vars of relid (NIL: none) */
	Index		relid;
} SiftV1GWalkShape;

/* The rows of the walk after the ones it passed over: the Datums of their keys (nkeys a row, in the order of the shape's) and their heap addresses */
typedef struct SiftV1GWinners
{
	int			nkeys;
	uint32		n;
	uint32		room;
	uint64		skipped;		/* the first rows of the order passed over before the winners */
	Datum	   *val;
	bool	   *nul;
	uint64	   *tid;
	uint64		examined;		/* the entries of the order read */
	uint64		fetched;		/* the heap rows read */
} SiftV1GWinners;

/* Estimated entries read when the plain or pinned group order can answer the Top-N at selectivity sel, else -1 */
extern double sift_v1_gwalk_rows(const SiftV1GWalkShape *sh, Relation heap, Relation index, const List *indexqual, double sel);

/* The winners of the order, as the snapshot sees them, in cx; false: the order cannot answer (a key or a condition it cannot read, a segment without the order, a walk past its budget) */
extern bool sift_v1_gwalk(MemoryContext cx, const SiftV1GWalkShape *sh, Relation heap, Relation index, Snapshot snap, SiftV1GOrdKeep *keep, SiftV1GWinners *w);

#endif							/* SIFT_COL_V1_ENGINE_GORDER_WALK_H */
