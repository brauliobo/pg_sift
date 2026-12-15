/* Estimates aggregate scan costs from the rows, groups and stored columns that survive pruning. */
#include "postgres.h"

#include "access/sysattr.h"
#include "access/table.h"
#include "catalog/index.h"
#include "catalog/pg_statistic.h"
#include "catalog/pg_type_d.h"
#include "nodes/bitmapset.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "nodes/pathnodes.h"
#include "optimizer/cost.h"
#include "optimizer/optimizer.h"
#include "parser/parsetree.h"
#include "rewrite/rewriteManip.h"
#include "utils/fmgroids.h"
#include "utils/lsyscache.h"
#include "utils/memutils.h"
#include "utils/selfuncs.h"
#include "utils/syscache.h"

#include "agg/acc_type.h"
#include "agg/cost/model.h"
#include "agg/cost/cost.h"
#include "agg/ht/ht.h"
#include "agg/safety.h"
#include "agg/engine.h"
#include "agg/qual/bqual.h"
#include "agg/cost/card.h"
#include "agg/expr/pg.h"
#include "agg/plan/join.h"
#include "agg/unnest/jsonb.h"
#include "agg/vexpr.h"
#include "core/store/ops.h"
#include "core/visibility/visibility.h"

static const SiftCardStatsView *
index_view(const IndexOptInfo *ix) { return ix == NULL || ix->hypothetical ? NULL : sift_agg_rel_card_view(ix->indexoid, false); }

#define SIFT_CORR_CLUSTERED	0.7		/* the |correlation| from which a column counts as following the order of the rows */
#define SIFT_WORD_BYTES		sizeof(int64)

/* the share of its granules a column spread by chance leaves for a qual of selectivity sel: a granule is left unless none of its rows passes (Yao) */
static double
yao_share(double sel)
{
	return sel >= 1.0 ? 1.0 : -expm1(sift_f2_granule_rows() * log1p(-sel));
}

/* |correlation| of the column of a Var with the order of the rows, from its statistics; 0 without them. strict_lead rejects non-leading columns on an ordered index whose heap order differs. */
static double
var_correlation(PlannerInfo *root, Node *var, AttrNumber lead_att, bool strict_lead)
{
	VariableStatData vd;
	AttStatsSlot slot;
	double		corr = 0;

	if (lead_att > 0 && IsA(var, Var) && ((Var *) var)->varattno == lead_att)
		return 1.0;
	if (lead_att < 0 || (strict_lead && lead_att > 0))
		return 0.0;

	examine_variable(root, var, 0, &vd);
	if (HeapTupleIsValid(vd.statsTuple) && get_attstatsslot(&slot, vd.statsTuple, STATISTIC_KIND_CORRELATION, InvalidOid, ATTSTATSSLOT_NUMBERS))
	{
		corr = slot.nnumbers > 0 ? fabs(slot.numbers[0]) : 0;
		free_attstatsslot(&slot);
	}
	ReleaseVariableStats(vd);
	return corr;
}

double
sift_agg_var_clustered(PlannerInfo *root, Node *var, AttrNumber lead_att)
{
	return Min(Max((var_correlation(root, var, lead_att, true) - SIFT_CORR_CLUSTERED) / (1.0 - SIFT_CORR_CLUSTERED), 0.0), 1.0);
}

/* an operator that is an equality or an ordering comparison, by its estimator */
bool
sift_agg_ordering_op(Oid opno)
{
	const RegProcedure rest = get_oprrest(opno);

	return rest == F_EQSEL || rest == F_SCALARLTSEL || rest == F_SCALARLESEL || rest == F_SCALARGTSEL || rest == F_SCALARGESEL;
}

/* the clause compares a column with the order of its values (a comparison, a list of constants, a test for NULL): what the zone of a granule can answer */
static bool
zone_answers(const Expr *clause)
{
	if (IsA(clause, BoolExpr) && ((const BoolExpr *) clause)->boolop == OR_EXPR)
	{
		foreach_ptr(Expr, arm, ((const BoolExpr *) clause)->args)
			if (!zone_answers(arm))
				return false;
		return true;
	}
	if (IsA(clause, NullTest))
		return true;
	if (IsA(clause, OpExpr))
		return sift_agg_ordering_op(((const OpExpr *) clause)->opno);
	return IsA(clause, ScalarArrayOpExpr) && sift_agg_ordering_op(((const ScalarArrayOpExpr *) clause)->opno);
}

/*
 * the share of the granules a clause leaves: a column that follows the order of the rows keeps the share of the rows, from |correlation| 0.7 up to Yao's at 0.7 and below (agg/cost/price.c); a clause
 * no zone answers leaves every granule
 */
static double
clause_share(PlannerInfo *root, RestrictInfo *ri, AttrNumber lead_att, bool strict_lead)
{
	const double sel = zone_answers(ri->clause) ? clause_selectivity(root, (Node *) ri, 0, JOIN_INNER, NULL) : 1.0;
	List	   *vars = pull_var_clause((Node *) ri->clause, PVC_RECURSE_PLACEHOLDERS);
	List	   *distinct = list_concat_unique(NIL, vars);
	const double c = list_length(distinct) == 1 ? var_correlation(root, linitial(distinct), lead_att, strict_lead) : 0;
	const double alpha = Min(Max((c - SIFT_CORR_CLUSTERED) / (1.0 - SIFT_CORR_CLUSTERED), 0.0), 1.0);

	return alpha * sel + (1.0 - alpha) * yao_share(sel);
}

/* The statistics of a column of the relation: its distinct values, the share of its rows that are not NULL, and the frequencies of its most common values; false when ANALYZE left none */
static bool
key_mcv(PlannerInfo *root, RelOptInfo *rel, AttrNumber att, double *nd, double *left, AttStatsSlot *slot)
{
	Var		   *var = makeVar(rel->relid, att, InvalidOid, -1, InvalidOid, 0);
	VariableStatData vd;
	bool		isdefault,
				got;

	var->vartype = get_atttype(planner_rt_fetch(rel->relid, root)->relid, att);
	examine_variable(root, (Node *) var, 0, &vd);
	*nd = get_variable_numdistinct(&vd, &isdefault);
	*left = HeapTupleIsValid(vd.statsTuple) ? 1.0 - ((Form_pg_statistic) GETSTRUCT(vd.statsTuple))->stanullfrac : 0;
	got = !isdefault && HeapTupleIsValid(vd.statsTuple) && get_attstatsslot(slot, vd.statsTuple, STATISTIC_KIND_MCV, InvalidOid, ATTSTATSSLOT_NUMBERS);
	ReleaseVariableStats(vd);
	return got;
}

double
sift_agg_key_skew(PlannerInfo *root, RelOptInfo *rel, AttrNumber att)
{
	AttStatsSlot slot;
	double		nd,
				left,
				sq = 0;

	if (!key_mcv(root, rel, att, &nd, &left, &slot))
		return 1.0;
	for (int i = 0; i < slot.nnumbers; i++)
	{
		sq += (double) slot.numbers[i] * slot.numbers[i];
		left -= slot.numbers[i];
	}
	if (left > 0 && nd > slot.nnumbers)
		sq += left * left / (nd - slot.nnumbers);
	free_attstatsslot(&slot);
	return Max(nd * sq, 1.0);
}

double
sift_agg_key_top_excess(PlannerInfo *root, RelOptInfo *rel, AttrNumber att, double keys, double share)
{
	AttStatsSlot slot;
	double		nd,
				left,
				mean,
				top = 0;

	if (keys <= 0 || !key_mcv(root, rel, att, &nd, &left, &slot))
		return 0;
	mean = left * Min(share, 1.0);
	for (int i = 0; i < slot.nnumbers; i++)
	{
		top += slot.numbers[i] * Max(Min(keys - i, 1.0), 0.0);
		left -= slot.numbers[i];
	}
	if (keys > slot.nnumbers && left > 0 && nd > slot.nnumbers)
		top += left * Min(keys - slot.nnumbers, nd - slot.nnumbers) / (nd - slot.nnumbers);
	free_attstatsslot(&slot);
	return Max(top - mean, 0.0);
}

/* The most groups a lifted count adds to the plan's own (sift_agg_reported_groups) */
#define SIFT_AGG_LIFT_GROUPS	1000

double
sift_agg_reported_groups(const AggPlan *p, List *group_exprs, double groups)
{
	if (p->lift_rows <= 0 || p->spec.nkeys == 0)
		return groups;
	return Max(groups, Min(sift_agg_card_group_estimate(p->root, p->rel, p->index, group_exprs, p->lift_rows) * Max(p->spec.nsets, 1), groups + SIFT_AGG_LIFT_GROUPS));
}

static double
clauses_prune(PlannerInfo *root, const List *clauses, AttrNumber lead_att, bool strict_lead)
{
	double		share = 1.0;

	foreach_node(RestrictInfo, ri, (List *) clauses)
		share *= clause_share(root, ri, lead_att, strict_lead);
	return share;
}

double
sift_agg_clause_prune(PlannerInfo *root, const List *clauses, AttrNumber lead_att) { return clauses_prune(root, clauses, lead_att, true); }

/* the share of the sampled granules of view that have a row on a block of the TID range [lo, hi) (blocks, as the scan compares them: an index keeps the root of a HOT chain); -1: the view keeps
 * no TID envelope of its granules */
static double
tid_share(const SiftCardStatsView *view, uint64 lo, uint64 hi)
{
	uint32		hit = 0;

	if (view == NULL || view->n_sample == 0)
		return -1.0;
	for (uint32 s = 0; s < view->n_sample; s++)
	{
		const SiftSampleGranule *g = &view->sample[s];

		if (g->tid_max == 0)
			return -1.0;
		hit += hi > lo && (g->tid_max >> 16) >= (lo >> 16) && (g->tid_min >> 16) <= ((hi - 1) >> 16);
	}
	return (double) hit / view->n_sample;
}

/* the share of the virtual blocks the sift_table reloid handed out that the TID range [lo, hi) covers: the rows of the share when its rows are in the order of their TIDs (lead_att 0), scattered
 * over its granules (Yao) when a key sorts them */
static double
block_share(Oid reloid, uint64 lo, uint64 hi, AttrNumber lead_att)
{
	Relation	rel = table_open(reloid, NoLock);
	const double blocks = Max((double) sift_vis_nblocks(rel), 1.0);
	const double first = (double) (lo >> 16);
	const double last = hi <= lo ? -1.0 : Min((double) ((hi - 1) >> 16), blocks - 1.0);

	table_close(rel, NoLock);
	if (last < first)
		return 0.0;
	return lead_att == 0 ? (last - first + 1.0) / blocks : yao_share((last - first + 1.0) / blocks);
}

double
sift_agg_table_prune(PlannerInfo *root, Index relid, const List *clauses, AttrNumber lead_att)
{
	const Oid	reloid = planner_rt_fetch(relid, root)->relid;
	uint64		lo,
				hi;
	List	   *rest;
	double		share;

	if (!sift_agg_tid_bounds(relid, clauses, &lo, &hi, &rest))
		return clauses_prune(root, clauses, lead_att, false);
	share = tid_share(sift_agg_rel_card_view(reloid, true), lo, hi);
	return (share >= 0 ? share : block_share(reloid, lo, hi, lead_att)) * clauses_prune(root, rest, lead_att, false);
}

AttrNumber
sift_agg_lead_heap_att(const IndexOptInfo *ix)
{
	const SiftStoreOps *ops = ix != NULL ? sift_store_ops_for_oid(ix->indexoid, false) : NULL;
	const int	lead = ops != NULL && ops->order != NULL ? ops->order->lead_att(ix->indexoid, false) : 0;
	return lead > 0 && lead <= ix->ncolumns ? ix->indexkeys[lead - 1] : 0;
}

static bool
clause_indexed(const RelOptInfo *rel, const IndexOptInfo *ix, bool tid_ok, const RestrictInfo *ri)
{
	Bitmapset  *attrs = NULL;

	pull_varattnos((Node *) ri->clause, rel->relid, &attrs);
	for (int a = -1; (a = bms_next_member(attrs, a)) >= 0;)
	{
		const AttrNumber att = a + FirstLowInvalidHeapAttributeNumber;

		if (!(tid_ok && att == SelfItemPointerAttributeNumber) && agg_index_col(ix, att) < 0)
			return false;
	}
	return true;
}

static bool
param_zone_clause(const RestrictInfo *ri)
{
	List	   *vars = pull_var_clause((Node *) ri->clause, PVC_RECURSE_PLACEHOLDERS);
	const Oid	t = list_length(vars) == 1 ? exprType((Node *) linitial(vars)) : InvalidOid;

	return agg_node_has_param((Node *) ri->clause) && OidIsValid(t) && t != TEXTOID && t != VARCHAROID && t != BPCHAROID;
}

/* the share of the granules of the index the quals leave: only indexed columns prune; non-leading columns on an ordered index and F1/text clauses without zone maps never trust heap correlation */
static double
f_prune(PlannerInfo *root, RelOptInfo *rel, const IndexOptInfo *ix, const SiftCardStatsView *view, double granules, AttrNumber lead, List *clauses)
{
	List	   *ixc = NIL, *rest, *others;
	double		zones, tids, share;
	uint64		lo, hi;

	foreach_node(RestrictInfo, ri, clauses)
		if (clause_indexed(rel, ix, view != NULL, ri))
			ixc = lappend(ixc, ri);
	zones = sift_agg_card_prune(root, rel, ix, view, ixc, &rest);
	tids = sift_agg_tid_bounds(rel->relid, rest, &lo, &hi, &others) ? tid_share(view, lo, hi) : -1.0;
	if (tids >= 0)
		rest = others;
	share = sift_agg_card_shape_prune(root, rel, ix, view, rest, &rest) * (zones < 0 ? 1.0 : zones) * (tids < 0 ? 1.0 : tids);
	foreach_node(RestrictInfo, ri, rest)
		share *= clause_share(root, ri, lead > 0 || (view != NULL && param_zone_clause(ri)) ? lead : -1, true);
	return Min(Max(share, 1.0 / granules), 1.0);
}

double
sift_agg_index_prune(PlannerInfo *root, RelOptInfo *rel, const IndexOptInfo *ix, List *clauses)
{
	const SiftCardStatsView *view = index_view(ix);
	const double granules = view != NULL ? (double) Max(view->total_granules, 1) : Max(1.0, ceil(Max(rel->tuples, 1.0) / sift_f2_granule_rows()));
	return f_prune(root, rel, ix, view, granules, sift_agg_lead_heap_att(ix), clauses);
}

static int
index_leaf(const IndexOptInfo *ix, int col)
{
	return col > 0 && col < SIFT_AGG_ELEM_VATT ? sift_agg_card_leaf(ix, col - 1) : -1;
}

static int
heap_leaf(const IndexOptInfo *ix, int attno)
{
	const int	col = ix != NULL ? agg_index_col(ix, attno) : -1;

	return col >= 0 ? sift_agg_card_leaf(ix, col) : -1;
}

/*
 * The bytes of a decoded string of index column col (0-based): PostgreSQL's width of its column of the table rel (NULL: none). The statistics of the index size what a column takes as stored,
 * a dictionary code for a string, and a scan that groups by the strings hashes and compares their bytes.
 */
static double
string_width(const RelOptInfo *rel, const IndexOptInfo *ix, int col)
{
	const AttrNumber att = rel != NULL && ix != NULL && col >= 0 && col < ix->ncolumns ? ix->indexkeys[col] : 0;
	const Oid	type = att > 0 ? ix->opcintype[col] : InvalidOid;

	return (type == TEXTOID || type == VARCHAROID || type == BPCHAROID) && att <= rel->max_attr ? (double) rel->attr_widths[att - rel->min_attr] : 0;
}

/*
 * The decoded bytes a row of an array of index column col (0-based) costs for the dictionary entries of its granule: each array a granule has not seen is interned as an entry, its image
 * inflated whole, SIFT_IMAGE_INFLATE times the work of a byte of a column of numbers. PostgreSQL's statistics of the column of the table size the arrays and count the distinct ones; none
 * without them.
 */
static double
image_bytes(const SiftCardStatsView *view, const IndexOptInfo *ix, int col)
{
	const AttrNumber att = col >= 0 && col < ix->ncolumns ? ix->indexkeys[col] : 0;
	const double rows = Max((double) view->total_live_rows, 1.0),
				granule_rows = rows / Max((double) view->total_granules, 1.0);
	HeapTuple	tp;
	Form_pg_statistic st;
	double		bytes;

	if (att <= 0 || !type_is_array(exprType((Node *) ((TargetEntry *) list_nth(ix->indextlist, col))->expr)))
		return 0;
	tp = SearchSysCache3(STATRELATTINH, ObjectIdGetDatum(IndexGetRelation(ix->indexoid, false)), Int16GetDatum(att), BoolGetDatum(false));
	if (!HeapTupleIsValid(tp))
		return 0;
	st = (Form_pg_statistic) GETSTRUCT(tp);
	bytes = SIFT_IMAGE_INFLATE * st->stawidth * sift_card_ndv(st->stadistinct < 0 ? -st->stadistinct * rows : st->stadistinct, rows, granule_rows) / granule_rows;
	ReleaseSysCache(tp);
	return bytes;
}

static double
leaf_stat_bytes(const SiftCardStatsView *view, int leaf, bool stored, double unsized)
{
	const SiftColCardStats *c = leaf >= 0 && view != NULL && (uint32) leaf < view->ncols ? &view->cols[leaf] : NULL;
	const double b = c == NULL ? 0 : stored ? c->avg_comp_bytes_row : c->avg_dec_bytes_row;

	return b > 0 ? b : unsized;
}

static double
one_col_bytes(const SiftCardStatsView *view, const IndexOptInfo *ix, bool index_cols, const RelOptInfo *rel, const Bitmapset *wide,
			  bool stored, double unsized, int a, int *leaf_out)
{
	const int	col = a + FirstLowInvalidHeapAttributeNumber;
	const int	leaf = index_cols ? index_leaf(ix, col) : heap_leaf(ix, col);
	const double b = leaf_stat_bytes(view, leaf, stored, unsized);
	const int	icol = index_cols ? col - 1 : ix != NULL ? agg_index_col(ix, col) : -1;
	double		bytes = Max(b, stored || !bms_is_member(a, wide) ? 0 : string_width(rel, ix, icol));

	if (!stored && leaf >= 0 && view != NULL && (uint32) leaf < view->ncols)
		bytes += image_bytes(view, ix, icol);
	if (leaf_out != NULL)
		*leaf_out = leaf;
	return bytes;
}

/*
 * the bytes of a row of the columns in cols (the attributes of the index the Vars of INDEX_VAR name when index_cols, else those of the table), decoded or as stored: those of the view, or unsized
 * for a column it has no size of; decoded, a string of wide at least its width in rel (NULL: none), and an array the entries of its images
 */
static double
cols_bytes(const SiftCardStatsView *view, const Bitmapset *cols, const IndexOptInfo *ix, bool index_cols, const RelOptInfo *rel, const Bitmapset *wide, bool stored,
		   double unsized)
{
	double		bytes = 0;
	int			a = -1;

	while ((a = bms_next_member(cols, a)) >= 0)
		bytes += one_col_bytes(view, ix, index_cols, rel, wide, stored, unsized, a, NULL);
	return bytes;
}

/*
 * the bytes of a row of the columns of the quals: a column the statement reads for nothing else (read) is decoded only for the share keep of the rows whose granule its zone
 * does not decide (sift_agg_card_undecided; NULL: every row)
 */
static double
filter_bytes(const SiftCardStatsView *view, const Bitmapset *filter, const Bitmapset *read, const IndexOptInfo *ix, bool index_cols, const RelOptInfo *rel, const Bitmapset *wide,
			 bool stored, double unsized, const double *keep)
{
	double		bytes = 0;
	int			a = -1;

	while ((a = bms_next_member(filter, a)) >= 0)
	{
		int			leaf;
		const double b = one_col_bytes(view, ix, index_cols, rel, wide, stored, unsized, a, &leaf);

		bytes += keep != NULL && leaf >= 0 && (uint32) leaf < view->ncols && !bms_is_member(a, read) ? b * keep[leaf] : b;
	}
	return bytes;
}

/* the share of the rows of a granule that hold a value it has not met yet, for a column of ndv distinct values spread by chance */
static double
granule_new_share(double ndv)
{
	return ndv * -expm1(-sift_f2_granule_rows() / Max(ndv, 1.0)) / sift_f2_granule_rows();
}

/* the distinct values of the column att of the table of rel, from the statistics of PostgreSQL: every row's own without them */
static double
heap_ndistinct(PlannerInfo *root, const RelOptInfo *rel, Oid relid, AttrNumber att, Oid type)
{
	VariableStatData vd;
	bool		isdefault;
	double		nd;

	examine_variable(root, (Node *) makeVar(rel->relid, att, type, -1, InvalidOid, 0), 0, &vd);
	nd = get_variable_numdistinct(&vd, &isdefault);
	ReleaseVariableStats(vd);
	return isdefault ? rel->tuples : nd;
}

/* the attribute of the table a scan decodes for col: of the index (index_cols: its 1-based column), or of the table, which a sift_table (ix NULL) holds whole */
static AttrNumber
scan_heap_att(const IndexOptInfo *ix, int col, bool index_cols)
{
	if (index_cols)
		return col > 0 && col <= ix->ncolumns ? ix->indexkeys[col - 1] : 0;
	return col > 0 && (ix == NULL || agg_index_col(ix, col) >= 0) ? col : 0;
}

/*
 * per row decoded, the operators of the arrays of the columns in cols (as cols_bytes): a unit hashes, interns and inflates each array it has not met before a test reads it, its width and its
 * distinct values those of the statistics of PostgreSQL
 */
static double
image_ops(PlannerInfo *root, const RelOptInfo *rel, const IndexOptInfo *ix, const Bitmapset *cols, bool index_cols)
{
	const Oid	relid = planner_rt_fetch(rel->relid, root)->relid;
	double		ops = 0;
	int			a = -1;

	while ((a = bms_next_member(cols, a)) >= 0)
	{
		const AttrNumber att = scan_heap_att(ix, a + FirstLowInvalidHeapAttributeNumber, index_cols);
		const Oid	type = att > 0 ? get_atttype(relid, att) : InvalidOid;

		if (type_is_range(type))
			ops += SIFT_RANGE_IMAGE_ROW_OPS;
		else if (type_is_array(type))
			ops += granule_new_share(heap_ndistinct(root, rel, relid, att, type)) * get_attavgwidth(relid, att) / 64.0 * SIFT_ARRAY_INTERN_OPS;
	}
	return ops;
}

/* the bytes of a row of the leaves: as cols_bytes, for the columns the statistics hold by leaf */
static double
leaves_bytes(const SiftCardStatsView *view, const Bitmapset *leaves, bool stored, double unsized)
{
	double		bytes = 0;
	int			l = -1;

	while ((l = bms_next_member(leaves, l)) >= 0)
		bytes += leaf_stat_bytes(view, l, stored, unsized);
	return bytes;
}

/* the leaf a virtual attribute reads: of a key of a document, or the values of the map of a member */
static void
add_vatt_leaf(const SiftAggSpec *spec, Bitmapset **leaves, int attno)
{
	*leaves = bms_add_member(*leaves, sift_agg_spec_vatt_col(spec, attno, FLOAT8OID, 0).jleaf - 1);
}

/* the columns of the index the clauses (filter: of the scan keys over the index, of the batch quals over the table) or the keys and arguments read, and the leaves of the keys of documents they read instead of the document: a scan decodes those alone */
static Bitmapset *
spec_cols(const SiftAggSpec *spec, const IndexOptInfo *ix, bool filter, Bitmapset **leaves)
{
	Bitmapset  *cols = NULL;

	if (filter)
	{
		Bitmapset  *virt = NULL;
		int			a = -1;

		pull_varattnos((Node *) spec->indexqual, INDEX_VAR, &cols);
		pull_varattnos((Node *) spec->filter, INDEX_VAR, &cols);
		pull_varattnos((Node *) spec->vqual, SIFT_AGG_BQ_RELID, &virt);
		while ((a = bms_next_member(cols, a)) >= 0)
			if (sift_agg_vatt_is_json(a + FirstLowInvalidHeapAttributeNumber))
			{
				add_vatt_leaf(spec, leaves, a + FirstLowInvalidHeapAttributeNumber);
				cols = bms_del_member(cols, a);
			}
		for (a = -1; (a = bms_next_member(virt, a)) >= 0;)
		{
			const int	att = a + FirstLowInvalidHeapAttributeNumber,
						col = att > 0 ? agg_index_col(ix, att) : -1;

			if (sift_agg_vatt_is_json(att))
				add_vatt_leaf(spec, leaves, att);
			else if (col >= 0)
				cols = bms_add_member(cols, col + 1 - FirstLowInvalidHeapAttributeNumber);
		}
		return cols;
	}
	for (int i = 0; i < spec->nkeys + spec->naggs; i++)
	{
		const SiftAggCol c = i < spec->nkeys ? spec->key[i] : spec->agg[i - spec->nkeys].arg;

		if (c.jleaf > 0)
			*leaves = bms_add_member(*leaves, c.jleaf - 1);
		else if (c.attno > 0)
			cols = bms_add_member(cols, c.attno - FirstLowInvalidHeapAttributeNumber);
	}
	return cols;
}

/* the columns of the index the scan groups by: their strings are hashed and compared, at least their width a row (the arguments of the aggregates and the quals cost the decode the statistics say) */
static Bitmapset *
spec_keys(const SiftAggSpec *spec)
{
	Bitmapset  *keys = NULL;

	for (int i = 0; i < spec->nkeys; i++)
		if (spec->key[i].jleaf == 0 && spec->key[i].attno > 0)
			keys = bms_add_member(keys, spec->key[i].attno - FirstLowInvalidHeapAttributeNumber);
	return keys;
}

/* Extra uncompacted parts beyond one per granule of live rows are tiny L0 slabs whose cached metadata open costs SIFT_OPEN_F2_PART_OPS. */
static double
open_parts_cost(Cost base, double parts, double table_rows)
{ const double full = Max(ceil(table_rows / sift_f2_granule_rows()), 1.0); return base + (Min(parts, full) * SIFT_OPEN_PART_OPS + Max(parts - full, 0.0) * SIFT_OPEN_F2_PART_OPS) * cpu_operator_cost; }

Cost
sift_agg_parts_open_cost(Cost base, const RelOptInfo *rel, const IndexOptInfo *ix, double parts)
{ const SiftCardStatsView *v = index_view(ix); return open_parts_cost(base, parts, v != NULL ? (double) Max(v->total_live_rows, 1) : Max(rel->tuples, 1.0)); }

typedef struct ScanBytes
{
	const SiftCardStatsView *view;
	double		table_rows;
	double		granules;
	double		pages;			/* of the index, or of the table a sift_table scan reads */
	double		f_prune;
	double		surv;
	double		filter_row;		/* bytes of a row of the columns of the quals, decoded on the rows of the granules the zones leave */
	double		measure_row;	/* ... and of the others, on the rows that pass the quals */
	double		io_col_row;		/* the bytes of a column of a row in the parts of the index, for a column the statistics do not size: the columns share the parts alike */
	double		filter_io_row;	/* the bytes of those columns as they are stored, which a page read costs */
	double		measure_io_row;
} ScanBytes;

static void
scan_bytes(PlannerInfo *root, RelOptInfo *rel, const IndexOptInfo *ix, AttrNumber lead, ScanBytes *b)
{
	b->view = index_view(ix);
	b->table_rows = b->view != NULL ? (double) Max(b->view->total_live_rows, 1) : Max(rel->tuples, 1.0);
	b->granules = b->view != NULL ? (double) Max(b->view->total_granules, 1) : Max(1.0, ceil(b->table_rows / sift_f2_granule_rows()));
	b->io_col_row = b->view != NULL ? Min((double) b->view->total_bytes / (Max(ix->ncolumns, 1) * b->table_rows), SIFT_WORD_BYTES) : SIFT_WORD_BYTES;
	b->pages = Max((double) (ix != NULL ? ix->pages : rel->pages), 1.0);
	b->surv = Min(Max(rel->rows, 1.0), b->table_rows);
	b->f_prune = f_prune(root, rel, ix, b->view, b->granules, lead, rel->baserestrictinfo);
}

static void
price_addresses(ScanBytes *b, const IndexOptInfo *ix)
{
	const double addr = ix != NULL ? sift_agg_index_addr_frac(ix->indexoid) : 0.0;

	b->filter_row += addr * sizeof(ItemPointerData);
	b->filter_io_row += addr * b->io_col_row;
}

static SiftCostInputs
scan_inputs(const ScanBytes *b)
{
	const double decoded = Min(b->table_rows, Max(b->f_prune * b->table_rows, b->surv));

	return (SiftCostInputs) {
		.g_eff = decoded / sift_f2_granule_rows(),
		.b_dec = decoded * b->filter_row + b->surv * b->measure_row,
		.b_io = decoded * b->filter_io_row + b->surv * b->measure_io_row,
		.n_groups = 1.0,
		.f_join = 1.0,
		.r_bw_cpu = SIFT_COST_R_BW_CPU,
		.f_cold = sift_agg_cold_share(b->pages),
	};
}

static double
stats_parts(const SiftCardStatsView *view) { return view != NULL ? Max(1.0, (double) view->nfiles) : 1.0; }

double
sift_agg_index_parts(const IndexOptInfo *ix) { return stats_parts(index_view(ix)); }

/* the arrays a clause reads, each resolved from the image of its row before PostgreSQL's executor tests it */
static int
clause_arrays(const Expr *clause)
{
	List	   *vars = pull_var_clause((Node *) clause, 0);
	Bitmapset  *arrays = NULL;

	foreach_node(Var, v, vars)
		if (type_is_array(v->vartype))
			arrays = bms_add_member(arrays, v->varattno - FirstLowInvalidHeapAttributeNumber);
	return bms_num_members(arrays);
}

/* per row decoded, what the quals of the scan that PostgreSQL's executor evaluates cost it, and the arrays they read */
static Cost
pg_qual_cost(PlannerInfo *root, const IndexOptInfo *ix, const List *vqual)
{
	SiftAggInput in = {.indexoid = ix->indexoid};
	Cost		per_row = 0;

	sift_agg_input_init_info(&in, ix);
	foreach_ptr(Expr, clause, (List *) vqual)
		if (sift_agg_bq_runs_pg(&in, clause))
		{
			QualCost	qc;

			cost_qual_eval_node(&qc, (Node *) clause, root);
			per_row += qc.per_tuple + clause_arrays(clause) * SIFT_ARRAY_IMAGE_ROW_OPS * cpu_operator_cost;
		}
	return per_row;
}

/*
 * The operators of the test of a row against the constants of an IN list on an integer column: a bit of a bitmap where the values of a chunk span fewer than SIFT_IN_BITMAP_SPAN, else a
 * binary search of the constants (col/granule/cfilt/kern.c). The span of a chunk is that of the column, narrowed by how little its zones overlap.
 */
static double
in_test_ops(const SiftCardStatsView *view, const IndexOptInfo *ix, bool index_cols, const ScalarArrayOpExpr *sa)
{
	const Node *arg = linitial(sa->args);
	const int	att = IsA(arg, Var) ? ((const Var *) arg)->varattno : 0;
	const int	leaf = index_cols ? index_leaf(ix, att) : heap_leaf(ix, att);
	const SiftColCardStats *c = leaf >= 0 ? sift_card_col(view, (uint32) leaf) : NULL;
	const Oid	type = exprType(arg);
	const double n = sift_agg_const_array_len(lsecond(sa->args));

	if (n <= 1 || !sa->useOr || type == NUMERICOID || (sift_agg_class(type) != SAGG_C_I32 && sift_agg_class(type) != SAGG_C_I64))
		return 0;
	if (c != NULL && ((double) c->max_i64 - (double) c->min_i64) * Max(c->zone_overlap_ratio, 1.0 / Max(view->total_granules, 1)) < SIFT_IN_BITMAP_SPAN)
		return 1.0;
	return SIFT_IN_LEVEL_OPS * log2(n + 1);
}

/* per row decoded, the search of the constants of the IN lists among the clauses (RestrictInfos, or bare clauses on the index columns when index_cols) */
static Cost
in_lists_cost(const SiftCardStatsView *view, const IndexOptInfo *ix, bool index_cols, const List *clauses)
{
	double		ops = 0;

	foreach_ptr(Node, n, clauses)
	{
		const Node *clause = IsA(n, RestrictInfo) ? (const Node *) ((const RestrictInfo *) n)->clause : n;

		if (IsA(clause, ScalarArrayOpExpr))
			ops += in_test_ops(view, ix, index_cols, (const ScalarArrayOpExpr *) clause);
	}
	return ops * cpu_operator_cost;
}

Cost
sift_agg_in_lists_cost(const IndexOptInfo *ix, const List *clauses)
{
	return in_lists_cost(index_view(ix), ix, false, clauses);
}

/*
 * per row that passes the quals, what the derivations PostgreSQL evaluates cost (agg/expr/pg.h): the operators of the expression, as PostgreSQL prices it in its own plan,
 * one for each input put in the slot, and the virtual tuple held separately by each additional expression; the columns of the index they read are added to cols
 */
static Cost
pg_derive_cost(PlannerInfo *root, const SiftAggSpec *spec, Bitmapset **cols)
{
	Cost		per_row = 0;
	int			pg_exprs = 0;

	for (int i = 0; i < spec->nderive; i++)
		if (spec->derive[i].kind == SVD_PG_EXPR)
		{
			SiftAggPgItem it;
			QualCost	qc;

			sift_agg_pgexpr_item(spec, &spec->derive[i], &it);
			cost_qual_eval_node(&qc, (Node *) it.expr, root);
			per_row += qc.per_tuple + it.nin * cpu_operator_cost;
			pg_exprs++;
			for (int k = 0; k < it.nin; k++)
				if (it.col[k].src == SAGG_SRC_ATTR && it.col[k].attno > 0)
					*cols = bms_add_member(*cols, it.col[k].attno - FirstLowInvalidHeapAttributeNumber);
		}
	if (spec->ext != NULL)
		foreach_ptr(Expr, je, spec->ext->jexpr)
			foreach_node(Var, v, pull_var_clause((Node *) je, 0))
				if (v->varattno >= 1 && v->varattno <= spec->ext->nrcol)
				{
					const SiftAggCol c = spec->ext->rcol[v->varattno - 1];

					if (c.src == SAGG_SRC_ATTR && c.jleaf == 0 && c.attno > 0)
						*cols = bms_add_member(*cols, c.attno - FirstLowInvalidHeapAttributeNumber);
				}
	return per_row + 2 * Max(pg_exprs - 1, 0) * cpu_operator_cost;
}

/* the operators PostgreSQL's executor runs for an operator it estimates as a pattern match (LIKE, ILIKE, a regular expression) or as an array containment or overlap, by its estimator; else 0 */
static double
match_ops(Oid opno)
{
	const RegProcedure rest = get_oprrest(opno);

	if (rest == F_ARRAYCONTSEL)
		return SIFT_PG_ARRAY_MATCH_OPS;
	return rest == F_LIKESEL || rest == F_NLIKESEL || rest == F_ICLIKESEL || rest == F_ICNLIKESEL || rest == F_REGEXEQSEL || rest == F_REGEXNESEL || rest == F_ICREGEXEQSEL ||
		rest == F_ICREGEXNESEL ? SIFT_PG_PATTERN_OPS : 0;
}

/* the operators of the expression of a document a virtual attribute stands for, as PostgreSQL prices them: two for the type of a key (jsonb_typeof of `->`) or a cast of its text, else one */
static double
vatt_ops(AttrNumber attno)
{
	const bool	two = attno < SIFT_AGG_JTEXT_VATT || (attno >= SIFT_AGG_JF8_VATT && attno < SIFT_AGG_JPRES_VATT) || (attno >= SIFT_AGG_JINT_VATT && attno < SIFT_AGG_JMEMBER_VATT);

	return !sift_agg_vatt_is_json(attno) ? 0 : two ? 2.0 : 1.0;
}

static bool
match_walker(Node *n, double *ops)
{
	if (n == NULL)
		return false;
	if (IsA(n, OpExpr))
		*ops += match_ops(((OpExpr *) n)->opno);
	return expression_tree_walker(n, match_walker, ops);
}

/*
 * per row decoded, what PostgreSQL's executor costs for the rows the native tests leave beyond the operators it prices (agg/expr/pg.c): the expressions of the documents the virtual
 * attributes of the clauses stand for, as it prices them, and the matches of a pattern or an array. sel is the share of the rows decoded that every qual passes, so the rows
 * handed over are that share over the one of the clauses the executor tests.
 */
static Cost
pg_qual_rows_cost(PlannerInfo *root, const RelOptInfo *rel, const IndexOptInfo *ix, const List *vqual, double sel)
{
	SiftAggInput in = {.indexoid = ix->indexoid};
	List	   *pg = NIL;
	Bitmapset  *cols = NULL;
	double		ops = 0;
	int			a = -1;

	sift_agg_input_init_info(&in, ix);
	foreach_ptr(Expr, clause, (List *) vqual)
		if (sift_agg_bq_runs_pg(&in, clause))
		{
			Node	   *own = copyObject((Node *) clause);

			pull_varattnos(own, SIFT_AGG_BQ_RELID, &cols);
			match_walker(own, &ops);
			ChangeVarNodes(own, SIFT_AGG_BQ_RELID, rel->relid, 0);
			pg = lappend(pg, own);
		}
	if (pg == NIL)
		return 0;
	while ((a = bms_next_member(cols, a)) >= 0)
		ops += vatt_ops(a + FirstLowInvalidHeapAttributeNumber);
	return Min(sel / Max(clauselist_selectivity(root, pg, rel->relid, JOIN_INNER, NULL), sel), 1.0) * ops * cpu_operator_cost;
}

static SiftCostInputs
fill_scan_price_inputs(PlannerInfo *root, RelOptInfo *rel, const IndexOptInfo *ix, ScanBytes *b,
					   const Bitmapset *filter, const Bitmapset *filter_leaves, const Bitmapset *read,
					   const Bitmapset *measure, const Bitmapset *measure_leaves, const Bitmapset *filter_wide,
					   const Bitmapset *measure_wide, bool index_cols, const double *keep,
					   const List *vqual, const List *in_clauses)
{
	SiftCostInputs in;

	b->filter_row = filter_bytes(b->view, filter, read, ix, index_cols, rel, filter_wide, false, SIFT_WORD_BYTES, keep) +
		leaves_bytes(b->view, filter_leaves, false, SIFT_WORD_BYTES);
	b->measure_row = cols_bytes(b->view, measure, ix, index_cols, rel, measure_wide, false, SIFT_WORD_BYTES) +
		leaves_bytes(b->view, measure_leaves, false, SIFT_WORD_BYTES);
	b->filter_io_row = filter_bytes(b->view, filter, read, ix, index_cols, NULL, NULL, true, b->io_col_row, keep) +
		leaves_bytes(b->view, filter_leaves, true, b->io_col_row);
	b->measure_io_row = cols_bytes(b->view, measure, ix, index_cols, NULL, NULL, true, b->io_col_row) +
		leaves_bytes(b->view, measure_leaves, true, b->io_col_row);
	price_addresses(b, ix);
	in = scan_inputs(b);
	in.qual_row = pg_qual_cost(root, ix, vqual) + in_lists_cost(b->view, ix, index_cols, in_clauses) +
		image_ops(root, rel, ix, bms_union(filter, measure), index_cols) * cpu_operator_cost;
	return in;
}

static SiftAggAggPrice
agg_price(PlannerInfo *root, RelOptInfo *rel, const IndexOptInfo *ix, const SiftAggSpec *spec)
{
	ScanBytes	b;
	SiftAggAggPrice price;
	Bitmapset  *filter_leaves = NULL,
			   *measure_leaves = NULL,
			   *filter = spec_cols(spec, ix, true, &filter_leaves),
			   *read = spec_cols(spec, ix, false, &measure_leaves),
			   *measure,
			   *keys = spec_keys(spec);
	const Cost	derive_row = pg_derive_cost(root, spec, &read);
	Cost		base;
	const double *keep;
	double		answered, open_prune, range_share, join_range_share, sel;

	scan_bytes(root, rel, ix, sift_agg_lead_heap_att(ix), &b);
	base = sift_agg_open_cost(root, rel, spec, ix->indexoid, false);
	range_share = spec->nparts == 0 ? sift_agg_range_prune(ix->indexoid, spec->vqual) : 1.0;
	join_range_share = sift_agg_range_join_prune(root, rel, ix, spec, b.view, b.granules);

	b.f_prune = Min(b.f_prune, Min(range_share, join_range_share));
	open_prune = b.f_prune;
	keep = sift_agg_card_undecided(root, rel, ix, b.view);
	if (spec->nparts > 0)
		b.surv = Min(Max(clauselist_selectivity(root, rel->baserestrictinfo, rel->relid, JOIN_INNER, NULL) * b.table_rows, 1.0), b.table_rows);
	if (join_range_share < 1.0)
		b.surv = Min(b.surv, Max(b.f_prune * b.table_rows, 1.0));
	if (spec->key_runs > 0)
	{
		b.f_prune = Min(b.f_prune, Min(spec->key_share * sift_agg_off_key_prune(root, rel, ix, join_range_share, &sel) + spec->key_runs / b.granules, 1.0));
		b.surv = Min(b.surv, Max(spec->key_share * sel * b.table_rows, 1.0));
		open_prune = spec->route != NULL ? b.f_prune : open_prune;
	}
	price.budget_rows = Max(b.f_prune * b.table_rows, b.surv);
	if ((answered = sift_agg_preagg_answered(root, rel, ix, spec)) > 0)
	{
		const double g_rows = b.table_rows / b.granules;
		const double g_cells = sift_agg_preagg_granule_cells(b.view, ix, spec, g_rows);
		const double cell_share = Min(g_cells / Max(g_rows, 1.0), 1.0);
		const double scale = 1.0 - answered + answered * cell_share;

		b.f_prune *= scale;
		b.surv = Max(b.surv * scale, 1.0);
	}
	price.rows_in_units = Max(b.f_prune * b.table_rows, b.surv);
	measure = bms_difference(read, filter);
	measure_leaves = bms_del_members(measure_leaves, filter_leaves);
	price.in = fill_scan_price_inputs(root, rel, ix, &b, filter, filter_leaves, read, measure, measure_leaves, keys, keys, true, keep,
									  spec->vqual, spec->indexqual);
	price.selectivity = Min(b.surv / (price.in.g_eff * sift_f2_granule_rows()), 1.0);
	price.in.qual_row += derive_row * price.selectivity + pg_qual_rows_cost(root, rel, ix, spec->vqual, price.selectivity);
	/* Generic keys are hashed, probed and compared in an interner before the group lookup. */
	for (int i = 0; i < spec->nkeys; i++)
		if (sift_agg_col_class(&spec->key[i]) == SAGG_C_DATUM)
			price.in.qual_row += 3 * cpu_operator_cost * price.selectivity;
	price.open = open_parts_cost(base, open_prune * (stats_parts(b.view) - (rel->baserestrictinfo == NIL && spec->indexqual == NIL && spec->jsonqual == NIL && spec->ext == NULL)), b.table_rows);
	price.granule_rows = b.table_rows / b.granules;
	return price;
}

/*
 * The last price the planning made of the scan of an index, which the arms of the plan of a fact ask for again (its plan, its parallel plan, its note): the relation priced with the rows and
 * quals it had then, and the spec without the fields the plan sets once it has the price. A scan costs the same for any groups. It holds until the context of the planner goes.
 */
static struct
{
	bool		valid;
	PlannerInfo *root;
	const RelOptInfo *rel;
	double		rows;
	List	   *quals;
	Oid			indexoid;
	SiftAggSpec spec;
	SiftAggAggPrice price;
}			memo;
static MemoryContext memo_cx;

static void
memo_forget(void *arg)
{
	if (memo_cx == arg)
	{
		memo.valid = false;
		memo_cx = NULL;
	}
}

/* the memo is of the planning of root: forgotten when its context is reset or deleted */
static void
memo_bind(PlannerInfo *root)
{
	MemoryContext cx = GetMemoryChunkContext(root);
	MemoryContextCallback *cb;

	if (cx == memo_cx)
		return;
	memo.valid = false;
	memo_cx = cx;
	cb = MemoryContextAlloc(cx, sizeof(*cb));
	cb->func = memo_forget;
	cb->arg = cx;
	MemoryContextRegisterResetCallback(cx, cb);
}

static void
price_key(const SiftAggSpec *spec, SiftAggSpec *key)
{
	memcpy(key, spec, sizeof(*key));
	key->groups_est = key->lock_k = 0;
	key->serial_because = NULL;
	key->route = NULL;
}

SiftAggAggPrice
sift_agg_agg_price(PlannerInfo *root, RelOptInfo *rel, const IndexOptInfo *ix, const SiftAggSpec *spec, double groups)
{
	SiftAggSpec key;

	price_key(spec, &key);
	memo_bind(root);
	if (!memo.valid || memo.root != root || memo.rel != rel || memo.rows != rel->rows || memo.quals != rel->baserestrictinfo || memo.indexoid != ix->indexoid ||
		memcmp(&memo.spec, &key, sizeof(key)) != 0)
	{
		memo.price = agg_price(root, rel, ix, spec);
		memo.valid = true;
		memo.root = root;
		memo.rel = rel;
		memo.rows = rel->rows;
		memo.quals = rel->baserestrictinfo;
		memo.indexoid = ix->indexoid;
		memcpy(&memo.spec, &key, sizeof(key));
	}
	memo.price.in.n_groups = Max(groups, 1.0);
	return memo.price;
}

void
sift_agg_agg_cost(PlannerInfo *root, RelOptInfo *rel, const IndexOptInfo *ix, const SiftAggSpec *spec, double groups, Cost *startup, Cost *total)
{
	const SiftAggAggPrice price = sift_agg_agg_price(root, rel, ix, spec, groups);

	sift_agg_choose_workers(&price.in, price.selectivity, false, false, price.open, 0, startup, total);
}

void
sift_agg_scan_price(PlannerInfo *root, RelOptInfo *rel, const IndexOptInfo *ix, AttrNumber key, const List *vqual, Cost *open, Cost *total)
{
	ScanBytes	b;
	SiftCostInputs in;
	Cost		startup;
	Bitmapset  *filter = key > 0 ? bms_make_singleton(key - FirstLowInvalidHeapAttributeNumber) : NULL,
			   *measure = NULL,
			   *read;
	const double *keep;

	foreach_node(RestrictInfo, ri, rel->baserestrictinfo)
		pull_varattnos((Node *) ri->clause, rel->relid, &filter);
	pull_varattnos((Node *) rel->reltarget->exprs, rel->relid, &measure);
	read = key > 0 ? bms_add_member(bms_copy(measure), key - FirstLowInvalidHeapAttributeNumber) : measure;
	scan_bytes(root, rel, ix, sift_agg_lead_heap_att(ix), &b);
	keep = sift_agg_card_undecided(root, rel, ix, b.view);
	in = fill_scan_price_inputs(root, rel, ix, &b, filter, NULL, read, measure, NULL, filter, measure, false, keep,
								vqual, rel->baserestrictinfo);
	*open = open_parts_cost(SIFT_OPEN_OPS * cpu_operator_cost, stats_parts(b.view) - 1.0, b.table_rows);
	sift_agg_choose_workers(&in, Min(b.surv / (in.g_eff * sift_f2_granule_rows()), 1.0), false, false, *open, 0, &startup, total);
}
