/*
 * agg/sip_scan.c - the path and the node of Sift Join Filter, and the wrapper that applies a filter to the batches of a source.
 */
#include "postgres.h"

#include "access/genam.h"
#include "access/parallel.h"
#include "access/relation.h"
#include "access/table.h"
#include "access/sysattr.h"
#include "access/tableam.h"
#include "access/transam.h"
#include "catalog/pg_namespace_d.h"
#include "catalog/pg_type_d.h"
#include "executor/executor.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/cost.h"
#include "optimizer/optimizer.h"
#include "optimizer/pathnode.h"
#include "optimizer/paths.h"
#include "optimizer/restrictinfo.h"
#include "parser/parsetree.h"
#include "storage/shm_toc.h"
#include "utils/lsyscache.h"
#include "utils/rel.h"
#include "utils/selfuncs.h"
#include "utils/spccache.h"

#include "agg/plan_id.h"
#include "agg/agg.h"
#include "agg/plan/int.h"
#include "agg/safety.h"
#include "agg/source_rel.h"
#include "agg/cost/card.h"
#include "agg/datum.h"
#include "agg/sip_scan.h"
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
wrap_skip(SiftAggSource *s, const int64 *part_key, uint8 part_nulls)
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

enum
{
	PRIV_INTS = 0,				/* source oid, fact rti, dimension relid, dimension rti, fact key attno, dimension key attno, estimated dimension rows, the source is a sift_table, the batches give the
								 * columns the plan reads */
	PRIV_FACT_QUALS = 1,		/* the conditions of the fact table the scan can test on the stored values */
	PRIV_DIM_QUALS = 2
};

typedef struct SipJoin
{
	Var		   *fact_key;
	Var		   *dim_key;
	RelOptInfo *dim;
	double		kept;			/* the share of the rows of the fact table whose key a row of the dimension that passes its conditions has */
} SipJoin;

static bool
same_domain(Oid a, Oid b)
{
	const bool	ints = (a == INT2OID || a == INT4OID || a == INT8OID) && (b == INT2OID || b == INT4OID || b == INT8OID);

	return ints || (a == b && (a == DATEOID || a == TIMESTAMPOID || a == TIMESTAMPTZOID));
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
join_of(PlannerInfo *root, RelOptInfo *rel, const Node *l, const Node *r, bool pushed, SipJoin *j)
{
	const RangeTblEntry *rte;

	if (!IsA(l, Var) || !IsA(r, Var) || ((Var *) l)->varno != rel->relid || ((Var *) r)->varno == rel->relid || ((Var *) l)->varlevelsup != 0 ||
		((Var *) r)->varlevelsup != 0 || ((Var *) l)->varnullingrels != NULL || ((Var *) r)->varnullingrels != NULL || !same_domain(((Var *) l)->vartype, ((Var *) r)->vartype))
		return false;
	j->dim = root->simple_rel_array[((Var *) r)->varno];
	if (j->dim == NULL || j->dim->reloptkind != RELOPT_BASEREL || !filtering_join(root, rel->relid, j->dim->relid, pushed))
		return false;
	rte = planner_rt_fetch(j->dim->relid, root);
	if (!sift_agg_rte_stored(rte) || rte->inh || rte->tablesample != NULL || agg_rte_has_rls(root, rte) || j->dim->rows > SIFT_AGG_SIP_DIM_ROWS)
		return false;
	foreach_node(RestrictInfo, ri, j->dim->baserestrictinfo)
		if (ri->pseudoconstant || contain_volatile_functions((Node *) ri->clause) || contain_subplans((Node *) ri->clause))
			return false;
	j->fact_key = (Var *) l;
	j->dim_key = (Var *) r;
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
	share = osel >= 1.0 ? 1.0 : -expm1(per_key * log1p(-osel));
	return kept * Min(share + sift_agg_key_top_excess(root, rel, j->fact_key->varattno, keys * share, share), 1.0);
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
	return getBaseType(typid) == TEXTOID || getBaseType(typid) == VARCHAROID ? sift_agg_input_add_text(in, v) : sift_agg_input_add_var(in, v);
}

/* the batches of the scan give every attribute of atts (slots[i]: the column of atts[i]), added to in; in is left as it was when one is only in the table's rows */
static bool
covered(SiftAggInput *in, Index relid, Oid heapoid, const AttrNumber *atts, int n, int *slots)
{
	SiftAggInput with = *in;

	for (int i = 0; i < n; i++)
		if ((slots[i] = covered_slot(&with, relid, heapoid, atts[i])) < 0)
			return false;
	*in = with;
	return true;
}

/* the attributes of heap the expressions read (a whole row: all of them), into atts; their number */
static int
read_attrs(Relation heap, const List *exprs, Index relid, AttrNumber *atts)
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
	const int	n = read_attrs(heap, list_make2(rel->reltarget->exprs, extract_actual_clauses(rel->baserestrictinfo, false)), rel->relid, atts);

	table_close(heap, NoLock);
	return covered(&in, rel->relid, src->heapoid, atts, n, slots);
}

static Cost
sip_fetch_cost(const RelOptInfo *rel, bool is_table, double rows)
{
	Cost		spc_random;

	if (is_table)
		return sift_agg_fetch_cost(true) * rows;
	get_tablespace_page_costs(rel->reltablespace, &spc_random, NULL);
	return rows * (sift_agg_fetch_cost(false) + SIFT_HEAP_VISIT_OPS * cpu_operator_cost) +
		sift_agg_cold_share(rel->pages) * Min(rows, Max((double) rel->pages, 1.0)) * spc_random;
}

static bool
sip_path(PlannerInfo *root, RelOptInfo *rel, const SiftAggRelSource *src, const SipJoin *j)
{
	SiftAggInput in = src->input;
	const int	slot = sift_agg_input_add_var(&in, j->fact_key);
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

	if (slot < 0 || (in.col[slot].type != SVEC_I32 && in.col[slot].type != SVEC_I64) || reads_system_column(rel))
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
		scan += sip_fetch_cost(rel, src->is_table, rows);
	if (cover && (!src->is_table || cover_scan < scan))
		open = cover_open, scan = cover_scan;
	else
		cover = false;
	ints = lappend_int(lappend_int(ints, src->is_table), cover);
	dim_cost = sift_agg_rel_read_cost(j->dim);
	total = scan + dim_cost + cpu_operator_cost * rel->rows;
	priv = list_make3(ints, pushable(rel, &src->input), clauses_of(j->dim->baserestrictinfo));
	sift_agg_add_path(rel, &sift_agg_sip_path_methods, open, total, rows, NIL, priv, NIL);
	if (rel->consider_parallel && j->dim->consider_parallel && root->glob->parallelModeOK &&
		max_parallel_workers_per_gather > 0 && sift_agg_rel_par_ok(src->reloid, src->is_table))
	{
		const int	nworkers = compute_parallel_worker(rel, Max(rel->pages, (BlockNumber) 1), -1, max_parallel_workers_per_gather);

		if (nworkers > 0)
		{
			CustomPath *cp = makeNode(CustomPath);
			double		div;

			cp->path.pathtype = T_CustomScan;
			cp->path.parent = rel;
			cp->path.pathtarget = rel->reltarget;
			cp->path.parallel_aware = true;
			cp->path.parallel_safe = true;
			cp->path.parallel_workers = nworkers;
			div = 1.0 + 0.5 * (nworkers + Max(1.0 - 0.3 * nworkers, 0.0) * parallel_leader_participation - 1.0);
			cp->path.rows = clamp_row_est(rows / div);
			cp->path.startup_cost = open;
			cp->path.total_cost = open + dim_cost + (total - dim_cost - open) / div;
			cp->custom_private = priv;
			cp->methods = &sift_agg_sip_path_methods;
			add_partial_path(rel, &cp->path);
		}
	}
	return true;
}

static bool
sip_join(PlannerInfo *root, RelOptInfo *rel, const Node *fact_key, const Node *dim_key, bool pushed)
{
	SipJoin		j;
	SiftAggRelSource *src;
	int			nsrc;

	if (!join_of(root, rel, fact_key, dim_key, pushed, &j))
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
			sip_join(root, rel, fact_left ? linitial(op->args) : lsecond(op->args), fact_left ? lsecond(op->args) : linitial(op->args), ri->is_pushed_down))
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
				if (!dim->em_is_child && sip_join(root, rel, (Node *) fact->em_expr, (Node *) dim->em_expr, true))
					return true;
		}
	}
	return false;
}

void
sift_agg_sip_rel_paths(PlannerInfo *root, RelOptInfo *rel, Index rti, RangeTblEntry *rte)
{
	if (!sift_enable_agg || rte->rtekind != RTE_RELATION || rel->reloptkind != RELOPT_BASEREL || !sift_agg_base_rel_ok(root, rel) ||
		agg_rinfos_may_raise(rel->baserestrictinfo))
		return;
	(void) sip_joins(root, rel);
}

Plan *
sift_agg_sip_plan_path(PlannerInfo *root, RelOptInfo *rel, CustomPath *best, List *tlist, List *clauses, List *custom_plans)
{
	CustomScan *cs = makeNode(CustomScan);
	const List *ints = linitial(best->custom_private);

	cs->scan.plan.targetlist = tlist;
	cs->scan.plan.qual = extract_actual_clauses(clauses, false);
	cs->scan.plan.parallel_aware = best->path.parallel_aware;
	cs->scan.plan.parallel_safe = best->path.parallel_safe;
	cs->scan.scanrelid = rel->relid;
	cs->flags = best->flags;
	cs->custom_private = best->custom_private;
	sift_agg_collect_params((Node *) list_nth(best->custom_private, PRIV_FACT_QUALS), &cs->custom_exprs);
	sift_agg_collect_params((Node *) list_nth(best->custom_private, PRIV_DIM_QUALS), &cs->custom_exprs);
	cs->methods = &sift_agg_sip_plan_methods;
	root->glob->relationOids = lappend_oid(lappend_oid(root->glob->relationOids, (Oid) list_nth_int(ints, 0)), (Oid) list_nth_int(ints, 2));
	return &cs->scan.plan;
}

/* ---- the node ---- */

typedef struct SipParDSM
{
	uint32		nrefs;
	uint32		ref_bytes;
	uint32		nstaged;
	Size		sip_off;
	Size		refs_off;
	Size		staged_off;
	uint64		next_unit;
	uint64		granules_probed;
	uint64		granules_pruned;
	uint64		rows_in;
	uint64		rows_out;
} SipParDSM;

typedef struct SipState
{
	CustomScanState css;
	List	   *priv;
	ExprState  *dimqual;
	AttrNumber *attnos;			/* the columns of the table the plan reads */
	int			nattrs;
	int		   *slots;			/* the column of the batch of each of them, NULL: they are fetched from the table */
	SiftAggInCol *cols;			/* how the batch gives each of them */
	uint64		fetches;		/* rows fetched from the table */
	Datum	   *fvals;
	bool	   *fnull;
	MemoryContext cx;
	MemoryContext par_cx;
	SiftSipFilter *sip;
	SiftSipFilter *par_sip;
	SiftParPlan par_plan;
	Size		dsm_sip_off;
	Size		dsm_sip_sz;
	Size		dsm_refs_off;
	Size		dsm_staged_off;
	SipParDSM  *dsm;
	SiftSourceParState par_state;
	SiftSipStats par_totals;
	bool		has_par_totals;
	bool		stats_flushed;
	SiftAggSource *src;
	SiftSipStats stats;
	SiftAggBatch b;
	uint16		pos;
	bool		in_batch;
	bool		ran;
} SipState;

static void
sip_begin(CustomScanState *node, EState *estate, int eflags)
{
	SipState   *st = (SipState *) node;
	const CustomScan *cs = (CustomScan *) node->ss.ps.plan;
	Relation	rel = node->ss.ss_currentRelation;

	st->priv = cs->custom_private;
	st->dimqual = ExecInitQual(list_nth(st->priv, PRIV_DIM_QUALS), NULL);
	st->attnos = palloc(Max(RelationGetNumberOfAttributes(rel), 1) * sizeof(AttrNumber));
	st->nattrs = read_attrs(rel, list_make2(cs->scan.plan.targetlist, cs->scan.plan.qual), cs->scan.scanrelid, st->attnos);
	st->fvals = palloc(Max(st->nattrs, 1) * sizeof(Datum));
	st->fnull = palloc(Max(st->nattrs, 1) * sizeof(bool));
}

/* the keys of the rows of the dimension that pass its conditions, in a filter of max_bytes at most */
static SiftSipFilter *
sip_build(SipState *st, EState *estate, MemoryContext cxt, SiftVecType key_type, uint64 max_bytes)
{
	const List *ints = linitial(st->priv);
	Relation	dim = table_open((Oid) list_nth_int(ints, 2), AccessShareLock);
	ExprContext *ec = st->css.ss.ps.ps_ExprContext;
	TableScanDesc scan = sift_table_beginscan(dim, estate->es_snapshot, 0, NULL);
	TupleTableSlot *slot = table_slot_create(dim, NULL);
	SiftSipFilter *sip = sift_agg_sip_start(cxt, key_type, (double) list_nth_int(ints, 6), max_bytes);
	const AttrNumber key = (AttrNumber) list_nth_int(ints, 5);
	const Oid	typid = TupleDescAttr(RelationGetDescr(dim), key - 1)->atttypid;

	while (table_scan_getnextslot(scan, ForwardScanDirection, slot))
	{
		bool		isnull;
		Datum		d;

		ec->ecxt_scantuple = slot;
		if (st->dimqual == NULL || ExecQual(st->dimqual, ec))
		{
			d = slot_getattr(slot, key, &isnull);
			if (!isnull)
				sift_agg_sip_add_key(sip, typid == INT2OID ? DatumGetInt16(d) : typid == INT8OID || typid == TIMESTAMPOID || typid == TIMESTAMPTZOID ? DatumGetInt64(d) : DatumGetInt32(d));
		}
		ResetExprContext(ec);
		CHECK_FOR_INTERRUPTS();
	}
	ExecDropSingleTupleTableSlot(slot);
	table_endscan(scan);
	table_close(dim, NoLock);
	sift_agg_sip_finish(sip);
	return sip;
}

static void
sip_bind_dsm(SipState *st, SipParDSM *dsm)
{
	st->dsm = dsm;
	st->sip = (SiftSipFilter *) ((char *) dsm + dsm->sip_off);
	st->par_state = (SiftSourceParState) {
		.refs = dsm->nrefs > 0 ? (char *) dsm + dsm->refs_off : NULL,
		.nrefs = dsm->nrefs,
		.ref_bytes = dsm->ref_bytes,
		.staged_dead = dsm->nstaged > 0 ? (const uint64 *) ((char *) dsm + dsm->staged_off) : NULL,
		.nstaged = dsm->nstaged,
		.next_unit = &dsm->next_unit
	};
}

/* The segment is the Gather's: it is gone once the Gather shut down, so a node that ends after that never touches it */
static void
sip_forget_dsm(SipState *st)
{
	st->dsm = NULL;
	st->sip = NULL;
	st->par_state = (SiftSourceParState) {0};
}

static void
sip_flush_par_stats(SipState *st)
{
	if (st->dsm == NULL || st->stats_flushed)
		return;
	__atomic_fetch_add(&st->dsm->granules_probed, st->stats.granules_probed, __ATOMIC_RELAXED);
	__atomic_fetch_add(&st->dsm->granules_pruned, st->stats.granules_pruned, __ATOMIC_RELAXED);
	__atomic_fetch_add(&st->dsm->rows_in, st->stats.rows_in, __ATOMIC_RELAXED);
	__atomic_fetch_add(&st->dsm->rows_out, st->stats.rows_out, __ATOMIC_RELAXED);
	st->stats_flushed = true;
}

/* The columns of the source, bound to the execution, and the slot of the key of the fact table among them; enter: its rows are read under the snapshot of the statement */
static int
key_input(SipState *st, EState *estate, bool enter, SiftAggInput *in)
{
	const List *ints = linitial(st->priv);
	const bool	is_table = list_nth_int(ints, 7);
	const AttrNumber fact_key = (AttrNumber) list_nth_int(ints, 4);
	Relation	source = sift_agg_source_open((Oid) list_nth_int(ints, 0), is_table, AccessShareLock, in);

	if (enter)
		sift_agg_source_enter(source, is_table, estate->es_snapshot);
	sift_agg_input_bind(in, estate);
	sift_agg_source_close(source, is_table, NoLock);
	return sift_agg_input_add_var(in, makeVar((Index) list_nth_int(ints, 1), fact_key,
											  TupleDescAttr(RelationGetDescr(st->css.ss.ss_currentRelation), fact_key - 1)->atttypid, -1, InvalidOid, 0));
}

static void
sip_run(SipState *st, EState *estate)
{
	const List *ints = linitial(st->priv);
	const List *pushed = list_nth(st->priv, PRIV_FACT_QUALS);
	SiftAggInput in = {0};
	SiftAggVexpr quals;
	const int	slot = key_input(st, estate, st->dsm == NULL, &in);
	bool		compiled;

	st->cx = sift_mem_allocset_create(estate->es_query_cxt, "sift agg sip");
	if (list_nth_int(ints, 8))
	{
		st->slots = MemoryContextAlloc(st->cx, Max(st->nattrs, 1) * sizeof(int));
		st->cols = MemoryContextAlloc(st->cx, Max(st->nattrs, 1) * sizeof(SiftAggInCol));
		compiled = covered(&in, (Index) list_nth_int(ints, 1), RelationGetRelid(st->css.ss.ss_currentRelation), st->attnos, st->nattrs, st->slots);
		SIFT_INVARIANT(compiled, "relation %u does not give the columns its plan reads from it", (Oid) list_nth_int(ints, 0));
		for (int i = 0; i < st->nattrs; i++)
			st->cols[i] = in.col[st->slots[i]];
	}
	compiled = slot >= 0 && sift_agg_vexpr_quals(st->cx, pushed, (Index) list_nth_int(ints, 1), estate->es_param_list_info, &in, &quals);
	SIFT_INVARIANT(compiled, "the filtered scan of relation %u is not compiled", (Oid) list_nth_int(ints, 0));
	if (st->dsm == NULL)
		st->sip = sip_build(st, estate, st->cx, in.col[slot].type, sift_sip_budget_bytes());
	st->stats = (SiftSipStats) {0};
	st->stats_flushed = false;
	st->ran = true;
	if (sift_sip_is_empty(st->sip))
		return;
	in.sip = st->sip;
	in.sip_slot = slot;
	in.sip_stats = &st->stats;
	if (st->dsm != NULL)
		in.par = &st->par_state;
	st->src = sift_agg_sip_wrap(st->cx, sift_agg_rel_open(estate, &in, pushed == NIL ? NULL : &quals, false), st->sip, slot, &st->stats);
}

/* the values of row r of the batch, from its columns: made in the memory of the tuple, which the scan resets before the next */
static void
covered_values(SipState *st, int r)
{
	const MemoryContext old = MemoryContextSwitchTo(st->css.ss.ps.ps_ExprContext->ecxt_per_tuple_memory);

	for (int i = 0; i < st->nattrs; i++)
		st->fvals[i] = sift_agg_vec_datum(&st->b.col[st->slots[i]], (uint16) r, st->cols[i].typid, st->cols[i].scale, &st->fnull[i]);
	MemoryContextSwitchTo(old);
}

static TupleTableSlot *
sip_next(ScanState *ss)
{
	SipState   *st = (SipState *) ss;
	TupleTableSlot *slot = ss->ss_ScanTupleSlot;
	bool		fetched;

	if (!st->ran)
		sip_run(st, ss->ps.state);
	while (st->src != NULL)
	{
		if (!st->in_batch)
		{
			if (!st->src->next(st->src, &st->b))
			{
				sip_flush_par_stats(st);
				return NULL;
			}
			st->in_batch = true;
			st->pos = 0;
		}
		while (st->pos < st->b.n)
		{
			const int	r = st->pos++;

			if (st->b.mask != NULL && !((st->b.mask[r / 64] >> (r % 64)) & 1))
				continue;
			ExecClearTuple(slot);
			memset(slot->tts_isnull, true, slot->tts_tupleDescriptor->natts * sizeof(bool));
			if (st->slots != NULL)
				covered_values(st, r);
			else
			{
				fetched = st->b.tag != NULL && st->src->fetch(st->src, st->b.tag[r], st->attnos, st->nattrs, st->fvals, st->fnull);
				SIFT_INVARIANT(fetched, "a row of the filtered scan has no columns to fetch");
				st->fetches++;
			}
			for (int i = 0; i < st->nattrs; i++)
			{
				slot->tts_values[st->attnos[i] - 1] = st->fvals[i];
				slot->tts_isnull[st->attnos[i] - 1] = st->fnull[i];
			}
			return ExecStoreVirtualTuple(slot);
		}
		st->in_batch = false;
	}
	sip_flush_par_stats(st);
	return NULL;
}

static bool
sip_recheck(ScanState *ss, TupleTableSlot *slot)
{
	return true;
}

static TupleTableSlot *
sip_exec(CustomScanState *node)
{
	return ExecScan(&node->ss, sip_next, sip_recheck);
}

static void
sip_release(SipState *st)
{
	if (st->src != NULL)
		st->src->close(st->src);
	if (st->cx != NULL)
		MemoryContextDelete(st->cx);
	st->src = NULL;
	if (st->dsm == NULL)
		st->sip = NULL;
	st->cx = NULL;
	st->slots = NULL;
	st->cols = NULL;
	st->in_batch = false;
	st->ran = false;
}

static void
sip_end(CustomScanState *node)
{
	SipState   *st = (SipState *) node;

	sip_release(st);
	sip_forget_dsm(st);
	if (st->par_cx != NULL)
	{
		MemoryContextDelete(st->par_cx);
		st->par_cx = NULL;
	}
}

static void
sip_rescan(CustomScanState *node)
{
	SipState   *st = (SipState *) node;

	st->stats_flushed = false;
	sip_release(st);
	ExecScanReScan(&node->ss);
}

static Size
sip_par_estimate(CustomScanState *node, ParallelContext *pcxt)
{
	SipState   *st = (SipState *) node;
	EState	   *estate = node->ss.ps.state;
	SiftAggInput in = {0};
	int			slot;
	MemoryContext old;
	Size		refs_sz,
				staged_sz;

	if (!((const CustomScan *) node->ss.ps.plan)->scan.plan.parallel_aware)
		return 0;
	st->par_cx = sift_mem_allocset_create(estate->es_query_cxt, "sift agg sip par");
	old = MemoryContextSwitchTo(st->par_cx);
	slot = key_input(st, estate, true, &in);
	SIFT_INVARIANT(slot >= 0, "parallel join filter key column missing");
	st->par_sip = sip_build(st, estate, st->par_cx, in.col[slot].type, sift_sip_budget_bytes());
	st->par_plan = (SiftParPlan) {0};
	sift_agg_rel_par_plan(estate, &in, &st->par_plan);
	MemoryContextSwitchTo(old);

	st->dsm_sip_off = TYPEALIGN(SIFT_SBBF_BLOCK_BYTES, sizeof(SipParDSM));
	st->dsm_sip_sz = add_size(SIFT_SIP_HDR_BYTES, mul_size(st->par_sip->n_blocks, SIFT_SBBF_BLOCK_BYTES));
	st->dsm_refs_off = MAXALIGN(add_size(st->dsm_sip_off, st->dsm_sip_sz));
	refs_sz = mul_size(st->par_plan.nrefs, st->par_plan.ref_bytes);
	st->dsm_staged_off = MAXALIGN(add_size(st->dsm_refs_off, refs_sz));
	staged_sz = mul_size(st->par_plan.nstaged, sizeof(uint64));
	return MAXALIGN(add_size(st->dsm_staged_off, staged_sz));
}

static void
sip_par_initialize(CustomScanState *node, ParallelContext *pcxt, void *coordinate)
{
	SipState   *st = (SipState *) node;
	SipParDSM  *dsm = (SipParDSM *) coordinate;

	if (!((const CustomScan *) node->ss.ps.plan)->scan.plan.parallel_aware)
		return;
	memset(dsm, 0, sizeof(SipParDSM));
	dsm->nrefs = st->par_plan.nrefs;
	dsm->ref_bytes = st->par_plan.ref_bytes;
	dsm->nstaged = st->par_plan.nstaged;
	dsm->sip_off = st->dsm_sip_off;
	dsm->refs_off = st->dsm_refs_off;
	dsm->staged_off = st->dsm_staged_off;
	memcpy((char *) dsm + dsm->sip_off, st->par_sip, st->dsm_sip_sz);
	if (dsm->nrefs > 0)
		memcpy((char *) dsm + dsm->refs_off, st->par_plan.refs, (Size) dsm->nrefs * dsm->ref_bytes);
	if (dsm->nstaged > 0)
		memcpy((char *) dsm + dsm->staged_off, st->par_plan.staged_dead, (Size) dsm->nstaged * sizeof(uint64));
	sip_bind_dsm(st, dsm);
	if (st->par_cx != NULL)
	{
		MemoryContextDelete(st->par_cx);
		st->par_cx = NULL;
	}
}

/* A rescan of the Gather (a parameter of the dimension's conditions changed): the filter of the keys is read again into its place in the segment, the size its estimate fixed (not the
 * work_mem of now), and the totals of the last run are gone */
static void
sip_par_reinitialize(CustomScanState *node, ParallelContext *pcxt, void *coordinate)
{
	SipState   *st = (SipState *) node;
	SipParDSM  *dsm = (SipParDSM *) coordinate;
	SiftSipFilter *shared;
	MemoryContext cx;
	SiftSipFilter *sip;

	if (!((const CustomScan *) node->ss.ps.plan)->scan.plan.parallel_aware)
		return;
	shared = (SiftSipFilter *) ((char *) dsm + dsm->sip_off);
	cx = sift_mem_allocset_create(CurrentMemoryContext, "sift agg sip rescan");
	sip = sip_build(st, node->ss.ps.state, cx, shared->key_type, (uint64) shared->n_blocks * SIFT_SBBF_BLOCK_BYTES);
	SIFT_INVARIANT(sip->n_blocks == shared->n_blocks, "the join filter of a rescan has %u blocks, its segment %u", sip->n_blocks, shared->n_blocks);
	memcpy(shared, sip, SIFT_SIP_HDR_BYTES + (Size) sip->n_blocks * SIFT_SBBF_BLOCK_BYTES);
	MemoryContextDelete(cx);
	sip_bind_dsm(st, dsm);
	dsm->next_unit = dsm->granules_probed = dsm->granules_pruned = dsm->rows_in = dsm->rows_out = 0;
	st->has_par_totals = false;
}

static void
sip_par_worker(CustomScanState *node, shm_toc *toc, void *coordinate)
{
	if (!((const CustomScan *) node->ss.ps.plan)->scan.plan.parallel_aware)
		return;
	sip_bind_dsm((SipState *) node, (SipParDSM *) coordinate);
}

static void
sip_par_shutdown(CustomScanState *node)
{
	SipState   *st = (SipState *) node;

	if (st->dsm == NULL)
		return;
	sip_flush_par_stats(st);
	st->par_totals.granules_probed = __atomic_load_n(&st->dsm->granules_probed, __ATOMIC_ACQUIRE);
	st->par_totals.granules_pruned = __atomic_load_n(&st->dsm->granules_pruned, __ATOMIC_ACQUIRE);
	st->par_totals.rows_in = __atomic_load_n(&st->dsm->rows_in, __ATOMIC_ACQUIRE);
	st->par_totals.rows_out = __atomic_load_n(&st->dsm->rows_out, __ATOMIC_ACQUIRE);
	st->has_par_totals = true;
	sip_release(st);
	sip_forget_dsm(st);
}

static void
sip_explain(CustomScanState *node, List *ancestors, ExplainState *es)
{
	SipState   *st = (SipState *) node;
	const SiftSipStats *ss = st->has_par_totals ? &st->par_totals : &st->stats;

	sift_agg_explain_index(es, (Oid) linitial_int(linitial(st->priv)), list_nth_int(linitial(st->priv), 7));
	ExplainPropertyList("Lookup Joins", list_make1(get_rel_name((Oid) list_nth_int(linitial(st->priv), 2))), es);
	if (st->ran || st->has_par_totals)
	{
		ExplainPropertyInteger("Join Key Filters", NULL, 1, es);
		if (es->analyze && !st->has_par_totals)
			ExplainPropertyUInteger("Rows Reread From Heap", NULL, st->fetches, es);
		if (ss->granules_pruned > 0)
			sift_agg_explain_count(es, "Granules Pruned", (int64) ss->granules_pruned);
		sift_agg_explain_count(es, "Rows Before Join Filter", (int64) ss->rows_in);
		sift_agg_explain_count(es, "Rows After Join Filter", (int64) ss->rows_out);
	}
}

static const CustomExecMethods sip_exec_methods = {
	.CustomName = "Sift Join Filter",
	.BeginCustomScan = sip_begin,
	.ExecCustomScan = sip_exec,
	.EndCustomScan = sip_end,
	.ReScanCustomScan = sip_rescan,
	.ExplainCustomScan = sip_explain,
	.EstimateDSMCustomScan = sip_par_estimate,
	.InitializeDSMCustomScan = sip_par_initialize,
	.ReInitializeDSMCustomScan = sip_par_reinitialize,
	.InitializeWorkerCustomScan = sip_par_worker,
	.ShutdownCustomScan = sip_par_shutdown,
};

static Node *
sip_create_state(CustomScan *cscan)
{
	SipState   *st = (SipState *) newNode(sizeof(SipState), T_CustomScanState);

	st->css.methods = &sip_exec_methods;
	st->css.slotOps = &TTSOpsVirtual;
	return (Node *) st;
}

const CustomScanMethods sift_agg_sip_plan_methods = {"Sift Join Filter", sip_create_state};
