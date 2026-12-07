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
#include "core/cache_slot.h"
#include "core/cachebudget.h"
#include "core/dispatch.h"
#include "core/visibility/snapkey.h"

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
	SiftCacheSlot slot;			/* stale (unpinned) while a put fills it: an error there leaves an entry the next eviction drops first */
	RelFileLocator rel_loc;
	RelFileLocator ix_loc;
	uint32		rel_hash;
	uint32		ix_hash;
	SiftSnapVisKey vis;
	CommandId	curcid;
	CommandId	cmd_id;
	int			nest_level;
	SubTransactionId sub_xid;
	TransactionId top_xid;
	uint32		nmembers;
	int64	   *members;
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

static void
probe_release(SiftCacheSlot *s)
{
	probe_ent_drop((ProbeEnt *) ((char *) s - offsetof(ProbeEnt, slot)));
}

static const SiftPinCache probe_pins = {.release = probe_release};

/* The entry to evict first, nobody pinning it: a stale one, else the least recently used */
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

		if (e->slot.pins > 0)
			continue;
		if (e->slot.stale)
			return e;
		if (oldest == NULL)
			oldest = e;
	}
	return oldest;
}

static uint64
probe_cache_oldest(void *ctx pg_attribute_unused())
{
	ProbeEnt   *e = probe_oldest_slot();

	return e == NULL ? UINT64_MAX : e->slot.stale ? 0 : e->slot.used;
}

static bool
probe_cache_evict_one(void *ctx pg_attribute_unused())
{
	ProbeEnt   *e = probe_oldest_slot();

	if (e == NULL)
		return false;
	probe_ent_drop(e);
	return true;
}

static void
probe_cache_evict_all(void *ctx pg_attribute_unused())
{
	dlist_mutable_iter it;

	if (probe_tab == NULL)
		return;
	dlist_foreach_modify(it, &probe_lru)
		sift_pin_cache_drop(&probe_pins, &dlist_container(ProbeEnt, lru_node, it.cur)->slot);
	if (!dlist_is_empty(&probe_lru))
		return;
	sift_cache_delete_context(probe_cx);
	probe_cx = NULL;
	probe_tab = NULL;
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
			sift_pin_cache_drop(&probe_pins, &e->slot);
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
		sift_syscache_register(RELOID, probe_cache_inval, (Datum) 0);
		probe_registered = true;
	}
}

static bool
probe_ent_valid(ProbeEnt *e, Relation rel, Relation ix, Snapshot snap)
{
	return !e->slot.stale && RelFileLocatorEquals(e->rel_loc, rel->rd_locator) && RelFileLocatorEquals(e->ix_loc, ix->rd_locator) &&
		sift_snap_vis_equal(&e->vis, snap) && e->curcid == snap->curcid && e->cmd_id == GetCurrentCommandId(false) &&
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
sift_f2s_probe_cache_get(Relation rel, Relation ix, AttrNumber a_att, AttrNumber b_att, int64 key, Snapshot snap, const int64 **vals, uint32 *n, SiftCachePin **pin)
{
	ProbeKey	pk;
	ProbeEnt   *e;

	if (probe_tab == NULL || sift_cache_limit_bytes() == 0 || IsolationIsSerializable())
		return false;
	probe_key(&pk, rel, ix, a_att, b_att, key);
	e = hash_search(probe_tab, &pk, HASH_FIND, NULL);
	if (e == NULL)
		return false;
	if (!probe_ent_valid(e, rel, ix, snap))
	{
		sift_pin_cache_drop(&probe_pins, &e->slot);
		return false;
	}
	dlist_move_tail(&probe_lru, &e->lru_node);
	*pin = sift_pin_cache_pin(&probe_pins, &e->slot, CurrentMemoryContext);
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
	const Size	xidbytes = sift_snap_vis_bytes(snap);
	const Size	bytes = sizeof(ProbeEnt) + membytes + xidbytes;

	if (snap->snapshot_type != SNAPSHOT_MVCC || sift_cache_limit_bytes() == 0 || bytes > sift_cache_limit_bytes() / 8 || !sift_cache_room(bytes))
		return;
	if (probe_tab == NULL)
		probe_cache_init();
	if (hash_get_num_entries(probe_tab) >= PROBE_CACHE_SLOTS)
		(void) probe_cache_evict_one(NULL);
	probe_key(&pk, rel, ix, a_att, b_att, key);
	e = hash_search(probe_tab, &pk, HASH_ENTER, &found);
	if (found && e->slot.pins > 0)
		return;
	if (found)
	{
		dlist_delete(&e->lru_node);
		probe_ent_free_arrays(e);
	}
	*e = (ProbeEnt) {.slot = {.in_use = true,.stale = true}};
	memcpy(&e->k, &pk, sizeof(pk));
	dlist_push_tail(&probe_lru, &e->lru_node);
	/* check-memory: allow bounded by sift_backend_cache_kb / 8 above; the entry is stale until its one block is filled */
	block = MemoryContextAlloc(probe_cx, membytes + xidbytes);
	probe_copy(block, vals, (Size) n * sizeof(int64));
	e->members = (int64 *) block;
	e->rel_loc = rel->rd_locator;
	e->ix_loc = ix->rd_locator;
	e->rel_hash = sift_f2_rel_hash(rel);
	e->ix_hash = sift_f2_rel_hash(ix);
	e->vis = sift_snap_vis_copy(snap, (TransactionId *) (block + membytes));
	e->curcid = snap->curcid;
	e->cmd_id = GetCurrentCommandId(false);
	e->nest_level = GetCurrentTransactionNestLevel();
	e->sub_xid = GetCurrentSubTransactionId();
	e->top_xid = GetTopTransactionIdIfAny();
	e->nmembers = n;
	e->slot.used = sift_cache_tick();
	e->slot.stale = false;
	if (!sift_cache_commit())
		probe_ent_drop(e);
}
