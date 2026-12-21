#include "postgres.h"

#include <math.h>

#include "nodes/pathnodes.h"
#include "optimizer/cost.h"
#include "optimizer/optimizer.h"

#include "agg/cost/card.h"
#include "agg/star/cost.h"
#include "agg/star/dense.h"
#include "agg/star/row.h"
#include "core/compat.h"
#include "core/limits.h"

static double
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

/* the bytes of strings a row of width bytes puts in the arena of the table: each string is aligned */
static double
str_bytes(const SiftStarShape *sh, double width)
{
	int			nstr = 0;

	for (int k = 0; k < sh->nkeys; k++)
		nstr += sh->kcls[k] == SSC_STR;
	for (int c = 0; c < sh->npay; c++)
		nstr += sh->pcls[c] == SSC_STR;
	return nstr > 0 ? width + MAXIMUM_ALIGNOF * nstr : 0;
}

double
sift_agg_star_dim_bytes(SiftAggJoinMode mode, Oid ktype, const Oid *ptypes, int npay, double rows, double width, double span, uint64 budget)
{
	SiftStarShape sh = {.mode = mode,.nkeys = 1,.npay = npay,.budget = budget,.lo_inc = true,.hi_inc = true};

	sh.kcls[0] = sift_star_cls_of_type(ktype);
	for (int c = 0; c < npay; c++)
	{
		sh.pcls[c] = sift_star_cls_of_type(ptypes[c]);
		sh.pwidth[c] = sift_star_int_width(ptypes[c]);
	}
	return sift_star_dense_est(&sh, rows, span, str_bytes(&sh, width));
}

static double
star_dim_bytes_and_reads(const SiftAggExt *x, int d, double rows, double width, double *passes, double *bytes_out)
{
	const uint64 budget = sift_agg_star_budget(x->ndims);
	SiftStarShape sh;
	double		strs,
				bytes;

	sift_star_shape_of(x, d, budget, &sh);
	strs = str_bytes(&sh, width);
	bytes = x->dim[d].span > 0 ? sift_star_dense_est(&sh, rows, x->dim[d].span, strs) : -1;
	if (bytes < 0)
		bytes = sift_star_table_est(&sh, rows, strs);
	if (bytes_out != NULL)
		*bytes_out = bytes;
	*passes = 1;
	if (bytes <= budget)
		return 1;
	return sift_agg_star_spill_reads(&sh, rows, strs, bytes, (uint32) sift_limit(star_join_parts, STAR_MAX_PARTS), passes);
}

double
sift_agg_star_reads(const SiftAggExt *x, int d, double rows, double width, double *passes)
{
	return star_dim_bytes_and_reads(x, d, rows, width, passes, NULL);
}

/* PG17 embeds disable_cost in child->total_cost; the initial read pays it once, so re-reads do not multiply it. */
static Cost
dim_reread_cost(const Path *child)
{
	return sift_strip_disable_cost(sift_agg_dim_cost(NULL, child, NULL));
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
		double bytes = 0;
		const double reads = star_dim_bytes_and_reads(x, d, child->rows, child->pathtarget->width, &parts, &bytes);

		if (*passes > 1 && parts > 1)
			return -1;
		cost += (reads * *passes - 1) * dim_reread_cost(child);
		if (parts > 1 && bytes > 0)
			cost += 2.0 * ceil(bytes / BLCKSZ) * seq_page_cost;
		*passes *= parts;
	}
	return cost + (*passes - 1) * scan;
}
