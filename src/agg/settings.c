/*
 * agg/settings.c - sift.enable_agg and sift.agg_exact_float, which every aggregate scan reads, and the testing setting sift.agg_force
 */
#include "postgres.h"

#include "utils/guc.h"

#include "agg/settings.h"

bool		sift_enable_agg = true;
bool		sift_enable_dim_cache = true;
bool		sift_agg_exact_float = false;
bool		sift_agg_force = false;

#define FORCE_SCALE	1e-6

Cost
sift_agg_forced(Cost c)
{
	return sift_agg_force ? c * FORCE_SCALE : c;
}

Cost
sift_agg_unforced(Cost c)
{
	return sift_agg_force ? c / FORCE_SCALE : c;
}

void
sift_agg_force_price(Path *p)
{
	p->startup_cost = sift_agg_forced(p->startup_cost);
	p->total_cost = sift_agg_forced(p->total_cost);
}

void
sift_agg_define_gucs(void)
{
	DefineCustomBoolVariable("sift.enable_agg",
							 "Enables aggregate pushdown into sift_col column indexes (Custom Scan (SiftAgg)).",
							 NULL, &sift_enable_agg, true,
							 PGC_USERSET, 0, NULL, NULL, NULL);
	DefineCustomBoolVariable("sift.agg_exact_float",
							 "Adds float8 values in the order of the rows, in one process, instead of the order of the vector kernels, so that a sum repeats to the last bit.",
							 NULL, &sift_agg_exact_float, false,
							 PGC_USERSET, 0, NULL, NULL, NULL);
#ifdef SIFT_TESTING
	DefineCustomBoolVariable("sift.enable_dim_cache",
							 "Caches journal-validated aggregate lookup dimensions across statements.",
							 NULL, &sift_enable_dim_cache, true,
							 PGC_USERSET, GUC_NOT_IN_SAMPLE, NULL, NULL, NULL);
	DefineCustomBoolVariable("sift.agg_force",
							 "A diagnostic: takes the aggregate scan wherever one is possible, whatever the plans cost (an arm that is refused for its shape stays refused).",
							 "The scan is priced at a millionth of its cost (the paths with workers and without keep their order) and the inline plan of a shared CTE is kept when it has a scan, to time the plan the cost model refused.",
							 &sift_agg_force, false,
							 PGC_USERSET, GUC_NOT_IN_SAMPLE, NULL, NULL, NULL);
#endif
}
