/*
 * bm25/semi_cache.c - the key sets of the small tables a ranked scan tests an INCLUDE column against (SIFT_PRIV_SEMI), kept by the backend for the next statement.
 *
 * The key includes the visibility horizon and the in-progress transaction IDs from the snapshot.
 */
#include "postgres.h"

#include "access/transam.h"
#include "access/xact.h"
#include "utils/memutils.h"

#include "bm25/semi_cache.h"
#include "core/cachebudget.h"

#define SEMI_ENTRIES	16

typedef struct SemiEnt
{
	MemoryContext cx;			/* NULL: the slot is free */
	Oid			dim;
	AttrNumber	attno;
	char	   *quals;
	uint64		xmax;
	TransactionId xmin;
	uint32		xcnt;
	int32		subxcnt;
	TransactionId *xip;
	TransactionId *subxip;
	int			nset;
	int64	   *set;
	uint64		used;			/* sift_cache_tick() of the last use */
} SemiEnt;

static SemiEnt ents[SEMI_ENTRIES];
static bool registered;
#ifdef SIFT_TESTING
uint64 sift_semi_cache_hits;
#endif

static bool
cache_snapshot(Snapshot snap, uint64 *xmax)
{
	if (snap->snapshot_type != SNAPSHOT_MVCC || snap->suboverflowed || snap->takenDuringRecovery || IsolationIsSerializable() ||
		TransactionIdIsValid(GetTopTransactionIdIfAny()) || TransactionIdIsValid(GetCurrentTransactionIdIfAny()))
		return false;
	*xmax = U64FromFullTransactionId(FullTransactionIdFromAllowableAt(ReadNextFullTransactionId(), snap->xmax));
	return true;
}

static void
ent_drop(SemiEnt *e)
{
	sift_cache_delete_context(e->cx);
	e->cx = NULL;
}

static SemiEnt *
ent_oldest_used(void)
{
	SemiEnt    *oldest = NULL;

	for (int i = 0; i < SEMI_ENTRIES; i++)
		if (ents[i].cx != NULL && (oldest == NULL || ents[i].used < oldest->used))
			oldest = &ents[i];
	return oldest;
}

static uint64
semi_oldest(void)
{
	SemiEnt    *e = ent_oldest_used();

	return e ? e->used : UINT64_MAX;
}

static bool
semi_evict_one(void)
{
	SemiEnt    *e = ent_oldest_used();

	if (e == NULL)
		return false;
	ent_drop(e);
	return true;
}

static void
semi_evict_all(void)
{
	while (semi_evict_one())
		;
}

static const SiftCacheKind semi_kind = {"bm25_semi_sets", semi_oldest, semi_evict_one, semi_evict_all};

static SemiEnt *
ent_free(void)
{
	for (int i = 0; i < SEMI_ENTRIES; i++)
		if (ents[i].cx == NULL)
			return &ents[i];
	return NULL;
}

static SemiEnt *
ent_find(Oid dim, AttrNumber attno, const char *quals, uint64 xmax, Snapshot snap)
{
	for (int i = 0; i < SEMI_ENTRIES; i++)
		if (ents[i].cx != NULL && ents[i].dim == dim && ents[i].attno == attno && ents[i].xmax == xmax && ents[i].xmin == snap->xmin &&
			ents[i].xcnt == snap->xcnt && ents[i].subxcnt == snap->subxcnt &&
			(!snap->xcnt || memcmp(ents[i].xip, snap->xip, snap->xcnt * sizeof(TransactionId)) == 0) &&
			(!snap->subxcnt || memcmp(ents[i].subxip, snap->subxip, snap->subxcnt * sizeof(TransactionId)) == 0) &&
			strcmp(ents[i].quals, quals) == 0)
			return &ents[i];
	return NULL;
}

bool
sift_semi_cache_get(Oid dim, AttrNumber attno, const char *quals, Snapshot snapshot, MemoryContext into, int64 **set, int *nset)
{
	uint64		xmax;
	SemiEnt    *e;

	if (!cache_snapshot(snapshot, &xmax) || (e = ent_find(dim, attno, quals, xmax, snapshot)) == NULL)
		return false;
	e->used = sift_cache_tick();
#ifdef SIFT_TESTING
	sift_semi_cache_hits++;
#endif
	*nset = e->nset;
	*set = NULL;
	if (e->nset > 0)
	{
		*set = MemoryContextAlloc(into, (Size) e->nset * sizeof(int64));
		memcpy(*set, e->set, (Size) e->nset * sizeof(int64));
	}
	return true;
}

void
sift_semi_cache_put(Oid dim, AttrNumber attno, const char *quals, Snapshot snapshot, const int64 *set, int nset)
{
	uint64		xmax;
	Size		need;
	SemiEnt    *e,
				fresh;
	MemoryContext cx;

	if (!cache_snapshot(snapshot, &xmax))
		return;
	need = strlen(quals) + 1 + (Size) Max(nset, 0) * sizeof(int64) +
		((Size) snapshot->xcnt + snapshot->subxcnt) * sizeof(TransactionId);
	if (!registered)
	{
		sift_cache_register(&semi_kind);
		registered = true;
	}
	if (!sift_cache_room(need + 1024) || ent_find(dim, attno, quals, xmax, snapshot) != NULL)
		return;
	if ((e = ent_free()) == NULL)
	{
		semi_evict_one();
		e = ent_free();
	}
	cx = sift_cache_create_context_in(CurrentMemoryContext, "sift cache semi set");
	fresh = (SemiEnt) {.cx = cx,.dim = dim,.attno = attno,.xmax = xmax,.nset = nset,.used = sift_cache_tick()};
	fresh.xmin = snapshot->xmin;
	fresh.xcnt = snapshot->xcnt;
	fresh.subxcnt = snapshot->subxcnt;
	if (fresh.xcnt)
		fresh.xip = memcpy(MemoryContextAlloc(cx, fresh.xcnt * sizeof(TransactionId)), snapshot->xip, fresh.xcnt * sizeof(TransactionId));
	if (fresh.subxcnt)
		fresh.subxip = memcpy(MemoryContextAlloc(cx, fresh.subxcnt * sizeof(TransactionId)), snapshot->subxip, fresh.subxcnt * sizeof(TransactionId));
	fresh.quals = MemoryContextStrdup(cx, quals);
	if (nset > 0)
	{
		fresh.set = MemoryContextAlloc(cx, (Size) nset * sizeof(int64));
		memcpy(fresh.set, set, (Size) nset * sizeof(int64));
	}
	sift_cache_adopt(cx);
	*e = fresh;
	sift_cache_commit();
}
