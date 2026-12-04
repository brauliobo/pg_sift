/*
 * test/unit/bm25/deadkeys_oom.c - the dead docs of a segment (bm25/deadkeys.c): a segment whose block table could not be made enters no entry (an entry
 * with no table was left behind, and the next note of the segment read it), and a key of offset 0 or past the offset words of a page is noted nowhere.
 */
#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf

#include "test/common/check.h"
#include "test/common/pgshim.h"

#include "bm25/deadkeys.c"

#define NENT		8

typedef struct FakeTab
{
	Size		keysize;
	Size		entrysize;
	bool		used[NENT];
	char		ent[NENT][sizeof(DeadSeg) > sizeof(DeadBlock) ? sizeof(DeadSeg) : sizeof(DeadBlock)];
} FakeTab;

int			sift_backend_cache_kb = 64;

static FakeTab tabs[4];
static int	ntabs;
static bool fail_blocks;

MemoryContext
sift_cache_create_context(const char *name)
{
	return AllocSetContextCreate(CurrentMemoryContext, "test cache", ALLOCSET_SMALL_SIZES);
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
	return 1;
}

HTAB *
hash_create(const char *tabname, long nelem, const HASHCTL *info, int flags)
{
	FakeTab    *t;

	if (fail_blocks && strcmp(tabname, "sift dead blocks") == 0)
		ereport(ERROR, (errcode(ERRCODE_OUT_OF_MEMORY), errmsg("out of memory: dead blocks")));
	t = &tabs[ntabs++];
	memset(t, 0, sizeof(*t));
	t->keysize = info->keysize;
	t->entrysize = info->entrysize;
	return (HTAB *) t;
}

void *
hash_search(HTAB *hashp, const void *keyPtr, HASHACTION action, bool *foundPtr)
{
	FakeTab    *t = (FakeTab *) hashp;
	int			free_slot = -1;

	for (int i = 0; i < NENT; i++)
		if (t->used[i] && memcmp(t->ent[i], keyPtr, t->keysize) == 0)
		{
			t->used[i] = action != HASH_REMOVE;
			if (foundPtr)
				*foundPtr = true;
			return t->ent[i];
		}
		else if (!t->used[i] && free_slot < 0)
			free_slot = i;
	if (foundPtr)
		*foundPtr = false;
	if (action != HASH_ENTER)
		return NULL;
	t->used[free_slot] = true;
	memset(t->ent[free_slot], 0, t->entrysize);
	memcpy(t->ent[free_slot], keyPtr, t->keysize);
	return t->ent[free_slot];
}

static RelationData index_rel;
static SiftSegment seg = {.index = &index_rel,.entry = {.gen = 7}};

static void
note(void *arg)
{
	sift_deadkeys_note(&seg, *(SiftKey *) arg);
}

static bool
noted(SiftKey key)
{
	uint64		res[SIFT_BLK_PAGES][SIFT_OFFMASK_WORDS];
	BlockNumber page = sift_key_block(key);
	uint32		block = page / SIFT_BLK_PAGES;
	int			off = (key & 0xFFFF) - 1;

	memset(res, 0xFF, sizeof(res));
	sift_deadkeys_clear(&seg, block / SIFT_BLKS_PER_SB, block % SIFT_BLKS_PER_SB, res);
	return !(res[page % SIFT_BLK_PAGES][off / 64] >> (off % 64) & 1);
}

static int
entries(const FakeTab *t)
{
	int			n = 0;

	for (int i = 0; i < NENT; i++)
		n += t->used[i];
	return n;
}

int
main(void)
{
	SiftKey		zero = (SiftKey) 5 << 16,
				past = ((SiftKey) 5 << 16) | (SIFT_OFFMASK_WORDS * 64 + 1),
				live = ((SiftKey) 5 << 16) | 3;

	SIFT_CHECKF(pgshim_try(note, &zero) && segments == NULL, "a key of offset 0 was noted");
	SIFT_CHECKF(pgshim_try(note, &past) && segments == NULL, "a key past the offset words of a page was noted");

	fail_blocks = true;
	SIFT_CHECKF(!pgshim_try(note, &live), "the failed allocation did not fail the note");
	fail_blocks = false;
	SIFT_CHECKF(segments != NULL && entries((FakeTab *) segments) == 0, "a segment with no block table was left in the table");

	SIFT_CHECKF(pgshim_try(note, &live), "a note after the failure failed: %s", pgshim_errmsg);
	SIFT_CHECKF(noted(live), "the dead doc was not noted");
	pgshim_reset();
	return sift_check_summary();
}
