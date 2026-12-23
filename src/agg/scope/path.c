#include "postgres.h"

#include "access/stratnum.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/cost.h"
#include "optimizer/optimizer.h"
#include "optimizer/pathnode.h"
#include "optimizer/paths.h"
#include "optimizer/tlist.h"
#include "parser/parsetree.h"
#include "utils/lsyscache.h"
#include "utils/selfuncs.h"

#include "agg/cost/card.h"
#include "agg/cost/cost.h"
#include "agg/cost/model.h"
#include "agg/expr/num.h"
#include "agg/expr/pg.h"
#include "agg/join/pairs.h"
#include "agg/part_prune.h"
#include "agg/plan/ast.h"
#include "agg/plan/int.h"
#include "agg/plan_id.h"
#include "agg/plan/part.h"
#include "agg/safety.h"
#include "agg/scope/ext.h"
#include "agg/scope/route.h"
#include "agg/scope/scope.h"
#include "agg/settings.h"
#include "agg/source_rel.h"
#include "agg/unnest/exists.h"
#include "agg/vexpr.h"
#include "catalog/index.h"
#include "col/api/rel.h"
#include "core/compat.h"
#include "core/opclass.h"

int
sift_agg_scope_index_col(const ScopePlan *p, const Var *v)
{
	if (v->varno != p->fact->relid || v->varlevelsup != 0)
		return -1;
	if (p->index == NULL)
		return v->varattno <= 0 ? -1 : p->leaf == NULL ? v->varattno :
			sift_agg_leaf_attno_of(p->root, p->leaf, p->fact->relid, v->varattno);
	for (int i = 0; i < p->index->ncolumns; i++)
		if (p->index->indexkeys[i] == v->varattno)
			return i + 1;
	return -1;
}

AttrNumber
sift_agg_scope_fact_attno(const ScopePlan *p, int col)
{
	if (p->index != NULL)
		return p->index->indexkeys[col - 1];
	return p->leaf == NULL ? col : sift_agg_top_attno_of(p->root, p->leaf, p->fact->relid, col);
}

Oid
sift_agg_scope_opfamily(const ScopePlan *p, int col)
{
	return p->index == NULL ? p->table_opfamily[col] : p->index->opfamily[col - 1];
}

int
sift_agg_scope_measure_col(ScopePlan *p, const Expr *arg, bool *is_f8_leaf)
{
	if (is_f8_leaf != NULL)
		*is_f8_leaf = false;
	if (IsA(arg, Var))
	{
		const int	col = sift_agg_scope_index_col(p, (const Var *) arg);

		for (int m = 0; col > 0 && m < p->layout.nmeas; m++)
			if (p->layout.meas_col[m] == col && p->layout.meas_path[m] == 0 && p->layout.meas_key[m][0] == '\0')
				return m;
		return -1;
	}
	return sift_agg_scope_measure_json(p, arg, is_f8_leaf);
}

int
sift_agg_scope_measure_of(ScopePlan *p, const Expr *arg)
{
	return sift_agg_scope_measure_col(p, arg, NULL);
}

bool
sift_agg_scope_fact_ok(PlannerInfo *root, RelOptInfo *rel)
{
	return rel != NULL && rel->reloptkind == RELOPT_BASEREL && sift_agg_plain_table(planner_rt_fetch(rel->relid, root)) && rel->lateral_relids == NULL;
}

#define SIFT_SCOPE_PART_META_PAGES 1.0

/* What the fold of the rows of the members pays beyond the counts and sums of the kernels: the generic aggregates and distinct values of each row, and the spill of the groups past hash memory */
static Cost
fold_cost(const ScopePlan *p, double rows, double groups)
{
	double		need;

	return sift_agg_aggs_row_cost(p->root, &p->scan_spec) * rows + sift_agg_group_spill_cost(&p->scan_spec, groups, rows, &need);
}

/*
 * The scan of the members of the keys reads the granules of its keys: the plan keeps its price over every granule, which the node scales by the share the keys of its run route to (scan.c),
 * and the pairs the planner expects, by which the node scales the price of the join for the members its keys have. A table has no router: its price is the share it keeps. The first
 * partition pays for the groups the node returns
 */
static void
sift_agg_scope_scan_price(ScopePlan *p, double kept, RelOptInfo *input_rel, double groups, bool first, Path *path, const Path *fallback, List **prices)
{
	Cost		open,
				scan;

	RelOptInfo *rel = p->leaf == NULL ? p->fact : p->leaf;
	IndexOptInfo *ix = p->leaf_index;
	const double parts = ix == NULL ? 0 : sift_agg_index_parts(ix),
				opened = ix == NULL ? 0 : Max(p->spec.by_key ? parts : parts * kept, 1.0);
	const Cost part_cpu = SIFT_OPEN_PART_OPS * cpu_operator_cost;
	Cost		part_cost = ix == NULL ? 0 : sift_agg_parts_open_cost(0, rel, ix, opened) / opened + SIFT_SCOPE_PART_META_PAGES * random_page_cost * sift_agg_cold_share(ix->pages);
	const Cost join = sift_agg_scope_join_cost(input_rel->cheapest_total_path, p->fact->relid) + fallback->total_cost - input_rel->cheapest_total_path->total_cost;

	const bool	cached = p->summary_index != NULL && ix != NULL && p->ops != NULL && p->ops->cached_open != NULL &&
		p->ops->cached_open(ix->indexoid);

	if (ix != NULL)
		sift_agg_scan_price(p->root, rel, ix, 0, p->scan_spec.vqual, &open, &scan);
	else
	{
		sift_agg_table_spec_cost(p->root, rel, p->spec.relid, &p->scan_spec, groups, &open, &scan);
		open = SIFT_OPEN_OPS * cpu_operator_cost;
	}
	scan += cpu_operator_cost * rel->rows - open;
	open = p->leaf != NULL ? part_cpu : ix == NULL ? open :
		cached ? SIFT_CACHED_OPEN_OPS * cpu_operator_cost : (SIFT_OPEN_OPS - SIFT_OPEN_PART_OPS) * cpu_operator_cost;
	if (p->spec.key_array && IsA(p->key_expr, Param) && ((const Param *) p->key_expr)->paramkind == PARAM_EXEC)
		open += SIFT_OPEN_PART_OPS * cpu_operator_cost;
	const Cost	out = first ? cpu_tuple_cost * groups + fold_cost(p, input_rel->rows, groups) : 0,
				unit_open = open,
				unit_part_cost = part_cost;

	if (ix == NULL)
		scan *= kept;
	if (p->spec.by_key)
	{
		const double kmult = Max((double) sift_agg_const_array_len((const Node *) p->key_expr), 1.0);

		if (cached)
			open += (kmult - 1.0) * SIFT_OPEN_F2_PART_OPS * cpu_operator_cost;
		else
			open *= kmult;
		part_cost *= kmult;
	}
	path->startup_cost = open + opened * part_cost;
	path->total_cost = path->startup_cost + (ix == NULL ? scan : kept * scan) + out;
	const bool	parallel_safe = p->root->glob->parallelModeOK && p->fact->consider_parallel && p->scan_spec.ext == NULL &&
		sift_agg_spec_serial_why(p->root, &p->scan_spec) == NULL;
	int			par_workers = 0;

	if (parallel_safe && !p->spec.is_table && max_parallel_workers_per_gather > 0 && sift_parallel_scan && sift_agg_par_shareable(&p->scan_spec))
		par_workers = compute_parallel_worker(rel, Max(rel->pages, (BlockNumber) 1), -1, max_parallel_workers_per_gather);
	*prices = list_make5(makeString(psprintf("%.17g", unit_open)), makeString(psprintf("%.17g", scan)), makeString(psprintf("%.17g", out)),
						 makeString(psprintf("%.17g", IsA(input_rel->cheapest_total_path, NestPath) ? clamp_row_est(p->pairs->rows) : 0.0)), makeString(psprintf("%.17g", join)));
	*prices = lappend(lappend(*prices, makeString(psprintf("%.17g", parts))), makeString(psprintf("%.17g", unit_part_cost)));
	*prices = lappend(lappend(*prices, makeInteger(parallel_safe)), makeInteger(par_workers));
}

bool
sift_agg_scope_alike(const ScopePlan *a, const ScopePlan *b)
{
	ScopeSpec	x = a->spec,
				y = b->spec;
	bool		same;

	x.relid = y.relid = InvalidOid;
	x.summary_oid = y.summary_oid = InvalidOid;
	x.summary_gen = y.summary_gen = 0;
	x.is_table = y.is_table = false;
	x.ord = y.ord = x.excl_col = y.excl_col = x.member_col = y.member_col = 0;
	x.bin_band_meas = y.bin_band_meas = 0;
	x.agg = palloc(Max(x.naggs, 1) * sizeof(*x.agg));
	y.agg = palloc(Max(y.naggs, 1) * sizeof(*y.agg));
	for (int i = 0; i < x.naggs; i++)
	{
		x.agg[i] = a->spec.agg[i];
		x.agg[i].arg.attno = 0;
	}
	for (int i = 0; i < y.naggs; i++)
	{
		y.agg[i] = b->spec.agg[i];
		y.agg[i].arg.attno = 0;
	}
	same = equal(sift_agg_scope_spec_pack(&x), sift_agg_scope_spec_pack(&y));
	pfree(x.agg);
	pfree(y.agg);
	if (!same || a->once != b->once || !bms_equal(a->f8_aggs, b->f8_aggs) || !equal(sift_agg_scope_exprs(a), sift_agg_scope_exprs(b)))
		return false;
	if (x.scan)
	{
		SiftAggSpec sa = a->scan_top, sb = b->scan_top;

		sa.relid = sb.relid = InvalidOid;
		sa.is_table = sb.is_table = false;
		return equal(a->fact_tlist, b->fact_tlist) && equal(sift_agg_spec_pack(&sa), sift_agg_spec_pack(&sb));
	}
	return equal(a->scan_tlist, b->scan_tlist);
}

typedef struct ScanKeyMask
{
	const Var  *kv;
	Const	   *dummy;
} ScanKeyMask;

static Node *
mask_scan_key_mutator(Node *n, ScanKeyMask *m)
{
	if (n == NULL)
		return NULL;
	if (IsA(n, Var) && ((const Var *) n)->varno == m->kv->varno && ((const Var *) n)->varattno == m->kv->varattno &&
		((const Var *) n)->varlevelsup == m->kv->varlevelsup)
		return copyObject((Node *) m->dummy);
	return expression_tree_mutator(n, mask_scan_key_mutator, m);
}

bool
sift_agg_scope_compile_scan_fact(ScopePlan *p, GroupPathExtraData *extra, RelOptInfo *out)
{
	AggPlan		fact = {.root = p->root,.rel = p->fact,.out = out,.relid = p->spec.relid,.index = p->index};
	bool		ok;
	List	   *saved_tlist = p->root->parse->targetList;
	PathTarget *saved_target = out->reltarget;
	PathTarget *saved_upper = p->root->upper_targets[UPPERREL_GROUP_AGG];
	Node	   *saved_having = extra->havingQual;

	if (agg_rinfos_may_raise(p->fact->baserestrictinfo))
		return false;
	if (p->spec.by_key && p->scan_key_var != NULL)
	{
		const Var  *kv = p->scan_key_var;
		ScanKeyMask m = {kv, makeConst(kv->vartype, kv->vartypmod, kv->varcollid, get_typlen(kv->vartype), (Datum) 0, false, true)};
		PathTarget *masked = copy_pathtarget(out->reltarget);

		p->root->parse->targetList = (List *) mask_scan_key_mutator((Node *) saved_tlist, &m);
		masked->exprs = (List *) mask_scan_key_mutator((Node *) saved_target->exprs, &m);
		out->reltarget = masked;
		if (saved_upper != NULL)
		{
			PathTarget *umasked = copy_pathtarget(saved_upper);

			umasked->exprs = (List *) mask_scan_key_mutator((Node *) saved_upper->exprs, &m);
			p->root->upper_targets[UPPERREL_GROUP_AGG] = umasked;
		}
		extra->havingQual = mask_scan_key_mutator(saved_having, &m);
		fact.out = out;
	}
	if (p->spec.is_table && p->leaf != NULL)
		fact.tab_att = sift_agg_table_attnos(p->root, p->leaf, p->fact);
	ok = sift_agg_compile_fact_source(&fact, extra, p->irel);
	p->root->parse->targetList = saved_tlist;
	out->reltarget = saved_target;
	p->root->upper_targets[UPPERREL_GROUP_AGG] = saved_upper;
	extra->havingQual = saved_having;
	if (!ok && !p->spec.by_key)
	{
		const Form_pg_attribute matt = TupleDescAttr(RelationGetDescr(p->irel), p->spec.member_col - 1);

		if (sift_agg_unnest_match_type(matt->atttypid))
		{
			fact = (AggPlan) {.root = p->root,.rel = p->fact,.out = out,.relid = p->spec.relid,.index = p->index};
			if (p->spec.is_table && p->leaf != NULL)
				fact.tab_att = sift_agg_table_attnos(p->root, p->leaf, p->fact);
			if (fact.index != NULL)
				sift_agg_plan_index(&fact, p->irel);
			else if (!sift_agg_plan_table(&fact, fact.relid))
				return false;
			ok = fact.ops != NULL && fact.ops->jsonb != NULL && fact.ops->jsonb->unnest_run != NULL &&
				sift_agg_unnest_exists_seed(&fact, extra) &&
				(fact.spec.ext == NULL || fact.spec.ext->test_inits == NIL) &&
				sift_agg_unnest_exists_compile(&fact, extra, sift_agg_group_exprs_of(p->root));
		}
	}
	if (!ok)
		return false;
	p->fact_tlist = fact.scan_tlist;
	if (p->spec.by_key && p->scan_key_var != NULL)
		sift_agg_tlist_add(&p->fact_tlist, (Expr *) copyObject(p->scan_key_var), NULL, false);
	p->scan_spec = p->scan_top = fact.spec;
	if (fact.tab_att != NULL)
	{
		bool is_table = true;

		if (!sift_agg_spec_renames(&fact.spec))
			return false;
		fact.spec.nparts = 1;
		fact.spec.part_is_table = &is_table;
		fact.spec.part_ncols = p->fact->max_attr;
		fact.spec.part_attno = (AttrNumber *) fact.tab_att;
		p->scan_spec = *sift_agg_spec_of_source(&fact.spec, 0);
		p->scan_spec.nparts = 0;
	}
	return true;
}

/* The expressions the node evaluates when it starts, in this order when they are there: the key, the lower bound, the upper bound; then the parameters of the batch quals of a members scan */
List *
sift_agg_scope_exprs(const ScopePlan *p)
{
	List	   *l = NIL;

	if (p->key_expr != NULL)
		l = lappend(l, p->key_expr);
	l = list_concat(l, p->lo_exprs);
	l = list_concat(l, p->hi_exprs);
	l = list_concat(l, p->dim_set_exprs);
	if (!p->spec.topk && !p->spec.scan)
	{
		l = list_concat(l, p->dim_null_exprs);
		l = list_concat(l, p->dim_flt_null_exprs);
		l = list_concat(l, p->lookup_null_exprs);
	}
	if (p->spec.topk && p->spec.limit == 0)
		l = lappend(l, p->root->parse->limitCount);
	if (p->spec.topk && p->spec.offset < 0)
		l = lappend(l, p->root->parse->limitOffset);
	if (p->spec.has_member_cover && p->member_cover_expr != NULL)
		l = lappend(l, p->member_cover_expr);
	if (p->spec.scan)
		sift_agg_spec_collect_params(&p->scan_spec, &l);
	return l;
}

void
sift_agg_scope_input_layout(const ScopeSpec *sp, int n_ps, int n_exprs, SiftScopeInputLayout *out)
{
	const int	periods = Max(sp->nperiods, 1);
	int			p = 0;
	int			e = 0;
	int			n_sets = 0;
	int			n_dim_nulls = 0;
	int			n_dim_flt_nulls = 0;
	int			n_lookup_nulls = 0;

	memset(out, 0, sizeof(*out));
	p++;
	out->ps_dim_joins = (SiftScopeSlice) {p, sp->ndim_joins};
	p += sp->ndim_joins;
	out->ps_key_rel = sp->key_rel ? p++ : -1;
	out->ps_member_rel = sp->has_member_rel ? p++ : -1;
	out->ps_lookups = (SiftScopeSlice) {p, sp->nlookups};
	p += sp->nlookups;
	if (n_ps >= 0)
		SIFT_INVARIANT(p == n_ps, "scope custom_ps count %d does not match layout %d", n_ps, p);

	out->expr_key = sp->key_given ? e++ : -1;
	out->expr_lo = (SiftScopeSlice) {e, periods * sp->nlo};
	e += out->expr_lo.n;
	out->expr_hi = (SiftScopeSlice) {e, periods * sp->nhi};
	e += out->expr_hi.n;
	for (int f = 0; f < sp->ndim_filters; f++)
		if (sp->dim_filters[f].op == SDFLT_IN_SET)
			n_sets++;
	out->expr_dim_sets = (SiftScopeSlice) {e, n_sets};
	e += n_sets;
	if (!sp->topk && !sp->scan)
	{
		for (int s = 0; s < sp->ngroup_dims; s++)
		{
			const int	jk = sp->dim_groups[s].join;

			if (jk >= 0 && sp->dim_joins[jk].left)
				n_dim_nulls++;
		}
		foreach_ptr(List, ref, sp->join_filter_refs)
		{
			const int	jk = linitial_int(ref);

			if (sp->dim_joins[jk].left && sp->dim_joins[jk].nfilters > 0)
				n_dim_flt_nulls++;
		}
		for (int s = 0; s < sp->nlookup_groups; s++)
		{
			const ScopeLookupGroup *lg = &sp->lookup_groups[s];

			if (sp->lookups[lg->lookup].left)
				n_lookup_nulls += lg->has_map_key ? sp->nmap_active : 1;
		}
	}
	out->expr_dim_nulls = (SiftScopeSlice) {e, n_dim_nulls};
	e += n_dim_nulls;
	out->expr_dim_flt_nulls = (SiftScopeSlice) {e, n_dim_flt_nulls};
	e += n_dim_flt_nulls;
	out->expr_lookup_nulls = (SiftScopeSlice) {e, n_lookup_nulls};
	e += n_lookup_nulls;
	out->expr_limit = sp->topk && sp->limit == 0 ? e++ : -1;
	out->expr_offset = sp->topk && sp->offset < 0 ? e++ : -1;
	out->expr_member_cover = sp->has_member_cover ? e++ : -1;
	if (sp->scan)
	{
		const int	tail = n_exprs >= 0 ? n_exprs - e : 0;

		SIFT_INVARIANT(tail >= 0, "scope scan custom_exprs count %d is smaller than layout prefix %d", n_exprs, e);
		out->expr_scan_params = (SiftScopeSlice) {e, tail};
		out->n_exprs = e + tail;
	}
	else
	{
		out->expr_scan_params = (SiftScopeSlice) {e, 0};
		out->n_exprs = e;
		if (n_exprs >= 0)
			SIFT_INVARIANT(e == n_exprs, "scope custom_exprs count %d does not match layout %d", n_exprs, e);
	}
}

/*
 * A read of the summary reads two pages of the relation: a random read of the share a scan of it finds cold, the work of a page in the buffers for the rest (agg/cost/model.h), and the
 * exclusion overlay of each part when the soft-delete leaf is excluded; a ring of the newest rows takes its excluded rows from the summary alone
 */
void
sift_agg_scope_read_price(const ScopePlan *p, Path *path)
{
	const IndexOptInfo *src = p->summary_index != NULL ? p->summary_index : p->index;
	const double cold = sift_agg_cold_share(src != NULL ? src->pages : p->leaf != NULL ? p->leaf->pages : p->fact->pages);
	const double parts = p->spec.excl_col != 0 && !p->spec.topk && src != NULL ? sift_agg_index_parts(src) : 0;
	const Cost	page = random_page_cost * cold + SIFT_SCOPE_PAGE_OPS * cpu_operator_cost * (1.0 - cold);
	const double sum_pages = Max((double) (src != NULL ? src->pages : p->leaf != NULL ? p->leaf->pages : 1), 1.0);
	const SiftCardStatsView *view = src != NULL && src != p->summary_index && !src->hypothetical ? sift_agg_rel_card_view(src->indexoid, false) : NULL;
	const double nkeys = !p->spec.by_key && !p->spec.key_array ? 1.0 :
		p->spec.key_array ?
		(sift_agg_const_array_len((const Node *) p->key_expr) > 0 ? (double) sift_agg_const_array_len((const Node *) p->key_expr) : 10.0) :
		(view != NULL && view->n_scope > 0 ? (double) view->n_scope : (p->pairs != NULL ? Max(p->pairs->rows, 1.0) : 1.0));
	const double read_pages = Min(sum_pages, Max(2.0, ceil(nkeys / 32.0)) * Max(p->spec.nperiods, 1));

	path->startup_cost = parts * (cpu_tuple_cost + page);
	path->total_cost = path->startup_cost + read_pages * page;
	if (!sift_agg_force && p->summary_index != NULL && p->spec.key_given)
	{
		bool		published = true;
		int			dirty_members = 0;
		double		dirty_lookup_pages = 0.0;

		if (sift_agg_scope_key_state(p, &published, &dirty_members, &dirty_lookup_pages))
		{
			if ((!published && dirty_members == 0) || dirty_members < 0)
				path->total_cost += Max(Max((double) p->fact->pages, sum_pages), 256.0) * random_page_cost;
			else if (dirty_members > 0)
			{
				const AttrNumber matt = p->index != NULL ? sift_agg_scope_fact_attno(p, p->layout.member_col) : p->layout.member_col;
				double		member_ndv = 200.0;

				if (matt > 0)
				{
					const Oid	fact_oid = planner_rt_fetch(p->fact->relid, p->root)->relid;
					Var			mvar = {.xpr = {.type = T_Var},.varno = p->fact->relid,.varattno = matt,.vartype = get_atttype(fact_oid, matt),.vartypmod = -1};

					member_ndv = clamp_row_est(estimate_num_groups(p->root, list_make1(&mvar), p->fact->rows, NULL, NULL));
				}
				{
					const double share = Min((double) dirty_members / Max(member_ndv, 1.0), 1.0);
					const double repair_pages = Max((double) dirty_members * page,
													share * Max((double) p->fact->pages, sum_pages) * random_page_cost) +
						dirty_lookup_pages * random_page_cost;

					path->total_cost += repair_pages * (p->spec.topk ? 2.0 : 1.0);
				}
			}
		}
	}
}

double
sift_agg_scope_candidate_cost(const ScopePlan *p)
{
	Path		price = {0};
	const IndexOptInfo *src = p->summary_index != NULL ? p->summary_index : p->index;
	const double pages = (double) (src != NULL ? src->pages : p->leaf != NULL ? p->leaf->pages : p->fact->pages);
	double		tie = pages * 1e-6;

	sift_agg_scope_read_price(p, &price);
	if (p->spec.has_member_rel && !p->spec.has_member_subset && p->spec.key_given && !p->spec.key_array &&
		p->key_expr != NULL && IsA(p->key_expr, Const) && !((const Const *) p->key_expr)->constisnull &&
		p->scope->key_rows != NULL)
	{
		const Const *kc = (const Const *) p->key_expr;
		int64		stack[4],
				   *keys = NULL;
		const int	nkeys = sift_agg_route_keys(kc->consttype, kc->constvalue, stack, lengthof(stack), &keys);
		uint64		rows = 0;

		if (nkeys == 1 && p->scope->key_rows(p->spec.relid, p->spec.summary_oid, p->spec.ord, keys, 1, &rows))
			tie += log1p((double) rows);
		if (keys != NULL && keys != stack)
			pfree(keys);
	}
	return price.total_cost + tie;
}

/* What the node pays once, however many partitions it reads: a record for each of the rows it leaves (a cube of a key or a month, a row of a ring), the dimensions it joins and the keys it reads */
void
sift_agg_scope_out_price(const ScopePlan *p, double rows, Path *path)
{
	path->total_cost += cpu_tuple_cost * rows;
	for (int k = 0; !p->spec.topk && k < p->ndim_rels; k++)
	{
		path->startup_cost += p->dim_rels[k].rel->cheapest_total_path->total_cost;
		path->total_cost += p->dim_rels[k].rel->cheapest_total_path->total_cost;
	}
	if (p->nlookup_rels > 0 && !p->spec.topk)
	{
		const Cost	lc = sift_agg_scope_lookup_cost(p, rows);

		path->startup_cost += lc;
		path->total_cost += lc;
	}
	if (p->key_path != NULL)
	{
		path->startup_cost += p->key_path->total_cost;
		path->total_cost += p->key_path->total_cost;
	}
	if (p->member_cover_path != NULL)
	{
		path->startup_cost += p->member_cover_path->total_cost;
		path->total_cost += p->member_cover_path->total_cost;
	}
	else if (p->spec.has_cover_probe)
	{
		const double nmembers = p->pairs != NULL ? clamp_row_est(p->pairs->rows) : 10.0;
		const Cost	probe_cost = nmembers * (0.5 * seq_page_cost + 3.0 * (cpu_index_tuple_cost + cpu_operator_cost));

		path->startup_cost += probe_cost;
		path->total_cost += probe_cost;
	}
}

/* The keys of an array the statement names: the elements of a constant, PostgreSQL's ten of a parameter */
static double
array_keys(const ScopePlan *p)
{
	const uint32 n = sift_agg_const_array_len((const Node *) p->key_expr);

	return n > 0 ? n : 10.0;
}

/*
 * The groups of the summary: the keys of the pairs, or of the statement, times the groups of the time buckets over the facts the quals keep and the values of the dimension, which
 * the summary keeps no more of than SIFT_SCOPE_DIM_VALUES (an estimate of an expression of a document counts the documents)
 */
static double
sift_agg_scope_summary_groups(const ScopePlan *p)
{
	double		keys = p->spec.by_key && p->spec.key_array ? array_keys(p) : 1.0,
				dim = 1.0;
	List	   *others = NIL;

	foreach_node(SortGroupClause, group, p->root->processed_groupClause)
	{
		Node	   *expr = get_sortgroupclause_expr(group, p->root->parse->targetList);
		bool		is_dim = false;

		if (sift_agg_scope_key_var(p, expr))
		{
			keys = p->spec.by_key && !p->spec.key_given ? estimate_num_groups(p->root, list_make1(expr), p->pairs->rows, NULL, NULL) : keys;
			continue;
		}
		for (int i = 0; i < p->spec.ngroup_key_dims; i++)
			if (equal(expr, p->spec.dim_groups[i].expr))
			{
				/* Rollup cells hold at most SIFT_SCOPE_ROLLUP_TUPLES (4096) groups. */
				dim = Min(dim * sift_agg_card_group_estimate(p->root, p->fact, p->index, list_make1(expr), p->fact->rows), 4096.0);
				is_dim = true;
				break;
			}
		if (!is_dim && p->nlookup_rels > 0)
			is_dim = sift_agg_scope_lookup_group_rows(p, expr, &dim);
		if (!is_dim)
			others = lappend(others, expr);
	}
	if (others != NIL && (p->spec.by_month || p->spec.ngroup_key_dims > 0 || p->spec.nkey_rel_key_groups > 0))
	{
		if (p->spec.nkey_rel_key_groups > 0 && !p->spec.by_month)
			keys *= estimate_num_groups(p->root, others, p->pairs->rows, NULL, NULL);
		else
			keys *= sift_agg_card_group_estimate(p->root, p->fact, p->index, others, p->fact->rows);
	}
	return clamp_row_est(keys * dim * Max(p->spec.nperiods, 1));
}

/* What the first limit rows of p cost (-1: all of them) */
static Cost
limit_cost(const Path *p, double limit)
{
	return limit < 0 ? p->total_cost : p->startup_cost + (p->total_cost - p->startup_cost) * Min(limit / Max(p->rows, 1.0), 1.0);
}

/* add_path frees a path it rejects or drops from the list, and a path out of the list is no one's to free */
Path *
sift_agg_scope_take_child(RelOptInfo *out, double limit)
{
	Path	   *best = NULL;

	foreach_ptr(Path, p, out->pathlist)
		if (!(IsA(p, CustomPath) && ((CustomPath *) p)->methods == &sift_agg_scope_path_methods) && (best == NULL || limit_cost(p, limit) < limit_cost(best, limit)))
			best = p;
	if (best != NULL)
		out->pathlist = list_delete_ptr(out->pathlist, best);
	return best;
}

/* The share of the facts the scan of the members of the key reads: the share of the facts the join keeps when the parts are sorted by the member (a table's scan prunes by its members too),
 * else the router's kept granule share of an index, and every granule of a table, which has no router */
static double
scan_kept(const ScopePlan *p, const RelOptInfo *input_rel)
{
	const SiftOrderOps *order = p->ops->order;
	const bool	is_table = p->index == NULL;
	const AttrNumber member = is_table ? p->layout.member_col : sift_agg_scope_fact_attno(p, p->layout.member_col);
	const double join_share = Min(input_rel->rows / Max(p->fact->rows, 1.0), 1.0);

	if (order != NULL && order->lead_att(p->spec.relid, is_table) == member)
		return join_share;
	return sift_agg_scope_route_share_summary(p->ops, p->spec.relid, is_table, p->spec.summary_oid, p->spec.ord, p->key_expr, p->layout.member_col, join_share);
}

/* The steps that prune the partitions of a partitioned scope as it begins (agg/part_prune.c), packed as the last item of the private list of its plan; none for one relation */
static SiftAggSpec
scope_prune(List *parts)
{
	const ScopePlan *p = linitial(parts);
	SiftAggSpec spec = {.nparts = list_length(parts)};
	List	   *leaves = NIL;

	if (p->leaf == NULL)
		return spec;
	foreach_ptr(ScopePlan, part, parts)
		leaves = lappend(leaves, part->leaf);
	sift_agg_part_prune_plan(p->root, p->fact, leaves, &spec);
	return spec;
}

Bitmapset *
sift_agg_scope_parts_kept(const CustomScan *cs, PlanState *ps, int eflags)
{
	const List *priv = cs->custom_private;
	const int	n = priv != NIL ? list_length(linitial(priv)) : 0;
	Bitmapset  *kept;

	return n > 1 && sift_agg_part_prune_packed(llast(priv), n, ps, eflags, &kept) ? kept : bms_add_range(NULL, 0, n - 1);
}

static bool
pathkey_is_month_asc(const ScopePlan *p, const PathKey *pk)
{
	if (sift_pathkey_descending(pk) || pk->pk_nulls_first ||
		pk->pk_opfamily != sift_default_btree_opfamily(p->spec.month_type))
		return false;
	foreach_node(EquivalenceMember, em, pk->pk_eclass->ec_members)
		if (equal(sift_strip_relabel((Node *) em->em_expr), sift_strip_relabel((Node *) p->month_expr)))
			return true;
	return false;
}

/* add_path can free a dominated path's top node, while its subpaths stay in the planner context. */
static Path *
scope_sift_fallback(const RelOptInfo *out, const CustomPath *scope_cp, Cost max_cost)
{
	Path	   *best = NULL;

	foreach_ptr(Path, cand, out->pathlist)
	{
		if (cand->param_info != NULL || cand->pathtarget != out->reltarget || cand->total_cost >= max_cost ||
			(IsA(cand, CustomPath) && ((const CustomPath *) cand)->methods == &sift_agg_scope_path_methods) ||
			(!IsA(cand, CustomPath) && !IsA(cand, GatherPath)) || !sift_agg_join_has_custom_path(cand))
			continue;
		if (scope_cp->path.pathkeys != NIL && !pathkeys_contained_in(scope_cp->path.pathkeys, cand->pathkeys))
		{
			bool		has_key = false;

			foreach_node(EquivalenceMember, em, linitial_node(PathKey, scope_cp->path.pathkeys)->pk_eclass->ec_members)
				if (list_member(out->reltarget->exprs, em->em_expr))
				{
					has_key = true;
					break;
				}
			if (!has_key)
				continue;
		}
		if (best == NULL || cand->total_cost < best->total_cost)
			best = cand;
	}
	if (best == NULL)
		return NULL;
	const Size	sz = IsA(best, CustomPath) ? sizeof(CustomPath) : sizeof(GatherPath);
	Path	   *copy = palloc(sz);

	return memcpy(copy, best, sz);
}

static const RelOptInfo *detached_skip_preagg_out;

void
sift_agg_scope_restore_skip_preagg(const RelOptInfo *prev_skip_out)
{
	detached_skip_preagg_out = prev_skip_out;
}

bool
sift_agg_scope_out_has_summary_path(const RelOptInfo *out)
{
	const Cost	normal = out != NULL ? sift_agg_normal_cost(out, -1) : -1.0;

	if (out == NULL)
		return false;
	if (out == detached_skip_preagg_out)
		return true;
	foreach_ptr(Path, path, out->pathlist)
	{
		const CustomPath *cp;
		const ScopeSpec *sp;

		if (!IsA(path, CustomPath) || ((const CustomPath *) path)->methods != &sift_agg_scope_path_methods ||
			(normal >= 0 && path->total_cost >= normal))
			continue;
		cp = (const CustomPath *) path;
		if (cp->custom_private == NIL || linitial(cp->custom_private) == NIL)
			continue;
		sp = sift_agg_scope_spec_unpack(linitial(linitial(cp->custom_private)));
		if (!sp->scan)
			return true;
	}
	return false;
}

static bool
scope_expr_has_param(Node *node, void *ctx)
{
	if (node == NULL)
		return false;
	if (IsA(node, Param))
		return true;
	return expression_tree_walker(node, scope_expr_has_param, ctx);
}

List *
sift_agg_scope_detach_summary_paths(RelOptInfo *out, const RelOptInfo **prev_skip_out)
{
	const Cost	normal = out != NULL ? sift_agg_normal_cost(out, -1) : -1.0;
	List	   *detached = NIL;
	bool		skip_preagg = false;

	*prev_skip_out = detached_skip_preagg_out;
	foreach_ptr(Path, path, out->pathlist)
	{
		CustomPath *cp;
		const ScopeSpec *sp;

		if (!IsA(path, CustomPath) || ((const CustomPath *) path)->methods != &sift_agg_scope_path_methods)
			continue;
		cp = (CustomPath *) path;
		if (cp->custom_private == NIL || linitial(cp->custom_private) == NIL)
			continue;
		sp = sift_agg_scope_spec_unpack(linitial(linitial(cp->custom_private)));
		if (!sp->scan)
		{
			if (!sp->has_member_subset && sift_agg_scope_keys_bound(sp) &&
				!scope_expr_has_param((Node *) lfourth(cp->custom_private), NULL) &&
				(normal < 0 || path->total_cost < normal))
				skip_preagg = true;
			out->pathlist = foreach_delete_current(out->pathlist, path);
			detached = lappend(detached, cp);
		}
	}
	detached_skip_preagg_out = skip_preagg ? out : NULL;
	return detached;
}

void
sift_agg_scope_reattach_summary_paths(PlannerInfo *root, RelOptInfo *out, List *detached, const RelOptInfo *prev_skip_out)
{
	const bool	nan_float_sum = detached != NIL && sift_agg_scope_out_float_sum_has_nan(root, out);

	detached_skip_preagg_out = prev_skip_out;
	foreach_ptr(CustomPath, cp, detached)
	{
		Path	   *old_fb = cp->custom_paths != NIL ? linitial(cp->custom_paths) : NULL;
		/* Distinct-NaN float SUM/AVG bailouts must keep the heap-order join fallback rather than a key-ordered Sift Aggregate. */
		Path	   *alt = (old_fb != NULL && !nan_float_sum) ? scope_sift_fallback(out, cp, old_fb->total_cost) : NULL;

		if (alt != NULL)
		{
			List	   *new_scopes = NIL;

			if (cp->path.pathkeys != NIL && !pathkeys_contained_in(cp->path.pathkeys, alt->pathkeys))
				alt = (Path *) create_sort_path(root, out, alt, cp->path.pathkeys, -1.0);
			linitial(cp->custom_paths) = alt;
			cp->path.parallel_safe &= alt->parallel_safe && alt->param_info == NULL;
			foreach_ptr(List, packed, (List *) linitial(cp->custom_private))
			{
				ScopeSpec  *sp = sift_agg_scope_spec_unpack(packed);

				sp->fallback_final = true;
				new_scopes = lappend(new_scopes, sift_agg_scope_spec_pack(sp));
			}
			linitial(cp->custom_private) = new_scopes;
		}
		add_path(out, &cp->path);
	}
}

void
sift_agg_scope_add_path(List *parts, RelOptInfo *input_rel, RelOptInfo *out, GroupPathExtraData *extra)
{
	ScopePlan  *p = linitial(parts);
	List	   *scopes = NIL,
			   *scans = NIL,
			   *prices = NIL;
	SiftAggSpec prune;
	double		share;
	List	   *gexprs = p->spec.scan && p->scan_spec.nkeys > 0 ? sift_agg_group_exprs_of(p->root) : NIL;
	const double groups = p->spec.scan ? (gexprs == NIL ? 1.0 : clamp_row_est(estimate_num_groups(p->root, gexprs, input_rel->rows, NULL, NULL))) :
		sift_agg_scope_summary_groups(p);
	CustomPath *cp = (CustomPath *) sift_agg_make_path(out, &sift_agg_scope_path_methods, 0, 0,
		groups * (extra->havingQual == NULL ? 1.0 : sift_agg_quals_sel(p->root, (List *) extra->havingQual, 0)), NIL, NIL, NIL);

	{
		Path	   *fb = sift_agg_postgres_path(p->root, input_rel, out, make_pathtarget_from_tlist(p->spec.scan ? p->fact_tlist : p->scan_tlist), (List *) extra->havingQual, groups);

		if (!p->spec.scan && !p->spec.has_dim_usage && p->spec.nperiods == 0 && p->spec.by_month && !p->spec.by_key &&
			p->spec.nkey_rel_groups == 0 && p->spec.nlookups == 0 && sift_agg_scope_keys_bound(&p->spec) && !sift_agg_scope_keys_listed(&p->spec) &&
			list_length(p->root->group_pathkeys) == 1 &&
			pathkey_is_month_asc(p, linitial_node(PathKey, p->root->group_pathkeys)))
		{
			cp->path.pathkeys = p->root->group_pathkeys;
			if (!pathkeys_contained_in(cp->path.pathkeys, fb->pathkeys))
				fb = (Path *) create_sort_path(p->root, out, fb, cp->path.pathkeys, -1.0);
		}
		cp->custom_paths = list_make1(fb);
	}
	if (p->ndim_rels > 0)
		cp->custom_paths = list_concat(cp->custom_paths, sift_agg_scope_dim_join_paths(p));
	if (p->key_path != NULL)
		cp->custom_paths = lappend(cp->custom_paths, p->key_path);
	if (p->member_cover_path != NULL)
		cp->custom_paths = lappend(cp->custom_paths, p->member_cover_path);
	if (p->nlookup_rels > 0)
		cp->custom_paths = list_concat(cp->custom_paths, sift_agg_scope_lookup_paths(p));
	prune = scope_prune(parts);
	foreach_ptr(ScopePlan, part, parts)
	{
		Path		price = {0};
		List	   *scan_prices = NIL;

		part->spec.once = part->once;
		scopes = lappend(scopes, sift_agg_scope_spec_pack(&part->spec));
		if (p->spec.scan)
		{
			sift_agg_scope_scan_price(part, scan_kept(part, input_rel), input_rel, groups, part == p, &price, linitial(cp->custom_paths), &scan_prices);
			scans = lappend(scans, sift_agg_spec_pack(&part->scan_spec));
			prices = lappend(prices, scan_prices);
		}
		else
			sift_agg_scope_read_price(part, &price);
		cp->path.startup_cost += price.startup_cost;
		cp->path.total_cost += price.total_cost;
	}
	share = sift_agg_part_prune_start_share(p->root, &prune, list_length(parts));
	cp->path.startup_cost *= share;
	cp->path.total_cost *= share;
	if (!p->spec.scan)
		sift_agg_scope_out_price(p, groups, &cp->path);
	cp->custom_private = list_make4(scopes, p->spec.scan ? p->fact_tlist : p->scan_tlist, extra->havingQual, sift_agg_scope_exprs(p));
	if (p->spec.scan)
		cp->custom_private = lappend(lappend(cp->custom_private, scans), prices);
	cp->custom_private = lappend(cp->custom_private, sift_agg_part_prune_pack(&prune));
	{
		List	   *sexprs = sift_agg_scope_exprs(p);
		bool		psafe = p->root->glob->parallelModeOK && p->fact->consider_parallel &&
			is_parallel_safe(p->root, (Node *) cp->path.pathtarget->exprs) &&
			is_parallel_safe(p->root, (Node *) extra->havingQual) &&
			is_parallel_safe(p->root, (Node *) sexprs) &&
			!agg_node_has_exec_param((Node *) list_make3(cp->path.pathtarget->exprs, extra->havingQual, sexprs));

		if (p->spec.scan)
			psafe &= p->scan_spec.ext == NULL && sift_agg_spec_serial_why(p->root, &p->scan_spec) == NULL;
		foreach_ptr(Path, child, cp->custom_paths)
			psafe &= child->parallel_safe && child->param_info == NULL;
		cp->path.parallel_safe = psafe;
	}
	sift_agg_force_price(&cp->path);
	if (OidIsValid(p->spec.summary_oid))
	{
		SiftRefusalCandidate cand = {.indexoid = p->spec.summary_oid, .amoid = sift_catalog()->scope_am, .cube_ordinal = -1, .coverage = -1.0, .linked_ratio = -1.0};

		sift_agg_arm_candidate_priced("sift_scope", &cand, cp->path.total_cost, sift_agg_normal_cost(out, -1));
	}
	sift_agg_arm_priced("scope", cp->path.total_cost, sift_agg_normal_cost(out, -1));
	add_path(out, &cp->path);
}

static Plan *
scope_plan_path(PlannerInfo *root, RelOptInfo *rel, CustomPath *best, List *tlist, List *clauses, List *custom_plans)
{
	CustomScan *cs = makeNode(CustomScan);
	List	   *scopes = linitial(best->custom_private);
	const ScopeSpec *spec = sift_agg_scope_spec_unpack(linitial(scopes));

	cs->scan.plan.targetlist = spec->scan ? sift_vn_rewrite_tlist(tlist) : tlist;
	cs->scan.scanrelid = 0;
	cs->flags = best->flags;
	cs->scan.plan.parallel_safe = best->path.parallel_safe;
	cs->custom_plans = custom_plans;
	cs->custom_private = list_concat(list_make1(linitial(best->custom_private)), list_copy_tail(best->custom_private, 4));
	cs->custom_scan_tlist = lsecond(best->custom_private);
	cs->scan.plan.qual = (List *) (spec->scan ? sift_vn_rewrite_aggs((Node *) lthird(best->custom_private)) : lthird(best->custom_private));
	cs->custom_exprs = lfourth(best->custom_private);
	{
		SiftScopeInputLayout in_layout;

		sift_agg_scope_input_layout(spec, list_length(cs->custom_plans), list_length(cs->custom_exprs), &in_layout);
	}
	cs->methods = spec->scan ? &sift_agg_scope_scan_methods : sift_store_ops_require(spec->relid, spec->is_table)->scope->exec;
	foreach_ptr(List, scope, scopes)
	{
		const List *ints = linitial(scope);
		const Oid	fetch_idx = (Oid) list_nth_int(ints, 32);
		const Oid	summary = (Oid) list_nth_int(ints, 34);

		root->glob->relationOids = lappend_oid(root->glob->relationOids, (Oid) linitial_int(ints));
		if (OidIsValid(summary))
			root->glob->relationOids = lappend_oid(root->glob->relationOids, summary);
		if (OidIsValid(fetch_idx))
			root->glob->relationOids = lappend_oid(root->glob->relationOids, fetch_idx);
	}
	for (int k = 0; k < spec->ntopk_dims; k++)
		if (OidIsValid(spec->topk_dims[k].pk_index))
			root->glob->relationOids = lappend_oid(lappend_oid(root->glob->relationOids, spec->topk_dims[k].pk_index),
												   IndexGetRelation(spec->topk_dims[k].pk_index, false));
	if (spec->has_cover_probe && OidIsValid(spec->cover_scope_ix))
		root->glob->relationOids = lappend_oid(root->glob->relationOids, spec->cover_scope_ix);
	return &cs->scan.plan;
}

const CustomPathMethods sift_agg_scope_path_methods = {"Sift Scope Summary", scope_plan_path, NULL};
