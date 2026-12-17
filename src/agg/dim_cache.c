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

		e->stale |= hash == 0 || e->rel_hash == hash || e->index_hash == hash;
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

/* the table and the index of the try are those of the entry, with the storage and the columns they had when it was kept */
bool
sift_dimcache_same_storage(const DimEnt *e, const SiftDimTry *t)
{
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
		Relation	idx = index_open(ioid, AccessShareLock);

		if (!OidIsValid(found) && sift_jrnl_covers_rows(heap, idx))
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

SiftDimTry *
sift_dimcache_try(PlanState *ps, const SiftAggXDim *xd, const SiftStarShape *sh, MemoryContext mcx)
{
	DimScan		s = {0};
	SiftDimTry	t = {.mcx = mcx};
	SiftDimTry *out;

	if (xd->prow_ref != 0)
		return NULL;
	if (!sift_enable_dim_cache || (xd->nkeys == 0 && ps->plan->plan_rows <= 16.0) ||
		!plain_scan(ps, &s) || sift_dimcache_unstable(s.filters) ||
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

	if (found == NULL || sift_dimcache_expr_changed(found, t) || found->dim->bytes > budget || !sift_dimcache_same_storage(found, t))
	{
		(void) sift_dimcache_journal_stamp(t);
		return false;
	}
	pin = sift_dimcache_ent_pin(found, t->mcx);
	if (!sift_dimcache_readable(t, &found->stamp) || found->dead || sift_dimcache_expr_changed(found, t))
	{
		sift_dimcache_pin_release(pin);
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
	e->desc = CreateTupleDescCopyConstr(RelationGetDescr(t->heap));
	e->rel_hash = GetSysCacheHashValue1(RELOID, ObjectIdGetDatum(RelationGetRelid(t->heap)));
	e->index_hash = GetSysCacheHashValue1(RELOID, ObjectIdGetDatum(t->index));
	e->loc = t->heap->rd_locator;
	e->index = t->index;
	e->index_loc = t->index_loc;
	e->stamp = t->stamp;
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

	if (!t->stamped || !sift_dimcache_readable(t, &t->stamp))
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
