/*
 * col/f2/scope/probe_cache.c - session-scoped member cache for probe_keys() (col/f2/scope/int.h).
 */
#include "postgres.h"

#include "access/relation.h"
#include "access/xact.h"
#include "lib/ilist.h"
#include "storage/relfilelocator.h"
#include "utils/hsearch.h"
#include "utils/inval.h"
#include "utils/memutils.h"
#include "utils/syscache.h"

#include "col/am.h"
#include "col/am/conn_route.h"
#include "col/f2/journal.h"
#include "col/f2/scope/int.h"
#include "core/cachebudget.h"

#define PROBE_CACHE_SLOTS	1024

typedef struct ProbeKey
{
	Oid			relid;
	Oid			ix_oid;
	AttrNumber	a_att;
	AttrNumber	b_att;
	int64		key;
} ProbeKey;

typedef struct ProbeEnt
{
	ProbeKey	k;
	RelFileLocator rel_loc;
	RelFileLocator ix_loc;
	uint32		rel_hash;
	uint32		ix_hash;
	Oid			jidx;
	bool		has_stamp;
	SiftConnStamp stamp;
	uint64		jrnl_lineage;
	uint64		jrnl_records;
	SnapshotData snap;
	CommandId	curcid;
	CommandId	cmd_id;
	int			nest_level;
	SubTransactionId sub_xid;
	TransactionId top_xid;
	uint32		nmembers;
	int64	   *members;
	uint64		used;
	bool		stale;
	dlist_node	lru_node;
} ProbeEnt;

static MemoryContext probe_cx;
static HTAB *probe_tab;
static dlist_head probe_lru = DLIST_STATIC_INIT(probe_lru);
static bool probe_registered;

static void
probe_ent_free_arrays(ProbeEnt *e)
{
	if (e->members != NULL)
		sift_cache_free(e->members);
	if (e->snap.xip != NULL)
		sift_cache_free(e->snap.xip);
	if (e->snap.subxip != NULL)
		sift_cache_free(e->snap.subxip);
	e->members = NULL;
	e->snap.xip = e->snap.subxip = NULL;
}

static void
probe_ent_drop(ProbeEnt *e)
{
	ProbeKey	k = e->k;

	dlist_delete(&e->lru_node);
	probe_ent_free_arrays(e);
	hash_search(probe_tab, &k, HASH_REMOVE, NULL);
}

static ProbeEnt *
probe_oldest_slot(void)
{
	ProbeEnt   *oldest = NULL;
	dlist_iter	it;

	if (probe_tab == NULL)
		return NULL;
	dlist_foreach(it, &probe_lru)
	{
		ProbeEnt   *e = dlist_container(ProbeEnt, lru_node, it.cur);

		if (e->stale)
			return e;
		if (oldest == NULL)
			oldest = e;
	}
	return oldest;
}

static uint64
probe_cache_oldest(void)
{
	ProbeEnt   *e = probe_oldest_slot();

	return e == NULL ? UINT64_MAX : e->stale ? 0 : e->used;
}

static bool
probe_cache_evict_one(void)
{
	ProbeEnt   *e = probe_oldest_slot();

	if (e == NULL)
		return false;
	probe_ent_drop(e);
	return true;
}

static void
probe_cache_evict_all(void)
{
	if (probe_tab == NULL)
		return;
	sift_cache_delete_context(probe_cx);
	probe_cx = NULL;
	probe_tab = NULL;
	dlist_init(&probe_lru);
}

static void
probe_cache_inval(Datum arg pg_attribute_unused(), int cacheid pg_attribute_unused(), uint32 hash)
{
	HASH_SEQ_STATUS seq;
	ProbeEnt   *e;

	if (probe_tab == NULL)
		return;
	hash_seq_init(&seq, probe_tab);
	while ((e = hash_seq_search(&seq)) != NULL)
		if (hash == 0 || e->rel_hash == hash || e->ix_hash == hash)
			e->stale = true;
}

static const SiftCacheKind probe_cache_kind = {"scope_probe_members", probe_cache_oldest, probe_cache_evict_one, probe_cache_evict_all};

static void
probe_cache_init(void)
{
	HASHCTL		ctl;

	probe_cx = sift_cache_create_context("sift cache scope probe");
	ctl = (HASHCTL) {.keysize = sizeof(ProbeKey),.entrysize = sizeof(ProbeEnt),.hcxt = probe_cx};
	probe_tab = hash_create("sift cache scope probe", 64, &ctl, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);
	if (!probe_registered)
	{
		sift_cache_register(&probe_cache_kind);
		CacheRegisterSyscacheCallback(RELOID, probe_cache_inval, (Datum) 0);
		probe_registered = true;
	}
}

static bool
probe_same_xids(const TransactionId *a, const TransactionId *b, uint32 n)
{
	return n == 0 || memcmp(a, b, n * sizeof(TransactionId)) == 0;
}

static bool
probe_same_vis(const SnapshotData *a, Snapshot b)
{
	return a->xmin == b->xmin && a->xmax == b->xmax && a->xcnt == b->xcnt && a->suboverflowed == b->suboverflowed &&
		probe_same_xids(a->xip, b->xip, b->xcnt) &&
		(a->suboverflowed || (a->subxcnt == b->subxcnt && probe_same_xids(a->subxip, b->subxip, b->subxcnt)));
}

static Oid
probe_journal_index(Relation rel)
{
	List	   *oids = RelationGetIndexList(rel);
	Oid			found = InvalidOid;

	foreach_oid(ioid, oids)
	{
		Relation	idx = index_open(ioid, AccessShareLock);

		if (sift_index_ready(idx) && idx->rd_index->indisvalid && sift_col_is_index(idx) &&
			RelationGetIndexPredicate(idx) == NIL && sift_jrnl_on(idx))
		{
			found = ioid;
			index_close(idx, AccessShareLock);
			break;
		}
		index_close(idx, AccessShareLock);
	}
	list_free(oids);
	return found;
}

static bool
probe_ent_valid(ProbeEnt *e, Relation rel, Relation ix, Snapshot snap)
{
	if (e->stale || !RelFileLocatorEquals(e->rel_loc, rel->rd_locator) || !RelFileLocatorEquals(e->ix_loc, ix->rd_locator))
		return false;
	if (probe_same_vis(&e->snap, snap) && e->curcid == snap->curcid && e->cmd_id == GetCurrentCommandId(false) &&
		e->nest_level == GetCurrentTransactionNestLevel() && e->sub_xid == GetCurrentSubTransactionId() &&
		e->top_xid == GetTopTransactionIdIfAny())
		return true;
	if (e->has_stamp && !TransactionIdIsValid(GetTopTransactionIdIfAny()) && !TransactionIdIsValid(e->top_xid) && OidIsValid(e->jidx))
	{
		Relation	jrel = try_relation_open(e->jidx, AccessShareLock);
		uint64		lineage = 0,
					records = 0;
		SiftConnKeys changed = {0};
		bool		ok;

		if (jrel == NULL)
			return false;
		ok = jrel->rd_rel->relkind == RELKIND_INDEX && sift_jrnl_on(jrel) &&
			sift_jrnl_vouches(rel, jrel, &e->stamp, snap) == SIFT_CONN_OK &&
			sift_jrnl_state(jrel, &lineage, &records) &&
			lineage == e->jrnl_lineage && records == e->jrnl_records &&
			((records == 0 && e->jrnl_records == 0) ||
			 (sift_jrnl_inserted_rows(rel, jrel, &e->stamp) == 0 &&
			  sift_jrnl_changed(rel, jrel, &e->stamp, snap, 0, &changed) == SIFT_CONN_OK));
		sift_conn_keys_free(&changed);
		index_close(jrel, AccessShareLock);
		return ok;
	}
	return false;
}

bool
sift_f2s_probe_cache_get(Relation rel, Relation ix, AttrNumber a_att, AttrNumber b_att, int64 key, Snapshot snap, const int64 **vals, uint32 *n)
{
	ProbeKey	pk;
	ProbeEnt   *e;

	if (probe_tab == NULL || sift_backend_cache_kb == 0)
		return false;
	memset(&pk, 0, sizeof(pk));
	pk.relid = RelationGetRelid(rel);
	pk.ix_oid = RelationGetRelid(ix);
	pk.a_att = a_att;
	pk.b_att = b_att;
	pk.key = key;
	e = hash_search(probe_tab, &pk, HASH_FIND, NULL);
	if (e == NULL)
		return false;
	if (!probe_ent_valid(e, rel, ix, snap))
	{
		probe_ent_drop(e);
		return false;
	}
	e->used = sift_cache_tick();
	dlist_move_tail(&probe_lru, &e->lru_node);
	*vals = e->members;
	*n = e->nmembers;
	return true;
}

void
sift_f2s_probe_cache_put(Relation rel, Relation ix, AttrNumber a_att, AttrNumber b_att, int64 key, Snapshot snap, const int64 *vals, uint32 n)
{
	ProbeKey	pk;
	ProbeEnt   *e;
	bool		found;
	Size		bytes;
	const Size	topbytes = snap->xcnt * sizeof(TransactionId);
	const Size	subbytes = snap->suboverflowed ? 0 : snap->subxcnt * sizeof(TransactionId);
	TransactionId top_xid = GetTopTransactionIdIfAny();
	Oid			jidx = InvalidOid;
	SiftConnStamp stamp = {0};
	uint64		lineage = 0,
				records = 0;
	bool		has_stamp = false;

	if (sift_backend_cache_kb == 0)
		return;
	bytes = sizeof(ProbeEnt) + Max((Size) n, (Size) 1) * sizeof(int64) + topbytes + subbytes;
	if (bytes > (Size) sift_backend_cache_kb * 1024 / 8 || !sift_cache_room(bytes))
		return;
	if (probe_tab == NULL)
		probe_cache_init();
	if (hash_get_num_entries(probe_tab) >= PROBE_CACHE_SLOTS)
		(void) probe_cache_evict_one();
	if (!TransactionIdIsValid(top_xid))
	{
		jidx = probe_journal_index(rel);
		if (OidIsValid(jidx))
		{
			Relation	jrel = index_open(jidx, AccessShareLock);

			has_stamp = sift_jrnl_take(rel, jrel, snap, &stamp) == SIFT_CONN_OK &&
				sift_jrnl_state(jrel, &lineage, &records);
			index_close(jrel, AccessShareLock);
		}
	}
	memset(&pk, 0, sizeof(pk));
	pk.relid = RelationGetRelid(rel);
	pk.ix_oid = RelationGetRelid(ix);
	pk.a_att = a_att;
	pk.b_att = b_att;
	pk.key = key;
	e = hash_search(probe_tab, &pk, HASH_ENTER, &found);
	if (found)
	{
		dlist_delete(&e->lru_node);
		probe_ent_free_arrays(e);
	}
	e->rel_loc = rel->rd_locator;
	e->ix_loc = ix->rd_locator;
	e->rel_hash = sift_f2_rel_hash(rel);
	e->ix_hash = sift_f2_rel_hash(ix);
	e->jidx = has_stamp ? jidx : InvalidOid;
	e->has_stamp = has_stamp;
	e->stamp = stamp;
	e->jrnl_lineage = lineage;
	e->jrnl_records = records;
	e->snap = (SnapshotData) {.xmin = snap->xmin,.xmax = snap->xmax,.xcnt = snap->xcnt,.subxcnt = snap->subxcnt,.suboverflowed = snap->suboverflowed};
	e->snap.xip = topbytes > 0 ? memcpy(MemoryContextAlloc(probe_cx, topbytes), snap->xip, topbytes) : NULL;
	e->snap.subxip = subbytes > 0 ? memcpy(MemoryContextAlloc(probe_cx, subbytes), snap->subxip, subbytes) : NULL;
	e->curcid = snap->curcid;
	e->cmd_id = GetCurrentCommandId(false);
	e->nest_level = GetCurrentTransactionNestLevel();
	e->sub_xid = GetCurrentSubTransactionId();
	e->top_xid = top_xid;
	e->nmembers = n;
	/* check-memory: allow bounded by sift_backend_cache_kb / 8 above */
	e->members = n > 0 ? memcpy(MemoryContextAlloc(probe_cx, (Size) n * sizeof(int64)), vals, (Size) n * sizeof(int64)) : NULL;
	e->used = sift_cache_tick();
	e->stale = false;
	dlist_push_tail(&probe_lru, &e->lru_node);
	(void) sift_cache_commit();
}
