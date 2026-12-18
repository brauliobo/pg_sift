/*
 * agg/plan/cte_scan.c - CTE dependency, scannable-relation, and copy-count discovery for agg/plan/cte.c.
 */
#include "postgres.h"

#include "miscadmin.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
#include "parser/parsetree.h"
#include "rewrite/rewriteManip.h"
#include "utils/memutils.h"

#include "agg/agg.h"
#include "agg/plan_id.h"
#include "agg/plan/ast.h"
#include "agg/plan/cte_hoist.h"
#include "agg/plan/cte_read.h"
#include "agg/plan/cte_read_int.h"
#include "agg/plan/cte_scan.h"
#include "agg/plan/cte_scope.h"
#include "agg/safety.h"
#include "agg/source_rel.h"
#include "core/limits.h"
#include "core/memtrack.h"

typedef struct NamedCte
{
	CteName		key;
	const CommonTableExpr *cte;
} NamedCte;

HTAB *
sift_cte_scan_memo_table(const char *name, Size key, Size entry)
{
	HASHCTL		ctl = {.keysize = key, .entrysize = entry, .hcxt = CurrentMemoryContext};

	return hash_create(name, 16, &ctl, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);
}

static bool
rel_scannable(ScanMemo *memo, Oid relid)
{
	bool		exists;
	RelRead    *read = hash_search(memo->rels, &relid, HASH_ENTER, &exists);

	if (!exists)
		read->scannable = sift_agg_rel_scannable(relid);
	return read->scannable;
}

bool
sift_cte_discover_scans(Node *n, ScanDiscovery *d)
{
	if (n == NULL)
		return false;
	SIFT_SKIP_CONST_LIST(n, false);
	if (IsA(n, RangeTblEntry))
	{
		const RangeTblEntry *rte = castNode(RangeTblEntry, n);

		if (rte->rtekind == RTE_RELATION && !d->scannable)
			d->scannable = rel_scannable(d->memo, rte->relid);
		return d->has_cte && d->scannable;
	}
	if (IsA(n, Query))
	{
		Query	   *q = castNode(Query, n);

		d->has_cte |= q->cteList != NIL;
		return (d->has_cte && d->scannable) ||
			query_tree_walker(q, sift_cte_discover_scans, d, QTW_EXAMINE_RTES_BEFORE | QTW_IGNORE_JOINALIASES);
	}
	return expression_tree_walker(n, sift_cte_discover_scans, d);
}

static void
add_cte_copies(ScanWalk *w, CteRead *read, int copies)
{
	bool		exists;
	CteCopies  *entry;

	if (w->body->body_copy_index == NULL)
		w->body->body_copy_index = sift_cte_scan_memo_table("sift CTE body copies", sizeof(read), sizeof(CteCopies));
	entry = hash_search(w->body->body_copy_index, &read, HASH_ENTER, &exists);
	if (!exists)
	{
		entry->copies = 0;
		w->body->body_copies = lappend(w->body->body_copies, entry);
	}
	entry->copies = Min(entry->copies + copies, CTE_MAX_COPIES + 1);
}

static void
add_body_copies(ScanWalk *w, const CteRead *read)
{
	if (w->body == NULL)
		return;
	foreach_ptr(const CteCopies, entry, read->body_copies)
		add_cte_copies(w, entry->read, entry->copies);
}

static CteRead *
cte_read(ScanWalk *parent, Query *owner, CommonTableExpr *cte)
{
	const CteKey key = {owner, cte};
	bool		exists;
	CteRead    *read = hash_search(parent->memo->ctes, &key, HASH_ENTER, &exists);

	if (!exists)
	{
		ScanWalk	w = {.memo = parent->memo, .rewrite = parent->rewrite, .mark_cte = parent->mark_cte,
			.outer = list_copy(parent->outer), .body = read};
		List	   *hoist_quals = NIL;

		if (IsA(cte->ctequery, Query))
		{
			const Query *body = (const Query *) cte->ctequery;

			if (body->jointree != NULL &&
				((cte->ctematerialized != CTEMaterializeNever &&
				  (cte->cterefcount > 1 || cte->ctematerialized == CTEMaterializeAlways)) ||
				 body->cteList == NIL))
				foreach_ptr(Node, qual, make_ands_implicit((Expr *) body->jointree->quals))
					if (IsA(qual, SubLink) && sift_cte_hoistable((const SubLink *) qual, false, owner, cte))
						hoist_quals = lappend(hoist_quals, qual);
		}
		w.hoist_quals = hoist_quals;
		read->scannable = false;
		read->mat_agg_producer = false;
		read->inlined = false;
		read->copies = 1;
		read->expanded_copies = 0;
		read->body_copy_index = NULL;
		read->body_copies = NIL;
		read->raises_below = false;
		read->raises = false;
		read->deps = NIL;
		sift_cte_reads_scannable_walker(cte->ctequery, &w);
		list_free(hoist_quals);
		list_free(w.outer);
		read->scannable = w.scannable;
		read->mat_agg_producer = w.mat_agg_producer;
		read->copies = Max(w.copies, 1);
		read->raises_below = w.raises;
		read->deps = w.deps;
		{
			MemoryContext old_cx = parent->rewrite != NULL ? sift_cte_enter_proof_cx(parent->rewrite) : NULL;

			if (IsA(cte->ctequery, Query))
			{
				List	   *parents = NIL;
				Query	   *chk;

				for (int i = list_length(parent->outer) - 1; i >= 0; i--)
					parents = lappend(parents, list_nth(parent->outer, i));
				chk = sift_cte_resolve_values_rtes(castNode(Query, cte->ctequery), parents);
				read->raises = sift_cte_body_may_raise(chk);
				list_free(parents);
			}
			else
				read->raises = agg_cte_query_may_raise(cte->ctequery);
			if (old_cx != NULL)
				MemoryContextSwitchTo(old_cx);
		}
		parent->mark_cte(owner, cte, read, parent->rewrite);
		if (!read->inlined)
		{
			const bool	is_agg = IsA(cte->ctequery, Query) &&
				(((const Query *) cte->ctequery)->hasAggs ||
				 ((const Query *) cte->ctequery)->groupClause != NIL ||
				 ((const Query *) cte->ctequery)->groupingSets != NIL);

			read->mat_agg_producer = (read->scannable || read->mat_agg_producer) && is_agg;
		}
	}
	return read;
}

static void
register_ctes(ScanWalk *w, Query *q)
{
	if (q->cteList == NIL)
		return;
	if (w->memo->ctes == NULL)
	{
		w->memo->ctes = sift_cte_scan_memo_table("sift CTE dependencies", sizeof(CteKey), sizeof(CteRead));
		w->memo->names = sift_cte_scan_memo_table("sift CTE names", sizeof(CteName), sizeof(NamedCte));
	}
	w->memo->with_queries = lappend(w->memo->with_queries, q);
	foreach_node(CommonTableExpr, cte, q->cteList)
	{
		CteName key = {.owner = q};
		NamedCte *entry;

		strlcpy(key.name, cte->ctename, sizeof(key.name));
		entry = hash_search(w->memo->names, &key, HASH_ENTER, NULL);
		entry->cte = cte;
	}
}

static void
cte_reference(ScanWalk *w, const RangeTblEntry *rte)
{
	const int	at = list_length(w->outer) - 1 - (int) rte->ctelevelsup;
	CteName		name;
	const NamedCte *entry;
	CteRead    *read;

	if (at < 0 || rte->self_reference)
		return;
	memset(&name, 0, sizeof(name));
	name.owner = list_nth(w->outer, at);
	strlcpy(name.name, rte->ctename, sizeof(name.name));
	entry = hash_search(w->memo->names, &name, HASH_FIND, NULL);
	if (entry == NULL || entry->cte->cterecursive)
		return;
	const CteKey key = {name.owner, entry->cte};

	read = hash_search(w->memo->ctes, &key, HASH_FIND, NULL);
	Assert(read != NULL);
	w->raises |= read->raises_below || read->raises;
	w->deps = list_append_unique_ptr(w->deps, unconstify(CommonTableExpr *, entry->cte));
	w->deps = list_concat_unique_ptr(w->deps, read->deps);
	if (w->body != NULL && read->inlined)
	{
		if (read->expanded_copies > 0)
			add_cte_copies(w, read, 1);
		add_body_copies(w, read);
	}
	if (read->mat_agg_producer)
		w->mat_agg_producer = true;
	if ((read->scannable || read->mat_agg_producer) && read->inlined)
	{
		if (read->scannable)
			w->scannable = true;
		if (!w->skip_copies)
			w->copies = Min(w->copies + read->copies, CTE_MAX_COPIES + 1);
	}
}

bool
sift_cte_reads_scannable_walker(Node *n, ScanWalk *w)
{
	if (n == NULL)
		return false;
	SIFT_SKIP_CONST_LIST(n, false);
	if (IsA(n, Query))
	{
		Query	   *q = castNode(Query, n);

		w->outer = lappend(w->outer, q);
		register_ctes(w, q);
		foreach_node(CommonTableExpr, cte, q->cteList)
		{
			const CteRead *read = cte_read(w, q, cte);

			if (!read->inlined && cte->cterefcount > 0)
				add_body_copies(w, read);
		}
		query_tree_walker(q, sift_cte_reads_scannable_walker, w, QTW_EXAMINE_RTES_BEFORE | QTW_IGNORE_CTE_SUBQUERIES);
		w->outer = list_delete_last(w->outer);
		return false;
	}
	if (IsA(n, RangeTblEntry))
	{
		const RangeTblEntry *rte = (RangeTblEntry *) n;

		if (rte->rtekind == RTE_CTE)
			cte_reference(w, rte);
		else if (rte->rtekind == RTE_RELATION)
			w->scannable |= rel_scannable(w->memo, rte->relid);
		return false;
	}
	if (IsA(n, SubLink) && w->hoist_quals != NIL && list_member_ptr(w->hoist_quals, n))
	{
		const SubLink *sl = (const SubLink *) n;
		const bool	prev_skip = w->skip_copies;
		bool		r;

		if (sift_cte_reads_scannable_walker(sl->testexpr, w))
			return true;
		w->skip_copies = true;
		r = sift_cte_reads_scannable_walker(sl->subselect, w);
		w->skip_copies = prev_skip;
		return r;
	}
	return expression_tree_walker(n, sift_cte_reads_scannable_walker, w);
}

typedef struct CteReader
{
	char		name[NAMEDATALEN];
	RangeTblEntry *rte;
	int			refs;
} CteReader;

typedef struct CteReaders
{
	HTAB	   *names;
	Index		depth;
} CteReaders;

static bool
collect_readers(Node *n, CteReaders *w)
{
	if (n == NULL)
		return false;
	SIFT_SKIP_CONST_LIST(n, false);
	if (IsA(n, Query))
	{
		check_stack_depth();
		w->depth++;
		query_tree_walker(castNode(Query, n), collect_readers, w, QTW_EXAMINE_RTES_BEFORE);
		w->depth--;
	}
	else if (IsA(n, RangeTblEntry))
	{
		RangeTblEntry *rte = castNode(RangeTblEntry, n);

		if (rte->rtekind == RTE_CTE && rte->ctelevelsup == w->depth)
		{
			CteReader  *entry = hash_search(w->names, rte->ctename, HASH_FIND, NULL);

			if (entry != NULL)
			{
				entry->rte = rte;
				entry->refs++;
			}
		}
	}
	else
		return expression_tree_walker(n, collect_readers, w);
	return false;
}

/* On a private alternative only. Move readers before their dependencies so each
 * body crosses its final number of query levels once. Recheck actual references
 * after rewrites, as the parse-time count alone does not establish ownership. */
void
sift_cte_move_readers(Query *q)
{
	HASHCTL		ctl = {.keysize = NAMEDATALEN, .entrysize = sizeof(CteReader), .hcxt = CurrentMemoryContext};
	CteReaders	w = {0};
	List	   *kept = NIL;

	if (q->cteList == NIL || q->commandType != CMD_SELECT || q->hasRecursive || q->hasModifyingCTE || q->hasRowSecurity || q->rowMarks != NIL)
		return;
	foreach_node(CommonTableExpr, cte, q->cteList)
	{
		CteReader  *entry;

		if (cte->cterefcount != 1 || !sift_cte_inlined(cte))
			continue;
		if (w.names == NULL)
			w.names = hash_create("sift CTE readers", list_length(q->cteList), &ctl, HASH_ELEM | HASH_STRINGS | HASH_CONTEXT);
		entry = hash_search(w.names, cte->ctename, HASH_ENTER, NULL);
		entry->refs = 0;
	}
	if (w.names == NULL)
		return;
	query_tree_walker(q, collect_readers, &w, QTW_EXAMINE_RTES_BEFORE);
	for (int i = list_length(q->cteList) - 1; i >= 0; i--)
	{
		CommonTableExpr *cte = list_nth_node(CommonTableExpr, q->cteList, i);
		CteReader  *entry = hash_search(w.names, cte->ctename, HASH_FIND, NULL);
		RangeTblEntry *rte;

		if (entry == NULL || entry->refs != 1)
			continue;
		rte = entry->rte;
		if (rte->ctelevelsup > 0)
			IncrementVarSublevelsUp(cte->ctequery, rte->ctelevelsup, 1);
		rte->rtekind = RTE_SUBQUERY;
		rte->subquery = castNode(Query, cte->ctequery);
		rte->security_barrier = false;
		rte->ctename = NULL;
		rte->ctelevelsup = 0;
		rte->self_reference = false;
		rte->coltypes = rte->coltypmods = rte->colcollations = NIL;
	}
	foreach_node(CommonTableExpr, cte, q->cteList)
	{
		CteReader  *entry = hash_search(w.names, cte->ctename, HASH_FIND, NULL);

		if (entry == NULL || entry->refs != 1)
			kept = lappend(kept, cte);
	}
	hash_destroy(w.names);
	list_free(q->cteList);
	q->cteList = kept;
}

static bool
expensive_non_agg_body(const Query *body)
{
	int			nrels = 0;

	if (body->commandType != CMD_SELECT || body->rowMarks != NIL ||
		body->setOperations != NULL || body->hasModifyingCTE || body->hasRowSecurity ||
		body->hasAggs || body->groupClause != NIL || body->groupingSets != NIL)
		return false;
	if (body->hasSubLinks || body->hasTargetSRFs)
		return true;
	foreach_node(RangeTblEntry, rte, body->rtable)
	{
		if (rte->lateral || rte->rtekind == RTE_FUNCTION || rte->rtekind == RTE_TABLEFUNC)
			return true;
		if (rte->rtekind != RTE_JOIN)
			nrels++;
	}
	return nrels > 1;
}

typedef struct LateralBestWork
{
	const PlannedStmt *stmt;
	ScanMemo   *memo;
	int			func_scans;
	int			lateral_limits;
	List	   *seen_rels;
	bool		repeated_scannable_rel;
} LateralBestWork;

static SiftPlanWalkAction
lateral_work_visit(const Plan *p, bool in_nestloop_inner, void *arg)
{
	LateralBestWork *w = (LateralBestWork *) arg;

	if (IsA(p, CustomScan) && sift_is_agg_scan((const CustomScan *) p))
		return SIFT_PLAN_WALK_SKIP;
	if (IsA(p, FunctionScan) || IsA(p, TableFuncScan))
		w->func_scans++;
	else if (in_nestloop_inner && IsA(p, Limit))
		w->lateral_limits++;
	else if (IsA(p, SeqScan) || IsA(p, IndexScan) || IsA(p, IndexOnlyScan) || IsA(p, BitmapHeapScan))
	{
		const Index scanrelid = ((const Scan *) p)->scanrelid;

		if (scanrelid >= 1 && scanrelid <= (Index) list_length(w->stmt->rtable))
		{
			const RangeTblEntry *rte = rt_fetch(scanrelid, w->stmt->rtable);

			if (rte->rtekind == RTE_RELATION && rel_scannable(w->memo, rte->relid))
			{
				if (list_member_oid(w->seen_rels, rte->relid))
					w->repeated_scannable_rel = true;
				else
					w->seen_rels = lappend_oid(w->seen_rels, rte->relid);
			}
		}
	}
	if (w->func_scans >= 2 || w->lateral_limits >= 2 ||
		((w->func_scans >= 1 || w->lateral_limits >= 1) && w->repeated_scannable_rel))
		return SIFT_PLAN_WALK_STOP;
	return SIFT_PLAN_WALK_CONTINUE;
}

bool
sift_cte_plan_has_repeated_lateral_work(const PlannedStmt *stmt, ScanMemo *memo)
{
	LateralBestWork w = {.stmt = stmt, .memo = memo};
	bool		found;

	if (stmt == NULL)
		return false;
	found = sift_agg_stmt_walk(stmt, lateral_work_visit, &w);
	list_free(w.seen_rels);
	return found;
}

static bool
lateral_body_unsafe_walker(Node *n, void *cx)
{
	if (n == NULL)
		return false;
	SIFT_SKIP_CONST_LIST(n, false);
	if (IsA(n, Query))
	{
		Query	   *q = castNode(Query, n);

		if (q->commandType != CMD_SELECT || q->rowMarks != NIL ||
			q->hasModifyingCTE || q->hasRowSecurity)
			return true;
		return query_tree_walker(q, lateral_body_unsafe_walker, cx, QTW_EXAMINE_RTES_BEFORE);
	}
	if (IsA(n, RangeTblEntry))
	{
		const RangeTblEntry *rte = (const RangeTblEntry *) n;

		return rte->security_barrier || rte->securityQuals != NIL;
	}
	return expression_tree_walker(n, lateral_body_unsafe_walker, cx);
}

static bool
cte_targetlist_may_raise(const Query *body)
{
	Query		no_quals = *body;

	no_quals.jointree = NULL;
	return agg_query_expr_may_raise(&no_quals, (Node *) body->targetList);
}

static bool uncond_whole_reader(const Query *q, const Query *owner, const CommonTableExpr *cte,
								List **outer, List **visited, uint64 *steps, uint64 max_steps);

static bool
uncond_whole_setop(const Node *node, const Query *q, const Query *owner, const CommonTableExpr *cte,
				   List **outer, List **visited, uint64 *steps, uint64 max_steps)
{
	if (node == NULL || *steps >= max_steps)
		return false;
	if (IsA(node, SetOperationStmt))
	{
		const SetOperationStmt *op = (const SetOperationStmt *) node;

		if (op->op != SETOP_UNION || !op->all)
			return false;
		return uncond_whole_setop(op->larg, q, owner, cte, outer, visited, steps, max_steps) ||
			uncond_whole_setop(op->rarg, q, owner, cte, outer, visited, steps, max_steps);
	}
	if (IsA(node, RangeTblRef))
	{
		const RangeTblEntry *rte = rt_fetch(((const RangeTblRef *) node)->rtindex, q->rtable);

		if (rte->rtekind == RTE_SUBQUERY && !rte->security_barrier && rte->securityQuals == NIL)
			return uncond_whole_reader(rte->subquery, owner, cte, outer, visited, steps, max_steps);
	}
	return false;
}

static bool
uncond_whole_reader(const Query *q, const Query *owner, const CommonTableExpr *cte,
					List **outer, List **visited, uint64 *steps, uint64 max_steps)
{
	bool		found = false;

	check_stack_depth();
	if (q == NULL || *steps >= max_steps ||
		q->commandType != CMD_SELECT || q->limitCount != NULL || q->limitOffset != NULL ||
		list_member_ptr(*visited, q))
		return false;
	(*steps)++;
	*visited = lappend(*visited, unconstify(Query *, q));
	*outer = lappend(*outer, unconstify(Query *, q));

	if (q->setOperations != NULL)
	{
		if (q->jointree == NULL || q->jointree->quals == NULL)
			found = uncond_whole_setop(q->setOperations, q, owner, cte, outer, visited, steps, max_steps);
	}
	else if (q->jointree != NULL && q->jointree->quals == NULL &&
			 list_length(q->jointree->fromlist) == 1 &&
			 IsA(linitial(q->jointree->fromlist), RangeTblRef))
	{
		const RangeTblEntry *rte = rt_fetch(((const RangeTblRef *) linitial(q->jointree->fromlist))->rtindex,
											q->rtable);

		if (!rte->security_barrier && rte->securityQuals == NIL)
		{
			if (rte->rtekind == RTE_CTE && !rte->self_reference)
			{
				const int	at = list_length(*outer) - 1 - (int) rte->ctelevelsup;

				if (at >= 0)
				{
					const Query *ref_owner = list_nth_node(Query, *outer, at);

					if (ref_owner == owner && strcmp(rte->ctename, cte->ctename) == 0)
						found = true;
					else
					{
						foreach_node(CommonTableExpr, ref, ref_owner->cteList)
						{
							if (strcmp(ref->ctename, rte->ctename) == 0)
							{
								if (!ref->cterecursive && IsA(ref->ctequery, Query))
								{
									List	   *sub_outer = list_copy_head(*outer, at + 1);

									found = uncond_whole_reader((const Query *) ref->ctequery,
																owner, cte, &sub_outer, visited, steps, max_steps);
									list_free(sub_outer);
								}
								break;
							}
						}
					}
				}
			}
			else if (rte->rtekind == RTE_SUBQUERY)
				found = uncond_whole_reader(rte->subquery, owner, cte, outer, visited, steps, max_steps);
		}
	}

	*outer = list_delete_last(*outer);
	return found;
}

bool
sift_cte_lateral_share_eligible(const CommonTableExpr *cte, const Query *owner, const Query *top,
								const CteRead *read)
{
	const Query *body;

	if (cte->cterecursive || cte->ctematerialized != CTEMaterializeNever ||
		cte->cterefcount <= 1 || !IsA(cte->ctequery, Query))
		return false;
	body = (const Query *) cte->ctequery;
	if (!expensive_non_agg_body(body) || !sift_cte_inlined(cte) ||
		lateral_body_unsafe_walker((Node *) unconstify(Query *, body), NULL) ||
		contain_volatile_functions((Node *) body))
		return false;
	if (read->raises || read->raises_below)
	{
		List	   *outer = NIL;
		List	   *visited = NIL;
		uint64		steps = 0;
		const uint64 max_steps = (uint64) sift_limit(cte_read_steps, SIFT_CTE_READ_MAX_STEPS);
		bool		covered;

		if (cte_targetlist_may_raise(body))
			return false;
		covered = uncond_whole_reader(top, owner, cte, &outer, &visited, &steps, max_steps);
		list_free(outer);
		list_free(visited);
		if (!covered)
			return false;
	}
	return true;
}

typedef struct CteShareCostCx
{
	const PlannedStmt *stmt;
	const List *shared_names;
	int			plan_id;
	int			readers;
} CteShareCostCx;

static bool
count_shared_ctescans(const Plan *p, const void *arg)
{
	CteShareCostCx *cx = unconstify(CteShareCostCx *, (const CteShareCostCx *) arg);
	const CteScan *cs;
	const RangeTblEntry *rte;

	if (!IsA(p, CteScan))
		return false;
	cs = (const CteScan *) p;
	if (cs->ctePlanId != cx->plan_id ||
		cs->scan.scanrelid < 1 || cs->scan.scanrelid > (Index) list_length(cx->stmt->rtable))
		return false;
	rte = rt_fetch(cs->scan.scanrelid, cx->stmt->rtable);
	if (rte->ctename == NULL)
		return false;
	foreach_ptr(const char, name, cx->shared_names)
	{
		if (strcmp(name, rte->ctename) == 0)
		{
			cx->readers++;
			break;
		}
	}
	return false;
}

static double
tuplestore_subplan_cost(const Plan *sub, int readers)
{
	const double rows = Max(sub->plan_rows, 1.0);
	const double tup_bytes = (double) Max(sub->plan_width, 1) + 32.0;
	const double bytes = rows * tup_bytes;
	double		cost = 10.0 + rows * cpu_tuple_cost * (1.0 + (1.0 + readers) * (tup_bytes / 64.0));

	if (bytes > (double) work_mem * 1024.0)
		cost += (1.0 + readers) * (bytes / (double) BLCKSZ) * seq_page_cost * 2.0;
	return cost;
}

/* Unmodeled tuplestore write, width-scaled read/write, and spill cost for shared CTEs. */
double
sift_cte_tuplestore_cost(const PlannedStmt *stmt, const List *shared_names)
{
	const int	nsub = list_length(stmt->subplans);
	double		extra = 0.0;

	if (nsub == 0 || shared_names == NIL)
		return 0.0;
	for (int i = 0; i < nsub; i++)
	{
		CteShareCostCx cx = {.stmt = stmt, .shared_names = shared_names, .plan_id = i + 1};

		sift_agg_stmt_has_node(stmt, count_shared_ctescans, &cx);
		if (cx.readers > 0)
			extra += tuplestore_subplan_cost((Plan *) list_nth(stmt->subplans, i), cx.readers);
	}
	return extra;
}

MemoryContext
sift_cte_enter_proof_cx(CteWalk *w)
{
	MemoryContext old_cx = CurrentMemoryContext;

	if (w->proof_cx == NULL)
	{
		w->proof_cx = sift_mem_allocset_create(old_cx, "sift cte proof");
		MemoryContextSwitchTo(w->proof_cx);
		w->folded_cache = sift_cte_folded_cache();
	}
	else
		MemoryContextSwitchTo(w->proof_cx);
	return old_cx;
}
