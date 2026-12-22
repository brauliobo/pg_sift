/*
 * agg/col_scan.c - base-relation columnar scan (Sift Scan) over a format 2 sift_col index (agg/col_scan.h).
 */
#include "postgres.h"

#include "access/relation.h"
#include "access/sysattr.h"
#include "access/table.h"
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
#include "port/pg_bitutils.h"
#include "rewrite/rewriteManip.h"
#include "utils/datum.h"
#include "utils/lsyscache.h"
#include "utils/memutils.h"
#include "utils/rel.h"
#include "utils/selfuncs.h"
#include "utils/spccache.h"

#include "agg/agg.h"
#include "agg/col_scan.h"
#include "agg/cost/card.h"
#include "agg/cost/cost.h"
#include "agg/cost/model.h"
#include "agg/cscan.h"
#include "agg/datum.h"
#include "agg/engine.h"
#include "agg/pg_exec.h"
#include "agg/plan/ast.h"
#include "agg/qual/bqual.h"
#include "agg/qual/pg.h"
#include "agg/safety.h"
#include "agg/settings.h"
#include "agg/sip_int.h"
#include "agg/source_rel.h"
#include "agg/vexpr.h"
#include "col/api/rel.h"
#include "core/compat.h"
#include "core/memtrack.h"
#include "core/sift.h"

enum
{
	COL_SCAN_PRIV_INTS = 0,
	COL_SCAN_PRIV_VEXPR = 1,
	COL_SCAN_PRIV_BQ = 2,
};

typedef struct ColScanState
{
	CustomScanState css;
	List	   *priv;
	AttrNumber *attnos;
	int			nattrs;
	int		   *slots;
	SiftAggInCol *cols;
	uint64		fetches;
	Datum	   *fvals;
	bool	   *fnull;
	MemoryContext cx;
	SiftAggSource *src;
	SiftAggInput in;
	SiftVec		held[SIFT_AGG_MAX_COLS];
	SiftAggBq  *bq;
	SiftBatchSel *sel;
	SiftAggBatch b;
	uint16		pos;
	bool		in_batch;
	bool		ran;
} ColScanState;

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

static bool
has_exec_param_walker(Node *n, void *context)
{
	if (n == NULL)
		return false;
	if (IsA(n, Param) && ((const Param *) n)->paramkind != PARAM_EXTERN)
		return true;
	return expression_tree_walker(n, has_exec_param_walker, context);
}

static int
index_key_pos(const IndexOptInfo *ix, AttrNumber attno)
{
	if (attno <= 0)
		return -1;
	for (int k = 0; k < ix->nkeycolumns; k++)
		if (ix->indexkeys[k] == attno)
			return k;
	return -1;
}

/* True if standard PostgreSQL indxpath can push this clause to ix as a ScanKey. */
static bool
is_index_opfamily_clause(PlannerInfo *root, const IndexOptInfo *ix, const Expr *clause, Index relid)
{
	if (IsA(clause, NullTest))
	{
		const NullTest *nt = (const NullTest *) clause;
		const Node *arg = sift_strip_relabel_const((const Node *) nt->arg);

		return !nt->argisrow && IsA(arg, Var) && ((const Var *) arg)->varno == relid &&
			((const Var *) arg)->varlevelsup == 0 && index_key_pos(ix, ((const Var *) arg)->varattno) >= 0;
	}
	if (IsA(clause, OpExpr))
	{
		const OpExpr *op = (const OpExpr *) clause;
		const Node *l,
				   *r;
		int			k;

		if (list_length(op->args) != 2)
			return false;
		l = sift_strip_relabel_const(linitial(op->args));
		r = sift_strip_relabel_const(lsecond(op->args));
		if (IsA(l, Var) && ((const Var *) l)->varno == relid && ((const Var *) l)->varlevelsup == 0 &&
			!bms_is_member(relid, pull_varnos(root, (Node *) r)) &&
			(k = index_key_pos(ix, ((const Var *) l)->varattno)) >= 0 &&
			op_in_opfamily(op->opno, ix->opfamily[k]))
			return true;
		if (IsA(r, Var) && ((const Var *) r)->varno == relid && ((const Var *) r)->varlevelsup == 0 &&
			!bms_is_member(relid, pull_varnos(root, (Node *) l)) &&
			(k = index_key_pos(ix, ((const Var *) r)->varattno)) >= 0)
		{
			const Oid	comm = get_commutator(op->opno);

			if (OidIsValid(comm) && op_in_opfamily(comm, ix->opfamily[k]))
				return true;
		}
		return false;
	}
	if (IsA(clause, ScalarArrayOpExpr))
	{
		const ScalarArrayOpExpr *sa = (const ScalarArrayOpExpr *) clause;
		const Node *l,
				   *r;
		int			k;

		if (!sa->useOr || list_length(sa->args) != 2)
			return false;
		l = sift_strip_relabel_const(linitial(sa->args));
		r = lsecond(sa->args);
		return IsA(l, Var) && ((const Var *) l)->varno == relid && ((const Var *) l)->varlevelsup == 0 &&
			!bms_is_member(relid, pull_varnos(root, (Node *) r)) &&
			(k = index_key_pos(ix, ((const Var *) l)->varattno)) >= 0 &&
			op_in_opfamily(sa->opno, ix->opfamily[k]);
	}
	return false;
}

/* Add a heap attribute to SiftAggInput for exact datum/vector decoding; -1 if the index cannot decode it. */
static int
col_scan_add_attr(SiftAggInput *in, Index relid, Oid heapoid, AttrNumber att)
{
	Oid			typid,
				collid;
	int32		typmod;
	Var		   *v;

	get_atttypetypmodcoll(heapoid, att, &typid, &typmod, &collid);
	if (typid == NUMERICOID)
	{
		/* Read numeric as exact Datum so NaN/Infinity and arbitrary precision match heap semantics. */
		int			pos = -1;

		for (int i = 0; i < in->nkeys; i++)
			if (in->keys[i] == att)
			{
				pos = i;
				break;
			}
		if (pos < 0)
			return -1;
		for (int k = 0; k < in->ncols; k++)
			if (in->col[k].attno == pos + 1)
				return k;
		if (in->ncols == SIFT_AGG_MAX_COLS || !sift_agg_input_holds(in, pos + 1, SAGG_C_DATUM))
			return -1;
		in->col[in->ncols] = (SiftAggInCol) {.attno = pos + 1,.typid = typid,.type = SVEC_DATUM,.scale = SIFT_AGG_SCALE_DATUM};
		return in->ncols++;
	}
	v = makeVar(relid, att, typid, typmod, collid, 0);
	return sift_agg_input_add_value(in, v);
}

static bool
col_scan_add_bq_cols(SiftAggInput *in, Index relid, Oid heapoid, const List *bq_clauses)
{
	Bitmapset  *attrs = NULL;
	int			x = -1;

	pull_varattnos((Node *) bq_clauses, SIFT_AGG_BQ_RELID, &attrs);
	while ((x = bms_next_member(attrs, x)) >= 0)
	{
		const AttrNumber att = (AttrNumber) (x + FirstLowInvalidHeapAttributeNumber);

		if (att <= 0 || col_scan_add_attr(in, relid, heapoid, att) < 0)
			return false;
	}
	return true;
}

static bool
col_scan_covered(SiftAggInput *in, Index relid, Oid heapoid, const AttrNumber *atts, int n, int *slots)
{
	SiftAggInput with = *in;

	for (int i = 0; i < n; i++)
		if ((slots[i] = col_scan_add_attr(&with, relid, heapoid, atts[i])) < 0)
			return false;
	*in = with;
	return true;
}

static Cost
col_scan_fetch_cost(const RelOptInfo *rel, double rows)
{
	Cost		spc_random;

	get_tablespace_page_costs(rel->reltablespace, &spc_random, NULL);
	return rows * (sift_agg_fetch_cost(false) + SIFT_HEAP_VISIT_OPS * cpu_operator_cost) +
		sift_agg_cold_share(rel->pages) * Min(rows, Max((double) rel->pages, 1.0)) * spc_random;
}

static Plan *
col_scan_plan_path(PlannerInfo *root, RelOptInfo *rel, CustomPath *best, List *tlist, List *clauses, List *custom_plans)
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
	sift_agg_collect_params((Node *) list_nth(best->custom_private, COL_SCAN_PRIV_VEXPR), &cs->custom_exprs);
	sift_agg_collect_params((Node *) list_nth(best->custom_private, COL_SCAN_PRIV_BQ), &cs->custom_exprs);
	cs->methods = &sift_agg_col_scan_plan_methods;
	root->glob->relationOids = lappend_oid(root->glob->relationOids, (Oid) linitial_int(ints));
	return &cs->scan.plan;
}

const CustomPathMethods sift_agg_col_scan_path_methods = {"Sift Scan", col_scan_plan_path, NULL};

static void
col_scan_try_source(PlannerInfo *root, RelOptInfo *rel, const SiftAggRelSource *src)
{
	List	   *vexpr_clauses = NIL,
			   *bq_clauses = NIL,
			   *pushed_rinfos = NIL;
	SiftAggInput test_in = src->input;
	bool		has_non_opfamily = false;
	bool		cover;
	Relation	heap;
	int			natts,
				nread;
	AttrNumber *atts;
	int		   *slots;
	Cost		open,
				scan,
				startup,
				total;
	List	   *ints,
			   *priv;

	if (src->is_table || !sift_agg_source_usable(src))
		return;
	foreach_node(RestrictInfo, ri, rel->baserestrictinfo)
	{
		SiftAggInput probe_in = test_in;
		SiftAggVexpr probe_vx;
		bool		pushed = false;

		if (ri->pseudoconstant || ri->security_level != 0 ||
			contain_volatile_functions((Node *) ri->clause) ||
			contain_subplans((Node *) ri->clause) ||
			has_exec_param_walker((Node *) ri->clause, NULL) ||
			agg_node_may_raise((Node *) ri->clause))
			continue;
		if (sift_agg_vexpr_quals(CurrentMemoryContext, list_make1(ri->clause), rel->relid, NULL, &probe_in, &probe_vx))
		{
			vexpr_clauses = lappend(vexpr_clauses, ri->clause);
			test_in = probe_in;
			pushed = true;
		}
		else
		{
			Node	   *batch = copyObject((Node *) ri->clause);

			ChangeVarNodes(batch, rel->relid, SIFT_AGG_BQ_RELID, 0);
			if (sift_agg_bq_plan_ok(root, &src->input, (Expr *) batch))
			{
				bq_clauses = lappend(bq_clauses, batch);
				pushed = true;
			}
		}
		if (pushed)
		{
			pushed_rinfos = lappend(pushed_rinfos, ri);
			has_non_opfamily |= !is_index_opfamily_clause(root, src->ix, ri->clause, rel->relid);
		}
	}
	if (!has_non_opfamily)
		return;
	if (vexpr_clauses != NIL)
	{
		SiftAggVexpr check_vx;

		test_in = src->input;
		if (!sift_agg_vexpr_quals(CurrentMemoryContext, vexpr_clauses, rel->relid, NULL, &test_in, &check_vx))
			return;
	}
	if (bq_clauses != NIL && !col_scan_add_bq_cols(&test_in, rel->relid, src->heapoid, bq_clauses))
		return;

	heap = table_open(src->heapoid, NoLock);
	natts = Max(RelationGetNumberOfAttributes(heap), 1);
	atts = palloc(natts * sizeof(AttrNumber));
	slots = palloc(natts * sizeof(int));
	nread = sift_agg_sip_read_attrs(heap, list_make2(rel->reltarget->exprs, extract_actual_clauses(rel->baserestrictinfo, false)),
									rel->relid, atts);
	table_close(heap, NoLock);
	cover = col_scan_covered(&test_in, rel->relid, src->heapoid, atts, nread, slots);

	if (cover)
	{
		sift_agg_scan_price(root, rel, src->ix, 0, bq_clauses, &open, &scan);
		startup = open + rel->reltarget->cost.startup + rel->baserestrictcost.startup;
		total = scan + rel->reltarget->cost.startup + rel->baserestrictcost.startup +
			(cpu_tuple_cost + rel->reltarget->cost.per_tuple + rel->baserestrictcost.per_tuple) * rel->rows;
	}
	else
	{
		PathTarget	empty = {.exprs = NIL};
		RelOptInfo	filt = *rel;
		const double pushed_rows = clamp_row_est(rel->tuples *
												 clauselist_selectivity(root, pushed_rinfos, rel->relid, JOIN_INNER, NULL));

		filt.reltarget = &empty;
		sift_agg_scan_price(root, &filt, src->ix, 0, bq_clauses, &open, &scan);
		startup = open + rel->reltarget->cost.startup + rel->baserestrictcost.startup;
		total = scan + col_scan_fetch_cost(rel, pushed_rows) +
			rel->reltarget->cost.startup + rel->baserestrictcost.startup +
			(cpu_tuple_cost + rel->reltarget->cost.per_tuple) * rel->rows +
			rel->baserestrictcost.per_tuple * pushed_rows;
	}

	ints = list_make3_int((int) src->reloid, (int) rel->relid, (int) cover);
	priv = list_make3(ints, vexpr_clauses, bq_clauses);
	sift_agg_add_path(rel, &sift_agg_col_scan_path_methods, startup, total, rel->rows, NIL, priv, NIL);
}

void
sift_agg_col_scan_rel_paths(PlannerInfo *root, RelOptInfo *rel, Index rti, RangeTblEntry *rte)
{
	SiftAggRelSource *src;
	int			nsrc;

	if (!sift_enable_col_scan || !enable_indexscan || sift_planning_without_sift_agg ||
		rte->rtekind != RTE_RELATION || rel->reloptkind != RELOPT_BASEREL ||
		rel->baserestrictinfo == NIL || root->rowMarks != NIL || root->parse->rowMarks != NIL ||
		root->parse->resultRelation == rel->relid ||
		root->parse->hasAggs || root->parse->groupClause != NIL || root->parse->groupingSets != NIL ||
		!sift_agg_base_rel_ok(root, rel) || reads_system_column(rel))
		return;
	src = sift_agg_rel_sources_alloc(root, rel, &nsrc);
	for (int i = 0; i < nsrc; i++)
		col_scan_try_source(root, rel, &src[i]);
}

/* ---- execution ---- */

static const SiftVec *
col_scan_held_col(void *arg, const SiftAggInCol *col)
{
	ColScanState *st = arg;

	for (int i = 0; i < st->in.ncols; i++)
		if (st->in.col[i].attno == col->attno)
			return &st->held[i];
	return NULL;
}

static void
col_scan_take_rows(SiftBatchSel *sel, const SiftAggBatch *b)
{
	const int	words = (b->n + 63) / 64;

	sel->n_raw = b->n;
	for (int w = 0; w < words; w++)
		sel->mask[w] = b->mask != NULL ? b->mask[w] :
			(w * 64 + 64 <= b->n ? ~UINT64CONST(0) : (UINT64CONST(1) << (b->n & 63)) - 1);
	sel->n_active = 0;
	for (int w = 0; w < words; w++)
		sel->n_active += (uint16) pg_popcount64(sel->mask[w]);
	sel->all_active = sel->n_active == b->n;
	sel->has_sel = false;
}

static void
col_scan_begin(CustomScanState *node, EState *estate, int eflags)
{
	ColScanState *st = (ColScanState *) node;
	const CustomScan *cs = (CustomScan *) node->ss.ps.plan;
	Relation	rel = node->ss.ss_currentRelation;

	st->priv = cs->custom_private;
	st->attnos = palloc(Max(RelationGetNumberOfAttributes(rel), 1) * sizeof(AttrNumber));
	st->nattrs = sift_agg_sip_read_attrs(rel, list_make2(cs->scan.plan.targetlist, cs->scan.plan.qual),
										 cs->scan.scanrelid, st->attnos);
	st->fvals = palloc(Max(st->nattrs, 1) * sizeof(Datum));
	st->fnull = palloc(Max(st->nattrs, 1) * sizeof(bool));
}

static Node *
bind_extern_params(Node *n, void *context)
{
	const Param *p = (const Param *) n;
	Datum		value;
	bool		isnull;
	int16		typlen;
	bool		byval;

	if (n == NULL)
		return NULL;
	if (IsA(n, IntList) || IsA(n, OidList) || IsA(n, XidList))
		return copyObject(n);
	if (!IsA(n, Param) || p->paramkind != PARAM_EXTERN)
		return expression_tree_mutator(n, bind_extern_params, context);
	if (!sift_agg_param_value(context, p, &value, &isnull))
		return copyObject(n);
	get_typlenbyval(p->paramtype, &typlen, &byval);
	return (Node *) makeConst(p->paramtype, p->paramtypmod, p->paramcollid, typlen,
							  isnull ? (Datum) 0 : datumCopy(value, byval, typlen), isnull, byval);
}

static void
col_scan_run(ColScanState *st, EState *estate)
{
	const List *ints = linitial(st->priv);
	const Oid	indexoid = (Oid) linitial_int(ints);
	const Index scanrelid = (Index) lsecond_int(ints);
	const bool	cover = list_nth_int(ints, 2) != 0;
	const List *vexpr_clauses = list_nth(st->priv, COL_SCAN_PRIV_VEXPR);
	const List *raw_bq = list_nth(st->priv, COL_SCAN_PRIV_BQ);
	List	   *bq_clauses = NIL;
	const Oid	heapoid = RelationGetRelid(st->css.ss.ss_currentRelation);
	SiftAggInput in = {0};
	SiftAggVexpr vexpr = {0};
	Relation	source;
	bool		ok;

	source = sift_agg_source_open(indexoid, false, AccessShareLock, &in);
	sift_agg_source_enter(source, false, estate->es_snapshot);
	sift_agg_input_bind(&in, estate);
	sift_agg_source_close(source, false, NoLock);

	st->cx = sift_mem_allocset_create(estate->es_query_cxt, "sift col scan");
	if (raw_bq != NIL)
	{
		const MemoryContext old = MemoryContextSwitchTo(st->cx);

		bq_clauses = (List *) bind_extern_params((Node *) raw_bq, estate->es_param_list_info);
		MemoryContextSwitchTo(old);
	}
	if (vexpr_clauses != NIL)
	{
		ok = sift_agg_vexpr_quals(st->cx, vexpr_clauses, scanrelid, estate->es_param_list_info, &in, &vexpr);
		SIFT_INVARIANT(ok, "columnar scan vexpr quals of index %u failed to compile", indexoid);
	}
	if (bq_clauses != NIL)
	{
		ok = col_scan_add_bq_cols(&in, scanrelid, heapoid, bq_clauses);
		SIFT_INVARIANT(ok, "columnar scan batch qual columns of index %u missing", indexoid);
	}
	if (cover)
	{
		st->slots = MemoryContextAlloc(st->cx, Max(st->nattrs, 1) * sizeof(int));
		st->cols = MemoryContextAlloc(st->cx, Max(st->nattrs, 1) * sizeof(SiftAggInCol));
		ok = col_scan_covered(&in, scanrelid, heapoid, st->attnos, st->nattrs, st->slots);
		SIFT_INVARIANT(ok, "index %u does not cover columnar scan outputs", indexoid);
		for (int i = 0; i < st->nattrs; i++)
			st->cols[i] = in.col[st->slots[i]];
	}
	st->in = in;
	st->src = sift_agg_rel_open(estate, &in, vexpr_clauses != NIL ? &vexpr : NULL, false);
	if (bq_clauses != NIL)
	{
		st->sel = MemoryContextAllocAligned(st->cx, sizeof(SiftBatchSel), 64, MCXT_ALLOC_ZERO);
		st->bq = sift_agg_bq_open(st->cx, bq_clauses, &st->in, col_scan_held_col, st, NULL, false);
	}
	st->ran = true;
}

static void
col_scan_covered_values(ColScanState *st, int r)
{
	const MemoryContext old = MemoryContextSwitchTo(st->css.ss.ps.ps_ExprContext->ecxt_per_tuple_memory);

	for (int i = 0; i < st->nattrs; i++)
		st->fvals[i] = sift_agg_vec_datum(&st->b.col[st->slots[i]], (uint16) r,
										  st->cols[i].typid, st->cols[i].scale, &st->fnull[i]);
	MemoryContextSwitchTo(old);
}

static TupleTableSlot *
col_scan_next(ScanState *ss)
{
	ColScanState *st = (ColScanState *) ss;
	TupleTableSlot *slot = ss->ss_ScanTupleSlot;

	if (!st->ran)
		col_scan_run(st, ss->ps.state);
	while (st->src != NULL)
	{
		if (!st->in_batch)
		{
			if (!st->src->next(st->src, &st->b))
				return NULL;
			if (st->bq != NULL)
			{
				for (int i = 0; i < st->in.ncols; i++)
					st->held[i] = st->b.col[i];
				col_scan_take_rows(st->sel, &st->b);
				sift_agg_bq_filter(st->bq, st->sel);
				if (st->sel->n_active == 0)
					continue;
				st->b.mask = st->sel->mask;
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
				col_scan_covered_values(st, r);
			else
			{
				const bool	fetched = st->b.tag != NULL &&
					st->src->fetch(st->src, st->b.tag[r], st->attnos, st->nattrs, st->fvals, st->fnull);

				SIFT_INVARIANT(fetched, "columnar scan row has no heap tuple to fetch");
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
	return NULL;
}

static bool
col_scan_recheck(ScanState *ss, TupleTableSlot *slot)
{
	return true;
}

static TupleTableSlot *
col_scan_exec(CustomScanState *node)
{
	return ExecScan(&node->ss, col_scan_next, col_scan_recheck);
}

static void
col_scan_release(ColScanState *st)
{
	if (st->src != NULL)
		st->src->close(st->src);
	if (st->cx != NULL)
		MemoryContextDelete(st->cx);
	st->src = NULL;
	st->cx = NULL;
	st->bq = NULL;
	st->sel = NULL;
	st->slots = NULL;
	st->cols = NULL;
	st->in_batch = false;
	st->ran = false;
}

static void
col_scan_end(CustomScanState *node)
{
	col_scan_release((ColScanState *) node);
}

static void
col_scan_rescan(CustomScanState *node)
{
	col_scan_release((ColScanState *) node);
	sift_cscan_rescan(node);
}

static void
col_scan_explain(CustomScanState *node, List *ancestors, ExplainState *es)
{
	ColScanState *st = (ColScanState *) node;
	const List *ints = linitial(st->priv);

	sift_agg_explain_index(es, (Oid) linitial_int(ints), false);
	if (es->analyze && st->ran && !list_nth_int(ints, 2))
		ExplainPropertyUInteger("Rows Reread From Heap", NULL, st->fetches, es);
}

static const CustomExecMethods col_scan_exec_methods = {
	.CustomName = "Sift Scan",
	.BeginCustomScan = col_scan_begin,
	.ExecCustomScan = col_scan_exec,
	.EndCustomScan = col_scan_end,
	.ReScanCustomScan = col_scan_rescan,
	.ExplainCustomScan = col_scan_explain,
};

SIFT_CSCAN_CREATE_STATE(col_scan_create_state, ColScanState, col_scan_exec_methods, &TTSOpsVirtual)

const CustomScanMethods sift_agg_col_scan_plan_methods = {"Sift Scan", col_scan_create_state};
