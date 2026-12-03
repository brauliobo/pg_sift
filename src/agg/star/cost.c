#include "postgres.h"

#include <math.h>

#include "nodes/pathnodes.h"
#if PG_VERSION_NUM < 180000
#include "optimizer/cost.h"
#endif

#include "agg/cost/card.h"
#include "agg/star/cost.h"

double
sift_agg_star_spill_reads(const SiftStarShape *sh, double rows, double strings, double bytes, uint32 maxparts, double *passes)
{
	const uint64 budget = sh->budget;
	double		parts = 2;

	if (!sift_star_parts_split(sh))
	{
		const bool	chunks = sift_star_chunks(sh->mode, sh->on);

		*passes = chunks ? ceil(bytes / budget) : 1;
		/* Single-pass radix spill reads the dimension child plan strictly once */
		return 1.0;
	}
	while (parts < maxparts && sift_star_table_est(sh, rows / parts, strings) > budget / 2)
		parts *= 2;
	*passes = parts;
	/* Single-pass radix partitioning reads the dimension child plan once (0 ExecReScan loops) */
	return 1.0;
}

/* PG17 embeds disable_cost in child->total_cost; the initial read pays it once, so re-reads do not multiply it. */
static Cost
dim_reread_cost(const Path *child)
{
	Cost		cost = sift_agg_dim_cost(child);

#if PG_VERSION_NUM < 180000
	if (cost >= disable_cost)
		cost -= floor(cost / disable_cost) * disable_cost;
#endif
	return cost;
}

Cost
sift_agg_star_pass_cost(const SiftAggExt *x, List *children, Cost scan, double *passes)
{
	Cost cost = 0;

	*passes = 1;
	for (int d = list_length(children) - 1; d >= 0; d--)
	{
		const Path *child = list_nth(children, d);
		double parts;
		const double reads = sift_agg_star_reads(x, d, child->rows, child->pathtarget->width, &parts);

		if (*passes > 1 && parts > 1)
			return -1;
		cost += (reads * *passes - 1) * dim_reread_cost(child);
		*passes *= parts;
	}
	return cost + (*passes - 1) * scan;
}
