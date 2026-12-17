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

#define KEYED_DIM_DSM_NAME		"sift_keyed_dim_1"
#define KEYED_DIM_TRANCHE		"SiftKeyedDim"
#define KEYED_SCOPE_SETS		64U
#define KEYED_SCOPE_WAYS		8U
#define KEYED_PROBE_SHARD_CAP	512U	/* 64 shards: 32 768 cached probes (~19 MB max) */
#define KEYED_INLINE_CAP		512U

typedef struct ShmKeyedScopeKey
{
	uint64		sig_h1;
	uint64		sig_h2;
	RelFileLocator heap_loc;
	RelFileLocator btree_loc;
	RelFileLocator index_loc;
} ShmKeyedScopeKey;

typedef struct ShmKeyedScope
{
	bool		used;
	ShmKeyedScopeKey key;
	uint64		gen;
	uint64		expr_epoch;
	uint64		type_epoch;
	SiftConnStamp stamp;
	uint64		last_used;
} ShmKeyedScope;

typedef struct ShmKeyedProbeKey
{
	uint64		gen;
	uint64		key_h1;
	uint64		key_h2;
	uint32		key_len;
} ShmKeyedProbeKey;

typedef struct ShmKeyedProbeVal
{
	uint16		key_len;
	uint16		row_len;
	uint8		has_row;
	uint8		pad[3];
	char		data[KEYED_INLINE_CAP];
} ShmKeyedProbeVal;

typedef struct KeyedDimShm
{
	dsa_handle	area_handle;	/* mirror of probes.dsa.handle at offset 0 for DIR_WARM_DSA reaping */
	int			tranche;
	pg_atomic_uint64 next_gen;
	pg_atomic_uint64 expr_epoch;
	pg_atomic_uint64 type_epoch;
	pg_atomic_uint64 scope_tick;
	LWLock		scope_lock;
	ShmKeyedScope scopes[KEYED_SCOPE_SETS][KEYED_SCOPE_WAYS];
	SiftShmDHashCtrl probes;
} KeyedDimShm;

static MemoryContext cache_cx;
static SiftPinLru eviction;
static dlist_head entries = DLIST_STATIC_INIT(entries);
static uint64 keyed_expr_epoch;
static uint64 dim_type_epoch;
static KeyedDimShm *keyed_shm_ctrl;
static SiftShmDHashLocal keyed_probes_loc;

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
	if (keyed_shm_ctrl != NULL)
		pg_atomic_fetch_add_u64(&keyed_shm_ctrl->expr_epoch, 1);
}

static void
dim_type_inval(Datum arg, int cacheid, uint32 hash)
{
	dim_type_epoch++;
	if (keyed_shm_ctrl != NULL)
		pg_atomic_fetch_add_u64(&keyed_shm_ctrl->type_epoch, 1);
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
	bool		is_new;
} KeyedProbe;

struct SiftKeyedDim
{
	SiftDimTry	t;
	NestLoopState *loop;
	List	   *wrappers;
	PlanState  *inner;
	DimEnt	   *ent;
	DimPin	   *pin;
	HTAB	   *local_probes;
	MemoryContext scratch;
	TupleTableSlot *key_slot;
	TupleTableSlot *hit_slot;
	MemoryContextCallback abort;
	uint64		shm_gen;
	uint64		shm_expr_epoch;
	uint64		shm_type_epoch;
	SiftConnStamp shm_stamp;
	uint32		new_probes;
	bool		shm_active;
	bool		dirty;
};

static KeyedDimShm *
keyed_shm_base(void *raw)
{
	return (KeyedDimShm *) TYPEALIGN(PG_CACHE_LINE_SIZE, raw);
}

static void
keyed_shm_init(SIFT_DSM_INIT_ARGS)
{
	KeyedDimShm *s = keyed_shm_base(ptr);

	memset(s, 0, sizeof(*s));
	s->area_handle = DSA_HANDLE_INVALID;
	s->tranche = sift_tranche_new(KEYED_DIM_TRANCHE);
	pg_atomic_init_u64(&s->next_gen, 0);
	pg_atomic_init_u64(&s->expr_epoch, 1);
	pg_atomic_init_u64(&s->type_epoch, 1);
	pg_atomic_init_u64(&s->scope_tick, 0);
	LWLockInitialize(&s->scope_lock, s->tranche);
	sift_shm_dhash_ctrl_init(&s->probes, s->tranche, sizeof(ShmKeyedProbeKey), sizeof(ShmKeyedProbeVal));
}

static bool
keyed_shm_attach(bool create)
{
	bool		was_null;

	if (keyed_shm_ctrl == NULL)
	{
		/* MEM[MEM-SHM-29]: DSM/DSA shared keyed dimension probe cache sift_keyed_dim_1 */
		void	   *raw = sift_dsm_try_warm(KEYED_DIM_DSM_NAME, sizeof(KeyedDimShm) + PG_CACHE_LINE_SIZE,
											keyed_shm_init, true);

		if (raw == NULL)
			return false;
		keyed_shm_ctrl = keyed_shm_base(raw);
		sift_tranche_register(keyed_shm_ctrl->tranche, KEYED_DIM_TRANCHE);
	}
	was_null = keyed_probes_loc.area == NULL;
	if (!sift_shm_dhash_attach(&keyed_probes_loc, &keyed_shm_ctrl->probes, create, "sift cache keyed dim probes"))
		return false;
	if (was_null)
	{
		LWLockAcquire(&keyed_shm_ctrl->probes.dsa.lock, LW_EXCLUSIVE);
		if (keyed_shm_ctrl->area_handle == DSA_HANDLE_INVALID)
			keyed_shm_ctrl->area_handle = keyed_shm_ctrl->probes.dsa.handle;
		LWLockRelease(&keyed_shm_ctrl->probes.dsa.lock);
	}
	return true;
}

static void
keyed_scope_key(const char *sig, Relation heap, Relation btree, RelFileLocator index_loc, ShmKeyedScopeKey *out)
{
	TupleDesc	desc = RelationGetDescr(heap);
	size_t		slen = strlen(sig);
	uint64		h1 = hash_bytes_extended((const unsigned char *) sig, slen, 0);
	uint64		h2 = hash_bytes_extended((const unsigned char *) sig, slen, SIFT_FIB64);

	h1 = sift_fold64(h1, ((uint64) desc->natts << 32) | (uint32) desc->tdtypeid);
	h2 = sift_fold64(h2, ((uint64) (uint32) desc->tdtypmod << 32) | (uint32) (desc->constr != NULL ? desc->constr->num_defval : 0));
	for (int i = 0; i < desc->natts; i++)
	{
		Form_pg_attribute a = TupleDescAttr(desc, i);
		uint64		w1 = ((uint64) a->atttypid << 32) | (uint32) a->atttypmod;
		uint64		w2 = ((uint64) a->attcollation << 16) |
			((uint64) (a->attnotnull ? 1 : 0)) |
			((uint64) (a->attisdropped ? 2 : 0)) |
			((uint64) (a->atthasdef ? 4 : 0)) |
			((uint64) (a->atthasmissing ? 8 : 0)) |
			((uint64) (unsigned char) a->attgenerated << 4) |
			((uint64) (unsigned char) a->attidentity << 12);

		h1 = sift_fold64(h1, w1);
		h2 = sift_fold64(h2, w2);
	}
	memset(out, 0, sizeof(*out));
	out->sig_h1 = sift_fmix64(h1);
	out->sig_h2 = sift_fmix64(h2);
	out->heap_loc = heap->rd_locator;
	out->btree_loc = btree->rd_locator;
	out->index_loc = index_loc;
}

static inline uint32
keyed_scope_set(const ShmKeyedScopeKey *k)
{
	uint64		h = sift_fold64(k->sig_h1, k->sig_h2);

	h = sift_fold64(h, ((uint64) k->btree_loc.dbOid << 32) | k->btree_loc.relNumber);
	h = sift_fold64(h, ((uint64) k->heap_loc.spcOid << 32) | k->heap_loc.relNumber);
	return (uint32) (sift_fmix64(h) & (KEYED_SCOPE_SETS - 1));
}

static inline bool
keyed_scope_eq(const ShmKeyedScopeKey *a, const ShmKeyedScopeKey *b)
{
	return a->sig_h1 == b->sig_h1 && a->sig_h2 == b->sig_h2 &&
		RelFileLocatorEquals(a->heap_loc, b->heap_loc) &&
		RelFileLocatorEquals(a->btree_loc, b->btree_loc) &&
		RelFileLocatorEquals(a->index_loc, b->index_loc);
}

static inline void
keyed_probe_key(uint64 gen, MinimalTuple key, ShmKeyedProbeKey *out, uint64 *hash_out)
{
	uint64		h1 = hash_bytes_extended((const unsigned char *) key, key->t_len, 0);
	uint64		h2 = hash_bytes_extended((const unsigned char *) key, key->t_len, SIFT_FIB64);

	memset(out, 0, sizeof(*out));
	out->gen = gen;
	out->key_h1 = h1;
	out->key_h2 = h2;
	out->key_len = key->t_len;
	*hash_out = sift_fmix64(sift_fold64(sift_fold64(gen, h1), h2));
}

static void
keyed_probe_store(void *val, bool created, void *arg)
{
	const ShmKeyedProbeVal *src = (const ShmKeyedProbeVal *) arg;

	if (!created)
		return;
	memcpy(val, src, offsetof(ShmKeyedProbeVal, data) + src->key_len + src->row_len);
}

static uint32 probe_hash(const void *key, Size size);
static int probe_cmp(const void *a, const void *b, Size size);

static bool
custom_type_oid(Oid type)
{
	return type >= FirstNormalObjectId || type == RECORDOID || type == RECORDARRAYOID;
}

static bool
custom_type_walker(Node *n, void *ctx)
{
	if (n == NULL)
		return false;
	switch (nodeTag(n))
	{
		case T_List:
		case T_TargetEntry:
		case T_BoolExpr:
		case T_NullTest:
		case T_BooleanTest:
		case T_CoalesceExpr:
		case T_CaseExpr:
		case T_CaseWhen:
		case T_ArrayExpr:
		case T_RelabelType:
		case T_FuncExpr:
		case T_OpExpr:
		case T_ScalarArrayOpExpr:
		case T_Var:
		case T_Const:
		case T_Param:
			break;
		default:
			return true;
	}
	if (!IsA(n, List) && !IsA(n, TargetEntry) && !IsA(n, CaseWhen) && custom_type_oid(exprType(n)))
		return true;
	return expression_tree_walker(n, custom_type_walker, ctx);
}

static bool
keyed_is_type_sensitive(const SiftKeyedDim *k, Relation heap, Relation btree)
{
	const Plan *scan = outerPlanState(k->inner)->plan;
	TupleDesc	desc = RelationGetDescr(heap);

	for (int i = 0; i < desc->natts; i++)
		if (!TupleDescAttr(desc, i)->attisdropped && custom_type_oid(TupleDescAttr(desc, i)->atttypid))
			return true;
	if (custom_type_walker((Node *) scan->targetlist, NULL) ||
		custom_type_walker((Node *) scan->qual, NULL) ||
		custom_type_walker((Node *) RelationGetIndexPredicate(btree), NULL))
		return true;
	if (IsA(scan, IndexScan))
	{
		const IndexScan *ix = (const IndexScan *) scan;

		return custom_type_walker((Node *) ix->indexqual, NULL) ||
			custom_type_walker((Node *) ix->indexorderby, NULL);
	}
	if (IsA(scan, IndexOnlyScan))
	{
		const IndexOnlyScan *ix = (const IndexOnlyScan *) scan;

		return custom_type_walker((Node *) ix->indexqual, NULL) ||
			custom_type_walker((Node *) ix->recheckqual, NULL) ||
			custom_type_walker((Node *) ix->indexorderby, NULL) ||
			custom_type_walker((Node *) ix->indextlist, NULL);
	}
	return true;
}

static bool
keyed_shm_open(SiftKeyedDim *k, const char *sig, Relation heap, Relation btree, bool *shm_ready)
{
	ShmKeyedScopeKey skey;
	uint32		set;
	uint64		cur_expr;
	uint64		cur_type;
	uint64		found_gen = 0;
	uint64		stale_gen = 0;
	SiftConnStamp found_stamp = {0};
	bool		found = false;
	HASHCTL		ctl = {.keysize = sizeof(MinimalTuple),.entrysize = sizeof(KeyedProbe),
		.hash = probe_hash,.match = probe_cmp,.hcxt = k->t.mcx};

	*shm_ready = false;
	if (!keyed_shm_attach(true))
		return false;
	*shm_ready = true;
	k->t.type_sensitive = keyed_is_type_sensitive(k, heap, btree);
	keyed_scope_key(sig, heap, btree, k->t.index_loc, &skey);
	set = keyed_scope_set(&skey);
	cur_expr = pg_atomic_read_u64(&keyed_shm_ctrl->expr_epoch);
	cur_type = pg_atomic_read_u64(&keyed_shm_ctrl->type_epoch);

	LWLockAcquire(&keyed_shm_ctrl->scope_lock, LW_SHARED);
	for (uint32 w = 0; w < KEYED_SCOPE_WAYS; w++)
	{
		ShmKeyedScope *sc = &keyed_shm_ctrl->scopes[set][w];

		if (sc->used && keyed_scope_eq(&sc->key, &skey))
		{
			if (sc->expr_epoch == cur_expr && (!k->t.type_sensitive || sc->type_epoch == cur_type))
			{
				found = true;
				found_gen = sc->gen;
				found_stamp = sc->stamp;
			}
			break;
		}
	}
	LWLockRelease(&keyed_shm_ctrl->scope_lock);

	if (!(found && readable(&k->t, &found_stamp)))
	{
		stale_gen = found_gen;

		/* Not found or stale: take a fresh stamp and ensure our snapshot is clean. */
		if (!journal_stamp(&k->t) || !readable(&k->t, &k->t.stamp))
			return false;

		for (;;)
		{
			uint32		victim = 0;
			uint64		oldest = UINT64_MAX;
			int			match = -1;
			uint64		raced_gen = 0;
			SiftConnStamp raced_stamp = {0};
			bool		check_raced = false;

			LWLockAcquire(&keyed_shm_ctrl->scope_lock, LW_EXCLUSIVE);
			for (uint32 w = 0; w < KEYED_SCOPE_WAYS; w++)
			{
				ShmKeyedScope *sc = &keyed_shm_ctrl->scopes[set][w];

				if (sc->used && keyed_scope_eq(&sc->key, &skey))
				{
					match = (int) w;
					break;
				}
				if (!sc->used)
				{
					victim = w;
					oldest = 0;
				}
				else if (sc->last_used < oldest)
				{
					victim = w;
					oldest = sc->last_used;
				}
			}
			if (match >= 0)
			{
				ShmKeyedScope *sc = &keyed_shm_ctrl->scopes[set][match];

				if (sc->expr_epoch == cur_expr && (!k->t.type_sensitive || sc->type_epoch == cur_type) &&
					sc->gen != stale_gen)
				{
					raced_gen = sc->gen;
					raced_stamp = sc->stamp;
					check_raced = true;
				}
				else
				{
					sc->gen = pg_atomic_add_fetch_u64(&keyed_shm_ctrl->next_gen, 1);
					sc->expr_epoch = cur_expr;
					sc->type_epoch = cur_type;
					sc->stamp = k->t.stamp;
					sc->last_used = pg_atomic_add_fetch_u64(&keyed_shm_ctrl->scope_tick, 1);
					found_gen = sc->gen;
					found_stamp = sc->stamp;
				}
			}
			else
			{
				ShmKeyedScope *sc = &keyed_shm_ctrl->scopes[set][victim];

				sc->used = true;
				sc->key = skey;
				sc->gen = pg_atomic_add_fetch_u64(&keyed_shm_ctrl->next_gen, 1);
				sc->expr_epoch = cur_expr;
				sc->type_epoch = cur_type;
				sc->stamp = k->t.stamp;
				sc->last_used = pg_atomic_add_fetch_u64(&keyed_shm_ctrl->scope_tick, 1);
				found_gen = sc->gen;
				found_stamp = sc->stamp;
			}
			LWLockRelease(&keyed_shm_ctrl->scope_lock);

			if (!check_raced)
				break;
			if (readable(&k->t, &raced_stamp))
			{
				found_gen = raced_gen;
				found_stamp = raced_stamp;
				break;
			}
			stale_gen = raced_gen;
		}
	}

	k->shm_active = true;
	k->shm_gen = found_gen;
	k->shm_stamp = found_stamp;
	k->shm_expr_epoch = cur_expr;
	k->shm_type_epoch = cur_type;
	k->local_probes = hash_create("sift keyed dimension local probes", 32, &ctl,
								  HASH_ELEM | HASH_FUNCTION | HASH_COMPARE | HASH_CONTEXT);
	return true;
}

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
	bool		shm_ready = false;

	if (!keyed_shape(ps, k, &heap, &btree) || !journal_try(&k->t, heap, ps->state->es_snapshot))
		return false;
	sig = sift_dimcache_keyed_identity(outerPlanState(k->inner), ((const NestLoop *) k->loop->js.ps.plan)->nestParams);
	if (sig == NULL)
		return false;
	if (keyed_shm_open(k, sig, heap, btree, &shm_ready))
	{
		k->scratch = AllocSetContextCreate(k->t.mcx, "sift keyed dimension tuple", ALLOCSET_SMALL_SIZES);
		keyed_slots(k);
		return true;
	}
	if (shm_ready)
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
keep_probe_local(SiftKeyedDim *k, MinimalTuple key, MinimalTuple row, bool is_new)
{
	const Size	limit = sift_cache_limit_bytes();
	const Size	used = MemoryContextMemAllocated(k->t.mcx, true);
	KeyedProbe *probe;

	if (key->t_len + (row == NULL ? 0 : row->t_len) > limit || used > limit)
		return;
	probe = hash_search(k->local_probes, &key, HASH_ENTER, NULL);
	probe->key = memcpy(MemoryContextAlloc(k->t.mcx, key->t_len), key, key->t_len);
	probe->row = row == NULL ? NULL : memcpy(MemoryContextAlloc(k->t.mcx, row->t_len), row, row->t_len);
	probe->is_new = is_new;
	if (is_new)
		k->new_probes++;
}

static void
keep_probe(SiftKeyedDim *k, MinimalTuple key, TupleTableSlot *slot)
{
	MemoryContext old = MemoryContextSwitchTo(k->scratch);
	MinimalTuple row = NULL;

	if (!TupIsNull(slot))
	{
		slot_getallattrs(slot);
		row = flat_tuple(slot);
	}
	if (k->shm_active)
	{
		keep_probe_local(k, key, row, true);
		MemoryContextSwitchTo(old);
		return;
	}
	{
		DimEnt	   *e = k->ent;
		const Size	before = MemoryContextMemAllocated(e->cx, true);
		const Size	limit = sift_cache_limit_bytes();
		KeyedProbe *probe;

		if (key->t_len + (row == NULL ? 0 : row->t_len) <= limit && before <= limit)
		{
			k->dirty = true;
			probe = hash_search(e->probes, &key, HASH_ENTER, NULL);
			probe->key = memcpy(MemoryContextAlloc(e->cx, key->t_len), key, key->t_len);
			probe->row = row == NULL ? NULL : memcpy(MemoryContextAlloc(e->cx, row->t_len), row, row->t_len);
			probe->is_new = false;
			if (before != MemoryContextMemAllocated(e->cx, true))
			{
				if (k->pin != NULL)
					sift_cache_resync_context(e->cx);
				e->dead = k->pin != NULL ? !sift_cache_commit() : MemoryContextMemAllocated(e->cx, true) > limit;
			}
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
	probe = hash_search(k->shm_active ? k->local_probes : k->ent->probes, &key, HASH_FIND, NULL);
	MemoryContextSwitchTo(old);
	if (probe != NULL)
	{
		if (probe->row == NULL)
			return NULL;
		ExecForceStoreMinimalTuple(probe->row, k->hit_slot, false);
		return k->hit_slot;
	}
	if (k->shm_active && key->t_len <= KEYED_INLINE_CAP)
	{
		ShmKeyedProbeKey pkey;
		ShmKeyedProbeVal pval;
		uint64		phash;

		keyed_probe_key(k->shm_gen, key, &pkey, &phash);
		if (sift_shm_dhash_lookup_copy(&keyed_probes_loc, &pkey, phash, &pval) &&
			pval.key_len == key->t_len &&
			pval.key_len + pval.row_len <= KEYED_INLINE_CAP &&
			memcmp(pval.data, key, key->t_len) == 0)
		{
			MinimalTuple row = NULL;

			if (pval.has_row && pval.row_len > 0)
				row = memcpy(MemoryContextAlloc(k->scratch, pval.row_len),
							 pval.data + pval.key_len, pval.row_len);
			keep_probe_local(k, key, row, false);
			if (row == NULL)
				return NULL;
			ExecForceStoreMinimalTuple(row, k->hit_slot, false);
			return k->hit_slot;
		}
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
	if (k->shm_active || !k->ent->dead)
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

static void
keyed_shm_publish(SiftKeyedDim *k)
{
	HASH_SEQ_STATUS status;
	KeyedProbe *probe;

	if (k->new_probes == 0 || keyed_shm_ctrl == NULL || keyed_probes_loc.area == NULL)
		return;
	if (pg_atomic_read_u64(&keyed_shm_ctrl->expr_epoch) != k->shm_expr_epoch ||
		(k->t.type_sensitive && pg_atomic_read_u64(&keyed_shm_ctrl->type_epoch) != k->shm_type_epoch) ||
		k->t.expr_epoch != keyed_expr_epoch ||
		(k->t.type_sensitive && k->t.type_epoch != dim_type_epoch) ||
		!readable(&k->t, &k->shm_stamp) ||
		sift_shm_mem_pressure(0) == SIFT_ADMIT_DENY)
		return;
	hash_seq_init(&status, k->local_probes);
	while ((probe = (KeyedProbe *) hash_seq_search(&status)) != NULL)
	{
		uint32		klen;
		uint32		rlen;
		ShmKeyedProbeKey pkey;
		ShmKeyedProbeVal pval;
		uint64		phash;

		if (!probe->is_new)
			continue;
		klen = probe->key->t_len;
		rlen = probe->row != NULL ? probe->row->t_len : 0;
		if (klen + rlen > KEYED_INLINE_CAP)
			continue;
		keyed_probe_key(k->shm_gen, probe->key, &pkey, &phash);
		pval.key_len = (uint16) klen;
		pval.row_len = (uint16) rlen;
		pval.has_row = probe->row != NULL ? 1 : 0;
		pval.pad[0] = pval.pad[1] = pval.pad[2] = 0;
		memcpy(pval.data, probe->key, klen);
		if (rlen > 0)
			memcpy(pval.data + klen, probe->row, rlen);
		(void) sift_shm_dhash_insert_capped(&keyed_probes_loc, &pkey, phash,
											KEYED_PROBE_SHARD_CAP, keyed_probe_store, &pval);
	}
	sift_dsm_note_mapped_bytes(KEYED_DIM_DSM_NAME, dsa_get_total_size(keyed_probes_loc.area));
}

void
sift_dimcache_keyed_close(SiftKeyedDim *k)
{
	DimEnt	   *e = k->ent;

	ExecDropSingleTupleTableSlot(k->hit_slot);
	ExecDropSingleTupleTableSlot(k->key_slot);
	if (k->shm_active)
	{
		keyed_shm_publish(k);
		sift_cache_delete_context(k->t.mcx);
		return;
	}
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
