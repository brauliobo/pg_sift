/*
 * col/f2/agg/scope/keys.c - the keys of the summary a run of the scope aggregate reads: those the statement names (one, or the distinct keys of an array), intersected with the keys the
 * relations joined to the scope key give (ScopeSpec.key_rel: the child that follows the dimensions, agg/scope/key_rels.c), sorted, each once.
 */
/* check-memory: allow-allocs the keys of one run */
#include "postgres.h"

#include "catalog/pg_collation_d.h"
#include "executor/executor.h"
#include "utils/array.h"
#include "utils/datum.h"
#include "utils/lsyscache.h"
#include "utils/typcache.h"

#include "col/f2/agg/scope/int.h"
#include "core/cmp.h"
#include "core/hash.h"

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

typedef struct KeyRelEntry
{
	int64		key;
	Datum	   *vals;
	bool	   *nulls;
} KeyRelEntry;

static int
key_rel_entry_cmp(const void *a, const void *b)
{
	const int64 x = ((const KeyRelEntry *) a)->key;
	const int64 y = ((const KeyRelEntry *) b)->key;

	return (x > y) - (x < y);
}

/* The keys of the relations joined to the scope key; false past SIFT_SCOPE_KEY_REL_MAX_KEYS of them, more than the summary is worth reading key by key */
static bool
rel_keys(const SiftScopeKeyArgs *a, int64 **keys, uint32 *nkeys, Datum ***gvals_out, bool ***gnulls_out)
{
	uint32		n = 0,
				u = 0,
				cap = 64;
	const int	ng = a->n_group_cols;
	KeyRelEntry *ents = ng > 0 ? palloc(cap * sizeof(KeyRelEntry)) : NULL;

	*keys = ng == 0 ? palloc(cap * sizeof(int64)) : NULL;
	for (;;)
	{
		TupleTableSlot *slot = sift_f2_scope_child_next(a->rel);
		bool		isnull;
		Datum		d;
		int64		kcode;

		if (TupIsNull(slot))
			break;
		d = slot_getattr(slot, 1, &isnull);
		if (isnull)
			continue;
		if (n == SIFT_SCOPE_KEY_REL_MAX_KEYS)
			return false;
		if (n == cap)
		{
			cap *= 2;
			if (ng > 0)
				ents = repalloc(ents, (Size) cap * sizeof(KeyRelEntry));
			else
				*keys = repalloc(*keys, (Size) cap * sizeof(int64));
		}
		kcode = sift_scope_key_code(TupleDescAttr(slot->tts_tupleDescriptor, 0)->atttypid, a->km, d);
		if (ng > 0)
		{
			Datum	   *gv = palloc(ng * sizeof(Datum));
			bool	   *gn = palloc(ng * sizeof(bool));

			for (int c = 0; c < ng; c++)
			{
				const Form_pg_attribute att = TupleDescAttr(slot->tts_tupleDescriptor, c + 1);
				bool		cn = false;
				Datum		cv = slot_getattr(slot, c + 2, &cn);

				gn[c] = cn;
				gv[c] = cn ? (Datum) 0 : datumCopy(cv, att->attbyval, att->attlen);
			}
			ents[n++] = (KeyRelEntry) {.key = kcode,.vals = gv,.nulls = gn};
		}
		else
			(*keys)[n++] = kcode;
	}
	if (ng == 0)
	{
		*nkeys = sift_i64_sort_unique(*keys, n);
		*gvals_out = NULL;
		*gnulls_out = NULL;
		return true;
	}
	if (n > 1)
		qsort(ents, n, sizeof(KeyRelEntry), key_rel_entry_cmp);
	*keys = palloc(Max(n, 1) * sizeof(int64));
	*gvals_out = palloc(Max(n, 1) * sizeof(Datum *));
	*gnulls_out = palloc(Max(n, 1) * sizeof(bool *));
	for (uint32 i = 0; i < n; i++)
		if (u == 0 || (*keys)[u - 1] != ents[i].key)
		{
			(*keys)[u] = ents[i].key;
			(*gvals_out)[u] = ents[i].vals;
			(*gnulls_out)[u] = ents[i].nulls;
			u++;
		}
	*nkeys = u;
	pfree(ents);
	return true;
}

bool
sift_f2_scope_key_list(const SiftScopeKeyArgs *a, int64 **keys, uint32 *nkeys,
					   Datum ***group_vals_out, bool ***group_nulls_out)
{
	int64	   *named = NULL;
	uint32		nnamed = a->key != NULL ? named_keys(a, &named) : 0;
	int64	   *got;
	Datum	  **gvals = NULL;
	bool	  **gnulls = NULL;
	uint32		ngot,
				n = 0;

	if (group_vals_out != NULL)
		*group_vals_out = NULL;
	if (group_nulls_out != NULL)
		*group_nulls_out = NULL;
	if (a->rel == NULL)
	{
		*keys = named != NULL ? named : palloc(sizeof(int64));
		*nkeys = nnamed;
		return true;
	}
	if (!rel_keys(a, &got, &ngot, &gvals, &gnulls))
		return false;
	if (a->key == NULL)
	{
		*keys = got;
		*nkeys = ngot;
		if (group_vals_out != NULL)
			*group_vals_out = gvals;
		if (group_nulls_out != NULL)
			*group_nulls_out = gnulls;
		return true;
	}
	for (uint32 i = 0, j = 0; i < nnamed && j < ngot;)
		if (named[i] == got[j])
		{
			named[n] = named[i++];
			if (gvals != NULL)
			{
				gvals[n] = gvals[j];
				gnulls[n] = gnulls[j];
			}
			j++;
			n++;
		}
		else if (named[i] < got[j])
			i++;
		else
			j++;
	pfree(got);
	*keys = named;
	*nkeys = n;
	if (group_vals_out != NULL)
		*group_vals_out = gvals;
	if (group_nulls_out != NULL)
		*group_nulls_out = gnulls;
	return true;
}

void
sift_f2_scope_group_kr(const ScopeSpec *sp, const int64 *keys, uint32 nkeys,
					   Datum *const *kr_vals, bool *const *kr_nulls,
					   SiftScopeKrGroup **groups_out, uint32 *ngroups_out)
{
	const int	nkg = sp->nkey_rel_key_groups;
	FmgrInfo   *eq[SCOPE_DIM_GROUPS_MAX];
	FmgrInfo   *hash_fn[SCOPE_DIM_GROUPS_MAX];
	Oid			colls[SCOPE_DIM_GROUPS_MAX];
	SiftScopeKrGroup *groups;
	uint32	   *g_of;
	uint32	   *g_pos;
	uint32	   *ht;
	uint32		ht_cap = 16;
	uint32		ng = 0;

	if (nkeys == 0)
	{
		*groups_out = NULL;
		*ngroups_out = 0;
		return;
	}
	for (int c = 0; c < nkg; c++)
	{
		TypeCacheEntry *tc = lookup_type_cache(sp->key_rel_group_types[c], TYPECACHE_EQ_OPR_FINFO | TYPECACHE_HASH_PROC_FINFO);

		eq[c] = &tc->eq_opr_finfo;
		hash_fn[c] = &tc->hash_proc_finfo;
		colls[c] = OidIsValid(sp->key_rel_group_colls[c]) ? sp->key_rel_group_colls[c] : DEFAULT_COLLATION_OID;
	}
	while (ht_cap < nkeys * 2)
		ht_cap *= 2;
	ht = palloc0(ht_cap * sizeof(uint32));
	groups = palloc0(nkeys * sizeof(SiftScopeKrGroup));
	g_of = palloc(nkeys * sizeof(uint32));
	for (uint32 i = 0; i < nkeys; i++)
	{
		uint32		hv = 0;
		uint32		h;
		uint32		found = UINT32_MAX;

		for (int c = 0; c < nkg; c++)
		{
			const uint32 ch = kr_nulls[i][c] ? UINT32_C(0x9e3779b9) :
				DatumGetUInt32(FunctionCall1Coll(hash_fn[c], colls[c], kr_vals[i][c]));

			hv ^= sift_fmix64((uint64) ch + (uint64) c * UINT64_C(0x9e3779b97f4a7c15));
		}
		h = hv & (ht_cap - 1);
		while (ht[h] != 0)
		{
			const uint32 gi = ht[h] - 1;
			bool		same = true;

			for (int c = 0; c < nkg; c++)
				if (groups[gi].nulls[c] != kr_nulls[i][c] ||
					(!kr_nulls[i][c] && !DatumGetBool(FunctionCall2Coll(eq[c], colls[c], groups[gi].vals[c], kr_vals[i][c]))))
				{
					same = false;
					break;
				}
			if (same)
			{
				found = gi;
				break;
			}
			h = (h + 1) & (ht_cap - 1);
		}
		if (found == UINT32_MAX)
		{
			found = ng++;
			groups[found].vals = kr_vals[i];
			groups[found].nulls = kr_nulls[i];
			ht[h] = found + 1;
		}
		groups[found].nkeys++;
		g_of[i] = found;
	}
	g_pos = palloc0(ng * sizeof(uint32));
	for (uint32 g = 0; g < ng; g++)
		groups[g].keys = palloc(groups[g].nkeys * sizeof(int64));
	for (uint32 i = 0; i < nkeys; i++)
	{
		const uint32 g = g_of[i];

		groups[g].keys[g_pos[g]++] = keys[i];
	}
	pfree(g_pos);
	pfree(g_of);
	pfree(ht);
	*groups_out = groups;
	*ngroups_out = ng;
}
