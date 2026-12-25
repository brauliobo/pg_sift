/*
 * test/unit/col/scope/journal_pending.c - the journals a CREATE INDEX CONCURRENTLY of a scope index made empty (col/scope/make.c) stay pending while the context of the command lives: a
 * subtransaction that aborts forgets the ones it made, one that commits hands them to its parent, and the end of the command (the reset of its context) takes them off the list.
 */
#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "test/common/check.h"
#include "test/common/pgshim.h"
#include "utils/hsearch.h"

#include "col/scope/make.c"

struct HTAB
{
	Size		keysize;
	Size		entrysize;
	long		n;
	long		cap;
	char	   *data;
	bool	   *used;
};

MemoryContext
sift_cache_root_context(void)
{
	return NULL;
}

void
sift_cache_destroy_hash(HTAB *h)
{
	if (h == NULL)
		return;
	free(h->data);
	free(h->used);
	free(h);
}

HTAB *
hash_create(const char *tabname, long nelem, const HASHCTL *info, int flags)
{
	HTAB	   *h = calloc(1, sizeof(HTAB));

	(void) tabname;
	(void) flags;
	h->keysize = info->keysize;
	h->entrysize = info->entrysize;
	h->cap = Max(nelem, 16);
	h->data = calloc((size_t) h->cap, h->entrysize);
	h->used = calloc((size_t) h->cap, sizeof(bool));
	return h;
}

long
hash_get_num_entries(HTAB *hashp)
{
	return hashp != NULL ? hashp->n : 0;
}

void *
hash_search(HTAB *hashp, const void *keyPtr, HASHACTION action, bool *foundPtr)
{
	long		free_slot = -1;

	for (long i = 0; i < hashp->cap; i++)
	{
		if (hashp->used[i])
		{
			void	   *ent = hashp->data + (size_t) i * hashp->entrysize;

			if (memcmp(ent, keyPtr, hashp->keysize) == 0)
			{
				if (foundPtr != NULL)
					*foundPtr = true;
				if (action == HASH_REMOVE)
				{
					hashp->used[i] = false;
					hashp->n--;
				}
				return ent;
			}
		}
		else if (free_slot < 0)
			free_slot = i;
	}
	if (foundPtr != NULL)
		*foundPtr = false;
	if (action == HASH_ENTER && free_slot >= 0)
	{
		void	   *ent = hashp->data + (size_t) free_slot * hashp->entrysize;

		memset(ent, 0, hashp->entrysize);
		memcpy(ent, keyPtr, hashp->keysize);
		hashp->used[free_slot] = true;
		hashp->n++;
		return ent;
	}
	return NULL;
}

static SubTransactionId cur_sub = 1;

SubTransactionId
GetCurrentSubTransactionId(void)
{
	return cur_sub;
}

static void
test_pending_subxact_and_reset(void)
{
	static char portal;

	PortalContext = (MemoryContext) &portal;
	cur_sub = 2;
	journal_pending_add(100);
	SIFT_CHECKF(sift_scope_journal_pending(100), "a journal made in subtransaction 2 is pending");
	journal_subxact(SUBXACT_EVENT_ABORT_SUB, 2, 1, NULL);
	SIFT_CHECKF(!sift_scope_journal_pending(100), "the abort of subtransaction 2 forgets its journal");

	cur_sub = 3;
	journal_pending_add(101);
	journal_subxact(SUBXACT_EVENT_COMMIT_SUB, 3, 1, NULL);
	journal_subxact(SUBXACT_EVENT_ABORT_SUB, 3, 1, NULL);
	SIFT_CHECKF(sift_scope_journal_pending(101), "a journal handed to the parent outlives a later abort of the committed subtransaction");
	journal_subxact(SUBXACT_EVENT_ABORT_SUB, 1, 0, NULL);
	SIFT_CHECKF(!sift_scope_journal_pending(101), "the abort of the parent forgets the journal it was handed");

	cur_sub = 1;
	journal_pending_add(102);
	SIFT_CHECKF(sift_scope_journal_pending(102), "a journal of the top transaction is pending");
	pgshim_reset();
	{
		uint32	   *raw = NULL;
		uint32		n = 99;
		SiftErrBuf	eb = {0};

		SIFT_CHECK(sift_rs_f2b_pending_journal_list(&raw, &n, &eb) == SIFT_STATUS_OK);
		if (raw != NULL)
			pfree(raw);
		SIFT_CHECKF(n == 0 && !sift_scope_journal_pending(102), "the end of the command empties the list");
	}
	PortalContext = NULL;
}

int
main(void)
{
	test_pending_subxact_and_reset();
	return sift_check_summary();
}
