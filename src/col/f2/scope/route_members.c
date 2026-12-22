/*
 * col/f2/scope/route_members.c - batched member-to-key lookup and deduplicated multi-key
 * mask intersection for scope member routers.
 */
#include "postgres.h"

#include "miscadmin.h"

#include "col/f2/cube/mask.h"
#include "col/f2/cube/pair_ckpt.h"
#include "col/f2/cube/wire.h"
#include "col/f2/scope/int.h"
#include "core/cmp.h"
#include "core/simd_kern.h"

#define SIFT_ROUTE_KEY_MASK_CACHE_MAX	((uint64) 16 * 1024 * 1024)

static inline uint64
mroute_pad8(uint64 n)
{
	return (n + 7) & ~UINT64CONST(7);
}

bool
sift_scope_i64_contains(const int64 *v, uint32 n, int64 x)
{
	const uint32 lo = sift_i64_lower_bound(v, n, x);

	return lo < n && v[lo] == x;
}

static inline uint32
pck2_decode_keys(WireCur *cur, uint64 nd, bool has_mult, int64 *keys, uint32 max)
{
	uint64		total = 0;
	int64		k = 0;

	for (uint64 j = 0; j < nd && !cur->bad; j++)
	{
		uint64		mult;

		k = j == 0 ? wire_unzig(wire_get_var(cur)) : (int64) ((uint64) k + wire_get_var(cur));
		mult = has_mult ? wire_get_var(cur) + 1 : 1;
		for (uint64 q = 0; q < mult; q++)
		{
			if (total < max)
				keys[total] = k;
			total++;
		}
	}
	return (uint32) Min(total, (uint64) PG_UINT32_MAX);
}

static void
pck2_cursor_reset_block(SiftScopePck2Cursor *c)
{
	c->cur_p = c->raw;
	c->cur_end = c->raw + c->blk.data_len;
	c->cur_bad = false;
	c->mem_idx = 0;
	c->cur_mem = c->blk.first_member;
	c->cur_nd = 0;
	c->peek_valid = false;
	c->have_last = false;
	c->have_prev_query = false;
}

static void
pck2_cursor_load_block(SiftScopePck2Cursor *c, uint64 bidx)
{
	SiftPairBlockV2 pair[2];
	const uint64 nread = (bidx + 1 < c->h.nblocks) ? 2 : 1;

	if (c->owned != NULL)
	{
		pfree(c->owned);
		c->owned = NULL;
	}
	sift_scope_bytes_read(c->s, c->h.blocks_off + bidx * sizeof(SiftPairBlockV2),
						  nread * sizeof(SiftPairBlockV2), pair);
	c->blk = pair[0];
	c->has_next_first = nread == 2;
	c->next_first = nread == 2 ? pair[1].first_member : 0;
	c->bidx = bidx;
	c->raw = (const char *) sift_scope_bytes_view(c->s, c->h.data_off + c->blk.data_off,
												  c->blk.data_len, &c->owned);
	pck2_cursor_reset_block(c);
}

static uint64
pck2_cursor_bsearch(const SiftScopePck2Cursor *c, uint64 lo, uint64 hi, int64 member)
{
	while (lo < hi)
	{
		const uint64 mid = lo + (hi - lo) / 2;
		SiftPairBlockV2 b;

		sift_scope_bytes_read(c->s, c->h.blocks_off + mid * sizeof(b), sizeof(b), &b);
		if (b.first_member <= member)
			lo = mid + 1;
		else
			hi = mid;
	}
	return lo;
}

void
sift_scope_pck2_cursor_open(SiftScopePck2Cursor *c, const SiftScopeSection *s)
{
	memset(c, 0, sizeof(*c));
	c->s = s;
	c->bidx = UINT64_MAX;
	c->valid = s != NULL && s->len > 0 && sift_pck2_read_hdr(s, &c->h) && c->h.nblocks > 0;
}

void
sift_scope_pck2_cursor_close(SiftScopePck2Cursor *c)
{
	if (c->owned != NULL)
	{
		pfree(c->owned);
		c->owned = NULL;
	}
}

uint32
sift_scope_pck2_cursor_lookup(SiftScopePck2Cursor *c, int64 member, int64 *keys, uint32 max)
{
	bool		singleton;
	bool		has_mult;
	WireCur		cur;

	if (!c->valid)
		return 0;
	if (c->have_last && c->last_mem == member)
	{
		WireCur		replay = {.p = c->last_val_p,.end = c->cur_end,.bad = false};

		return pck2_decode_keys(&replay, c->last_nd, (c->blk.flags & SIFT_PCK2_BLK_HAS_MULT) != 0, keys, max);
	}
	if (c->bidx == UINT64_MAX || member < c->blk.first_member)
	{
		const uint64 hi = c->bidx == UINT64_MAX ? c->h.nblocks : c->bidx;
		const uint64 lo = pck2_cursor_bsearch(c, 0, hi, member);

		if (lo == 0)
			return 0;
		pck2_cursor_load_block(c, lo - 1);
	}
	else if (c->has_next_first && member >= c->next_first)
	{
		pck2_cursor_load_block(c, c->bidx + 1);
		if (c->has_next_first && member >= c->next_first)
		{
			const uint64 lo = pck2_cursor_bsearch(c, c->bidx + 1, c->h.nblocks, member);

			pck2_cursor_load_block(c, lo - 1);
		}
	}
	else if (c->peek_valid && member < c->cur_mem)
	{
		if (c->have_prev_query && member >= c->prev_query_mem)
		{
			c->prev_query_mem = member;
			return 0;
		}
		pck2_cursor_reset_block(c);
	}
	else if (!c->peek_valid && c->mem_idx > 0 && member <= c->cur_mem)
		pck2_cursor_reset_block(c);

	singleton = (c->blk.flags & SIFT_PCK2_BLK_SINGLETON) != 0;
	has_mult = (c->blk.flags & SIFT_PCK2_BLK_HAS_MULT) != 0;
	cur = (WireCur) {.p = c->cur_p,.end = c->cur_end,.bad = c->cur_bad};

	while (c->mem_idx < c->blk.nmembers && !cur.bad)
	{
		if (!c->peek_valid)
		{
			if (c->mem_idx > 0)
				c->cur_mem = (int64) ((uint64) c->cur_mem + wire_get_var(&cur));
			c->cur_nd = singleton ? 1 : wire_get_var(&cur);
			c->peek_valid = true;
			if (cur.bad)
				break;
		}
		if (c->cur_mem == member)
		{
			uint32		total;

			c->have_last = true;
			c->last_mem = member;
			c->last_val_p = cur.p;
			c->last_nd = c->cur_nd;
			total = pck2_decode_keys(&cur, c->cur_nd, has_mult, keys, max);
			c->mem_idx++;
			c->peek_valid = false;
			c->have_prev_query = true;
			c->prev_query_mem = member;
			c->cur_p = cur.p;
			c->cur_bad = cur.bad;
			return total;
		}
		if (c->cur_mem > member)
		{
			c->have_prev_query = true;
			c->prev_query_mem = member;
			c->cur_p = cur.p;
			c->cur_bad = cur.bad;
			return 0;
		}
		for (uint64 j = 0; j < c->cur_nd && !cur.bad; j++)
		{
			(void) wire_get_var(&cur);
			if (has_mult)
				(void) wire_get_var(&cur);
		}
		c->mem_idx++;
		c->peek_valid = false;
	}
	c->have_prev_query = true;
	c->prev_query_mem = member;
	c->cur_p = cur.p;
	c->cur_bad = cur.bad;
	return 0;
}

/* Batch sorted SEC_SCOPE_MEMBER_KEYS / PairCheckpointV2 lookups over one monotonic fence/block cursor */
void
sift_scope_route_members_keys(const SiftScopeMeta *m, const int64 *members, uint32 nmembers,
							  int64 **keys, uint32 *nkeys, SiftScopeMultiKeyList *multi,
							  int64 **keyless, uint32 *nkeyless)
{
	const SiftScopeSection *s = &m->member_keys;
	const bool	use_pck2 = m->pair_ckpt_v2.len > 0;
	SiftScopePck2Cursor pcur = {0};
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
	if (use_pck2)
		sift_scope_pck2_cursor_open(&pcur, &m->pair_ckpt_v2);
	else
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
			cnt = sift_scope_pck2_cursor_lookup(&pcur, mem, tmp, tmp_cap);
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
				(void) sift_scope_pck2_cursor_lookup(&pcur, mem, tmp, cnt);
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
	if (use_pck2)
		sift_scope_pck2_cursor_close(&pcur);
	if (tmp != tmp_stk)
		pfree(tmp);
	*nkeys = sift_i64_sort_unique(*keys, *nkeys);
	return;

all_keyless:
	if (use_pck2)
		sift_scope_pck2_cursor_close(&pcur);
	if (tmp != tmp_stk)
		pfree(tmp);
	*nkeys = *nkeyless = 0;
	multi->nmulti = 0;
	for (uint32 i = 0; i < nmembers; i++)
		(*keyless)[(*nkeyless)++] = members[i];
}

void
sift_scope_member_mask_multi(const SiftScopeMeta *m, const int64 *keys, uint32 nkeys,
							 const SiftScopeMultiKeyList *multi, SiftScopeReadMask *mask)
{
	const uint32 words = (uint32) ((mask->n + 63) / 64);
	uint32	   *uncov;
	uint32		nuncov = 0;
	int64	   *ukeys;
	uint32		nukeys = 0;
	uint64		slab_words;
	uint64	   *kmasks;
	uint64	   *inter;

	if (multi->nmulti == 0 || words == 0)
		return;
	/* check-memory: allow the uncovered multi-key members of one route build */
	uncov = palloc_array(uint32, multi->nmulti);
	/* check-memory: allow the distinct keys of uncovered multi-key members in one route build */
	ukeys = palloc_array(int64, Max(multi->nkeys, 1));
	for (uint32 j = 0; j < multi->nmulti; j++)
	{
		const int64 *mk = multi->keys + multi->offs[j];
		const uint32 cnt = multi->cnts[j];
		bool		covered = false;

		for (uint32 q = 0; q < cnt; q++)
			if (sift_scope_i64_contains(keys, nkeys, mk[q]))
			{
				covered = true;
				break;
			}
		if (covered)
			continue;
		uncov[nuncov++] = j;
		memcpy(ukeys + nukeys, mk, cnt * sizeof(int64));
		nukeys += cnt;
	}
	if (nuncov == 0)
	{
		pfree(ukeys);
		pfree(uncov);
		return;
	}
	nukeys = sift_i64_sort_unique(ukeys, nukeys);
	slab_words = (uint64) nukeys * words;
	if (slab_words > (uint64) MaxAllocSize / sizeof(uint64) ||
		slab_words * sizeof(uint64) > SIFT_ROUTE_KEY_MASK_CACHE_MAX)
	{
		for (uint32 ui = 0; ui < nuncov; ui++)
		{
			const uint32 j = uncov[ui];
			const int64 *mk = multi->keys + multi->offs[j];
			const uint32 cnt = multi->cnts[j];
			SiftScopeReadMask tmp_inter;

			CHECK_FOR_INTERRUPTS();
			sift_scope_rmask_members(m, &mk[0], 1, NULL, 0, NULL, &tmp_inter);
			for (uint32 q = 1; q < cnt; q++)
			{
				SiftScopeReadMask km;

				sift_scope_rmask_members(m, &mk[q], 1, NULL, 0, NULL, &km);
				sift_colk->bits_and(tmp_inter.want, km.want, words);
				pfree(km.want);
			}
			sift_colk->bits_or(mask->want, tmp_inter.want, words);
			pfree(tmp_inter.want);
		}
		mask->kept = sift_colk->bits_count(mask->want, words);
		pfree(ukeys);
		pfree(uncov);
		return;
	}
	/* check-memory: allow cached per-key granule bitmasks bounded by SIFT_ROUTE_KEY_MASK_CACHE_MAX */
	kmasks = palloc0_array(uint64, slab_words);
	/* check-memory: allow one granule bitmask scratch buffer for multi-key intersection */
	inter = palloc_array(uint64, words);
	for (uint32 u = 0; u < nukeys; u++)
	{
		SiftScopeReadMask km;

		CHECK_FOR_INTERRUPTS();
		sift_scope_rmask_members(m, &ukeys[u], 1, NULL, 0, NULL, &km);
		memcpy(kmasks + (Size) u * words, km.want, (Size) words * sizeof(uint64));
		pfree(km.want);
	}
	for (uint32 ui = 0; ui < nuncov; ui++)
	{
		const uint32 j = uncov[ui];
		const int64 *mk = multi->keys + multi->offs[j];
		const uint32 cnt = multi->cnts[j];
		const uint32 u0 = sift_i64_lower_bound(ukeys, nukeys, mk[0]);

		memcpy(inter, kmasks + (Size) u0 * words, (Size) words * sizeof(uint64));
		for (uint32 q = 1; q < cnt; q++)
		{
			const uint32 uq = sift_i64_lower_bound(ukeys, nukeys, mk[q]);

			sift_colk->bits_and(inter, kmasks + (Size) uq * words, words);
		}
		sift_colk->bits_or(mask->want, inter, words);
	}
	mask->kept = sift_colk->bits_count(mask->want, words);
	pfree(inter);
	pfree(kmasks);
	pfree(ukeys);
	pfree(uncov);
}
