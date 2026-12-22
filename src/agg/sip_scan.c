/*
 * agg/sip_scan.c - the planner path of Sift Join Filter and the wrapper that applies a filter to the batches of a source.
 */
#include "postgres.h"

#include "access/genam.h"
#include "access/relation.h"
#include "access/table.h"
#include "access/sysattr.h"
#include "access/transam.h"
#include "catalog/pg_namespace_d.h"
#include "catalog/pg_type_d.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/cost.h"
#include "optimizer/optimizer.h"
#include "optimizer/pathnode.h"
#include "optimizer/paths.h"
#include "optimizer/restrictinfo.h"
#include "parser/parsetree.h"
#include "utils/lsyscache.h"
#include "utils/rel.h"
#include "utils/selfuncs.h"
#include "utils/spccache.h"

#include "agg/plan_id.h"
#include "agg/agg.h"
#include "agg/ht/ht.h"
#include "agg/plan/ast.h"
#include "agg/plan/join.h"
#include "agg/safety.h"
#include "agg/source_rel.h"
#include "agg/cost/card.h"
#include "agg/datum.h"
#include "agg/sip_int.h"
#include "agg/cost/model.h"
#include "agg/settings.h"
#include "core/memtrack.h"
#include "core/compat.h"

SiftSipFilter *
sift_agg_sip_start(MemoryContext cxt, SiftVecType key_type, double est_ndv, uint64 max_bytes)
{
	return sift_sip_create(cxt, key_type, (uint64) Max(est_ndv, 1.0), max_bytes);
}

void
sift_agg_sip_add_key(SiftSipFilter *sip, int64 key)
{
	sift_sip_insert_i64(sip, key);
}

void
sift_agg_sip_finish(SiftSipFilter *sip)
{
	sift_sip_finalize(sip);
}

typedef struct SipSource
{
	SiftAggSource base;
	SiftAggSource *inner;
	const SiftSipFilter *sip;
	int			key_slot;
	SiftSipStats *stats;
	SiftSipProbeState ps;
	uint64		mask[SIFT_VEC_WORDS];
} SipSource;

static bool
wrap_next(SiftAggSource *s, SiftAggBatch *out)
{
	SipSource  *w = (SipSource *) s;

	while (w->inner->next(w->inner, out))
	{
		const int	words = (out->n + 63) / 64;
		uint16		kept;

		memset(w->mask, 0, sizeof(w->mask));
		if (out->mask != NULL)
			memcpy(w->mask, out->mask, words * sizeof(uint64));
		else
			for (int i = 0; i < out->n; i++)
				w->mask[i / 64] |= UINT64_C(1) << (i % 64);
		kept = sift_sip_probe_vec_adapt(w->sip, &w->ps, &out->col[w->key_slot], w->mask);

		if (w->stats != NULL)
		{
			w->stats->rows_in = w->ps.stats.rows_in;
			w->stats->rows_out = w->ps.stats.rows_out;
		}
		if (kept == 0)
			continue;
		out->mask = w->mask;
		return true;
	}
	return false;
}

static void
wrap_skip(SiftAggSource *s, const int64 *part_key, const bool *part_nulls)
{
	SiftAggSource *in = ((SipSource *) s)->inner;

	if (in->skip != NULL)
		in->skip(in, part_key, part_nulls);
}

static bool
wrap_fetch(SiftAggSource *s, uint64 tag, const AttrNumber *attnos, int n, Datum *values, bool *isnull)
{
	SiftAggSource *in = ((SipSource *) s)->inner;

	return in->fetch(in, tag, attnos, n, values, isnull);
}

static void
wrap_close(SiftAggSource *s)
{
	((SipSource *) s)->inner->close(((SipSource *) s)->inner);
	pfree(s);
}

SiftAggSource *
sift_agg_sip_wrap(MemoryContext cxt, SiftAggSource *inner, const SiftSipFilter *sip, int key_slot, SiftSipStats *stats)
{
	SipSource  *w = MemoryContextAllocZero(cxt, sizeof(SipSource));

	w->base = (SiftAggSource) {.next = wrap_next,.skip = wrap_skip,.fetch = wrap_fetch,.close = wrap_close};
	w->inner = inner;
	w->sip = sip;
	w->key_slot = key_slot;
	w->stats = stats;
	return &w->base;
}

/* ---- the planner ---- */

typedef struct SipJoin
{
	Var		   *fact_key;
	Var		   *dim_key;
	RelOptInfo *dim;
	double		kept;			/* the share of the rows of the fact table whose key a row of the dimension that passes its conditions has */
} SipJoin;

static bool
same_domain(Oid a, Oid b, Oid collid)
{
	const bool	ints = (a == INT2OID || a == INT4OID || a == INT8OID) && (b == INT2OID || b == INT4OID || b == INT8OID);
	const bool	texts = (a == TEXTOID || a == VARCHAROID) && (b == TEXTOID || b == VARCHAROID);

	return ints || (texts && sift_text_bytes_equal(collid)) ||
		(a == b && (a == DATEOID || a == TIMESTAMPOID || a == TIMESTAMPTZOID || a == UUIDOID));
}

/* a join of the fact table a with the dimension b that drops every row of a without a match: neither is on the side of a join that may null it or a full join's, but b in a semi join of a.
 * A clause the planner did not push down is a semi join's own (b is in its right side) or one an outer join tests without dropping a row, which no filter may use */
static bool
filtering_join(PlannerInfo *root, Index a, Index b, bool pushed)
{
	bool		semi = false;

	foreach_node(SpecialJoinInfo, sj, root->join_info_list)
	{
		const bool	a_in = bms_is_member(a, sj->syn_righthand),
					b_in = bms_is_member(b, sj->syn_righthand);

		if (sj->jointype == JOIN_SEMI && b_in && bms_is_member(a, sj->syn_lefthand))
			semi = true;
		else if (a_in || b_in || (sj->jointype == JOIN_FULL && (bms_is_member(a, sj->syn_lefthand) || bms_is_member(b, sj->syn_lefthand))))
			return false;
	}
	return pushed || semi;
}

static bool
join_of(PlannerInfo *root, RelOptInfo *rel, const Node *l, const Node *r, Oid collid, bool pushed, SipJoin *j)
{
	const RangeTblEntry *rte;
	const Var  *lv = sift_agg_plain_var(l);
	const Var  *rv = sift_agg_plain_var(r);

	if (lv == NULL || rv == NULL || lv->varno != rel->relid || rv->varno == rel->relid || lv->varlevelsup != 0 ||
		rv->varlevelsup != 0 || lv->varnullingrels != NULL || rv->varnullingrels != NULL ||
		!same_domain(lv->vartype, rv->vartype, collid))
		return false;
	j->dim = root->simple_rel_array[rv->varno];
	if (j->dim == NULL || j->dim->reloptkind != RELOPT_BASEREL || !filtering_join(root, rel->relid, j->dim->relid, pushed))
		return false;
	rte = planner_rt_fetch(j->dim->relid, root);
	if (!sift_agg_rte_stored(rte) || rte->inh || rte->tablesample != NULL || agg_rte_has_rls(root, rte) || j->dim->rows > SIFT_AGG_SIP_DIM_ROWS)
		return false;
	foreach_node(RestrictInfo, ri, j->dim->baserestrictinfo)
		if (ri->pseudoconstant || contain_volatile_functions((Node *) ri->clause) || contain_subplans((Node *) ri->clause))
			return false;
	j->fact_key = unconstify(Var *, lv);
	j->dim_key = unconstify(Var *, rv);
	return true;
}

/* a placeholder in a condition of a relation is evaluated by its scan: its expression, as PostgreSQL's plan of a scan has it */
static Node *
scan_expr(Node *n, void *context)
{
	if (n != NULL && IsA(n, PlaceHolderVar))
		return scan_expr((Node *) ((PlaceHolderVar *) n)->phexpr, context);
	return expression_tree_mutator(n, scan_expr, context);
}

static List *
clauses_of(const List *restrictinfos)
{
	List	   *l = NIL;

	foreach_node(RestrictInfo, ri, (List *) restrictinfos)
		l = lappend(l, scan_expr((Node *) ri->clause, NULL));
	return l;
}

/* the conditions of the fact table the scan tests on its columns: those the machine compiles, each alone (PostgreSQL tests all of them again on what the scan gives) */
static List *
pushable(RelOptInfo *rel, const SiftAggInput *source)
{
	List	   *pushed = NIL;

	foreach_node(RestrictInfo, ri, rel->baserestrictinfo)
	{
		SiftAggInput in = *source;
		SiftAggVexpr probe;

		if (!ri->pseudoconstant && sift_agg_vexpr_quals(CurrentMemoryContext, list_make1(ri->clause), rel->relid, NULL, &in, &probe))
			pushed = lappend(pushed, ri->clause);
	}
	return pushed;
}

const CustomPathMethods sift_agg_sip_path_methods = {"Sift Join Filter", sift_agg_sip_plan_path, NULL};

/* the scan gives the columns of the table, not its system columns (ctid): a condition or output that reads one is the heap's */
static bool
reads_system_column(RelOptInfo *rel)
{
	Bitmapset  *attrs = NULL;
	int			first;

	foreach_node(RestrictInfo, ri, rel->baserestrictinfo)
		pull_varattnos((Node *) ri->clause, rel->relid, &attrs);
	pull_varattnos((Node *) rel->reltarget->exprs, rel->relid, &attrs);
	first = bms_next_member(attrs, -1);
	return first >= 0 && first < -FirstLowInvalidHeapAttributeNumber;
}

static Node *
to_fact_key(Node *node, const SipJoin *j)
{
	if (equal(node, j->dim_key))
		return copyObject((Node *) j->fact_key);
	return expression_tree_mutator(node, to_fact_key, (void *) j);
}

/* the share of the rows of the fact table the keys of the dimension keep: a condition of the dimension on its key alone is one on the key of the fact table, which the statistics of that column
 * price as they are spread (a few keys may hold most rows); the others keep a key unless they drop each of its rows, and nothing tells which keys: they may keep the ones most rows of the
 * fact table name, so they keep as well what the most common keys of the fact table hold, as many as they keep, above the mean share of as many keys */
static double
kept_share(PlannerInfo *root, RelOptInfo *rel, const SipJoin *j)
{
	const bool	same_type = j->fact_key->vartype == j->dim_key->vartype && j->fact_key->varcollid == j->dim_key->varcollid;
	VariableStatData vd;
	bool		isdefault;
	List	   *on_key = NIL,
			   *others = NIL;
	double		keys,
				per_key,
				kept,
				osel,
				share;

	examine_variable(root, (Node *) j->dim_key, 0, &vd);
	keys = Max(get_variable_numdistinct(&vd, &isdefault), 1.0);
	per_key = Max(j->dim->tuples / keys, 1.0);
	ReleaseVariableStats(vd);
	foreach_node(RestrictInfo, ri, j->dim->baserestrictinfo)
	{
		Bitmapset  *attrs = NULL;

		pull_varattnos((Node *) ri->clause, j->dim->relid, &attrs);
		if (bms_membership(attrs) == BMS_SINGLETON && bms_is_member(j->dim_key->varattno - FirstLowInvalidHeapAttributeNumber, attrs))
			on_key = lappend(on_key, same_type ? to_fact_key((Node *) ri->clause, j) : (Node *) ri);
		else
			others = lappend(others, ri);
	}
	kept = clauselist_selectivity(root, on_key, same_type ? rel->relid : 0, JOIN_INNER, NULL);
	osel = clauselist_selectivity(root, others, j->dim->relid, JOIN_INNER, NULL);
	/*
	 * Any non-empty dimension match passes at least one whole row (matching PG's
	 * clamp_row_est(dim->rows) >= 1.0). Without this floor, multiplying independent
	 * predicates yields a fractional key (keys * share < 1), shrinking top_excess()
	 * proportionally below a single skewed MCV's true fact-table share.
	 */
	if (others != NIL && osel > 0.0 && j->dim->tuples > 0.0)
		osel = Max(osel, 1.0 / Max(j->dim->tuples, 1.0));
	share = osel >= 1.0 ? 1.0 : -expm1(per_key * log1p(-osel));
	return kept * Min(share + sift_agg_key_top_excess(root, rel, j->fact_key->varattno, keys * share, share), 1.0);
}

int
sift_agg_sip_add_key_col(SiftAggInput *in, const Var *v)
{
	const Oid	typid = getBaseType(v->vartype);

	if (typid == TEXTOID || typid == VARCHAROID)
		return sift_agg_input_add_text(in, v);
	if (typid == UUIDOID)
		return sift_agg_input_add_value(in, v);
	return sift_agg_input_add_var(in, v);
}

/* the slot of the batch that gives the exact values of attribute att of the table heapoid, -1 when only its row in the table has them */
static int
covered_slot(SiftAggInput *in, Index relid, Oid heapoid, AttrNumber att)
{
	Oid			typid,
				collid;
	int32		typmod;
	Var		   *v;

	get_atttypetypmodcoll(heapoid, att, &typid, &typmod, &collid);
	v = makeVar(relid, att, typid, typmod, collid, 0);
	return sift_agg_sip_add_key_col(in, v);
}

/* the batches of the scan give every attribute of atts (slots[i]: the column of atts[i]), added to in; in is left as it was when one is only in the table's rows */
bool
sift_agg_sip_covered(SiftAggInput *in, Index relid, Oid heapoid, const AttrNumber *atts, int n, int *slots)
{
	SiftAggInput with = *in;

	for (int i = 0; i < n; i++)
		if ((slots[i] = covered_slot(&with, relid, heapoid, atts[i])) < 0)
			return false;
	*in = with;
	return true;
}

/* the attributes of heap the expressions read (a whole row: all of them), into atts; their number */
int
sift_agg_sip_read_attrs(Relation heap, const List *exprs, Index relid, AttrNumber *atts)
{
	Bitmapset  *attrs = NULL;
	int			n = 0;

	pull_varattnos((Node *) exprs, relid, &attrs);
	for (AttrNumber a = 1; a <= RelationGetNumberOfAttributes(heap); a++)
		if (!TupleDescAttr(RelationGetDescr(heap), a - 1)->attisdropped &&
			(bms_is_member(0 - FirstLowInvalidHeapAttributeNumber, attrs) || bms_is_member(a - FirstLowInvalidHeapAttributeNumber, attrs)))
			atts[n++] = a;
	return n;
}

/* the scan gives every column the plan of rel reads, its output's and its conditions' */
static bool
rel_covered(PlannerInfo *root, RelOptInfo *rel, const SiftAggRelSource *src)
{
	Relation	heap = table_open(src->heapoid, NoLock);
	const int	natts = Max(RelationGetNumberOfAttributes(heap), 1);
	AttrNumber *atts = palloc(natts * sizeof(AttrNumber));
	int		   *slots = palloc(natts * sizeof(int));
	SiftAggInput in = src->input;
	const int	n = sift_agg_sip_read_attrs(heap, list_make2(rel->reltarget->exprs, extract_actual_clauses(rel->baserestrictinfo, false)), rel->relid, atts);

	table_close(heap, NoLock);
	return sift_agg_sip_covered(&in, rel->relid, src->heapoid, atts, n, slots);
}

static Cost
toast_fetch_cost(const RelOptInfo *rel, Oid heapoid, double rows, Cost spc_random)
{
	int			ntoast = 0;
	double		io = 0;

	if (rel->reltarget == NULL || !OidIsValid(heapoid))
		return 0;
	foreach_node(Var, v, pull_var_clause((Node *) rel->reltarget->exprs, PVC_RECURSE_PLACEHOLDERS))
	{
		int32		w;

		if (v->varno != rel->relid || v->varattno <= 0)
			continue;
		w = get_attavgwidth(heapoid, v->varattno);
		if (v->vartype == JSONBOID || (get_typlen(v->vartype) == -1 && w > 128))
		{
			ntoast++;
			if (w > 200)
				io += sift_agg_cold_share(rel->pages) * spc_random * 0.25;
		}
	}
	return ntoast == 0 ? 0 : rows * (ntoast * SIFT_INDEX_DESCENT_OPS * cpu_operator_cost + io);
}

static Cost
sip_fetch_cost(const RelOptInfo *rel, Oid heapoid, bool is_table, bool cover, double rows)
{
	Cost		spc_random;

	if (is_table)
		return sift_agg_fetch_cost(true) * rows;
	get_tablespace_page_costs(rel->reltablespace, &spc_random, NULL);
	return rows * (sift_agg_fetch_cost(false) + SIFT_HEAP_VISIT_OPS * cpu_operator_cost) +
		sift_agg_cold_share(rel->pages) * Min(rows, Max((double) rel->pages, 1.0)) * spc_random +
		(!cover ? toast_fetch_cost(rel, heapoid, rows, spc_random) : 0);
}

static bool
sip_vec_ok(const SiftAggInCol *col)
{
	return col->type == SVEC_I32 || col->type == SVEC_I64 || col->type == SVEC_STRVIEW || (col->type == SVEC_DATUM && col->typid == UUIDOID);
}

static bool
sip_path(PlannerInfo *root, RelOptInfo *rel, const SiftAggRelSource *src, const SipJoin *j)
{
	SiftAggInput in = src->input;
	const int	slot = sift_agg_sip_add_key_col(&in, j->fact_key);
	const double rows = clamp_row_est(rel->rows * j->kept);
	Cost		open,
				scan,
				dim_cost,
				total,
				cover_open,
				cover_scan;
	bool		cover;
	List	   *ints,
			   *priv;

	if (slot < 0 || !sip_vec_ok(&in.col[slot]) || reads_system_column(rel))
		return false;
	ints = list_make5_int((int) src->reloid, (int) rel->relid, (int) planner_rt_fetch(j->dim->relid, root)->relid, (int) j->dim->relid, j->fact_key->varattno);
	ints = lappend_int(lappend_int(ints, j->dim_key->varattno), (int) Min(j->dim->rows, (double) INT_MAX));
	if ((cover = rel_covered(root, rel, src)))
		sift_agg_source_scan_price(root, rel, src, j->fact_key->varattno, &cover_open, &cover_scan);
	if (!cover || src->is_table)
		sift_agg_source_filter_price(root, rel, src, j->fact_key->varattno, &open, &scan);
	if (!src->is_table && sift_agg_lead_heap_att(src->ix) != j->fact_key->varattno)
	{
		const double prune = rel->baserestrictinfo == NIL ? 1.0 : sift_agg_index_prune(root, rel, src->ix, rel->baserestrictinfo);
		const Cost	floor = Max(cover ? cover_open : open,
								prune * (sift_agg_cold_share(src->ix->pages) * Max((double) src->ix->pages, 1.0) * seq_page_cost +
										 SIFT_TABLE_VET_OPS * cpu_operator_cost * Max(rel->tuples, 1.0)));

		if (cover)
			cover_scan = Max(cover_scan, floor);
		else
			scan = Max(scan, floor);
	}
	if (!cover || src->is_table)
		scan += sip_fetch_cost(rel, src->heapoid, src->is_table, cover, rows);
	if (cover && (!src->is_table || cover_scan < scan))
		open = cover_open, scan = cover_scan;
	else
		cover = false;
	ints = lappend_int(lappend_int(ints, src->is_table), cover);
	dim_cost = sift_agg_rel_read_cost(j->dim);
	total = scan + dim_cost + cpu_operator_cost * rel->rows;
	priv = list_make3(ints, pushable(rel, &src->input), clauses_of(j->dim->baserestrictinfo));
	sift_agg_add_path(rel, &sift_agg_sip_path_methods, open + dim_cost, total, rows, NIL, priv, NIL);
	if (rel->consider_parallel && j->dim->consider_parallel && root->glob->parallelModeOK &&
		max_parallel_workers_per_gather > 0 && sift_agg_rel_par_ok(src->reloid, src->is_table))
	{
		const int	nworkers = compute_parallel_worker(rel, Max(rel->pages, (BlockNumber) 1), -1, max_parallel_workers_per_gather);

		if (nworkers > 0)
		{
			double		div = 1.0 + 0.5 * (nworkers + Max(1.0 - 0.3 * nworkers, 0.0) * parallel_leader_participation - 1.0);

			add_partial_path(rel, sift_agg_make_parallel_path(rel, &sift_agg_sip_path_methods, open + dim_cost,
				open + dim_cost + (total - dim_cost - open) / div, rows / div, nworkers, NIL, priv, NIL));
		}
	}
	return true;
}

static bool
sip_join(PlannerInfo *root, RelOptInfo *rel, const Node *fact_key, const Node *dim_key, Oid collid, bool pushed)
{
	SipJoin		j;
	SiftAggRelSource *src;
	int			nsrc;

	if (!join_of(root, rel, fact_key, dim_key, collid, pushed, &j))
		return false;
	j.kept = kept_share(root, rel, &j);
	if (j.kept > SIFT_AGG_SIP_DIM_KEEP)
		return false;
	src = sift_agg_rel_sources_alloc(root, rel, &nsrc);
	for (int i = 0; i < nsrc; i++)
		if (sift_agg_source_usable(&src[i]) && sip_path(root, rel, &src[i], &j))
			return true;
	return false;
}

static bool
std_merge_op(const RestrictInfo *ri)
{
	const OpExpr *op = (const OpExpr *) ri->clause;

	if (!IsA(ri->clause, OpExpr) || list_length(op->args) != 2 || op->opno >= FirstNormalObjectId || ri->mergeopfamilies == NIL)
		return false;
	foreach_oid(opf, ri->mergeopfamilies)
		if (opf >= FirstNormalObjectId)
			return false;
	return true;
}

/* an equality of the fact table with another table is a clause of the join or a pair of members of one equivalence class */
static bool
sip_joins(PlannerInfo *root, RelOptInfo *rel)
{
	foreach_node(RestrictInfo, ri, rel->joininfo)
	{
		const OpExpr *op = (OpExpr *) ri->clause;
		const bool	fact_left = bms_is_member(rel->relid, ri->left_relids);

		if (std_merge_op(ri) && bms_membership(ri->left_relids) == BMS_SINGLETON && bms_membership(ri->right_relids) == BMS_SINGLETON &&
			sip_join(root, rel, fact_left ? linitial(op->args) : lsecond(op->args), fact_left ? lsecond(op->args) : linitial(op->args),
					 op->inputcollid, ri->is_pushed_down))
			return true;
	}
	foreach_node(EquivalenceClass, ec, root->eq_classes)
	{
		if (ec->ec_merged != NULL || ec->ec_has_const || ec->ec_has_volatile || !bms_is_member(rel->relid, ec->ec_relids) || !sift_agg_std_ec_ops(ec))
			continue;
		foreach_node(EquivalenceMember, fact, ec->ec_members)
		{
			if (fact->em_is_child)
				continue;
			foreach_node(EquivalenceMember, dim, ec->ec_members)
				if (!dim->em_is_child && sip_join(root, rel, (Node *) fact->em_expr, (Node *) dim->em_expr, ec->ec_collation, true))
					return true;
		}
	}
	return false;
}

static bool
left_preserved_subplan_clause(const PlannerInfo *root, Index relid, const RestrictInfo *ri)
{
	if (bms_is_empty(ri->outer_relids) || !contain_subplans((Node *) ri->clause))
		return false;
	foreach_node(SpecialJoinInfo, sj, root->join_info_list)
		if (sj->jointype == JOIN_LEFT && bms_is_member(relid, sj->syn_lefthand) &&
			bms_overlap(ri->clause_relids, sj->syn_righthand))
			return true;
	return false;
}

static bool
join_keys_raise(const PlannerInfo *root, const RelOptInfo *rel)
{
	foreach_node(RestrictInfo, ri, rel->joininfo)
		if (ri->can_join && !left_preserved_subplan_clause(root, rel->relid, ri) &&
			agg_node_may_raise((Node *) ri->clause))
			return true;
	foreach_node(EquivalenceClass, ec, root->eq_classes)
	{
		if (ec->ec_merged != NULL || !bms_is_member(rel->relid, ec->ec_relids) || bms_num_members(ec->ec_relids) < 2)
			continue;
		if (!sift_agg_std_ec_ops(ec) || agg_rinfos_may_raise(ec->ec_sources))
			return true;
		foreach_node(EquivalenceMember, em, ec->ec_members)
			if (!em->em_is_child && agg_node_may_raise((Node *) em->em_expr))
				return true;
	}
	return false;
}

void
sift_agg_sip_rel_paths(PlannerInfo *root, RelOptInfo *rel, Index rti, RangeTblEntry *rte)
{
	if (!sift_enable_agg || sift_planning_without_sift_agg || rte->rtekind != RTE_RELATION || rel->reloptkind != RELOPT_BASEREL || !sift_agg_base_rel_ok(root, rel) ||
		agg_rinfos_may_raise(rel->baserestrictinfo) || join_keys_raise(root, rel))
		return;
	(void) sip_joins(root, rel);
}

CustomScan *
sift_agg_sip_plan_init(RelOptInfo *rel, CustomPath *best, List *tlist, List *clauses,
					   const CustomScanMethods *methods, int priv_a, int priv_b)
{
	CustomScan *cs = makeNode(CustomScan);

	cs->scan.plan.targetlist = tlist;
	cs->scan.plan.qual = extract_actual_clauses(clauses, false);
	cs->scan.plan.parallel_aware = best->path.parallel_aware;
	cs->scan.plan.parallel_safe = best->path.parallel_safe;
	cs->scan.scanrelid = rel->relid;
	cs->flags = best->flags;
	cs->custom_private = best->custom_private;
	if (list_length(best->custom_private) > Max(priv_a, priv_b))
	{
		sift_agg_collect_params((Node *) list_nth(best->custom_private, priv_a), &cs->custom_exprs);
		sift_agg_collect_params((Node *) list_nth(best->custom_private, priv_b), &cs->custom_exprs);
	}
	cs->methods = methods;
	return cs;
}

Plan *
sift_agg_sip_plan_path(PlannerInfo *root, RelOptInfo *rel, CustomPath *best, List *tlist, List *clauses, List *custom_plans)
{
	CustomScan *cs = sift_agg_sip_plan_init(rel, best, tlist, clauses, &sift_agg_sip_plan_methods,
											SIFT_SIP_PRIV_FACT_QUALS, SIFT_SIP_PRIV_DIM_QUALS);
	const List *ints = best->custom_private != NIL ? linitial(best->custom_private) : NIL;

	if (list_length(ints) > 2)
		root->glob->relationOids = lappend_oid(lappend_oid(root->glob->relationOids, (Oid) list_nth_int(ints, 0)), (Oid) list_nth_int(ints, 2));
	return &cs->scan.plan;
}
