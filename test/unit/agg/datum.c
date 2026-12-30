/*
 * agg/datum.c - group_int_datum gives the Datum the conversion macros of the server give, for the values where the sign or a dropped bit shows.
 */
#include "postgres.h"

#include "catalog/pg_type.h"
#include "utils/date.h"

#include "agg/gen/gen.h"
#include "test/common/check.h"

int
main(void)
{
	const int64 values[] = {PG_INT64_MIN, PG_INT32_MIN, PG_INT16_MIN, -1, 0, 1, PG_INT16_MAX, PG_INT32_MAX, PG_INT64_MAX};

	for (int i = 0; i < lengthof(values); i++)
	{
		int64		v = values[i];

		SIFT_CHECK(group_int_datum(INT2OID, v) == Int16GetDatum((int16) v));
		SIFT_CHECK(group_int_datum(INT4OID, v) == Int32GetDatum((int32) v));
		SIFT_CHECK(group_int_datum(DATEOID, v) == DateADTGetDatum((DateADT) v));
		SIFT_CHECK(group_int_datum(INT8OID, v) == Int64GetDatum(v));
		SIFT_CHECK(group_int_datum(BOOLOID, v) == BoolGetDatum(v != 0));
	}
	return sift_check_summary();
}
