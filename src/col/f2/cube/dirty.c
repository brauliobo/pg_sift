/* check-memory: allow-allocs the arrays hold memberships of the edited scope members */
#include "core/host.h"

#include "col/f2/cube/int.h"
#include "core/cmp.h"

typedef struct Noted
{
	SiftScopeMemberKey *v;
	uint32		n;
	uint32		cap;
} Noted;

static void
note(Noted *c, int64 key, int64 member)
{
	if (c->n == c->cap)
	{
		const uint32 max_entries = MaxAllocSize / sizeof(SiftScopeMemberKey);
		const uint32 cap = Min(c->cap * 2, max_entries);

		if (c->n == max_entries)
			ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
							errmsg("too many edited scope memberships"),
							errhint("Reduce the number of scope keys per member.")));
		c->v = repalloc(c->v, sizeof(SiftScopeMemberKey) * cap);
		c->cap = cap;
	}
	c->v[c->n++] = (SiftScopeMemberKey) {member, key};
}

static int
noted_order(const void *a, const void *b)
{
	const SiftScopeMemberKey *x = a,
			   *y = b;

	if (x->key != y->key)
		return x->key < y->key ? -1 : 1;
	return x->member < y->member ? -1 : x->member > y->member;
}

static void
note_pair_changes(const SiftScopeMeta *old, const SiftScopePairMap *pm, int64 member, Noted *c)
{
	int64		local[16];
	int64	   *keys = local;
	const uint32 *ords;
	uint32		nold = sift_scope_member_keys(old, member, local, lengthof(local));
	uint32		nnew = 0;
	uint32		i = 0, j = 0;

	if (nold > lengthof(local))
	{
		keys = palloc(nold * sizeof(int64));
		(void) sift_scope_member_keys(old, member, keys, nold);
	}
	(void) sift_spm_slice(pm, member, &ords, &nnew);
	while (i < nold || j < nnew)
	{
		int64		now = j < nnew ? sift_spm_key_of(pm, ords[j]) : 0;

		if (i == nold || (j < nnew && now < keys[i]))
		{
			note(c, now, member);
			j++;
		}
		else if (j == nnew || keys[i] < now)
			note(c, keys[i++], member);
		else
		{
			if (old->hdr.flags & SIFT_SMETA_MULTISET)
				note(c, now, member);
			i++;
			j++;
		}
	}
	if (keys != local)
		pfree(keys);
}

static uint32
first_member(const int64 *members, uint32 n, int64 member)
{
	uint32		lo = 0, hi = n;

	while (lo < hi)
	{
		uint32		mid = lo + (hi - lo) / 2;

		if (members[mid] < member)
			lo = mid + 1;
		else
			hi = mid;
	}
	return lo;
}

uint32
sift_scope_dirty_fast(const SiftScopeMeta *old, SiftScopePairMap *pm, const int64 *members, uint32 nm, SiftScopeDirty **out)
{
	int64	   *sorted = palloc(sizeof(int64) * Max(nm, 1));
	Noted		c = {palloc(sizeof(SiftScopeMemberKey) * 64), 0, 64};
	SiftScopeDirty *dd;
	int64	   *mem;
	uint32		nd = 0;

	memcpy(sorted, members, sizeof(int64) * nm);
	qsort(sorted, nm, sizeof(int64), sift_cmp_i64);
	if (old->member_keys.len > 0)
		for (uint32 i = 0; i < nm; i++)
			note_pair_changes(old, pm, sorted[i], &c);
	else
	{
		for (uint32 k = 0; k < old->hdr.nkeys; k++)
		{
			const SiftScopeL2Root *root = sift_scope_root_at(old, k, &(SiftScopeL2Root) {0});

			for (uint32 v = 0; v < root->l1_count; v++)
			{
				const SiftScopeL1Node *nd1 = sift_scope_node_at(old, root->l1_first + v, &(SiftScopeL1Node) {0});

				for (uint32 j = first_member(sorted, nm, nd1->member_lo); j < nm && sorted[j] <= nd1->member_hi; j++)
					if (sift_scope_node_has_member(old, nd1, sorted[j]))
						note(&c, root->scope_key, sorted[j]);
			}
		}
		for (uint32 i = 0; i < nm; i++)
		{
			const uint32 *ords;
			uint32		n;

			if (sift_spm_slice(pm, sorted[i], &ords, &n))
				for (uint32 q = 0; q < n; q++)
					note(&c, sift_spm_key_of(pm, ords[q]), sorted[i]);
		}
	}
	qsort(c.v, c.n, sizeof(SiftScopeMemberKey), noted_order);
	dd = palloc(Max(c.n, 1) * sizeof(SiftScopeDirty));
	mem = palloc(Max(c.n, 1) * sizeof(int64));
	for (uint32 i = 0, u = 0; i < c.n; i++)
	{
		if (i > 0 && noted_order(&c.v[i - 1], &c.v[i]) == 0)
			continue;
		mem[u] = c.v[i].member;
		if (nd == 0 || dd[nd - 1].key != c.v[i].key)
			dd[nd++] = (SiftScopeDirty) {.key = c.v[i].key,.members = &mem[u],.nmembers = 0};
		dd[nd - 1].nmembers++;
		u++;
	}
	pfree(c.v);
	pfree(sorted);
	*out = dd;
	return nd;
}
