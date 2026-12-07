#include "postgres.h"

#include "catalog/pg_type_d.h"

#include "agg/expr/pg.h"
#include "agg/ext.h"

bool
sift_agg_has_float_sum_avg(const SiftAggSpec *spec)
{
	for (int j = 0; j < spec->naggs; j++)
		if ((spec->agg[j].kind == SAGG_SUM || spec->agg[j].kind == SAGG_AVG) &&
			(spec->agg[j].arg.typid == FLOAT4OID || spec->agg[j].arg.typid == FLOAT8OID))
			return true;
	return false;
}

List *
sift_agg_ext_exprs(const SiftAggExt *x)
{
	List *exprs = list_make5(x->kexpr, x->jexpr, x->resid, x->where, x->heap_where);

	exprs = list_concat(exprs, list_make5(x->test_quals, x->elem_array, x->stream_arrays, x->late_probe, x->late_where));
	exprs = lappend(exprs, x->first_quals);
	foreach_ptr(Node, step, x->elem_where)
		exprs = lappend(exprs, IsA(step, List) ? linitial(castNode(List, step)) : step);
	for (int d = 0; d < x->ndims; d++)
		exprs = lappend(exprs, x->on[d]);
	return exprs;
}
