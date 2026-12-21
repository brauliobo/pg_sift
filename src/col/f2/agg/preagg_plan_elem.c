/*
 * col/f2/agg/preagg_plan_elem.c - check whether a relation has an element-distinct preagg index.
 */
#include "postgres.h"

#include "access/relation.h"
#include "nodes/pathnodes.h"
#include "utils/rel.h"

#include "agg/plan/preagg_am.h"
#include "col/f2/agg/preagg.h"
#include "col/f2/agg/preagg_internal.h"
#include "core/catalog.h"

bool
sift_agg_preagg_has_elem_distinct(RelOptInfo *rel)
{
	const Oid	am = sift_catalog()->preagg_am;

	if (!OidIsValid(am))
		return false;
	foreach_node(IndexOptInfo, ix, rel->indexlist)
	{
		Relation	index;
		const SiftPreaggIndexOptions *opt;
		const char *unnest,
				   *measures;
		bool		has_dist;

		if (ix->relam != am)
			continue;
		index = index_open(ix->indexoid, AccessShareLock);
		opt = (const SiftPreaggIndexOptions *) index->rd_options;
		unnest = opt != NULL ? GET_STRING_RELOPTION(opt, unnest) : NULL;
		measures = opt != NULL ? GET_STRING_RELOPTION(opt, measures) : NULL;
		has_dist = unnest != NULL && measures != NULL &&
			pg_strcasecmp(unnest, "none") != 0 &&
			(strstr(measures, "distinct") != NULL || strstr(measures, "DISTINCT") != NULL);
		index_close(index, AccessShareLock);
		if (has_dist)
			return true;
	}
	return false;
}
