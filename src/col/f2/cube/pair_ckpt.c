/*
 * col/f2/cube/pair_ckpt.c - compact PairCheckpointV2 (SEC_SCOPE_PAIR_CKPT_V2, 0x041F)
 * and O(1)-RAM streaming pair iterators & merge-diff.
 */
#include "core/host.h"
#include "core/bounds.h"

#include "core/cmp.h"
#include "core/u64set.h"
#include "core/memtrack.h"
#include "col/f2/cube/int.h"
#include "col/f2/cube/pair_ckpt.h"
#include "col/f2/cube/probe.h"
#include "col/f2/cube/wire.h"

static const uint32 pck2_stage_runs = 4096U;

bool
sift_pck2_read_hdr(const SiftScopeSection *s, SiftPairCkptV2Hdr *h)
{
	uint64		max_blocks;

	if (s->len < sizeof(*h))
		return false;
	sift_scope_bytes_read(s, 0, sizeof(*h), h);
	if (h->magic != SIFT_PAIR_CKPT_V2_MAGIC || h->version != SIFT_PAIR_CKPT_V2_VER ||
		(h->flags & ~(SIFT_PCK2_EXACT | SIFT_PCK2_MULT)) != 0 ||
		h->blocks_off != sizeof(*h) || h->blocks_off > s->len)
		return false;
	max_blocks = (s->len - h->blocks_off) / sizeof(SiftPairBlockV2);
	if (h->nblocks > max_blocks)
		return false;
	if (h->data_off != h->blocks_off + h->nblocks * sizeof(SiftPairBlockV2) || h->data_off > s->len)
		return false;
	if (h->nmembers == 0)
		return h->nblocks == 0 && h->npairs == 0;
	return h->nblocks > 0;
}

static inline void
pck2_read_block(const SiftScopeSection *s, const SiftPairCkptV2Hdr *h, uint64 idx, SiftPairBlockV2 *blk)
{
	sift_scope_bytes_read(s, h->blocks_off + idx * sizeof(*blk), sizeof(*blk), blk);
}

bool
sift_pck2_check(const SiftScopeSection *s)
{
	sift_phase_visit(sift_resource_id(scope_pair_ckpt_v2, pck2_check_visits, count));
	SiftPairCkptV2Hdr h;
	uint64		data_cap;
	uint64		sum_mem = 0;
	int64		prev_first = 0;

	if (!sift_pck2_read_hdr(s, &h))
		return false;
	data_cap = s->len - h.data_off;
	for (uint64 i = 0; i < h.nblocks; i++)
	{
		SiftPairBlockV2 blk;

		pck2_read_block(s, &h, i, &blk);
		if (blk.nmembers == 0 || blk.nmembers > SIFT_PAIR_CKPT_V2_BLOCK ||
			(blk.flags & ~(SIFT_PCK2_BLK_SINGLETON | SIFT_PCK2_BLK_HAS_MULT)) != 0 ||
			blk.data_off > data_cap || blk.data_len > data_cap - blk.data_off)
			return false;
		if (i > 0 && blk.first_member <= prev_first)
			return false;
		prev_first = blk.first_member;
		sum_mem += blk.nmembers;
	}
	return sum_mem == h.nmembers;
}

bool
sift_pck2_exact(const SiftScopeSection *s)
{
	SiftPairCkptV2Hdr h;

	if (!sift_pck2_read_hdr(s, &h))
		return false;
	return (h.flags & SIFT_PCK2_EXACT) != 0;
}

/* ---------------------------------------------------------------------------
 * 1. Streaming PairCheckpointV2 writer
 * ------------------------------------------------------------------------- */

typedef SiftPck2Stage Pck2Stage;

void
sift_pck2_stage_flush(SiftPck2Stage *st, SiftScopePool *pool, StringInfo buf,
					  SiftPairBlockV2 **blocks, uint64 *nblocks, uint64 *bcap, bool *any_mult)
{
	sift_phase_visit(sift_resource_id(scope_pair_ckpt_v2, stage_flush_visits, count));
	uint16		bflags = 0;
	SiftPairBlockV2 blk;

	if (st->nmembers == 0)
		return;
	if (st->all_single)
		bflags |= SIFT_PCK2_BLK_SINGLETON;
	if (st->has_mult)
	{
		bflags |= SIFT_PCK2_BLK_HAS_MULT;
		*any_mult = true;
	}
	resetStringInfo(buf);
	for (uint16 i = 0; i < st->nmembers; i++)
	{
		uint32		r0 = st->run_off[i];
		uint32		r1 = st->run_off[i + 1];
		uint32		nd = r1 - r0;

		if (i > 0)
			wire_put_var(buf, (uint64) st->members[i] - (uint64) st->members[i - 1]);
		if (!(bflags & SIFT_PCK2_BLK_SINGLETON))
			wire_put_var(buf, nd);
		for (uint32 j = 0; j < nd; j++)
		{
			int64		k = st->keys[r0 + j];

			if (j == 0)
				wire_put_var(buf, wire_zig(k));
			else
				wire_put_var(buf, (uint64) k - (uint64) st->keys[r0 + j - 1]);
			if (bflags & SIFT_PCK2_BLK_HAS_MULT)
				wire_put_var(buf, st->mults[r0 + j] - 1);
		}
	}
	blk.first_member = st->members[0];
	blk.data_off = pool->len;
	blk.data_len = (uint32) buf->len;
	blk.nmembers = st->nmembers;
	blk.flags = bflags;
	sift_scpool_append(pool, buf->data, (uint64) buf->len);
	if (*nblocks == *bcap)
	{
		*bcap = *bcap == 0 ? 16 : *bcap * 2;
		/* check-memory: allow 24-byte block directory holds 1 entry per 256 members */
		*blocks = *blocks == NULL ? palloc(sizeof(**blocks) * (*bcap)) :
			repalloc(*blocks, sizeof(**blocks) * (*bcap));
	}
	(*blocks)[(*nblocks)++] = blk;
	st->nmembers = 0;
	st->nruns = 0;
	st->run_off[0] = 0;
	st->all_single = true;
	st->has_mult = false;
}

void
sift_pck2_write_assembled(SiftScopeWrite *out, uint64 nmembers, uint64 npairs, bool any_mult,
						  const SiftPairBlockV2 *blocks, uint64 nblocks, SiftScopePool *pool)
{
	SiftPairCkptV2Hdr hdr = {0};

	hdr.magic = SIFT_PAIR_CKPT_V2_MAGIC;
	hdr.version = SIFT_PAIR_CKPT_V2_VER;
	hdr.flags = SIFT_PCK2_EXACT | (any_mult ? SIFT_PCK2_MULT : 0);
	hdr.nmembers = nmembers;
	hdr.npairs = npairs;
	hdr.nblocks = nblocks;
	hdr.blocks_off = sizeof(hdr);
	hdr.data_off = sizeof(hdr) + nblocks * sizeof(SiftPairBlockV2);
	sift_scope_write(out, &hdr, sizeof(hdr));
	if (nblocks > 0)
		sift_scope_write(out, blocks, nblocks * sizeof(SiftPairBlockV2));
	if (pool->len > 0)
	{
		SiftScopeSection dsec = sift_scpool_section(pool);

		sift_scope_stream_range(out, &dsec, 0, dsec.len);
	}
	sift_scope_write_pad(out);
}

void
sift_pck2_write_iter(SiftScopeWrite *out, SiftPairIter *it, MemoryContext mcxt, uint64 pool_limit)
{
	sift_phase_visit(sift_resource_id(scope_pair_ckpt_v2, pck2_write_iter_visits, count));
	SiftScopePool pool;
	StringInfoData buf;
	Pck2Stage	st = {0};
	SiftPairBlockV2 *blocks = NULL;
	uint64		nblocks = 0;
	uint64		bcap = 0;
	uint64		total_members = 0;
	uint64		total_pairs = 0;
	bool		any_mult = false;
	bool		have_cur = false;
	int64		cur_member = 0;
	uint32		cur_start = 0;
	SiftPairRun run;

	sift_scpool_init(&pool, mcxt, pool_limit);
	initStringInfo(&buf);
	st.all_single = true;
	while (sift_pair_iter_next(it, &run))
	{
		if (have_cur && run.member != cur_member)
		{
			uint32		nd = st.nruns - cur_start;

			SIFT_INVARIANT(st.nmembers < lengthof(st.members), "pair checkpoint block capacity");
			st.members[st.nmembers++] = cur_member;
			st.run_off[st.nmembers] = st.nruns;
			if (nd != 1 || st.mults[cur_start] != 1)
				st.all_single = false;
			total_members++;
			if (st.nmembers == SIFT_PAIR_CKPT_V2_BLOCK || st.nruns >= pck2_stage_runs)
				sift_pck2_stage_flush(&st, &pool, &buf, &blocks, &nblocks, &bcap, &any_mult);
			cur_start = st.nruns;
		}
		if (!have_cur || run.member != cur_member)
		{
			have_cur = true;
			cur_member = run.member;
			cur_start = st.nruns;
		}
		if (st.nruns + 1 > st.rcap)
		{
			const Size bytes = sift_alloc_grow(st.rcap * sizeof(int64), ((Size) st.nruns + 1) * sizeof(int64),
											  "pair checkpoint runs");

			SIFT_REGROW(st.keys, bytes);
			SIFT_REGROW(st.mults, bytes);
			st.rcap = bytes / sizeof(int64);
		}
		st.keys[st.nruns] = run.key;
		st.mults[st.nruns] = run.mult;
		st.nruns++;
		if (run.mult > 1)
			st.has_mult = true;
		total_pairs += run.mult;
	}
	if (have_cur)
	{
		uint32		nd = st.nruns - cur_start;

		SIFT_INVARIANT(st.nmembers < lengthof(st.members), "pair checkpoint block capacity");
		st.members[st.nmembers++] = cur_member;
		st.run_off[st.nmembers] = st.nruns;
		if (nd != 1 || st.mults[cur_start] != 1)
			st.all_single = false;
		total_members++;
		sift_pck2_stage_flush(&st, &pool, &buf, &blocks, &nblocks, &bcap, &any_mult);
	}
	sift_pck2_write_assembled(out, total_members, total_pairs, any_mult, blocks, nblocks, &pool);
	if (blocks != NULL)
		pfree(blocks);
	if (st.keys != NULL)
		pfree(st.keys);
	if (st.mults != NULL)
		pfree(st.mults);
	pfree(buf.data);
	sift_scpool_close(&pool);
}

void
sift_pck2_write_pairs(SiftScopeWrite *out, const SiftScopePairMap *pm)
{
	SiftPairIter *it;

	if (pm->probe != NULL && pm->probe->write_pck2 != NULL)
	{
		pm->probe->write_pck2(pm->probe->arg, out);
		return;
	}
	it = sift_spm_iter_open(pm);
	sift_pck2_write_iter(out, it, CurrentMemoryContext, SIFT_SCOPE_POOL_INLINE);
	sift_pair_iter_close(it);
}

/* ---------------------------------------------------------------------------
 * 2. Point lookup in PairCheckpointV2
 * ------------------------------------------------------------------------- */

bool
sift_pck2_find_block(const SiftScopeSection *s, const SiftPairCkptV2Hdr *h, int64 member, uint64 *bidx_out, SiftPairBlockV2 *blk_out)
{
	sift_phase_visit(sift_resource_id(scope_pair_ckpt_v2, pck2_find_block_visits, count));
	uint64		lo = 0,
				hi = h->nblocks;

	while (lo < hi)
	{
		uint64		mid = lo + (hi - lo) / 2;
		SiftPairBlockV2 b;

		pck2_read_block(s, h, mid, &b);
		if (b.first_member <= member)
			lo = mid + 1;
		else
			hi = mid;
	}
	if (lo == 0)
		return false;
	*bidx_out = lo - 1;
	if (blk_out != NULL)
		pck2_read_block(s, h, lo - 1, blk_out);
	return true;
}

uint32
sift_pck2_lookup(const SiftScopeSection *s, int64 member, int64 *keys, uint32 max)
{
	sift_phase_visit(sift_resource_id(scope_pair_ckpt_v2, pck2_lookup_visits, count));
	SiftPairCkptV2Hdr h;
	SiftPairBlockV2 blk;
	uint64		bidx;
	char	   *raw;
	char	   *owned = NULL;
	WireCur		cur;
	int64		cur_mem;
	bool		singleton,
				has_mult;

	if (!sift_pck2_read_hdr(s, &h) || h.nblocks == 0 || !sift_pck2_find_block(s, &h, member, &bidx, &blk))
		return 0;
	raw = (char *) sift_scope_bytes_view(s, h.data_off + blk.data_off, blk.data_len, &owned);
	wire_cur(&cur, raw, blk.data_len);
	cur_mem = blk.first_member;
	singleton = (blk.flags & SIFT_PCK2_BLK_SINGLETON) != 0;
	has_mult = (blk.flags & SIFT_PCK2_BLK_HAS_MULT) != 0;
	for (uint16 i = 0; i < blk.nmembers && !cur.bad; i++)
	{
		uint64		nd;
		int64		k = 0;

		if (i > 0)
			cur_mem = (int64) ((uint64) cur_mem + wire_get_var(&cur));
		nd = singleton ? 1 : wire_get_var(&cur);
		if (cur_mem == member)
		{
			uint64		total = 0;

			for (uint64 j = 0; j < nd && !cur.bad; j++)
			{
				uint64		mult;

				k = j == 0 ? wire_unzig(wire_get_var(&cur)) : (int64) ((uint64) k + wire_get_var(&cur));
				mult = has_mult ? wire_get_var(&cur) + 1 : 1;
				for (uint64 q = 0; q < mult; q++)
				{
					if (total < max)
						keys[total] = k;
					total++;
				}
			}
			if (owned != NULL)
				pfree(owned);
			return (uint32) Min(total, (uint64) PG_UINT32_MAX);
		}
		if (cur_mem > member)
			break;
		for (uint64 j = 0; j < nd && !cur.bad; j++)
		{
			(void) wire_get_var(&cur);
			if (has_mult)
				(void) wire_get_var(&cur);
		}
	}
	if (owned != NULL)
		pfree(owned);
	return 0;
}

/* ---------------------------------------------------------------------------
 * 3. O(1)-RAM streaming iterators (PairCheckpointV2, legacy route, PairMap)
 * ------------------------------------------------------------------------- */

typedef struct Pck2Iter
{
	SiftPairIter base;
	const SiftScopeSection *s;
	SiftPairCkptV2Hdr h;
	uint64		blk_idx;
	SiftPairBlockV2 blk;
	char	   *buf;
	uint32		buf_cap;
	WireCur		cur;
	uint16		mem_idx;
	int64		cur_mem;
	uint64		keys_rem;
	uint64		key_idx;
	int64		prev_key;
} Pck2Iter;

static inline void
pck2_fetch_block_bytes(const SiftScopeSection *s, const SiftPairCkptV2Hdr *h, uint64 idx,
					   SiftPairBlockV2 *blk, char **buf, uint32 *cap, WireCur *cur)
{
	sift_phase_visit(sift_resource_id(scope_pair_ckpt_v2, pck2_fetch_block_bytes_visits, count));
	pck2_read_block(s, h, idx, blk);
	if (blk->data_len > *cap)
	{
		*cap = Max(blk->data_len, (uint32) 1024);
		*buf = *buf ? repalloc(*buf, *cap) : palloc(*cap);
	}
	if (blk->data_len > 0)
		sift_scope_bytes_read(s, h->data_off + blk->data_off, blk->data_len, *buf);
	wire_cur(cur, *buf, blk->data_len);
}

static bool
pck2_iter_next(void *arg, SiftPairRun *out)
{
	sift_phase_visit(sift_resource_id(scope_pair_ckpt_v2, pck2_iter_next_visits, count));
	Pck2Iter   *it = arg;

	for (;;)
	{
		if (it->keys_rem > 0)
		{
			int64		k = it->key_idx == 0 ? wire_unzig(wire_get_var(&it->cur)) :
				(int64) ((uint64) it->prev_key + wire_get_var(&it->cur));
			uint64		mult = (it->blk.flags & SIFT_PCK2_BLK_HAS_MULT) ? wire_get_var(&it->cur) + 1 : 1;

			if (it->cur.bad)
				return false;
			it->prev_key = k;
			it->key_idx++;
			it->keys_rem--;
			*out = (SiftPairRun) {it->cur_mem, k, mult};
			return true;
		}
		if (it->mem_idx >= it->blk.nmembers)
		{
			if (it->blk_idx >= it->h.nblocks)
				return false;
			pck2_fetch_block_bytes(it->s, &it->h, it->blk_idx++, &it->blk, &it->buf, &it->buf_cap, &it->cur);
			it->mem_idx = 0;
			it->cur_mem = it->blk.first_member;
			it->keys_rem = 0;
			it->key_idx = 0;
		}
		if (it->mem_idx > 0)
			it->cur_mem = (int64) ((uint64) it->cur_mem + wire_get_var(&it->cur));
		it->keys_rem = (it->blk.flags & SIFT_PCK2_BLK_SINGLETON) ? 1 : wire_get_var(&it->cur);
		it->key_idx = 0;
		it->mem_idx++;
		if (it->cur.bad)
			return false;
	}
}

static void
pck2_iter_close(void *arg)
{
	sift_phase_visit(sift_resource_id(scope_pair_ckpt_v2, pck2_iter_close_visits, count));
	Pck2Iter   *it = arg;

	if (it->buf != NULL)
		pfree(it->buf);
	pfree(it);
}

SiftPairIter *
sift_pck2_iter_open(const SiftScopeSection *s)
{
	sift_phase_visit(sift_resource_id(scope_pair_ckpt_v2, pck2_iter_open_visits, count));
	Pck2Iter   *it = palloc0(sizeof(*it));

	if (!sift_pck2_read_hdr(s, &it->h))
	{
		pfree(it);
		return NULL;
	}
	it->base.next = pck2_iter_next;
	it->base.close = pck2_iter_close;
	it->base.arg = it;
	it->s = s;
	return &it->base;
}

SiftPairIter *
sift_pck2_iter_open_from(const SiftScopeSection *s, int64 start_member)
{
	Pck2Iter   *it = (Pck2Iter *) sift_pck2_iter_open(s);
	uint64		bidx;

	if (it == NULL || it->h.nblocks == 0 || !sift_pck2_find_block(s, &it->h, start_member, &bidx, NULL))
		return (SiftPairIter *) it;
	it->blk_idx = bidx;
	pck2_fetch_block_bytes(it->s, &it->h, it->blk_idx++, &it->blk, &it->buf, &it->buf_cap, &it->cur);
	it->cur_mem = it->blk.first_member;
	while (it->mem_idx < it->blk.nmembers && !it->cur.bad)
	{
		uint64		nd;

		if (it->mem_idx > 0) it->cur_mem = (int64) ((uint64) it->cur_mem + wire_get_var(&it->cur));
		nd = (it->blk.flags & SIFT_PCK2_BLK_SINGLETON) ? 1 : wire_get_var(&it->cur);
		it->mem_idx++;
		if (it->cur_mem >= start_member) { it->keys_rem = nd; return &it->base; }
		for (uint64 j = 0; j < nd && !it->cur.bad; j++)
		{
			(void) wire_get_var(&it->cur);
			if (it->blk.flags & SIFT_PCK2_BLK_HAS_MULT) (void) wire_get_var(&it->cur);
		}
	}
	return &it->base;
}

typedef struct SpmIter
{
	SiftPairIter base;
	const SiftScopePairMap *pm;
	uint32		m_idx;
	SiftScopeMemberSpan span;
	uint64		pos;
} SpmIter;

static bool
spm_iter_next(void *arg, SiftPairRun *out)
{
	sift_phase_visit(sift_resource_id(scope_pair_ckpt_v2, spm_iter_next_visits, count));
	SpmIter    *it = arg;

	while (it->pos >= it->span.end)
	{
		if (it->m_idx >= it->pm->nmembers)
			return false;
		it->span = sift_spm_member_at(it->pm, it->m_idx++);
		it->pos = it->span.first;
	}
	{
		int64		k = sift_spm_key_of(it->pm, sift_spm_ordinal_at(it->pm, it->pos++));
		uint64		mult = 1;

		while (it->pos < it->span.end &&
			   sift_spm_key_of(it->pm, sift_spm_ordinal_at(it->pm, it->pos)) == k)
		{
			it->pos++;
			mult++;
		}
		*out = (SiftPairRun) {it->span.id, k, mult};
		return true;
	}
}

static void
iter_free_cb(void *arg)
{
	sift_phase_visit(sift_resource_id(scope_pair_ckpt_v2, spm_iter_close_visits, count));
	pfree(arg);
}

SiftPairIter *
sift_spm_iter_open(const SiftScopePairMap *pm)
{
	sift_phase_visit(sift_resource_id(scope_pair_ckpt_v2, spm_iter_open_visits, count));
	SpmIter    *it = palloc0(sizeof(*it));

	it->base.next = spm_iter_next;
	it->base.close = iter_free_cb;
	it->base.arg = it;
	it->pm = pm;
	return &it->base;
}

SiftPairIter *
sift_spm_iter_open_from(const SiftScopePairMap *pm, int64 start_member)
{
	SpmIter    *it = (SpmIter *) sift_spm_iter_open(pm);

	it->m_idx = sift_spm_member_lower_bound(pm, start_member);
	return &it->base;
}

typedef struct RouteIter
{
	SiftPairIter base;
	SiftRouteView v;
	uint32		m_idx;
	int64		cur_mem;
	uint64		pos;
	uint64		end;
} RouteIter;

static bool
route_iter_next(void *arg, SiftPairRun *out)
{
	sift_phase_visit(sift_resource_id(scope_pair_ckpt_v2, route_iter_next_visits, count));
	RouteIter  *it = arg;

	while (it->pos >= it->end)
	{
		uint32		ref;
		uint32		count = 1;
		uint64		first;

		if (it->m_idx >= it->v.h.nentities)
			return false;
		sift_scope_bytes_read(it->v.s, it->v.ids + (uint64) it->m_idx * sizeof(int64), sizeof(int64), &it->cur_mem);
		sift_scope_bytes_read(it->v.s, it->v.refs + (uint64) it->m_idx * sizeof(uint32), sizeof(uint32), &ref);
		first = it->v.refs / sizeof(uint32) + it->m_idx;
		if (ref & SIFT_ENT_ROUTE_MULTI)
		{
			uint32		off = ref & ~SIFT_ENT_ROUTE_MULTI;

			sift_scope_bytes_read(it->v.s, it->v.over + (uint64) off * sizeof(uint32), sizeof(uint32), &count);
			first = it->v.over / sizeof(uint32) + off + 1;
		}
		it->pos = first;
		it->end = first + count;
		it->m_idx++;
	}
	{
		uint32		ord;
		int64		k;
		uint64		mult = 1;

		sift_scope_bytes_read(it->v.s, it->pos++ * sizeof(uint32), sizeof(uint32), &ord);
		sift_scope_bytes_read(it->v.s, it->v.keys + (uint64) ord * sizeof(int64), sizeof(int64), &k);
		while (it->pos < it->end)
		{
			uint32		next_ord;
			int64		next_k;

			sift_scope_bytes_read(it->v.s, it->pos * sizeof(uint32), sizeof(uint32), &next_ord);
			sift_scope_bytes_read(it->v.s, it->v.keys + (uint64) next_ord * sizeof(int64), sizeof(int64), &next_k);
			if (next_k != k)
				break;
			it->pos++;
			mult++;
		}
		*out = (SiftPairRun) {it->cur_mem, k, mult};
		return true;
	}
}

SiftPairIter *
sift_ent_route_iter_open(const SiftScopeSection *s)
{
	SiftRouteView v;
	RouteIter  *it;

	sift_phase_visit(sift_resource_id(scope_pair_ckpt_v2, ent_route_iter_open_visits, count));
	if (!sift_ent_route_view_open(s, &v))
		return NULL;
	it = palloc0(sizeof(*it));
	it->v = v;
	it->base = (SiftPairIter) {.next = route_iter_next, .close = iter_free_cb, .arg = it};
	return &it->base;
}

SiftPairIter *
sift_scope_member_iter_open(const SiftScopeMeta *m)
{
	if (m->pair_ckpt_v2.len > 0)
		return sift_pck2_iter_open(&m->pair_ckpt_v2);
	if (m->member_keys.len > 0)
		return sift_ent_route_iter_open(&m->member_keys);
	return NULL;
}

/* ---------------------------------------------------------------------------
 * 4. O(1)-RAM streaming merge-diff of two sorted pair iterators
 * ------------------------------------------------------------------------- */

static inline int
pair_run_cmp(const SiftPairRun *a, const SiftPairRun *b)
{
	if (a->member != b->member)
		return a->member < b->member ? -1 : 1;
	return a->key < b->key ? -1 : a->key > b->key;
}

void
sift_pair_iter_diff(SiftPairIter *old_it, SiftPairIter *new_it,
					SiftPairDiffCb cb, void *cb_arg,
					uint64 *old_pairs, uint64 *new_pairs)
{
	sift_phase_visit(sift_resource_id(scope_pair_ckpt_v2, pair_iter_diff_visits, count));
	SiftPairRun a = {0},
				b = {0};
	bool		ha = old_it != NULL && sift_pair_iter_next(old_it, &a);
	bool		hb = new_it != NULL && sift_pair_iter_next(new_it, &b);
	uint64		op = 0,
				np = 0;

	while (ha || hb)
	{
		int			c = !hb ? -1 : !ha ? 1 : pair_run_cmp(&a, &b);

		if (c < 0)
		{
			op += a.mult;
			cb(cb_arg, a.member, a.key, a.mult, 0);
			ha = sift_pair_iter_next(old_it, &a);
		}
		else if (c > 0)
		{
			np += b.mult;
			cb(cb_arg, b.member, b.key, 0, b.mult);
			hb = sift_pair_iter_next(new_it, &b);
		}
		else
		{
			op += a.mult;
			np += b.mult;
			if (a.mult != b.mult)
				cb(cb_arg, a.member, a.key, a.mult, b.mult);
			ha = sift_pair_iter_next(old_it, &a);
			hb = sift_pair_iter_next(new_it, &b);
		}
	}
	if (old_pairs != NULL)
		*old_pairs = op;
	if (new_pairs != NULL)
		*new_pairs = np;
}

/* ---------------------------------------------------------------------------
 * 5. Lazy 1-block-cached SiftScopePairMap view over PairCheckpointV2
 * ------------------------------------------------------------------------- */

typedef struct Pck2Probe
{
	SiftScopePairProbe probe;
	MemoryContext mcxt;
	const SiftScopeSection *s;
	SiftPairCkptV2Hdr h;
	int64	   *keys;
	uint32		nkeys;
	uint32	   *blk_mem_base;
	uint64		cached_blk;
	uint16		cached_nmem;
	int64		cached_mem[SIFT_PAIR_CKPT_V2_BLOCK];
	uint32		cached_off[SIFT_PAIR_CKPT_V2_BLOCK + 1];
	uint32	   *cached_ords;
	uint32		cached_ords_cap;
	char	   *raw_buf;
	uint32		raw_cap;
} Pck2Probe;

static uint32
pck2_key_ord(const Pck2Probe *p, int64 key)
{
	const int64 *at = bsearch(&key, p->keys, p->nkeys, sizeof(int64), sift_cmp_i64);

	SIFT_INVARIANT(at != NULL, "pair checkpoint v2: key not in dictionary");
	return (uint32) (at - p->keys);
}

static void
pck2_decode_block(Pck2Probe *p, SiftPairBlockV2 blk, WireCur cur)
{
	sift_phase_visit(sift_resource_id(scope_pair_ckpt_v2, pck2_decode_block_visits, count));
	int64		cur_mem;
	bool		singleton,
				has_mult;
	uint32		nords = 0;

	cur_mem = blk.first_member;
	singleton = (blk.flags & SIFT_PCK2_BLK_SINGLETON) != 0;
	has_mult = (blk.flags & SIFT_PCK2_BLK_HAS_MULT) != 0;
	p->cached_nmem = blk.nmembers;
	p->cached_off[0] = 0;
	for (uint16 i = 0; i < blk.nmembers && !cur.bad; i++)
	{
		uint64		nd;
		int64		k = 0;

		if (i > 0)
			cur_mem = (int64) ((uint64) cur_mem + wire_get_var(&cur));
		p->cached_mem[i] = cur_mem;
		nd = singleton ? 1 : wire_get_var(&cur);
		for (uint64 j = 0; j < nd && !cur.bad; j++)
		{
			uint64		mult;
			uint32		ord;

			k = j == 0 ? wire_unzig(wire_get_var(&cur)) : (int64) ((uint64) k + wire_get_var(&cur));
			mult = has_mult ? wire_get_var(&cur) + 1 : 1;
			ord = pck2_key_ord(p, k);
			if (mult > MaxAllocSize / sizeof(uint32) - nords)
				ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("too many pair checkpoint ordinals"), errhint("Reduce the number of pairs per member.")));
			if (nords + mult > p->cached_ords_cap)
			{
				const Size bytes = sift_alloc_grow(p->cached_ords_cap * sizeof(uint32),
												  (nords + mult) * sizeof(uint32), "pair checkpoint ordinals");

				SIFT_REGROW(p->cached_ords, bytes);
				p->cached_ords_cap = bytes / sizeof(uint32);
			}
			for (uint64 q = 0; q < mult; q++)
				p->cached_ords[nords++] = ord;
		}
		p->cached_off[i + 1] = nords;
	}
	SIFT_INVARIANT(!cur.bad && cur.p == cur.end, "invalid pair checkpoint block");
}

static void
pck2_probe_load(Pck2Probe *p, uint64 blk_idx)
{
	SiftPairBlockV2 blk;
	WireCur		cur;
	MemoryContext oldcx;

	if (p->cached_blk == blk_idx)
		return;
	oldcx = MemoryContextSwitchTo(p->mcxt);
	pck2_fetch_block_bytes(p->s, &p->h, blk_idx, &blk, &p->raw_buf, &p->raw_cap, &cur);
	pck2_decode_block(p, blk, cur);
	MemoryContextSwitchTo(oldcx);
	p->cached_blk = blk_idx;
}

static uint32
pck2_probe_lower_bound(void *arg, int64 member)
{
	sift_phase_visit(sift_resource_id(scope_pair_ckpt_v2, pck2_probe_lower_bound_visits, count));
	Pck2Probe  *p = arg;
	uint64		bidx;
	uint16		mlo = 0,
				mhi;

	if (p->h.nblocks == 0 || !sift_pck2_find_block(p->s, &p->h, member, &bidx, NULL))
		return 0;
	pck2_probe_load(p, bidx);
	mhi = p->cached_nmem;
	while (mlo < mhi)
	{
		uint16		mid = mlo + (mhi - mlo) / 2;

		if (p->cached_mem[mid] < member)
			mlo = mid + 1;
		else
			mhi = mid;
	}
	return p->blk_mem_base[bidx] + mlo;
}

static SiftScopeMemberSpan
pck2_probe_member_at(void *arg, uint32 pos)
{
	sift_phase_visit(sift_resource_id(scope_pair_ckpt_v2, pck2_probe_member_at_visits, count));
	Pck2Probe  *p = arg;
	uint64		lo = 0,
				hi = p->h.nblocks;
	uint64		bidx;
	uint32		local;

	while (lo < hi)
	{
		uint64		mid = lo + (hi - lo) / 2;

		if (p->blk_mem_base[mid + 1] <= pos)
			lo = mid + 1;
		else
			hi = mid;
	}
	bidx = lo;
	pck2_probe_load(p, bidx);
	local = pos - p->blk_mem_base[bidx];
	return (SiftScopeMemberSpan) {
		p->cached_mem[local],
		(bidx << 32) | p->cached_off[local],
		(bidx << 32) | p->cached_off[local + 1]
	};
}

static uint32
pck2_probe_ordinal_at(void *arg, uint64 pos)
{
	sift_phase_visit(sift_resource_id(scope_pair_ckpt_v2, pck2_probe_ordinal_at_visits, count));
	Pck2Probe  *p = arg;
	uint64		bidx = pos >> 32;
	uint32		off = (uint32) pos;

	pck2_probe_load(p, bidx);
	return p->cached_ords[off];
}

static int64
pck2_probe_key_at(void *arg, uint32 pos)
{
	sift_phase_visit(sift_resource_id(scope_pair_ckpt_v2, pck2_probe_key_at_visits, count));
	const Pck2Probe *p = arg;

	return p->keys[pos];
}

static void
pck2_probe_close(void *arg)
{
	sift_phase_visit(sift_resource_id(scope_pair_ckpt_v2, pck2_probe_close_visits, count));
	Pck2Probe  *p = arg;

	if (p->keys != NULL)
		pfree(p->keys);
	if (p->blk_mem_base != NULL)
		pfree(p->blk_mem_base);
	if (p->cached_ords != NULL)
		pfree(p->cached_ords);
	if (p->raw_buf != NULL)
		pfree(p->raw_buf);
	pfree(p);
}

SiftScopePairMap *
sift_pck2_pairmap(const SiftScopeSection *s)
{
	sift_phase_visit(sift_resource_id(scope_pair_ckpt_v2, pck2_pairmap_visits, count));
	SiftPairCkptV2Hdr h;
	Pck2Probe  *p;
	SiftScopePairMap *pm;
	SiftPairIter *it;
	SiftPairRun run;
	SiftU64Set	seen;
	uint32		nk = 0,
				nsingle = 0;
	int64	   *keys;
	bool		has_cur = false;
	int64		cur_mem = 0;
	uint64		cur_cnt = 0;
	uint32		mem_base = 0;

	if (!sift_pck2_read_hdr(s, &h))
		return NULL;
	p = palloc0(sizeof(*p));
	p->mcxt = CurrentMemoryContext;
	p->s = s;
	p->h = h;
	p->cached_blk = UINT64_MAX;
	/* check-memory: allow 4 bytes per 256-member block (1/64th of member_ids) */
	p->blk_mem_base = palloc(sizeof(uint32) * (h.nblocks + 1));
	for (uint64 i = 0; i < h.nblocks; i++)
	{
		SiftPairBlockV2 blk;

		pck2_read_block(s, &h, i, &blk);
		p->blk_mem_base[i] = mem_base;
		mem_base += blk.nmembers;
	}
	p->blk_mem_base[h.nblocks] = mem_base;

	sift_u64set_init(&seen, 64);
	it = sift_pck2_iter_open(s);
	while (sift_pair_iter_next(it, &run))
	{
		(void) sift_u64set_add(&seen, (uint64) run.key);
		if (has_cur && run.member != cur_mem)
		{
			if (cur_cnt == 1)
				nsingle++;
			else if (!p->probe.has_multi)
			{
				p->probe.has_multi = true;
				p->probe.first_multi = cur_mem;
			}
			cur_cnt = 0;
		}
		has_cur = true;
		cur_mem = run.member;
		cur_cnt += run.mult;
	}
	if (has_cur)
	{
		if (cur_cnt == 1)
			nsingle++;
		else if (!p->probe.has_multi)
		{
			p->probe.has_multi = true;
			p->probe.first_multi = cur_mem;
		}
	}
	sift_pair_iter_close(it);
	keys = palloc_array(int64, seen.n);
	for (uint64 i = 0; i < seen.mask + 1; i++)
		if ((seen.used[i / 64] >> (i % 64)) & 1)
			keys[nk++] = (int64) seen.key[i];
	sift_u64set_free(&seen);
	qsort(keys, nk, sizeof(int64), sift_cmp_i64);
	p->keys = keys;
	p->nkeys = nk;
	p->probe = (SiftScopePairProbe) {
		.arg = p,
		.lower_bound = pck2_probe_lower_bound,
		.member_at = pck2_probe_member_at,
		.key_at = pck2_probe_key_at,
		.ordinal_at = pck2_probe_ordinal_at,
		.close = pck2_probe_close,
		.nsingle = nsingle,
		.repeat = (h.flags & SIFT_PCK2_MULT) != 0,
		.has_multi = p->probe.has_multi,
		.first_multi = p->probe.first_multi
	};
	pm = palloc0(sizeof(*pm));
	pm->probe = &p->probe;
	pm->nmembers = (uint32) h.nmembers;
	pm->nkeys = nk;
	pm->npairs = h.npairs;
	return pm;
}
