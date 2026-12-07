#include "postgres.h"

#include "catalog/pg_type_d.h"
#include "utils/fmgroids.h"

#include "agg/expr/pg.h"
#include "agg/ext.h"

bool
sift_agg_has_float_sum_avg(const SiftAggSpec *spec)
{
	for (int j = 0; j < spec->naggs; j++)
	{
		const SiftAggKind kind = sift_agg_kind_base(spec->agg[j].kind);
		const Oid	typid = spec->agg[j].arg.typid;

		if ((kind == SAGG_SUM || kind == SAGG_AVG) && (typid == FLOAT4OID || typid == FLOAT8OID))
			return true;
	}
	foreach_node(Aggref, a, spec->gen_written != NIL ? spec->gen_written : spec->genref)
		if (a->aggfnoid == F_SUM_FLOAT4 || a->aggfnoid == F_SUM_FLOAT8 ||
			a->aggfnoid == F_AVG_FLOAT4 || a->aggfnoid == F_AVG_FLOAT8)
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
