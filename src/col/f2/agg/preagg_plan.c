#include "postgres.h"

#include <float.h>

#include "access/genam.h"
#include "access/table.h"
#include "catalog/namespace.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"
#include "optimizer/restrictinfo.h"
#include "parser/parsetree.h"
#include "utils/lsyscache.h"

#include "agg/cost/card.h"
#include "agg/cost/cost.h"
#include "agg/cost/model.h"
#include "agg/cube.h"
#include "agg/plan/preagg_am.h"
#include "agg/plan/rewrite.h"
#include "agg/refuse.h"
#include "agg/settings.h"
#include "agg/cost/derived_preagg.h"
#include "agg/source_rel.h"
#include "col/f2/agg/preagg_source.h"
#include "col/f2/agg/proj/host.h"
#include "col/f2/f2.h"
#include "col/f2/part/pin_scan.h"
#include "col/f2/preagg/am.h"
#include "col/f2/slab_view.h"
#include "core/catalog.h"
#include "core/memtrack.h"
#include "core/steps.h"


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
	const SiftPreaggIndexSpec *definition = NULL;
	LookupRelations relations = {0};

	if (lookup == NULL)
		return false;
	if (!sift_agg_derived_preagg_lookup_ready(heap, index, base, &definition))
		return false;
	if (definition->lookup.decl == NULL || definition->group_leaf != spec->ext->elem.group_leaf)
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
	return relations.found[0] && relations.found[1];
}

static double
choose_preagg(PlannerInfo *root, RelOptInfo *rel, Oid baserel, SiftAggSpec *spec, double groups, double rows, Cost normal, Cost emit)
{
	const Oid   am = sift_catalog()->preagg_am;
	SiftDerivedPreaggCost best = {.rows = rows, .cube = -1, .cube_ordinal = -1, .coverage = -1.0, .linked_ratio = -1.0};
	double      best_lookup_cost = DBL_MAX;
	Relation    heap;
	Relation    base;
	List       *clauses;
	const bool  elem_unnest = spec->ext != NULL && spec->ext->unnest && spec->ext->elem.group_leaf >= 0;
	List       *indexes = NIL;

	spec->derived_list_veto = NIL;
	if (!sift_enable_scan || !OidIsValid(am))
		return rows;
	foreach_node(IndexOptInfo, ix, rel->indexlist)
		if (ix->relam == am && !ix->hypothetical)
			indexes = lappend(indexes, ix);
	if (indexes == NIL)
		return rows;
	const bool	star_ok = !elem_unnest && sift_agg_preagg_star_ok(spec);

	if (spec->nparts != 0 || (!elem_unnest && (sift_agg_limit_of(root->parse) != 0 || spec->tid_range ||
		(!star_ok && (spec->ext != NULL || !bms_equal(root->all_baserels, rel->reloptkind == RELOPT_OTHER_MEMBER_REL ? rel->top_parent_relids : rel->relids))) ||
		extract_actual_clauses(rel->baserestrictinfo, true) != NIL)))
	{
		if (elem_unnest)
		{
			SIFT_LINEAR_WALK(veto_w, list_length(indexes));
			foreach_node(IndexOptInfo, ix, indexes)
			{
				SIFT_WALK_STEP(veto_w);
				spec->derived_list_veto = lappend_oid(spec->derived_list_veto, ix->indexoid);
			}
		}
		if (sift_agg_arms_noted())
		{
			SIFT_LINEAR_WALK(ref_w, list_length(indexes));
			foreach_node(IndexOptInfo, ix, indexes)
			{
				SiftRefusalCandidate cand = {.indexoid = ix->indexoid, .amoid = am, .cube_ordinal = -1, .coverage = -1.0, .linked_ratio = -1.0};

				SIFT_WALK_STEP(ref_w);
				sift_agg_arm_candidate_refused("sift_preagg", &cand, AGG_REFUSE_DERIVED_SHAPE, get_rel_name(ix->indexoid), true);
			}
		}
		return rows;
	}
	clauses = spec->fact_quals;
	heap = table_open(planner_rt_fetch(rel->relid, root)->relid, NoLock);
	base = spec->is_table ? heap : index_open(baserel, NoLock);
	{
		MemoryContext old_cx = CurrentMemoryContext;
		MemoryContext scratch = NULL;

		SIFT_LINEAR_WALK(ix_w, list_length(indexes));
		foreach_node(IndexOptInfo, ix, indexes)
		{
			Relation	index;
			SiftDerivedPreaggCost cost;
			SiftAggSpec probe = *spec;
			Oid			base_oid;
			SiftRefusalCandidate cand = {.indexoid = ix->indexoid,.amoid = am,.cube_ordinal = -1,.coverage = -1.0,.linked_ratio = -1.0};

			SIFT_WALK_STEP(ix_w);
			base_oid = sift_derived_plan_base_oid(heap, ix->indexoid);
			if (!OidIsValid(base_oid))
			{
				if (sift_agg_arms_noted())
					sift_agg_arm_candidate_refused("sift_preagg", &cand, AGG_REFUSE_DETACHED, get_rel_name(ix->indexoid), false);
				continue;
			}
			if (base_oid != baserel)
				continue;
			if (!elem_unnest && ix->indpred != NIL && !ix->predOK)
			{
				if (sift_agg_arms_noted())
					sift_agg_arm_candidate_refused("sift_preagg", &cand, AGG_REFUSE_PREDICATE, get_rel_name(ix->indexoid), false);
				continue;
			}
			index = index_open(ix->indexoid, AccessShareLock);
			if (scratch == NULL)
				scratch = sift_mem_allocset_create(old_cx, "sift preagg plan");
			else
				MemoryContextReset(scratch);
			MemoryContextSwitchTo(scratch);
			if (elem_unnest)
			{
				const SiftPreaggIndexOptions *options = (const SiftPreaggIndexOptions *) index->rd_options;
				const bool	is_list_lookup = options != NULL && GET_STRING_RELOPTION(options, list_lookup) != NULL;

				if (is_list_lookup)
				{
					double		lcost;

					if ((ix->indpred == NIL || ix->predOK || predicate_implied_by(RelationGetIndexPredicate(index), clauses, false)) &&
						matches_lookup(root, heap, base, index, spec) &&
						sift_agg_derived_preagg_lookup_cost(heap, index, base, rows, &lcost))
					{
						if (lcost < best_lookup_cost)
						{
							best_lookup_cost = lcost;
							spec->derived_list_preagg = ix->indexoid;
						}
						MemoryContextSwitchTo(old_cx);
						root->glob->relationOids = list_append_unique_oid(root->glob->relationOids, ix->indexoid);
						sift_agg_arm_candidate_priced("sift_preagg", &cand, normal, normal);
						index_close(index, AccessShareLock);
						continue;
					}
					MemoryContextSwitchTo(old_cx);
					spec->derived_list_veto = lappend_oid(spec->derived_list_veto, ix->indexoid);
					sift_agg_arm_candidate_refused("sift_preagg", &cand, AGG_REFUSE_DERIVED_SHAPE, RelationGetRelationName(index), true);
					index_close(index, AccessShareLock);
					continue;
				}
				if (ix->indpred != NIL && !ix->predOK && !predicate_implied_by(RelationGetIndexPredicate(index), clauses, false))
				{
					MemoryContextSwitchTo(old_cx);
					if (sift_agg_arms_noted())
						sift_agg_arm_candidate_refused("sift_preagg", &cand, AGG_REFUSE_PREDICATE, RelationGetRelationName(index), false);
					index_close(index, AccessShareLock);
					continue;
				}
			}
			probe.derived_preagg = ix->indexoid;
			probe.derived_quals_implied = ix->indpred != NIL && predicate_implied_by(clauses, RelationGetIndexPredicate(index), false);
			cost = elem_unnest
				? sift_agg_derived_map_preagg_cost(heap, index, base, &probe, groups, rows, Min(rel->rows / Max(rel->tuples, 1.0), 1.0))
				: sift_agg_derived_preagg_cost(heap, index, base, &probe, groups, rows, Min(rel->rows / Max(rel->tuples, 1.0), 1.0));
			MemoryContextSwitchTo(old_cx);
			if (sift_agg_force && cost.cube >= 0 && cost.rows >= rows)
				cost.rows = rows * 0.99;
			if (cost.rows < rows)
			{
				const double cscale = rows > 0.0 ? cost.rows / rows : 1.0;
				const Cost	cand_cost = Max(normal - emit, 0.0) * cscale + emit;

				cand.cube_ordinal = cost.cube_ordinal;
				cand.coverage = cost.coverage;
				cand.linked_ratio = cost.linked_ratio;
				sift_agg_arm_candidate_priced("sift_preagg", &cand, cand_cost, normal);
			}
			{
				const bool	cand_cov = cost.coverage > 0.0;
				const bool	best_cov = best.coverage > 0.0;

				if (cost.rows < rows &&
					(best.rows == rows ||
					 (cand_cov && !best_cov) ||
					 (cand_cov == best_cov &&
					  (cost.rank < best.rank ||
					   (cost.rank == best.rank &&
						(cost.rows < best.rows ||
						 (cost.rows == best.rows && ix->indexoid < spec->derived_preagg)))))))
				{
					best = cost;
					spec->derived_preagg = ix->indexoid;
					spec->derived_preagg_cube1 = cost.cube >= 0 ? cost.cube + 1 : 0;
					spec->derived_quals_implied = probe.derived_quals_implied;
				}
			}
			index_close(index, AccessShareLock);
		}
		if (scratch != NULL)
			MemoryContextDelete(scratch);
	}
	if (base != heap)
		index_close(base, NoLock);
	table_close(heap, NoLock);
	if (OidIsValid(spec->derived_preagg))
		root->glob->relationOids = list_append_unique_oid(root->glob->relationOids, spec->derived_preagg);
	if (OidIsValid(spec->derived_list_preagg))
		root->glob->relationOids = list_append_unique_oid(root->glob->relationOids, spec->derived_list_preagg);
	return best.rows;
}

double
sift_agg_price_preagg(PlannerInfo *root, RelOptInfo *rel, Oid base, SiftAggSpec *spec,
					  double groups, double input_rows, Path *path)
{
	const Cost normal = path->total_cost;
	const double scan_rows = base_scan_rows(root, rel, base, spec, groups);
	const Cost emit = Max(path->total_cost - path->startup_cost, 0.0);
	const double rows = choose_preagg(root, rel, base, spec, groups, scan_rows, normal, emit);
	const double scale = rows / scan_rows;

	if (!OidIsValid(spec->derived_preagg))
		return input_rows;
	{
		const Cost	open_cost = Min(sift_agg_open_cost(root, rel, spec, base, spec->is_table), path->startup_cost);
		const Cost	scan_work = Max(path->startup_cost - open_cost, 0.0);
		const Cost	derived_open = SIFT_OPEN_F2_PART_OPS * cpu_operator_cost;
		const Cost	base_open = open_cost > SIFT_CACHED_OPEN_OPS * cpu_operator_cost && rel->rows < 256.0
			? open_cost : 0.0;

		path->startup_cost = base_open + derived_open + scan_work * scale;
		path->total_cost = path->startup_cost + emit;
	}
	return Min(input_rows, rows);
}

void
sift_preagg_probe_first_granule(Relation heap, Relation base, Snapshot snap,
								void (*probe_fn) (void *, const SiftF2GranOffer *), void *arg)
{
	MemoryContext scratch = sift_mem_allocset_create(CurrentMemoryContext, "sift preagg probe");
	MemoryContext old = MemoryContextSwitchTo(scratch);
	const SiftPlanSnapshot *plan = sift_plan_cache_get(base, scratch);
	const SiftPartDesc *desc = NULL;

	if (heap == base && plan != NULL)
		plan = sift_f2_slab_view(base, sift_f2_store_open(base), plan, scratch);
	if (plan != NULL)
	{
		const SiftAggProjHost host = {.heap = heap != base ? heap : NULL,.rel = base,.snap = snap};
		const SiftAggBaseParts parts = sift_agg_host_base(&host, &plan, false);

		for (int p = 0; p < parts.n; p++)
			if (parts.part[p].ngranules > 0)
			{
				if (desc == NULL || (desc->level == 0 && parts.part[p].level > 0))
					desc = &parts.part[p];
				if (desc->level > 0)
					break;
			}
	}
	if (desc != NULL)
	{
		const SiftColSchema *schema = heap == base ? sift_f2_store_open(base)->schema : sift_col_rel(base)->schema;
		const SiftPart *part = sift_part_open_desc(base, desc, SIFT_PART_ID_ANY);
		const SiftGranuleDesc *dir = sift_part_granule_dir(base, part);
		const SiftF2GranOffer offer = {.rel = base,.part = part,.desc = desc,.schema = schema,
			.g = 0,.gd = &dir[0],.dead = NULL,.snap = snap,.vis = SIFT_GVIS_SETTLED};

		MemoryContextSwitchTo(old);
		probe_fn(arg, &offer);
	}
	else
		MemoryContextSwitchTo(old);
	MemoryContextDelete(scratch);
}

bool
sift_agg_preagg_has_elem_distinct(RelOptInfo *rel)
{
	const Oid	am = sift_catalog()->preagg_am;

	if (!OidIsValid(am))
		return false;
	foreach_node(IndexOptInfo, ix, rel->indexlist)
	{
		Relation	index;
		const SiftPreaggIndexOptions *opt;
		const char *unnest,
				   *measures;
		bool		has_dist;

		if (ix->relam != am)
			continue;
		index = index_open(ix->indexoid, AccessShareLock);
		opt = (const SiftPreaggIndexOptions *) index->rd_options;
		unnest = opt != NULL ? GET_STRING_RELOPTION(opt, unnest) : NULL;
		measures = opt != NULL ? GET_STRING_RELOPTION(opt, measures) : NULL;
		has_dist = unnest != NULL && measures != NULL &&
			pg_strcasecmp(unnest, "none") != 0 &&
			(strstr(measures, "distinct") != NULL || strstr(measures, "DISTINCT") != NULL);
		index_close(index, AccessShareLock);
		if (has_dist)
			return true;
	}
	return false;
}
