#include "postgres.h"
#include "agg/pg/rescan.h"
#include "executor/executor.h"

void
sift_pg_propagate_params(PlanState *child, Bitmapset *params)
{
	UpdateChangedParamSet(child, params);
}
