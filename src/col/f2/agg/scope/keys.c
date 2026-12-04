/*
 * col/f2/agg/scope/keys.c - the keys of the summary a run of the scope aggregate reads: those the statement names (one, or the distinct keys of an array), intersected with the keys the
 * relations joined to the scope key give (ScopeSpec.key_rel: the child that follows the dimensions, agg/scope/key_rels.c), sorted, each once.
 */
/* check-memory: allow-allocs the keys of one run */
#include "postgres.h"

#include "executor/executor.h"
#include "utils/array.h"
#include "utils/lsyscache.h"

#include "col/f2/agg/scope/int.h"
#include "core/cmp.h"

static uint32
named_keys(const SiftScopeKeyArgs *a, int64 **keys)
{
	bool		isnull = true;
	Datum		d = ExecEvalExprSwitchContext(a->key, a->ec, &isnull);
	Datum	   *vals;
	bool	   *nulls;
	int			n = 0;
	uint32		u = 0;
	int16		typlen;
	bool		typbyval;
	char		typalign;

	*keys = palloc(sizeof(int64));
	if (isnull)
		return 0;
	if (!a->array)
	{
		(*keys)[0] = sift_scope_key_code(a->key_type, a->km, d);
		return 1;
	}
	get_typlenbyvalalign(a->key_type, &typlen, &typbyval, &typalign);
	deconstruct_array(DatumGetArrayTypeP(d), a->key_type, typlen, typbyval, typalign, &vals, &nulls, &n);
	*keys = repalloc(*keys, (Size) Max(n, 1) * sizeof(int64));
	for (int i = 0; i < n; i++)
		if (!nulls[i])
			(*keys)[u++] = sift_scope_key_code(a->key_type, a->km, vals[i]);
	return sift_i64_sort_unique(*keys, u);
}

TupleTableSlot *
sift_f2_scope_child_next(PlanState *child)
{
	MemoryContext old = MemoryContextSwitchTo(child->state->es_query_cxt);
	TupleTableSlot *slot = ExecProcNode(child);

	MemoryContextSwitchTo(old);
	return slot;
}

/* The keys of the relations joined to the scope key; false past SIFT_SCOPE_KEY_REL_MAX_KEYS of them, more than the summary is worth reading key by key */
static bool
rel_keys(const SiftScopeKeyArgs *a, int64 **keys, uint32 *nkeys)
{
	uint32		n = 0,
				cap = 64;

	*keys = palloc(cap * sizeof(int64));
	for (;;)
	{
		TupleTableSlot *slot = sift_f2_scope_child_next(a->rel);
		bool		isnull;
		Datum		d;

		if (TupIsNull(slot))
			break;
		d = slot_getattr(slot, 1, &isnull);

		if (isnull)
			continue;
		if (n == SIFT_SCOPE_KEY_REL_MAX_KEYS)
			return false;
		if (n == cap)
			*keys = repalloc(*keys, (Size) (cap *= 2) * sizeof(int64));
		(*keys)[n++] = sift_scope_key_code(TupleDescAttr(slot->tts_tupleDescriptor, 0)->atttypid, a->km, d);
	}
	*nkeys = sift_i64_sort_unique(*keys, n);
	return true;
}

bool
sift_f2_scope_key_list(const SiftScopeKeyArgs *a, int64 **keys, uint32 *nkeys)
{
	int64	   *named = NULL;
	uint32		nnamed = a->key != NULL ? named_keys(a, &named) : 0;
	int64	   *got;
	uint32		ngot,
				n = 0;

	if (a->rel == NULL)
	{
		*keys = named != NULL ? named : palloc(sizeof(int64));
		*nkeys = nnamed;
		return true;
	}
	if (!rel_keys(a, &got, &ngot))
		return false;
	if (a->key == NULL)
	{
		*keys = got;
		*nkeys = ngot;
		return true;
	}
	for (uint32 i = 0, j = 0; i < nnamed && j < ngot;)
		if (named[i] == got[j])
		{
			named[n++] = named[i++];
			j++;
		}
		else if (named[i] < got[j])
			i++;
		else
			j++;
	pfree(got);
	*keys = named;
	*nkeys = n;
	return true;
}
