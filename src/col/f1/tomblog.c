/*
 * col/f1/tomblog.c - the tombstone log of a heap column index with track_changes (docs/COL-TAM.md section 2.4 holds the log; core/f1/tomb/tomb.h is its code):
 * the entry of a heap address that stopped being live, with the transaction and command that said so. The cache of the log a backend reads
 * is kept apart from the cached state of the index (SiftColRel): a relcache invalidation frees that, and the log is read incrementally.
 */
#include "postgres.h"

#include "access/table.h"
#include "access/transam.h"
#include "access/xact.h"
#include "lib/ilist.h"
#include "storage/lwlock.h"
#include "storage/procarray.h"
#include "utils/hsearch.h"
#include "utils/inval.h"
#include "utils/memutils.h"
#include "utils/rel.h"
#include "utils/syscache.h"

#include "col/am.h"
#include "col/f1/maint/int.h"
#include "col/f2/scope/storage.h"
#include "col/scope/scope.h"
#include "core/catalog.h"
#include "core/f1/tomb/tomb.h"
#include "core/f1/tomb/dv.h"
#include "core/cachebudget.h"
#include "core/cache_lru.h"
#include "core/dispatch.h"
#include "core/maint/vacuum.h"
#include "core/memtrack.h"
#include "core/meta_peek.h"

typedef struct LogEnt
{
	Oid			relid;			/* hash key */
	uint32		hash;			/* of its pg_class row in the RELOID syscache, which a callback names it by */
	bool		stale;			/* an invalidation of the index's pg_class row: has it been dropped? (reap_stale); the entry is then on log_stale */
	dlist_node	queue;
	dlist_node	lru;			/* log_lru: the entries in the order of their last read, the oldest first */
	dlist_node	stale_node;		/* log_stale */
	RelFileNumber relnumber;
	bool		has_seg;		/* the index has its tombstone segment (an index does not lose it: VACUUM replaces it, a rebuild is another file) */
	MemoryContext cxt;
	SiftDirSnapshot *dir;
	int			pins;			/* the statements that hold the log: the contexts that were asked for it and are not reset yet */
	MemoryContext pin_cx;		/* the last of them: one pin for each context, not one for each call */
	uint64		tick;
	SiftTombLog log;
} LogEnt;

typedef struct LogPin
{
	MemoryContextCallback cb;
	Oid			relid;
} LogPin;

static HTAB *log_tab;
static SiftPinLru eviction;
static dlist_head log_lru = DLIST_STATIC_INIT(log_lru);
static dlist_head log_stale = DLIST_STATIC_INIT(log_stale);
static bool log_inval_all;		/* every entry is stale: reap_stale marks them, so that the callback that says it does no work */

static void
log_unmark(LogEnt *e)
{
	if (e->stale)
		dlist_delete(&e->stale_node);
	e->stale = false;
}

static void
log_mark(LogEnt *e)
{
	if (e->stale)
		return;
	dlist_push_tail(&log_stale, &e->stale_node);
	e->stale = true;
}

static void
log_drop(LogEnt *e)
{
	Oid			relid = e->relid;

	log_unmark(e);
	dlist_delete(&e->queue);
	dlist_delete(&e->lru);
	sift_tomb_forget(&e->log);
	sift_cache_delete_context(e->cxt);
	(void) hash_search(log_tab, &relid, HASH_REMOVE, NULL);
}

/* the entries are in the order of their last read: the first that no statement holds is the least recently used */
static LogEnt *
log_victim(void)
{
	return sift_lru_first(&eviction, LogEnt, queue);
}

static uint64
log_oldest(void *ctx pg_attribute_unused())
{
	LogEnt	   *e = log_victim();

	return e ? e->tick : UINT64_MAX;
}

static bool
log_evict_one(void *ctx pg_attribute_unused())
{
	LogEnt	   *e = log_victim();

	if (e == NULL)
		return false;
	log_drop(e);
	return true;
}

static void
log_evict_all(void *ctx pg_attribute_unused())
{
	dlist_mutable_iter it;

	dlist_foreach_modify(it, &log_lru)
	{
		LogEnt	   *e = dlist_container(LogEnt, lru, it.cur);

		if (e->pins == 0)
			log_drop(e);
	}
}

static const SiftCacheKind log_kind = {"col_tomblog", log_oldest, log_evict_one, log_evict_all};

/* No log that a statement does not hold keeps runs on temp files past the transaction (sift_tomb_xact_end) */
static void
log_xact(XactEvent event, void *arg)
{
	dlist_iter	it;

	if (event != XACT_EVENT_COMMIT && event != XACT_EVENT_ABORT && event != XACT_EVENT_PREPARE)
		return;
	dlist_foreach(it, &log_lru)
	{
		LogEnt	   *e = dlist_container(LogEnt, lru, it.cur);

		if (e->pins == 0)
			sift_tomb_xact_end(&e->log);
	}
}

static void
log_unpin(void *arg)
{
	LogPin	   *p = arg;
	LogEnt	   *e = log_tab ? hash_search(log_tab, &p->relid, HASH_FIND, NULL) : NULL;

	if (e != NULL)
	{
		if (--e->pins == 0)
		{
			e->tick = sift_cache_tick();
			sift_lru_move(&eviction, &e->queue, false);
		}
		e->pin_cx = NULL;
	}
}

/* the log is held until the context of the caller ends: a scan or a VACUUM reads it across other calls */
static void
log_pin(LogEnt *e)
{
	LogPin	   *p;

	if (e->pin_cx == CurrentMemoryContext)
		return;
	p = MemoryContextAlloc(CurrentMemoryContext, sizeof(LogPin));
	p->cb = (MemoryContextCallback) {log_unpin, p, NULL};
	p->relid = e->relid;
	MemoryContextRegisterResetCallback(CurrentMemoryContext, &p->cb);
	if (e->pins++ == 0)
		sift_lru_move(&eviction, &e->queue, true);
	e->pin_cx = CurrentMemoryContext;
}

#ifdef SIFT_TESTING
bool		sift_test_no_log_reap = false;
bool		sift_test_no_log_hide = false;
uint64		sift_test_col_log_hidden_count = 0;
#endif

/*
 * The cache lives as long as the backend and holds a context for each index whose log the backend read, so it must let go of the indexes that are gone, or a backend
 * that creates and drops indexes grows with every one. The relcache invalidation of a dropped (or rebuilt, or altered) index calls this: it only marks the entry,
 * since a caller holds the pointer of a log across calls that process invalidations (index_open of another relation), and frees nothing.
 */
static void
log_inval(Datum arg, int cacheid, uint32 hashvalue)
{
	HASH_SEQ_STATUS seq;
	LogEnt	   *e;

	if (hashvalue == 0)
	{
		log_inval_all = true;
		return;
	}
	hash_seq_init(&seq, log_tab);
	while ((e = hash_seq_search(&seq)) != NULL)
		if (e->hash == hashvalue)
			log_mark(e);
}

/* At the start of a use of the cache, where no log pointer of another index is being relied on across an invalidation of it: frees the marked entries whose index is gone */
static void
reap_stale(Oid keep)
{
	dlist_iter	all;
	dlist_mutable_iter it;

#ifdef SIFT_TESTING
	if (sift_test_no_log_reap)
		return;
#endif
	if (log_inval_all)
	{
		dlist_foreach(all, &log_lru)
			log_mark(dlist_container(LogEnt, lru, all.cur));
		log_inval_all = false;
	}
	dlist_foreach_modify(it, &log_stale)
	{
		LogEnt	   *e = dlist_container(LogEnt, stale_node, it.cur);

		if (e->relid == keep || e->pins > 0)
			continue;
		if (SearchSysCacheExists1(RELOID, ObjectIdGetDatum(e->relid)))
			log_unmark(e);
		else
			log_drop(e);
	}
}

/*
 * The cache entry of index, held by the context of the caller before its directory is read: the read asks the cache budget for room, which must not evict the entry it fills.
 * Its log is synced by the caller that needs the entries
 */
static LogEnt *
log_ent(Relation index)
{
	Oid			relid = RelationGetRelid(index);
	bool		found;
	LogEnt	   *e;
	MemoryContext old;

	if (log_tab == NULL)
	{
		HASHCTL		ctl = {.keysize = sizeof(Oid),.entrysize = sizeof(LogEnt),.hcxt = sift_cache_root_context()};

		log_tab = hash_create("sift cache tombstone logs", 16, &ctl, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);
		sift_syscache_register(RELOID, log_inval, (Datum) 0);
		sift_xact_callback(log_xact, NULL);
		sift_cache_register(&log_kind);
	}
	reap_stale(relid);
	e = hash_search(log_tab, &relid, HASH_ENTER, &found);
	if (found && e->relnumber != index->rd_locator.relNumber)
	{
		sift_tomb_forget(&e->log);
		MemoryContextDelete(e->cxt);
		log_unmark(e);
		dlist_delete(&e->queue);
		dlist_delete(&e->lru);
		found = false;
	}
	if (!found)
	{
		e->relnumber = index->rd_locator.relNumber;
		e->hash = GetSysCacheHashValue1(RELOID, ObjectIdGetDatum(relid));
		e->stale = false;
		e->tick = sift_cache_tick();
		sift_lru_add(&eviction, &e->queue, false);
		dlist_push_tail(&log_lru, &e->lru);
		e->has_seg = false;
		e->cxt = sift_cache_create_context("sift cache tombstone log");
		e->pins = 0;
		e->pin_cx = NULL;
		e->dir = NULL;
		memset(&e->log, 0, sizeof(e->log));
		sift_tomb_init(&e->log, e->cxt, &e->dir);
		e->log.spill = true;
	}
	log_pin(e);
	e->tick = sift_cache_tick();
	if (e->dir && e->dir->version == sift_dir_version(index))
		return e;
	if (e->dir)
		sift_dir_free(e->dir);
	old = MemoryContextSwitchTo(e->cxt);
	e->dir = sift_dir_read_segs(index);
	MemoryContextSwitchTo(old);
	return e;
}

#ifdef SIFT_TESTING
int			sift_test_col_log_max_read = 0;
#endif

/* The newest column format whose tombstone log this build appends to: an older build would append tombstones without the records a newer one keeps in the log */
static int
log_max_read(void)
{
#ifdef SIFT_TESTING
	if (sift_test_col_log_max_read > 0)
		return sift_test_col_log_max_read;
#endif
	return SIFT_COL_FORMAT_MAX_READ;
}

static void
check_format(Relation index, const SiftSegEntry *seg)
{
	if (seg->format > log_max_read())
		ereport(ERROR,
				(errcode(ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE),
				 errmsg("index \"%s\" has a tombstone log of column format 1.%d, this build reads up to 1.%d", RelationGetRelationName(index), seg->format, log_max_read()),
				 errhint("Use a newer pg_sift, or REINDEX.")));
}

static SiftTombLog *
log_synced(Relation index, bool entries)
{
	LogEnt	   *e;
	const SiftSegEntry *seg;

	/* the tombstones this backend holds back reach the log before it is read (supersede.c) */
	sift_col_tombs_flush();
	e = log_ent(index);
	dlist_move_tail(&log_lru, &e->lru);
	SiftMemTracker mt_col_tomb_log;

	sift_mem_init_sub(&mt_col_tomb_log, "col_tomb_log", e->cxt, false, sift_cache_limit_bytes() + SIFT_MEM_MIN_QUERY_BYTES);
	seg = sift_tomb_find_seg(e->dir);

	if (seg == NULL)
		return NULL;
	check_format(index, seg);
	/*
	 * A table follows a replaced log and keeps the entries it read (its addresses are never given to another row). A heap address is: VACUUM removes the entries of the
	 * rows it frees and then the tombstones of those entries, and the heap hands the address to a new row, which an entry kept here would hide. So the cache is the log
	 * of the directory now, and a scan that needs the entries as of its start takes its own copy.
	 */
	if (e->log.gen != 0 && e->log.gen != seg->gen)
		sift_tomb_forget(&e->log);
	if (entries)
		sift_tomb_sync(index, &e->log);
	else
		sift_tomb_sync_header(index, &e->log);
	sift_mem_assert_within(&mt_col_tomb_log);
	sift_cache_commit();
	return &e->log;
}

SiftTombLog *
sift_col_log(Relation index)
{
	return log_synced(index, true);
}

SiftTombLog *
sift_col_log_header(Relation index)
{
	return log_synced(index, false);
}

/*
 * The log to append to: the cache entry of the index, whose directory copy the append reads again under the lock that keeps VACUUM from replacing the segment. A writer reads
 * no entry of the log, so it caches none: the segment is looked for (and made) once for the file of the index.
 */
SiftTombLog *
sift_col_log_appender(Relation index)
{
	Oid			relid = RelationGetRelid(index);
	LogEnt	   *e = log_tab != NULL ? hash_search(log_tab, &relid, HASH_FIND, NULL) : NULL;

	if (e != NULL && e->has_seg && !log_inval_all && !e->stale && e->relnumber == index->rd_locator.relNumber)
		return &e->log;
	e = log_ent(index);
	if (sift_tomb_find_seg(e->dir) == NULL)
	{
		sift_col_log_create(index);
		e = log_ent(index);
	}
	check_format(index, sift_tomb_find_seg(e->dir));
	e->has_seg = true;
	return &e->log;
}

static void
add_log_segment(SiftMetaPageData *meta, SiftDirectoryData *dir, Page extra, void *arg)
{
	dir->segs[dir->nsegs++] = *(SiftSegEntry *) arg;
}

void
sift_col_log_create(Relation index)
{
	LogEnt	   *e = log_ent(index);
	SiftSegEntry seg;

	if (sift_tomb_find_seg(e->dir) != NULL)
		return;
	seg = sift_tomb_new_segment(index, SIFT_SEG_TOMB, SIFT_COL_FORMAT_ROWKEY);
	sift_dir_update(index, &(SiftDirChange) {.fn = add_log_segment,.arg = &seg,.nadd = 1,.extra = InvalidBuffer});
}

typedef struct DropArg
{
	IndexBulkDeleteCallback cb;	/* NULL: only the transactions are looked at */
	void	   *state;
	TransactionId frozen;		/* a tombstone of a transaction that committed before this one holds the same for every snapshot: it is written as frozen */
	TransactionId aged;			/* a journal record of a transaction before this one is dropped (log_vacuum has raised the trim of the journal to it first) */
	DvSettle   *settle;			/* the deletion records: which of them the log is better without */
	uint64		changed;
} DropArg;

/*
 * A tombstone names an entry of the index: when VACUUM removes the entry, the heap may give its address to another row, which the tombstone must not touch. One whose
 * transaction ended without committing deletes nothing and never will: it would stay as long as its entry does. A committed one older than every snapshot becomes a
 * frozen one: the commit log is truncated up to the oldest xid the tables are frozen up to, and a tombstone is not counted in that (an entry may outlive its tuple's
 * line pointer, when a VACUUM skipped the vacuuming of the indexes), so its xid would one day name a transaction the log no longer knows. One that is already beyond the
 * log stays (nothing is known of it: the reads go to the heap for its page) until its entry goes.
 */
static bool
drop_keep(SiftTomb *t, void *arg)
{
	DropArg    *d = arg;
	ItemPointerData tid;

	/* the slots of a deletion record are decided whole, by drop_dv */
	if (t->kind == SIFT_TOMB_DVEC || t->kind == SIFT_TOMB_DVEC_BODY)
		return true;
	/*
	 * A journal record (col/f1/conn/conn.h) names no heap address and is never frozen: a stamp older than the oldest transaction any snapshot can have still compares its horizon with
	 * the record's transaction. It goes when its transaction aborted, and when it is so old that the comparison would wrap (the journal then vouches from the horizon on).
	 */
	if (SIFT_TOMB_IS_JOURNAL(t->kind))
	{
		if (!TransactionIdPrecedes(t->xid, d->aged) && (!TransactionIdIsNormal(t->xid) || sift_xid_state(t->xid) != SIFT_XID_ABORTED))
			return true;
		d->changed++;
		return false;
	}
	sift_key_to_tid(t->key, &tid);
	if (d->cb != NULL && d->cb(&tid, d->state))
		goto drop;
	if (!TransactionIdIsNormal(t->xid))
		return true;
	switch (sift_xid_state(t->xid))
	{
		case SIFT_XID_ABORTED:
			goto drop;
		case SIFT_XID_COMMITTED:
			if (t->kind != SIFT_TOMB_LOCK && TransactionIdPrecedes(t->xid, d->frozen))
			{
				t->xid = FrozenTransactionId;
				d->changed++;
			}
			break;
		default:
			break;
	}
	return true;
drop:
	d->changed++;
	return false;
}

/* A deletion record leaves the log when its transaction aborted, its segment was replaced, or every row it names is cleared (a fold or an index pass of VACUUM did): nothing is lost with it */
static bool
drop_dv(SiftTomb *slots, uint32 n, void *arg)
{
	DropArg    *d = arg;
	bool		settled = sift_col_dv_settled(d->settle, slots, n);

	d->changed += settled;
	return !settled;
}

/* Records of the journal older than the age limit go with this VACUUM: the journal stops vouching for the horizons before the limit first, so that no reader takes the missing records for none */
/* STOR[STOR-COL-12]: F1 tomblog full rewrite on vacuum delta (full-log WAL on 1 change) */
static void
trim_journal(Relation index, SiftTombLog *log, TransactionId aged)
{
	SiftTombKeyWalk w;
	const SiftTomb *rec;
	bool		old = false;

	if (!log->keys_cover || log->keys.lineage == 0)
		return;
	sift_tomb_key_begin(&w, log, SIFT_TOMB_KEYS_KEY, CurrentMemoryContext);
	while (!old && (rec = sift_tomb_key_next(&w)) != NULL)
		old = SIFT_TOMB_IS_JOURNAL(rec->kind) && TransactionIdPrecedes(rec->xid, aged);
	sift_tomb_key_end(&w);
	if (old)
	{
		SiftTombKeys keys = log->keys;

		if (!TransactionIdIsNormal(keys.trim) || TransactionIdPrecedes(keys.trim, aged))
			keys.trim = aged;
		sift_tomb_set_keys(index, log, &keys);
	}
}

/* Does the log hold an entry drop_keep changes (in memory or in a run): it works on a copy of each, as the rewrite does on the entries it keeps */
static void
log_changes(SiftTombLog *log, DropArg *d)
{
	SiftTombEach each;
	const SiftTomb *a;
	uint32		n;

	sift_tomb_each_begin(&each, log, CurrentMemoryContext);
	while (d->changed == 0 && (a = sift_tomb_each_next(&each, &n)) != NULL)
		for (uint32 i = 0; i < n && d->changed == 0; i++)
		{
			SiftTomb	t = a[i];

			(void) drop_keep(&t, d);
		}
	sift_tomb_each_end(&each);
	if (d->changed == 0 && log->dvecs > 0)
	{
		SiftTombWalk w;
		SiftTomb	buf[SIFT_TOMB_CAP];
		SiftTomb   *e;
		uint32		nslots;

		sift_tomb_walk_begin(&w, log);
		while (d->changed == 0 && (e = sift_tomb_walk_next_rec(&w, buf, &nslots)) != NULL)
			if (nslots > 1)
				(void) drop_dv(e, nslots, d);
		sift_tomb_walk_end(&w);
	}
}

/*
 * Compute the safe trim horizon for a Format 1 journal index: the oldest
 * committed stamp not yet absorbed by all dependent scope indexes, bounded
 * by the oldest non-removable xid (frozen). Falls back to the wraparound
 * age limit when no scope consumer exists, when connected children exist,
 * or when any dependent scope consumer is unfilled.
 */
static TransactionId
journal_consumer_horizon(Relation index, const SiftTombLog *log, TransactionId frozen)
{
	TransactionId fallback = ReadNextTransactionId() - (1U << 30);
	Oid			idxoid = RelationGetRelid(index);
	List	   *users;
	TransactionId min_xmin = InvalidTransactionId;
	bool		found = false;

	if (!log->keys_cover || log->keys.lineage == 0)
		return fallback;
	users = sift_scope_users(idxoid);
	if (users == NIL)
		return fallback;
	{
		List	   *children = sift_conn_children(idxoid);

		foreach_oid(child, children)
		{
			if (!list_member_oid(users, child))
			{
				list_free(children);
				list_free(users);
				return fallback;
			}
		}
		list_free(children);
	}
	foreach_oid(user_oid, users)
	{
		Relation	user = index_open(user_oid, AccessShareLock);
		SiftScopeSpecs *specs = sift_scope_specs(user);

		if (specs == NULL)
		{
			index_close(user, AccessShareLock);
			list_free(users);
			return fallback;
		}
		if (user->rd_rel->relam == sift_catalog()->scope_am)
		{
			SiftConnStamp stamps[SIFT_SCOPE_JOURNALS] = {0};
			int			nj = sift_scope_njournals(specs->s[0]);

			if (!sift_scope_am_stamps(user, stamps, nj))
			{
				index_close(user, AccessShareLock);
				list_free(users);
				return fallback;
			}
			for (int j = 0; j < nj; j++)
			{
				if (stamps[j].lineage == log->keys.lineage)
				{
					if (!TransactionIdIsNormal(stamps[j].xmin))
					{
						index_close(user, AccessShareLock);
						list_free(users);
						return fallback;
					}
					if (!found || TransactionIdPrecedes(stamps[j].xmin, min_xmin))
					{
						min_xmin = stamps[j].xmin;
						found = true;
					}
				}
				else if (stamps[j].lineage == 0)
				{
					index_close(user, AccessShareLock);
					list_free(users);
					return fallback;
				}
			}
		}
		else if (sift_col_is_index(user) && sift_meta_resolve_major(user) == 1)
		{
			SiftDirSnapshot *dir = sift_dir_read(user);

			for (int s = 0; s < specs->n; s++)
			{
				SiftConnStamp floor[SIFT_SCOPE_JOURNALS];
				int			nj = sift_scope_njournals(specs->s[s]);

				sift_scope_floor_get(&dir->meta, s, floor);
				for (int j = 0; j < nj; j++)
				{
					if (floor[j].lineage == log->keys.lineage)
					{
						if (!TransactionIdIsNormal(floor[j].xmin))
						{
							index_close(user, AccessShareLock);
							list_free(users);
							return fallback;
						}
						if (!found || TransactionIdPrecedes(floor[j].xmin, min_xmin))
						{
							min_xmin = floor[j].xmin;
							found = true;
						}
					}
					else if (floor[j].lineage == 0)
					{
						index_close(user, AccessShareLock);
						list_free(users);
						return fallback;
					}
				}
			}
		}
		else if (sift_col_is_index(user) && sift_meta_resolve_major(user) == SIFT_FORMAT2_MAJOR)
		{
			SiftScopeStorage storage = {.base = user,.summaries = user};

			for (int s = 0; s < specs->n; s++)
			{
				SiftScopeMeta meta;
				int			nj = sift_scope_njournals(specs->s[s]);

				if (!sift_scope_storage_open(&storage, s, &meta, SIFT_SMETA_OPEN_LAZY_TOPK))
				{
					index_close(user, AccessShareLock);
					list_free(users);
					return fallback;
				}
				for (int j = 0; j < nj; j++)
				{
					SiftConnStamp st;

					memcpy(&st, meta.hdr.stamps[j].raw, sizeof(SiftConnStamp));
					if (st.lineage == log->keys.lineage)
					{
						if (!TransactionIdIsNormal(st.xmin))
						{
							sift_scope_meta_close(&meta);
							index_close(user, AccessShareLock);
							list_free(users);
							return fallback;
						}
						if (!found || TransactionIdPrecedes(st.xmin, min_xmin))
						{
							min_xmin = st.xmin;
							found = true;
						}
					}
					else if (st.lineage == 0)
					{
						sift_scope_meta_close(&meta);
						index_close(user, AccessShareLock);
						list_free(users);
						return fallback;
					}
				}
				sift_scope_meta_close(&meta);
			}
		}
		index_close(user, AccessShareLock);
	}
	list_free(users);
	if (!found)
		return fallback;
	return TransactionIdPrecedes(frozen, min_xmin) ? frozen : min_xmin;
}

static void
log_vacuum(Relation index, IndexBulkDeleteCallback cb, void *cb_state, IndexBulkDeleteResult *stats)
{
	SiftTombLog *log = sift_col_log(index);
	TransactionId frozen = GetOldestNonRemovableTransactionId(NULL);
	DropArg		d;
	SiftTombChan chan;
	uint64		cleared;

	if (log == NULL)
		return;
	d = (DropArg) {.cb = cb,.state = cb_state,.frozen = frozen,.aged = journal_consumer_horizon(index, log, frozen)};
	trim_journal(index, log, d.aged);
	/* the records of transactions older than every snapshot are cleared from the units before anything is dropped, as the marks are: a reader that took the log and then the liveness sees the record or the clear bit */
	cleared = sift_col_dv_fold(index, log, d.frozen);
	if (stats != NULL)
		stats->tuples_removed += (double) cleared;
	d.settle = log->dvecs > 0 ? sift_col_dv_settle_begin(index) : NULL;
	/* a log with nothing to drop or freeze is not rewritten (the rewrite copies it whole): the first change found says so */
	log_changes(log, &d);
	if (d.changed != 0)
		(void) sift_tomb_rewrite_dv(index, log, drop_keep, drop_dv, &d);
	if (d.settle != NULL)
		sift_col_dv_settle_end(d.settle);
	chan = log->chan;
	if ((chan.flags & SIFT_TOMB_COMPLETE) && TransactionIdIsNormal(chan.base_xid) && TransactionIdPrecedes(chan.base_xid, d.frozen) &&
		sift_xid_state(chan.base_xid) == SIFT_XID_COMMITTED)
	{
		chan.base_xid = FrozenTransactionId;
		sift_tomb_set_chan(index, log, &chan);
	}
}

void
maint_bulkdelete_tomb(Relation index, const SiftSegEntry *e, IndexBulkDeleteCallback cb, void *cb_state, IndexBulkDeleteResult *stats)
{
	log_vacuum(index, cb, cb_state, stats);
}

static void
vacuum_rebaseline(Relation index, const void *arg pg_attribute_unused(), int message_level pg_attribute_unused())
{
	Relation	heap = table_open(index->rd_index->indrelid, AccessShareLock);

	(void) sift_col_track_rebaseline(index, heap);
	table_close(heap, NoLock);
}

/*
 * The cleanup of every VACUUM, also one that skipped the vacuuming of the indexes: the addresses this VACUUM left dead (it skipped the indexes) get their tombstones in the re-baseline, and the
 * entries it freed lose theirs below. A VACUUM with parallel workers for the indexes runs this in the leader under parallel mode, where no transaction id can be assigned: the re-baseline is
 * owed to the pre-commit of the transaction of the table (core/maint/vacuum_owed.c)
 */
void
maint_vacuum_log(IndexVacuumInfo *info)
{
	if (!sift_vacuum_owes(info, vacuum_rebaseline, NULL))
		vacuum_rebaseline(info->index, NULL, info->message_level);
	log_vacuum(info->index, NULL, NULL, NULL);
}

/* Test only: the entries the cache holds and the bytes of their contexts */
void
sift_col_log_cache_stats(int64 *entries, int64 *bytes)
{
	HASH_SEQ_STATUS seq;
	LogEnt	   *e;

	*entries = 0;
	*bytes = 0;
	if (log_tab == NULL)
		return;
	hash_seq_init(&seq, log_tab);
	while ((e = hash_seq_search(&seq)) != NULL)
	{
		(*entries)++;
		*bytes += MemoryContextMemAllocated(e->cxt, true);
	}
}
