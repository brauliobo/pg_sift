#ifndef SIFT_TABLE_UTILITY_VALIDATE_H
#define SIFT_TABLE_UTILITY_VALIDATE_H

#include "access/tableam.h"
#include "nodes/execnodes.h"

typedef struct SiftConcurrentValidation
{
	struct SiftConcurrentValidation *outer;
	List	   *builds;
	Relation	heap;
	const TableAmRoutine *heapam;
#ifdef SIFT_TESTING
	uint64		blocks;
	uint64		scans;
#endif
} SiftConcurrentValidation;

extern void sift_concurrent_validation_begin(SiftConcurrentValidation *validation);
extern void sift_concurrent_validation_end(SiftConcurrentValidation *validation);
extern void sift_concurrent_validation_remember(Relation index, Snapshot build);
extern bool sift_concurrent_validation_start(Relation heap, Relation index);
extern void sift_concurrent_validation_arm(Relation heap, Relation index);

#endif
