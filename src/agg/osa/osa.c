/*
 * agg/osa/osa.c - SAGG_OSA: which WITHIN GROUP aggregates the scan runs and which of their inputs count (agg/osa/osa.h)
 */
#include "postgres.h"

#include "catalog/pg_aggregate.h"
#include "nodes/nodeFuncs.h"
#include "nodes/primnodes.h"

#include "agg/osa/osa.h"

bool
sift_agg_osa_eligible(const Aggref *a)
{
	const bool	hyp = a->aggkind == AGGKIND_HYPOTHETICAL;

	if (a->aggkind != AGGKIND_ORDERED_SET && !hyp)
		return false;
	if (hyp ? list_length(a->aggorder) != list_length(a->args) : (list_length(a->aggorder) != 1 || list_length(a->args) != 1))
		return false;
	foreach_node(SortGroupClause, sc, a->aggorder)
		if (!OidIsValid(sc->sortop))
			return false;
	return true;
}

bool
agg_osa_takes(const AggGenAgg *ga, const bool *nulls)
{
	return ga->hyp || !nulls[0];
}
