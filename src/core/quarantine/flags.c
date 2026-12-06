/*
 * core/quarantine/flags.c - the flag of the metapage of an index that a backend has read, kept until the relcache entry of the index goes (core/quarantine/flags.h).
 */
#include "postgres.h"

#include "utils/memutils.h"
#include "utils/rel.h"

#include "core/cache_lru.h"
#include "core/cachebudget.h"
#include "core/meta_peek.h"
#include "core/quarantine/flags.h"
#include "core/quarantine/int.h"
#include "core/quarantine/quarantine.h"
#include "core/sift.h"

typedef struct FlagMemo
{
	Oid			index;
	SiftCacheLruNode node;
	bool		flagged;
} FlagMemo;

/* In the memory of the relcache entry of the index, where the relcache frees it when it invalidates the entry: the flag of the metapage is forgotten then */
typedef struct FlagForget
{
	MemoryContextCallback cb;
	Oid			index;
} FlagForget;

static SiftCacheLru flags_lru;
static const SiftCacheKind flag_kind = SIFT_CACHE_LRU_KIND("core_quarantine_flags", &flags_lru);
/* MEM[MEM-IDLE-20]: cachebudget quarantine flag_memo HTAB (16 init; registered evictable) */
static SiftCacheLru flags_lru = {
	.name = "sift cache quarantine flags",
	.htab_name = "sift quarantine flags",
	.keysize = sizeof(Oid),
	.entrysize = sizeof(FlagMemo),
	.node_off = offsetof(FlagMemo, node),
	.kind = &flag_kind,
};

/*
 * The flag of a metapage changes with a commit that invalidates the relcache entry of its index (the worker that writes it, a write that skips the index, a REINDEX), so the backend reads it
 * once in between and not at every plan. No relcache callback for it: a backend has ten of those slots for all its libraries.
 */
static void
flag_forget(void *arg)
{
	Oid			index = ((FlagForget *) arg)->index;
	FlagMemo   *m = sift_cache_lru_find(&flags_lru, &index);

	if (m != NULL)
		sift_cache_lru_remove(&flags_lru, m);
}

/* An entry that the budget dropped is made again for the same entry of the relcache: its context has the callback already */
static bool
forget_registered(MemoryContext cx)
{
	for (MemoryContextCallback *cb = cx->reset_cbs; cb != NULL; cb = cb->next)
		if (cb->func == flag_forget)
			return true;
	return false;
}

bool
sift_quar_meta_flagged(Relation index)
{
	Oid			relid = RelationGetRelid(index);
	FlagMemo   *m;
	FlagForget *f;
	bool		flagged;

	if ((m = sift_cache_lru_find(&flags_lru, &relid)) != NULL)
	{
		sift_cache_lru_touch(&flags_lru, m);
		return m->flagged;
	}
	flagged = (sift_meta_peek_format(index).flags & SIFT_META_QUARANTINED) != 0;
	m = sift_cache_lru_enter(&flags_lru, &relid);
	m->flagged = flagged;
	if (!forget_registered(index->rd_indexcxt))
	{
		f = MemoryContextAlloc(index->rd_indexcxt, sizeof(FlagForget));
		f->cb.func = flag_forget;
		f->cb.arg = f;
		f->index = relid;
		MemoryContextRegisterResetCallback(index->rd_indexcxt, &f->cb);
	}
	return flagged;
}

bool
sift_quar_spill_has(QuarShm *q, const QuarKey *key)
{
	uint32		n = Min(pg_atomic_read_u32(&q->nspill), QUAR_SPILL);

	for (uint32 i = 0; i < n; i++)
		if (q->spill[i].rel == key->rel && q->spill[i].db == key->db && q->spill[i].spc == key->spc)
			return true;
	return false;
}

bool
sift_quar_is_spilled(Relation index)
{
	QuarShm    *q = sift_quar_table();
	QuarKey		key = {.db = index->rd_locator.dbOid,.spc = index->rd_locator.spcOid,.rel = index->rd_locator.relNumber};
	bool		found;

	if (q == NULL)
		return false;
	LWLockAcquire(&q->lock, LW_SHARED);
	found = sift_quar_spill_has(q, &key);
	LWLockRelease(&q->lock);
	return found;
}

bool
sift_quarantine_needs_mark(Relation index)
{
	QuarShm    *q;
	QuarKey		key;
	bool		needs = false;

	if (!sift_quar_is_sift_index(index) || RecoveryInProgress() || index->rd_rel->relpersistence == RELPERSISTENCE_TEMP)
		return false;
	if ((q = sift_quar_table()) == NULL)
		return false;
	key = (QuarKey) {.db = index->rd_locator.dbOid,.spc = index->rd_locator.spcOid,.rel = index->rd_locator.relNumber};
	LWLockAcquire(&q->lock, LW_SHARED);
	for (int i = 0; i < Min(q->nused, sift_quar_entries()); i++)
		if (q->entry[i].used && q->entry[i].file.rel == key.rel && q->entry[i].file.db == key.db && q->entry[i].file.spc == key.spc)
		{
			needs = q->entry[i].confirmed && !q->entry[i].persisted && !q->entry[i].unflaggable;
			break;
		}
	if (!needs)
		needs = sift_quar_spill_has(q, &key);
	LWLockRelease(&q->lock);
	return needs && (sift_meta_peek_format(index).flags & SIFT_META_QUARANTINED) == 0;
}
