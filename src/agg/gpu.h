/*
 * agg/gpu.h - Sift Aggregate asks the device for the parts it can read (agg/gpu/scan.h) before the CPU scans the rest.
 */
#ifndef SIFT_AGG_GPU_H
#define SIFT_AGG_GPU_H

#include "commands/explain.h"

#include "agg/engine.h"

/* What the device took: the run it made (NULL when the query has no shape for the device) and the generations of the parts the CPU scan leaves out, ascending */
typedef struct SiftAggGpu
{
	struct SiftGpuRun *run;
	uint64	   *skip;
	int			nskip;
	const struct SiftScanRowMask *cpu_rows;
} SiftAggGpu;

/* The lines of EXPLAIN; nothing when the device was not asked */
extern void sift_agg_gpu_explain(const SiftAggGpu *gpu, ExplainState *es);

#endif							/* SIFT_AGG_GPU_H */
