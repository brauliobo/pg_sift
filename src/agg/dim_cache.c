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
	HTAB	   *probes;
	uint64		expr_epoch;
	uint64		type_epoch;
	MemoryContext cx;			/* the table: the arrays of dim, this entry */
	uint64		used;
	dlist_node	queue, all;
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
	uint64		expr_epoch;
	uint64		type_epoch;
	bool		type_sensitive;
	bool		stamped;
};

typedef struct DimPin
{
	MemoryContextCallback cb;
	DimEnt	   *ent;
} DimPin;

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
}

static void
dim_type_inval(Datum arg, int cacheid, uint32 hash)
{
	dim_type_epoch++;
}

static bool
expr_changed(const DimEnt *e, const SiftDimTry *t)
{
	return e->expr_epoch != keyed_expr_epoch || (t->type_sensitive && e->type_epoch != dim_type_epoch);
}

/* the table and the index of the try are those of the entry, with the storage and the columns they had when it was kept */
static bool
same_storage(const DimEnt *e, const SiftDimTry *t)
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

static void
pin_release(void *arg)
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

static DimPin *
ent_pin(DimEnt *e, MemoryContext mcx)
{
	DimPin	   *p = MemoryContextAlloc(mcx, sizeof(DimPin));

	if (e->pins++ == 0)
		sift_lru_move(&eviction, &e->queue, true);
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

/* a filter or a computed column that two statements may not read the same: a parameter, a sub-select, or a session-dependent expression */
static bool
unstable(List *filters)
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

static bool
type_sensitive(Node *n, void *ctx)
{
	Oid			type;

	if (n == NULL)
		return false;
	switch (nodeTag(n))
	{
		case T_List:
			return expression_tree_walker(n, type_sensitive, ctx);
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
		expression_tree_walker(n, type_sensitive, ctx);
}

static char *
identity_expr(Node *expr, const Index *scanrelid, bool *uses_types)
{
	*uses_types |= type_sensitive(expr, NULL);
	return nodeToString(renumber_varno(expr, scanrelid));
}

/* the rows a table stands for: the table and the user, the plan's filters and index, and the columns it is read into (what a statement may find for it) */
static char *
identity(const PlanState *ps, const DimScan *s, const SiftAggXDim *xd, const SiftStarShape *sh, bool *uses_types)
{
	StringInfoData id;
	const Index scanrelid = ((const Scan *) s->scan->plan)->scanrelid;

	*uses_types = type_sensitive((Node *) s->filters, NULL);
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

static bool
readable(const SiftDimTry *t, const SiftConnStamp *stamp)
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

static bool
journal_try(SiftDimTry *t, Relation heap, Snapshot snap)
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

static bool
journal_stamp(SiftDimTry *t)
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
		!plain_scan(ps, &s) || unstable(s.filters) ||
		unstable(ps->plan->targetlist) || unstable(s.scan->plan->targetlist) ||
		!journal_try(&t, s.heap, ps->state->es_snapshot))
		return NULL;
	t.key = MemoryContextStrdup(mcx, identity(ps, &s, xd, sh, &t.type_sensitive));
	out = MemoryContextAlloc(mcx, sizeof(t));
	*out = t;
	return out;
}

static DimEnt *
ent_find(const SiftDimTry *t)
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
	DimEnt	   *found = ent_find(t);
	DimPin	   *pin;

	if (found == NULL || expr_changed(found, t) || found->dim->bytes > budget || !same_storage(found, t))
	{
		(void) journal_stamp(t);
		return false;
	}
	pin = ent_pin(found, t->mcx);
	if (!readable(t, &found->stamp) || found->dead || expr_changed(found, t))
	{
		pin_release(pin);
		(void) journal_stamp(t);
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

static DimEnt *
ent_new(const SiftDimTry *t)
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

static bool
ent_publish(SiftDimTry *t, DimEnt *e)
{
	if (expr_changed(e, t) || !sift_cache_room(MemoryContextMemAllocated(e->cx, true)))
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

	if (!t->stamped || !readable(t, &t->stamp))
		return false;
	e = ent_new(t);
	e->dim = MemoryContextAlloc(t->rcx, sizeof(SiftStarDim));
	*e->dim = *dim;
	if (!ent_publish(t, e))
		return false;
	ent_pin(e, t->mcx);
	return true;
}

typedef struct KeyedProbe
{
	MinimalTuple key;
	MinimalTuple row;
} KeyedProbe;

struct SiftKeyedDim
{
	SiftDimTry	t;
	NestLoopState *loop;
	List	   *wrappers;
	PlanState  *inner;
	DimEnt	   *ent;
	DimPin	   *pin;
	MemoryContext scratch;
	TupleTableSlot *key_slot;
	TupleTableSlot *hit_slot;
	MemoryContextCallback abort;
	bool		dirty;
};

static uint32
probe_hash(const void *key, Size size)
{
	const MinimalTuple t = *(MinimalTuple const *) key;

	return hash_bytes((const unsigned char *) t, t->t_len);
}

static int
probe_cmp(const void *a, const void *b, Size size)
{
	const MinimalTuple l = *(MinimalTuple const *) a;
	const MinimalTuple r = *(MinimalTuple const *) b;

	return l->t_len != r->t_len || memcmp(l, r, l->t_len) != 0;
}

static void
probe_abort(void *arg)
{
	SiftKeyedDim *k = arg;

	if (k->dirty && k->pin != NULL)
		k->ent->dead = true;
}

static bool
plain_node(const PlanState *ps)
{
	return ps->plan->qual == NIL && ps->plan->initPlan == NIL && ps->subPlan == NIL &&
		!ps->plan->parallel_aware && ps->chgParam == NULL;
}

static bool
keyed_outer(const Plan *p)
{
	while (IsA(p, Sort) || IsA(p, IncrementalSort) || IsA(p, Gather) || IsA(p, GatherMerge))
		p = outerPlan(p);
	return IsA(p, CustomScan) && ((const CustomScan *) p)->methods == &sift_agg_plan_methods;
}

static bool
keyed_shape(PlanState *ps, SiftKeyedDim *k, Relation *heap, Relation *btree)
{
	const NestLoop *nl;
	const Limit *lim;
	const Const *count;
	PlanState  *scan;
	const Plan *outer;
	Bitmapset  *params = NULL;

	while (IsA(ps, SubqueryScanState) && plain_node(ps))
	{
		if (expression_returns_set((Node *) ps->plan->targetlist))
			return false;
		k->wrappers = lcons(ps, k->wrappers);
		ps = ((SubqueryScanState *) ps)->subplan;
	}
	if (!IsA(ps, NestLoopState) || !plain_node(ps))
		return false;
	k->loop = (NestLoopState *) ps;
	nl = (const NestLoop *) ps->plan;
	k->inner = innerPlanState(ps);
	outer = outerPlanState(ps)->plan;
	if ((nl->join.jointype != JOIN_INNER && nl->join.jointype != JOIN_LEFT) ||
		nl->join.joinqual != NIL || nl->nestParams == NIL || !keyed_outer(outer) ||
		!IsA(k->inner, LimitState) || !plain_node(k->inner))
		return false;
	lim = (const Limit *) k->inner->plan;
	count = (const Const *) lim->limitCount;
	if (lim->limitOption != LIMIT_OPTION_COUNT || lim->limitOffset != NULL ||
		count == NULL || !IsA(count, Const) || count->constisnull || count->consttype != INT8OID ||
		DatumGetInt64(count->constvalue) != 1)
		return false;
	scan = outerPlanState(k->inner);
	if (scan->plan->initPlan != NIL || scan->subPlan != NIL || scan->plan->parallel_aware ||
		(!IsA(scan, IndexScanState) && !IsA(scan, IndexOnlyScanState)))
		return false;
	foreach_node(NestLoopParam, p, nl->nestParams)
	{
		if (p->paramval->varno != OUTER_VAR || p->paramval->varattno <= 0)
			return false;
		params = bms_add_member(params, p->paramno);
	}
	if (!bms_is_subset(k->inner->plan->allParam, params))
		return false;
	*heap = ((ScanState *) scan)->ss_currentRelation;
	*btree = IsA(scan, IndexScanState) ? ((IndexScanState *) scan)->iss_RelationDesc :
		((IndexOnlyScanState *) scan)->ioss_RelationDesc;
	return (*heap)->rd_rel->relkind == RELKIND_RELATION && (*heap)->rd_rel->relam == HEAP_TABLE_AM_OID &&
		(*btree)->rd_rel->relam == BTREE_AM_OID && (*btree)->rd_index->indisvalid &&
		!unstable(RelationGetIndexPredicate(*btree));
}

static void
keyed_slots(SiftKeyedDim *k)
{
	const List *params = ((const NestLoop *) k->loop->js.ps.plan)->nestParams;
	TupleDesc	desc = CreateTemplateTupleDesc(list_length(params));
	bool		fixed;
	const TupleTableSlotOps *ops = ExecGetResultSlotOps(k->inner, &fixed);

	foreach_node(NestLoopParam, p, params)
	{
		const Var  *v = p->paramval;

		TupleDescInitEntry(desc, foreach_current_index(p) + 1, NULL, v->vartype, v->vartypmod, 0);
	}
	sift_tupdesc_finalize(desc);
	k->key_slot = MakeSingleTupleTableSlot(desc, &TTSOpsVirtual);
	/* The loop projection may specialize attribute fetches for the inner slot's ops. */
	k->hit_slot = MakeSingleTupleTableSlot(CreateTupleDescCopy(ExecGetResultType(k->inner)), ops != NULL ? ops : &TTSOpsVirtual);
}

static bool
keyed_open(PlanState *ps, SiftKeyedDim *k)
{
	Relation	heap;
	Relation	btree;
	DimEnt	   *e;
	char	   *sig;

	if (!keyed_shape(ps, k, &heap, &btree) || !journal_try(&k->t, heap, ps->state->es_snapshot))
		return false;
	sig = sift_dimcache_keyed_identity(outerPlanState(k->inner), ((const NestLoop *) k->loop->js.ps.plan)->nestParams);
	if (sig == NULL)
		return false;
	k->t.key = psprintf("%s:%u:%u:%u", sig, btree->rd_locator.spcOid, btree->rd_locator.dbOid, btree->rd_locator.relNumber);
	e = ent_find(&k->t);
	if (e != NULL && e->pins != 0)
		return false;
	if (e != NULL)
	{
		k->pin = ent_pin(e, k->t.mcx);
		if (expr_changed(e, &k->t) || !same_storage(e, &k->t) || !readable(&k->t, &e->stamp))
		{
			e->dead = true;
			pin_release(k->pin);
			k->pin = NULL;
			e = NULL;
		}
	}
	if (e != NULL && !sift_cache_room(0))
		return false;
	if (e == NULL)
	{
		HASHCTL		ctl = {.keysize = sizeof(MinimalTuple),.entrysize = sizeof(KeyedProbe),
			.hash = probe_hash,.match = probe_cmp};

		if (!journal_stamp(&k->t) || !readable(&k->t, &k->t.stamp))
			return false;
		ctl.hcxt = sift_dimcache_read_cx(&k->t);
		e = ent_new(&k->t);
		e->probes = hash_create("sift keyed dimension probes", 32, &ctl, HASH_ELEM | HASH_FUNCTION | HASH_COMPARE | HASH_CONTEXT);
	}
	k->ent = e;
	k->abort = (MemoryContextCallback) {probe_abort, k, NULL};
	MemoryContextRegisterResetCallback(k->t.mcx, &k->abort);
	k->scratch = AllocSetContextCreate(k->t.mcx, "sift keyed dimension tuple", ALLOCSET_SMALL_SIZES);
	keyed_slots(k);
	return true;
}

SiftKeyedDim *
sift_dimcache_keyed_open(PlanState *ps, MemoryContext parent)
{
	MemoryContext cx;
	MemoryContext old;
	SiftKeyedDim *k;
	bool		ok;

	if (!sift_enable_dim_cache || (!IsA(ps, NestLoopState) && !IsA(ps, SubqueryScanState)) ||
		sift_cache_limit_bytes() == 0 || ps->state->es_epq_active != NULL ||
		!ScanDirectionIsForward(ps->state->es_direction))
		return NULL;
	cx = AllocSetContextCreate(parent, "sift keyed dimension read", ALLOCSET_SMALL_SIZES);
	old = MemoryContextSwitchTo(cx);
	k = palloc0(sizeof(SiftKeyedDim));
	k->t.mcx = cx;
	k->t.type_sensitive = true;
	ok = keyed_open(ps, k);
	MemoryContextSwitchTo(old);
	if (ok)
		return k;
	MemoryContextDelete(cx);
	return NULL;
}

static MinimalTuple
flat_tuple(TupleTableSlot *slot)
{
	TupleDesc	desc = slot->tts_tupleDescriptor;
	Datum	   *values = palloc_array(Datum, desc->natts);

	for (int a = 0; a < desc->natts; a++)
		values[a] = !slot->tts_isnull[a] && TupleDescAttr(desc, a)->attlen == -1 ?
			PointerGetDatum(PG_DETOAST_DATUM(slot->tts_values[a])) : slot->tts_values[a];
	return sift_form_minimal_tuple(desc, values, slot->tts_isnull);
}

static void
keep_probe(SiftKeyedDim *k, MinimalTuple key, TupleTableSlot *slot)
{
	DimEnt	   *e = k->ent;
	const Size	before = MemoryContextMemAllocated(e->cx, true);
	const Size	limit = sift_cache_limit_bytes();
	MemoryContext old = MemoryContextSwitchTo(k->scratch);
	MinimalTuple row = NULL;
	KeyedProbe *probe;

	if (!TupIsNull(slot))
	{
		slot_getallattrs(slot);
		row = flat_tuple(slot);
	}
	if (key->t_len + (row == NULL ? 0 : row->t_len) <= limit && before <= limit)
	{
		k->dirty = true;
		probe = hash_search(e->probes, &key, HASH_ENTER, NULL);
		probe->key = memcpy(MemoryContextAlloc(e->cx, key->t_len), key, key->t_len);
		probe->row = row == NULL ? NULL : memcpy(MemoryContextAlloc(e->cx, row->t_len), row, row->t_len);
		if (before != MemoryContextMemAllocated(e->cx, true))
		{
			if (k->pin != NULL)
				sift_cache_resync_context(e->cx);
			e->dead = k->pin != NULL ? !sift_cache_commit() : MemoryContextMemAllocated(e->cx, true) > limit;
		}
	}
	MemoryContextSwitchTo(old);
}

static TupleTableSlot *
keyed_probe(SiftKeyedDim *k, TupleTableSlot *outer)
{
	const List *params = ((const NestLoop *) k->loop->js.ps.plan)->nestParams;
	MemoryContext old;
	MinimalTuple key;
	KeyedProbe *probe;
	TupleTableSlot *slot;

	MemoryContextReset(k->scratch);
	foreach_node(NestLoopParam, p, params)
	{
		const int	i = foreach_current_index(p);

		k->key_slot->tts_values[i] = slot_getattr(outer, p->paramval->varattno, &k->key_slot->tts_isnull[i]);
	}
	old = MemoryContextSwitchTo(k->scratch);
	key = flat_tuple(k->key_slot);
	probe = hash_search(k->ent->probes, &key, HASH_FIND, NULL);
	MemoryContextSwitchTo(old);
	if (probe != NULL)
	{
		if (probe->row == NULL)
			return NULL;
		ExecForceStoreMinimalTuple(probe->row, k->hit_slot, false);
		return k->hit_slot;
	}
	foreach_node(NestLoopParam, p, params)
	{
		const int	i = foreach_current_index(p);
		ParamExecData *param = &k->inner->state->es_param_exec_vals[p->paramno];

		param->value = k->key_slot->tts_values[i];
		param->isnull = k->key_slot->tts_isnull[i];
		k->inner->chgParam = bms_add_member(k->inner->chgParam, p->paramno);
	}
	ExecReScan(k->inner);
	slot = ExecProcNode(k->inner);
	if (!k->ent->dead)
		keep_probe(k, key, slot);
	return slot;
}

static TupleTableSlot *
keyed_next(SiftKeyedDim *k)
{
	PlanState  *loop = &k->loop->js.ps;
	ExprContext *ec = loop->ps_ExprContext;
	TupleTableSlot *slot;

	for (;;)
	{
		CHECK_FOR_INTERRUPTS();
		ResetExprContext(ec);
		ExecClearTuple(k->hit_slot);
		ec->ecxt_outertuple = ExecProcNode(outerPlanState(loop));
		if (TupIsNull(ec->ecxt_outertuple))
			return NULL;
		slot = keyed_probe(k, ec->ecxt_outertuple);
		if (!TupIsNull(slot))
			break;
		if (k->loop->nl_NullInnerTupleSlot != NULL)
		{
			slot = k->loop->nl_NullInnerTupleSlot;
			break;
		}
	}
	ec->ecxt_innertuple = slot;
	slot = ExecProject(loop->ps_ProjInfo);
	return slot;
}

TupleTableSlot *
sift_dimcache_keyed_next(SiftKeyedDim *k)
{
	PlanState  *loop = &k->loop->js.ps;
	TupleTableSlot *slot;

	foreach_ptr(PlanState, wrapper, k->wrappers)
		if (wrapper->instrument != NULL)
			InstrStartNode(wrapper->instrument);
	if (loop->instrument != NULL)
		InstrStartNode(loop->instrument);
	slot = keyed_next(k);
	if (loop->instrument != NULL)
		InstrStopNode(loop->instrument, TupIsNull(slot) ? 0 : 1);
	foreach_ptr(PlanState, wrapper, k->wrappers)
	{
		ResetExprContext(wrapper->ps_ExprContext);
		if (!TupIsNull(slot) && wrapper->ps_ProjInfo != NULL)
		{
			wrapper->ps_ExprContext->ecxt_scantuple = slot;
			slot = ExecProject(wrapper->ps_ProjInfo);
		}
		if (wrapper->instrument != NULL)
			InstrStopNode(wrapper->instrument, TupIsNull(slot) ? 0 : 1);
	}
	return slot;
}

void
sift_dimcache_keyed_close(SiftKeyedDim *k)
{
	DimEnt	   *e = k->ent;

	ExecDropSingleTupleTableSlot(k->hit_slot);
	ExecDropSingleTupleTableSlot(k->key_slot);
	if (k->dirty && !e->dead)
	{
		if (expr_changed(e, &k->t) || !readable(&k->t, &e->stamp))
			e->dead = true;
		else if (k->pin == NULL)
			(void) ent_publish(&k->t, e);
	}
	k->dirty = false;
	sift_cache_delete_context(k->t.mcx);
}
