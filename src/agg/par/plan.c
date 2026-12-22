/*
 * agg/par/plan.c - the planner side of the parallel Sift Aggregate: which strategy of agg/par/par.h a query gets, from numbers only (the rule is a function of its input, so a test states it), and (PostgreSQL
 * only) the Gather path that wraps the parallel-aware custom path.
 *
 * Serial when anything that makes a parallel plan unsafe or not worth its launch is true: sift.parallel_scan off, no workers, row security, a target or qual that is
 * not parallel safe, a float sum under sift.agg_exact_float (the order of the additions is the answer), or too few granules to share with workers.
 * The cost model picks the number of workers within the granule budget and the groups pick the strategy.
 */
#include "core/host.h"

#include "agg/par/par.h"

/* why the input keeps the query serial whatever the workers would cost (NULL: nothing does); no workers asked for is no rule of the query's */
static const char *
serial_gate(const SiftAggParInput *in)
{
	if (!in->parallel_scan)
		return "sift.parallel_scan is off";
	if (in->has_rls)
		return "row security applies to its table";
	if (in->hazard != NULL)
		return in->hazard;
	if (in->exact_float && in->float_sum_avg)
		return "sift.agg_exact_float adds a float sum in the order of the rows";
	return NULL;
}

SiftAggParStrategy
sift_agg_par_choose_strategy(const SiftAggParInput *in, int *nworkers, const char **why)
{
	const int	workers = in->force ? in->max_workers : (int) Min((double) in->max_workers, in->granule_workers);
	int			w;
	double		ring_bytes;

	*nworkers = 0;
	*why = NULL;
	if (in->max_workers <= 0 || (*why = serial_gate(in)) != NULL)
		return SAGG_P_SERIAL;
	if (workers < 1 || (w = in->force ? workers : in->cost_workers(in->cost_arg, workers)) <= 0)
	{
		*why = workers < 1 ? "it reads too few granules to share with workers" : "the cost model expects the workers to take longer than one process";
		return SAGG_P_SERIAL;
	}
	*nworkers = Min(Min(w, workers), SIFT_RADIX_MAX_WORKERS - 1);
	if (in->has_distinct)
		return in->nkeys == 0 && in->nsets == 0 ? SAGG_P_RADIX_UNGROUPED_DIST : SAGG_P_RADIX_GROUPED;
	ring_bytes = in->est_groups * (double) *nworkers * in->state_bytes;
	if (in->est_groups <= (double) sift_agg_par_two_stage_cap(*nworkers) && in->est_groups * (double) *nworkers <= in->est_rows * SIFT_PAR_TWO_STAGE_MERGE_RATIO &&
		ring_bytes <= in->hash_limit * 0.5)
		return SAGG_P_TWO_STAGE;
	return SAGG_P_RADIX_GROUPED;
}
