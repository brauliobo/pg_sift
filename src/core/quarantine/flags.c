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
