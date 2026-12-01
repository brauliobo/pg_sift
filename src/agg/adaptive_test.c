/*
 * agg/adaptive_test.c - test-only SQL functions of the adaptive execution of the aggregation, compiled only with SIFT_TESTING and registered by the
 * pg_sift_test extension:
 *   sift._test_apipe        the order of the conjuncts of core/adapt_pipe.h learned from measures that are given, not timed: it moves the cheap and selective one first, never
 *                           behind a conjunct of a higher error group, leaves two near ranks alone and follows a drift
 *   sift._test_apipe_filter a filter `a = 1 AND 1000 / b > 5` run through the pipeline over arrays: the division is by zero for rows that `a = 1` rejects, and a pipeline
 *                           that put it first would fail
 *   sift._test_sip_adapt    the circuit breaker of the batch probe of agg/sip.h over a stream of granules whose share of matching keys is given before and after a drift
 */
#include "postgres.h"

#ifdef SIFT_TESTING

#include "catalog/pg_type_d.h"
#include "funcapi.h"
#include "utils/array.h"
#include "utils/builtins.h"
#include "utils/memutils.h"

#include "agg/adaptive_cases.h"

PG_FUNCTION_INFO_V1(sift_test_apipe);
PG_FUNCTION_INFO_V1(sift_test_apipe_filter);
PG_FUNCTION_INFO_V1(sift_test_sip_adapt);

static HeapTuple
form_row(FunctionCallInfo fcinfo, Datum *values)
{
	TupleDesc	desc;
	bool		nulls[16] = {false};

	if (get_call_result_type(fcinfo, NULL, &desc) != TYPEFUNC_COMPOSITE)
		elog(ERROR, "return type must be a row type");
	return heap_form_tuple(BlessTupleDesc(desc), values, nulls);
}

/* ---- the order of the conjuncts ---- */

Datum
sift_test_apipe(PG_FUNCTION_ARGS)
{
	AdaptiveCheck c = check_order();
	Datum		values[] = {BoolGetDatum(c.best_first), Int32GetDatum(c.bad), Int32GetDatum(c.reorders), BoolGetDatum(c.stable),
		BoolGetDatum(c.followed), BoolGetDatum(c.explored), BoolGetDatum(c.sparse)};

	PG_RETURN_DATUM(HeapTupleGetDatum(form_row(fcinfo, values)));
}

/*
 * sift._test_apipe_filter(a int8[], b int8[], barrier bool, OUT matched int8, OUT reorders int4, OUT division_first bool): the rows with a = 1 and 1000 / b > 5. The
 * measures say that the division is cheap and the equality dear, so that the order of Smith's rule is the division first: with barrier it is in the group of the
 * conjuncts that raise errors and cannot lead; without it the division by zero of a row that a = 1 rejects is raised.
 */
Datum
sift_test_apipe_filter(PG_FUNCTION_ARGS)
{
	Datum	   *ad,
			   *bd;
	bool	   *an,
			   *bn;
	int			na,
				nb;
	SiftAdaptivePipeline p;
	int64		matched = 0;
	Datum		values[3];
	bool		div_first = false;

	deconstruct_array(PG_GETARG_ARRAYTYPE_P(0), INT8OID, 8, true, 'd', &ad, &an, &na);
	deconstruct_array(PG_GETARG_ARRAYTYPE_P(1), INT8OID, 8, true, 'd', &bd, &bn, &nb);
	sift_apipe_init(&p);
	sift_apipe_add(&p, 0, 0, SPSTAGE_VEXPR, 0);
	sift_apipe_add(&p, 1, 1, SPSTAGE_VEXPR, PG_GETARG_BOOL(2) ? 1 : 0);
	sift_apipe_start(&p);
	for (int from = 0; from < na; from += 64)
	{
		uint16		n;
		const uint16 *order;
		uint8	   *live = palloc(Min(64, na - from));
		const int	rows = Min(64, na - from);

		memset(live, 1, rows);
		order = sift_apipe_order(&p, &n);
		div_first |= order[0] == 1 && from >= 64 * (SIFT_APIPE_WARMUP_GRAN + 1);
		for (uint16 i = 0; i < n; i++)
		{
			uint32		in = 0,
						out = 0;

			for (int r = 0; r < rows; r++)
			{
				if (!live[r])
					continue;
				in++;
				if (order[i] == 0)
					live[r] = DatumGetInt64(ad[from + r]) == 1;
				else
				{
					if (DatumGetInt64(bd[from + r]) == 0)
						ereport(ERROR, (errcode(ERRCODE_DIVISION_BY_ZERO), errmsg("division by zero")));
					live[r] = 1000 / DatumGetInt64(bd[from + r]) > 5;
				}
				out += live[r];
			}
			sift_apipe_record(&p, order[i], in, out, order[i] == 0 ? 100.0 * in : 5.0 * in, 0);
		}
		for (int r = 0; r < rows; r++)
			matched += live[r];
		sift_apipe_granule_done(&p, true);
		pfree(live);
	}
	values[0] = Int64GetDatum(matched);
	values[1] = Int32GetDatum((int32) p.reorders);
	values[2] = BoolGetDatum(div_first);
	PG_RETURN_DATUM(HeapTupleGetDatum(form_row(fcinfo, values)));
}

/* ---- the circuit breaker of the join filter ---- */

Datum
sift_test_sip_adapt(PG_FUNCTION_ARGS)
{
	SipAdaptCheck c = check_sip_adapt(PG_GETARG_INT32(0), PG_GETARG_INT32(1), PG_GETARG_INT32(2), PG_GETARG_INT32(3));
	Datum		values[] = {Int64GetDatum(c.probed), Int64GetDatum(c.total), Int32GetDatum(c.disables), Int32GetDatum(c.reenables),
		BoolGetDatum(c.disabled), Int32GetDatum(c.rejected), BoolGetDatum(c.prunes), Int64GetDatum(c.missed)};

	PG_RETURN_DATUM(HeapTupleGetDatum(form_row(fcinfo, values)));
}

#endif
