/*
 * agg/dim_cache.c - the dimensions of a star join kept for the next statement (agg/dim_cache.h).
 */
#include "postgres.h"

#include "access/genam.h"
#include "access/tupdesc.h"
#include "miscadmin.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"
#include "storage/relfilelocator.h"
#include "utils/inval.h"
#include "utils/memutils.h"
#include "utils/rel.h"
#include "utils/relcache.h"
#include "utils/syscache.h"

#include "agg/dim_cache.h"
#include "agg/safety.h"
#include "agg/scan_src.h"
#include "col/am.h"
#include "col/am/conn_route.h"
#include "core/cachebudget.h"
#include "core/dispatch.h"

/* what a scan reads of a table: the table, the index it reads by (none: the heap), and the filters it applies to the rows it finds */
typedef struct DimScan
{
	Relation	heap;
	PlanState  *scan;
	Oid			indexid;
	List	   *filters;		/* the quals and index conditions of the plan, and the predicate of a partial index */
} DimScan;

typedef struct DimEnt
{
	char	   *key;
	uint32		rel_hash;		/* the syscache hash values of the pg_class rows of the table and of the index whose journal vouches for it */
	uint32		index_hash;
	RelFileLocator loc;
	Oid			index;
	RelFileLocator index_loc;
	TupleDesc	desc;			/* the columns, defaults and constraints of the table */
	SiftConnStamp stamp;
	SiftStarDim *dim;
	MemoryContext cx;			/* the table: the arrays of dim, this entry */
	uint64		used;
	int			pins;
	bool		dead;			/* its table or index changed under a statement that holds it: no statement finds it, the last to let go drops it */
	bool		stale;			/* the pg_class row of its table or index changed (a VACUUM's statistics too): found only while both keep their storage and the table its columns */
} DimEnt;

struct SiftDimTry
{
	MemoryContext mcx;			/* the statement's: the pins are released when it is reset */
	MemoryContext rcx;
	Snapshot	snap;
	Relation	heap;
	Oid			index;
	RelFileLocator index_loc;
	SiftConnStamp stamp;
	char	   *key;
};

typedef struct DimPin
{
	MemoryContextCallback cb;
	DimEnt	   *ent;
} DimPin;

static MemoryContext cache_cx;
static List *entries;

static void
ent_drop(DimEnt *e)
{
	entries = list_delete_ptr(entries, e);
	sift_cache_delete_context(e->cx);
}

typedef bool (*EntMatch) (const DimEnt *e, const void *arg);

/* the entries that match are no more found: those nobody holds go, the others when the last statement lets go */
static void
ent_retire(EntMatch match, const void *arg)
{
	for (bool again = true; again;)
	{
		again = false;
		foreach_ptr(DimEnt, e, entries)
		{
			if (e->dead || !match(e, arg))
				continue;
			e->dead = true;
			if (e->pins == 0)
			{
				ent_drop(e);
				again = true;
				break;
			}
		}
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
	foreach_ptr(DimEnt, e, entries)
		e->stale |= hash == 0 || e->rel_hash == hash || e->index_hash == hash;
}

/* the table and the index of the try are those of the entry, with the storage and the columns they had when it was kept */
static bool
same_storage(const DimEnt *e, const SiftDimTry *t)
{
	return RelFileLocatorEquals(e->loc, t->heap->rd_locator) && e->index == t->index &&
		(!e->stale || (RelFileLocatorEquals(e->index_loc, t->index_loc) && equalTupleDescs(e->desc, RelationGetDescr(t->heap))));
}

static DimEnt *
ent_unpinned_oldest(void)
{
	DimEnt	   *lru = NULL;

	foreach_ptr(DimEnt, e, entries)
		if (e->pins == 0 && (lru == NULL || e->used < lru->used))
			lru = e;
	return lru;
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

static void
pin_release(void *arg)
{
	DimPin	   *p = arg;

	if (p->ent == NULL)
		return;
	if (--p->ent->pins == 0 && p->ent->dead)
		ent_drop(p->ent);
	p->ent = NULL;
}

static DimPin *
ent_pin(DimEnt *e, MemoryContext mcx)
{
	DimPin	   *p = MemoryContextAlloc(mcx, sizeof(DimPin));

	e->pins++;
	e->used = sift_cache_tick();
	p->cb = (MemoryContextCallback) {pin_release, p, NULL};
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

/* a filter or a computed column that two statements may not read the same: a parameter, a sub-select, or a function that is not immutable */
static bool
unstable(List *filters)
{
	return unstable_walker((Node *) filters, NULL) || contain_mutable_functions((Node *) filters);
}

/* the index whose journal vouches for every change of the table (a partial index does not see the rows outside its predicate), locked; InvalidOid when there is none */
static Oid
journal_index(Relation heap)
{
	List	   *oids = RelationGetIndexList(heap);
	Oid			found = InvalidOid;

	foreach_oid(ioid, oids)
	{
		Relation	idx = index_open(ioid, AccessShareLock);

		if (!OidIsValid(found) && sift_index_ready(idx) && idx->rd_index->indisvalid && sift_col_is_index(idx) && RelationGetIndexPredicate(idx) == NIL && sift_jrnl_on(idx))
			found = ioid;
		index_close(idx, found == ioid ? NoLock : AccessShareLock);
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

/* the rows a table stands for: the table and the user, the plan's filters and index, and the columns it is read into (what a statement may find for it) */
static char *
identity(const PlanState *ps, const DimScan *s, const SiftAggXDim *xd, const SiftStarShape *sh)
{
	StringInfoData id;
	const Index scanrelid = ((const Scan *) s->scan->plan)->scanrelid;

	initStringInfo(&id);
	appendStringInfo(&id, "%u:%u:%u:%d:%d:%d:%d%d%d%d:%u:%u:%u", RelationGetRelid(s->heap), GetUserId(), s->indexid, sh->mode, sh->nkeys, sh->npay, sh->on, sh->lo_inc,
					 sh->hi_inc, sh->sparse, sh->null_safe, sh->date_to_ts_mask, sh->dim_date_to_ts_mask);
	for (int k = 0; k < sh->nkeys; k++)
		appendStringInfo(&id, "|%d:%s", sh->kcls[k], nodeToString(renumber_varno(scan_expr(ps, xd->kcol[k]), &scanrelid)));
	for (int c = 0; c < sh->npay; c++)
		appendStringInfo(&id, "|%d:%d:%s", sh->pcls[c], sh->pwidth[c], nodeToString(renumber_varno(scan_expr(ps, xd->pcol[c]), &scanrelid)));
	appendStringInfo(&id, "|%s", nodeToString(renumber_varno((Node *) s->filters, &scanrelid)));
	return id.data;
}

/* may a statement under the snapshot read what the stamp stands for: the journal vouches for the snapshot, no row was inserted and no key changed since (the count of the inserts
 * writes the records of this transaction held back, so it comes before the keys) */
static bool
readable(const SiftDimTry *t, const SiftConnStamp *stamp)
{
	Relation	index = index_open(t->index, NoLock);
	SiftConnKeys keys = {0};
	bool		ok = sift_jrnl_vouches(t->heap, index, stamp, t->snap) == SIFT_CONN_OK && sift_jrnl_inserted_rows(t->heap, index, stamp) == 0 &&
		sift_jrnl_changed(t->heap, index, stamp, t->snap, 0, &keys) == SIFT_CONN_OK;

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

SiftDimTry *
sift_dimcache_try(PlanState *ps, const SiftAggXDim *xd, const SiftStarShape *sh, MemoryContext mcx)
{
	DimScan		s = {0};
	SiftDimTry *t;
	Relation	index;
	Oid			ioid;
	bool		stamped;

	if (!plain_scan(ps, &s) || unstable(s.filters) || unstable(ps->plan->targetlist) || unstable(s.scan->plan->targetlist) ||
		agg_relid_has_rls(RelationGetRelid(s.heap)))
		return NULL;
	if (!OidIsValid(ioid = journal_index(s.heap)))
		return NULL;
	t = MemoryContextAllocZero(mcx, sizeof(SiftDimTry));
	t->mcx = mcx;
	t->snap = ps->state->es_snapshot;
	t->heap = s.heap;
	t->index = ioid;
	index = index_open(ioid, NoLock);
	t->index_loc = index->rd_locator;
	stamped = sift_jrnl_take(s.heap, index, t->snap, &t->stamp) == SIFT_CONN_OK;
	index_close(index, NoLock);
	if (!stamped)
	{
		pfree(t);
		return NULL;
	}
	t->key = MemoryContextStrdup(mcx, identity(ps, &s, xd, sh));
	return t;
}

bool
sift_dimcache_find(SiftDimTry *t, uint64 budget, SiftStarDim *out)
{
	DimEnt	   *found = NULL;
	DimPin	   *pin;

	foreach_ptr(DimEnt, e, entries)
		if (!e->dead && strcmp(e->key, t->key) == 0)
			found = e;
	if (found == NULL || found->dim->bytes > budget || !same_storage(found, t))
		return false;
	pin = ent_pin(found, t->mcx);
	if (!readable(t, &found->stamp) || found->dead)
	{
		pin_release(pin);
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
	t->rcx = sift_cache_create_context_in(t->mcx, "sift cache dimension");
	return t->rcx;
}

bool
sift_dimcache_keep(SiftDimTry *t, const SiftStarDim *dim)
{
	DimEnt	   *e;
	MemoryContext old;

	if (!readable(t, &t->stamp))
		return false;
	e = MemoryContextAllocZero(t->rcx, sizeof(DimEnt));
	e->key = MemoryContextStrdup(t->rcx, t->key);
	e->dim = MemoryContextAlloc(t->rcx, sizeof(SiftStarDim));
	*e->dim = *dim;
	old = MemoryContextSwitchTo(t->rcx);
	e->desc = CreateTupleDescCopyConstr(RelationGetDescr(t->heap));
	MemoryContextSwitchTo(old);
	if (!sift_cache_room(MemoryContextMemAllocated(t->rcx, true)))
		return false;
	if (cache_cx == NULL)
	{
		cache_cx = sift_cache_create_context("sift cache dimensions");
		sift_cache_register(&dimcache_kind);
		sift_syscache_register(RELOID, dimcache_inval, (Datum) 0);
	}
	e->rel_hash = GetSysCacheHashValue1(RELOID, ObjectIdGetDatum(RelationGetRelid(t->heap)));
	e->index_hash = GetSysCacheHashValue1(RELOID, ObjectIdGetDatum(t->index));
	e->loc = t->heap->rd_locator;
	e->index = t->index;
	e->index_loc = t->index_loc;
	e->stamp = t->stamp;
	e->cx = t->rcx;
	ent_retire(match_key, t->key);
	e->used = sift_cache_tick();
	old = MemoryContextSwitchTo(cache_cx);
	entries = lappend(entries, e);
	MemoryContextSwitchTo(old);
	PG_TRY();
	{
		sift_cache_adopt_in(t->rcx, cache_cx);
	}
	PG_CATCH();
	{
		entries = list_delete_ptr(entries, e);
		PG_RE_THROW();
	}
	PG_END_TRY();
	if (!sift_cache_commit())
	{
		entries = list_delete_ptr(entries, e);
		e->dead = true;
		sift_cache_adopt_in(e->cx, t->mcx);
		return false;
	}
	ent_pin(e, t->mcx);
	return true;
}
