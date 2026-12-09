#include "postgres.h"

#include "access/genam.h"
#include "access/table.h"
#include "catalog/namespace.h"
#include "nodes/nodeFuncs.h"
#include "core/horizon.h"
#include "optimizer/optimizer.h"
#include "optimizer/restrictinfo.h"
#include "parser/parsetree.h"
#include "utils/lsyscache.h"

#include "agg/cost/card.h"
#include "agg/plan/preagg_am.h"
#include "agg/plan/rewrite.h"
#include "agg/refuse.h"
#include "agg/cost/derived_preagg.h"
#include "agg/source_rel.h"
#include "col/f2/f2.h"
#include "col/f2/preagg/am.h"
#include "core/catalog.h"


static double
base_scan_rows(PlannerInfo *root, RelOptInfo *rel, Oid baserel, const SiftAggSpec *spec, double groups)
{
	const double rows = Max(rel->rows, 1.0);

	if (spec->is_table)
	{
		const double prune = sift_agg_table_prune(root, rel->relid, rel->baserestrictinfo, sift_agg_table_lead(baserel));
		const double gran = Min(rel->tuples, (double) sift_f2_granule_rows());

		return Max(rel->tuples * prune, Max(gran, rows));
	}
	foreach_node(IndexOptInfo, ix, rel->indexlist)
		if (ix->indexoid == baserel)
			return Max(sift_agg_agg_price(root, rel, ix, spec, groups).rows_in_units, rows);
	return Max(rel->tuples, rows);
}

typedef struct LookupRelations
{
	Oid relid[2];
	bool found[2];
} LookupRelations;

static bool
lookup_relations(Node *node, void *arg)
{
	LookupRelations *r = arg;

	if (node != NULL && IsA(node, Query))
		return query_tree_walker(castNode(Query, node), lookup_relations, r, QTW_EXAMINE_RTES_BEFORE);
	if (node != NULL && IsA(node, RangeTblEntry))
	{
		const RangeTblEntry *rte = castNode(RangeTblEntry, node);

		if (rte->rtekind == RTE_RELATION)
			for (int i = 0; i < 2; i++)
				r->found[i] |= rte->relid == r->relid[i];
		return r->found[0] && r->found[1];
	}
	return node != NULL && expression_tree_walker(node, lookup_relations, r);
}

static bool
matches_lookup(PlannerInfo *root, Relation heap, Relation base, Relation index, const SiftAggSpec *spec)
{
	const SiftPreaggIndexOptions *options = (const SiftPreaggIndexOptions *) index->rd_options;
	const char *lookup = options != NULL ? GET_STRING_RELOPTION(options, list_lookup) : NULL;
	SiftDerivedBase binding;
	const SiftPreaggIndexSpec *definition;
	SiftDerivedLedger ledger;
	SiftDerivedLinkHeader identity;
	SiftColMetaPageData meta;
	LookupRelations relations = {0};
	bool guarded;

	if (lookup == NULL)
		return false;
	binding = sift_derived_bound(heap, index, base);
	if (binding.rel == NULL)
		return false;
	definition = sift_preagg_index_prepare(heap, index, &binding, false);
	if (definition == NULL || definition->group_leaf != spec->ext->elem.group_leaf)
		return false;
	for (int i = 0; i < 2; i++)
	{
		const SiftListLookupDecl *decl = definition->lookup.decl;
		const char *schema = decl->schema[i];

		relations.relid[i] = schema != NULL ? get_relname_relid(decl->relation[i], get_namespace_oid(schema, true)) :
			RelnameGetRelid(decl->relation[i]);
	}
	for (PlannerInfo *level = root; level != NULL; level = level->parent_root)
		if (lookup_relations((Node *) level->parse, &relations))
			break;
	if (!relations.found[0] || !relations.found[1])
		return false;
	guarded = sift_horizon_read_guard(index);
	meta = sift_col_meta_read(index);
	sift_derived_ledger_read(index, &meta, &ledger, true);
	sift_horizon_read_unguard(index, guarded);
	identity = sift_derived_identity(&binding, index);
	return ledger.header.derived_state == SIFT_DERIVED_READY && ledger.header.total_linked_rows > 0 &&
		sift_derived_same_base(&identity, &ledger.header);
}

static double
choose_preagg(PlannerInfo *root, RelOptInfo *rel, Oid baserel, SiftAggSpec *spec, double groups, double rows)
{
	const Oid   am = sift_catalog()->preagg_am;
	SiftDerivedPreaggCost best = {.rows = rows};
	Relation    heap;
	Relation    base;
	List       *clauses;
	const bool  lookup = spec->ext != NULL && spec->ext->unnest && spec->ext->elem.group_leaf >= 0;
	List       *indexes = NIL;

	if (!sift_enable_scan || !OidIsValid(am))
		return rows;
	foreach_node(IndexOptInfo, ix, rel->indexlist)
		if (ix->relam == am && !ix->hypothetical)
			indexes = lappend(indexes, ix);
	if (indexes == NIL)
		return rows;
	if (spec->nparts != 0 || (!lookup && (sift_agg_limit_of(root->parse) != 0 || spec->tid_range ||
		spec->route != NULL || spec->ext != NULL || !bms_equal(root->all_baserels, rel->reloptkind == RELOPT_OTHER_MEMBER_REL ? rel->top_parent_relids : rel->relids) ||
		extract_actual_clauses(rel->baserestrictinfo, true) != NIL)))
	{
		if (sift_agg_arms_noted())
			foreach_node(IndexOptInfo, ix, indexes)
				sift_agg_arm_refused_by_shape("sift_preagg", AGG_REFUSE_DERIVED_SHAPE, get_rel_name(ix->indexoid));
		return rows;
	}
	clauses = spec->fact_quals;
	heap = table_open(planner_rt_fetch(rel->relid, root)->relid, NoLock);
	base = spec->is_table ? heap : index_open(baserel, NoLock);
	foreach_node(IndexOptInfo, ix, indexes)
	{
		Relation    index;
		SiftDerivedPreaggCost cost;
		SiftAggSpec probe = *spec;
		Oid			base_oid;

		base_oid = sift_derived_plan_base_oid(heap, ix->indexoid);
		if (!OidIsValid(base_oid))
		{
			if (sift_agg_arms_noted())
				sift_agg_arm_refused_by("sift_preagg", AGG_REFUSE_DETACHED, get_rel_name(ix->indexoid));
			continue;
		}
		if (base_oid != baserel)
			continue;
		if (!lookup && ix->indpred != NIL && !ix->predOK)
		{
			if (sift_agg_arms_noted())
				sift_agg_arm_refused_by("sift_preagg", AGG_REFUSE_PREDICATE, get_rel_name(ix->indexoid));
			continue;
		}
		index = index_open(ix->indexoid, AccessShareLock);
		if (lookup)
		{
			if (predicate_implied_by(RelationGetIndexPredicate(index), clauses, false) &&
				matches_lookup(root, heap, base, index, spec))
			{
				spec->derived_list_preagg = ix->indexoid;
				root->glob->relationOids = list_append_unique_oid(root->glob->relationOids, ix->indexoid);
				index_close(index, AccessShareLock);
				break;
			}
			sift_agg_arm_refused_by_shape("sift_preagg", AGG_REFUSE_DERIVED_SHAPE, RelationGetRelationName(index));
			index_close(index, AccessShareLock);
			continue;
		}
		probe.derived_preagg = ix->indexoid;
		probe.derived_quals_implied = ix->indpred != NIL && predicate_implied_by(clauses, RelationGetIndexPredicate(index), false);
		cost = sift_agg_derived_preagg_cost(heap, index, base, &probe, groups, rows, Min(rel->rows / Max(rel->tuples, 1.0), 1.0));
		if (cost.rows < rows && (best.rows == rows || cost.rank < best.rank))
		{
			best = cost;
			spec->derived_preagg = ix->indexoid;
			spec->derived_quals_implied = probe.derived_quals_implied;
		}
		index_close(index, AccessShareLock);
	}
	if (base != heap)
		index_close(base, NoLock);
	table_close(heap, NoLock);
	if (OidIsValid(spec->derived_preagg))
		root->glob->relationOids = list_append_unique_oid(root->glob->relationOids, spec->derived_preagg);
	return best.rows;
}

double
sift_agg_price_preagg(PlannerInfo *root, RelOptInfo *rel, Oid base, SiftAggSpec *spec,
					  double groups, double input_rows, Path *path)
{
	const Cost normal = path->total_cost;
	const double scan_rows = base_scan_rows(root, rel, base, spec, groups);
	const double rows = choose_preagg(root, rel, base, spec, groups, scan_rows);
	const double scale = rows / scan_rows;
	const Cost emit = Max(path->total_cost - path->startup_cost, 0.0);

	if (!OidIsValid(spec->derived_preagg))
	{
		if (OidIsValid(spec->derived_list_preagg))
			sift_agg_arm_priced("sift_preagg", normal, normal);
		return input_rows;
	}
	path->startup_cost *= scale;
	path->total_cost = path->startup_cost + emit;
	sift_agg_arm_priced("sift_preagg", path->total_cost, normal);
	return Min(input_rows, rows);
}
