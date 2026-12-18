/*
 * agg/plan/hybrid.c - what a scan that brings its own rows asks of the planner of Sift Aggregate: the aggregate compiled without its quals (agg/hybrid/plan.c), sift.score(ctid) as the argument of an
 * aggregate, and the text query of the statement (body @@> 'q') read from the quals for the intake of its hits as bridges (agg/text.c).
 */
#include "postgres.h"

#include "access/genam.h"
#include "catalog/pg_type_d.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"
#include "parser/parsetree.h"

#include "agg/expr/num.h"
#include "agg/plan/int.h"
#include "agg/source_rel.h"
#include "agg/unnest/jsonb.h"
#include "bm25/planner/planner.h"
#include "core/limits.h"
#include "core/sift.h"

bool
sift_agg_score_col(AggPlan *p, const Expr *e, SiftAggCol *out)
{
	bool		is_max;

	if (!p->score_ok || e == NULL || !sift_is_score_expr((Node *) e, p->rel->relid, &is_max) || is_max)
		return false;
	*out = (SiftAggCol) {.attno = SIFT_AGG_SCORE_ATTNO,.typid = FLOAT4OID};
	return true;
}

static bool
other_score_walker(Node *n, Index *relid)
{
	const SiftCatalog *cat = sift_catalog();

	if (n == NULL)
		return false;
	if (IsA(n, FuncExpr) && (((FuncExpr *) n)->funcid == cat->score_func || ((FuncExpr *) n)->funcid == cat->max_score_func))
		return !sift_is_score_expr(n, *relid, NULL);
	return expression_tree_walker(n, other_score_walker, relid);
}

bool
sift_agg_reads_other_score(PlannerInfo *root, Index relid)
{
	return other_score_walker((Node *) list_make2(root->processed_tlist, root->parse->havingQual), &relid);
}

static bool
compile_once(AggPlan *p, IndexOptInfo *ix, Relation irel, const SiftStoreSchema *table, void *extra, List *group_exprs)
{
	if (table != NULL)
	{
		p->relid = planner_rt_fetch(p->rel->relid, p->root)->relid;
		p->ops = sift_store_ops_for_oid(p->relid, true);
		p->is_table = true;
		p->sch = *table;
	}
	else
	{
		p->relid = ix->indexoid;
		p->index = ix;
		sift_agg_plan_index(p, irel);
	}
	return p->ops != NULL && sift_agg_compile_head(p, (GroupPathExtraData *) extra, group_exprs);
}

/* a member read that may raise for a row its leaves cannot hold (a cast of its text, the length of a value that is no array): all but the `->>` text of a member */
static bool
members_raise(const List *jmembers)
{
	bool		raise = false;

	foreach_ptr(List, m, jmembers)
		raise |= intVal(lthird(m)) != TEXTOID;
	return raise;
}

/* a member the plan reads is one of a map, which the format reads from the document for the rows its leaves cannot hold; the cast of a top-level path of a format that casts the value of such a row
 * as the statement does (SiftJsonbOps.path_casts) is none */
static bool
reads_map_members(const AggPlan *p)
{
	const SiftAggRel rel = sift_agg_plan_rel(p);
	bool		map = false;

	foreach_ptr(List, m, p->spec.jmembers)
	{
		const SiftColDef *d = &sift_agg_rel_leaves(&rel)->cols[intVal(lsecond(m))];
		const Oid	typid = (Oid) intVal(lthird(m));

		map |= !p->ops->jsonb->path_casts || (d->parent >= 0 && !(typid == INT2OID || typid == INT4OID || typid == INT8OID));
	}
	return map;
}

static bool
sift_agg_members_again(const AggPlan *p, bool ok)
{
	return p->members && (reads_map_members(p) || (!ok && p->ops->jsonb->int_casts)) && !p->ops->jsonb->exact_values &&
		(!ok || (members_raise(p->spec.jmembers) && (p->spec.vqual != NIL || p->spec.nfilters > 0 || p->spec.ext != NULL || p->text != NULL)));
}

static void
add_par_as_written(const AggPlan *p, const SiftAggRelSource *s, Relation rel, GroupPathExtraData *extra, List *group_exprs, List *having)
{
	AggPlan		pp = {.root = p->root,.rel = p->rel,.out = p->out,.batch_ok = true,.members = p->members,.numeric_paths = true,.no_null_rewrite = true,.par_only = true};

	if (max_parallel_workers_per_gather <= 0 || sift_agg_outputs_as_written(p, (const Node *) having) ||
		!equal(sift_vn_rewrite_target_opts(p->out->reltarget, false), p->out->reltarget->exprs))
		return;
	if (!sift_agg_plan_bind(&pp, s, rel))
		return;
	pp.check_path_avg = p->check_path_avg;
	if (sift_agg_compile_on(&pp, extra, group_exprs))
		sift_agg_add_group_path(&pp, p->out, group_exprs, having);
}

/* the members of a map are read from the leaves of the index; a format that reads the rows its leaves cannot hold from the document compiles a plan that drops rows after the source without them */
void
sift_agg_source_group_path(PlannerInfo *root, RelOptInfo *input_rel, RelOptInfo *output_rel, const SiftAggRelSource *s, GroupPathExtraData *extra, List *group_exprs)
{
	Relation	rel = sift_agg_source_open(s->reloid, s->is_table, AccessShareLock, NULL);

	for (int attempt = 0; attempt < 2; attempt++)
	{
		const bool	members = (attempt == 0);
		AggPlan		p = {.root = root,.rel = input_rel,.out = output_rel,.batch_ok = true,.members = members,.numeric_paths = true};
		bool		ok;

		if (!sift_agg_plan_bind(&p, s, rel))
			break;
		p.check_path_avg = p.ops->zone != NULL && p.ops->jsonb != NULL && p.ops->jsonb->float8_paths_bounded != NULL;
		ok = sift_agg_compile_on(&p, extra, group_exprs);
		if (sift_agg_members_again(&p, ok))
			continue;
		if (ok)
		{
			List	   *having = extra != NULL ? (List *) extra->havingQual : NIL;

			sift_agg_add_group_path(&p, output_rel, group_exprs, having);
			add_par_as_written(&p, s, rel, extra, group_exprs, having);
		}
		break;
	}
	sift_agg_source_close(rel, s->is_table, NoLock);
}

bool
sift_agg_compile_aggregate(PlannerInfo *root, RelOptInfo *rel, RelOptInfo *out, IndexOptInfo *ix, Relation irel, const SiftStoreSchema *table, void *extra, SiftAggSpec *spec, List **scan_tlist,
						  List **group_exprs)
{
	AggPlan		p = {.root = root,.rel = rel,.out = out,.score_ok = true,.members = true,.no_null_rewrite = true};

	*group_exprs = sift_agg_group_exprs_of(root);
	if (!compile_once(&p, ix, irel, table, extra, *group_exprs))
		return false;
	if (sift_agg_members_again(&p, true))
	{
		p = (AggPlan) {.root = root,.rel = rel,.out = out,.score_ok = true,.no_null_rewrite = true};
		if (!compile_once(&p, ix, irel, table, extra, *group_exprs))
			return false;
	}
	*spec = p.spec;
	*scan_tlist = p.scan_tlist;
	return true;
}

/*
 * A text query of a base relation: its hits keep the rows (a partition of a partitioned table has its own text index, so no partition takes this). Each clause is an OR of
 * searches of one index and the clauses are ANDed, so the arms of the search are the product of their branches, an arm the AND of a branch of each
 */
bool
sift_agg_text_qual(AggPlan *p, RestrictInfo *ri)
{
	List	   *branches;
	List	   *arms = NIL;
	IndexOptInfo *ix;

	if (p->rel->reloptkind != RELOPT_BASEREL || (ix = sift_agg_text_match(p->rel, ri, &branches)) == NULL || (p->text != NULL && ix != p->text) ||
		Max(list_length(p->text_queries), 1) * list_length(branches) > sift_limit(agg_text_arms, SIFT_AGG_TEXT_MAX_ARMS))
		return false;
	foreach_node(List, arm, p->text != NULL ? p->text_queries : list_make1(NIL))
		foreach_ptr(Expr, q, branches)
			arms = lappend(arms, lappend(list_copy(arm), q));
	p->text = ix;
	p->text_queries = arms;
	p->text_quals = lappend(p->text_quals, ri);
	return true;
}

bool
sift_agg_compile_text(AggPlan *p)
{
	if (sift_agg_spec_reads_score(&p->spec) && (p->text == NULL || list_length(p->text_queries) != 1))
		return false;
	if (p->text == NULL)
		return true;
	if (p->xseed != NULL && p->xseed->unnest)
		return false;
	p->spec.text_indexoid = p->text->indexoid;
	p->spec.text_queries = p->text_queries;
	return true;
}
