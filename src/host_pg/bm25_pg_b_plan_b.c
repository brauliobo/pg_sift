/*
 * host_pg/bm25_pg_b_plan_b.c - Thin PG-only CustomPath/CustomScan/planner hook
 * leaf primitives for BM25 planner Rust orchestration.
 */
#include "host_pg/bm25_pg_b_int.h"
#include "catalog/namespace.h"
#include "catalog/pg_class_d.h"
#include "catalog/pg_type.h"
#include "miscadmin.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/appendinfo.h"
#include "optimizer/clauses.h"
#include "optimizer/cost.h"
#include "optimizer/optimizer.h"
#include "optimizer/pathnode.h"
#include "optimizer/paths.h"
#include "optimizer/planner.h"
#include "optimizer/prep.h"
#include "optimizer/restrictinfo.h"
#include "optimizer/tlist.h"
#include "parser/parsetree.h"
#include "utils/array.h"
#include "utils/builtins.h"
#include "utils/fmgroids.h"
#include "utils/guc.h"
#include "utils/lsyscache.h"
#include "utils/selfuncs.h"
#include "utils/spccache.h"
#include "agg/agg.h"
#include "agg/cost/card.h"
#include "agg/cost/model.h"
#include "agg/engine.h"
#include "agg/join/batch_agg.h"
#include "agg/join/join.h"
#include "agg/join/push.h"
#include "agg/live.h"
#include "agg/plan/adaptive_keys.h"
#include "agg/plan/rewrite.h"
#include "agg/plan/unnest.h"
#include "agg/refuse.h"
#include "agg/scope/scope.h"
#include "agg/settings.h"
#include "agg/win/window.h"
#include "bm25/am.h"
#include "bm25/estimate.h"
#include "bm25/planner/int.h"
#include "bm25/score_fallback.h"
#include "core/catalog.h"
#include "core/compat.h"
#include "core/dispatch.h"
#include "core/f1/store/store.h"
#include "core/limits.h"
#include "core/parbuild.h"
#include "core/quarantine/quarantine.h"
#include "core/visibility/visibility.h"
#include "table/dispatch.h"

extern Plan *bm25_plan_scan_cb(PlannerInfo *r, RelOptInfo *rel, CustomPath *b, List *tl, List *cl, List *cp);
extern Plan *bm25_plan_count_cb(PlannerInfo *r, RelOptInfo *rel, CustomPath *b, List *tl, List *cl, List *cp);

uint64		sift_planner_epoch = 0;
int			sift_filter_pushdown = SIFT_PUSHDOWN_ON;
static set_rel_pathlist_hook_type prev_pathlist_hook;
static set_join_pathlist_hook_type prev_join_hook;
static create_upper_paths_hook_type prev_upper_hook;
static planner_hook_type prev_planner_hook;

typedef struct JoinSources
{
	MemoryContextCallback gone;
	PlannerInfo *root;
	List	   *scored;
	Relids		op_rels;
	bool		aggregate;
} JoinSources;

static JoinSources *pg_b_js = NULL;

typedef struct RetScoresMut
{
	ModifyTable *mt;
	List	   *seen;
} RetScoresMut;

static void
join_sources_gone(void *arg)
{
	if (pg_b_js == arg)
		pg_b_js = NULL;
}

static bool
score_node_walker(Node *node, ScoreRefs *refs)
{
	if (node == NULL)
		return false;
	if (sift_is_score_expr(node, refs->relid, NULL))
	{
		refs->found = list_append_unique(refs->found, node);
		return false;
	}
	return expression_tree_walker(node, score_node_walker, refs);
}

static bool
query_reads_score_walker(Node *node, void *ctx)
{
	if (node == NULL)
		return false;
	if (IsA(node, Query))
		return query_tree_walker((Query *) node, query_reads_score_walker, ctx, 0);
	if (IsA(node, FuncExpr) && (((FuncExpr *) node)->funcid == sift_catalog()->score_func || ((FuncExpr *) node)->funcid == sift_catalog()->max_score_func))
		return true;
	return expression_tree_walker(node, query_reads_score_walker, ctx);
}

static bool
collect_scores_walker(Node *node, List **found)
{
	if (node == NULL)
		return false;
	if (IsA(node, FuncExpr) && (((FuncExpr *) node)->funcid == sift_catalog()->score_func || ((FuncExpr *) node)->funcid == sift_catalog()->max_score_func))
	{
		*found = list_append_unique(*found, node);
		return false;
	}
	return expression_tree_walker(node, collect_scores_walker, found);
}

static Node *
returning_mut_cb(Node *node, RetScoresMut *rs)
{
	if (node == NULL)
		return NULL;
	if (IsA(node, FuncExpr) && (((FuncExpr *) node)->funcid == sift_catalog()->score_func || ((FuncExpr *) node)->funcid == sift_catalog()->max_score_func))
	{
		int			nth = 0;
		bool		seen = false;

		foreach_ptr(Node, e, rs->seen)
		{
			if (equal(e, node))
			{
				seen = true;
				break;
			}
			nth++;
		}
		if (!seen)
			rs->seen = lappend(rs->seen, node);
		foreach_node(TargetEntry, te, rs->mt->plan.lefttree->targetlist)
		{
			Bm25PgCall	cc = {.p = {te->resname}};

			bm25_pg_b_call(98, &cc);
			if (te->resjunk && cc.i[0] == nth)
				return (Node *) makeVar(OUTER_VAR, te->resno, FLOAT4OID, -1, InvalidOid, 0);
		}
		return node;
	}
	return expression_tree_mutator(node, returning_mut_cb, rs);
}


void
bm25_pg_b_exec_plan_b(int32 op, Bm25PgCall *c)
{
	int			sub = (int) c->i[0];

	if (op == 22)
	{
		if (sub == 0)
		{
			Oid			fid = (Oid) c->u[0];
			List	   *args = (List *) c->p[0];
			const char *fn = get_func_name(fid);

			c->p[1] = NIL;
			if (fn != NULL && get_func_namespace(fid) == get_namespace_oid("sift", true) && strcmp(fn, "sections") == 0)
				c->p[1] = (list_length(args) == 1 && IsA(linitial(args), ArrayExpr)) ? ((ArrayExpr *) linitial(args))->elements : NIL;
			else if (fid == F_ARRAY_TO_STRING_ANYARRAY_TEXT_TEXT && IsA(linitial(args), ArrayExpr) && IsA(lsecond(args), Const) && IsA(lthird(args), Const))
			{
				Const	   *sep = (Const *) lsecond(args), *ns = (Const *) lthird(args);

				if (!sep->constisnull && !ns->constisnull && VARSIZE_ANY_EXHDR(DatumGetTextPP(sep->constvalue)) == 1 && *VARDATA_ANY(DatumGetTextPP(sep->constvalue)) == SIFT_FIELD_SEP && VARSIZE_ANY_EXHDR(DatumGetTextPP(ns->constvalue)) == 0)
					c->p[1] = ((ArrayExpr *) linitial(args))->elements;
			}
		}
		else if (sub == 1)
			c->b[0] = restriction_is_securely_promotable((RestrictInfo *) c->p[0], (RelOptInfo *) c->p[1]);
		else if (sub == 2)
			c->b[0] = sift_index_serves((Oid) c->u[0], (Oid) c->u[1]);
		else if (sub == 3)
			c->b[0] = contain_var_clause((Node *) c->p[0]) || contain_volatile_functions((Node *) c->p[0]);
		else if (sub == 4)
			c->p[1] = is_orclause(c->p[0]) ? ((BoolExpr *) c->p[0])->args : NIL;
		else if (sub == 5)
			c->u[0] = exprType((Node *) c->p[0]);
		else if (sub == 6)
		{
			List	   *qs = (List *) c->p[0];

			if (c->b[0])
			{
				Datum	   *ts = palloc(list_length(qs) * sizeof(Datum));
				int			n = 0;

				foreach_ptr(Const, k, qs)
					ts[n++] = k->constvalue;
				c->p[1] = makeConst(TEXTARRAYOID, -1, ((Const *) linitial(qs))->constcollid, -1, PointerGetDatum(construct_array(ts, n, TEXTOID, -1, false, TYPALIGN_INT)), false, false);
			}
			else
			{
				ArrayExpr  *ae = makeNode(ArrayExpr);

				*ae = (ArrayExpr) {.xpr = {.type = T_ArrayExpr}, .array_typeid = TEXTARRAYOID, .array_collid = exprCollation(linitial(qs)), .element_typeid = TEXTOID, .elements = qs, .location = -1};
				c->p[1] = ae;
			}
		}
		else if (sub == 7)
			c->b[0] = contain_leaked_vars((Node *) c->p[0]);
		else if (sub == 8)
		{
			ScoreRefs	refs = {(Index) c->u[0], (List *) c->p[1]};

			score_node_walker((Node *) c->p[0], &refs);
			c->p[1] = refs.found;
		}
		else if (sub == 9)
			c->b[0] = contain_var_clause((Node *) c->p[0]) || contain_volatile_functions((Node *) c->p[0]) || contain_subplans((Node *) c->p[0]);
		else if (sub == 10)
		{
			EquivalenceMemberIterator it;
			EquivalenceMember *em;
			List	   *m = NIL;

			setup_eclass_member_iterator(&it, ((PathKey *) c->p[0])->pk_eclass, ((RelOptInfo *) c->p[1])->relids);
			while ((em = eclass_member_iterator_next(&it)) != NULL)
				m = lappend(m, em);
			c->p[2] = m;
		}
		else if (sub == 11)
			c->p[3] = adjust_appendrel_attrs_multilevel((PlannerInfo *) c->p[0], (Node *) c->p[1], (RelOptInfo *) c->p[2], ((RelOptInfo *) c->p[2])->top_parent);
		else if (sub == 12)
			c->b[0] = sift_pathkey_descending((PathKey *) c->p[0]);
		else if (sub == 13)
		{
			Query	   *q = ((PlannerInfo *) c->p[0])->parse;

			*c = (Bm25PgCall) {.p = {c->p[0], q->limitCount, q->limitOffset}, .b = {q->limitCount != NULL && q->limitOption == LIMIT_OPTION_COUNT && !q->groupClause && !q->groupingSets && !q->distinctClause && !q->hasAggs && !q->hasWindowFuncs && !q->havingQual && !q->hasTargetSRFs}};
		}
		else if (sub == 14)
			c->p[2] = pull_varnos((PlannerInfo *) c->p[0], (Node *) c->p[1]);
		else if (sub == 15)
			c->b[0] = contain_volatile_functions((Node *) c->p[0]) || contain_subplans((Node *) c->p[0]);
		else if (sub == 16)
		{
			PathKey    *pk = (PathKey *) c->p[0];

			*c = (Bm25PgCall) {.u = {0, sift_pathkey_sortop(pk, (Oid) c->u[0]), pk->pk_opfamily, pk->pk_eclass->ec_collation}, .b = {pk->pk_nulls_first}};
		}
		else if (sub == 17)
		{
			PlannedStmt *s = (PlannedStmt *) c->p[0];

			s->paramExecTypes = lappend_oid(s->paramExecTypes, (Oid) c->u[0]);
			c->i[1] = list_length(s->paramExecTypes);
		}
		else if (sub == 18)
			c->i[1] = sift_limit(cscan_limit_hint, 1048576);
	}
	else if (op == 23)
	{
		if (sub == 0)
		{
			List	   *qs = (List *) c->p[0];
			SiftQuerySrc *srcs = palloc(list_length(qs) * sizeof(SiftQuerySrc));
			int			ns = 0;
			bool		ok = true;

			foreach_ptr(Node, arg, qs)
			{
				SiftQuerySrc *s = &srcs[ns++];

				arg = sift_strip_relabel(arg);
				if (!IsA(arg, Const) || ((Const *) arg)->constisnull)
				{
					ok = false;
					break;
				}
				if (OidIsValid(get_element_type(exprType(arg))))
				{
					ArrayType  *a = DatumGetArrayTypeP(((Const *) arg)->constvalue);
					Datum	   *el;
					bool	   *nl;
					int			n;

					deconstruct_array(a, ARR_ELEMTYPE(a), -1, false, TYPALIGN_INT, &el, &nl, &n);
					*s = (SiftQuerySrc) {.texts = palloc(n * sizeof(text *)), .any = true};
					for (int i = 0; i < n; i++)
						if (!nl[i])
							s->texts[s->ntexts++] = DatumGetTextPP(el[i]);
					if (s->ntexts == 0)
					{
						ok = false;
						break;
					}
				}
				else
				{
					*s = (SiftQuerySrc) {.texts = palloc(sizeof(text *)), .ntexts = 1};
					s->texts[0] = DatumGetTextPP(((Const *) arg)->constvalue);
				}
			}
			c->b[0] = ok;
			if (ok)
			{
				SiftEstimate est = {0};
				double		rc, sc;
				Relation	idx = index_open((Oid) c->u[0], AccessShareLock);

				sift_estimate_cached_src(idx, srcs, ns, &est);
				index_close(idx, AccessShareLock);
				get_tablespace_page_costs((Oid) c->u[1], &rc, &sc);
				*c = (Bm25PgCall) {.u = {0, 0, (uint64) (sc * 1e6), (uint64) (est.docs * 1e6)}, .f = {est.terms, est.range_terms, est.postings, rc}, .b = {true}};
			}
		}
		else if (sub == 1)
		{
			IndexOptInfo *ii = (IndexOptInfo *) c->p[2];
			Relation	idx = index_open(ii->indexoid, NoLock);
			Cost		st = 0, tot = 0;
			Selectivity sel = 0;
			double		cor = 0, pg = 0;
			bool		out = sift_quarantine_cost(idx, ii->pages, &st, &tot, &sel, &cor, &pg), other = false;

			if (!out && IndexRelationGetNumberOfKeyAttributes(idx) > 1)
			{
				SiftAnalyzerConfig have, dflt;

				sift_analyzer_config_from_index(idx, &have);
				sift_analyzer_config_set_synthetic(&have, have.prefix_len, "");
				sift_analyzer_config_default(&dflt);
				other = !sift_analyzer_config_agrees(&have, &dflt);
			}
			index_close(idx, NoLock);
			if (!out && !other)
			{
				GenericCosts gc = {0};

				genericcostestimate((PlannerInfo *) c->p[0], (IndexPath *) c->p[1], c->f[0], &gc);
				st = gc.indexStartupCost;
				tot = gc.indexTotalCost;
				sel = gc.indexSelectivity;
				pg = gc.numIndexPages;
			}
			*c = (Bm25PgCall) {.f = {st, tot, sel, cor}, .b = {out, other}};
			memcpy(&c->u[0], &pg, sizeof(double));
		}
		else if (sub == 2)
		{
			Relation	idx = index_open((Oid) c->u[0], AccessShareLock);
			uint64		nd = 0, dl = 0, sb = 0;
			bool		ok = sift_dir_corpus_stats(idx, &nd, &dl, &sb);

			index_close(idx, AccessShareLock);
			*c = (Bm25PgCall) {.u = {0, nd, dl, sb}, .b = {ok}};
		}
		else if (sub == 3)
		{
			PlannerInfo *rt = (PlannerInfo *) c->p[0];
			RelOptInfo *rel = (RelOptInfo *) c->p[1];
			IndexOptInfo *ii = (IndexOptInfo *) c->p[2];
			double		rc, sc, cl = Min(Max(c->f[0], rel->rows), Max(rel->tuples, 1)), fc = sift_agg_fetch_cost(sift_relid_is_sift_table(planner_rt_fetch(rel->relid, rt)->relid));

			get_tablespace_page_costs(rel->reltablespace, &rc, &sc);
			*c = (Bm25PgCall) {.u = {rel->pages}, .f = {rel->rows, rel->tuples, index_pages_fetched(cl, (BlockNumber) Min((double) rel->pages, Max(rt->total_table_pages + ii->pages, 1.0)), ii->pages, rt), rc}};
			memcpy(&c->u[1], &sc, sizeof(double));
			memcpy(&c->u[2], &fc, sizeof(double));
		}
		else if (sub == 4)
		{
			QualCost	q;
			RelOptInfo *rel = (RelOptInfo *) c->p[1];

			cost_qual_eval(&q, (List *) c->p[2], (PlannerInfo *) c->p[0]);
			*c = (Bm25PgCall) {.f = {q.per_tuple, rel->tuples, rel->rows, clauselist_selectivity((PlannerInfo *) c->p[0], (List *) c->p[2], rel->relid, JOIN_INNER, NULL)}};
		}
		else if (sub == 5)
		{
			c->b[0] = false;
			foreach_ptr(Node, q, (List *) c->p[0])
				if (OidIsValid(get_element_type(exprType(q))))
					c->b[0] = true;
		}
		else if (sub == 6)
			c->i[1] = sift_limit(any_list_rows, 100000);
		else if (sub == 7)
		{
			CustomPath *cp = makeNode(CustomPath);
			RelOptInfo *par = (RelOptInfo *) c->p[0];

			cp->path.pathtype = T_CustomScan;
			cp->path.parent = par;
			cp->path.pathtarget = par->reltarget;
			cp->flags = (uint32) c->u[0];
			cp->methods = c->b[0] ? &sift_count_path_methods : &sift_scan_path_methods;
			cp->custom_private = (List *) c->p[1];
			c->p[2] = cp;
		}
		else if (sub == 8)
			c->i[1] = compute_parallel_worker((RelOptInfo *) c->p[0], -1, ((IndexOptInfo *) c->p[1])->pages, max_parallel_workers_per_gather);
		else if (sub == 9)
			c->f[0] = sift_par_divisor((int) c->i[1]);
		else if (sub == 10)
			c->u[0] = planner_rt_fetch(((RelOptInfo *) c->p[1])->relid, (PlannerInfo *) c->p[0])->relid;
		else if (sub == 11 || sub == 17)
		{
			CustomPath *cp = (CustomPath *) c->p[0];

			if (sub == 11)
			{
				cp->path.pathkeys = (List *) c->p[1];
				cp->custom_paths = (List *) c->p[2];
			}
			else
				cp->custom_private = (List *) c->p[1];
			cp->path.rows = c->f[0];
			cp->path.startup_cost = c->f[1];
			cp->path.total_cost = c->f[2];
			cp->path.parallel_safe = c->b[0];
			cp->path.parallel_aware = c->b[1];
			cp->path.parallel_workers = (int) c->i[1];
		}
		else if (sub == 12)
		{
			if (c->b[0])
				add_partial_path((RelOptInfo *) c->p[0], (Path *) c->p[1]);
			else
				add_path((RelOptInfo *) c->p[0], (Path *) c->p[1]);
		}
		else if (sub == 13)
		{
			((CustomPath *) c->p[0])->custom_paths = list_make1(c->p[1]);
			((Const *) c->p[2])->constvalue = Float8GetDatum(c->f[0]);
			((Const *) c->p[3])->constvalue = Float8GetDatum(c->f[1]);
		}
		else if (sub == 14)
			c->f[0] = clamp_row_est(estimate_num_groups((PlannerInfo *) c->p[0], (List *) c->p[1], c->f[0], NULL, NULL));
		else if (sub == 15)
			c->p[1] = extract_actual_clauses((List *) c->p[0], false);
		else if (sub == 16)
			c->b[0] = sift_relid_is_sift_table((Oid) c->u[0]);
		else if (sub == 18)
		{
			PlannerInfo *rt = (PlannerInfo *) c->p[0];
			RelOptInfo *out = (RelOptInfo *) c->p[1];
			CustomPath *cp = (CustomPath *) c->p[2];
			PathTarget *pt = create_empty_pathtarget();
			GatherPath *gp;
			AggClauseCosts fc = {0};
			double		rows = (double) c->i[1] + 1;

			foreach_node(Aggref, agg, out->reltarget->exprs)
			{
				Aggref	   *p = copyObject(agg);

				mark_partial_aggref(p, AGGSPLIT_INITIAL_SERIAL);
				add_column_to_pathtarget(pt, (Expr *) p, 0);
			}
			set_pathtarget_cost_width(rt, pt);
			cp->path.pathtarget = pt;
			gp = create_gather_path(rt, out, &cp->path, pt, NULL, &rows);
			get_agg_clause_costs(rt, AGGSPLIT_FINAL_DESERIAL, &fc);
			add_path(out, (Path *) create_agg_path(rt, out, &gp->path, out->reltarget, AGG_PLAIN, AGGSPLIT_FINAL_DESERIAL, NIL, NIL, &fc, 1));
		}
	}
	else if (op == 24)
	{
		if (sub == 0)
		{
			List	   *tl = (List *) c->p[0];

			if (tlist_member((Expr *) c->p[1], tl) == NULL)
				tl = lappend(list_copy(tl), makeTargetEntry((Expr *) c->p[1], list_length(tl) + 1, NULL, true));
			c->p[0] = tl;
		}
		else if (sub == 1)
		{
			RelOptInfo *rel = (RelOptInfo *) c->p[0];
			List	   *vars = pull_var_clause((Node *) list_concat(list_concat(list_concat_copy(rel->reltarget->exprs, (List *) c->p[1]), list_copy((List *) c->p[2])), list_copy((List *) c->p[3])), PVC_RECURSE_PLACEHOLDERS);
			List	   *exprs = NIL, *tl = NIL;
			int			resno = 1;

			foreach_node(Var, v, vars)
				if (v->varno == rel->relid)
					exprs = list_append_unique(exprs, v);
			exprs = list_concat(exprs, (List *) c->p[4]);
			foreach_ptr(Node, e, exprs)
				tl = lappend(tl, makeTargetEntry((Expr *) e, resno++, NULL, false));
			c->p[5] = tl;
		}
		else if (sub == 2)
		{
			CustomScan *cs = makeNode(CustomScan);
			PlannerInfo *rt = (PlannerInfo *) c->p[0];

			cs->scan.plan.targetlist = (List *) c->p[1];
			cs->scan.scanrelid = (Index) c->u[0];
			cs->flags = (uint32) c->u[2];
			cs->custom_scan_tlist = (List *) c->p[2];
			cs->custom_private = (List *) c->p[3];
			cs->custom_exprs = (List *) c->p[4];
			cs->methods = c->b[0] ? &sift_count_plan_methods : &sift_scan_plan_methods;
			rt->glob->relationOids = lappend_oid(rt->glob->relationOids, (Oid) c->u[1]);
			if (!c->b[0] && c->p[5] != NIL)
				cs->custom_plans = list_make1(outerPlan(linitial((List *) c->p[5])));
			c->p[6] = cs;
		}
	}
	else if (op == 25)
	{
		if (sub == 0)
		{
			Path	   *p = (Path *) c->p[0];

			if (!list_member(p->pathtarget->exprs, c->p[1]))
			{
				if (p->pathtarget == p->parent->reltarget)
					p->pathtarget = copy_pathtarget(p->pathtarget);
				add_column_to_pathtarget(p->pathtarget, (Expr *) c->p[1], 0);
			}
		}
		else if (sub == 1 || sub == 9)
		{
			PlannerInfo *rt = (PlannerInfo *) c->p[0];

			if (sub == 1)
			{
				sift_agg_materialize_inner(rt, (RelOptInfo *) c->p[1], (RelOptInfo *) c->p[2], (RelOptInfo *) c->p[3], (JoinType) c->i[1], (JoinPathExtraData *) c->p[4]);
				sift_agg_union_semi_probe_paths(rt, (RelOptInfo *) c->p[1], (RelOptInfo *) c->p[2], (RelOptInfo *) c->p[3], (JoinType) c->i[1], (JoinPathExtraData *) c->p[4]);
			}
			if (pg_b_js == NULL || pg_b_js->root != rt)
			{
				MemoryContext old = MemoryContextSwitchTo(rt->planner_cxt);

				pg_b_js = palloc0(sizeof(*pg_b_js));
				pg_b_js->root = rt;
				pg_b_js->gone = (MemoryContextCallback) {.func = join_sources_gone, .arg = pg_b_js};
				MemoryContextRegisterResetCallback(rt->planner_cxt, &pg_b_js->gone);
				pg_b_js->aggregate = sift_agg_rels_have_index(rt, rt->all_baserels);
				for (int i = 1; i < rt->simple_rel_array_size; i++)
				{
					RelOptInfo *r = rt->simple_rel_array[i];

					if (r != NULL && r->reloptkind == RELOPT_BASEREL)
					{
						foreach_ptr(Path, p, r->pathlist)
							if (sift_bm25_scans_only(p))
							{
								pg_b_js->scored = lappend(pg_b_js->scored, r);
								break;
							}
						if (!pg_b_js->aggregate && sift_store_ops_any() && sift_db_has_extension() && r->cheapest_total_path != NULL && sift_agg_path_has_sift_op(rt, r->cheapest_total_path))
							pg_b_js->op_rels = bms_add_member(pg_b_js->op_rels, i);
					}
				}
				MemoryContextSwitchTo(old);
			}
			if (sub == 1)
				*c = (Bm25PgCall) {.p = {0, 0, 0, 0, 0, pg_b_js->scored, pg_b_js->op_rels}, .b = {pg_b_js->aggregate}};
			else
				*c = (Bm25PgCall) {.p = {0, 0, pg_b_js->scored}, .i = {0, ((RelOptInfo *) c->p[1])->reloptkind}, .b = {((RelOptInfo *) c->p[1])->reloptkind == RELOPT_BASEREL && planner_rt_fetch(((RelOptInfo *) c->p[1])->relid, rt)->inh}};
		}
		else if (sub == 2)
		{
			PlannerInfo *rt = (PlannerInfo *) c->p[0];
			RelOptInfo *jr = (RelOptInfo *) c->p[1], *ore = (RelOptInfo *) c->p[2], *ire = (RelOptInfo *) c->p[3];
			JoinType	jt = (JoinType) c->i[1];
			JoinPathExtraData *ex = (JoinPathExtraData *) c->p[4];

			if (c->b[1] && sift_agg_rels_have_index(rt, jr->relids))
			{
				if (c->b[0])
				{
					sift_agg_join_paths(rt, jr, ore, ire, jt, ex);
					if (ire->reloptkind == RELOPT_BASEREL && ire->lateral_relids != NULL && ore->lateral_relids == NULL)
						sift_agg_asof_paths(rt, jr, ore, ire, jt, ex);
				}
				if (jt == JOIN_UNIQUE_INNER || jt == JOIN_UNIQUE_OUTER)
					sift_agg_semi_paths(rt, jr, ore, ire, jt, ex);
			}
			else if (bms_overlap(jr->relids, (Relids) c->p[5]) && c->b[0] && (sift_agg_path_has_sift_op(rt, ore->cheapest_total_path) || sift_agg_path_has_sift_op(rt, ire->cheapest_total_path)))
				sift_agg_join_paths(rt, jr, ore, ire, jt, ex);
		}
		else if (sub == 3)
		{
			PlannerInfo *rt = (PlannerInfo *) c->p[0];
			RelOptInfo *rel = (RelOptInfo *) c->p[1];
			RangeTblEntry *rte = (RangeTblEntry *) c->p[2];

			if (rte->rtekind == RTE_RELATION && sift_agg_rels_have_index(rt, rel->relids))
				sift_agg_rel_paths(rt, rel, (Index) c->u[0], rte);
			else if (rte->rtekind == RTE_SUBQUERY)
				sift_agg_subquery_ordered(rt, rel, (Index) c->u[0]);
			else if (rte->rtekind == RTE_FUNCTION && rte->lateral)
				sift_agg_unnest_apply_rel(rt, rel, rte);
			*c = (Bm25PgCall) {.p = {rt, rel, rte, rt->parse->returningList}, .i = {0, rte->rtekind, rte->relkind, rel->reloptkind, rt->parse->commandType}, .u = {rte->tablesample != NULL ? 1 : 0, rte->relid}, .b = {rte->inh, IS_DUMMY_REL(rel), rt->parse->returningList != NIL, rt->rowMarks != NIL}};
		}
		else if (sub == 4)
		{
			if (c->i[1] == 0)
				ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("sift.score() is not available in the RETURNING of MERGE"), errhint("Select the score in a subquery or a WITH query of the statement, and change the rows it returns by key.")));
			else if (c->i[1] == 1)
				ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("sift.max_score() is not available through a partitioned table"), errhint("Call it on one partition, or use sift.score().")));
			else
				ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("sift.max_score() is not available on \"%s\" while row-level security or a security barrier view applies", get_rel_name((Oid) c->u[0])), errdetail("It is the best score of all the matches, the rows that the policy hides included."), errhint("Use sift.score(), which is that of a row the role may see.")));
		}
		else if (sub == 5)
			c->b[0] = sift_query_touches_sift((PlannerInfo *) c->p[0]);
		else if (sub == 6)
		{
			RelOptInfo *rel = (RelOptInfo *) c->p[0];

			rel->pathlist = list_make1(c->p[1]);
			if (c->p[2] != NULL)
				rel->pathlist = lappend(rel->pathlist, c->p[2]);
			rel->partial_pathlist = c->p[3] != NULL ? list_make1(c->p[3]) : NIL;
		}
		else if (sub == 7)
			sift_fallback_publish((PlannerInfo *) c->p[0], (RelOptInfo *) c->p[1]);
		else if (sub == 8)
		{
			PlannerInfo *rt = (PlannerInfo *) c->p[0];
			Query	   *p = rt->parse;
			RelOptInfo *in = (RelOptInfo *) c->p[1], *out = (RelOptInfo *) c->p[2];
			RangeTblEntry *rte;
			List	   *gexprs = NIL;

			c->b[0] = false;
			if (!p->hasAggs || p->groupingSets != NIL || p->hasWindowFuncs || p->hasTargetSRFs || p->havingQual != NULL || p->commandType != CMD_SELECT || rt->rowMarks != NIL || in->reloptkind != RELOPT_BASEREL || bms_membership(in->relids) != BMS_SINGLETON || (p->groupClause != NIL && p->distinctClause != NIL))
				return;
			rte = planner_rt_fetch(in->relid, rt);
			if (rte->rtekind != RTE_RELATION || (rte->relkind != RELKIND_RELATION && rte->relkind != RELKIND_MATVIEW) || rte->tablesample || rte->inh)
				return;
			foreach_node(SortGroupClause, sgc, p->groupClause)
			{
				Node	   *ge = get_sortgroupclause_expr(sgc, p->targetList);

				if (ge == NULL)
					return;
				gexprs = lappend(gexprs, ge);
			}
			*c = (Bm25PgCall) {.p = {rt, in, out, gexprs, out->reltarget->exprs}, .u = {rte->relid}, .b = {true}};
		}
		else if (sub == 10)
			((RelOptInfo *) c->p[0])->pathlist = (List *) c->p[1];
		else if (sub == 11)
		{
			BitmapHeapScan *s = (BitmapHeapScan *) c->p[0];

			s->scan.plan.qual = list_delete_ptr(s->scan.plan.qual, c->p[1]);
			s->bitmapqualorig = lappend(s->bitmapqualorig, c->p[1]);
		}
		else if (sub == 12)
			c->p[1] = ((ModifyTable *) c->p[0])->plan.lefttree->targetlist;
		else if (sub == 13)
			sift_agg_window_finish_tlist((Plan *) c->p[0]);
		else if (sub == 14)
		{
			ModifyTable *mt = (ModifyTable *) c->p[0];
			List	   *lists = NIL;

			foreach_ptr(List, rl, mt->returningLists)
			{
				RetScoresMut rs = {mt, NIL};

				lists = lappend(lists, expression_tree_mutator((Node *) rl, returning_mut_cb, &rs));
			}
			mt->returningLists = lists;
		}
		else if (sub == 15)
			*c = (Bm25PgCall) {.p = {c->p[0], ((PlannedStmt *) c->p[0])->planTree, ((PlannedStmt *) c->p[0])->subplans}, .b = {sift_db_has_extension()}};
		else if (sub == 16)
			*c = (Bm25PgCall) {.p = {c->p[0], ((Plan *) c->p[0])->lefttree, 0, 0, 0, ((Plan *) c->p[0])->righttree}};
	}
}


static const struct config_enum_entry pd_opts[] = {
	{"off", SIFT_PUSHDOWN_OFF, false}, {"on", SIFT_PUSHDOWN_ON, false}, {"force", SIFT_PUSHDOWN_FORCE, false},
	{"false", SIFT_PUSHDOWN_OFF, true}, {"true", SIFT_PUSHDOWN_ON, true}, {NULL, 0, false}
};

void
sift_pushdown_init(void)
{
	DefineCustomEnumVariable("sift.filter_pushdown", "Ranked scans take the tuples a bitmap of the other quals keeps: off, on (by cost) or force.", NULL, &sift_filter_pushdown, SIFT_PUSHDOWN_ON, pd_opts, PGC_USERSET, 0, NULL, NULL, NULL);
}

const CustomPathMethods sift_scan_path_methods = {.CustomName = "Sift BM25 Search", .PlanCustomPath = bm25_plan_scan_cb};
const CustomPathMethods sift_count_path_methods = {.CustomName = "Sift BM25 Count", .PlanCustomPath = bm25_plan_count_cb};
const CustomScanMethods sift_scan_plan_methods = {.CustomName = "Sift BM25 Search", .CreateCustomScanState = sift_create_scan_state};
const CustomScanMethods sift_count_plan_methods = {.CustomName = "Sift BM25 Count", .CreateCustomScanState = sift_create_scan_state};

static void
sift_set_rel_pathlist_cb(PlannerInfo *r, RelOptInfo *rel, Index rti, RangeTblEntry *rte)
{
	Bm25PgCall	c = {.p = {r, rel, rte}, .u = {rti}};

	if (prev_pathlist_hook)
		prev_pathlist_hook(r, rel, rti, rte);
	bm25_pg_b_call(93, &c);
}

static void
sift_set_join_pathlist_cb(PlannerInfo *r, RelOptInfo *jr, RelOptInfo *o, RelOptInfo *i, JoinType jt, JoinPathExtraData *ex)
{
	Bm25PgCall	c = {.p = {r, jr, o, i, ex}, .i = {0, jt}};

	if (prev_join_hook)
		prev_join_hook(r, jr, o, i, jt, ex);
	bm25_pg_b_call(94, &c);
}

static void
run_upper_arms(PlannerInfo *r, UpperRelationKind st, RelOptInfo *in, RelOptInfo *out, void *ex)
{
	if (sift_query_touches_sift(r))
	{
		Bm25PgCall	c = {.p = {r, in, out}, .i = {0, st}};

		bm25_pg_b_call(95, &c);
		sift_agg_upper_paths(r, st, in, out, ex);
		sift_agg_live_upper_paths(r, st, in, out, ex);
	}
	if (st == UPPERREL_GROUP_AGG)
		sift_agg_live_outer_paths(r, st, in, out, ex);
}

static void
sift_upper_paths_cb(PlannerInfo *r, UpperRelationKind st, RelOptInfo *in, RelOptInfo *out, void *ex)
{
	int			prev_level;
	SiftAdaptiveBranch abranch;

	if (prev_upper_hook)
		prev_upper_hook(r, st, in, out, ex);
	prev_level = sift_agg_refuse_enter_level(r->query_level);
	abranch = sift_agg_adaptive_branch(r);
	if (abranch == SIFT_ADAPTIVE_SMALL)
	{
		sift_agg_refuse_leave_level(prev_level);
		return;
	}
	if (abranch == SIFT_ADAPTIVE_LARGE)
	{
		const bool	save_force = sift_agg_force;

		sift_agg_force = true;
		PG_TRY();
		{
			run_upper_arms(r, st, in, out, ex);
		}
		PG_FINALLY();
		{
			sift_agg_force = save_force;
		}
		PG_END_TRY();
		sift_agg_refuse_leave_level(prev_level);
		return;
	}
	if (sift_query_touches_sift(r))
	{
		Bm25PgCall	c = {.p = {r, in, out}, .i = {0, st}};

		bm25_pg_b_call(95, &c);
		sift_agg_upper_paths(r, st, in, out, ex);
		sift_agg_live_upper_paths(r, st, in, out, ex);
	}
	else if (st == UPPERREL_GROUP_AGG && in->reloptkind == RELOPT_BASEREL && planner_rt_fetch(in->relid, r)->rtekind == RTE_RELATION)
		sift_agg_refuse(SIFT_AGG_ARM_SINGLE, AGG_REFUSE_NO_SOURCE, NULL, 0, -1);
	if (st == UPPERREL_GROUP_AGG)
		sift_agg_live_outer_paths(r, st, in, out, ex);
	sift_agg_refuse_leave_level(prev_level);
	{
		Bm25PgCall	c = {.p = {r, in, out}, .i = {0, st}};

		bm25_pg_b_call(96, &c);
	}
}

static void
add_ret_scores(Query *parse)
{
	List	   *found = NIL;

	if (parse->returningList == NIL || (parse->commandType != CMD_UPDATE && parse->commandType != CMD_DELETE))
		return;
	collect_scores_walker((Node *) parse->returningList, &found);
	foreach_ptr(Node, e, found)
		parse->targetList = lappend(parse->targetList, makeTargetEntry((Expr *) copyObject(e), list_length(parse->targetList) + 1, psprintf(SIFT_RETURNING_SCORE "%d", foreach_current_index(e)), true));
}

static PlannedStmt *
sift_score_planner_cb(SIFT_PLANNER_PARAMS)
{
	PlannedStmt *stmt;

	sift_planner_epoch++;
	if ((parse->commandType == CMD_UPDATE || parse->commandType == CMD_DELETE || parse->commandType == CMD_MERGE || parse->rowMarks != NIL) && sift_enable_scan && sift_catalog()->am != InvalidOid)
	{
		foreach_node(RangeTblEntry, rte, parse->rtable)
			if (rte->rtekind == RTE_SUBQUERY && rte->subquery->limitOffset == NULL && rte->subquery->limitCount == NULL && query_reads_score_walker((Node *) rte->subquery, NULL))
				rte->subquery->limitOffset = (Node *) makeConst(INT8OID, -1, InvalidOid, sizeof(int64), Int64GetDatum(0), false, FLOAT8PASSBYVAL);
		foreach_node(CommonTableExpr, cte, parse->cteList)
			if (cte->ctematerialized == CTEMaterializeDefault && query_reads_score_walker(cte->ctequery, NULL))
				cte->ctematerialized = CTEMaterializeAlways;
		if (parse->commandType == CMD_MERGE)
		{
			List	   *found = NIL;

			collect_scores_walker((Node *) parse->mergeActionList, &found);
			foreach_ptr(Node, e, found)
				parse->targetList = lappend(parse->targetList, makeTargetEntry((Expr *) copyObject(e), list_length(parse->targetList) + 1, NULL, true));
		}
	}
	if (sift_catalog()->am != InvalidOid)
	{
		add_ret_scores(parse);
		foreach_node(CommonTableExpr, cte, parse->cteList)
			if (IsA(cte->ctequery, Query))
				add_ret_scores(castNode(Query, cte->ctequery));
	}
	sift_vis_scope(true);
	PG_TRY();
	{
		stmt = prev_planner_hook ? prev_planner_hook(SIFT_PLANNER_ARGS(parse)) : standard_planner(SIFT_PLANNER_ARGS(parse));
	}
	PG_FINALLY();
	{
		sift_vis_scope(false);
	}
	PG_END_TRY();
	sift_finish_plan(stmt, sift_enable_scan);
	return stmt;
}

void
sift_planner_init(void)
{
	RegisterCustomScanMethods(&sift_scan_plan_methods);
	RegisterCustomScanMethods(&sift_count_plan_methods);
	RegisterCustomScanMethods(&sift_fallback_plan_methods);
	RegisterCustomScanMethods(&sift_agg_plan_methods);
	RegisterCustomScanMethods(&sift_agg_ordered_plan_methods);
	RegisterCustomScanMethods(&sift_agg_join_plan_methods);
	RegisterCustomScanMethods(&sift_agg_asof_plan_methods);
	RegisterCustomScanMethods(&sift_agg_push_plan_methods);
	RegisterCustomScanMethods(&sift_agg_scope_union_semi_probe_methods);
	sift_agg_live_register();
	prev_pathlist_hook = set_rel_pathlist_hook;
	set_rel_pathlist_hook = sift_set_rel_pathlist_cb;
	prev_join_hook = set_join_pathlist_hook;
	set_join_pathlist_hook = sift_set_join_pathlist_cb;
	prev_upper_hook = create_upper_paths_hook;
	create_upper_paths_hook = sift_upper_paths_cb;
	prev_planner_hook = planner_hook;
	planner_hook = sift_score_planner_cb;
}

