/*
 * agg/source_quals.h - the WHERE quals of an operator that reads the batches of a source (SiftAggSource): the clauses the machine of agg/vexpr/vexpr.h compiles go to the source, and the
 * clauses over text columns, which the machine does not run, narrow each batch the source gives back (the batch quals of agg/qual/bqual.h). The operator opens the source with the machine
 * program and puts the source over the text quals.
 */
#ifndef SIFT_AGG_SOURCE_QUALS_H
#define SIFT_AGG_SOURCE_QUALS_H

#include "agg/vexpr.h"

typedef struct SiftAggSplitQuals
{
	SiftAggVexpr machine;		/* the clauses the machine runs, over the columns of the input */
	bool		has_machine;
	List	   *text;			/* the clauses over text columns, as Vars of varno SIFT_AGG_BQ_RELID */
} SiftAggSplitQuals;

#endif							/* SIFT_AGG_SOURCE_QUALS_H */
