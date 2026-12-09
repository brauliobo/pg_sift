#ifndef SIFT_F2_DERIVED_EXPLAIN_H
#define SIFT_F2_DERIVED_EXPLAIN_H

#include "commands/explain.h"
#include "utils/rel.h"

typedef struct SiftDerivedExplainMetric
{
	const char *name;
	int64       value;
} SiftDerivedExplainMetric;

static inline void
sift_derived_explain(Relation index, ExplainState *es, const SiftDerivedExplainMetric *metrics, int nmetrics)
{
	ExplainPropertyText("Derived Index", RelationGetRelationName(index), es);
	for (int i = 0; i < nmetrics; i++)
		ExplainPropertyInteger(metrics[i].name, NULL, metrics[i].value, es);
}

#endif
