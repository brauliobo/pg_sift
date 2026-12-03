/*
 * col/f2/scope/probe_cache.c - session-scoped member cache for probe_keys() (col/f2/scope/int.h).
 */
#include "postgres.h"

#include "access/xact.h"
#include "lib/ilist.h"
#include "storage/relfilelocator.h"
#include "utils/hsearch.h"
#include "utils/inval.h"
#include "utils/memutils.h"
#include "utils/syscache.h"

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
	e->members = NULL;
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
	PG_TRY();
	{
		probe_tab = hash_create("sift cache scope probe", 64, &ctl, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);
	}
	PG_CATCH();
	{
		sift_cache_delete_context(probe_cx);
		probe_cx = NULL;
		PG_RE_THROW();
	}
	PG_END_TRY();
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

static bool
probe_ent_valid(ProbeEnt *e, Relation rel, Relation ix, Snapshot snap)
{
	return !e->stale && RelFileLocatorEquals(e->rel_loc, rel->rd_locator) && RelFileLocatorEquals(e->ix_loc, ix->rd_locator) &&
		probe_same_vis(&e->snap, snap) && e->curcid == snap->curcid && e->cmd_id == GetCurrentCommandId(false) &&
		e->nest_level == GetCurrentTransactionNestLevel() && e->sub_xid == GetCurrentSubTransactionId() &&
		e->top_xid == GetTopTransactionIdIfAny();
}

/* The key of the hash, its padding zeroed: the hash reads all its bytes */
static void
probe_key(ProbeKey *pk, Relation rel, Relation ix, AttrNumber a_att, AttrNumber b_att, int64 key)
{
	memset(pk, 0, sizeof(*pk));
	pk->relid = RelationGetRelid(rel);
	pk->ix_oid = RelationGetRelid(ix);
	pk->a_att = a_att;
	pk->b_att = b_att;
	pk->key = key;
}

bool
sift_f2s_probe_cache_get(Relation rel, Relation ix, AttrNumber a_att, AttrNumber b_att, int64 key, Snapshot snap, const int64 **vals, uint32 *n)
{
	ProbeKey	pk;
	ProbeEnt   *e;

	if (probe_tab == NULL || sift_backend_cache_kb == 0)
		return false;
	probe_key(&pk, rel, ix, a_att, b_att, key);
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

static void
probe_copy(char *dst, const void *src, Size len)
{
	if (len > 0)
		memcpy(dst, src, len);
}

void
sift_f2s_probe_cache_put(Relation rel, Relation ix, AttrNumber a_att, AttrNumber b_att, int64 key, Snapshot snap, const int64 *vals, uint32 n)
{
	ProbeKey	pk;
	ProbeEnt   *e;
	bool		found;
	char	   *block;
	const Size	membytes = Max((Size) n, (Size) 1) * sizeof(int64);
	const Size	topbytes = snap->xcnt * sizeof(TransactionId);
	const Size	subbytes = snap->suboverflowed ? 0 : snap->subxcnt * sizeof(TransactionId);
	const Size	bytes = sizeof(ProbeEnt) + membytes + topbytes + subbytes;

	if (sift_backend_cache_kb == 0 || bytes > (Size) sift_backend_cache_kb * 1024 / 8 || !sift_cache_room(bytes))
		return;
	if (probe_tab == NULL)
		probe_cache_init();
	if (hash_get_num_entries(probe_tab) >= PROBE_CACHE_SLOTS)
		(void) probe_cache_evict_one();
	probe_key(&pk, rel, ix, a_att, b_att, key);
	e = hash_search(probe_tab, &pk, HASH_ENTER, &found);
	if (found)
	{
		dlist_delete(&e->lru_node);
		probe_ent_free_arrays(e);
	}
	*e = (ProbeEnt) {.stale = true};
	memcpy(&e->k, &pk, sizeof(pk));
	dlist_push_tail(&probe_lru, &e->lru_node);
	/* check-memory: allow bounded by sift_backend_cache_kb / 8 above; the entry is stale until its one block is filled */
	block = MemoryContextAlloc(probe_cx, membytes + topbytes + subbytes);
	probe_copy(block, vals, (Size) n * sizeof(int64));
	probe_copy(block + membytes, snap->xip, topbytes);
	probe_copy(block + membytes + topbytes, snap->subxip, subbytes);
	e->members = (int64 *) block;
	e->rel_loc = rel->rd_locator;
	e->ix_loc = ix->rd_locator;
	e->rel_hash = sift_f2_rel_hash(rel);
	e->ix_hash = sift_f2_rel_hash(ix);
	e->snap = (SnapshotData) {.xmin = snap->xmin,.xmax = snap->xmax,.xcnt = snap->xcnt,.subxcnt = snap->subxcnt,.suboverflowed = snap->suboverflowed,
		.xip = (TransactionId *) (block + membytes),.subxip = (TransactionId *) (block + membytes + topbytes)};
	e->curcid = snap->curcid;
	e->cmd_id = GetCurrentCommandId(false);
	e->nest_level = GetCurrentTransactionNestLevel();
	e->sub_xid = GetCurrentSubTransactionId();
	e->top_xid = GetTopTransactionIdIfAny();
	e->nmembers = n;
	e->used = sift_cache_tick();
	e->stale = false;
	(void) sift_cache_commit();
}
