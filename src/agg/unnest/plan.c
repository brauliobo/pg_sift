/*
 * agg/unnest/plan.c - CROSS JOIN LATERAL unnest(col) AS u(elem), jsonb_to_recordset(col) AS u(c1 t1, ..) (or LEFT JOIN LATERAL ... ON true) over an array column of the fact table as part of the
 * aggregate scan of Sift Aggregate: when the paths of the index keep the array of the column as a list (col[] text, ids[] int4, items[]{sku text, price float8}: a leaf of its lengths and a leaf of its
 * elements or of each key of its objects), the node takes the elements from the index and the keys and aggregates of the statement may name the elements beside the columns of the table
 * (col/f2/agg/unnest/run.h). The WHERE clauses of the table and of the elements are evaluated on the batches, which have no scan keys.
 *
 * The statement reads no other relation. The planning of the lateral relation itself is agg/unnest/jsonb.h.
 */
#include "postgres.h"

#include <math.h>

#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/cost.h"
#include "optimizer/optimizer.h"
#include "parser/parsetree.h"
#include "utils/fmgroids.h"
#include "utils/lsyscache.h"
#include "utils/spccache.h"

#include "agg/bytes.h"
#include "agg/distinct/fused.h"
#include "agg/filter/pg.h"
#include "agg/plan/int.h"
#include "agg/plan/join.h"
#include "agg/plan/part.h"
#include "agg/plan/unnest.h"
#include "agg/cost/card.h"
#include "agg/cost/card_est.h"
#include "agg/cost/model.h"
#include "agg/cost/cost.h"
#include "agg/plan/preagg_am.h"
#include "agg/vexpr.h"
#include "agg/expr/pg.h"
#include "agg/ext.h"
#include "agg/jsonb_check.h"
#include "agg/par/pg.h"
#include "agg/pipe.h"
#include "agg/safety.h"
#include "agg/source_rel.h"
#include "agg/unnest/exists.h"
#include "agg/unnest/jsonb.h"
#include "agg/unnest/late.h"

/* the join is inner or a left one of the unnest with no condition; any other special join is not ours */
static bool
join_kind(PlannerInfo *root, Index elem_rti, bool *left)
{
	*left = false;
	foreach_node(SpecialJoinInfo, sj, root->join_info_list)
	{
		if (sj->jointype != JOIN_LEFT || !bms_equal(sj->min_righthand, bms_make_singleton(elem_rti)) || *left)
			return false;
		*left = true;
	}
	return true;
}

/* what the batches of the scan compute is the month of a date column (the one binning of a key the scan of an unnest does), float8 arithmetic of arguments (agg/plan/rewrite.h) and the PostgreSQL
 * expressions of keys and arguments over the columns of the pairs (agg/expr/pg.h), and no other */
static bool
computes_only_months(const SiftAggSpec *s)
{
	for (int b = 0; b < s->nbins; b++)
	{
		const SiftAggBin *bin = &s->bin[b];
		const Oid	typ = s->key[bin->key].typid;

		if (bin->status != SDB_OK || bin->origin != 0 || !sift_calendar_stride_ok(bin->stride_us) ||
			(typ != DATEOID && typ != TIMESTAMPOID && typ != TIMESTAMPTZOID))
			return false;
	}
	for (int k = 0; k < s->nderive; k++)
		if (s->derive[k].kind != SVD_ARITH && s->derive[k].kind != SVD_PG_EXPR)
			return false;
	for (int i = 0; i < s->nkeys; i++)
		if (s->key[i].derive != 0 && s->derive[s->key[i].derive - 1].kind != SVD_PG_EXPR)
			return false;
	return true;
}

List *
sift_agg_quals_in_order(PlannerInfo *root, List *infos)
{
	List	   *ordered = NIL;

	foreach_node(RestrictInfo, ri, infos)
	{
		QualCost	c;
		int			at = 0;

		cost_qual_eval_node(&c, (Node *) ri->clause, root);
		for (; at < list_length(ordered); at++)
		{
			QualCost	o;

			cost_qual_eval_node(&o, (Node *) ((RestrictInfo *) list_nth(ordered, at))->clause, root);
			if (c.per_tuple < o.per_tuple)
				break;
		}
		ordered = list_insert_nth(ordered, at, ri);
	}
	return ordered;
}

/* a column of the table the scan gives as a datum: a key or argument the pipe computes (its derive) is a datum of its own, from the vectors of its inputs */
static bool
table_datum(const SiftAggCol *c)
{
	return c->src == SAGG_SRC_ATTR && c->derive == 0 && sift_agg_col_class(c) == SAGG_C_DATUM;
}

/* a sift_table's rows reach the pairs as the vectors of its scan, which hold the native classes: no datum and no binning */
static bool
table_rows_ok(const AggPlan *p)
{
	const SiftAggSpec *s = &p->spec;

	if (s->nbins > 0 && !p->ops->jsonb->exact_values)
		return false;
	for (int i = 0; i < s->nkeys; i++)
		if (table_datum(&s->key[i]))
			return false;
	for (int v = 0; v < sift_agg_spec_nvec(s); v++)
		if (sift_agg_vec_col(s, v) != NULL && table_datum(sift_agg_vec_col(s, v)))
			return false;
	return true;
}

typedef bool (*ColTest) (const AggPlan *p, const SiftAggCol *c);

/* a column the scan reads, not one it computes: a computed one passes by its inputs */
static bool
read_passes(const AggPlan *p, const SiftAggCol *c, ColTest test)
{
	return c->derive == 0 && test(p, c);
}

/* a column the statement reads from the table, its fact or the elements, passes test: the keys, the arguments, the FILTER columns, the inputs of what the scan computes and of the residual of a join */
static bool
any_col(const AggPlan *p, ColTest test)
{
	const SiftAggSpec *s = &p->spec;

	for (int i = 0; i < s->nkeys; i++)
		if (read_passes(p, &s->key[i], test))
			return true;
	for (int v = 0; v < sift_agg_spec_nvec(s); v++)
		if (sift_agg_vec_col(s, v) != NULL && read_passes(p, sift_agg_vec_col(s, v), test))
			return true;
	for (int i = 0; i < s->nfcols; i++)
		if (read_passes(p, &s->fcol[i], test))
			return true;
	for (int i = 0; s->ext != NULL && i < s->ext->nrcol; i++)
		if (read_passes(p, &s->ext->rcol[i], test))
			return true;
	for (int d = 0; s->ext != NULL && d < s->ext->ndims; d++)
		for (int k = 0; k < s->ext->dim[d].nkeys; k++)
		{
			SiftAggCol	key;

			if (!sift_agg_xdim_key_is_col(&s->ext->dim[d], k))
				continue;
			key = sift_agg_xdim_key_col(&s->ext->dim[d], k);
			if (test(p, &key))
				return true;
		}
	for (int k = 0; k < s->nderive; k++)
	{
		SiftAggPgItem it;

		if (s->derive[k].kind != SVD_PG_EXPR)
		{
			if (test(p, &s->derive[k].src))
				return true;
			for (int c = 0; c < s->derive[k].ncond; c++)
				if (test(p, &s->derive[k].cond[c]))
					return true;
			continue;
		}
		sift_agg_pgexpr_item(s, &s->derive[k], &it);
		for (int c = 0; c < it.nin; c++)
			if (test(p, &it.col[c]))
				return true;
	}
	if (s->ext != NULL)
		foreach_ptr(List, tq, s->ext->test_quals)
		{
			const Const *ccols = list_length(tq) > 3 ? lsecond((List *) list_nth(tq, 3)) : NULL;
			const bytea *b = ccols != NULL ? DatumGetByteaPP(ccols->constvalue) : NULL;
			const int	n = b != NULL ? (int) (VARSIZE_ANY_EXHDR(b) / sizeof(SiftAggCol)) : 0;

			for (int i = 0; i < n; i++)
			{
				SiftAggCol	c;

				memcpy(&c, VARDATA_ANY(b) + (Size) i * sizeof(SiftAggCol), sizeof(SiftAggCol));
				if (read_passes(p, &c, test))
					return true;
			}
		}
	return false;
}

/* the scan of an unnest reads the values of the leaves of its columns and whether a document has a key, not the type each row's chunk keeps of a key (jsonb_typeof(doc -> 'key')) */
static bool
is_type_tag(const AggPlan *p, const SiftAggCol *c)
{
	return c->jtype && c->typid != BOOLOID &&
		!(p->ops != NULL && p->ops->jsonb != NULL && p->ops->jsonb->unnest_keys && p->ops->jsonb->exact_values);
}

/*
 * a column of the table that no typed leaf holds: a whole document, a numeric read as datums, a type no vector holds, the JSON type of a key (the flag of a test of the elements and what the pipe
 * computes from its inputs, which are tested themselves, are no column of the table)
 */
static bool
is_untyped(const AggPlan *p, const SiftAggCol *col)
{
	const SiftAggCol c = sift_agg_vatt_is_json(col->attno) ? sift_agg_vatt_col(col->attno, col->attno, col->typid, col->scale) : *col;
	const SiftAggClass cls = sift_agg_col_class(&c);

	if (col->src != SAGG_SRC_ATTR || col->derive != 0 || sift_agg_col_is_flag(col))
		return false;
	return is_type_tag(p, &c) || (c.attno >= SIFT_AGG_JLEAF_VATT && c.jleaf == 0) || cls == SAGG_C_DATUM || cls == SAGG_C_NONE;
}

/*
 * a column of the table no vector of the batches of an unnest holds: a datum (a numeric read as datums, a whole array or document, a uuid, a bytea, ..); the batches hold the native classes
 * (sift_agg_unnest_class: a blank-padded text is a text there), a numeric as its scaled integer, the leaves of the paths of a document, its members and whether a row has a key
 */
static bool
is_non_native(const AggPlan *p, const SiftAggCol *c)
{
	const SiftAggClass cls = sift_agg_unnest_class(c->typid);

	return c->src == SAGG_SRC_ATTR && c->jmember == 0 && !sift_agg_vatt_is_json(c->attno) && !sift_agg_col_is_flag(c) &&
		(cls == SAGG_C_NONE || cls == SAGG_C_DATUM || (c->typid == NUMERICOID && c->scale == SIFT_AGG_SCALE_DATUM));
}

/* a column a qual of the table reads that no vector of the batches holds: a document there is only the test IS [NOT] NULL of it, which the store decides on its presence (qual_null_test) */
static bool
is_non_native_qual(const AggPlan *p, const SiftAggCol *c)
{
	return c->typid != JSONBOID && is_non_native(p, c);
}

/* the store scans the elements of an array (SiftJsonbOps) and reads the columns of the table the statement names beside them */
static bool
store_reads_cols(const AggPlan *p)
{
	return p->ops->jsonb != NULL && !any_col(p, is_non_native) && (p->ops->jsonb->exact_values || !any_col(p, is_untyped));
}

/* every row of a table the scan reads again by its address: its arrays are read as the rows the leaves cannot hold */
static void
rows_from_heap(SiftAggExt *x)
{
	x->elem.group_leaf = -1;
	for (int s = 0; s < x->nstreams; s++)
		x->streams[s].group_leaf = -1;
}

static bool
agg_refuse_where(AggPlan *p)
{
	if (p->why == AGG_REFUSE_NONE)
	{
		agg_refused_at(p, AGG_REFUSE_WHERE, NULL);
		sift_agg_single_refused(p);
	}
	return agg_refused_at(p, AGG_REFUSE_WHERE, NULL);
}

bool
sift_agg_unnest_where_order_unsafe(AggPlan *p, List *rinfos)
{
	const bool	raise_rows = p->ops != NULL && p->ops->jsonb != NULL && p->ops->jsonb->unnest_raise_rows;
	bool		where_test = false,
				nontest_raises = false,
				late_nontest = false;

	if (p->tests != NIL)
		foreach_node(RestrictInfo, ri, sift_agg_quals_in_order(p->root, rinfos))
		{
			if (ri->pseudoconstant)
				continue;
			if (sift_agg_unnest_test_ri(p, ri))
				where_test = true;
			else if (agg_planned_qual_may_raise(p->root, sift_agg_strip_safe_json_casts(p, (Node *) ri->clause)))
			{
				nontest_raises = true;
				late_nontest |= where_test;
			}
		}
	return where_test && (raise_rows ? late_nontest : nontest_raises);
}

bool
sift_agg_unnest_where(AggPlan *p)
{
	SiftClause	clause;

	if (p->heap_rows)
		rows_from_heap(p->spec.ext);
	foreach_node(RestrictInfo, ri, sift_agg_quals_in_order(p->root, p->rel->baserestrictinfo))
		if (!sift_agg_unnest_test_ri(p, ri))
			p->spec.ext->heap_where = lappend(p->spec.ext->heap_where, copyObject(ri->clause));
	if (sift_agg_unnest_where_order_unsafe(p, p->rel->baserestrictinfo))
		return agg_refuse_where(p);
	p->spec.ext->late_joined = sift_agg_late_joined(p->spec.ext);
	{
		bool		late_ok;

		p->spec.ext->late_probe = sift_agg_late_probe_plan(p, &late_ok);
		if (!late_ok)
			return agg_refuse_where(p);
	}
	if (p->spec.indexqual == NIL)
		return (p->test_dims != NIL && p->spec.vqual != NIL && agg_planned_virtual_expr_may_raise(p->root, (Node *) p->spec.vqual)) ? agg_refuse_where(p) : true;
	if (!sift_agg_clause_make_params(CurrentMemoryContext, p->spec.indexqual, &p->spec, &clause, NULL))
		return agg_refuse_where(p);
	p->spec.ext->where = p->spec.indexqual;
	p->spec.indexqual = NIL;
	if (any_col(p, is_non_native_qual) ||
		(p->test_dims != NIL && p->spec.vqual != NIL && agg_planned_virtual_expr_may_raise(p->root, (Node *) p->spec.vqual)))
		return agg_refuse_where(p);
	return true;
}

/* a numeric the batches hold as the 64-bit scaled integer of its typmod: a precision of at most 18 digits and a scale of 0 to the precision */
static bool
numeric_num64(const Var *v)
{
	SiftAggInCol col;

	return sift_agg_vec_type(v->vartype, v->vartypmod, &col) && col.type == SVEC_NUM64;
}

/*
 * the batch quals of the table read their columns as the vectors of the batches of the unnest, which hold the native classes only (a whole array or document is no such vector, nor a numeric
 * that is no 64-bit scaled integer); a blank-padded text is no text there where the format keeps no exact values
 */
static bool
vquals_native(const AggPlan *p)
{
	List	   *vars = pull_var_clause((Node *) p->spec.vqual, PVC_RECURSE_PLACEHOLDERS);
	bool		ok = true;

	foreach_node(Var, v, vars)
	{
		const SiftAggClass cls = sift_agg_unnest_class(v->vartype);

		if (sift_agg_vatt_is_json(v->varattno))
			continue;
		ok = cls != SAGG_C_DATUM && cls != SAGG_C_NONE && (v->vartype != NUMERICOID || numeric_num64(v)) && (v->vartype != BPCHAROID || p->ops->jsonb->exact_values);
		if (!ok)
			break;
	}
	list_free(vars);
	return ok;
}

bool
sift_agg_unnest_match_type(Oid typid)
{
	const SiftAggClass cls = sift_agg_unnest_class(typid);

	return cls != SAGG_C_DATUM && cls != SAGG_C_NONE && getBaseType(typid) != NUMERICOID;
}

/* the keys of the joins and the inputs of their residuals are columns the scan matches rows on (sift_agg_unnest_match_type) */
bool
sift_agg_unnest_matches_native(const AggPlan *p)
{
	const SiftAggExt *x = p->spec.ext;

	for (int i = 0; i < x->nrcol; i++)
		if (x->rcol[i].src == SAGG_SRC_ATTR && !sift_agg_unnest_match_type(x->rcol[i].typid))
			return false;
	for (int d = 0; d < x->ndims; d++)
		for (int k = 0; k < x->dim[d].nkeys; k++)
			if (sift_agg_xdim_key_is_col(&x->dim[d], k) && x->dim[d].fsrc[k] == SAGG_SRC_ATTR && !sift_agg_unnest_match_type(x->dim[d].ftype[k]))
				return false;
	return true;
}

/* the compiled statement is one the scan of an unnest computes over the columns its source gives */
static bool
unnest_computes(const AggPlan *p)
{
	return (!p->is_table || table_rows_ok(p)) && computes_only_months(&p->spec) && p->spec.jsonqual == NIL && store_reads_cols(p) && vquals_native(p);
}

/* the statement compiled on the index to what the scan of an unnest computes */
bool
sift_agg_unnest_compile(AggPlan *p, GroupPathExtraData *extra, List *group_exprs)
{
	return sift_agg_compile_on(p, extra, group_exprs) && unnest_computes(p);
}

/* what the unnest scan needs of the compiled statement besides its columns: the quals of the element and of the table run on the batches */
bool
sift_agg_unnest_ready(AggPlan *p)
{
	return unnest_computes(p) && !any_col(p, is_type_tag) && sift_agg_unnest_elem_quals(p) && sift_agg_unnest_where(p) && sift_agg_unnest_matches_native(p);
}

/* the pairs the filter of an aggregate drops are not skipped by an argument PostgreSQL computes for every pair: as the CASE of its filter, the executor leaves them out of the argument; the members of jsonb_each of a map are float8 leaves, a cast of one that raises is the statement's error only where an expression reads it (agg/unnest/late.h), and its filter is a clause of the pairs */
Aggref *
sift_agg_unnest_filter_as_case(const AggPlan *p, Aggref *a)
{
	TargetEntry *te;
	CaseWhen   *when;
	CaseExpr   *c;
	Aggref	   *plain;

	if (p->elem_rel == NULL || (p->xseed != NULL && p->xseed->elem.fn >= SAGG_E_EACH) || a->aggfilter == NULL || list_length(a->args) != 1 || a->aggdistinct != NIL || a->aggorder != NIL)
		return a;
	te = linitial_node(TargetEntry, a->args);
	if (IsA(te->expr, Var) || exprType((Node *) te->expr) != FLOAT8OID ||
		!bms_equal(pull_varnos(p->root, (Node *) list_make2(a->aggfilter, te->expr)), bms_make_singleton(p->elem_rel->relid)))
		return a;
	when = makeNode(CaseWhen);
	when->expr = a->aggfilter;
	when->result = te->expr;
	c = makeNode(CaseExpr);
	c->casetype = FLOAT8OID;
	c->args = list_make1(when);
	c->defresult = (Expr *) makeNullConst(FLOAT8OID, -1, InvalidOid);
	plain = copyObject(a);
	plain->aggfilter = NULL;
	linitial_node(TargetEntry, plain->args)->expr = (Expr *) c;
	return plain;
}

/* one operator per pair, and each group of a distinct count or a percentile keeps the values it sees (7 times a pair that folds into a counter, as measured on 3.7M pairs in 60,000 groups) */
#define HEAVY_AGG_PAIR_FACTOR	6

/* the quals of $n (params) or those whose values the plan knows: the selectivity of a qual of $n is the guess of a generic plan, which the normal plan is priced with too */
static List *
quals_of(const List *quals, bool params)
{
	List	   *out = NIL;

	foreach_node(RestrictInfo, ri, quals)
		if (agg_node_has_extern_param((Node *) ri->clause) == params)
			out = lappend(out, ri);
	return out;
}

/* the rows PostgreSQL expects of an unnesting function over one row: the join of a lookup it has no statistics for is that many */
#define UNNEST_FLOOR_ROWS	100.0

/*
 * the lengths leaf of the array the elements come from: the one the scan reads, the cardinality lane of the head of an image (an image alone has none), or of a table whose rows it reads
 * again by their address, the leaf of the declared list of the column
 */
static int
lengths_leaf(const AggPlan *p)
{
	const SiftAggXElem *e = &p->xseed->elem;

	if (e->image)
		return sift_col_def_arrlen_head(&p->leaves.schema->cols[e->group_leaf]) ? e->group_leaf + 1 : -1;
	return e->group_leaf >= 0 || p->leaves.schema == NULL ? e->group_leaf : sift_agg_unnest_group_of(&p->leaves, e->attno, NULL);
}

/*
 * the rows the join of a row with its elements makes: PostgreSQL prices a set-returning function at a constant count of rows a call (100 for the jsonb ones), the lengths leaf of the
 * array in the index or the table says how many elements a row has (rows with no array have none)
 */
static double
elems_per_row(const AggPlan *p)
{
	const SiftCardStatsView *v = sift_agg_rel_card_view(p->relid, p->is_table);
	const int	gl = lengths_leaf(p);
	const SiftColCardStats *cs = gl >= 0 ? sift_card_col(v, (uint32) gl) : NULL;

	return cs != NULL && cs->total_rows > 0 ? sift_card_mean(cs) * (1.0 - (double) cs->null_rows / cs->total_rows) : -1;
}

double
sift_agg_unnest_rows(const AggPlan *p, double input_rows)
{
	const double per_row = p->elem_rel != NULL && p->series_rel == NULL ? elems_per_row(p) : -1;

	if (per_row < 0 || p->elem_rel->tuples <= 0)
		return input_rows;
	return clamp_row_est((p->xseed != NULL && p->xseed->elem.semi ? input_rows : input_rows / p->elem_rel->tuples) * per_row);
}

/* the leaf of the statistics a key reads: the leaf of a key of a document, the column of an element, the first leaf of an attribute of the index; -1: none */
static int
key_leaf(const AggPlan *p, const SiftAggCol *k)
{
	if (k->derive > 0 || k->jmember > 0 || k->jtype)
		return -1;
	if (k->jleaf > 0)
		return k->jleaf - 1;
	if (k->src == SAGG_SRC_ELEM)
		return k->slot < p->xseed->elem.ncols && !p->xseed->elem.image ? p->xseed->elem.col_leaf[k->slot] : -1;
	return k->src == SAGG_SRC_ATTR && p->index != NULL ? sift_agg_rel_card_leaf(p->index->indexoid, k->attno - 1) : -1;
}

double
sift_agg_unnest_floor_groups(const AggPlan *p, double input_rows)
{
	const SiftCardStatsView *v = sift_agg_rel_card_view(p->relid, p->is_table);
	const double per_row = p->xseed != NULL && p->elem_rel != NULL ? elems_per_row(p) : -1,
				scan = p->rel->rows * per_row;
	double		nd = 1;

	if (v == NULL || per_row < 0 || p->spec.nsets > 0 || input_rows > UNNEST_FLOOR_ROWS || scan <= input_rows)
		return -1;
	for (int j = 0; j < p->spec.nkeys; j++)
	{
		const int	leaf = key_leaf(p, &p->spec.key[j]);

		if (leaf < 0 || (uint32) leaf >= v->ncols || !(v->cols[leaf].flags & SIFT_CSTAT_HAS_NDV))
			return -1;
		nd *= Max(v->cols[leaf].ndv_est, 1.0);
	}
	return Max(Min(sqrt(input_rows * scan), nd), 1.0);
}

/* the tuples an element of a row read again costs beyond the one its function makes: read back and deformed, then its columns made the cells of the vectors of the pairs (measured: at 1,500 and
 * 20,000 rows of 1.6 elements, jsonb_to_recordset read so runs at 1.0 to 1.4 times the normal plan) */
#define REREAD_ELEM_TUPLES	2

/* the rows whose array or one of whose elements the leaves cannot hold: the most of the leaves of the array the statement reads, as the store counts them (agg/cost/card_est.h) */
static double
unheld_rows(const AggPlan *p)
{
	const SiftCardStatsView *v = sift_agg_rel_card_view(p->relid, p->is_table);
	const SiftAggXElem *e = &p->xseed->elem;
	double		rows = 0;

	for (int c = -1; v != NULL && c < e->ncols; c++)
	{
		const int	leaf = c < 0 ? e->group_leaf : e->col_leaf[c];

		if (leaf >= 0 && (uint32) leaf < v->ncols)
			rows = Max(rows, (double) v->cols[leaf].unheld_rows);
	}
	return Min(rows, p->rel->rows);
}

/*
 * the rows read again by their address, whose arrays no leaves hold (every row of a sift_table without them, else those the store counts): each is fetched and its array taken apart by the
 * function of the statement, priced as the normal plan prices a call of the function and the tuples of its rows; a qual only the row decides is decided after the fetch, so every row of the table
 * is read again for it
 */
static Cost
reread_cost(const AggPlan *p)
{
	const double rows = p->xseed->elem.group_leaf >= 0 ? unheld_rows(p) : p->heap_rows ? p->rel->tuples : p->rel->rows;
	const Path *fn = p->elem_rel->cheapest_total_path;

	return rows * (sift_agg_fetch_cost(p->is_table) + fn->total_cost + p->elem_rel->rows * cpu_tuple_cost * REREAD_ELEM_TUPLES);
}

/*
 * the operators each row of a granule read costs whatever the scan keys leave of it: the predicates of the rows are tested on it, the key columns, the layout of its arrays and the chunks of the
 * elements are taken apart whole, and only the elements of the rows the scan keys of the key columns keep are decoded (col/f2/sink/ext.h). Measured: 50 ns a row of 3 map members and 63 ns a row
 * of 12 past the 6 to 9 ns of the scan of the rows alone, whether the scan keys keep 0.1% or 3% of the rows; on the scale of the normal plans' prices that is 6 to 8 operators (a month of
 * one entity of agg/natural_cost runs at 2.8 times the b-tree plan, the scan of a map member of the plan gate's bench_each_map at 0.27 times the normal plan)
 */
#define PULL_ROW_OPS	8

double
sift_agg_unnest_read_share(AggPlan *p, double join_rows)
{
	return Min(Min(sift_agg_granule_rows(p->root, p->rel, &p->spec, sift_agg_plan_bound_scan(p)) / Max(p->rel->tuples, 1.0), 1.0), sift_agg_plan_read_share(p, join_rows));
}

/*
 * the rows of the granules the zones of the quals of the table leave, which a column the rows are not ordered by does not narrow, are read, and the pairs of the rows the scan keys of the key
 * columns keep are decoded; the pairs of the statement stand for no fewer rows of the table than PostgreSQL clamps its estimate to (one row). The rows read take the guess of a generic plan for a
 * qual of $n, as the rows of the normal plan do: priced for every row against a normal plan priced for the guess, the scan lost to a plan it runs in half the time (col/agg/generic)
 */
static Cost
residual_qual_per_tuple(const AggPlan *p, const List *quals)
{
	Cost		total = 0.0;

	foreach_node(RestrictInfo, r, quals)
	{
		QualCost	qc;

		if (!list_member_ptr(p->key_quals, r) && IsA(r->clause, ScalarArrayOpExpr) &&
			!((const ScalarArrayOpExpr *) r->clause)->useOr)
		{
			cost_qual_eval_node(&qc, (Node *) r->clause, p->root);
			total += qc.per_tuple;
		}
	}
	return total;
}

Cost
sift_agg_unnest_pairs_cost(AggPlan *p, const RelOptInfo *input_rel)
{
	const List *quals = p->rel->baserestrictinfo;
	const double fact_kept = p->elem_rel != NULL && p->elem_rel->tuples > 0 ? input_rel->rows / p->elem_rel->tuples : input_rel->rows;
	const double dim_sel = p->xseed != NULL && p->xseed->ndims > 0 ? Min(Max(fact_kept / Max(p->rel->rows, 1.0), 0.0), 1.0) : 1.0;
	const double guess = clauselist_selectivity(p->root, quals_of(quals, true), 0, JOIN_INNER, NULL),
				unnest_rows = sift_agg_unnest_rows(p, input_rel->rows),
				read = sift_agg_unnest_read_share(p, input_rel->rows);
	const double pull_share = dim_sel < 1.0 ? Min(read, read * dim_sel + 1.75 * read / PULL_ROW_OPS) : read;
	const Cost	res_qual = residual_qual_per_tuple(p, quals);
	int			heavy = 0;
	int			fused_cols = 0;

	for (int j = 0; p->spec.nkeys > 0 && j < p->spec.naggs; j++)
	{
		const SiftAggCall *a = &p->spec.agg[j];

		if (sift_agg_distinct_fusable(a))
		{
			int			same = 0;

			for (int prev = 0; prev < j; prev++)
				if (sift_agg_distinct_fusable(&p->spec.agg[prev]) && sift_agg_col_same(&p->spec.agg[prev].arg, &a->arg))
					same++;
			/* Up to SIFT_FUSED_MAX_ARMS fusable COUNT(DISTINCT col) share one fused distinct probe */
			if (same % SIFT_FUSED_MAX_ARMS == 0)
				fused_cols++;
		}
		else
			heavy += sift_agg_kind_distinct(a->kind) || a->kind == SAGG_OSA;
	}
	heavy += fused_cols;
	return (unnest_rows * (1 + HEAVY_AGG_PAIR_FACTOR * heavy) + pull_share * guess * p->rel->tuples * PULL_ROW_OPS) * cpu_operator_cost + pull_share * guess * p->rel->tuples * res_qual + reread_cost(p);
}

/* what the native plan of a map over the fact rows costs with them in the cache: their read, a full run of the function scan a row and a tuple a pair it emits (as agg/cost/read.c prices a lateral unnest probe) and the sort of the pairs its grouping runs */
static Cost
native_map_cost(PlannerInfo *root, const RelOptInfo *fact, const RelOptInfo *elem, double per_row)
{
	const double pairs = fact->rows * per_row;

	return sift_agg_native_read_cost(root, fact) + fact->rows * elem->cheapest_total_path->total_cost +
		pairs * (cpu_tuple_cost + 2.0 * log2(Max(pairs, 2.0)) * cpu_operator_cost);
}

/*
 * The native plan of a map whose fact rows a btree finds in the cache costs less than the least the scan pays before its first row, with or without a derived preaggregate. PostgreSQL
 * prices the read for a heap it fetches from disk, so its price of the fact cannot decide it. The statement reads the fact and its map alone.
 */
bool
sift_agg_unnest_native_wins(const AggPlan *p, Cost startup_cost)
{
	const bool	map = p->xseed != NULL && (p->xseed->elem.fn == SAGG_E_EACH || p->xseed->elem.fn == SAGG_E_EACH_TEXT);
	const double per_row = map ? elems_per_row(p) : -1;

	if (per_row >= 0 && bms_num_members(p->root->all_baserels) == 2 &&
		p->rel->cheapest_total_path != NULL && !sift_path_disabled(p->rel->cheapest_total_path))
	{
		const SiftCardStatsView *v = sift_agg_rel_card_view(p->relid, p->is_table);
		const double open_pages = 1.0 + (v != NULL ? Max(1.0, (double) v->nfiles) : 1.0);
		Cost		spc_random;

		get_tablespace_page_costs(p->rel->reltablespace, &spc_random, NULL);
		if (native_map_cost(p->root, p->rel, p->elem_rel, per_row) < startup_cost + open_pages * spc_random)
		{
			sift_agg_refuse("single", AGG_REFUSE_COST, "a btree read of the few cached fact rows and the pairs of their maps costs less than opening the scan", 0, -1);
			return true;
		}
	}
	return false;
}

static void
try_fact(PlannerInfo *root, RelOptInfo *input_rel, RelOptInfo *output_rel, RelOptInfo *fact, RelOptInfo *elem_rel, GroupPathExtraData *extra, List *group_exprs)
{
	SiftAggElemRte rte;
	SiftAggRelSource *src;
	int			nsrc;
	bool		left;

	if (!sift_agg_plan_fact_ok(root, fact) || !sift_agg_unnest_rte(root, fact, elem_rel, &rte) || !join_kind(root, elem_rel->relid, &left))
		return;
	src = sift_agg_rel_sources_alloc(root, fact, &nsrc);
	for (int i = 0; i < nsrc; i++)
	{
		AggPlan		p = {.root = root,.rel = fact,.pg_input = input_rel,.out = output_rel};
		Relation	rel = sift_agg_source_open(src[i].reloid, src[i].is_table, AccessShareLock, NULL);

		if (sift_agg_plan_bind(&p, &src[i], rel) && sift_agg_unnest_seed(&p, elem_rel, &rte, left))
		{
			p.check_path_avg = p.ops->zone != NULL && p.ops->jsonb != NULL && p.ops->jsonb->float8_paths_bounded != NULL;
			sift_agg_unnest_tests_beside(&p, &rte, output_rel, extra, NIL);
			if (sift_agg_compile_on(&p, extra, group_exprs) && sift_agg_unnest_ready(&p))
				sift_agg_add_join_path(&p, group_exprs, (List *) extra->havingQual, NIL, 0, sift_agg_unnest_pairs_cost(&p, input_rel), input_rel->rows);
		}
		sift_agg_source_close(rel, src[i].is_table, NoLock);
	}
}

/*
 * Narrow the default 100-row FunctionScan estimate of a lateral jsonb_each / jsonb_each_text to the elements the lengths leaf counts when it is the sole companion of a fact that
 * PostgreSQL reads for less than opening a Sift scan (a btree lookup priced as the cache holds its pages), so the native plan sorts the pairs the rows have, not 100 a row.
 */
void
sift_agg_unnest_apply_rel(PlannerInfo *root, RelOptInfo *rel, RangeTblEntry *rte)
{
	int			fact_rti;
	RelOptInfo *fact;
	SiftAggElemRte erte;
	SiftAggRelSource *src;
	int			nsrc;

	if (rte->rtekind != RTE_FUNCTION || !rte->lateral || rel->reloptkind != RELOPT_BASEREL ||
		rel->baserestrictinfo != NIL || bms_num_members(rel->lateral_relids) != 1 ||
		bms_num_members(root->all_baserels) != 2)
		return;
	fact_rti = bms_singleton_member(rel->lateral_relids);
	if (fact_rti <= 0 || fact_rti >= root->simple_rel_array_size)
		return;
	fact = root->simple_rel_array[fact_rti];
	if (fact == NULL || fact->reloptkind != RELOPT_BASEREL || fact->baserestrictinfo == NIL ||
		fact->cheapest_total_path == NULL || sift_path_disabled(fact->cheapest_total_path) ||
		sift_agg_native_read_cost(root, fact) >= SIFT_OPEN_OPS * cpu_operator_cost ||
		!sift_agg_plan_fact_ok(root, fact) ||
		!sift_agg_unnest_rte_joined(root, fact, rel, &erte) ||
		(erte.fn != SAGG_E_EACH && erte.fn != SAGG_E_EACH_TEXT))
		return;
	src = sift_agg_rel_sources_alloc(root, fact, &nsrc);
	for (int i = 0; i < nsrc; i++)
	{
		AggPlan		p = {.root = root,.rel = fact};
		Relation	srel = sift_agg_source_open(src[i].reloid, src[i].is_table, AccessShareLock, NULL);
		double		per_row = -1;

		if (sift_agg_plan_bind(&p, &src[i], srel) && sift_agg_unnest_seed(&p, rel, &erte, false))
			per_row = elems_per_row(&p);
		sift_agg_source_close(srel, src[i].is_table, NoLock);
		if (per_row > 0 && per_row < rel->rows)
		{
			rel->rows = clamp_row_est(per_row);
			rel->tuples = rel->rows;
			foreach_ptr(Path, path, rel->pathlist)
				path->rows = rel->rows;
			return;
		}
	}
}

void
sift_agg_unnest_upper_paths(PlannerInfo *root, RelOptInfo *input_rel, RelOptInfo *output_rel, void *extra)
{
	List	   *group_exprs;
	Relids		base = sift_agg_plan_base_relids(root, input_rel);
	int			a,
				b;

	if (!sift_agg_plan_query_ok(root, output_rel) || bms_num_members(base) != 2)
		return;
	a = bms_next_member(base, -1);
	b = bms_next_member(base, a);
	group_exprs = sift_agg_group_exprs_of(root);
	try_fact(root, input_rel, output_rel, root->simple_rel_array[a], root->simple_rel_array[b], (GroupPathExtraData *) extra, group_exprs);
	try_fact(root, input_rel, output_rel, root->simple_rel_array[b], root->simple_rel_array[a], (GroupPathExtraData *) extra, group_exprs);
}
