/*
 * col/f2/cube/pair_ckpt_cow.c - CoW member-addressable PairCheckpointV2 overlay
 * and incremental block-patching checkpoint publication.
 */
#include "core/host.h"

#include "core/cmp.h"
#include "core/memtrack.h"
#include "core/u64set.h"
#include "col/f2/cube/int.h"
#include "col/f2/cube/pair_ckpt.h"
#include "col/f2/cube/probe.h"
#include "col/f2/cube/wire.h"

static const uint32 cow_stage_runs = 4096U;

typedef struct CowStage
{
	int64		members[SIFT_PAIR_CKPT_V2_BLOCK];
	uint32		run_off[SIFT_PAIR_CKPT_V2_BLOCK + 1];
	uint16		nmembers;
	bool		all_single;
	bool		has_mult;
	int64	   *keys;
	uint64	   *mults;
	uint32		nruns;
	uint32		rcap;
} CowStage;

typedef struct CowBlockBuf
{
	int64		members[SIFT_PAIR_CKPT_V2_BLOCK];
	uint32		run_off[SIFT_PAIR_CKPT_V2_BLOCK + 1];
	uint16		nmembers;
	int64	   *keys;
	uint64	   *mults;
	uint32		nruns;
	uint32		rcap;
	uint64		npairs;
} CowBlockBuf;

typedef struct Pck2OverlayProbe
{
	SiftScopePairProbe probe;
	MemoryContext mcxt;
	SiftScopeSection sec;
	SiftPairCkptV2Hdr h;
	SiftScopePairMap *edits;
	int64	   *changed;
	uint32		nchanged;
	/* 1-block decode cache for point lookups into sec */
	uint64		cached_blk;
	CowBlockBuf cblk;
	char	   *raw_buf;
	uint32		raw_cap;
	/* Active member keys buffer for lookup_member / ordinal_at / key_at */
	int64	   *cur_keys;
	uint32		cur_cap;
	/* Optional materialized pool for rare full-rebuild fallback */
	SiftScopePool mat_pool;
	SiftScopeSection mat_sec;
	bool		has_mat;
} Pck2OverlayProbe;

static bool
cow_read_hdr(const SiftScopeSection *s, SiftPairCkptV2Hdr *h)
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
cow_read_block(const SiftScopeSection *s, const SiftPairCkptV2Hdr *h, uint64 idx, SiftPairBlockV2 *blk)
{
	sift_scope_bytes_read(s, h->blocks_off + idx * sizeof(*blk), sizeof(*blk), blk);
}

static bool
cow_find_block(const SiftScopeSection *s, const SiftPairCkptV2Hdr *h, int64 member,
			   uint64 *bidx_out, SiftPairBlockV2 *blk_out)
{
	uint64		lo = 0,
				hi = h->nblocks;

	while (lo < hi)
	{
		uint64		mid = lo + (hi - lo) / 2;
		SiftPairBlockV2 b;

		cow_read_block(s, h, mid, &b);
		if (b.first_member <= member)
			lo = mid + 1;
		else
			hi = mid;
	}
	if (lo == 0)
		return false;
	*bidx_out = lo - 1;
	if (blk_out != NULL)
		cow_read_block(s, h, lo - 1, blk_out);
	return true;
}

static bool
cow_in_changed(const int64 *changed, uint32 nchanged, int64 member)
{
	uint32		lo = 0,
				hi = nchanged;

	while (lo < hi)
	{
		uint32		mid = lo + (hi - lo) / 2;

		if (changed[mid] < member)
			lo = mid + 1;
		else
			hi = mid;
	}
	return lo < nchanged && changed[lo] == member;
}

static void
cow_decode_block(const SiftScopeSection *s, const SiftPairCkptV2Hdr *h, uint64 bidx,
				 char **raw_buf, uint32 *raw_cap, CowBlockBuf *out)
{
	SiftPairBlockV2 blk;
	WireCur		cur;
	int64		cur_mem;
	bool		singleton,
				has_mult;

	cow_read_block(s, h, bidx, &blk);
	if (blk.data_len > *raw_cap)
	{
		*raw_cap = Max(blk.data_len, (uint32) 1024);
		*raw_buf = *raw_buf != NULL ? repalloc(*raw_buf, *raw_cap) : palloc(*raw_cap);
	}
	if (blk.data_len > 0)
		sift_scope_bytes_read(s, h->data_off + blk.data_off, blk.data_len, *raw_buf);
	wire_cur(&cur, *raw_buf, blk.data_len);
	cur_mem = blk.first_member;
	singleton = (blk.flags & SIFT_PCK2_BLK_SINGLETON) != 0;
	has_mult = (blk.flags & SIFT_PCK2_BLK_HAS_MULT) != 0;
	out->nmembers = blk.nmembers;
	out->nruns = 0;
	out->npairs = 0;
	out->run_off[0] = 0;
	for (uint16 i = 0; i < blk.nmembers && !cur.bad; i++)
	{
		uint64		nd;
		int64		k = 0;

		if (i > 0)
			cur_mem = (int64) ((uint64) cur_mem + wire_get_var(&cur));
		out->members[i] = cur_mem;
		nd = singleton ? 1 : wire_get_var(&cur);
		for (uint64 j = 0; j < nd && !cur.bad; j++)
		{
			uint64		mult;

			k = j == 0 ? wire_unzig(wire_get_var(&cur)) : (int64) ((uint64) k + wire_get_var(&cur));
			mult = has_mult ? wire_get_var(&cur) + 1 : 1;
			if (out->nruns + 1 > out->rcap)
			{
				const Size	bytes = sift_alloc_grow(out->rcap * sizeof(int64),
													((Size) out->nruns + 1) * sizeof(int64),
													"pair checkpoint decode runs");

				SIFT_REGROW(out->keys, bytes);
				SIFT_REGROW(out->mults, bytes);
				out->rcap = bytes / sizeof(int64);
			}
			out->keys[out->nruns] = k;
			out->mults[out->nruns] = mult;
			out->nruns++;
			out->npairs += mult;
		}
		out->run_off[i + 1] = out->nruns;
	}
	SIFT_INVARIANT(!cur.bad && cur.p == cur.end, "invalid pair checkpoint block");
}

static void
cow_ensure_cached_blk(Pck2OverlayProbe *p, uint64 bidx)
{
	MemoryContext oldcx;

	if (p->cached_blk == bidx)
		return;
	oldcx = MemoryContextSwitchTo(p->mcxt);
	cow_decode_block(&p->sec, &p->h, bidx, &p->raw_buf, &p->raw_cap, &p->cblk);
	MemoryContextSwitchTo(oldcx);
	p->cached_blk = bidx;
}

static void
cow_push_cur_key(Pck2OverlayProbe *p, uint32 *ncur, int64 key)
{
	if (*ncur >= p->cur_cap)
	{
		MemoryContext oldcx = MemoryContextSwitchTo(p->mcxt);
		const Size	bytes = sift_alloc_grow(p->cur_cap * sizeof(int64),
											((Size) *ncur + 1) * sizeof(int64),
											"pair overlay member keys");

		SIFT_REGROW(p->cur_keys, bytes);
		p->cur_cap = bytes / sizeof(int64);
		MemoryContextSwitchTo(oldcx);
	}
	p->cur_keys[(*ncur)++] = key;
}

static bool
cow_lookup_member(void *arg, int64 member, uint64 *first, uint64 *end)
{
	Pck2OverlayProbe *p = arg;
	uint32		ncur = 0;

	if (p->nchanged > 0 && cow_in_changed(p->changed, p->nchanged, member))
	{
		if (p->edits != NULL)
		{
			SiftScopeOwners it = sift_spm_owners(p->edits, member);
			uint32		ord;

			while (sift_spm_next(&it, &ord))
				cow_push_cur_key(p, &ncur, sift_spm_key_of(p->edits, ord));
		}
		*first = 0;
		*end = ncur;
		return ncur > 0;
	}
	if (p->h.nblocks == 0)
		return false;
	{
		uint64		bidx;
		uint16		lo = 0,
					hi;

		if (!cow_find_block(&p->sec, &p->h, member, &bidx, NULL))
			return false;
		cow_ensure_cached_blk(p, bidx);
		hi = p->cblk.nmembers;
		while (lo < hi)
		{
			uint16		mid = lo + (hi - lo) / 2;

			if (p->cblk.members[mid] < member)
				lo = mid + 1;
			else
				hi = mid;
		}
		if (lo >= p->cblk.nmembers || p->cblk.members[lo] != member)
			return false;
		for (uint32 r = p->cblk.run_off[lo]; r < p->cblk.run_off[lo + 1]; r++)
			for (uint64 q = 0; q < p->cblk.mults[r]; q++)
				cow_push_cur_key(p, &ncur, p->cblk.keys[r]);
		*first = 0;
		*end = ncur;
		return ncur > 0;
	}
}

static uint32
cow_ordinal_at(void *arg pg_attribute_unused(), uint64 pos)
{
	return (uint32) pos;
}

static int64
cow_key_at(void *arg, uint32 pos)
{
	const Pck2OverlayProbe *p = arg;

	return p->cur_keys[pos];
}

static bool
cow_range_hits(void *arg, int64 lo, int64 hi)
{
	Pck2OverlayProbe *p = arg;
	uint64		bidx = 0;

	if (p->edits != NULL && sift_spm_range_hits(p->edits, lo, hi))
		return true;
	if (p->h.nblocks == 0)
		return false;
	if (!cow_find_block(&p->sec, &p->h, lo, &bidx, NULL))
		bidx = 0;
	for (; bidx < p->h.nblocks; bidx++)
	{
		SiftPairBlockV2 blk;

		cow_read_block(&p->sec, &p->h, bidx, &blk);
		if (blk.first_member > hi)
			return false;
		cow_ensure_cached_blk(p, bidx);
		for (uint16 i = 0; i < p->cblk.nmembers; i++)
		{
			int64		m = p->cblk.members[i];

			if (m > hi)
				return false;
			if (m >= lo && !cow_in_changed(p->changed, p->nchanged, m))
				return true;
		}
	}
	return false;
}

static void
cow_scan_range(void *arg, int64 lo, int64 hi,
			   void (*cb) (void *ctx, int64 member, int64 key), void *ctx)
{
	Pck2OverlayProbe *p = arg;

	if (p->edits != NULL)
	{
		uint32		at = sift_spm_member_lower_bound(p->edits, lo);

		for (; at < p->edits->nmembers; at++)
		{
			SiftScopeMemberSpan sp = sift_spm_member_at(p->edits, at);

			if (sp.id > hi)
				break;
			for (uint64 j = sp.first; j < sp.end; j++)
				cb(ctx, sp.id, sift_spm_key_of(p->edits, sift_spm_ordinal_at(p->edits, j)));
		}
	}
	if (p->h.nblocks == 0)
		return;
	{
		uint64		bidx = 0;

		if (!cow_find_block(&p->sec, &p->h, lo, &bidx, NULL))
			bidx = 0;
		for (; bidx < p->h.nblocks; bidx++)
		{
			SiftPairBlockV2 blk;

			cow_read_block(&p->sec, &p->h, bidx, &blk);
			if (blk.first_member > hi)
				break;
			cow_ensure_cached_blk(p, bidx);
			for (uint16 i = 0; i < p->cblk.nmembers; i++)
			{
				int64		m = p->cblk.members[i];

				if (m > hi)
					return;
				if (m < lo || cow_in_changed(p->changed, p->nchanged, m))
					continue;
				for (uint32 r = p->cblk.run_off[i]; r < p->cblk.run_off[i + 1]; r++)
					for (uint64 q = 0; q < p->cblk.mults[r]; q++)
						cb(ctx, m, p->cblk.keys[r]);
			}
		}
	}
}

static void
cow_push_block(SiftPairBlockV2 **blocks, uint64 *nblocks, uint64 *bcap, SiftPairBlockV2 blk)
{
	if (*nblocks == *bcap)
	{
		*bcap = *bcap == 0 ? 16 : *bcap * 2;
		/* check-memory: allow 24-byte block directory holds 1 entry per 256 members */
		*blocks = *blocks == NULL ? palloc(sizeof(**blocks) * (*bcap)) :
			repalloc(*blocks, sizeof(**blocks) * (*bcap));
	}
	(*blocks)[(*nblocks)++] = blk;
}

static void
cow_stage_flush(CowStage *st, SiftScopePool *pool, StringInfo buf,
				SiftPairBlockV2 **blocks, uint64 *nblocks, uint64 *bcap, bool *any_mult)
{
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
	cow_push_block(blocks, nblocks, bcap, blk);
	st->nmembers = 0;
	st->nruns = 0;
	st->run_off[0] = 0;
	st->all_single = true;
	st->has_mult = false;
}

static void
cow_stage_emit_member(CowStage *st, int64 member, const int64 *keys, const uint64 *mults, uint32 nr,
					  SiftScopePool *pool, StringInfo buf,
					  SiftPairBlockV2 **blocks, uint64 *nblocks, uint64 *bcap, bool *any_mult,
					  uint64 *new_members, uint64 *new_pairs)
{
	uint32		start;

	if (nr == 0)
		return;
	if (st->nmembers == SIFT_PAIR_CKPT_V2_BLOCK ||
		(st->nmembers > 0 && st->nruns + nr > cow_stage_runs))
		cow_stage_flush(st, pool, buf, blocks, nblocks, bcap, any_mult);
	start = st->nruns;
	if (st->nruns + nr > st->rcap)
	{
		const Size	bytes = sift_alloc_grow(st->rcap * sizeof(int64),
											((Size) st->nruns + nr) * sizeof(int64),
											"pair checkpoint cow runs");

		SIFT_REGROW(st->keys, bytes);
		SIFT_REGROW(st->mults, bytes);
		st->rcap = bytes / sizeof(int64);
	}
	for (uint32 j = 0; j < nr; j++)
	{
		st->keys[st->nruns] = keys[j];
		st->mults[st->nruns] = mults[j];
		st->nruns++;
		if (mults[j] > 1)
			st->has_mult = true;
		*new_pairs += mults[j];
	}
	st->members[st->nmembers++] = member;
	st->run_off[st->nmembers] = st->nruns;
	if (nr != 1 || st->mults[start] != 1)
		st->all_single = false;
	(*new_members)++;
	if (st->nmembers == SIFT_PAIR_CKPT_V2_BLOCK || st->nruns >= cow_stage_runs)
		cow_stage_flush(st, pool, buf, blocks, nblocks, bcap, any_mult);
}

static void
cow_emit_edited_member(Pck2OverlayProbe *p, int64 member, CowStage *st, SiftScopePool *pool, StringInfo buf,
					   SiftPairBlockV2 **blocks, uint64 *nblocks, uint64 *bcap, bool *any_mult,
					   int64 **ek, uint64 **em, uint32 *ecap, uint64 *new_members, uint64 *new_pairs)
{
	uint32		nr = 0;

	if (p->edits == NULL)
		return;
	{
		SiftScopeOwners it = sift_spm_owners(p->edits, member);
		uint32		ord;

		while (sift_spm_next(&it, &ord))
		{
			int64		k = sift_spm_key_of(p->edits, ord);

			if (nr > 0 && (*ek)[nr - 1] == k)
				(*em)[nr - 1]++;
			else
			{
				if (nr == *ecap)
				{
					const Size	bytes = sift_alloc_grow(*ecap * sizeof(int64),
														((Size) nr + 1) * sizeof(int64),
														"pair checkpoint edit runs");

					SIFT_REGROW(*ek, bytes);
					SIFT_REGROW(*em, bytes);
					*ecap = bytes / sizeof(int64);
				}
				(*ek)[nr] = k;
				(*em)[nr] = 1;
				nr++;
			}
		}
	}
	cow_stage_emit_member(st, member, *ek, *em, nr, pool, buf, blocks, nblocks, bcap, any_mult,
						  new_members, new_pairs);
}

static void
cow_write_pck2(void *arg, SiftScopeWrite *out)
{
	Pck2OverlayProbe *p = arg;
	SiftScopePool pool;
	StringInfoData buf;
	CowStage	st = {0};
	CowBlockBuf dec = {0};
	SiftPairBlockV2 *blocks = NULL;
	uint64		nblocks = 0,
				bcap = 0;
	bool		any_mult = false;
	int64		delta_members = 0,
				delta_pairs = 0;
	uint32		ci = 0;
	int64	   *ek = NULL;
	uint64	   *em = NULL;
	uint32		ecap = 0;
	SiftPairCkptV2Hdr hdr = {0};

	if (p->nchanged == 0)
	{
		sift_scope_stream_range(out, &p->sec, 0, p->sec.len);
		return;
	}
	if (p->h.nblocks == 0)
	{
		if (p->edits != NULL && p->edits->nmembers > 0)
		{
			sift_pck2_write_pairs(out, p->edits);
			return;
		}
		hdr.magic = SIFT_PAIR_CKPT_V2_MAGIC;
		hdr.version = SIFT_PAIR_CKPT_V2_VER;
		hdr.flags = SIFT_PCK2_EXACT;
		hdr.blocks_off = sizeof(hdr);
		hdr.data_off = sizeof(hdr);
		sift_scope_write(out, &hdr, sizeof(hdr));
		sift_scope_write_pad(out);
		return;
	}

	sift_scpool_init(&pool, CurrentMemoryContext, SIFT_SCOPE_POOL_INLINE);
	initStringInfo(&buf);
	st.all_single = true;

	for (uint64 b = 0; b < p->h.nblocks; b++)
	{
		SiftPairBlockV2 blk,
					next_blk = {0};
		const bool	has_next = (b + 1 < p->h.nblocks);
		uint32		ci_end;

		CHECK_FOR_INTERRUPTS();
		cow_read_block(&p->sec, &p->h, b, &blk);
		if (has_next)
			cow_read_block(&p->sec, &p->h, b + 1, &next_blk);
		ci_end = ci;
		while (ci_end < p->nchanged && (!has_next || p->changed[ci_end] < next_blk.first_member))
			ci_end++;

		if (ci_end == ci)
		{
			/* Untouched block: copy raw encoded bytes verbatim without decoding. */
			SiftPairBlockV2 out_blk = blk;

			out_blk.data_off = pool.len;
			if (blk.data_len > 0)
				sift_scpool_append_section(&pool, &p->sec, p->h.data_off + blk.data_off, blk.data_len);
			if (blk.flags & SIFT_PCK2_BLK_HAS_MULT)
				any_mult = true;
			cow_push_block(&blocks, &nblocks, &bcap, out_blk);
			continue;
		}

		/* Touched block: decode only this block, merge with changed[ci..ci_end), re-encode. */
		cow_decode_block(&p->sec, &p->h, b, &p->raw_buf, &p->raw_cap, &dec);
		{
			uint16		oi = 0;
			uint32		cj = ci;
			uint64		new_mem = 0,
						new_pairs = 0;

			while (oi < dec.nmembers || cj < ci_end)
			{
				if (oi < dec.nmembers && (cj == ci_end || dec.members[oi] < p->changed[cj]))
				{
					uint32		r0 = dec.run_off[oi];
					uint32		nr = dec.run_off[oi + 1] - r0;

					cow_stage_emit_member(&st, dec.members[oi], dec.keys + r0, dec.mults + r0, nr,
										  &pool, &buf, &blocks, &nblocks, &bcap, &any_mult,
										  &new_mem, &new_pairs);
					oi++;
				}
				else if (oi < dec.nmembers && dec.members[oi] == p->changed[cj])
				{
					cow_emit_edited_member(p, p->changed[cj], &st, &pool, &buf, &blocks, &nblocks, &bcap,
										   &any_mult, &ek, &em, &ecap, &new_mem, &new_pairs);
					oi++;
					cj++;
				}
				else
				{
					cow_emit_edited_member(p, p->changed[cj], &st, &pool, &buf, &blocks, &nblocks, &bcap,
										   &any_mult, &ek, &em, &ecap, &new_mem, &new_pairs);
					cj++;
				}
			}
			cow_stage_flush(&st, &pool, &buf, &blocks, &nblocks, &bcap, &any_mult);
			delta_members += (int64) new_mem - (int64) dec.nmembers;
			delta_pairs += (int64) new_pairs - (int64) dec.npairs;
		}
		ci = ci_end;
	}

	hdr.magic = SIFT_PAIR_CKPT_V2_MAGIC;
	hdr.version = SIFT_PAIR_CKPT_V2_VER;
	hdr.flags = SIFT_PCK2_EXACT | (any_mult ? SIFT_PCK2_MULT : 0);
	hdr.nmembers = (uint64) ((int64) p->h.nmembers + delta_members);
	hdr.npairs = (uint64) ((int64) p->h.npairs + delta_pairs);
	hdr.nblocks = nblocks;
	hdr.blocks_off = sizeof(hdr);
	hdr.data_off = sizeof(hdr) + nblocks * sizeof(SiftPairBlockV2);
	sift_scope_write(out, &hdr, sizeof(hdr));
	if (nblocks > 0)
		sift_scope_write(out, blocks, nblocks * sizeof(SiftPairBlockV2));
	if (pool.len > 0)
	{
		SiftScopeSection dsec = sift_scpool_section(&pool);

		sift_scope_stream_range(out, &dsec, 0, dsec.len);
	}
	sift_scope_write_pad(out);

	if (blocks != NULL) pfree(blocks);
	if (st.keys != NULL) pfree(st.keys);
	if (st.mults != NULL) pfree(st.mults);
	if (dec.keys != NULL) pfree(dec.keys);
	if (dec.mults != NULL) pfree(dec.mults);
	if (ek != NULL) pfree(ek);
	if (em != NULL) pfree(em);
	pfree(buf.data);
	sift_scpool_close(&pool);
}

static SiftScopePairMap *
cow_materialize(void *arg)
{
	Pck2OverlayProbe *p = arg;
	SiftScopeWrite sw;

	if (!p->has_mat)
	{
		MemoryContext oldcx = MemoryContextSwitchTo(p->mcxt);

		sift_scpool_init(&p->mat_pool, p->mcxt, SIFT_SCOPE_POOL_INLINE);
		sw = (SiftScopeWrite) {.append = sift_scpool_write_cb, .arg = &p->mat_pool};
		cow_write_pck2(p, &sw);
		p->mat_sec = sift_scpool_section(&p->mat_pool);
		p->has_mat = true;
		MemoryContextSwitchTo(oldcx);
	}
	return sift_pck2_pairmap(&p->mat_sec);
}

static void
cow_close(void *arg)
{
	Pck2OverlayProbe *p = arg;

	if (p->has_mat)
		sift_scpool_close(&p->mat_pool);
	if (p->edits != NULL)
		sift_spm_free(p->edits);
	if (p->changed != NULL)
		pfree(p->changed);
	if (p->cblk.keys != NULL)
		pfree(p->cblk.keys);
	if (p->cblk.mults != NULL)
		pfree(p->cblk.mults);
	if (p->raw_buf != NULL)
		pfree(p->raw_buf);
	if (p->cur_keys != NULL)
		pfree(p->cur_keys);
	pfree(p);
}

SiftScopePairMap *
sift_pck2_overlay_pairmap(const SiftScopeSection *s, SiftScopePairMap *edits,
						  const int64 *changed, uint32 nchanged, uint32 hint_nkeys)
{
	SiftPairCkptV2Hdr h;
	Pck2OverlayProbe *p;
	SiftScopePairMap *pm;

	if (!cow_read_hdr(s, &h))
		return NULL;
	p = palloc0(sizeof(*p));
	p->mcxt = CurrentMemoryContext;
	p->sec = *s;
	p->h = h;
	p->edits = edits;
	p->cached_blk = UINT64_MAX;
	if (nchanged > 0)
	{
		uint32		u = 0;

		p->changed = palloc_array(int64, nchanged);
		memcpy(p->changed, changed, (Size) nchanged * sizeof(int64));
		qsort(p->changed, nchanged, sizeof(int64), sift_cmp_i64);
		for (uint32 i = 0; i < nchanged; i++)
			if (u == 0 || p->changed[u - 1] != p->changed[i])
				p->changed[u++] = p->changed[i];
		p->nchanged = u;
	}
	p->probe = (SiftScopePairProbe) {
		.arg = p,
		.key_at = cow_key_at,
		.ordinal_at = cow_ordinal_at,
		.close = cow_close,
		.lookup_member = cow_lookup_member,
		.range_hits = cow_range_hits,
		.write_pck2 = cow_write_pck2,
		.materialize = cow_materialize,
		.scan_range = cow_scan_range,
		.repeat = (h.flags & SIFT_PCK2_MULT) != 0,
		.lazy_keys = true
	};
	pm = palloc0(sizeof(*pm));
	pm->probe = &p->probe;
	pm->nmembers = (uint32) h.nmembers;
	pm->nkeys = hint_nkeys + (edits != NULL ? edits->nkeys : 0);
	pm->npairs = h.npairs;
	return pm;
}

static void
cow_add_key_cb(void *ctx, int64 member pg_attribute_unused(), int64 key)
{
	(void) sift_u64set_add((SiftU64Set *) ctx, (uint64) key);
}

static void
cow_mark_member_set(const SiftScopePairMap *pm, int64 member, SiftU64Set *seen)
{
	SiftScopeOwners it = sift_spm_owners(pm, member);
	uint32		ord;

	while (sift_spm_next(&it, &ord))
		(void) sift_u64set_add(seen, (uint64) sift_spm_key_of(pm, ord));
}

int64 *
sift_pck2_keys_touched(const SiftScopePairMap *pm, const SiftScopeGranSource *src,
					   uint32 lo, uint32 hi, uint32 *n)
{
	SiftU64Set	seen;
	SiftEntHome *runs = NULL;
	MemoryContext gcx = NULL;
	int64	   *keys;
	uint32		nk = 0;

	*n = 0;
	if (lo >= hi)
		return palloc(sizeof(int64));
	sift_u64set_init(&seen, 64);
	for (uint32 g = lo; g < hi; g++)
	{
		SiftScopeGranHead h = {0};

		CHECK_FOR_INTERRUPTS();
		src->head(src->arg, g, &h);
		if (h.nrows == 0)
			continue;
		if (h.member.has_min_max && !sift_spm_range_hits(pm, h.member.min, h.member.max))
			continue;
		if (h.member.has_min_max && h.member.nnull == 0 && h.member.min == h.member.max)
		{
			cow_mark_member_set(pm, h.member.min, &seen);
			continue;
		}
		if (src->runs != NULL)
		{
			uint32		nr;

			if (runs == NULL)
				runs = palloc(sizeof(SiftEntHome) << SIFT_GRANULE_ROW_BITS);
			nr = src->runs(src->arg, g, runs);
			for (uint32 i = 0; i < nr; i++)
				cow_mark_member_set(pm, runs[i].entity_id, &seen);
		}
		else if (src->rows != NULL)
		{
			SiftScopeRows rows = {0};
			const SiftScopeDictMap *map = NULL;
			MemoryContext prev_cx;
			bool		have_prev = false;
			int64		prev_m = 0;

			if (gcx == NULL)
				gcx = sift_mem_allocset_create(CurrentMemoryContext, "scope refresh touched");
			prev_cx = MemoryContextSwitchTo(gcx);
			src->rows(src->arg, g, &rows, &map);
			MemoryContextSwitchTo(prev_cx);
			for (uint32 r = 0; r < rows.n; r++)
			{
				int64		m;

				if (rows.member_null != NULL && rows.member_null[r])
					continue;
				m = rows.member[r];
				if (have_prev && m == prev_m)
					continue;
				have_prev = true;
				prev_m = m;
				cow_mark_member_set(pm, m, &seen);
			}
			MemoryContextReset(gcx);
		}
		else if (h.member.has_min_max)
			pm->probe->scan_range(pm->probe->arg, h.member.min, h.member.max, cow_add_key_cb, &seen);
		else
			pm->probe->scan_range(pm->probe->arg, PG_INT64_MIN, PG_INT64_MAX, cow_add_key_cb, &seen);
	}
	if (runs != NULL)
		pfree(runs);
	if (gcx != NULL)
		MemoryContextDelete(gcx);
	keys = palloc(sizeof(int64) * Max(seen.n, (uint64) 1));
	for (uint64 i = 0; i < seen.mask + 1; i++)
		if ((seen.used[i / 64] >> (i % 64)) & 1)
			keys[nk++] = (int64) seen.key[i];
	sift_u64set_free(&seen);
	if (nk > 1)
		qsort(keys, nk, sizeof(int64), sift_cmp_i64);
	*n = nk;
	return keys;
}

typedef struct NodeEntCtx
{
	const SiftScopeMeta *old;
	const SiftScopeL1Node *nd;
	int64	  **ents;
	uint32	   *n;
	uint32	   *cap;
	bool		have_last;
	int64		last;
} NodeEntCtx;

static void
cow_node_ent_cb(void *ctx, int64 member, int64 key pg_attribute_unused())
{
	NodeEntCtx *c = ctx;

	if (c->have_last && c->last == member)
		return;
	c->have_last = true;
	c->last = member;
	if (!sift_scope_node_has_member(c->old, c->nd, member))
		return;
	if (*c->n == *c->cap)
	{
		const uint32 new_cap = *c->cap == 0 ? 64 : *c->cap * 2;

		*c->ents = *c->ents == NULL ? palloc(sizeof(int64) * new_cap) : repalloc(*c->ents, sizeof(int64) * new_cap);
		*c->cap = new_cap;
	}
	(*c->ents)[(*c->n)++] = member;
}

void
sift_pck2_collect_node_ents(const SiftScopeMeta *old, const SiftScopeL1Node *nd,
							const SiftScopePairMap *pm, int64 **ents, uint32 *n, uint32 *cap)
{
	NodeEntCtx	c = {.old = old, .nd = nd, .ents = ents, .n = n, .cap = cap};

	if (pm->probe != NULL && pm->probe->lazy_keys)
	{
		pm->probe->scan_range(pm->probe->arg, nd->member_lo, nd->member_hi, cow_node_ent_cb, &c);
		return;
	}
	for (uint32 at = sift_spm_member_lower_bound(pm, nd->member_lo); at < pm->nmembers; at++)
	{
		int64		id = sift_spm_member_at(pm, at).id;

		if (id > nd->member_hi)
			break;
		cow_node_ent_cb(&c, id, 0);
	}
}
