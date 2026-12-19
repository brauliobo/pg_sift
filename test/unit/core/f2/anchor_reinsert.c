/*
 * test/unit/core/f2/anchor_reinsert.c - the anchors of the part lists a backend read (core/f2/manifest/anchor.c over core/cache_lru.c): a second put of the anchor of an entry the
 * cache holds replaces it in place and makes it the newest, so the list of the cache never links an entry to itself, an eviction of every entry ends (P0-7) and the last removal destroys the table.
 */
#define SIFT_S49_STANDALONE 1

#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "test/common/check.h"
#include "test/common/pgshim.h"

#include "core/cache_lru.c"
#include "core/f2/manifest/anchor.c"

#define NENT	8

static AnchorMemo ents[NENT];
static bool ent_used[NENT];
static int	destroyed;

HTAB *
hash_create(const char *tabname, long nelem, const HASHCTL *info, int flags)
{
	memset(ent_used, 0, sizeof(ent_used));
	return (HTAB *) ents;
}

void *
hash_search(HTAB *hashp, const void *keyPtr, HASHACTION action, bool *foundPtr)
{
	int			free_at = -1;

	for (int i = 0; i < NENT; i++)
		if (ent_used[i] && memcmp(&ents[i].key, keyPtr, sizeof(AnchorKey)) == 0)
		{
			if (foundPtr != NULL)
				*foundPtr = true;
			ent_used[i] = action != HASH_REMOVE;
			return &ents[i];
		}
		else if (!ent_used[i] && free_at < 0)
			free_at = i;
	if (action != HASH_ENTER || free_at < 0)
		return NULL;
	ent_used[free_at] = true;
	memcpy(&ents[free_at].key, keyPtr, sizeof(AnchorKey));
	*foundPtr = false;
	return &ents[free_at];
}

void
sift_cache_destroy_hash(HTAB *hash)
{
	SIFT_CHECKF(hash == (HTAB *) ents, "the table of the cache is destroyed");
	destroyed++;
}

void
sift_cache_register(const SiftCacheKind *kind)
{
}

bool
sift_cache_room(Size need)
{
	return true;
}

bool
sift_cache_commit(void)
{
	return true;
}

uint64
sift_cache_tick(void)
{
	static uint64 tick;

	return ++tick;
}

MemoryContext
sift_cache_create_context(const char *name)
{
	return AllocSetContextCreateInternal(TopMemoryContext, name, ALLOCSET_DEFAULT_SIZES);
}

void
sift_manifest_anchor_forget(void)
{
	while (sift_mf_anchor_evict())
		;
}

static int
lru_length(void)
{
	dlist_iter	it;
	int			n = 0;

	dlist_foreach(it, &anchors.lru)
	{
		SIFT_CHECKF(it.cur->next != it.cur, "an entry of the list links to itself");
		if (++n > NENT)
			break;
	}
	return n;
}

static SiftColDeltaAnchor
anchor_of(uint8 tag)
{
	SiftColDeltaAnchor a;

	memset(&a, tag, sizeof(a));
	return a;
}

int
main(void)
{
	RelFileLocator loc = {1663, 5, 70001};
	SiftPartitionEntry e1 = {.part_id = 1,.manifest_gen = 10,.manifest_blk = 20};
	SiftPartitionEntry e2 = {.part_id = 2,.manifest_gen = 11,.manifest_blk = 21};
	SiftColDeltaAnchor got;
	int			evicted = 0;

	sift_mf_anchor_put(&loc, &e1, anchor_of(1));
	sift_mf_anchor_put(&loc, &e2, anchor_of(2));
	sift_mf_anchor_put(&loc, &e1, anchor_of(3));
	SIFT_CHECKF(lru_length() == 2, "two entries after a put of one again (%d)", lru_length());
	SIFT_CHECK(sift_mf_anchor_get(&loc, &e1, &got) && ((uint8 *) &got)[0] == 3);
	SIFT_CHECK(sift_mf_anchor_evict());
	SIFT_CHECKF(destroyed == 0 && anchors.htab != NULL, "a table that holds an entry stays");
	SIFT_CHECKF(!sift_mf_anchor_get(&loc, &e2, &got), "the entry put again is the newest: the other one goes first");
	SIFT_CHECK(sift_mf_anchor_get(&loc, &e1, &got));
	sift_mf_anchor_put(&loc, &e1, anchor_of(4));
	sift_mf_anchor_put(&loc, &e1, anchor_of(5));
	SIFT_CHECK(lru_length() == 1);
	while (sift_mf_anchor_evict() && evicted < NENT)
		evicted++;
	SIFT_CHECKF(evicted == 1 && lru_length() == 0, "every entry evicted once (%d)", evicted);
	SIFT_CHECK(sift_cache_lru_oldest(&anchors) == UINT64_MAX);
	SIFT_CHECKF(destroyed == 1 && anchors.htab == NULL, "the last removal gives the table back to the budget (%d)", destroyed);
	sift_mf_anchor_put(&loc, &e2, anchor_of(6));
	SIFT_CHECK(sift_mf_anchor_get(&loc, &e2, &got) && ((uint8 *) &got)[0] == 6);
	sift_manifest_anchor_forget();
	SIFT_CHECKF(destroyed == 2 && anchors.htab == NULL, "a cache made again is given back again (%d)", destroyed);
	return sift_check_summary();
}

extern void pgshim_unreached(const char *what) __attribute__((noreturn));
bool sift_cache_used_in_xact(uint64 tick) { pgshim_unreached("sift_cache_used_in_xact"); }
