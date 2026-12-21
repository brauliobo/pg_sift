/*
 * agg/dim_cache.c - the dimensions and keyed probes of a star join kept for the next statement (agg/dim_cache.h).
 */
#include "postgres.h"

#include "access/genam.h"
#include "access/htup_details.h"
#include "access/detoast.h"
#include "access/transam.h"
#include "access/tupdesc.h"
#include "catalog/pg_am_d.h"
#include "catalog/pg_type_d.h"
#include "common/hashfn.h"
#include "executor/instrument.h"
#include "miscadmin.h"
#include "nodes/nodeFuncs.h"
#include "storage/lmgr.h"
#include "storage/relfilelocator.h"
#include "utils/hsearch.h"
#include "utils/inval.h"
#include "utils/memutils.h"
#include "utils/rel.h"
#include "utils/relcache.h"
#include "utils/syscache.h"

#include "agg/dim_cache.h"
#include "agg/exec/int.h"
#include "agg/safety.h"
#include "agg/scan_src.h"
#include "agg/session.h"
#include "agg/settings.h"
#include "col/am.h"
#include "col/am/conn_route.h"
#include "core/cachebudget.h"
#include "core/cache_lru.h"
#include "core/compat.h"
#include "core/dispatch.h"
#include "core/hash.h"
#include "core/shm/budget.h"
#include "core/shm/dhash.h"
#include "core/shm/dsmreg.h"

#include "agg/dim_cache_int.h"

typedef enum DimCacheRefuse
{
	DIMCACHE_OK = 0,
	DIMCACHE_UNSUPPORTED_PLAN,
	DIMCACHE_HAS_SUBPLAN,
	DIMCACHE_UNSTABLE_EXPR,
	DIMCACHE_NO_JOURNAL,
	DIMCACHE_RLS,
} DimCacheRefuse;

/* what a scan reads of a table: the table, the index it reads by (none: the heap), and the filters it applies to the rows it finds */
typedef struct DimScan
{
	Relation	heap;
	PlanState  *scan;
	Oid			indexid;
	List	   *filters;		/* the quals and index conditions of the plan, and the predicate of a partial index */
} DimScan;


static MemoryContext cache_cx;
static SiftPinLru eviction;
static dlist_head entries = DLIST_STATIC_INIT(entries);
static uint64 keyed_expr_epoch;
static uint64 dim_type_epoch;

static void
ent_drop(DimEnt *e)
{
	dlist_delete(&e->queue);
	dlist_delete(&e->all);
	sift_cache_delete_context(e->cx);
}

typedef bool (*EntMatch) (const DimEnt *e, const void *arg);

/* the entries that match are no more found: those nobody holds go, the others when the last statement lets go */
static void
ent_retire(EntMatch match, const void *arg)
{
	dlist_mutable_iter it;

	dlist_foreach_modify(it, &entries)
	{
		DimEnt	   *e = dlist_container(DimEnt, all, it.cur);

		if (e->dead || !match(e, arg))
			continue;
		e->dead = true;
		if (e->pins == 0)
			ent_drop(e);
	}
}

static bool
match_key(const DimEnt *e, const void *arg)
{
	return strcmp(e->key, (const char *) arg) == 0;
}

/* a change of the pg_class row of a table or of its index, or of every one (hash 0): DDL gives it new storage or new columns, VACUUM only new statistics */
static void
dimcache_inval(Datum arg, int cacheid, uint32 hash)
{
	dlist_iter it;

	dlist_foreach(it, &entries)
	{
		DimEnt	   *e = dlist_container(DimEnt, all, it.cur);

		if (hash == 0)
			e->stale = true;
		else if (e->nstamps > 0)
		{
			for (int i = 0; i < e->nstamps; i++)
				if (e->stamps[i].rel_hash == hash || e->stamps[i].index_hash == hash)
					e->stale = true;
		}
		else
			e->stale |= e->rel_hash == hash || e->index_hash == hash;
	}
}

static void
keyed_expr_inval(Datum arg, int cacheid, uint32 hash)
{
	keyed_expr_epoch++;
	sift_dimcache_shm_bump_expr();
}

static void
dim_type_inval(Datum arg, int cacheid, uint32 hash)
{
	dim_type_epoch++;
	sift_dimcache_shm_bump_type();
}

bool
sift_dimcache_expr_changed(const DimEnt *e, const SiftDimTry *t)
{
	return e->expr_epoch != keyed_expr_epoch || (t->type_sensitive && e->type_epoch != dim_type_epoch);
}

/* the table(s) and index(es) of the try are those of the entry, with the storage and the columns they had when it was kept */
bool
sift_dimcache_same_storage(const DimEnt *e, const SiftDimTry *t)
{
	if (t->nstamps > 0 || e->nstamps > 0)
	{
		if (e->nstamps != t->nstamps)
			return false;
		for (int i = 0; i < t->nstamps; i++)
		{
			const DimStamp *es = &e->stamps[i];
			const DimStamp *ts = &t->stamps[i];

			if (!RelFileLocatorEquals(es->loc, ts->loc) || es->index != ts->index)
				return false;
			if ((e->stale || e->probes != NULL) &&
				(!RelFileLocatorEquals(es->index_loc, ts->index_loc) ||
				 !equalTupleDescs(es->desc, RelationGetDescr(ts->heap))))
				return false;
		}
		return true;
	}
	return RelFileLocatorEquals(e->loc, t->heap->rd_locator) && e->index == t->index &&
		((!e->stale && e->probes == NULL) ||
		 (RelFileLocatorEquals(e->index_loc, t->index_loc) && equalTupleDescs(e->desc, RelationGetDescr(t->heap))));
}

static DimEnt *
ent_unpinned_oldest(void)
{
	return sift_lru_first(&eviction, DimEnt, queue);
}

static uint64
dimcache_oldest(void *ctx pg_attribute_unused())
{
	DimEnt	   *e = ent_unpinned_oldest();

	return e != NULL ? e->used : UINT64_MAX;
}

static bool
dimcache_evict_one(void *ctx pg_attribute_unused())
{
	DimEnt	   *e = ent_unpinned_oldest();

	if (e == NULL)
		return false;
	ent_drop(e);
	return true;
}

static const SiftCacheKind dimcache_kind = {"agg_dimensions", dimcache_oldest, dimcache_evict_one, NULL};

void
sift_dimcache_pin_release(void *arg)
{
	DimPin	   *p = arg;

	if (p->ent == NULL)
		return;
	if (--p->ent->pins == 0)
	{
		if (p->ent->dead)
			ent_drop(p->ent);
		else
		{
			p->ent->used = sift_cache_tick();
			sift_lru_move(&eviction, &p->ent->queue, false);
		}
	}
	p->ent = NULL;
}

DimPin *
sift_dimcache_ent_pin(DimEnt *e, MemoryContext mcx)
{
	DimPin	   *p = MemoryContextAlloc(mcx, sizeof(DimPin));

	if (e->pins++ == 0)
		sift_lru_move(&eviction, &e->queue, true);
	e->used = sift_cache_tick();
	p->cb = (MemoryContextCallback) {sift_dimcache_pin_release, p, NULL};
	p->ent = e;
	MemoryContextRegisterResetCallback(mcx, &p->cb);
	return p;
}

/* the table of a plain scan, or of the scan the workers of a Gather share: no other child plan, no parameter of the statement, no sub-select */
static bool
plain_scan(PlanState *ps, DimScan *s)
{
	const Plan *p = ps->plan;
	List	   *pred;

	if (ps->initPlan != NIL || ps->subPlan != NIL)
		return false;
	if (IsA(p, Gather))
		return p->qual == NIL && plain_scan(outerPlanState(ps), s);
	if (!sift_agg_plan_scan_quals(ps, &s->filters, &pred))
		return false;
	s->filters = list_concat_copy(s->filters, pred);
	s->indexid = IsA(p, IndexScan) ? ((const IndexScan *) p)->indexid : IsA(p, IndexOnlyScan) ? ((const IndexOnlyScan *) p)->indexid : InvalidOid;
	s->heap = ((ScanState *) ps)->ss_currentRelation;
	s->scan = ps;
	return true;
}

static bool
unstable_walker(Node *n, void *ctx)
{
	if (n == NULL)
		return false;
	if (IsA(n, Param) || IsA(n, SubPlan) || IsA(n, AlternativeSubPlan))
		return true;
	return expression_tree_walker(n, unstable_walker, ctx);
}

/* a filter or a computed column that two statements may not read the same: a parameter, a sub-select, or a session-dependent expression */
bool
sift_dimcache_unstable(List *filters)
{
	return unstable_walker((Node *) filters, NULL) || sift_agg_session_dependent((Node *) filters);
}

/* the index whose journal vouches for every change of the table (a partial index does not see the rows outside its predicate), locked; InvalidOid when there is none */
static Oid
journal_index(Relation heap)
{
	List	   *oids = RelationGetIndexList(heap);
	Oid			found = InvalidOid;

	foreach_oid(ioid, oids)
	{
		Relation	idx;

		if (!ConditionalLockRelationOid(ioid, AccessShareLock))
			continue;
		idx = try_index_open(ioid, NoLock);
		if (idx == NULL)
		{
			UnlockRelationOid(ioid, AccessShareLock);
			continue;
		}
		if (sift_jrnl_covers_rows(heap, idx))
		{
			found = ioid;
			index_close(idx, NoLock);
			break;
		}
		index_close(idx, AccessShareLock);
	}
	list_free(oids);
	return found;
}

/* the expression of column col of what the plan leaves, as the scan computes it: a Gather passes the columns of its scan on, an index-only scan reads a column of its index */
static Node *
scan_expr(const PlanState *ps, int col)
{
	const Expr *e = ((TargetEntry *) list_nth(ps->plan->targetlist, col - 1))->expr;

	if (IsA(ps->plan, Gather) && IsA(e, Var) && ((const Var *) e)->varno == OUTER_VAR)
		return scan_expr(outerPlanState(ps), ((const Var *) e)->varattno);
	if (IsA(ps->plan, IndexOnlyScan) && IsA(e, Var) && ((const Var *) e)->varno == INDEX_VAR)
		return (Node *) ((TargetEntry *) list_nth(((const IndexOnlyScan *) ps->plan)->indextlist, ((const Var *) e)->varattno - 1))->expr;
	return (Node *) e;
}

static Node *
renumber_varno(Node *n, const Index *scanrelid)
{
	if (n == NULL)
		return NULL;
	if (IsA(n, Var))
	{
		Var		   *v = copyObject((Var *) n);

		if (v->varlevelsup == 0 && v->varno == *scanrelid)
			v->varno = v->varnosyn = 1;
		return (Node *) v;
	}
	return expression_tree_mutator(n, renumber_varno, (void *) scanrelid);
}

bool
sift_dimcache_type_sensitive(Node *n, void *ctx)
{
	Oid			type;

	if (n == NULL)
		return false;
	switch (nodeTag(n))
	{
		case T_List:
			return expression_tree_walker(n, sift_dimcache_type_sensitive, ctx);
		case T_Var:
		case T_Const:
			break;
		case T_OpExpr:
			if (((const OpExpr *) n)->opno >= FirstNormalObjectId)
				return true;
			break;
		case T_ScalarArrayOpExpr:
			if (((const ScalarArrayOpExpr *) n)->opno >= FirstNormalObjectId)
				return true;
			break;
		default:
			return true;
	}
	type = exprType(n);
	return type >= FirstNormalObjectId || type == RECORDOID || type == RECORDARRAYOID ||
		expression_tree_walker(n, sift_dimcache_type_sensitive, ctx);
}

static char *
identity_expr(Node *expr, const Index *scanrelid, bool *uses_types)
{
	*uses_types |= sift_dimcache_type_sensitive(expr, NULL);
	return nodeToString(renumber_varno(expr, scanrelid));
}

/* the rows a table stands for: the table and the user, the plan's filters and index, and the columns it is read into (what a statement may find for it) */
static char *
identity(const PlanState *ps, const DimScan *s, const SiftAggXDim *xd, const SiftStarShape *sh, bool *uses_types)
{
	StringInfoData id;
	const Index scanrelid = ((const Scan *) s->scan->plan)->scanrelid;

	*uses_types = sift_dimcache_type_sensitive((Node *) s->filters, NULL);
	initStringInfo(&id);
	appendStringInfo(&id, "%u:%u:%u:%d:%d:%d:%d%d%d%d:%u:%u:%u", RelationGetRelid(s->heap), GetUserId(), s->indexid, sh->mode, sh->nkeys, sh->npay, sh->on, sh->lo_inc,
					 sh->hi_inc, sh->sparse, sh->null_safe, sh->date_to_ts_mask, sh->dim_date_to_ts_mask);
	for (int k = 0; k < sh->nkeys; k++)
		appendStringInfo(&id, "|%d:%s", sh->kcls[k], identity_expr(scan_expr(ps, xd->kcol[k]), &scanrelid, uses_types));
	for (int c = 0; c < sh->npay; c++)
		appendStringInfo(&id, "|%d:%d:%s", sh->pcls[c], sh->pwidth[c], identity_expr(scan_expr(ps, xd->pcol[c]), &scanrelid, uses_types));
	appendStringInfo(&id, "|%s", nodeToString(renumber_varno((Node *) s->filters, &scanrelid)));
	return id.data;
}

bool
sift_dimcache_readable(const SiftDimTry *t, const SiftConnStamp *stamp)
{
	Relation	index = index_open(t->index, NoLock);
	bool		ok = sift_jrnl_unchanged(t->heap, index, stamp, t->snap);

	index_close(index, NoLock);
	return ok;
}

Relation
sift_dimcache_whole_table(PlanState *ps, int col, AttrNumber *att)
{
	DimScan		s = {0};
	const Node *e;

	if (!plain_scan(ps, &s) || s.filters != NIL)
		return NULL;
	e = scan_expr(ps, col);
	*att = IsA(e, Var) && ((const Var *) e)->varlevelsup == 0 ? ((const Var *) e)->varattno : 0;
	return s.heap;
}

static void
dimcache_init(void)
{
	if (cache_cx == NULL)
	{
		cache_cx = sift_cache_create_context("sift cache dimensions");
		sift_cache_register(&dimcache_kind);
		sift_syscache_register(RELOID, dimcache_inval, (Datum) 0);
		sift_syscache_register(PROCOID, keyed_expr_inval, (Datum) 0);
		sift_syscache_register(OPEROID, keyed_expr_inval, (Datum) 0);
		sift_syscache_register(TYPEOID, dim_type_inval, (Datum) 0);
		sift_syscache_register(COLLOID, keyed_expr_inval, (Datum) 0);
	}
}

bool
sift_dimcache_journal_try(SiftDimTry *t, Relation heap, Snapshot snap)
{
	Relation	index;

	if (agg_relid_has_rls(RelationGetRelid(heap)) || !OidIsValid(t->index = journal_index(heap)))
		return false;
	dimcache_init();
	t->expr_epoch = keyed_expr_epoch;
	t->type_epoch = dim_type_epoch;
	t->snap = snap;
	t->heap = heap;
	t->stamped = false;
	index = index_open(t->index, NoLock);
	t->index_loc = index->rd_locator;
	index_close(index, NoLock);
	return true;
}

bool
sift_dimcache_journal_stamp(SiftDimTry *t)
{
	Relation	index;

	if (t->stamped)
		return true;
	index = index_open(t->index, NoLock);
	t->stamped = sift_jrnl_take(t->heap, index, t->snap, &t->stamp) == SIFT_CONN_OK;
	index_close(index, NoLock);
	return t->stamped;
}

bool
sift_dimcache_stamped(const SiftDimTry *t)
{
	return t != NULL && t->stamped;
}

static bool
add_stamp(SiftDimTry *t, Relation heap, DimCacheRefuse *reason)
{
	Oid			relid = RelationGetRelid(heap);
	Oid			ioid;
	Relation	idx;
	DimStamp   *s;

	for (int i = 0; i < t->nstamps; i++)
		if (t->stamps[i].relid == relid)
			return true;
	if (agg_relid_has_rls(relid))
	{
		*reason = DIMCACHE_RLS;
		return false;
	}
	ioid = journal_index(heap);
	if (!OidIsValid(ioid))
	{
		*reason = DIMCACHE_NO_JOURNAL;
		return false;
	}
	if (t->stamps == NULL)
		t->stamps = MemoryContextAlloc(t->mcx, 8 * sizeof(DimStamp));
	else if (t->nstamps >= 8 && (t->nstamps & (t->nstamps - 1)) == 0)
		t->stamps = repalloc(t->stamps, (size_t) t->nstamps * 2 * sizeof(DimStamp));
	s = &t->stamps[t->nstamps++];
	memset(s, 0, sizeof(*s));
	s->heap = heap;
	s->relid = relid;
	s->index = ioid;
	s->rel_hash = GetSysCacheHashValue1(RELOID, ObjectIdGetDatum(relid));
	s->index_hash = GetSysCacheHashValue1(RELOID, ObjectIdGetDatum(ioid));
	s->loc = heap->rd_locator;
	idx = index_open(ioid, NoLock);
	s->index_loc = idx->rd_locator;
	index_close(idx, NoLock);
	return true;
}

static bool collect_bitmap_plan(PlanState *ps, SiftDimTry *t, StringInfo id, DimCacheRefuse *reason);
static bool collect_plan(PlanState *ps, SiftDimTry *t, StringInfo id, DimCacheRefuse *reason);

static bool
collect_bitmap_children(PlanState **plans, int nplans, const char *tag,
						SiftDimTry *t, StringInfo id, DimCacheRefuse *reason)
{
	appendStringInfoString(id, tag);
	for (int i = 0; i < nplans; i++)
		if (!collect_bitmap_plan(plans[i], t, id, reason))
			return false;
	return true;
}

static bool
collect_plan_children(PlanState **plans, int nplans,
					  SiftDimTry *t, StringInfo id, DimCacheRefuse *reason)
{
	for (int i = 0; i < nplans; i++)
		if (!collect_plan(plans[i], t, id, reason))
			return false;
	return true;
}

static bool
collect_bitmap_plan(PlanState *ps, SiftDimTry *t, StringInfo id, DimCacheRefuse *reason)
{
	const Plan *p;

	if (ps == NULL)
		return true;
	p = ps->plan;
	if (ps->initPlan != NIL || ps->subPlan != NIL)
	{
		*reason = DIMCACHE_HAS_SUBPLAN;
		return false;
	}
	switch (nodeTag(p))
	{
		case T_BitmapIndexScan:
			{
				const BitmapIndexScan *bis = (const BitmapIndexScan *) p;
				Relation	idx = index_open(bis->indexid, AccessShareLock);
				List	   *pred = RelationGetIndexPredicate(idx);
				List	   *quals = list_concat_copy(bis->indexqualorig, pred);

				index_close(idx, AccessShareLock);
				if (sift_dimcache_unstable(quals))
				{
					*reason = DIMCACHE_UNSTABLE_EXPR;
					return false;
				}
				t->type_sensitive |= sift_dimcache_type_sensitive((Node *) quals, NULL);
				appendStringInfo(id, "|bi:%u:%s", bis->indexid, nodeToString(quals));
				return true;
			}
		case T_BitmapAnd:
			return collect_bitmap_children(((BitmapAndState *) ps)->bitmapplans,
										   ((BitmapAndState *) ps)->nplans,
										   "|band", t, id, reason);
		case T_BitmapOr:
			return collect_bitmap_children(((BitmapOrState *) ps)->bitmapplans,
										   ((BitmapOrState *) ps)->nplans,
										   "|bor", t, id, reason);
		default:
			*reason = DIMCACHE_UNSUPPORTED_PLAN;
			return false;
	}
}

static bool
collect_plan(PlanState *ps, SiftDimTry *t, StringInfo id, DimCacheRefuse *reason)
{
	const Plan *p;
	List	   *filters = NIL;
	List	   *pred = NIL;

	if (ps == NULL)
		return true;
	p = ps->plan;
	if (ps->initPlan != NIL || ps->subPlan != NIL)
	{
		*reason = DIMCACHE_HAS_SUBPLAN;
		return false;
	}
	if (sift_dimcache_unstable(p->qual) || sift_dimcache_unstable(p->targetlist))
	{
		*reason = DIMCACHE_UNSTABLE_EXPR;
		return false;
	}
	t->type_sensitive |= sift_dimcache_type_sensitive((Node *) p->qual, NULL) ||
		sift_dimcache_type_sensitive((Node *) p->targetlist, NULL);
	appendStringInfo(id, "|n:%d:%s:%s", (int) nodeTag(p), nodeToString(p->qual), nodeToString(p->targetlist));

	if (sift_agg_plan_scan_quals(ps, &filters, &pred))
	{
		Oid			idxid = IsA(p, IndexScan) ? ((const IndexScan *) p)->indexid :
			IsA(p, IndexOnlyScan) ? ((const IndexOnlyScan *) p)->indexid : InvalidOid;
		Relation	heap = ((ScanState *) ps)->ss_currentRelation;

		filters = list_concat_copy(filters, pred);
		if (sift_dimcache_unstable(filters))
		{
			*reason = DIMCACHE_UNSTABLE_EXPR;
			return false;
		}
		t->type_sensitive |= sift_dimcache_type_sensitive((Node *) filters, NULL);
		appendStringInfo(id, "|s:%u:%u:%s", RelationGetRelid(heap), idxid, nodeToString(filters));
		return add_stamp(t, heap, reason);
	}

	switch (nodeTag(p))
	{
		case T_Gather:
		case T_GatherMerge:
		case T_Agg:
		case T_Unique:
		case T_Sort:
		case T_IncrementalSort:
		case T_Material:
		case T_Memoize:
		case T_Result:
		case T_Limit:
		case T_Hash:
			return collect_plan(outerPlanState(ps), t, id, reason);
		case T_SubqueryScan:
			return collect_plan(((SubqueryScanState *) ps)->subplan, t, id, reason);
		case T_BitmapHeapScan:
			{
				const BitmapHeapScan *bhs = (const BitmapHeapScan *) p;
				Relation	heap = ((ScanState *) ps)->ss_currentRelation;

				if (sift_dimcache_unstable(bhs->bitmapqualorig))
				{
					*reason = DIMCACHE_UNSTABLE_EXPR;
					return false;
				}
				t->type_sensitive |= sift_dimcache_type_sensitive((Node *) bhs->bitmapqualorig, NULL);
				appendStringInfo(id, "|bh:%u:%s", RelationGetRelid(heap), nodeToString(bhs->bitmapqualorig));
				return collect_bitmap_plan(outerPlanState(ps), t, id, reason) &&
					add_stamp(t, heap, reason);
			}
		case T_Append:
			return collect_plan_children(((AppendState *) ps)->appendplans,
										 ((AppendState *) ps)->as_nplans,
										 t, id, reason);
		case T_MergeAppend:
			return collect_plan_children(((MergeAppendState *) ps)->mergeplans,
										 ((MergeAppendState *) ps)->ms_nplans,
										 t, id, reason);
		case T_NestLoop:
		case T_HashJoin:
		case T_MergeJoin:
			{
				const Join *j = (const Join *) p;

				if (sift_dimcache_unstable(j->joinqual))
				{
					*reason = DIMCACHE_UNSTABLE_EXPR;
					return false;
				}
				t->type_sensitive |= sift_dimcache_type_sensitive((Node *) j->joinqual, NULL);
				appendStringInfo(id, "|j:%d:%s", (int) j->jointype, nodeToString(j->joinqual));
				return collect_plan(outerPlanState(ps), t, id, reason) &&
					collect_plan(innerPlanState(ps), t, id, reason);
			}
		default:
			*reason = DIMCACHE_UNSUPPORTED_PLAN;
			return false;
	}
}

static bool
multi_readable(const SiftDimTry *t, const DimStamp *stamps, int nstamps)
{
	for (int i = 0; i < nstamps; i++)
	{
		Relation	index = index_open(stamps[i].index, NoLock);
		bool		ok = sift_jrnl_unchanged(t->stamps[i].heap, index, &stamps[i].stamp, t->snap);

		index_close(index, NoLock);
		if (!ok)
			return false;
	}
	return true;
}

static bool
multi_stamp(SiftDimTry *t)
{
	if (t->stamped)
		return true;
	for (int i = 0; i < t->nstamps; i++)
	{
		DimStamp   *s = &t->stamps[i];
		Relation	index = index_open(s->index, NoLock);
		bool		ok = sift_jrnl_take(s->heap, index, t->snap, &s->stamp) == SIFT_CONN_OK;

		index_close(index, NoLock);
		if (!ok)
			return false;
		s->stamped = true;
	}
	t->stamped = true;
	return true;
}

static SiftDimTry *
multi_try(PlanState *ps, const SiftAggXDim *xd, const SiftStarShape *sh, MemoryContext mcx, DimCacheRefuse *reason)
{
	SiftDimTry	t = {.mcx = mcx,.snap = ps->state->es_snapshot};
	StringInfoData id;
	SiftDimTry *out;

	initStringInfo(&id);
	appendStringInfo(&id, "m:%u:%d:%d:%d:%d%d%d%d:%u:%u:%u", GetUserId(), sh->mode, sh->nkeys, sh->npay,
					 sh->on, sh->lo_inc, sh->hi_inc, sh->sparse, sh->null_safe, sh->date_to_ts_mask, sh->dim_date_to_ts_mask);
	for (int k = 0; k < sh->nkeys; k++)
		appendStringInfo(&id, "|k:%d:%d", sh->kcls[k], xd->kcol[k]);
	for (int c = 0; c < sh->npay; c++)
		appendStringInfo(&id, "|p:%d:%d:%d", sh->pcls[c], sh->pwidth[c], xd->pcol[c]);
	if (!collect_plan(ps, &t, &id, reason) || t.nstamps == 0)
	{
		pfree(id.data);
		if (t.stamps != NULL)
			pfree(t.stamps);
		return NULL;
	}
	dimcache_init();
	t.expr_epoch = keyed_expr_epoch;
	t.type_epoch = dim_type_epoch;
	t.key = MemoryContextStrdup(mcx, id.data);
	out = MemoryContextAlloc(mcx, sizeof(t));
	pfree(id.data);
	*out = t;
	return out;
}

SiftDimTry *
sift_dimcache_try(PlanState *ps, const SiftAggXDim *xd, const SiftStarShape *sh, MemoryContext mcx)
{
	DimScan		s = {0};
	SiftDimTry	t = {.mcx = mcx};
	SiftDimTry *out;
	DimCacheRefuse reason = DIMCACHE_OK;

	if (xd->prow_ref != 0)
		return NULL;
	if (!sift_enable_dim_cache || (xd->nkeys == 0 && ps->plan->plan_rows <= 16.0))
		return NULL;
	if (!plain_scan(ps, &s))
		return multi_try(ps, xd, sh, mcx, &reason);
	if (sift_dimcache_unstable(s.filters) ||
		sift_dimcache_unstable(ps->plan->targetlist) || sift_dimcache_unstable(s.scan->plan->targetlist) ||
		!sift_dimcache_journal_try(&t, s.heap, ps->state->es_snapshot))
		return NULL;
	t.key = MemoryContextStrdup(mcx, identity(ps, &s, xd, sh, &t.type_sensitive));
	out = MemoryContextAlloc(mcx, sizeof(t));
	*out = t;
	return out;
}

DimEnt *
sift_dimcache_ent_find(const SiftDimTry *t)
{
	dlist_iter it;

	dlist_foreach(it, &entries)
	{
		DimEnt	   *e = dlist_container(DimEnt, all, it.cur);

		if (!e->dead && match_key(e, t->key))
			return e;
	}
	return NULL;
}

bool
sift_dimcache_find(SiftDimTry *t, uint64 budget, SiftStarDim *out)
{
	DimEnt	   *found = sift_dimcache_ent_find(t);
	DimPin	   *pin;
	bool		ok;

	if (found == NULL || sift_dimcache_expr_changed(found, t) || found->dim->bytes > budget || !sift_dimcache_same_storage(found, t))
	{
		if (t->nstamps > 0)
			(void) multi_stamp(t);
		else
			(void) sift_dimcache_journal_stamp(t);
		return false;
	}
	pin = sift_dimcache_ent_pin(found, t->mcx);
	ok = t->nstamps > 0 ? multi_readable(t, found->stamps, found->nstamps) : sift_dimcache_readable(t, &found->stamp);
	if (!ok || found->dead || sift_dimcache_expr_changed(found, t))
	{
		sift_dimcache_pin_release(pin);
		if (t->nstamps > 0)
			(void) multi_stamp(t);
		else
			(void) sift_dimcache_journal_stamp(t);
		return false;
	}
	*out = *found->dim;
	if (out->matched != NULL)
		out->matched = MemoryContextAllocZero(t->mcx, sift_star_matched_bytes(out));
	return true;
}

MemoryContext
sift_dimcache_read_cx(SiftDimTry *t)
{
	if (t->rcx == NULL)
		t->rcx = sift_cache_create_context_in(t->mcx, "sift cache dimension");
	return t->rcx;
}

DimEnt *
sift_dimcache_ent_new(const SiftDimTry *t)
{
	MemoryContext old = MemoryContextSwitchTo(t->rcx);
	DimEnt	   *e = palloc0(sizeof(DimEnt));

	e->key = pstrdup(t->key);
	if (t->nstamps > 0)
	{
		e->nstamps = t->nstamps;
		e->stamps = palloc0(t->nstamps * sizeof(DimStamp));
		for (int i = 0; i < t->nstamps; i++)
		{
			e->stamps[i] = t->stamps[i];
			e->stamps[i].heap = NULL;
			e->stamps[i].desc = CreateTupleDescCopyConstr(RelationGetDescr(t->stamps[i].heap));
		}
	}
	else
	{
		e->desc = CreateTupleDescCopyConstr(RelationGetDescr(t->heap));
		e->rel_hash = GetSysCacheHashValue1(RELOID, ObjectIdGetDatum(RelationGetRelid(t->heap)));
		e->index_hash = GetSysCacheHashValue1(RELOID, ObjectIdGetDatum(t->index));
		e->loc = t->heap->rd_locator;
		e->index = t->index;
		e->index_loc = t->index_loc;
		e->stamp = t->stamp;
	}
	e->cx = t->rcx;
	e->expr_epoch = t->expr_epoch;
	e->type_epoch = t->type_epoch;
	MemoryContextSwitchTo(old);
	return e;
}

bool
sift_dimcache_ent_publish(SiftDimTry *t, DimEnt *e)
{
	if (sift_dimcache_expr_changed(e, t) || !sift_cache_room(MemoryContextMemAllocated(e->cx, true)))
		return false;
	ent_retire(match_key, t->key);
	e->used = sift_cache_tick();
	sift_cache_adopt_in(e->cx, cache_cx);
	if (!sift_cache_commit())
	{
		sift_cache_adopt_in(e->cx, t->mcx);
		return false;
	}
	dlist_push_tail(&entries, &e->all);
	sift_lru_add(&eviction, &e->queue, false);
	return true;
}

bool
sift_dimcache_keep(SiftDimTry *t, const SiftStarDim *dim)
{
	DimEnt	   *e;
	bool		ok;

	if (!t->stamped)
		return false;
	ok = t->nstamps > 0 ? multi_readable(t, t->stamps, t->nstamps) : sift_dimcache_readable(t, &t->stamp);
	if (!ok)
		return false;
	e = sift_dimcache_ent_new(t);
	e->dim = MemoryContextAlloc(t->rcx, sizeof(SiftStarDim));
	*e->dim = *dim;
	if (!sift_dimcache_ent_publish(t, e))
		return false;
	sift_dimcache_ent_pin(e, t->mcx);
	return true;
}


uint64 sift_dimcache_expr_epoch(void) { return keyed_expr_epoch; }
uint64 sift_dimcache_type_epoch(void) { return dim_type_epoch; }
