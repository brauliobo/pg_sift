/*
 * col/f2/scope/route_members.c - batched member-to-key lookup for scope member routers.
 */
#include "postgres.h"

#include "miscadmin.h"

#include "core/cmp.h"
#include "col/f2/scope/int.h"

static inline uint64
mroute_pad8(uint64 n)
{
	return (n + 7) & ~UINT64CONST(7);
}

bool
sift_scope_i64_contains(const int64 *v, uint32 n, int64 x)
{
	uint32		lo = 0,
				hi = n;

	while (lo < hi)
	{
		const uint32 mid = lo + (hi - lo) / 2;

		if (v[mid] < x)
			lo = mid + 1;
		else
			hi = mid;
	}
	return lo < n && v[lo] == x;
}

/* Batch sorted SEC_SCOPE_MEMBER_KEYS lookups over one open header, monotonic fence cursor, and cached 256-id block */
void
sift_scope_route_members_keys(const SiftScopeMeta *m, const int64 *members, uint32 nmembers,
							  int64 **keys, uint32 *nkeys, SiftScopeMultiKeyList *multi,
							  int64 **keyless, uint32 *nkeyless)
{
	const SiftScopeSection *s = &m->member_keys;
	const bool	use_pck2 = m->pair_ckpt_v2.len > 0;
	SiftEntRouteHeader h = {0};
	uint64		keys_off = 0, fences_off = 0, ids_off = 0, refs_off = 0, over_off = 0, base_len;
	uint32		cap = Max(nmembers, 16);
	uint32		cur_f = 0, blk_f = UINT32_MAX, blk_cnt = 0;
	int64		blk_ids[SIFT_ENT_ROUTE_FENCE];
	int64		tmp_stk[16];
	int64	   *tmp = tmp_stk;
	uint32		tmp_cap = lengthof(tmp_stk);

	/* check-memory: allow the members of one IN list of the statement and the keys the summary gives them */
	*keys = palloc(cap * sizeof(int64));
	/* check-memory: allow the members of one IN list of the statement */
	*keyless = palloc(Max(nmembers, 1) * sizeof(int64));
	*nkeys = *nkeyless = 0;
	*multi = (SiftScopeMultiKeyList) {0};
	if (nmembers == 0)
		return;
	if (!use_pck2)
	{
		if (s->len < sizeof(h))
			goto all_keyless;
		sift_scope_bytes_read(s, 0, sizeof(h), &h);
		base_len = sizeof(h) + (uint64) 8 * h.nhome_keys + (uint64) 8 * h.nfences + (uint64) 8 * h.nentities +
			mroute_pad8((uint64) 4 * h.nentities) + mroute_pad8((uint64) 4 * h.noverflow);
		if (h.magic != SIFT_ENT_ROUTE_MAGIC || h.version != SIFT_ENT_ROUTE_VER ||
			(h.flags & ~(SIFT_ENT_ROUTE_HAS_PARTS | SIFT_ENT_ROUTE_MULT | SIFT_ENT_ROUTE_EXACT)) != 0 || h.nentities == 0 ||
			h.nfences != ((uint64) h.nentities + SIFT_ENT_ROUTE_FENCE - 1) / SIFT_ENT_ROUTE_FENCE ||
			((h.flags & SIFT_ENT_ROUTE_HAS_PARTS) ? base_len + sizeof(SiftEntRoutePartsHdr) > s->len : base_len != s->len))
			goto all_keyless;
		keys_off = sizeof(h);
		fences_off = keys_off + (uint64) 8 * h.nhome_keys;
		ids_off = fences_off + (uint64) 8 * h.nfences;
		refs_off = ids_off + (uint64) 8 * h.nentities;
		over_off = refs_off + mroute_pad8((uint64) 4 * h.nentities);
	}
	for (uint32 i = 0; i < nmembers; i++)
	{
		const int64 mem = members[i];
		uint32		ref = 0, cnt = 1, off = 0;

		CHECK_FOR_INTERRUPTS();
		if (use_pck2)
		{
			cnt = sift_scope_member_keys(m, mem, tmp, tmp_cap);
			if (cnt == 0)
			{
				(*keyless)[(*nkeyless)++] = mem;
				continue;
			}
			if (cnt > tmp_cap)
			{
				tmp_cap = cnt;
				/* check-memory: allow the keys the summary gives one member */
				tmp = tmp == tmp_stk ? palloc(tmp_cap * sizeof(int64)) : repalloc(tmp, tmp_cap * sizeof(int64));
				(void) sift_scope_member_keys(m, mem, tmp, cnt);
			}
		}
		else
		{
			uint32		lo = cur_f, hi = h.nfences, f, b_lo, b_hi, at;

			while (lo < hi)
			{
				const uint32 mid = lo + (hi - lo) / 2;
				int64		fence;

				sift_scope_bytes_read(s, fences_off + (uint64) mid * 8, 8, &fence);
				if (fence <= mem)
					lo = mid + 1;
				else
					hi = mid;
			}
			if (lo == 0)
			{
				(*keyless)[(*nkeyless)++] = mem;
				continue;
			}
			f = cur_f = lo - 1;
			if (f != blk_f)
			{
				blk_cnt = Min((uint32) SIFT_ENT_ROUTE_FENCE, h.nentities - f * SIFT_ENT_ROUTE_FENCE);
				sift_scope_bytes_read(s, ids_off + (uint64) f * SIFT_ENT_ROUTE_FENCE * 8, (uint64) blk_cnt * 8, blk_ids);
				blk_f = f;
			}
			for (b_lo = 0, b_hi = blk_cnt; b_lo < b_hi;)
			{
				const uint32 mid = b_lo + (b_hi - b_lo) / 2;

				if (blk_ids[mid] < mem)
					b_lo = mid + 1;
				else
					b_hi = mid;
			}
			if (b_lo == blk_cnt || blk_ids[b_lo] != mem)
			{
				(*keyless)[(*nkeyless)++] = mem;
				continue;
			}
			at = f * SIFT_ENT_ROUTE_FENCE + b_lo;
			sift_scope_bytes_read(s, refs_off + (uint64) at * 4, 4, &ref);
			if (ref & SIFT_ENT_ROUTE_MULTI)
			{
				off = ref & ~SIFT_ENT_ROUTE_MULTI;
				if (off >= h.noverflow)
					goto all_keyless;
				sift_scope_bytes_read(s, over_off + (uint64) off++ * 4, 4, &cnt);
				if (cnt == 0 || cnt > h.noverflow - off)
					goto all_keyless;
			}
			else if (ref >= h.nhome_keys)
				goto all_keyless;
			if (cnt > tmp_cap)
			{
				tmp_cap = cnt;
				/* check-memory: allow the keys the summary gives one member */
				tmp = tmp == tmp_stk ? palloc(tmp_cap * sizeof(int64)) : repalloc(tmp, tmp_cap * sizeof(int64));
			}
			for (uint32 q = 0; q < cnt; q++)
			{
				uint32		k = ref;

				if (ref & SIFT_ENT_ROUTE_MULTI)
				{
					sift_scope_bytes_read(s, over_off + (uint64) (off + q) * 4, 4, &k);
					if (k >= h.nhome_keys)
						goto all_keyless;
				}
				sift_scope_bytes_read(s, keys_off + (uint64) k * 8, 8, &tmp[q]);
			}
		}
		cnt = sift_i64_sort_unique(tmp, cnt);
		if (cnt == 1)
		{
			if (*nkeys + 1 > cap)
			{
				cap = 2 * cap + 1;
				/* check-memory: allow the keys the summary gives the members of one IN list */
				*keys = repalloc(*keys, cap * sizeof(int64));
			}
			(*keys)[(*nkeys)++] = tmp[0];
		}
		else
		{
			if (multi->offs == NULL)
			{
				/* check-memory: allow the multi-key members of one IN list */
				multi->offs = palloc(nmembers * sizeof(uint32));
				/* check-memory: allow the multi-key members of one IN list */
				multi->cnts = palloc(nmembers * sizeof(uint32));
				multi->cap_keys = Max(cnt * 2, 16);
				/* check-memory: allow the keys of multi-key members of one IN list */
				multi->keys = palloc(multi->cap_keys * sizeof(int64));
			}
			if (multi->nkeys + cnt > multi->cap_keys)
			{
				multi->cap_keys = 2 * multi->cap_keys + cnt;
				/* check-memory: allow the keys of multi-key members of one IN list */
				multi->keys = repalloc(multi->keys, multi->cap_keys * sizeof(int64));
			}
			multi->offs[multi->nmulti] = multi->nkeys;
			multi->cnts[multi->nmulti] = cnt;
			memcpy(multi->keys + multi->nkeys, tmp, cnt * sizeof(int64));
			multi->nkeys += cnt;
			multi->nmulti++;
		}
	}
	*nkeys = sift_i64_sort_unique(*keys, *nkeys);
	return;

all_keyless:
	*nkeys = *nkeyless = 0;
	multi->nmulti = 0;
	for (uint32 i = 0; i < nmembers; i++)
		(*keyless)[(*nkeyless)++] = members[i];
}
