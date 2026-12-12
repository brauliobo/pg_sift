#ifndef SIFT_CORE_PHASE_H
#define SIFT_CORE_PHASE_H

#include "core/bounds.h"
#include "core/memtrack.h"

struct ExplainState;

typedef struct SiftPhase
{
	const char *id;
	SiftBudgetClass budget;
	uint64		windows;
	const char *operation;
	const char *phase;
	const char *source;
	const char *test_id;
	const char *fixture;
	const char *entry;
	const char *site;
	const char *dimensions;
	const char *variant;
	const char *participants;
	const char *lifecycle;
	const char *pass;
	const char *owners;
} SiftPhase;

typedef struct SiftResource
{
	SiftPhaseId phase;
	SiftBoundUnit unit;
	SiftBoundKind kind;
	const char *unit_name;
	const char *kind_name;
	SiftBoundReduction reduction;
	SiftBoundRole role;
	const char *id;
	const char *expression;
	const char *action;
	const char *site;
	const char *limits;
} SiftResource;

extern const SiftPhase sift_phases[SIFT_PHASE_COUNT];
extern const SiftResource sift_resources[SIFT_RESOURCE_COUNT];
extern const SiftPhase *sift_resource_identity(SiftResourceId id, Datum *schema, Datum *identity);
extern void sift_explain_resource(struct ExplainState *es, SiftResourceId id);

#endif
