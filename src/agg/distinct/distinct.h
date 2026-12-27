/*
 * agg/distinct/distinct.h - exact COUNT(DISTINCT) of any width in Sift Aggregate (EXT-23): text, varchar, bytea, uuid, numeric and tuples of columns, in one hash set of exact key bytes, with no 64-bit cap and
 * no hash standing for a value (two keys are equal only when their bytes are).
 *
 * A key is the bytes of the value, or of the columns of a COUNT(DISTINCT (a, b, ..)) row encoded by SiftDistinctKey so that two rows give the same bytes only when every column is equal (a NULL equals
 * a NULL, as in the comparison of two rows). The set is an open-addressing table over a chunked bump arena that holds the key bytes once; the slot of a key (the group, and the aggregate when a
 * query has several COUNT(DISTINCT)) is part of its identity and has its own count. The bytes the set holds are counted exactly (arena, table, counts) and held to budget_bytes: when the next insert
 * would pass it, the keys of all but one hash partition (16..256, as many as their buffers take half the budget) leave for temporary files and the rows of those partitions go straight to them; a second overflow sends the
 * resident partition away too. sift_distinct_finish reads each partition back through a set of its own (a different hash at each level, so that a partition that is still too large splits again), and
 * adds its counts: the answer equals that of PostgreSQL's sort-and-compare whatever the budget. Past SIFT_DISTINCT_MAX_LEVEL levels a set stops spilling (its keys would have to collide in six
 * independent hashes).
 */
#ifndef SIFT_AGG_DISTINCT_DISTINCT_H
#define SIFT_AGG_DISTINCT_DISTINCT_H

#include "core/host.h"

#include "agg/vec.h"
#include "agg/batch.h"
#include "agg/bytes.h"

#define SIFT_DISTINCT_MAX_LEVEL		6

typedef struct SiftDistinctStats
{
	uint64		adds;			/* rows offered */
	uint64		spilled_records;
	uint64		spilled_bytes;
	uint32		passes;			/* partitions read back */
	uint32		max_level;		/* 0: no spill; 1: one level of partitions; more: a partition split again */
	uint64		peak_bytes;		/* the most bytes any set held at once */
} SiftDistinctStats;

typedef struct SiftDistinct SiftDistinct;

/* The key of a row of several columns */
typedef SiftBytes SiftDistinctKey;

#endif							/* SIFT_AGG_DISTINCT_DISTINCT_H */
