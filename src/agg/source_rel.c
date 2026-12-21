/*
 * agg/source_rel.c - the sources of a base relation for the operators of Sift Aggregate (agg/source_rel.h), and the plan of one of them.
 */
#include "postgres.h"

#include "access/genam.h"
#include "access/table.h"
#include "access/sysattr.h"
#include "access/xact.h"
#include "catalog/pg_inherits.h"
#include "executor/executor.h"
#include "optimizer/cost.h"
#include "optimizer/optimizer.h"
#include "parser/parsetree.h"
#include "pgstat.h"
#include "storage/predicate.h"

#include "agg/safety.h"
#include "agg/cost/card.h"
#include "agg/cost/cost.h"
#include "agg/source_rel.h"
#include "agg/qual/bqual.h"
#include "agg/vexpr.h"
#include "col/am.h"
#include "col/scope/scope.h"
#include "core/catalog.h"
#include "core/meta_peek.h"
#include "core/quarantine/quarantine.h"
#include "core/store/ops.h"

bool
sift_agg_rel_scannable(Oid relid)
{
	Oid			col_am = sift_catalog()->col_am;
	Relation	rel;
	bool		found = false;

	if (sift_relid_is_sift_table(relid))
		return true;
	rel = RelationIdGetRelation(relid);
	if (!RelationIsValid(rel))
		return false;
	if (rel->rd_rel->relhasindex && OidIsValid(col_am))
		foreach_oid(ix, RelationGetIndexList(rel))
			if (sift_relid_relam(ix) == col_am && !sift_scope_journal_managed(ix))
			{
				found = true;
				break;
			}
	if (!found && rel->rd_rel->relkind == RELKIND_PARTITIONED_TABLE)
		foreach_oid(child, find_inheritance_children(relid, AccessShareLock))
			if ((found = sift_agg_rel_scannable(child)))
				break;
	RelationClose(rel);
	return found;
}

static bool
rel_is_table(PlannerInfo *root, RelOptInfo *rel)
{
	return sift_agg_rel_owned(planner_rt_fetch(rel->relid, root)->relid, true);
}

static bool
index_is_source(const IndexOptInfo *ix)
{
	return sift_agg_index_owned(ix);
}

bool
sift_agg_rel_has_source(PlannerInfo *root, RelOptInfo *rel)
{
	if (rel_is_table(root, rel))
		return true;
	foreach_ptr(IndexOptInfo, ix, rel->indexlist)
		if (index_is_source(ix))
			return true;
	return false;
}

bool
sift_agg_base_rel_ok(PlannerInfo *root, RelOptInfo *rel)
{
	RangeTblEntry *rte;

	if (rel->reloptkind != RELOPT_BASEREL || IS_DUMMY_REL(rel) || rel->lateral_relids != NULL || agg_query_has_rls(root) || !agg_rel_security_ok(root, rel))
		return false;
	rte = planner_rt_fetch(rel->relid, root);
	return sift_agg_rte_stored(rte) && !rte->inh && rte->tablesample == NULL && sift_agg_rel_has_source(root, rel);
}

bool
sift_agg_source_usable(const SiftAggRelSource *s)
{
	return s->is_table || agg_index_complete(s->ix);
}

/* the columns of the quals of the relation and its key */
static Bitmapset *
qual_cols(RelOptInfo *rel, AttrNumber key)
{
	Bitmapset  *cols = key > 0 ? bms_make_singleton(key - FirstLowInvalidHeapAttributeNumber) : NULL;

	foreach_node(RestrictInfo, ri, rel->baserestrictinfo)
		pull_varattnos((Node *) ri->clause, rel->relid, &cols);
	return cols;
}

/* the sift_table relid decodes the columns cols over the granules the quals of rel leave, as its aggregate scan does (rel: the table, or the parent of the partition relid) */
static void
table_scan_price(PlannerInfo *root, RelOptInfo *rel, Oid relid, const Bitmapset *cols, Cost *open, Cost *total)
{
	SiftAggCostIn in = {.tuples = rel->tuples,.rows = rel->rows,.pages = rel->pages,.f_prune = sift_agg_table_prune(root, rel->relid, rel->baserestrictinfo, sift_agg_table_lead(relid)),.groups = 1,
	.row_frac = sift_agg_rel_row_frac(relid)};
	Cost		startup;

	in.ncols_read = bms_num_members(cols);
	in.natts = rel->max_attr;
	*open = in.open = SIFT_OPEN_OPS * cpu_operator_cost;
	sift_agg_scan_cost(&in, &startup, total);
}

void
sift_agg_source_scan_price(PlannerInfo *root, RelOptInfo *rel, const SiftAggRelSource *s, AttrNumber key, Cost *open, Cost *total)
{
	Bitmapset  *cols = qual_cols(rel, key);

	pull_varattnos((Node *) rel->reltarget->exprs, rel->relid, &cols);
	if (s->is_table)
		table_scan_price(root, rel, s->reloid, cols, open, total);
	else
		sift_agg_scan_price(root, rel, s->ix, key, NIL, open, total);
}

void
sift_agg_source_filter_price(PlannerInfo *root, RelOptInfo *rel, const SiftAggRelSource *s, AttrNumber key, Cost *open, Cost *total)
{
	if (s->is_table)
		table_scan_price(root, rel, s->reloid, qual_cols(rel, key), open, total);
	else
	{
		PathTarget	empty = {.exprs = NIL};
		RelOptInfo	filt = *rel;

		filt.reltarget = &empty;
		sift_agg_scan_price(root, &filt, s->ix, key, NIL, open, total);
	}
}

AttrNumber
sift_agg_table_lead(Oid relid)
{
	const SiftOrderOps *order = sift_store_order_ops(relid, true);

	return order != NULL ? order->lead_att(relid, true) : 0;
}

/* per row decoded, what the quals of the scan of the sift_table relid that PostgreSQL's executor evaluates cost it (a cast of a JSON member, an array an InitPlan gives ...) */
Cost
sift_agg_table_qual_cost(PlannerInfo *root, Oid relid, const List *vqual)
{
	Relation	heap;
	SiftAggInput in;
	Cost		per_row = 0;

	if (vqual == NIL)
		return 0;
	heap = table_open(relid, NoLock);
	sift_agg_input_init_table(&in, heap);
	table_close(heap, NoLock);
	foreach_ptr(Expr, clause, (List *) vqual)
		if (sift_agg_bq_runs_pg(&in, clause))
		{
			QualCost	qc;

			cost_qual_eval_node(&qc, (Node *) clause, root);
			per_row += qc.per_tuple;
		}
	return per_row;
}

void
sift_agg_table_spec_cost(PlannerInfo *root, RelOptInfo *rel, Oid relid, const SiftAggSpec *spec, double groups, Cost *startup, Cost *total)
{
	const AttrNumber lead = sift_agg_table_lead(relid);
	SiftAggCostIn in = {.tuples = rel->tuples,.pages = rel->pages,.rows = rel->rows,.f_prune = sift_agg_table_prune(root, rel->relid, rel->baserestrictinfo, lead),.groups = groups,
	.row_frac = sift_agg_rel_row_frac(relid),.ncols_read = sift_agg_spec_ncols_read(spec),.natts = rel->max_attr};
	const double granules = Max(1.0, ceil(Max(in.tuples, 1.0) / sift_f2_granule_rows()));
	double		join_range_share = 1.0;

	in.open = sift_agg_open_cost(root, rel, spec, relid, true);
	in.qual_row = sift_agg_table_qual_cost(root, relid, spec->vqual);
	if (spec->ext != NULL && spec->ext->ndims > 0)
	{
		join_range_share = sift_agg_range_join_prune(root, rel, NULL, spec, NULL, granules);
		in.f_prune = Min(in.f_prune, join_range_share);
		if (join_range_share < 1.0)
			in.rows = Min(in.rows, Max(in.f_prune * in.tuples, 1.0));
		in.qual_row += sift_agg_in_lists_cost(NULL, rel->baserestrictinfo);
	}
	if (spec->key_runs > 0)
	{
		const double sel = sift_agg_off_key_sel(root, rel, lead, join_range_share);

		in.f_prune = Min(in.f_prune, Min(spec->key_share + spec->key_runs / granules, 1.0));
		in.rows = Min(in.rows, Max(spec->key_share * sel * in.tuples, 1.0));
	}
	sift_agg_scan_cost(&in, startup, total);
}

static int
sift_agg_rel_sources(PlannerInfo *root, RelOptInfo *rel, SiftAggRelSource *out, int max_out)
{
	const Oid	heapoid = planner_rt_fetch(rel->relid, root)->relid;
	int			n = 0;

	if (rel_is_table(root, rel))
	{
		Relation	heap = table_open(heapoid, AccessShareLock);

		out[n] = (SiftAggRelSource) {.reloid = heapoid,.heapoid = heapoid,.is_table = true,.scan_relid = rel->relid};
		sift_agg_input_init_table(&out[n].input, heap);
		table_close(heap, NoLock);
		n++;
	}
	foreach_ptr(IndexOptInfo, ix, rel->indexlist)
	{
		if (n == max_out)
			break;
		if (!index_is_source(ix))
			continue;
		out[n] = (SiftAggRelSource) {.reloid = ix->indexoid,.heapoid = heapoid,.scan_relid = rel->relid,.ix = ix};
		sift_agg_input_init_info(&out[n].input, ix);
		n++;
	}
	return n;
}

SiftAggRelSource *
sift_agg_rel_sources_alloc(PlannerInfo *root, RelOptInfo *rel, int *n)
{
	SiftAggRelSource *out = palloc(SIFT_AGG_REL_SOURCE_CAP(rel) * sizeof(SiftAggRelSource));

	*n = sift_agg_rel_sources(root, rel, out, SIFT_AGG_REL_SOURCE_CAP(rel));
	return out;
}

Relation
sift_agg_source_open(Oid reloid, bool is_table, LOCKMODE lockmode, SiftAggInput *in_out)
{
	Relation	rel = is_table ? table_open(reloid, lockmode) : index_open(reloid, lockmode);

	if (in_out != NULL && is_table)
		sift_agg_input_init_table(in_out, rel);
	else if (in_out != NULL)
		sift_agg_input_init_rel(in_out, rel);
	return rel;
}

void
sift_agg_source_close(Relation rel, bool is_table, LOCKMODE lockmode)
{
	if (is_table)
		table_close(rel, lockmode);
	else
		index_close(rel, lockmode);
}

bool
sift_agg_plan_bind(AggPlan *p, const SiftAggRelSource *s, Relation rel)
{
	p->relid = s->reloid;
	p->index = s->ix;
	p->tab_att = s->part_att;
	if (s->is_table)
		return sift_agg_plan_table(p, s->reloid);
	if (!sift_agg_index_owned(s->ix))
		return false;
	sift_agg_plan_index(p, rel);
	return p->ops != NULL;
}

void
sift_agg_source_enter(Relation source, bool is_table, Snapshot snap)
{
	Relation	heap = source;

	if (is_table)
	{
		pgstat_count_heap_scan(source);
		SIFT_COL_OPEN_GATE();
	}
	else
	{
		sift_quarantine_net(source, sift_meta_peek_format(source).flags);
		pgstat_count_index_scan(source);
	}
	if (!IsolationIsSerializable())
		return;
	if (!is_table)
		heap = table_open(source->rd_index->indrelid, NoLock);
	PredicateLockRelation(heap, snap);
	if (!is_table)
		table_close(heap, NoLock);
}

bool
sift_agg_plan_scan_quals(const PlanState *ps, List **conds, List **pred)
{
	const Plan *p = ps->plan;

	switch (nodeTag(p))
	{
		case T_SeqScan:
			*conds = p->qual;
			*pred = NIL;
			return true;
		case T_IndexScan:
			*conds = list_concat_copy(((const IndexScan *) p)->indexqualorig, p->qual);
			*pred = RelationGetIndexPredicate(((const IndexScanState *) ps)->iss_RelationDesc);
			return true;
		case T_IndexOnlyScan:
			*conds = list_concat(list_concat_copy(((const IndexOnlyScan *) p)->indexqual, ((const IndexOnlyScan *) p)->recheckqual),
								 list_concat_copy(((const IndexOnlyScan *) p)->indexorderby, p->qual));
			*pred = RelationGetIndexPredicate(((const IndexOnlyScanState *) ps)->ioss_RelationDesc);
			return true;
		default:
			return false;
	}
}

void
sift_agg_rescan_child(PlanState *node, PlanState *child)
{
	if (node->chgParam != NULL)
		UpdateChangedParamSet(child, node->chgParam);
	if (child->chgParam == NULL)
		ExecReScan(child);
}

void
sift_agg_rescan_propagate(CustomScanState *node)
{
	foreach_ptr(PlanState, child, node->custom_ps)
		sift_agg_rescan_child(&node->ss.ps, child);
}
