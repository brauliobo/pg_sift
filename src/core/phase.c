#include "postgres.h"

#include "commands/explain.h"
#include "core/compat.h"
#include "core/phase.h"

const SiftPhase sift_phases[SIFT_PHASE_COUNT] = {
#define X(key, ...) [SIFT_PHASE_##key] = {__VA_ARGS__},
	SIFT_OPERATIONS(X)
#undef X
};

const SiftResource sift_resources[SIFT_RESOURCE_COUNT] = {
#define X(key, phase, unit, kind, reduction, role, ...) \
	[SIFT_RESOURCE_##key] = {SIFT_PHASE_##phase, SIFT_UNIT_##unit, SIFT_BOUND_##kind, #unit, #kind, SIFT_REDUCE_##reduction, SIFT_ROLE_##role, __VA_ARGS__},
	SIFT_RESOURCES(X)
#undef X
};

void
sift_explain_resource(ExplainState *es, SiftResourceId id)
{
	const SiftResource *r = &sift_resources[id];
	const SiftPhase *p = &sift_phases[r->phase];

	ExplainPropertyInteger("Schema Version", NULL, SIFT_BOUNDS_VERSION, es);
	ExplainPropertyText("Schema Digest", SIFT_BOUNDS_DIGEST, es);
	ExplainPropertyText("Operation ID", p->operation, es);
	ExplainPropertyText("Phase ID", p->id, es);
	ExplainPropertyText("Resource ID", r->id, es);
	ExplainPropertyText("Unit", r->unit_name, es);
	ExplainPropertyText("Kind", r->kind_name, es);
}
