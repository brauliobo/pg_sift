/*
 * agg/star/first_row.h - the fact rows PostgreSQL's plan of a star join reads when a dimension of an inner or semi join has no row (SiftAggExt.empty_reads): none, every one (the scan reads
 * them and drops each at the empty dimension), or those up to the first its quals keep, which a hash join reads before it builds its table: the quals of the fact table raise on them as there.
 */
#ifndef SIFT_AGG_STAR_FIRST_ROW_H
#define SIFT_AGG_STAR_FIRST_ROW_H

#include "postgres.h"

#include "executor/executor.h"

#include "agg/ext.h"
#include "agg/star/run.h"

/* The node (its sub-plans run the quals) and the table of the fact rows; the quals are compiled the first time a pass reads them */
typedef struct SiftAggFirstRow
{
	PlanState  *ps;
	Relation	heap;
	ExprState  *qual;
} SiftAggFirstRow;

/* A pass a dimension of no row empties: SSO_SCAN where PostgreSQL reads every fact row, else SSO_EMPTY once the rows it reads (none, or up to the first its quals keep) are tested */
extern SiftStarOpen sift_agg_first_row_open(const SiftAggExt *x, SiftAggFirstRow *f);

#endif							/* SIFT_AGG_STAR_FIRST_ROW_H */
