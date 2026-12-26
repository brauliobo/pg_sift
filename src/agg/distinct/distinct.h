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

extern void sift_dkey_null(SiftDistinctKey *k);
extern void sift_dkey_i64(SiftDistinctKey *k, int64 v);
/* -0 equals 0 and every NaN equals every NaN, as float8 does in a comparison */
extern void sift_dkey_f64(SiftDistinctKey *k, double v);
extern void sift_dkey_bytes(SiftDistinctKey *k, const void *p, uint32 len);
/* A value of a type the set takes as datums (sift_dkey_datum_type): bytes that are equal exactly when the values are, a numeric without the trailing zeros of its scale (1.0 is 1.00) */
extern bool sift_dkey_datum_type(Oid typid);
extern void sift_dkey_datum(SiftDistinctKey *k, Oid typid, Datum d);
/* The value of a row of a vector (SVEC_I32, SVEC_I64, SVEC_NUM64, SVEC_BOOL, SVEC_F64, SVEC_UUID, SVEC_STRVIEW, SVEC_DICT32 whose dict is a SiftKeyDict / SiftGranuleDict, SVEC_DATUM of a
 * sift_dkey_datum_type; slab is the base for long string offsets, or NULL for pointers); a NULL is sift_dkey_null */
extern void sift_dkey_vec(SiftDistinctKey *k, const SiftVec *v, uint32 row, const char *slab);

#endif							/* SIFT_AGG_DISTINCT_DISTINCT_H */
