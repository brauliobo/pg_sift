/*
 * test/unit/bm25/deadkeys_oom.c - the dead docs of a segment (bm25/deadkeys.c): a segment whose block table, table slot or adoption by the cache budget failed enters no entry
 * (an entry with no table was left behind, and the next note of the segment read it) and leaves no context in the cache budget, and a key of offset 0 or past
 * the offset words of a page is noted nowhere.
 */
#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf

#include "test/common/check.h"
#include "test/common/pgshim.h"

#include "bm25/deadkeys.c"

#define NENT		8

sigjmp_buf *PG_exception_stack;
ErrorContextCallback *error_context_stack;

/* an error inside the PG_TRY of deadkeys.c unwinds to its PG_CATCH; outside one, and when its PG_RE_THROW leaves it, to pgshim_try */
static void
unwind_to_catch(void)
{
	if (PG_exception_stack != NULL)
		siglongjmp(*PG_exception_stack, 1);
}

void
pg_re_throw(void)
{
	ereport(ERROR, (errcode(pgshim_sqlstate), errmsg("%s", pgshim_errmsg)));
	pg_unreachable();
}

typedef struct FakeTab
{
	const char *name;
	Size		keysize;
	Size		entrysize;
	bool		used[NENT];
	char		ent[NENT][sizeof(DeadSeg) > sizeof(DeadBlock) ? sizeof(DeadSeg) : sizeof(DeadBlock)];
} FakeTab;

int			sift_backend_cache_kb = 64;

static FakeTab tabs[4];
static int	ntabs;
static bool fail_blocks;
static bool fail_enter;
static bool fail_adopt;

typedef struct FakeCx
{
	struct FakeCx *parent;
} FakeCx;

static FakeCx top,
			stmt,
			cxs[NENT];
static int	ncxs;

static MemoryContext
fake_cx(FakeCx *parent)
{
	cxs[ncxs] = (FakeCx) {.parent = parent};
	return (MemoryContext) &cxs[ncxs++];
}

MemoryContext
sift_cache_create_context(const char *name)
{
	return fake_cx(&top);
}

MemoryContext
sift_cache_create_context_in(MemoryContext parent, const char *name)
{
	return fake_cx(parent == CurrentMemoryContext ? &stmt : (FakeCx *) parent);
}

void
sift_cache_adopt_in(MemoryContext cx, MemoryContext parent)
{
	if (fail_adopt)
		ereport(ERROR, (errcode(ERRCODE_OUT_OF_MEMORY), errmsg("out of memory: adopt")));
	((FakeCx *) cx)->parent = (FakeCx *) parent;
}

static int
children(const FakeCx *parent)
{
	int			n = 0;

	for (int i = 0; i < ncxs; i++)
		n += cxs[i].parent == parent;
	return n;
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
	t->name = tabname;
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
	if (fail_enter && strcmp(t->name, "sift dead segments") == 0)
		ereport(ERROR, (errcode(ERRCODE_OUT_OF_MEMORY), errmsg("out of memory: dead segments")));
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

	pgshim_error_hook = unwind_to_catch;
	SIFT_CHECKF(pgshim_try(note, &zero) && segments == NULL, "a key of offset 0 was noted");
	SIFT_CHECKF(pgshim_try(note, &past) && segments == NULL, "a key past the offset words of a page was noted");

	fail_blocks = true;
	SIFT_CHECKF(!pgshim_try(note, &live), "the failed allocation did not fail the note");
	fail_blocks = false;
	SIFT_CHECKF(segments != NULL && entries((FakeTab *) segments) == 0, "a segment with no block table was left in the table");
	SIFT_CHECKF(children(&top) == 1 && children((FakeCx *) segments_cx) == 0, "a failed block table left a context in the cache budget");

	fail_enter = true;
	SIFT_CHECKF(!pgshim_try(note, &live), "the failed table slot did not fail the note");
	fail_enter = false;
	SIFT_CHECKF(entries((FakeTab *) segments) == 0, "a segment with no table slot was left in the table");
	SIFT_CHECKF(children(&top) == 1 && children((FakeCx *) segments_cx) == 0, "a failed table slot left a context in the cache budget");

	fail_adopt = true;
	SIFT_CHECKF(!pgshim_try(note, &live), "the failed adoption did not fail the note");
	fail_adopt = false;
	SIFT_CHECKF(entries((FakeTab *) segments) == 0, "a segment whose context the budget did not adopt was left in the table");
	SIFT_CHECKF(children((FakeCx *) segments_cx) == 0, "a failed adoption left a context in the cache budget");

	SIFT_CHECKF(pgshim_try(note, &live), "a note after the failure failed: %s", pgshim_errmsg);
	SIFT_CHECKF(noted(live), "the dead doc was not noted");
	SIFT_CHECKF(children((FakeCx *) segments_cx) == 1, "the noted segment's context is not in the cache budget");
	pgshim_reset();
	return sift_check_summary();
}
