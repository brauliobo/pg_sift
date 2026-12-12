#include "postgres.h"

#ifdef SIFT_TESTING

#include "commands/explain.h"
#include "funcapi.h"
#include "utils/builtins.h"
#include "utils/jsonb.h"
#include "core/compat.h"
#include "core/phase.h"

uint64_t sift_backend_visits[SIFT_RESOURCE_COUNT];

static SiftBoundValue
input_value(Jsonb *inputs, const char *key)
{
	JsonbValue	v;
	char	   *s;
	char	   *end;
	uint64		n;

	if (!getKeyJsonValueFromContainer(&inputs->root, key, strlen(key), &v))
		return sift_bound_unknown();
	if (v.type != jbvNumeric)
		ereport(ERROR, (errmsg("expected an unsigned integer for %s", key)));
	s = DatumGetCString(DirectFunctionCall1(numeric_out, NumericGetDatum(v.val.numeric)));
	errno = 0;
	n = strtoull(s, &end, 10);
	if (*s == '-' || *end || errno)
		ereport(ERROR, (errmsg("expected an unsigned integer for %s", key)));
	return sift_bound_value(n);
}

static Datum
explain_identity(SiftResourceId id)
{
	ExplainState *es = NewExplainState();

	es->format = EXPLAIN_FORMAT_JSON;
	ExplainBeginOutput(es);
	ExplainOpenGroup("Sift Resource", NULL, true, es);
	sift_explain_resource(es, id);
	ExplainCloseGroup("Sift Resource", NULL, true, es);
	ExplainEndOutput(es);
	return DirectFunctionCall1(jsonb_in, CStringGetDatum(es->str->data));
}

PG_FUNCTION_INFO_V1(sift_test_phases);

Datum
sift_test_phases(PG_FUNCTION_ARGS)
{
	ReturnSetInfo *rsi = (ReturnSetInfo *) fcinfo->resultinfo;
	Jsonb	   *inputs = PG_GETARG_JSONB_P(0);
	SiftPhaseInputs in = sift_phase_inputs();

	if (!JB_ROOT_IS_OBJECT(inputs))
		ereport(ERROR, (errmsg("expected an object of phase inputs")));
#define X(name) in.name = input_value(inputs, #name);
	SIFT_BOUND_INPUTS(X)
#undef X
	InitMaterializedSRF(fcinfo, 0);
	for (int i = 0; i < SIFT_RESOURCE_COUNT; i++)
	{
		const SiftResource *r = &sift_resources[i];
		const SiftPhase *p = &sift_phases[r->phase];
		SiftBoundValue	bound = sift_resource_bound(i, &in);
		Datum		values[10];
		bool		nulls[10] = {false};

		values[0] = Int32GetDatum(SIFT_BOUNDS_VERSION);
		values[1] = CStringGetTextDatum(SIFT_BOUNDS_DIGEST);
		values[2] = CStringGetTextDatum(p->id);
		values[3] = CStringGetTextDatum(r->id);
		values[4] = CStringGetTextDatum(r->unit_name);
		values[5] = CStringGetTextDatum(r->kind_name);
		values[6] = CStringGetTextDatum(p->test_id);
		nulls[7] = !bound.known;
		if (bound.known)
			values[7] = DirectFunctionCall3(numeric_in, CStringGetDatum(psprintf(UINT64_FORMAT, bound.value)), ObjectIdGetDatum(InvalidOid), Int32GetDatum(-1));
		values[8] = explain_identity(i);
		nulls[9] = r->role != SIFT_ROLE_visit;
		values[9] = Int64GetDatum(sift_backend_visits[i]);
		tuplestore_putvalues(rsi->setResult, rsi->setDesc, values, nulls);
	}
	PG_RETURN_NULL();
}
#endif
