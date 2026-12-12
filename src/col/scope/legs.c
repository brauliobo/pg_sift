/*
 * col/scope/legs.c - the legs of a scope kept for the catalog state they were found at (col/scope/scope.h)
 */
#include "postgres.h"

#include "nodes/nodes.h"
#include "utils/memutils.h"
#include "utils/rel.h"

#include "col/am.h"
#include "col/scope/scope.h"
#include "col/scope/memo.h"
#include "core/dispatch.h"
#include "core/cachebudget.h"
#include "core/catmemo.h"

/*
 * The legs of a scope (the relations, columns, btrees and predicates its pairs come from) are what the catalogs say, 25,000 instructions for each plan of a statement that reads the
 * scope. They are kept for the catalog state they were found at (SharedInvalidMessageCounter, as in col/f1/track/track.c) and not at all in a transaction with an xid, whose own DDL is not counted
 * before it commits; the predicates are copied out of the memo, which the caller may keep.
 */
#define LEGS_MEMO_N 4
static struct LegsMemo
{
	SiftScopeMemoSlot memo;
	Oid			index;
	int			scope;
	uint64		gen;
	int			n;
	SiftScopeLeg legs[2];
} legs_memo[LEGS_MEMO_N];
static SiftCatMemo legs_memo_ring;

static SiftScopeMemoRing legs_ring = SIFT_SCOPE_MEMO_RING(legs_memo);
static const SiftCacheKind legs_kind = SIFT_SCOPE_MEMO_KIND("col_scope_legs", &legs_ring);

static void
legs_copy(SiftScopeLeg to[2], const SiftScopeLeg from[2], int n)
{
	for (int i = 0; i < n; i++)
	{
		to[i] = from[i];
		to[i].pred = copyObject(from[i].pred);
		to[i].via_pred = copyObject(from[i].via_pred);
	}
}

int
sift_scope_legs(Relation index, int scope, SiftScopeLeg legs[2])
{
	static bool registered;
	const SiftCatMemoSnap snap = sift_catmemo_begin(&legs_memo_ring);
	struct LegsMemo *m;
	int			n;
	SiftScopeLeg kept[2] = {0};
	MemoryContext cx,
				old;

	SIFT_PLAN_COUNT(legs);
	for (int i = 0; snap.keep && i < LEGS_MEMO_N; i++)
		if (legs_memo[i].memo.cx != NULL && legs_memo[i].index == RelationGetRelid(index) && legs_memo[i].scope == scope && legs_memo[i].gen == snap.gen)
		{
			sift_catalog_memo_hits++;
			legs_memo[i].memo.used = sift_cache_tick();
			legs_copy(legs, legs_memo[i].legs, legs_memo[i].n);
			return legs_memo[i].n;
		}
	memset(legs, 0, 2 * sizeof(SiftScopeLeg));
	n = sift_scope_legs_find(index, scope, legs);
	if (!sift_catmemo_valid(&legs_memo_ring, snap))
		return n;
	sift_scope_memo_register(&registered, &legs_kind);
	cx = sift_cache_create_context_in(CurrentMemoryContext, "sift cache scope legs");
	old = MemoryContextSwitchTo(cx);
	legs_copy(kept, legs, n);
	MemoryContextSwitchTo(old);
	m = &legs_memo[SIFT_CATMEMO_SLOT(legs_memo_ring, LEGS_MEMO_N)];
	if (sift_scope_memo_publish(&m->memo, cx))
	{
		memcpy(m->legs, kept, sizeof(kept));
		m->index = RelationGetRelid(index);
		m->scope = scope;
		m->gen = snap.gen;
		m->n = n;
	}
	else
	{
		memset(m->legs, 0, sizeof(m->legs));
		m->index = InvalidOid;
		m->n = 0;
	}
	return n;
}
