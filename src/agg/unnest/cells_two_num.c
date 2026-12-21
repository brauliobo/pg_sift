/* Numeric constant decoding for two-level post-cube re-aggregation eligibility. */
#include "postgres.h"

#include <math.h>

#include "catalog/pg_type_d.h"
#include "utils/builtins.h"
#include "utils/fmgrprotos.h"

#include "agg/safety.h"
#include "agg/unnest/cells_int.h"
#include "core/float4.h"

bool
sift_agg_two_const_double(const Node *n, double *out)
{
	const Const *c;
	double		v;

	n = sift_strip_relabel_const(n);
	if (n == NULL || !IsA(n, Const))
		return false;
	c = (const Const *) n;
	if (c->constisnull)
		return false;
	switch (c->consttype)
	{
		case INT2OID: v = (double) DatumGetInt16(c->constvalue); break;
		case INT4OID: v = (double) DatumGetInt32(c->constvalue); break;
		case INT8OID:
			v = (double) DatumGetInt64(c->constvalue);
			if (v >= 9223372036854775808.0 || (int64) v != DatumGetInt64(c->constvalue))
				return false;
			break;
		case FLOAT4OID: v = sift_f4_datum_wide(c->constvalue); break;
		case FLOAT8OID: v = DatumGetFloat8(c->constvalue); break;
		case NUMERICOID:
			v = DatumGetFloat8(DirectFunctionCall1(numeric_float8_no_overflow, c->constvalue));
			if (!isfinite(v) || !DatumGetBool(DirectFunctionCall2(numeric_eq, c->constvalue, DirectFunctionCall1(float8_numeric, Float8GetDatum(v)))))
				return false;
			break;
		default: return false;
	}
	return isfinite(v) ? (*out = v, true) : false;
}
