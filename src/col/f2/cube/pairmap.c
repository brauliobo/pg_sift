#include "core/host.h"
#include "core/bounds.h"

#include "core/cmp.h"
#include "col/f2/cube/meta.h"
#include "col/f2/cube/probe.h"

static int
pair_cmp(const void *a, const void *b)
{
	const SiftScopeMemberKey *x = a,
			   *y = b;

	if (x->member != y->member)
		return x->member < y->member ? -1 : 1;
	return x->key < y->key ? -1 : x->key > y->key;
}

SiftScopePairMap *
sift_spm_build(SiftScopeMemberKey *pairs, uint64 n, bool multiset)
{
	SiftScopePairMap *pm = palloc0(sizeof(*pm));
	/* MEM[MEM-SCOPE-03]: pair map CSR arrays at counted size (8 B * keys + 16 B * members + 4 B * pairs) */
	/* check-memory: allow pair map arrays follow the scope pairs and may exceed 1 GiB at 134M+ members / 268M+ pairs */
	int64	   *keys = MemoryContextAllocHuge(CurrentMemoryContext, sizeof(int64) * Max(n, (uint64) 1));
	uint32		nk = 0,
				nmem = 0;
	uint64		m = 0;

	qsort(pairs, n, sizeof(*pairs), pair_cmp);
	for (uint64 i = 0; i < n; i++)
		if (multiset || i == 0 || pair_cmp(&pairs[i - 1], &pairs[i]) != 0)
			pairs[m++] = pairs[i];
	n = m;
	for (uint64 i = 0; i < n; i++)
		keys[i] = pairs[i].key;
	qsort(keys, n, sizeof(int64), sift_cmp_i64);
	for (uint64 i = 0; i < n; i++)
		if (nk == 0 || keys[nk - 1] != keys[i])
			keys[nk++] = keys[i];
	for (uint64 i = 0; i < n; i++)
		nmem += i == 0 || pairs[i].member != pairs[i - 1].member;
	pm->nkeys = nk;
	/* check-memory: allow pair map keys array may exceed 1 GiB past 134M distinct scope keys */
	pm->scope_keys = repalloc_huge(keys, sizeof(int64) * Max(nk, 1));
	pm->npairs = n;
	/* check-memory: allow pair map member_ids array may exceed 1 GiB past 134M members */
	pm->member_ids = MemoryContextAllocHuge(CurrentMemoryContext, sizeof(int64) * Max(nmem, 1));
	/* check-memory: allow pair map offsets array may exceed 1 GiB past 134M members */
	pm->offsets = MemoryContextAllocHuge(CurrentMemoryContext, sizeof(uint64) * ((uint64) nmem + 1));
	/* check-memory: allow pair map key_ordinals array may exceed 1 GiB past 268M pairs */
	pm->key_ordinals = MemoryContextAllocHuge(CurrentMemoryContext, sizeof(uint32) * Max(n, (uint64) 1));
	for (uint64 i = 0; i < n; i++)
	{
		if (i == 0 || pairs[i].member != pairs[i - 1].member)
		{
			pm->member_ids[pm->nmembers] = pairs[i].member;
			pm->offsets[pm->nmembers++] = i;
		}
		pm->key_ordinals[i] = (uint32) sift_spm_key_ordinal(pm, pairs[i].key);
	}
	pm->offsets[pm->nmembers] = n;
	return pm;
}

SiftScopePairMap *
sift_spm_probed_subset(const SiftScopePairMap *pm, const int64 *keys, uint32 nkeys)
{
	SiftScopePairMap *sub = palloc0(sizeof(*sub));

	sift_phase_visit(sift_resource_id(scope_pair_probe, spm_probed_subset_visits, count));
	sub->probe = pm->probe;
	sub->from_btree = true;
	sub->nmembers = pm->nmembers;
	sub->npairs = pm->npairs;
	/* check-memory: allow a subset at most as wide as the dirty-key plan already held by the refresh */
	sub->scope_keys = palloc(sizeof(int64) * Max(pm->probe->lazy_keys ? nkeys : Min(pm->nkeys, nkeys), 1));
	if (pm->probe->lazy_keys)
	{
		if (nkeys > 0)
			memcpy(sub->scope_keys, keys, (Size) nkeys * sizeof(int64));
		sub->nkeys = nkeys;
	}
	else
		for (uint32 i = 0; i < nkeys; i++)
			if (sift_spm_key_ordinal(pm, keys[i]) >= 0)
				sub->scope_keys[sub->nkeys++] = keys[i];
	return sub;
}

SiftScopeMemberSpan
sift_spm_member_at(const SiftScopePairMap *pm, uint32 pos)
{
	if (pm->probe != NULL)
		return pm->probe->member_at(pm->probe->arg, pos);
	return (SiftScopeMemberSpan) {pm->member_ids[pos], pm->offsets[pos], pm->offsets[pos + 1]};
}

uint32
sift_spm_ordinal_at(const SiftScopePairMap *pm, uint64 pos)
{
	return pm->probe ? pm->probe->ordinal_at(pm->probe->arg, pos) : pm->key_ordinals[pos];
}

uint32
sift_spm_member_lower_bound(const SiftScopePairMap *pm, int64 member)
{
	uint32		lo = 0, hi = pm->nmembers;

	sift_phase_visit(sift_resource_id(scope_pair_probe, spm_member_lower_bound_visits, count));
	if (pm->probe && pm->probe->lower_bound)
		return pm->probe->lower_bound(pm->probe->arg, member);
	while (lo < hi)
	{
		uint32		mid = lo + (hi - lo) / 2;

		if (sift_spm_member_at(pm, mid).id < member)
			lo = mid + 1;
		else
			hi = mid;
	}
	return lo;
}

int64
sift_spm_key_of(const SiftScopePairMap *pm, uint32 ord)
{
	if (pm->base != NULL)
		return ord < pm->base_nkeys ? sift_spm_key_of(pm->base, ord) : pm->extra_keys[ord - pm->base_nkeys];
	return pm->scope_keys ? pm->scope_keys[ord] : pm->probe->key_at(pm->probe->arg, ord);
}

int32
sift_spm_key_ordinal(const SiftScopePairMap *pm, int64 key)
{
	uint32		lo = 0,
				hi = pm->nkeys;

	sift_phase_visit(sift_resource_id(scope_pair_probe, spm_key_ordinal_visits, count));
	if (pm->base != NULL)
	{
		int32		ord = sift_spm_key_ordinal(pm->base, key);

		if (ord >= 0)
			return ord;
		lo = pm->base_nkeys;
	}
	while (lo < hi)
	{
		uint32		mid = lo + (hi - lo) / 2;
		int64		k = sift_spm_key_of(pm, mid);

		if (k == key)
			return (int32) mid;
		if (k < key)
			lo = mid + 1;
		else
			hi = mid;
	}
	return -1;
}

/*
 * The map of the object with the pairs of members (ascending, distinct) replaced by now (by member, then key): the edited members get a small table of their own and every other
 * member is the object's, which is borrowed and never copied. Keys new to the object are kept apart (extra_keys) and numbered after the object's. For the reads of one statement only.
 */
SiftScopePairMap *
sift_spm_patched(const SiftScopePairMap *pm, const int64 *members, uint32 nm, const SiftScopeMemberKey *now, uint32 nnow)
{
	SiftScopePairMap *out = palloc0(sizeof(*out));
	int64	   *extra = palloc(sizeof(int64) * Max(nnow, 1));
	uint32		nx = 0,
				u = 0;

	for (uint32 k = 0; k < nnow; k++)
		if (sift_spm_key_ordinal(pm, now[k].key) < 0)
			extra[nx++] = now[k].key;
	qsort(extra, nx, sizeof(int64), sift_cmp_i64);
	for (uint32 k = 0; k < nx; k++)
		if (u == 0 || extra[u - 1] != extra[k])
			extra[u++] = extra[k];
	out->base = pm;
	out->base_nkeys = pm->nkeys;
	out->extra_keys = extra;
	out->nextra_keys = u;
	out->nkeys = pm->nkeys + u;
	out->tomb_members = memcpy(palloc(sizeof(int64) * Max(nm, 1)), members, sizeof(int64) * nm);
	out->ntomb = nm;
	out->member_ids = palloc(sizeof(int64) * Max(nnow, 1));
	out->offsets = palloc(sizeof(uint64) * ((uint64) nnow + 1));
	out->key_ordinals = palloc(sizeof(uint32) * Max(nnow, 1));
	for (uint32 k = 0; k < nnow; k++)
	{
		if (k == 0 || now[k].member != now[k - 1].member)
		{
			out->member_ids[out->nmembers] = now[k].member;
			out->offsets[out->nmembers++] = k;
		}
		out->key_ordinals[k] = (uint32) sift_spm_key_ordinal(out, now[k].key);
	}
	out->offsets[out->nmembers] = nnow;
	out->npairs = nnow;
	return out;
}

void
sift_spm_free(SiftScopePairMap *pm)
{
	if (pm->probe != NULL)
	{
		if (pm->scope_keys == NULL)
			pm->probe->close(pm->probe->arg);
		else
			pfree(pm->scope_keys);
		pfree(pm);
		return;
	}
	pfree(pm->member_ids);
	pfree(pm->offsets);
	pfree(pm->key_ordinals);
	if (pm->base != NULL)
	{
		pfree(pm->tomb_members);
		pfree(pm->extra_keys);
	}
	else
		pfree(pm->scope_keys);
	pfree(pm);
}

SiftScopeOwners
sift_spm_owners(const SiftScopePairMap *pm, int64 member)
{
	uint32		at;
	SiftScopeMemberSpan span;

	if (pm->base != NULL && bsearch(&member, pm->tomb_members, pm->ntomb, sizeof(int64), sift_cmp_i64) == NULL)
		return sift_spm_owners(pm->base, member);
#ifdef SIFT_TESTING
	if (pm->probe && !pm->probe->quiet)
		pm->probe->lookups++;
#endif
	if (pm->probe != NULL && pm->probe->lookup_member != NULL)
	{
		uint64		first,
					end;

		if (!pm->probe->lookup_member(pm->probe->arg, member, &first, &end))
			return (SiftScopeOwners) {0};
		return (SiftScopeOwners) {pm, first, end};
	}
	at = sift_spm_member_lower_bound(pm, member);
	if (at == pm->nmembers)
		return (SiftScopeOwners) {0};
	span = sift_spm_member_at(pm, at);
	if (span.id != member)
		return (SiftScopeOwners) {0};
	return (SiftScopeOwners) {pm, span.first, span.end};
}

bool
sift_spm_next(SiftScopeOwners *it, uint32 *ord)
{
	const SiftScopePairMap *pm = it->pm;

	sift_phase_visit(sift_resource_id(scope_pair_probe, spm_next_visits, count));
	while (it->pos < it->end)
	{
		*ord = sift_spm_ordinal_at(pm, it->pos++);
		if (pm->probe == NULL || pm->scope_keys == NULL)
			return true;
		int32		sub = sift_spm_key_ordinal(pm, pm->probe->key_at(pm->probe->arg, *ord));

		if (sub >= 0)
		{
			*ord = (uint32) sub;
			return true;
		}
	}
	return false;
}

bool
sift_spm_find(SiftScopePairMap *pm, int64 member, uint64 *lo, uint64 *hi)
{
	SiftScopeOwners it = sift_spm_owners(pm, member);

	*lo = it.pos;
	*hi = it.end;
	return *lo != *hi;
}

bool
sift_spm_owns_key(const SiftScopePairMap *pm, int64 member, int64 key)
{
	SiftScopeOwners it = sift_spm_owners(pm, member);
	uint32		ord;

	while (it.end - it.pos > 8)
	{
		uint64		mid = it.pos + (it.end - it.pos) / 2;
		uint32		raw = sift_spm_ordinal_at(it.pm, mid);
		int64		k = it.pm->probe ? it.pm->probe->key_at(it.pm->probe->arg, raw) : sift_spm_key_of(pm, raw);

		if (k < key)
			it.pos = mid + 1;
		else
			it.end = mid + 1;
	}
	while (sift_spm_next(&it, &ord))
		if (sift_spm_key_of(pm, ord) == key)
			return true;
	return false;
}

bool
sift_spm_range_hits(const SiftScopePairMap *pm, int64 lo, int64 hi)
{
	if (pm->probe != NULL && pm->probe->range_hits != NULL)
		return pm->probe->range_hits(pm->probe->arg, lo, hi);
	uint32		at = sift_spm_member_lower_bound(pm, lo);

	return at < pm->nmembers && sift_spm_member_at(pm, at).id <= hi;
}

bool
sift_spm_first_multi(const SiftScopePairMap *pm, int64 *member)
{
	if (pm->probe != NULL)
	{
		*member = pm->probe->first_multi;
		return pm->probe->has_multi;
	}
	for (uint32 i = 0; i < pm->nmembers; i++)
		if (pm->offsets[i + 1] - pm->offsets[i] > 1)
		{
			*member = pm->member_ids[i];
			return true;
		}
	return false;
}

int64
sift_spm_primary_key(SiftScopePairMap *pm, int64 member, bool *multi)
{
	SiftScopeOwners it = sift_spm_owners(pm, member);
	uint32		first, second;
	bool		found = sift_spm_next(&it, &first);

	if (multi != NULL)
		*multi = found && sift_spm_next(&it, &second);
	return found ? sift_spm_key_of(pm, first) : SIFT_SCOPE_UNASSIGNED_KEY;
}

uint32
sift_spm_single_pct(const SiftScopePairMap *pm)
{
	uint64		single = 0;

	if (pm->probe != NULL)
		single = pm->probe->nsingle;
	else
		for (uint32 i = 0; i < pm->nmembers; i++)
			single += pm->offsets[i + 1] - pm->offsets[i] == 1;
	return pm->nmembers == 0 ? 100 : (uint32) (single * 100 / pm->nmembers);
}

uint32
sift_spm_cluster_flags(const SiftScopePairMap *pm)
{
	int64		member;

	return sift_spm_first_multi(pm, &member) ? SIFT_SMETA_CLUSTERED_PP : SIFT_SMETA_CLUSTERED_11;
}

/* A member of the pairs has a key twice: they were built as a multiset */
bool
sift_spm_has_repeat(const SiftScopePairMap *pm)
{
	if (pm->probe != NULL)
		return pm->probe->repeat;
	for (uint32 i = 0; i < pm->nmembers; i++)
		for (uint64 q = pm->offsets[i] + 1; q < pm->offsets[i + 1]; q++)
			if (pm->key_ordinals[q] == pm->key_ordinals[q - 1])
				return true;
	return false;
}

uint32
sift_spm_cluster_auto(const SiftScopePairMap *pm)
{
	return pm->nmembers > 0 && sift_spm_single_pct(pm) >= SIFT_SCOPE_PP_AUTO_PCT && !sift_spm_has_repeat(pm) ? sift_spm_cluster_flags(pm) : 0;
}

static void
diff_add(SiftScopeMemberKey **pairs, uint32 *n, uint32 *cap, int64 member, int64 key)
{
	if (*n == *cap)
	{
		*cap = *cap == 0 ? 16 : *cap * 2;
		*pairs = *pairs == NULL ? palloc(*cap * sizeof(**pairs)) : repalloc(*pairs, *cap * sizeof(**pairs));
	}
	(*pairs)[(*n)++] = (SiftScopeMemberKey) {member, key};
}

/* The key at a raw position of pm: for lazy-key probe maps, ordinal_at is an index into the probe's current member keys, not pm->scope_keys */
static int64
raw_key_at(const SiftScopePairMap *pm, uint64 pos)
{
	uint32		ord = sift_spm_ordinal_at(pm, pos);

	if (pm->probe != NULL && pm->probe->lazy_keys)
		return pm->probe->key_at(pm->probe->arg, ord);
	return sift_spm_key_of(pm, ord);
}

/* The keys of member ia of a that b holds a different number of times (ib < 0: b does not have the member), each once: one pass over the two ascending slices, a run of a key at a time */
static void
diff_member(const SiftScopePairMap *a, uint32 ia, const SiftScopePairMap *b, int64 ib, SiftScopeMemberKey **pairs, uint32 *n, uint32 *cap)
{
	SiftScopeMemberSpan x = sift_spm_member_at(a, ia);
	SiftScopeMemberSpan y = ib < 0 ? (SiftScopeMemberSpan) {0} : sift_spm_member_at(b, ib);
	uint64		pa = x.first, ea = x.end, pb = y.first, eb = y.end;

	while (pa < ea || pb < eb)
	{
		int64		ka = pa < ea ? raw_key_at(a, pa) : 0,
					kb = pb < eb ? raw_key_at(b, pb) : 0,
					key = pb >= eb || (pa < ea && ka <= kb) ? ka : kb;
		uint32		ca = 0,
					cb = 0;

		for (; pa < ea && raw_key_at(a, pa) == key; pa++)
			ca++;
		for (; pb < eb && raw_key_at(b, pb) == key; pb++)
			cb++;
		if (ca != cb)
			diff_add(pairs, n, cap, x.id, key);
	}
}

static int
pair_by_key(const void *a, const void *b)
{
	const SiftScopeMemberKey *x = a,
			   *y = b;

	if (x->key != y->key)
		return x->key < y->key ? -1 : 1;
	return x->member < y->member ? -1 : x->member > y->member;
}

/* The (member, key) pairs held a different number of times by the two maps, ordered by key then member, each once */
static uint32
diff_pairs(const SiftScopePairMap *a, const SiftScopePairMap *b, SiftScopeMemberKey **pairs)
{
	uint32		i = 0,
				j = 0,
				n = 0,
				cap = 0,
				u = 0;

	*pairs = NULL;
	while (i < a->nmembers || j < b->nmembers)
	{
		if (j == b->nmembers || (i < a->nmembers && sift_spm_member_at(a, i).id < sift_spm_member_at(b, j).id))
			diff_member(a, i++, b, -1, pairs, &n, &cap);
		else if (i == a->nmembers || sift_spm_member_at(b, j).id < sift_spm_member_at(a, i).id)
			diff_member(b, j++, a, -1, pairs, &n, &cap);
		else
		{
			diff_member(a, i, b, j, pairs, &n, &cap);
			i++;
			j++;
		}
	}
	if (n > 0)
		qsort(*pairs, n, sizeof(**pairs), pair_by_key);
	for (uint32 k = 0; k < n; k++)
		if (u == 0 || pair_by_key(&(*pairs)[u - 1], &(*pairs)[k]) != 0)
			(*pairs)[u++] = (*pairs)[k];
	return u;
}

uint32
sift_spm_diff_keys(const SiftScopePairMap *a, const SiftScopePairMap *b, int64 **keys)
{
	SiftScopeMemberKey *pairs;
	uint32		n = diff_pairs(a, b, &pairs),
				u = 0;

	*keys = palloc(sizeof(int64) * Max(n, 1));
	for (uint32 i = 0; i < n; i++)
		if (u == 0 || (*keys)[u - 1] != pairs[i].key)
			(*keys)[u++] = pairs[i].key;
	return u;
}

uint32
sift_spm_diff(const SiftScopePairMap *a, const SiftScopePairMap *b, SiftScopeDirty **dirty)
{
	SiftScopeMemberKey *pairs;
	uint32		n = diff_pairs(a, b, &pairs),
				nd = 0;
	int64	   *members = palloc(sizeof(int64) * Max(n, 1));

	*dirty = palloc(sizeof(SiftScopeDirty) * Max(n, 1));
	for (uint32 i = 0; i < n; i++)
	{
		members[i] = pairs[i].member;
		if (nd == 0 || (*dirty)[nd - 1].key != pairs[i].key)
			(*dirty)[nd++] = (SiftScopeDirty) {pairs[i].key, members + i, 0};
		(*dirty)[nd - 1].nmembers++;
	}
	return nd;
}
