/*
 * col/f2/scope/over_index.c - builds the key -> run index of a scope overlay row set so a key can read its rows directly.
 */
/* check-memory: allow-allocs the rows kept are the overlay of one snapshot, which sift_f2s_overlay_open and gone_open bound */
#include "postgres.h"

#include "col/f2/scope/int.h"

typedef struct KeyRun
{
	int64		key;
	uint32		run;
} KeyRun;

static int
key_run_cmp(const void *a, const void *b)
{
	const KeyRun *x = a,
			   *y = b;

	if (x->key != y->key)
		return x->key < y->key ? -1 : 1;
	return x->run < y->run ? -1 : x->run > y->run;
}

/*
 * The runs of the members each key holds, by key, so a key can read its rows directly: the keys the runs touch only, so the index grows with the overlay, not with the pairs. Keys are
 * taken by value as each member is looked up: a map read from the pair checkpoint numbers the keys of one member at a time.
 */
void
sift_f2s_rowset_index(SiftF2ScopeParts *p, struct SiftF2ScopeRowSet *a)
{
	SiftScopePairMap *pm;
	KeyRun	   *kr;
	size_t		n = 0;

	if (a->nruns == 0)
		return;
	pm = sift_f2s_pairs(p);
	if (pm->base != NULL)
		pm = p->pm_object;
	for (uint32 j = 0; j < a->nruns; j++)
	{
		SiftScopeOwners it = sift_spm_owners(pm, a->member[a->run_first[j]]);

		n += it.end - it.pos;
	}
	kr = sift_f2s_pairs_array(n, sizeof(KeyRun));
	n = 0;
	for (uint32 j = 0; j < a->nruns; j++)
	{
		SiftScopeOwners it = sift_spm_owners(pm, a->member[a->run_first[j]]);
		uint32		ord;

		while (sift_spm_next(&it, &ord))
			kr[n++] = (KeyRun) {sift_spm_key_of(pm, ord), j};
	}
	qsort(kr, n, sizeof(KeyRun), key_run_cmp);
	a->nkeys = 0;
	for (size_t i = 0; i < n; i++)
		a->nkeys += i == 0 || kr[i].key != kr[i - 1].key;
	a->key_val = palloc(Max(a->nkeys, 1) * sizeof(int64));
	a->key_off = palloc((a->nkeys + 1) * sizeof(uint32));
	a->key_run = sift_f2s_pairs_array(n, sizeof(uint32));
	for (size_t i = 0, k = 0; i < n; i++)
	{
		if (i == 0 || kr[i].key != kr[i - 1].key)
		{
			a->key_val[k] = kr[i].key;
			a->key_off[k++] = (uint32) i;
		}
		a->key_run[i] = kr[i].run;
	}
	a->key_off[a->nkeys] = (uint32) n;
	pfree(kr);
}
