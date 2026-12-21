#include "postgres.h"

#include "agg/cost/card.h"
#include "agg/plan/int.h"
#include "agg/plan/part.h"
#include "agg/plan/preagg_am.h"
#include "agg/source_rel.h"
#include "col/col.h"
#include "table/dispatch.h"

void
sift_agg_plan_scan_cost(AggPlan *p, double groups, Cost *startup, Cost *total)
{
	if (p->part_leaves != NIL)
		sift_agg_partition_cost(p, groups, startup, total);
	else if (!p->is_table)
		sift_agg_price_cost(sift_agg_plan_bound_scan(p), groups, startup, total);
	else
		sift_agg_table_spec_cost(p->root, p->rel, p->relid, &p->spec, groups, startup, total);
	if (p->text != NULL)
	{
		double		touch = 1.0,
					text_cost = sift_agg_text_cost(p->root, p->rel, p->text, p->text_quals, p->text_queries, &touch);

		/* a term the text index does not hold touches no granule, and the scan still pays for its opening */
		*total = Max(*total * touch + text_cost, *startup);
	}
}
