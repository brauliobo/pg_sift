#include "postgres.h"

#include <float.h>

#include "access/genam.h"
#include "access/table.h"
#include "access/xact.h"
#include "catalog/namespace.h"
#include "miscadmin.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"
#include "optimizer/restrictinfo.h"
#include "parser/parsetree.h"
#include "utils/hsearch.h"
#include "utils/inval.h"
#include "utils/lsyscache.h"
#ifdef SIFT_TESTING
#include "funcapi.h"
#endif

#include "agg/cost/card.h"
#include "agg/cost/cost.h"
#include "agg/cost/model.h"
#include "agg/cube.h"
#include "agg/plan/preagg_am.h"
#include "agg/plan/rewrite.h"
#include "agg/unnest/cells_two.h"
#include "agg/refuse.h"
#include "agg/settings.h"
#include "agg/cost/derived_preagg.h"
#include "agg/expr/pg.h"
#include "agg/source_rel.h"
#include "col/api/rel.h"
#include "col/f2/agg/preagg_source.h"
#include "col/f2/agg/proj/host.h"
#include "col/f2/f2.h"
#include "col/f2/part/pin_scan.h"
#include "col/f2/preagg/am.h"
#include "col/f2/preagg/path.h"
#include "col/f2/slab_view.h"
#include "core/catalog.h"
#include "core/memtrack.h"
#include "core/steps.h"


static double
base_scan_rows(PlannerInfo *root, RelOptInfo *rel, Oid baserel, const SiftAggSpec *spec, const SiftAggAggPrice *scan)
{
	const double rows = Max(rel->rows, 1.0);

	if (spec->is_table)
	{
		const double prune = sift_agg_table_prune(root, rel->relid, rel->baserestrictinfo, sift_agg_table_lead(baserel));
		const double gran = Min(rel->tuples, (double) sift_f2_granule_rows());

		return Max(rel->tuples * prune, Max(gran, rows));
	}
	return Max(scan != NULL ? scan->rows_in_units : rel->tuples, rows);
}

#ifdef SIFT_TESTING
typedef struct PreaggLookupPlanStats
{
	int64		lookup_rel_walks;
	int64		lookup_rel_nodes;
	int64		lookup_rel_hits;
	int64		cand_loads;
	int64		cand_hits;
} PreaggLookupPlanStats;

static PreaggLookupPlanStats preagg_lookup_plan_stats;
#endif

typedef struct LookupLevelEntry
{
	const PlannerInfo *level;
	const Query *parse;
	int			rtable_len;
	HTAB	   *relids;
} LookupLevelEntry;

typedef struct LookupCoveredEntry
{
	const Query *q;
	int			rtable_len;
} LookupCoveredEntry;

typedef struct PreaggPlanCandKey
{
	Oid			heap_oid;
	Oid			base_oid;
	Oid			index_oid;
} PreaggPlanCandKey;

typedef struct PreaggPlanCand
{
	PreaggPlanCandKey key;
	uint64		inval;
	CommandId	cid;
	Oid			resolved_base_oid;
	bool		is_list_lookup;
	bool		has_unnest;
	bool		lookup_checked;
	bool		lookup_ready;
	bool		has_lookup_cube;
	bool		has_overall_rollup;
	uint8		lookup_out_mask;
	int			group_leaf;
	int			lookup_raw_leaf[2];
	int			lookup_ncols;
	SiftPreaggCubeDesc lookup_cube;
	Oid			lookup_relid[2];
	List	   *indpred;
	char	   *relname;
} PreaggPlanCand;

typedef struct LookupPlanCache
{
	MemoryContextCallback gone;
	const PlannerGlobal *glob;
	MemoryContext cx;
	HTAB	   *levels;
	HTAB	   *covered;
	HTAB	   *cands;			/* fallback candidate cache when sift_col_plan_memo() is NULL */
} LookupPlanCache;

static LookupPlanCache *lookup_plan_caches[4];
static unsigned int lookup_plan_cache_next;

static void
lookup_plan_cache_gone(void *arg)
{
	for (int i = 0; i < lengthof(lookup_plan_caches); i++)
		if (lookup_plan_caches[i] == arg)
			lookup_plan_caches[i] = NULL;
}

static LookupPlanCache *
lookup_plan_cache_of(PlannerInfo *root)
{
	const PlannerGlobal *glob = root->glob;
	MemoryContext cx;
	LookupPlanCache *c;

	for (int i = 0; i < lengthof(lookup_plan_caches); i++)
		if (lookup_plan_caches[i] != NULL && lookup_plan_caches[i]->glob == glob)
			return lookup_plan_caches[i];
	cx = GetMemoryChunkContext(unconstify(PlannerGlobal *, glob));
	c = MemoryContextAllocZero(cx, sizeof(LookupPlanCache));
	c->glob = glob;
	c->cx = cx;
	c->gone = (MemoryContextCallback) {.func = lookup_plan_cache_gone, .arg = c};
	MemoryContextRegisterResetCallback(cx, &c->gone);
	lookup_plan_caches[lookup_plan_cache_next++ & (lengthof(lookup_plan_caches) - 1)] = c;
	return c;
}

typedef struct CollectRelCtx
{
	HTAB	   *relids;
	HTAB	   *covered;
} CollectRelCtx;

static void collect_query_rels(const Query *q, CollectRelCtx *ctx);

static bool
collect_sublink_rels(Node *node, void *arg)
{
	CollectRelCtx *ctx = arg;

	if (node == NULL)
		return false;
#ifdef SIFT_TESTING
	preagg_lookup_plan_stats.lookup_rel_nodes++;
#endif
	if (IsA(node, SubLink))
	{
		const SubLink *sl = (const SubLink *) node;

		if (sl->subselect != NULL && IsA(sl->subselect, Query))
			collect_query_rels((const Query *) sl->subselect, ctx);
		return expression_tree_walker(sl->testexpr, collect_sublink_rels, ctx);
	}
	if (IsA(node, Query))
	{
		collect_query_rels((const Query *) node, ctx);
		return false;
	}
	return expression_tree_walker(node, collect_sublink_rels, ctx);
}

static void
collect_query_rels(const Query *q, CollectRelCtx *ctx)
{
	if (q == NULL)
		return;
	check_stack_depth();
	if (ctx->covered != NULL)
	{
		LookupCoveredEntry *cov = hash_search(ctx->covered, &q, HASH_ENTER, NULL);

		cov->rtable_len = list_length(q->rtable);
	}
	foreach_node(RangeTblEntry, rte, q->rtable)
	{
#ifdef SIFT_TESTING
		preagg_lookup_plan_stats.lookup_rel_nodes++;
#endif
		if (rte->rtekind == RTE_RELATION && OidIsValid(rte->relid))
		{
			Oid			relid = rte->relid;

			hash_search(ctx->relids, &relid, HASH_ENTER, NULL);
		}
		else if (rte->rtekind == RTE_SUBQUERY && rte->subquery != NULL)
			collect_query_rels(rte->subquery, ctx);
	}
	foreach_node(CommonTableExpr, cte, q->cteList)
	{
#ifdef SIFT_TESTING
		preagg_lookup_plan_stats.lookup_rel_nodes++;
#endif
		if (cte->ctequery != NULL && IsA(cte->ctequery, Query))
			collect_query_rels((const Query *) cte->ctequery, ctx);
	}
	if (q->hasSubLinks)
		query_tree_walker(unconstify(Query *, q), collect_sublink_rels, ctx,
						  QTW_IGNORE_RT_SUBQUERIES | QTW_IGNORE_CTE_SUBQUERIES | QTW_IGNORE_JOINALIASES);
}

static const LookupLevelEntry *
lookup_level_get(LookupPlanCache *c, const PlannerInfo *level, bool record_covered)
{
	const Query *parse = level->parse;
	const int	rtable_len = parse != NULL ? list_length(parse->rtable) : 0;
	LookupLevelEntry *entry;
	bool		found = false;

	if (c->levels == NULL)
	{
		HASHCTL		ctl = {.keysize = sizeof(const PlannerInfo *), .entrysize = sizeof(LookupLevelEntry), .hcxt = c->cx};

		c->levels = hash_create("sift preagg lookup levels", 8, &ctl, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);
	}
	entry = hash_search(c->levels, &level, HASH_ENTER, &found);
	if (found && entry->parse == parse && entry->rtable_len == rtable_len)
	{
#ifdef SIFT_TESTING
		preagg_lookup_plan_stats.lookup_rel_hits++;
#endif
		return entry;
	}
	entry->parse = parse;
	entry->rtable_len = rtable_len;
	if (found && entry->relids != NULL)
		hash_destroy(entry->relids);
	{
		HASHCTL		rctl = {.keysize = sizeof(Oid), .entrysize = sizeof(Oid), .hcxt = c->cx};

		entry->relids = hash_create("sift preagg lookup relids", 16, &rctl, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);
	}
	if (record_covered && c->covered == NULL)
	{
		HASHCTL		cctl = {.keysize = sizeof(const Query *), .entrysize = sizeof(LookupCoveredEntry), .hcxt = c->cx};

		c->covered = hash_create("sift preagg lookup covered", 16, &cctl, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);
	}
	if (parse != NULL)
	{
		CollectRelCtx ctx = {.relids = entry->relids, .covered = record_covered ? c->covered : NULL};

#ifdef SIFT_TESTING
		preagg_lookup_plan_stats.lookup_rel_walks++;
#endif
		collect_query_rels(parse, &ctx);
	}
	return entry;
}

static bool
lookup_oids_has(HTAB *relids, Oid relid)
{
	return relids != NULL && hash_search(relids, &relid, HASH_FIND, NULL) != NULL;
}

static bool
lookup_rels_match(PlannerInfo *root, Oid relid0, Oid relid1)
{
	LookupPlanCache *c;
	const PlannerInfo *top = root;
	const LookupLevelEntry *te;
	bool		found[2] = {false, false};

	if (!OidIsValid(relid0) || !OidIsValid(relid1))
		return false;
	c = lookup_plan_cache_of(root);
	while (top->parent_root != NULL)
		top = top->parent_root;
	te = lookup_level_get(c, top, true);
	found[0] = lookup_oids_has(te->relids, relid0);
	found[1] = lookup_oids_has(te->relids, relid1);
	if (found[0] && found[1])
		return true;
	for (const PlannerInfo *level = root; level != top; level = level->parent_root)
	{
		const Query *q = level->parse;
		const LookupLevelEntry *le;

		if (q == NULL)
			continue;
		if (c->covered != NULL)
		{
			const LookupCoveredEntry *cov = hash_search(c->covered, &q, HASH_FIND, NULL);

			if (cov != NULL && cov->rtable_len == list_length(q->rtable))
			{
#ifdef SIFT_TESTING
				preagg_lookup_plan_stats.lookup_rel_hits++;
#endif
				continue;
			}
		}
		le = lookup_level_get(c, level, false);
		found[0] |= lookup_oids_has(le->relids, relid0);
		found[1] |= lookup_oids_has(le->relids, relid1);
		if (found[0] && found[1])
			return true;
	}
	return false;
}

static HTAB *
cand_htab_create(MemoryContext cx)
{
	HASHCTL		ctl = {
		.keysize = sizeof(PreaggPlanCandKey),
		.entrysize = sizeof(PreaggPlanCand),
		.hcxt = cx
	};

	return hash_create("sift planning preagg candidates", 16, &ctl, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);
}

static bool
preagg_index_has_list_lookup(Relation index)
{
	const SiftPreaggIndexOptions *options = (const SiftPreaggIndexOptions *) index->rd_options;

	return options != NULL && GET_STRING_RELOPTION(options, list_lookup) != NULL;
}

static int
find_lookup_raw_leaf(const SiftColSchema *schema, int group_leaf, const char *name)
{
	const char *group;
	size_t		glen;

	if (schema == NULL || group_leaf < 0 || group_leaf >= schema->ncols || name == NULL || *name == '\0')
		return -1;
	group = schema->cols[group_leaf].path;
	if (!sift_col_def_has_path(&schema->cols[group_leaf]))
		return -1;
	glen = strlen(group);
	for (int i = 0; i < schema->ncols; i++)
	{
		const SiftColDef *col = &schema->cols[i];

		if (col->parent != group_leaf || col->kind != SIFT_COLK_SCALAR || col->lane != 0 ||
			(col->flags & SIFT_COLD_DERIVED))
			continue;
		if (strcmp(col->path, name) == 0 ||
			(strncmp(col->path, group, glen) == 0 && col->path[glen] == '.' && strcmp(col->path + glen + 1, name) == 0))
			return i;
	}
	return -1;
}

static bool
lookup_elem_leaf_covered(const PreaggPlanCand *pc, int leaf)
{
	if (leaf < 0)
		return false;
	for (int out = 0; out < 2; out++)
		if (pc->lookup_raw_leaf[out] == leaf)
			return (pc->lookup_out_mask & (1U << out)) != 0;
	if (!pc->has_lookup_cube)
		return false;
	if (pc->lookup_cube.enum_leaf == leaf)
		return true;
	for (int d = 0; d < pc->lookup_cube.ndims; d++)
		if (pc->lookup_cube.dim_leaf[d] == leaf)
			return true;
	return false;
}

static bool
lookup_attr_excluded(const SiftAggSpec *spec, const SiftAggCol *c)
{
	const SiftAggExt *x = spec->ext;

	if (c->src != SAGG_SRC_ATTR || c->derive != 0 || c->jleaf != 0)
		return false;
	if (spec->nkeys > 0 && spec->key[0].src == SAGG_SRC_ATTR && spec->key[0].derive == 0 &&
		spec->key[0].jleaf == 0 && spec->key[0].attno == c->attno)
		return true;
	if (x == NULL)
		return false;
	for (int d = 0; d < x->ndims; d++)
	{
		const SiftAggXDim *xd = &x->dim[d];

		for (int k = 0; k < xd->nkeys; k++)
			if (sift_agg_xdim_key_is_col(xd, k) && xd->fsrc[k] == SAGG_SRC_ATTR &&
				xd->fatt[k] == c->attno)
				return true;
	}
	return false;
}

static int
lookup_attr_leaf_of(const SiftColSchema *schema, const SiftAggCol *c)
{
	if (schema == NULL || c->src != SAGG_SRC_ATTR || c->attno <= 0 || c->jleaf != 0)
		return -1;
	for (int i = 0; i < schema->ncols; i++)
		if (schema->cols[i].attno == c->attno && !sift_col_def_has_path(&schema->cols[i]))
			return i;
	return -1;
}

static bool
lookup_col_elem_leaf_match(const SiftAggSpec *spec, const PreaggPlanCand *pc, const SiftColSchema *schema,
						   const SiftAggCol *c, bool (*leaf_fn)(const PreaggPlanCand *pc, int leaf),
						   bool want_all, bool check_attr)
{
	if (c->derive > 0)
	{
		const SiftAggDerive *d = &spec->derive[c->derive - 1];

		if (d->kind == SVD_PG_EXPR)
		{
			SiftAggPgItem it;

			sift_agg_pgexpr_item(spec, d, &it);
			for (int j = 0; j < it.nin; j++)
				if (lookup_col_elem_leaf_match(spec, pc, schema, &it.col[j], leaf_fn, want_all, check_attr) != want_all)
					return !want_all;
			return want_all;
		}
		for (int j = 0; j < d->ncond; j++)
			if (lookup_col_elem_leaf_match(spec, pc, schema, &d->cond[j], leaf_fn, want_all, check_attr) != want_all)
				return !want_all;
		return lookup_col_elem_leaf_match(spec, pc, schema, &d->src, leaf_fn, want_all, check_attr);
	}
	if (c->src == SAGG_SRC_ELEM)
	{
		const SiftAggXElem *e = &spec->ext->elem;
		const int	leaf = (c->slot >= 0 && c->slot < e->ncols) ? e->col_leaf[c->slot] : -1;

		return leaf_fn(pc, leaf);
	}
	if (check_attr && c->src == SAGG_SRC_ATTR)
	{
		if (lookup_attr_excluded(spec, c))
			return want_all;
		return leaf_fn(pc, lookup_attr_leaf_of(schema, c));
	}
	return want_all;
}

static bool
lookup_col_covered(const SiftAggSpec *spec, const PreaggPlanCand *pc, const SiftColSchema *schema, const SiftAggCol *c)
{
	return lookup_col_elem_leaf_match(spec, pc, schema, c, lookup_elem_leaf_covered, true, true);
}

static bool
lookup_expr_covered(const SiftAggSpec *spec, const PreaggPlanCand *pc, const SiftColSchema *schema, const Node *expr)
{
	const SiftAggExt *x = spec->ext;
	List	   *vars = NIL;
	bool		ok = true;

	if (expr == NULL || !sift_agg_pgexpr_vars((const Expr *) expr, SIFT_AGG_PGX_RELID, 0, &vars))
		return true;
	foreach_ptr(Var, v, vars)
	{
		const int	ridx = v->varattno - 1;

		if (ridx >= 0 && ridx < x->nrcol && x->rcol[ridx].src == SAGG_SRC_ELEM &&
			!lookup_col_covered(spec, pc, schema, &x->rcol[ridx]))
		{
			ok = false;
			break;
		}
	}
	list_free(vars);
	return ok;
}

static bool
lookup_elem_leaf_is_key(const PreaggPlanCand *pc, int leaf)
{
	return leaf >= 0 && (leaf == pc->lookup_raw_leaf[0] || leaf == pc->lookup_raw_leaf[1]);
}

static bool
lookup_col_uses_elem_key(const SiftAggSpec *spec, const PreaggPlanCand *pc, const SiftAggCol *c)
{
	return lookup_col_elem_leaf_match(spec, pc, NULL, c, lookup_elem_leaf_is_key, false, false);
}

static bool
lookup_expr_uses_elem_key(const SiftAggSpec *spec, const PreaggPlanCand *pc, const Node *expr)
{
	const SiftAggExt *x = spec->ext;
	List	   *vars = NIL;
	bool		uses = false;

	if (expr == NULL || !sift_agg_pgexpr_vars((const Expr *) expr, SIFT_AGG_PGX_RELID, 0, &vars))
		return false;
	foreach_ptr(Var, v, vars)
	{
		const int	ridx = v->varattno - 1;

		if (ridx >= 0 && ridx < x->nrcol && x->rcol[ridx].src == SAGG_SRC_ELEM &&
			lookup_col_uses_elem_key(spec, pc, &x->rcol[ridx]))
		{
			uses = true;
			break;
		}
	}
	list_free(vars);
	return uses;
}

static bool
spec_uses_no_lookup_elem_keys(const SiftAggSpec *spec, const PreaggPlanCand *pc)
{
	const SiftAggExt *x = spec->ext;

	if (x == NULL)
		return true;
	for (int i = 0; i < spec->nkeys; i++)
	{
		const SiftAggCol *k = &spec->key[i];

		if (k->derive == 0 && k->src == SAGG_SRC_DIM && k->dim == SIFT_AGG_JOINED_DIM)
			return false;
		if (lookup_col_uses_elem_key(spec, pc, k))
			return false;
	}
	foreach_ptr(Node, q, x->resid)
		if (lookup_expr_uses_elem_key(spec, pc, q))
			return false;
	return true;
}

static bool
lookup_dims_cover(const SiftAggSpec *spec, const PreaggPlanCand *pc, const SiftColSchema *schema)
{
	const SiftAggExt *x = spec->ext;

	if (x == NULL)
		return true;
	for (int i = 0; i < spec->nkeys; i++)
	{
		const SiftAggCol *k = &spec->key[i];

		if (k->derive == 0 && k->src == SAGG_SRC_DIM && k->dim == SIFT_AGG_JOINED_DIM)
		{
			if (k->slot >= 0 && k->slot < list_length(x->jexpr) &&
				!lookup_expr_covered(spec, pc, schema, list_nth(x->jexpr, k->slot)))
				return false;
		}
		else if (!lookup_col_covered(spec, pc, schema, k))
			return false;
	}
	foreach_ptr(Node, q, x->resid)
		if (!lookup_expr_covered(spec, pc, schema, q))
			return false;
	return true;
}

static bool
preagg_cand_matches_query(const PreaggPlanCand *pc, bool elem_unnest, int query_group_leaf)
{
	if (!elem_unnest)
		return !pc->is_list_lookup && !pc->has_unnest;
	if (pc->is_list_lookup || pc->has_unnest)
		return pc->group_leaf == query_group_leaf;
	return true;
}

static void
preagg_plan_cand_load_lookup(PreaggPlanCand *entry, Relation heap, Relation base, Relation index)
{
	const SiftPreaggIndexSpec *definition = NULL;

	if (entry->lookup_checked)
		return;
	entry->lookup_checked = true;
#ifdef SIFT_TESTING
	preagg_lookup_plan_stats.cand_loads++;
#endif
	if (sift_agg_derived_preagg_lookup_ready(heap, index, base, &definition) &&
		definition != NULL && definition->lookup.decl != NULL)
	{
		const SiftListLookupDecl *decl = definition->lookup.decl;
		const SiftColSchema *schema = base == heap ? sift_f2_store_open(base)->schema : sift_col_rel(base)->schema;

		entry->lookup_ready = true;
		entry->group_leaf = definition->group_leaf;
		entry->lookup_ncols = definition->plan.ncols;
		if (definition->plan.ncubes > 0)
		{
			entry->has_lookup_cube = true;
			entry->lookup_cube = definition->plan.cube[0];
			for (int d = 0; d < entry->lookup_cube.ndims; d++)
				if (entry->lookup_cube.dim_leaf[d] >= entry->lookup_ncols)
				{
					const int	out_idx = entry->lookup_cube.dim_leaf[d] - entry->lookup_ncols;

					if (out_idx >= 0 && out_idx < 2)
						entry->lookup_out_mask |= (uint8) (1U << out_idx);
				}
		}
		for (int i = 0; i < 2; i++)
		{
			const char *schema_name = decl->schema[i];

			entry->lookup_raw_leaf[i] = find_lookup_raw_leaf(schema, definition->group_leaf, decl->raw[i]);
			if (schema_name != NULL)
			{
				Oid			ns = get_namespace_oid(schema_name, true);

				entry->lookup_relid[i] = OidIsValid(ns) ? get_relname_relid(decl->relation[i], ns) : InvalidOid;
			}
			else
				entry->lookup_relid[i] = RelnameGetRelid(decl->relation[i]);
		}
		for (int c = 0; c < definition->plan.ncubes; c++)
		{
			const SiftPreaggCubeDesc *cd = &definition->plan.cube[c];
			bool		indep = (cd->flags & SIFT_PCUBE_PER_FACT) != 0;

			for (int d = 0; indep && d < cd->ndims; d++)
			{
				if (cd->dim_leaf[d] >= entry->lookup_ncols ||
					lookup_elem_leaf_is_key(entry, cd->dim_leaf[d]))
					indep = false;
			}
			if (indep)
			{
				entry->has_overall_rollup = true;
				break;
			}
		}
	}
}

static PreaggPlanCand *
preagg_plan_cand_get(PlannerInfo *root, Relation heap, Relation base, const IndexOptInfo *ix)
{
	static HTAB *plan_cands;
	static uint64 plan_cands_epoch;
	uint64		plan;
	MemoryContext cx = sift_col_plan_memo(&plan);
	HTAB	   *htab;
	const PreaggPlanCandKey key = {
		.heap_oid = RelationGetRelid(heap),
		.base_oid = RelationGetRelid(base),
		.index_oid = ix->indexoid
	};
	const uint64 inval = SharedInvalidMessageCounter;
	const CommandId cid = GetCurrentCommandId(false);
	PreaggPlanCand *entry;
	bool		found = false;

	if (cx != NULL)
	{
		if (plan_cands_epoch != plan)
		{
			plan_cands = cand_htab_create(cx);
			plan_cands_epoch = plan;
		}
		htab = plan_cands;
	}
	else
	{
		LookupPlanCache *c = lookup_plan_cache_of(root);

		cx = c->cx;
		if (c->cands == NULL)
			c->cands = cand_htab_create(cx);
		htab = c->cands;
	}
	entry = hash_search(htab, &key, HASH_ENTER, &found);
	if (found && entry->inval == inval && entry->cid == cid)
	{
#ifdef SIFT_TESTING
		if (entry->is_list_lookup)
			preagg_lookup_plan_stats.cand_hits++;
#endif
		return entry;
	}
	*entry = (PreaggPlanCand) {
		.key = key,
		.inval = inval,
		.cid = cid,
		.resolved_base_oid = sift_derived_plan_base_oid(heap, ix->indexoid),
		.group_leaf = -1,
		.lookup_raw_leaf = {-1, -1}
	};
	if (entry->resolved_base_oid == key.base_oid)
	{
		Relation	index = index_open(ix->indexoid, AccessShareLock);
		const SiftPreaggIndexOptions *options = (const SiftPreaggIndexOptions *) index->rd_options;
		const char *unnest = options != NULL ? GET_STRING_RELOPTION(options, unnest) : NULL;
		MemoryContext old_cx = MemoryContextSwitchTo(cx);

		entry->relname = pstrdup(RelationGetRelationName(index));
		if (ix->indpred != NIL)
			entry->indpred = copyObject(RelationGetIndexPredicate(index));
		entry->is_list_lookup = preagg_index_has_list_lookup(index);
		entry->has_unnest = unnest != NULL && pg_strcasecmp(unnest, "none") != 0;
		if (entry->has_unnest)
		{
			const SiftColSchema *schema = base == heap ? sift_f2_store_open(base)->schema : sift_col_rel(base)->schema;

			entry->group_leaf = sift_preagg_find_group(schema, unnest);
		}
		MemoryContextSwitchTo(old_cx);
		index_close(index, AccessShareLock);
	}
	return entry;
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
				Relation	index;

				SIFT_WALK_STEP(veto_w);
				index = index_open(ix->indexoid, AccessShareLock);
				if (preagg_index_has_list_lookup(index))
					spec->derived_list_veto = sift_preagg_veto_append(spec->derived_list_veto, ix->indexoid, "derived_shape");
				index_close(index, AccessShareLock);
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
			PreaggPlanCand *pc;
			Relation	index;
			SiftDerivedPreaggCost cost;
			SiftAggSpec probe = *spec;
			SiftRefusalCandidate cand = {.indexoid = ix->indexoid,.amoid = am,.cube_ordinal = -1,.coverage = -1.0,.linked_ratio = -1.0};

			SIFT_WALK_STEP(ix_w);
			pc = preagg_plan_cand_get(root, heap, base, ix);
			if (!OidIsValid(pc->resolved_base_oid))
			{
				if (sift_agg_arms_noted())
					sift_agg_arm_candidate_refused("sift_preagg", &cand, AGG_REFUSE_DETACHED, get_rel_name(ix->indexoid), false);
				continue;
			}
			if (pc->resolved_base_oid != baserel)
				continue;
			if (!preagg_cand_matches_query(pc, elem_unnest, elem_unnest ? spec->ext->elem.group_leaf : -1))
			{
				if (elem_unnest && pc->is_list_lookup)
					spec->derived_list_veto = sift_preagg_veto_append(spec->derived_list_veto, ix->indexoid, "derived_shape");
				if (sift_agg_arms_noted())
					sift_agg_arm_candidate_refused("sift_preagg", &cand, AGG_REFUSE_DERIVED_SHAPE, pc->relname, elem_unnest && pc->is_list_lookup);
				continue;
			}
			if (!elem_unnest && ix->indpred != NIL && !ix->predOK)
			{
				if (sift_agg_arms_noted())
					sift_agg_arm_candidate_refused("sift_preagg", &cand, AGG_REFUSE_PREDICATE, pc->relname, false);
				continue;
			}
			if (scratch == NULL)
				scratch = sift_mem_allocset_create(old_cx, "sift preagg plan");
			else
				MemoryContextReset(scratch);
			MemoryContextSwitchTo(scratch);
			if (elem_unnest)
			{
				if (pc->is_list_lookup)
				{
					double		lcost, lshare = 1.0;
					bool		matched = false;

					if (ix->indpred == NIL || ix->predOK || predicate_implied_by(pc->indpred, clauses, false))
					{
						index = index_open(ix->indexoid, AccessShareLock);
						preagg_plan_cand_load_lookup(pc, heap, base, index);
						if (pc->lookup_ready && pc->group_leaf == spec->ext->elem.group_leaf &&
							((pc->has_overall_rollup && spec_uses_no_lookup_elem_keys(spec, pc)) ||
							 lookup_rels_match(root, pc->lookup_relid[0], pc->lookup_relid[1])) &&
							lookup_dims_cover(spec, pc, base == heap ? sift_f2_store_open(base)->schema : sift_col_rel(base)->schema))
							matched = sift_agg_derived_preagg_lookup_cost(heap, index, base, spec, rows, &lcost, &lshare);
						index_close(index, AccessShareLock);
					}
					if (matched)
					{
						if (lcost < best_lookup_cost)
						{
							SiftTwoExtPlan ext = {0};
							uint32		lookup_dims = 0;
							int			dead_left = -1,
										mapped_rcol = -1;

							best_lookup_cost = lcost;
							spec->derived_list_preagg = ix->indexoid;
							spec->derived_list_uncovered_share = lshare;
							spec->derived_dead_left_dim1 = 0;
							if (sift_agg_two_filter_dims_ok(spec, -1, &ext, &lookup_dims, &dead_left, &mapped_rcol) &&
								dead_left >= 0)
								spec->derived_dead_left_dim1 = (int8) (dead_left + 1);
						}
						MemoryContextSwitchTo(old_cx);
						root->glob->relationOids = list_append_unique_oid(root->glob->relationOids, ix->indexoid);
						sift_agg_arm_candidate_priced("sift_preagg", &cand, normal, normal);
						continue;
					}
					MemoryContextSwitchTo(old_cx);
					spec->derived_list_veto = sift_preagg_veto_append(spec->derived_list_veto, ix->indexoid, "derived_shape");
					sift_agg_arm_candidate_refused("sift_preagg", &cand, AGG_REFUSE_DERIVED_SHAPE, pc->relname, true);
					continue;
				}
				if (ix->indpred != NIL && !ix->predOK && !predicate_implied_by(pc->indpred, clauses, false))
				{
					MemoryContextSwitchTo(old_cx);
					if (sift_agg_arms_noted())
						sift_agg_arm_candidate_refused("sift_preagg", &cand, AGG_REFUSE_PREDICATE, pc->relname, false);
					continue;
				}
			}
			index = index_open(ix->indexoid, AccessShareLock);
			if (!sift_agg_force)
			{
				const SiftPreaggIndexSpec *definition = NULL;

				if (sift_agg_derived_preagg_lookup_ready(heap, index, base, &definition) &&
					sift_preagg_plan_is_month_only(definition))
				{
					Relation	base_idx = spec->is_table ? NULL : base;
					double		full_days = 0.0,
								window_days = 0.0,
								span_days = 0.0;

					if (sift_agg_spec_range_days(heap, base_idx, spec, &full_days, &window_days, &span_days) &&
						window_days > 0.0 && full_days <= 0.0)
					{
						MemoryContextSwitchTo(old_cx);
						sift_agg_arm_candidate_refused("sift_preagg", &cand, AGG_REFUSE_COST, pc->relname, false);
						index_close(index, AccessShareLock);
						continue;
					}
				}
			}
			probe.derived_preagg = ix->indexoid;
			probe.derived_quals_implied = ix->indpred != NIL && predicate_implied_by(clauses, pc->indpred, false);
			cost = elem_unnest
				? sift_agg_derived_map_preagg_cost(heap, index, base, &probe, groups, rows, Min(rel->rows / Max(rel->tuples, 1.0), 1.0))
				: sift_agg_derived_preagg_cost(heap, index, base, &probe, groups, rows, Min(rel->rows / Max(rel->tuples, 1.0), 1.0));
			MemoryContextSwitchTo(old_cx);
			if (elem_unnest && !sift_agg_force)
			{
				if (cost.cost_veto)
					spec->derived_list_veto = sift_preagg_veto_append(spec->derived_list_veto, ix->indexoid, "cube_cost_exceeds_raw");
				else if (cost.shape_veto)
					spec->derived_list_veto = sift_preagg_veto_append(spec->derived_list_veto, ix->indexoid, "derived_shape");
			}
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

Cost
sift_agg_preagg_open_cost(const RelOptInfo *rel, Cost open_cost)
{
	return SIFT_OPEN_F2_PART_OPS * cpu_operator_cost + (open_cost > SIFT_CACHED_OPEN_OPS * cpu_operator_cost && rel->rows < 256.0 ? open_cost : 0.0);
}

double
sift_agg_price_preagg(PlannerInfo *root, RelOptInfo *rel, Oid base, SiftAggSpec *spec, const SiftAggAggPrice *scan,
					  double groups, double input_rows, Path *path, double *scale_out)
{
	const Cost normal = path->total_cost;
	const double scan_rows = base_scan_rows(root, rel, base, spec, scan);
	const Cost emit = Max(path->total_cost - path->startup_cost, 0.0);
	const double rows = choose_preagg(root, rel, base, spec, groups, scan_rows, normal, emit);
	const double scale = rows / scan_rows;

	if (scale_out != NULL)
		*scale_out = 1.0;
	if (!OidIsValid(spec->derived_preagg))
		return input_rows;
	{
		const Cost	open_cost = Min(sift_agg_open_cost(root, rel, spec, base, spec->is_table), path->startup_cost);
		const Cost	scan_work = Max(path->startup_cost - open_cost, 0.0);

		path->startup_cost = sift_agg_preagg_open_cost(rel, open_cost) + scan_work * scale;
		path->total_cost = path->startup_cost + emit;
	}
	if (scale_out != NULL)
		*scale_out = scale;
	return Min(Min(input_rows, rows), Max(input_rows * scale, groups));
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

#ifdef SIFT_TESTING
PG_FUNCTION_INFO_V1(sift_test_preagg_lookup_plan_stats);

Datum
sift_test_preagg_lookup_plan_stats(PG_FUNCTION_ARGS)
{
	const bool	reset = PG_GETARG_BOOL(0);
	Datum		vals[5];
	bool		isnull[5] = {false};
	TupleDesc	tupdesc;

	vals[0] = Int64GetDatum(preagg_lookup_plan_stats.lookup_rel_walks);
	vals[1] = Int64GetDatum(preagg_lookup_plan_stats.lookup_rel_nodes);
	vals[2] = Int64GetDatum(preagg_lookup_plan_stats.lookup_rel_hits);
	vals[3] = Int64GetDatum(preagg_lookup_plan_stats.cand_loads);
	vals[4] = Int64GetDatum(preagg_lookup_plan_stats.cand_hits);
	if (reset)
		memset(&preagg_lookup_plan_stats, 0, sizeof(preagg_lookup_plan_stats));
	SIFT_INVARIANT(get_call_result_type(fcinfo, NULL, &tupdesc) == TYPEFUNC_COMPOSITE,
				   "return type must be a row type");
	return HeapTupleGetDatum(heap_form_tuple(BlessTupleDesc(tupdesc), vals, isnull));
}
#endif
