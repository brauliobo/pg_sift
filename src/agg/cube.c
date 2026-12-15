/*
 * agg/cube.c - the statements a pre-aggregated cube can answer (agg/cube.h).
 */
#include "postgres.h"

#include "catalog/pg_type_d.h"
#include "nodes/nodeFuncs.h"
#include "utils/lsyscache.h"

#include "agg/cube.h"
#include "agg/datum.h"
#include "agg/expr/pg.h"
#include "agg/ext.h"

static bool
int_type(Oid t)
{
	return t == INT2OID || t == INT4OID || t == INT8OID;
}

static int64
const_int(const Const *k)
{
	return k->consttype == INT2OID ? DatumGetInt16(k->constvalue) : k->consttype == INT4OID ? DatumGetInt32(k->constvalue) : DatumGetInt64(k->constvalue);
}

/* The integer +, - or * of PostgreSQL (int8pl, int48mi, int2mul, ..): its operation, '\0' for any other function */
static char
int_op(Oid func)
{
	const char *fn = get_func_name(func);
	const char *op;

	if (fn == NULL || strncmp(fn, "int", 3) != 0)
		return '\0';
	op = fn + 3;
	while (*op == '2' || *op == '4' || *op == '8')
		op++;
	if (op - fn < 4 || op - fn > 5)
		return '\0';
	return strcmp(op, "pl") == 0 ? '+' : strcmp(op, "mi") == 0 ? '-' : strcmp(op, "mul") == 0 ? '*' : '\0';
}

/* e is x op k or k op x over the one input of an expression: the line it is */
static bool
linear_of(const Expr *e, SiftAggLinear *lin)
{
	const OpExpr *op = (const OpExpr *) e;
	const Node *l,
			   *r;
	const Const *k;
	bool		var_left;
	char		o;
	int64		kv;

	if (!IsA(e, OpExpr) || list_length(op->args) != 2 || !int_type(op->opresulttype) || (o = int_op(op->opfuncid)) == '\0')
		return false;
	l = linitial(op->args);
	r = lsecond(op->args);
	var_left = IsA(l, Var) && IsA(r, Const);
	if (!var_left && !(IsA(l, Const) && IsA(r, Var)))
		return false;
	k = (const Const *) (var_left ? r : l);
	if (k->constisnull || !int_type(k->consttype) || !int_type(((const Var *) (var_left ? l : r))->vartype))
		return false;
	kv = const_int(k);
	if (o == '-' && var_left && kv == PG_INT64_MIN)
		return false;
	*lin = (SiftAggLinear) {.mul = o == '*' ? kv : o == '-' && !var_left ? -1 : 1,.add = o == '*' ? 0 : o == '+' || !var_left ? kv : -kv,.type = op->opresulttype};
	return true;
}

bool
sift_agg_agg_linear(const SiftAggSpec *spec, const SiftAggCall *a, SiftAggLinear *lin)
{
	const SiftAggDerive *d;
	SiftAggPgItem it;

	if (a->arg.derive <= 0 || (a->kind != SAGG_SUM && a->kind != SAGG_AVG))
		return false;
	d = &spec->derive[a->arg.derive - 1];
	if (d->kind != SVD_PG_EXPR)
		return false;
	sift_agg_pgexpr_item(spec, d, &it);
	return it.nin == 1 && it.col[0].src == SAGG_SRC_ATTR && it.col[0].jleaf == 0 && int_type(it.col[0].typid) && linear_of(it.expr, lin);
}

static __int128
line_at(const SiftAggLinear *lin, int64 x)
{
	return (__int128) lin->mul * x + lin->add;
}

bool
sift_agg_linear_fits(const SiftAggLinear *lin, int64 lo, int64 hi)
{
	const int64 tmin = lin->type == INT2OID ? PG_INT16_MIN : lin->type == INT4OID ? PG_INT32_MIN : PG_INT64_MIN,
				tmax = lin->type == INT2OID ? PG_INT16_MAX : lin->type == INT4OID ? PG_INT32_MAX : PG_INT64_MAX;

	return line_at(lin, lo) >= tmin && line_at(lin, lo) <= tmax && line_at(lin, hi) >= tmin && line_at(lin, hi) <= tmax;
}

bool
sift_agg_linear_sum(const SiftAggLinear *lin, SiftI128 sum, int64 n, SiftI128 *out)
{
	const __int128 s = (__int128) (((unsigned __int128) (uint64) sum.hi << 64) | sum.lo);
	__int128	r;

	if (__builtin_mul_overflow(s, (__int128) lin->mul, &r) || __builtin_add_overflow(r, (__int128) lin->add * n, &r))
		return false;
	*out = (SiftI128) {(uint64) r, (int64) (r >> 64)};
	return true;
}

Bitmapset *
sift_agg_numeric_paths(const SiftAggSpec *spec)
{
	Bitmapset *paths = NULL;

	foreach_int(leaf, spec->exact_numeric_paths)
		paths = bms_add_member(paths, leaf);
	for (int j = 0; j < spec->naggs; j++)
		if (spec->agg[j].arg.typid == NUMERICOID && spec->agg[j].arg.jleaf > 0)
			paths = bms_add_member(paths, spec->agg[j].arg.jleaf - 1);
	return paths;
}

bool
sift_agg_has_numeric_paths(const SiftAggSpec *spec)
{
	if (spec->exact_numeric_paths != NIL)
		return true;
	for (int j = 0; j < spec->naggs; j++)
		if (spec->agg[j].arg.typid == NUMERICOID && spec->agg[j].arg.jleaf > 0)
			return true;
	return false;
}

bool
sift_agg_path_avg_needs_check(const SiftAggCall *a)
{
	return a->arg.jleaf > 0 && a->arg.typid == FLOAT8OID && sift_agg_kind_base(a->kind) == SAGG_AVG;
}

int
sift_agg_spec_path_avgs(const SiftAggSpec *spec)
{
	int			n = 0;

	for (int j = 0; j < spec->naggs; j++)
		n += sift_agg_path_avg_needs_check(&spec->agg[j]);
	return n;
}

static bool
agg_cubeable(const SiftAggSpec *spec, const SiftAggCall *a, bool sketches, bool paths)
{
	const SiftAggClass cls = sift_agg_class(a->arg.typid);
	SiftAggLinear lin;

	if (a->kind == SAGG_GROUPING)
		return true;
	if (a->nxcols != 0 || a->arg.src != SAGG_SRC_ATTR || (!paths && a->arg.jleaf > 0))
		return false;
	if (a->arg.derive > 0)
		return sift_agg_agg_linear(spec, a, &lin);
	switch (a->kind)
	{
		case SAGG_COUNT_STAR:
			return true;
		case SAGG_COUNT:
			return a->arg.attno > 0;
		case SAGG_SUM:
		case SAGG_AVG:
		case SAGG_MIN:
		case SAGG_MAX:
			return cls == SAGG_C_I32 || cls == SAGG_C_I64 || cls == SAGG_C_F64;
		case SAGG_BOOL_OR:
		case SAGG_BOOL_AND:
			return cls == SAGG_C_BOOL && (a->arg.jleaf == 0 ? a->arg.attno > 0 : paths);
		case SAGG_COUNT_DISTINCT:
			return cls == SAGG_C_I32 || cls == SAGG_C_I64 || cls == SAGG_C_TEXT ||
				a->arg.typid == UUIDOID || a->arg.typid == BYTEAOID || cls == SAGG_C_BOOL;
		case SAGG_GEN_PG:
			return sketches && sift_agg_agg_sketch(spec, a);
		default:
			return false;
	}
}

bool
sift_agg_preagg_star_ok(const SiftAggSpec *spec)
{
	const SiftAggExt *ext = spec->ext;

	if (ext == NULL)
		return false;
	if (ext->unnest || ext->ntests != 0 || ext->ndims < 1 || ext->ndims > SIFT_STAR_MAX_DIMS ||
		ext->resid != NIL || ext->series.lo != 0 || ext->kexpr != NIL || ext->jexpr != NIL)
		return false;
	if (sift_agg_spec_distinct(spec))
		return false;
	for (int d = 0; d < ext->ndims; d++)
	{
		const SiftAggXDim *xd = &ext->dim[d];

		if (ext->on[d] != NIL)
			return false;
		if (xd->mode != SAGG_J_INNER_EQUI && xd->mode != SAGG_J_LEFT_EQUI && xd->mode != SAGG_J_SEMI_EQUI)
			return false;
		if (xd->null_safe != 0 || xd->guard_dims != 0 || xd->nkeys < 1 || xd->nkeys > SIFT_STAR_MAX_KEYS)
			return false;
		for (int k = 0; k < xd->nkeys; k++)
			if (xd->fsrc[k] != SAGG_SRC_ATTR || xd->kx[k] != 0 || xd->fatt[k] <= 0)
				return false;
	}
	return true;
}

static bool
key_cubeable(const SiftAggSpec *spec, int i, bool paths, bool sets)
{
	const SiftAggCol *k = &spec->key[i];
	const SiftAggClass cls = sift_agg_class(k->typid);

	if (!sets && sift_agg_key_bin(spec, i) != NULL)
		return false;
	if (k->src == SAGG_SRC_DIM)
		return sets && sift_agg_preagg_star_ok(spec) && k->dim >= 0 && k->dim < spec->ext->ndims && k->derive == 0 &&
			(cls == SAGG_C_I32 || cls == SAGG_C_I64 || cls == SAGG_C_BOOL || cls == SAGG_C_TEXT) &&
			!sift_agg_key_generic(spec, k);
	return k->src == SAGG_SRC_ATTR && (k->jleaf == 0 || (paths && k->jmember == 0 && !k->jtype)) && k->derive == 0 && ((paths && (k->typid == NUMERICOID || k->typid == UUIDOID || k->typid == BYTEAOID)) ||
		 ((cls == SAGG_C_I32 || cls == SAGG_C_I64 || cls == SAGG_C_BOOL || cls == SAGG_C_TEXT) && !sift_agg_key_generic(spec, k)));
}

bool
sift_agg_key_cubeable(const SiftAggSpec *spec, int i)
{
	return key_cubeable(spec, i, false, false);
}

static bool
spec_cube_aggs(const SiftAggSpec *spec, bool sketches, bool paths, bool sets, bool allow_text_covered)
{
	if (((spec->nsets != 0 || spec->nfuncs != 0) && !sets) || (spec->ext != NULL && (!sets || !sift_agg_preagg_star_ok(spec))) ||
		(spec->text_queries != NIL && (!allow_text_covered || sift_agg_spec_reads_score(spec))) || spec->jsonqual != NIL ||
		spec->lock_k != 0 || spec->rows || spec->affine || spec->scope_weights != NULL)
		return false;
	for (int j = 0; j < spec->naggs; j++)
		if (!agg_cubeable(spec, &spec->agg[j], sketches, paths))
			return false;
	return true;
}

bool
sift_agg_spec_cube_aggs(const SiftAggSpec *spec, bool sketches)
{
	return spec->naggs != 0 && spec_cube_aggs(spec, sketches, false, false, false);
}

bool
sift_agg_spec_cubeable(const SiftAggSpec *spec, bool sketches, bool paths, bool sets)
{
	if (spec->naggs == 0 && (!sets || spec->nkeys == 0))
		return false;
	for (int i = 0; i < spec->nkeys; i++)
		if (!key_cubeable(spec, i, paths, sets))
			return false;
	return spec_cube_aggs(spec, sketches, paths, sets, false);
}

bool
sift_agg_cube_granule_eligible(const SiftAggSpec *spec, const SiftGranuleSel *sel, bool sketches, bool paths, bool sets)
{
	if (sel == NULL)
		return false;
	if (sel->kind == SIFT_GSEL_EMPTY)
		return true;
	if (sel->kind != SIFT_GSEL_ALL || !sel->snapshot_exact || !sel->scope_covered || !sel->pred_covered || !sel->text_covered)
		return false;
	if (spec->naggs == 0 && (!sets || spec->nkeys == 0))
		return false;
	for (int i = 0; i < spec->nkeys; i++)
		if (!key_cubeable(spec, i, paths, sets))
			return false;
	return spec_cube_aggs(spec, sketches, paths, sets, true);
}
