/*
 * col/f2/agg/zones.c - the OR quals of the aggregate scan of an index of format major 2 (SiftAggSpec.vqual), and its equalities of a periodic calendar step, as zone tests of its granules
 * (sift_f2_scan_set_zones): a granule that lies outside every range of one holds no row that passes it and is not read. The quals still test every row of the granules that are.
 */
/* check-memory: allow-allocs the zone tests follow the quals and dimensions of one statement */
#include "postgres.h"

#include "catalog/pg_am_d.h"
#include "catalog/pg_operator_d.h"
#include "catalog/pg_type_d.h"
#include "commands/defrem.h"
#include "executor/executor.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"
#include "utils/array.h"
#include "utils/builtins.h"
#include "utils/fmgroids.h"
#include "utils/lsyscache.h"

#include "agg/ht/ht.h"
#include "agg/pg_exec.h"
#include "agg/qual/bqual.h"
#include "agg/qual/qual.h"
#include "agg/star/run.h"
#include "agg/unnest/jsonb.h"
#include "col/am.h"
#include "col/am/preds.h"
#include "col/f2/agg/scan_int.h"
#include "col/f2/sink/sink.h"
#include "col/f2/store/store.h"
#include "core/compat.h"

/* a range as the AND of the comparisons of its bounds, on the leaves of the index */
static bool
range_test(const SiftAggInput *in, const int *first, const SiftAggRange *r, SiftColPrune *out)
{
	SiftColPred *preds = palloc(2 * r->nbounds * sizeof(SiftColPred));
	SiftColValue *vals = palloc0(2 * r->nbounds * sizeof(SiftColValue));
	int			n = 0;

	for (int b = 0; b < r->nbounds; b++)
	{
		const SiftAggBound *bd = &r->bound[b];
		const int	leaf = first[in->col[bd->slot].attno];

		if (bd->isnull)
			preds[n++] = (SiftColPred) {.col = leaf,.op = SIFT_COLOP_ISNULL};
		if (bd->has_lo)
		{
			vals[n].v.i = bd->lo;
			preds[n] = (SiftColPred) {.col = leaf,.op = SIFT_COLOP_GE,.nvals = 1,.vals = &vals[n]};
			n++;
		}
		if (bd->has_hi)
		{
			vals[n].v.i = bd->hi;
			preds[n] = (SiftColPred) {.col = leaf,.op = SIFT_COLOP_LE,.nvals = 1,.vals = &vals[n]};
			n++;
		}
	}
	*out = (SiftColPrune) {.preds = preds,.npreds = n};
	return n > 0;
}

/* the index column that holds heap attribute att, -1: none */
static int
index_col(const SiftAggInput *in, AttrNumber att)
{
	for (int i = 0; i < in->nkeys; i++)
		if (in->keys[i] == att)
			return i;
	return -1;
}

/*
 * The ways an equality or a containment test of a network column of the index holds, after *ways, as the tests of the lanes every network has (col/shape.c): of a constant or an OR list of them
 * (ip = x, ip = ANY ('{..}'), ip <<= '192.0.2.0/24'), or of each arm of an OR of such tests; false when q is none. A range is not: a bound that does not fit leaves its lanes NULL
 */
static bool
net_ways(Relation index, const SiftColRel *cr, const SiftAggInput *in, const Node *q, List **ways)
{
	const SiftColDef *def;
	const Var  *v;
	Datum	   *vals;
	Oid			opno;
	int			nvals,
				col,
				shop;

	if (is_orclause(q))
	{
		foreach_ptr(Node, arm, ((const BoolExpr *) q)->args)
			if (!net_ways(index, cr, in, arm, ways))
				return false;
		return true;
	}
	if ((v = sift_col_or_consts(q, &opno, &vals, &nvals)) == NULL || nvals == 0 || (col = index_col(in, v->varattno)) < 0)
		return false;
	def = &cr->schema->cols[cr->first[col + 1]];
	if (sift_col_def_shape(def) != SIFT_COL_SHAPE_INET || (shop = sift_col_shape_op(def, get_op_opfamily_strategy(opno, index->rd_opfamily[col]))) == 0)
		return false;
	for (int i = 0; i < nvals; i++)
	{
		const SiftColPred *alt[2];
		SiftColWTest *t = palloc_object(SiftColWTest);
		int			npred[2];

		sift_col_shape_test(def, v->vartype, shop, vals[i], CurrentMemoryContext, t);
		for (int a = 0, nalt = sift_colw_alts(t, alt, npred); a < nalt; a++)
		{
			SiftColPrune *way = palloc_object(SiftColPrune);

			*way = (SiftColPrune) {.preds = alt[a],.npreds = npred[a]};
			*ways = lappend(*ways, way);
		}
	}
	return true;
}

/* A network test (net_ways) as the OR of its ways: a granule whose lanes hold no row of any is not read */
static bool
net_test(Relation index, const SiftColRel *cr, const SiftAggInput *in, const Node *q, SiftColPrune *out)
{
	List	   *ways = NIL;
	SiftColPrune *kids;

	if (!net_ways(index, cr, in, q, &ways) || ways == NIL)
		return false;
	kids = palloc(list_length(ways) * sizeof(SiftColPrune));
	foreach_ptr(SiftColPrune, w, ways)
		kids[foreach_current_index(w)] = *w;
	*out = (SiftColPrune) {.any = true,.nkids = list_length(ways),.kids = kids};
	return true;
}

static void
star_zone_tests(const SiftAggStarRun *star, const SiftColSchema *schema, const int *first, bool table, SiftColPrune *zones, int *n)
{
	int			att[SIFT_STAR_MAX_DIMS * SIFT_STAR_MAX_KEYS],
				key[SIFT_STAR_MAX_DIMS * SIFT_STAR_MAX_KEYS];
	const SiftAggXDim *xdim[SIFT_STAR_MAX_DIMS * SIFT_STAR_MAX_KEYS];
	const SiftStarDim *dim[SIFT_STAR_MAX_DIMS * SIFT_STAR_MAX_KEYS];
	SiftStarPush push[SIFT_STAR_MAX_DIMS * SIFT_STAR_MAX_KEYS];
	const int	np = star != NULL ? sift_agg_star_attr_pushes(star, att, xdim, dim, key, push) : 0;

	for (int i = 0; i < np; i++)
	{
		const int	leaf = att[i] > 0 ? first[att[i]] : -1;

		if (leaf < 0 || leaf >= schema->ncols || schema->cols[leaf].store != SIFT_COLS_INT || sift_col_def_is_wide(&schema->cols[leaf]))
			continue;
		if (push[i].empty)
		{
			SiftColPred *p = palloc_object(SiftColPred);

			*p = (SiftColPred) {.col = leaf,.op = SIFT_COLOP_IN,.nvals = 0};
			zones[(*n)++] = (SiftColPrune) {.preds = p,.npreds = 1};
		}
		else if (push[i].kind == SSP_RANGE_LIST)
		{
			SiftColPrune *kids = palloc(push[i].nranges * sizeof(SiftColPrune));

			for (int j = 0; j < push[i].nranges; j++)
			{
				SiftColPred *preds = palloc(2 * sizeof(SiftColPred));
				SiftColValue *vals = palloc0(2 * sizeof(SiftColValue));

				vals[0].v.i = push[i].ranges[j].lo;
				vals[1].v.i = push[i].ranges[j].hi;
				preds[0] = (SiftColPred) {.col = leaf,.op = SIFT_COLOP_GE,.nvals = 1,.vals = &vals[0]};
				preds[1] = (SiftColPred) {.col = leaf,.op = SIFT_COLOP_LE,.nvals = 1,.vals = &vals[1]};
				kids[j] = (SiftColPrune) {.preds = preds,.npreds = 2};
			}
			zones[(*n)++] = (SiftColPrune) {.any = true,.nkids = push[i].nranges,.kids = kids};
		}
		else if (table && (push[i].kind == SSP_RANGE || push[i].kind == SSP_EXACT))
		{
			const bool	exact = push[i].kind == SSP_EXACT && push[i].nkeys > 0 && push[i].nkeys <= 256 &&
				(push[i].keys != NULL || push[i].rows != NULL);
			SiftColPred *preds = palloc((exact ? 3 : 2) * sizeof(SiftColPred));
			SiftColValue *vals = palloc0(2 * sizeof(SiftColValue));
			int			npreds = 2;

			vals[0].v.i = push[i].lo;
			vals[1].v.i = push[i].hi;
			preds[0] = (SiftColPred) {.col = leaf,.op = SIFT_COLOP_GE,.nvals = 1,.vals = &vals[0]};
			preds[1] = (SiftColPred) {.col = leaf,.op = SIFT_COLOP_LE,.nvals = 1,.vals = &vals[1]};
			if (exact)
			{
				SiftColValue *in_vals = palloc0(push[i].nkeys * sizeof(SiftColValue));

				for (uint32 j = 0; j < push[i].nkeys; j++)
					in_vals[j].v.i = push[i].keys != NULL ? push[i].keys[j] : (int64) dim[i]->col[key[i]][push[i].rows[j]];
				preds[npreds++] = (SiftColPred) {.col = leaf,.op = SIFT_COLOP_IN,.nvals = (int) push[i].nkeys,.vals = in_vals};
			}
			zones[(*n)++] = (SiftColPrune) {.preds = preds,.npreds = npreds};
		}
	}
}

const SiftColPrune *
sift_f2_agg_zone_tests(const SiftAggSpec *spec, Relation host, const SiftAggStarRun *star, int *n, SiftAggScanStats *stats)
{
	SiftColPrune *zones = palloc((SIFT_AGG_MAX_SETS + SIFT_STAR_MAX_DIMS * SIFT_STAR_MAX_KEYS) * sizeof(SiftColPrune));
	const bool	table = host->rd_rel->relkind != RELKIND_INDEX;
	const SiftColRel *cr = table ? NULL : sift_col_rel_private(host, CurrentMemoryContext);
	const SiftF2Store *store = table ? sift_f2_store_open(host) : NULL;
	const SiftColSchema *schema = table ? store->schema : cr->schema;
	const int  *first = table ? store->att_first : cr->first;
	EState	   *estate = spec->exec != NULL && spec->exec->ps != NULL ? spec->exec->ps->state : NULL;
	ParamListInfo params = estate != NULL ? estate->es_param_list_info : NULL;
	SiftAggInput in;

	if (table)
		sift_agg_input_init_table(&in, host);
	else
		sift_agg_input_init_rel(&in, host);
	if (estate != NULL)
		sift_agg_input_bind(&in, estate);
	*n = 0;
	foreach_ptr(Node, clause, spec->vqual)
	{
		SiftAggRangeSet set;
		SiftColPrune *kids;
		bool		ok;

		if (*n < SIFT_AGG_MAX_SETS && (sift_f2_agg_range_test(&in, schema, first, clause, &zones[*n]) || (!table && net_test(host, cr, &in, clause, &zones[*n]))))
		{
			(*n)++;
			continue;
		}
		if (*n == SIFT_AGG_MAX_SETS || !sift_agg_ranges_of(CurrentMemoryContext, clause, SIFT_AGG_BQ_RELID, params, &in, &set) || set.nranges == 0)
			continue;
		kids = palloc(set.nranges * sizeof(SiftColPrune));
		ok = true;
		for (int i = 0; i < set.nranges && ok; i++)
			ok = range_test(&in, first, &set.range[i], &kids[i]);
		if (ok)
			zones[(*n)++] = (SiftColPrune) {.any = true,.nkids = set.nranges,.kids = kids};
		stats->src_filters += ok && set.periodic;
	}
	star_zone_tests(star, schema, first, table, zones, n);
	return zones;
}

static bool
is_text_type(Oid t)
{
	return t == TEXTOID || t == VARCHAROID;
}

static const Node *
strip_relabel_node(const Node *e)
{
	while (e != NULL && IsA(e, RelabelType))
		e = (const Node *) ((const RelabelType *) e)->arg;
	return e;
}

static int
lower_col_leaf(const SiftColSchema *schema, const int *first, const SiftAggInput *in, const Node *e, Oid *collid)
{
	const FuncExpr *fn;
	const Var  *v;
	int			att,
				leaf;
	const SiftColDef *d;

	e = strip_relabel_node(e);
	if (e == NULL || !IsA(e, FuncExpr))
		return -1;
	fn = (const FuncExpr *) e;
	if (fn->funcid != F_LOWER_TEXT || list_length(fn->args) != 1)
		return -1;
	v = (const Var *) strip_relabel_node(linitial(fn->args));
	if (v == NULL || !IsA(v, Var) || v->varno != SIFT_AGG_BQ_RELID || v->varlevelsup != 0 ||
		v->varattno <= 0 || !is_text_type(v->vartype))
		return -1;
	if (in != NULL)
	{
		const int	col = index_col(in, v->varattno);

		if (col < 0 || col >= in->nkeys)
			return -1;
		att = col + 1;
	}
	else
		att = v->varattno;
	leaf = first[att];
	if (leaf < 0 || leaf >= schema->ncols)
		return -1;
	d = &schema->cols[leaf];
	if (d->store != SIFT_COLS_STR || sift_col_def_is_wide(d) || d->lane != 0 || d->parent >= 0 || d->path[0] != '\0')
		return -1;
	*collid = fn->inputcollid;
	return leaf;
}

static bool
eval_const_or_runtime(const SiftAggSpec *spec, const Node *r, Datum *out, bool *isnull)
{
	PlanState  *ps = spec->exec != NULL ? spec->exec->ps : NULL;

	if (IsA(r, Const))
	{
		*isnull = ((const Const *) r)->constisnull;
		*out = ((const Const *) r)->constvalue;
		return true;
	}
	if (ps != NULL && !contain_var_clause((Node *) r) && !contain_volatile_functions((Node *) r))
	{
		ExprState  *es = ExecInitExpr((Expr *) r, ps);

		*out = ExecEvalExprSwitchContext(es, GetPerTupleExprContext(ps->state), isnull);
		return true;
	}
	return false;
}

static bool
str_has_upper_or_high(const char *s, uint32 len, bool *has_high)
{
	bool		up = false;

	*has_high = false;
	for (uint32 i = 0; i < len; i++)
	{
		if ((uint8) s[i] >= 0x80)
			*has_high = true;
		else if (s[i] >= 'A' && s[i] <= 'Z')
			up = true;
	}
	return up;
}

static bool
extract_iin_pred(const SiftAggSpec *spec, const SiftColSchema *schema, const int *first, const SiftAggInput *in,
				 const Node *clause, SiftColPred *pred)
{
	Oid			collid = InvalidOid,
				opcoll = InvalidOid;
	int			leaf = -1;
	const Node *r = NULL;
	bool		is_arr = false,
				isnull = false;
	Datum		d = 0;

	if (IsA(clause, OpExpr))
	{
		const OpExpr *op = (const OpExpr *) clause;
		const Node *a,
				   *b;

		if (list_length(op->args) != 2 || op->opno != TextEqualOperator)
			return false;
		a = linitial(op->args);
		b = lsecond(op->args);
		if ((leaf = lower_col_leaf(schema, first, in, a, &collid)) >= 0)
			r = b;
		else if ((leaf = lower_col_leaf(schema, first, in, b, &collid)) >= 0)
			r = a;
		else
			return false;
		if (!is_text_type(exprType(r)))
			return false;
		opcoll = op->inputcollid;
	}
	else if (IsA(clause, ScalarArrayOpExpr))
	{
		const ScalarArrayOpExpr *sa = (const ScalarArrayOpExpr *) clause;

		if (!sa->useOr || sa->opno != TextEqualOperator || list_length(sa->args) != 2)
			return false;
		leaf = lower_col_leaf(schema, first, in, linitial(sa->args), &collid);
		if (leaf < 0)
			return false;
		r = lsecond(sa->args);
		if (!is_text_type(get_element_type(exprType(r))))
			return false;
		opcoll = sa->inputcollid;
		is_arr = true;
	}
	else
		return false;

	if (!OidIsValid(collid) || !sift_ctype_is_c(collid) || !OidIsValid(opcoll) || !get_collation_isdeterministic(opcoll))
		return false;
	if (!eval_const_or_runtime(spec, r, &d, &isnull))
		return false;
	if (isnull)
	{
		*pred = (SiftColPred) {.col = leaf,.op = SIFT_COLOP_IIN,.nvals = 0,.collid = collid};
		return true;
	}
	if (!is_arr)
	{
		text	   *t = DatumGetTextPP(d);
		uint32		len = VARSIZE_ANY_EXHDR(t);
		const char *s = VARDATA_ANY(t);
		bool		hi,
					up = str_has_upper_or_high(s, len, &hi);
		SiftColValue *v;

		if (hi)
			return false;
		if (up)
		{
			*pred = (SiftColPred) {.col = leaf,.op = SIFT_COLOP_IIN,.nvals = 0,.collid = collid};
			return true;
		}
		v = palloc0_object(SiftColValue);
		v->v.s = memcpy(palloc(Max(len, 1)), s, len);
		v->len = len;
		*pred = (SiftColPred) {.col = leaf,.op = SIFT_COLOP_IIN,.nvals = 1,.vals = v,.collid = collid};
		return true;
	}
	{
		ArrayType  *a = DatumGetArrayTypeP(d);
		Datum	   *el;
		bool	   *nulls;
		int			n,
					m = 0;
		SiftColValue *vals;

		deconstruct_array(a, ARR_ELEMTYPE(a), -1, false, TYPALIGN_INT, &el, &nulls, &n);
		vals = palloc0(Max(n, 1) * sizeof(SiftColValue));
		for (int i = 0; i < n; i++)
		{
			text	   *t;
			uint32		len;
			const char *s;
			bool		hi,
						up;

			if (nulls[i])
				continue;
			t = DatumGetTextPP(el[i]);
			len = VARSIZE_ANY_EXHDR(t);
			s = VARDATA_ANY(t);
			up = str_has_upper_or_high(s, len, &hi);
			if (hi)
				return false;
			if (!up)
				vals[m++] = (SiftColValue) {.v.s = memcpy(palloc(Max(len, 1)), s, len),.len = len};
		}
		*pred = (SiftColPred) {.col = leaf,.op = SIFT_COLOP_IIN,.nvals = m,.vals = vals,.collid = collid};
		return true;
	}
}

/*
 * Shredded JSONB path comparison in vqual -> SiftColPred with exc_pass = true so clean granules
 * prune via zone maps and skip indexes while dirty granules (SEC_VARIANT_EXC) pass through to vqual.
 */
static bool
extract_json_leaf_pred(const SiftAggSpec *spec, const SiftColSchema *schema, const Node *clause, SiftColPred *pred)
{
	static const SiftColOp ops[] = {0, SIFT_COLOP_LT, SIFT_COLOP_LE, SIFT_COLOP_EQ, SIFT_COLOP_GE, SIFT_COLOP_GT, SIFT_COLOP_NE};
	const OpExpr *op;
	const Var  *v;
	const Node *r;
	Oid			opno;
	Oid			rtype;
	Datum		val;
	bool		isnull = false;
	int			leaf,
				base;
	const SiftColDef *d;

	if (!IsA(clause, OpExpr))
		return false;
	op = (const OpExpr *) clause;
	if (list_length(op->args) != 2)
		return false;
	opno = op->opno;
	v = (const Var *) strip_relabel_node(linitial(op->args));
	r = strip_relabel_node(lsecond(op->args));
	if (v == NULL || !IsA(v, Var) || v->varno != SIFT_AGG_BQ_RELID || v->varlevelsup != 0 ||
		!sift_agg_vatt_is_json(v->varattno) || sift_agg_vatt_is_member(v->varattno))
	{
		v = (const Var *) r;
		r = strip_relabel_node(linitial(op->args));
		opno = get_commutator(opno);
		if (v == NULL || !IsA(v, Var) || v->varno != SIFT_AGG_BQ_RELID || v->varlevelsup != 0 ||
			!sift_agg_vatt_is_json(v->varattno) || sift_agg_vatt_is_member(v->varattno) || !OidIsValid(opno))
			return false;
	}
	leaf = sift_agg_vatt_leaf(v->varattno);
	if (leaf < 0 || leaf >= schema->ncols)
		return false;
	d = &schema->cols[leaf];
	if (d->parent >= 0 || d->lane != 0 || sift_col_def_is_wide(d))
		return false;
	base = v->varattno - leaf;
	if (!eval_const_or_runtime(spec, r, &val, &isnull) || isnull)
		return false;
	rtype = exprType(r);
	if (base == SIFT_AGG_JTEXT_VATT && v->vartype == TEXTOID && d->store == SIFT_COLS_STR)
	{
		text	   *t;
		uint32		len;
		const char *s;
		char	   *copy;
		SiftColValue *cv;

		if (opno != TextEqualOperator || rtype != TEXTOID || !sift_text_bytes_equal(op->inputcollid))
			return false;
		t = DatumGetTextPP(val);
		len = VARSIZE_ANY_EXHDR(t);
		s = VARDATA_ANY(t);
		copy = palloc(len + 1);
		memcpy(copy, s, len);
		copy[len] = '\0';
		if (!sift_agg_json_text_unambiguous(copy))
		{
			pfree(copy);
			return false;
		}
		cv = palloc0_object(SiftColValue);
		cv->v.s = copy;
		cv->len = len;
		*pred = (SiftColPred) {.col = leaf,.op = SIFT_COLOP_EQ,.nvals = 1,.vals = cv,.collid = op->inputcollid,.exc_pass = true};
		return true;
	}
	if (base == SIFT_AGG_JF8_VATT && (v->vartype == FLOAT8OID || v->vartype == FLOAT4OID) &&
		(d->store == SIFT_COLS_F8 || d->store == SIFT_COLS_F4) && (rtype == FLOAT8OID || rtype == FLOAT4OID))
	{
		Oid			family = get_opclass_family(GetDefaultOpClass(v->vartype, BTREE_AM_OID));
		int			strategy = get_op_opfamily_strategy(opno, family);
		SiftColValue *cv;

		if (strategy == 0)
			strategy = sift_agg_qual_private_strategy(opno, family);
		if (strategy <= 0 || strategy >= lengthof(ops))
			return false;
		cv = palloc0_object(SiftColValue);
		cv->v.f = rtype == FLOAT4OID ? (double) DatumGetFloat4(val) : DatumGetFloat8(val);
		*pred = (SiftColPred) {.col = leaf,.op = ops[strategy],.nvals = 1,.vals = cv,.exc_pass = true};
		return true;
	}
	if ((base == SIFT_AGG_JINT_VATT || base == SIFT_AGG_JHELD_VATT) && d->store == SIFT_COLS_INT &&
		sift_int_pair(v->vartype, rtype))
	{
		Oid			family = get_opclass_family(GetDefaultOpClass(v->vartype, BTREE_AM_OID));
		int			strategy = get_op_opfamily_strategy(opno, family);
		SiftColValue *cv;

		if (strategy == 0)
			strategy = sift_agg_qual_private_strategy(opno, family);
		if (strategy <= 0 || strategy >= lengthof(ops))
			return false;
		cv = palloc0_object(SiftColValue);
		cv->v.i = rtype == INT2OID ? DatumGetInt16(val) : rtype == INT4OID ? DatumGetInt32(val) : DatumGetInt64(val);
		*pred = (SiftColPred) {.col = leaf,.op = ops[strategy],.nvals = 1,.vals = cv,.exc_pass = true};
		return true;
	}
	return false;
}

static void
agg_ext_preds(const SiftAggSpec *spec, const SiftColSchema *schema, const int *first, const SiftAggInput *in, SiftColPred **out, int *nout)
{
	SiftColPred *preds;
	int			n = 0;

	*out = NULL;
	*nout = 0;
	if (spec->vqual == NIL)
		return;
	preds = palloc(list_length(spec->vqual) * sizeof(SiftColPred));
	foreach_ptr(Node, clause, spec->vqual)
		if (extract_iin_pred(spec, schema, first, in, clause, &preds[n]) ||
			extract_json_leaf_pred(spec, schema, clause, &preds[n]))
			n++;
	*out = preds;
	*nout = n;
}

void
sift_f2_agg_ext_preds(const SiftAggSpec *spec, const SiftColSchema *schema, const int *first, SiftColPred **out, int *nout)
{
	agg_ext_preds(spec, schema, first, NULL, out, nout);
}

void
sift_f2_agg_scan_set_ext(IndexScanDesc scan, const SiftAggSpec *spec, Relation index)
{
	SiftAggInput in = {0};
	SiftColPred *ext;
	int			next;

	sift_agg_input_init_rel(&in, index);
	agg_ext_preds(spec, sift_col_rel(index)->schema, sift_col_rel(index)->first, &in, &ext, &next);
	if (next > 0)
	{
		sift_f2_scan_set_ext_preds(scan, ext, next, NULL);
		sift_f2_scan_set_ext_recheck(scan);
	}
}

/* Format 2.1 SEC_DYN_JSONB granule-pruning predicates extracted from spec->vqual */
static bool
dyn_const_text_eq(const Node *n, const char *lit)
{
	const Const *c = (const Const *) strip_relabel_node(n);
	text	   *t;
	size_t		len = strlen(lit);

	if (c == NULL || !IsA(c, Const) || c->constisnull || c->consttype != TEXTOID)
		return false;
	t = DatumGetTextPP(c->constvalue);
	return VARSIZE_ANY_EXHDR(t) == len && memcmp(VARDATA_ANY(t), lit, len) == 0;
}

static bool
dyn_typeof_number_key(const Node *clause, AttrNumber jsonb_att, const char **key_out)
{
	const OpExpr *op = (const OpExpr *) clause;
	const FuncExpr *fn;
	const Node *other;
	const Var  *doc;
	const char *key;

	if (clause == NULL || !IsA(clause, OpExpr) || op->opno != TextEqualOperator || list_length(op->args) != 2)
		return false;
	fn = (const FuncExpr *) strip_relabel_node(linitial(op->args));
	other = lsecond(op->args);
	if (fn == NULL || !IsA(fn, FuncExpr) || fn->funcid != F_JSONB_TYPEOF)
	{
		fn = (const FuncExpr *) strip_relabel_node(other);
		other = linitial(op->args);
		if (fn == NULL || !IsA(fn, FuncExpr) || fn->funcid != F_JSONB_TYPEOF)
			return false;
	}
	if (list_length(fn->args) != 1 || !dyn_const_text_eq(other, "number"))
		return false;
	if (!sift_agg_json_member((const Expr *) linitial(fn->args), false, &doc, &key))
		return false;
	if (doc->varno != SIFT_AGG_BQ_RELID || doc->varlevelsup != 0)
		return false;
	if (jsonb_att > 0 && doc->varattno != jsonb_att)
		return false;
	*key_out = key;
	return true;
}

static bool
dyn_var_is_jsonb(TupleDesc td, const Var *doc)
{
	Form_pg_attribute att;

	if (doc->varno != SIFT_AGG_BQ_RELID || doc->varlevelsup != 0 ||
		doc->varattno <= 0 || doc->varattno > td->natts)
		return false;
	att = TupleDescAttr(td, doc->varattno - 1);
	return !att->attisdropped && att->atttypid == JSONBOID;
}

static bool
dyn_extract_int_expr(const Node *n, TupleDesc td, AttrNumber *attno_out, const char **key_out, Oid *ltype_out, bool *case_guarded)
{
	const Node *e = strip_relabel_node(n);
	const char *guard_key = NULL;
	const Var  *doc;
	const char *key;
	Oid			typid;

	*case_guarded = false;
	if (e != NULL && IsA(e, CaseExpr))
	{
		const CaseExpr *ce = (const CaseExpr *) e;
		const CaseWhen *cw;

		if (ce->arg != NULL || list_length(ce->args) != 1)
			return false;
		if (ce->defresult != NULL && (!IsA(ce->defresult, Const) || !((const Const *) ce->defresult)->constisnull))
			return false;
		cw = linitial_node(CaseWhen, ce->args);
		if (!dyn_typeof_number_key((const Node *) cw->expr, 0, &guard_key))
			return false;
		*case_guarded = true;
		e = strip_relabel_node((const Node *) cw->result);
	}
	if (e == NULL)
		return false;
	if (IsA(e, CoerceViaIO))
	{
		const CoerceViaIO *cio = (const CoerceViaIO *) e;

		typid = cio->resulttype;
		if (typid != INT8OID && typid != INT4OID && typid != INT2OID)
			return false;
		if (!sift_agg_json_member(cio->arg, true, &doc, &key))
			return false;
	}
	else if (IsA(e, FuncExpr))
	{
		const FuncExpr *fn = (const FuncExpr *) e;

		typid = fn->funcresulttype;
		if (list_length(fn->args) != 1 || (typid != INT8OID && typid != INT4OID && typid != INT2OID))
			return false;
		if (!sift_agg_json_member((const Expr *) linitial(fn->args), false, &doc, &key))
			return false;
	}
	else
		return false;
	if (!dyn_var_is_jsonb(td, doc))
		return false;
	if (guard_key != NULL)
	{
		const CaseExpr *ce = (const CaseExpr *) strip_relabel_node(n);
		const CaseWhen *cw = linitial_node(CaseWhen, ce->args);
		const char *gk2 = NULL;

		if (!dyn_typeof_number_key((const Node *) cw->expr, doc->varattno, &gk2) || strcmp(gk2, key) != 0)
			return false;
	}
	*attno_out = doc->varattno;
	*key_out = key;
	*ltype_out = typid;
	return true;
}

const SiftDynPred *
sift_f2_agg_dyn_preds(const SiftAggSpec *spec, Relation host, int *n)
{
	TupleDesc	tupdesc;
	bool		has_jsonb = false;
	SiftDynPred *out;
	int			nout = 0;

	*n = 0;
	if (spec->vqual == NIL || host == NULL || host->rd_rel->relkind != RELKIND_RELATION)
		return NULL;
	tupdesc = RelationGetDescr(host);
	for (int a = 1; a <= tupdesc->natts; a++)
	{
		Form_pg_attribute att = TupleDescAttr(tupdesc, a - 1);

		if (!att->attisdropped && att->atttypid == JSONBOID)
		{
			has_jsonb = true;
			break;
		}
	}
	if (!has_jsonb)
		return NULL;
	out = palloc(list_length(spec->vqual) * sizeof(SiftDynPred));
	foreach_ptr(Node, clause, spec->vqual)
	{
		const OpExpr *op;
		Oid			opno;
		const Node *lhs,
				   *rhs;
		const Var  *doc;
		AttrNumber	attno = 0;
		const char *key;
		Oid			ltype;
		bool		case_guarded = false;
		Datum		val;
		bool		isnull = false;

		if (!IsA(clause, OpExpr) || list_length(((const OpExpr *) clause)->args) != 2)
			continue;
		op = (const OpExpr *) clause;
		opno = op->opno;
		lhs = linitial(op->args);
		rhs = lsecond(op->args);
		/* 1. (col->>'key') = 'const' */
		if (opno == TextEqualOperator && sift_text_bytes_equal(op->inputcollid))
		{
			const Node *cnode = rhs;

			if (!sift_agg_json_member((const Expr *) lhs, true, &doc, &key) || !dyn_var_is_jsonb(tupdesc, doc))
			{
				cnode = lhs;
				if (!sift_agg_json_member((const Expr *) rhs, true, &doc, &key) || !dyn_var_is_jsonb(tupdesc, doc))
					continue;
			}
			if (exprType(cnode) == TEXTOID && eval_const_or_runtime(spec, cnode, &val, &isnull) && !isnull)
			{
				text	   *t = DatumGetTextPP(val);
				uint32		slen = VARSIZE_ANY_EXHDR(t);
				char	   *copy = palloc(slen + 1);

				memcpy(copy, VARDATA_ANY(t), slen);
				copy[slen] = '\0';
				out[nout++] = (SiftDynPred) {
					.attno = doc->varattno, .key = pstrdup(key), .klen = (uint32) strlen(key),
					.kind = SIFT_DYNP_STR_EQ, .str = copy, .slen = slen,
					.unambig_str = sift_agg_json_text_unambiguous(copy)
				};
				continue;
			}
		}
		/* 2. (col->>'key')::int8/int4/int2 <op> const (or CASE WHEN jsonb_typeof(...)='number' THEN ... END <op> const) */
		if (!dyn_extract_int_expr(lhs, tupdesc, &attno, &key, &ltype, &case_guarded))
		{
			opno = get_commutator(opno);
			if (!OidIsValid(opno) || !dyn_extract_int_expr(rhs, tupdesc, &attno, &key, &ltype, &case_guarded))
				continue;
			rhs = lhs;
		}
		if (sift_int_pair(ltype, exprType(rhs)) && eval_const_or_runtime(spec, rhs, &val, &isnull) && !isnull)
		{
			Oid			rtype = exprType(rhs);
			Oid			family = get_opclass_family(GetDefaultOpClass(ltype, BTREE_AM_OID));
			int			strat = get_op_opfamily_strategy(opno, family);
			int64		v = rtype == INT2OID ? DatumGetInt16(val) : rtype == INT4OID ? DatumGetInt32(val) : DatumGetInt64(val);
			bool		guarded = case_guarded;
			SiftDynPred dp = {.attno = attno, .key = pstrdup(key), .klen = (uint32) strlen(key)};

			if (!guarded)
				foreach_ptr(Node, gclause, spec->vqual)
				{
					const char *gk;

					if (dyn_typeof_number_key(gclause, attno, &gk) && strcmp(gk, key) == 0)
					{
						guarded = true;
						break;
					}
				}
			dp.guarded_num = guarded;
			if (strat == BTEqualStrategyNumber)
			{
				dp.kind = SIFT_DYNP_I64_EQ;
				dp.lo = dp.hi = v;
			}
			else if (strat == BTGreaterStrategyNumber && v < PG_INT64_MAX)
			{
				dp.kind = SIFT_DYNP_I64_RANGE;
				dp.lo = v + 1;
				dp.hi = PG_INT64_MAX;
			}
			else if (strat == BTGreaterEqualStrategyNumber)
			{
				dp.kind = SIFT_DYNP_I64_RANGE;
				dp.lo = v;
				dp.hi = PG_INT64_MAX;
			}
			else if (strat == BTLessStrategyNumber && v > PG_INT64_MIN)
			{
				dp.kind = SIFT_DYNP_I64_RANGE;
				dp.lo = PG_INT64_MIN;
				dp.hi = v - 1;
			}
			else if (strat == BTLessEqualStrategyNumber)
			{
				dp.kind = SIFT_DYNP_I64_RANGE;
				dp.lo = PG_INT64_MIN;
				dp.hi = v;
			}
			else
				continue;
			out[nout++] = dp;
		}
	}
	*n = nout;
	return nout > 0 ? out : NULL;
}
