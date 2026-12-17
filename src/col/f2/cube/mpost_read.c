/*
 * col/f2/cube/mpost_read.c - validation, lookup, merge and refresh-merge for
 * partition-local physical member postings (SEC_SCOPE_MEMBER_POSTINGS, 0x0420).
 */
#include "core/memtrack.h"
#include "core/host.h"
#include "core/bounds.h"

#include "core/cmp.h"
#include "col/f2/cube/mpost.h"
#include "col/f2/cube/native_v3.h"
#include "col/f2/cube/wire.h"
#include "col/f2/preagg/stats_test.h"
#include "col/f2/rdep.h"

static bool
mpost_read_hdr(const SiftScopeSection *s, SiftMemberPostHdr *h, uint64 *total_blocks)
{
	uint64		parts_end;
	uint64		nb;

	if (s->len < sizeof(*h))
		return false;
	sift_scope_bytes_read(s, 0, sizeof(*h), h);
	if (!((h->magic == SIFT_MPOST_MAGIC && h->version == SIFT_MPOST_VER) ||
		  (h->magic == SIFT_MPOST_V2_MAGIC && h->version == SIFT_MPOST_V2_VER)) ||
		(h->flags & ~SIFT_MPOST_HDR_RDEP) != 0 ||
		((h->flags & SIFT_MPOST_HDR_RDEP) == 0 && h->reserved != 0) ||
		h->parts_off != sizeof(*h) || h->parts_off > s->len)
		return false;
	if ((h->flags & SIFT_MPOST_HDR_RDEP) != 0 &&
		(h->reserved < sizeof(SiftRdepDirHdr) || (uint64) h->reserved > s->len ||
		 h->data_off > s->len - h->reserved))
		return false;
	if ((uint64) h->nparts > (s->len - h->parts_off) / sizeof(SiftMemberPostPart))
		return false;
	parts_end = h->parts_off + (uint64) h->nparts * sizeof(SiftMemberPostPart);
	if (h->blocks_off != parts_end || h->blocks_off > h->data_off || h->data_off > s->len)
		return false;
	if ((h->data_off - h->blocks_off) % sizeof(SiftMemberPostBlock) != 0)
		return false;
	nb = (h->data_off - h->blocks_off) / sizeof(SiftMemberPostBlock);
	if (total_blocks != NULL)
		*total_blocks = nb;
	return true;
}

static bool
decode_member_grans(WireCur *cur, bool is_v2, uint32 ngranules, uint32 **grans, uint32 *gcap, uint32 *ng_out, bool emit)
{
	sift_phase_visit(sift_resource_id(scope_pair_ckpt_v2, decode_member_grans_visits, count));
	uint64		tag = wire_get_var(cur);
	uint32		ng = 0;
	bool		is_bitmap;
	uint64		payload_n;

	if (cur->bad)
		return false;
	if (is_v2 && (tag & 1) == 0)
	{
		uint64		g = tag >> 1;

		if (g >= ngranules)
		{
			cur->bad = true;
			return false;
		}
		if (emit)
		{
			if (*gcap == 0)
			{
				*gcap = 64;
				*grans = palloc(sizeof(uint32) * (*gcap));
			}
			(*grans)[0] = (uint32) g;
		}
		if (ng_out != NULL)
			*ng_out = 1;
		return true;
	}
	is_bitmap = is_v2 ? ((tag & 3) == 3) : ((tag & 1) != 0);
	payload_n = is_v2 ? (tag >> 2) : (tag >> 1);
	if (is_bitmap)
	{
		uint64		nbits = payload_n;
		uint64		nbytes;
		const uint8 *bm;
		bool		any_bit = false;

		if (nbits == 0 || nbits > ngranules)
		{
			cur->bad = true;
			return false;
		}
		nbytes = (nbits + 7) / 8;
		if ((uint64) (cur->end - cur->p) < nbytes)
		{
			cur->bad = true;
			return false;
		}
		bm = (const uint8 *) cur->p;
		if ((nbits & 7) != 0 && (bm[nbytes - 1] & ~((1U << (nbits & 7)) - 1)) != 0)
		{
			cur->bad = true;
			return false;
		}
		for (uint64 bi = 0; bi < nbytes; bi++)
		{
			uint8		v = bm[bi];

			if (v == 0)
				continue;
			any_bit = true;
			if (!emit)
				continue;
			while (v != 0)
			{
				uint32		bit = (uint32) __builtin_ctz(v);
				uint32		g = (uint32) (bi * 8 + bit);

				if (ng == *gcap)
				{
					*gcap = *gcap == 0 ? 64 : *gcap * 2;
					*grans = *grans == NULL ? palloc(sizeof(uint32) * (*gcap)) : repalloc(*grans, sizeof(uint32) * (*gcap));
				}
				(*grans)[ng++] = g;
				v &= (uint8) (v - 1);
			}
		}
		if (!any_bit)
		{
			cur->bad = true;
			return false;
		}
		cur->p += nbytes;
	}
	else
	{
		uint64		nruns = payload_n;
		uint64		prev_end = 0;

		if (nruns == 0 || nruns > ngranules)
		{
			cur->bad = true;
			return false;
		}
		for (uint64 r = 0; r < nruns; r++)
		{
			uint64		delta = wire_get_var(cur);
			uint64		rlen_m1 = wire_get_var(cur);
			uint64		rlen;
			uint64		start;

			if (cur->bad || delta >= ngranules || rlen_m1 >= ngranules)
			{
				cur->bad = true;
				return false;
			}
			rlen = rlen_m1 + 1;
			start = prev_end + delta;
			if (start >= ngranules || rlen > ngranules - start)
			{
				cur->bad = true;
				return false;
			}
			if (emit)
			{
				if (ng + (uint32) rlen > *gcap)
				{
					uint32		need = ng + (uint32) rlen;

					*gcap = Max(Max(*gcap * 2, need), 64U);
					*grans = *grans == NULL ? palloc(sizeof(uint32) * (*gcap)) : repalloc(*grans, sizeof(uint32) * (*gcap));
				}
				for (uint32 q = 0; q < (uint32) rlen; q++)
					(*grans)[ng++] = (uint32) start + q;
			}
			prev_end = start + rlen;
		}
	}
	if (ng_out != NULL)
		*ng_out = ng;
	return !cur->bad;
}

static bool
mpost_step_member(WireCur *cur, int64 *cur_mem, int64 member_hi)
{
	uint64		delta = wire_get_var(cur);

	if (cur->bad || delta == 0 || delta > (uint64) PG_INT64_MAX - (uint64) *cur_mem)
	{
		cur->bad = true;
		return false;
	}
	*cur_mem = (int64) ((uint64) *cur_mem + delta);
	if (*cur_mem > member_hi)
	{
		cur->bad = true;
		return false;
	}
	return true;
}

static bool
mpost_validate_block(const SiftScopeSection *s, const SiftMemberPostHdr *h, uint64 data_cap,
					 const SiftMemberPostPart *p, const SiftMemberPostBlock *blk, int64 *last_member_out)
{
	char	   *owned = NULL;
	const char *raw;
	WireCur		cur;
	int64		cur_mem;
	bool		ok = true;

	if (blk->flags != 0 || blk->nmembers == 0 || blk->nmembers > SIFT_MPOST_BLOCK ||
		blk->data_off > data_cap || blk->data_len > data_cap - blk->data_off ||
		blk->first_member < p->member_lo || blk->first_member > p->member_hi)
		return false;
	raw = sift_scope_bytes_view(s, h->data_off + blk->data_off, blk->data_len, &owned);
	wire_cur(&cur, raw, blk->data_len);
	cur_mem = blk->first_member;
	for (uint16 i = 0; i < blk->nmembers; i++)
	{
		if (i > 0 && !mpost_step_member(&cur, &cur_mem, p->member_hi))
		{
			ok = false;
			break;
		}
		if (!decode_member_grans(&cur, h->version == SIFT_MPOST_V2_VER, p->ngranules, NULL, NULL, NULL, false))
		{
			ok = false;
			break;
		}
	}
	if (ok && (cur.bad || cur.p != cur.end))
		ok = false;
	if (owned != NULL)
		pfree(owned);
	if (ok && last_member_out != NULL)
		*last_member_out = cur_mem;
	return ok;
}

static bool
mpost_validate_part(const SiftScopeSection *s, const SiftMemberPostHdr *h, uint64 nb, uint64 data_cap,
					const SiftMemberPostPart *p)
{
	uint64		sum_members = 0;
	int64		prev_member = 0;

	if ((p->flags & ~(SIFT_MPOST_PART_COARSE | SIFT_MPOST_PART_BITMAP)) != 0 || p->pad != 0)
		return false;
	if ((uint64) p->block_first + p->block_count > nb)
		return false;
	if ((p->flags & SIFT_MPOST_PART_COARSE) != 0)
	{
		if (p->block_first != 0 || p->block_count != 0 ||
			(p->flags & SIFT_MPOST_PART_BITMAP) != 0 || p->member_lo > p->member_hi)
			return false;
		return true;
	}
	if (p->nmembers == 0)
		return p->block_count == 0;
	if (p->block_count == 0 || p->ngranules == 0 || p->member_lo > p->member_hi)
		return false;
	for (uint32 bi = 0; bi < p->block_count; bi++)
	{
		SiftMemberPostBlock blk;
		int64		last_member = 0;

		sift_scope_bytes_read(s, h->blocks_off + (uint64) (p->block_first + bi) * sizeof(blk), sizeof(blk), &blk);
		if (bi == 0 ? blk.first_member != p->member_lo : blk.first_member <= prev_member)
			return false;
		if (!mpost_validate_block(s, h, data_cap, p, &blk, &last_member))
			return false;
		sum_members += blk.nmembers;
		prev_member = last_member;
	}
	return sum_members == p->nmembers && prev_member == p->member_hi;
}

bool
sift_mpost_check(const SiftScopeSection *s)
{
	sift_phase_visit(sift_resource_id(scope_pair_ckpt_v2, mpost_check_visits, count));
	SiftMemberPostHdr h;
	uint64		nb = 0;
	uint64		data_cap;
	uint64		prev_pid = 0;

	if (!mpost_read_hdr(s, &h, &nb))
		return false;
	data_cap = (h.flags & SIFT_MPOST_HDR_RDEP) ? (s->len - h.reserved - h.data_off) : (s->len - h.data_off);
	if (h.flags & SIFT_MPOST_HDR_RDEP)
	{
		char	   *owned = NULL;
		const char *raw = sift_scope_bytes_view(s, s->len - h.reserved, h.reserved, &owned);
		const char *err = sift_rdep_validate(raw, h.reserved);

		if (owned != NULL)
			pfree(owned);
		if (err != NULL)
			return false;
	}
	for (uint32 i = 0; i < h.nparts; i++)
	{
		SiftMemberPostPart p;

		sift_scope_bytes_read(s, h.parts_off + (uint64) i * sizeof(p), sizeof(p), &p);
		if (i > 0 && p.part_id <= prev_pid)
			return false;
		if (!mpost_validate_part(s, &h, nb, data_cap, &p))
			return false;
		prev_pid = p.part_id;
	}
	for (uint64 i = 0; i < nb; i++)
	{
		SiftMemberPostBlock b;

		sift_scope_bytes_read(s, h.blocks_off + i * sizeof(b), sizeof(b), &b);
		if (b.flags != 0 || b.nmembers == 0 || b.nmembers > SIFT_MPOST_BLOCK ||
			b.data_off > data_cap || b.data_len > data_cap - b.data_off)
			return false;
	}
	return true;
}

static SiftMpostLookupStatus
mpost_lookup_in_part(const SiftScopeSection *s, const SiftMemberPostHdr *h, uint64 data_cap,
					 const SiftMemberPostPart *p, int64 member,
					 uint32 **grans, uint32 *gcap, uint32 *ng_out)
{
	sift_phase_visit(sift_resource_id(scope_pair_ckpt_v2, mpost_lookup_in_part_visits, count));
	uint32		lo = 0,
				hi = p->block_count;
	SiftMemberPostBlock blk;
	char	   *owned = NULL;
	const char *raw;
	WireCur		cur;
	int64		cur_mem;
	SiftMpostLookupStatus status = SIFT_MPOST_ABSENT;

	*ng_out = 0;
	if (p->block_count == 0 || member < p->member_lo || member > p->member_hi)
		return SIFT_MPOST_ABSENT;
	while (lo < hi)
	{
		uint32		mid = lo + (hi - lo) / 2;

		sift_scope_bytes_read(s, h->blocks_off + (uint64) (p->block_first + mid) * sizeof(blk), sizeof(blk), &blk);
		if (blk.first_member <= member)
			lo = mid + 1;
		else
			hi = mid;
	}
	if (lo == 0)
		return SIFT_MPOST_ABSENT;
	sift_scope_bytes_read(s, h->blocks_off + (uint64) (p->block_first + lo - 1) * sizeof(blk), sizeof(blk), &blk);
	if (blk.flags != 0 || blk.nmembers == 0 || blk.nmembers > SIFT_MPOST_BLOCK ||
		blk.data_off > data_cap || blk.data_len > data_cap - blk.data_off)
		return SIFT_MPOST_CORRUPT;
	raw = sift_scope_bytes_view(s, h->data_off + blk.data_off, blk.data_len, &owned);
	wire_cur(&cur, raw, blk.data_len);
	cur_mem = blk.first_member;
	for (uint16 i = 0; i < blk.nmembers; i++)
	{
		if (i > 0 && !mpost_step_member(&cur, &cur_mem, p->member_hi))
		{
			status = SIFT_MPOST_CORRUPT;
			break;
		}
		if (cur_mem == member)
		{
			bool		ok = decode_member_grans(&cur, h->version == SIFT_MPOST_V2_VER, p->ngranules, grans, gcap, ng_out, true);

			status = (ok && *ng_out > 0) ? SIFT_MPOST_FOUND : SIFT_MPOST_CORRUPT;
			break;
		}
		if (cur_mem > member)
			break;
		if (!decode_member_grans(&cur, h->version == SIFT_MPOST_V2_VER, p->ngranules, grans, gcap, NULL, false))
		{
			status = SIFT_MPOST_CORRUPT;
			break;
		}
	}
	if (status == SIFT_MPOST_ABSENT && cur.bad)
		status = SIFT_MPOST_CORRUPT;
	if (owned != NULL)
		pfree(owned);
	return status;
}

typedef struct SiftMpostStagedHit
{
	int64		member;
	uint32		gidx;
} SiftMpostStagedHit;

typedef struct MpostRdepLookupCtx
{
	const SiftScopeSection *sec;
	const SiftMemberPostHdr *hdr;
	uint64		data_cap;
	const SiftMemberPostPart *part_hdrs;
	const SiftMpostLayout *layouts;
	const bool *part_ok;
	uint32		nparts;
	int64		member;
	uint32	  **grans;
	uint32	   *gcap;
	SiftMpostStagedHit **hits;
	uint32	   *nhits;
	uint32	   *hcap;
	bool	   *ok;
} MpostRdepLookupCtx;

static void
mpost_rdep_part_cb(void *arg, uint32 pi)
{
	MpostRdepLookupCtx *c = (MpostRdepLookupCtx *) arg;
	uint32		ng = 0;
	SiftMpostLookupStatus st;

	if (!*c->ok)
		return;
	if (pi >= c->nparts)
	{
		*c->ok = false;
		return;
	}
	if (!c->part_ok[pi])
		return;
	st = mpost_lookup_in_part(c->sec, c->hdr, c->data_cap, &c->part_hdrs[pi],
							  c->member, c->grans, c->gcap, &ng);
	if (st == SIFT_MPOST_CORRUPT)
	{
		*c->ok = false;
		return;
	}
	if (st == SIFT_MPOST_FOUND)
	{
		SIFT_PREAGG_STAT_ADD(dep_postings_decoded, 1);
		SIFT_PREAGG_STAT_ADD(logical_slices_changed, ng);
		for (uint32 q = 0; q < ng; q++)
		{
			uint32		gidx;

			if (!sift_mpost_local_to_global(&c->layouts[pi], (*c->grans)[q], &gidx))
			{
				*c->ok = false;
				return;
			}
			if (*c->nhits == *c->hcap)
				*c->hits = sift_scope_grow_array(*c->hits, c->hcap, sizeof(**c->hits), "member posting staged hits");
			(*c->hits)[(*c->nhits)++] = (SiftMpostStagedHit) {c->member, gidx};
		}
	}
}

bool
sift_mpost_lookup_parts(const SiftScopeMeta *old, const SiftScopePartMapEntry *parts,
						const uint64 *part_ids, uint32 nparts,
						const int64 *sorted_members, uint32 nmembers,
						bool *covered, SiftMpostHitCb cb, void *cb_arg)
{
	sift_phase_visit(sift_resource_id(scope_pair_ckpt_v2, mpost_lookup_parts_visits, count));
	SiftMemberPostHdr h;
	uint64		nb = 0;
	uint64		data_cap;
	uint64		prev_pid = 0;
	uint32	   *grans = NULL;
	uint32		gcap = 0;
	bool	   *stage_cov = NULL;
	SiftMpostStagedHit *hits = NULL;
	uint32		nhits = 0,
				hcap = 0;
	bool		ok = true;

	if (old->member_postings.len == 0)
		return true;
	if (!mpost_read_hdr(&old->member_postings, &h, &nb))
		return false;
	data_cap = (h.flags & SIFT_MPOST_HDR_RDEP) ? (old->member_postings.len - h.reserved - h.data_off) : (old->member_postings.len - h.data_off);
	if (nparts > 0)
		stage_cov = palloc0(nparts * sizeof(*stage_cov));
	if ((h.flags & SIFT_MPOST_HDR_RDEP) != 0 && h.nparts > 0)
	{
		SiftMemberPostPart *phdrs = palloc_array(SiftMemberPostPart, h.nparts);
		SiftMpostLayout *layouts = palloc0_array(SiftMpostLayout, h.nparts);
		bool	   *part_ok = palloc0_array(bool, h.nparts);
		char	   *rdep_owned = NULL;
		const char *rdep_raw = sift_scope_bytes_view(&old->member_postings,
													 old->member_postings.len - h.reserved,
													 h.reserved, &rdep_owned);
		MpostRdepLookupCtx rctx = {
			.sec = &old->member_postings, .hdr = &h, .data_cap = data_cap,
			.part_hdrs = phdrs, .layouts = layouts, .part_ok = part_ok,
			.nparts = h.nparts, .grans = &grans, .gcap = &gcap,
			.hits = &hits, .nhits = &nhits, .hcap = &hcap, .ok = &ok
		};

		if (sift_rdep_validate(rdep_raw, h.reserved) != NULL)
			ok = false;
		for (uint32 pi = 0; pi < h.nparts && ok; pi++)
		{
			sift_scope_bytes_read(&old->member_postings, h.parts_off + (uint64) pi * sizeof(phdrs[pi]),
								  sizeof(phdrs[pi]), &phdrs[pi]);
			if ((pi > 0 && phdrs[pi].part_id <= prev_pid) ||
				!mpost_validate_part(&old->member_postings, &h, nb, data_cap, &phdrs[pi]))
			{
				ok = false;
				break;
			}
			prev_pid = phdrs[pi].part_id;
			if (phdrs[pi].flags & SIFT_MPOST_PART_COARSE)
				continue;
			sift_mpost_build_layout(phdrs[pi].part_id, parts, part_ids, nparts, &layouts[pi]);
			if (layouts[pi].ngranules != phdrs[pi].ngranules || layouts[pi].gen_hash != phdrs[pi].part_gen_hash)
			{
				if (layouts[pi].spans != NULL)
				{
					pfree(layouts[pi].spans);
					layouts[pi].spans = NULL;
				}
				continue;
			}
			part_ok[pi] = true;
			if (stage_cov != NULL)
				for (uint32 e = 0; e < nparts; e++)
					if (parts[e].part_gen != 0 && (part_ids != NULL ? part_ids[e] : 0) == phdrs[pi].part_id)
						stage_cov[e] = true;
		}
		for (uint32 mi = 0; mi < nmembers && ok; mi++)
		{
			rctx.member = sorted_members[mi];
			(void) sift_rdep_lookup_i64(rdep_raw, h.reserved, SIFT_RDEP_DOMAIN_SCOPE_MEMBER, 0,
										sorted_members[mi], mpost_rdep_part_cb, &rctx);
		}
		if (rdep_owned != NULL)
			pfree(rdep_owned);
		for (uint32 pi = 0; pi < h.nparts; pi++)
			if (layouts[pi].spans != NULL)
				pfree(layouts[pi].spans);
		pfree(part_ok);
		pfree(layouts);
		pfree(phdrs);
	}
	else
		for (uint32 pi = 0; pi < h.nparts && ok; pi++)
	{
		SiftMemberPostPart p;
		SiftMpostLayout pl;
		uint32		lo = 0,
					hi = nmembers;

		sift_scope_bytes_read(&old->member_postings, h.parts_off + (uint64) pi * sizeof(p), sizeof(p), &p);
		if ((pi > 0 && p.part_id <= prev_pid) || !mpost_validate_part(&old->member_postings, &h, nb, data_cap, &p))
		{
			ok = false;
			break;
		}
		prev_pid = p.part_id;
		if (p.flags & SIFT_MPOST_PART_COARSE)
			continue;
		sift_mpost_build_layout(p.part_id, parts, part_ids, nparts, &pl);
		if (pl.ngranules != p.ngranules || pl.gen_hash != p.part_gen_hash)
		{
			if (pl.spans != NULL)
				pfree(pl.spans);
			continue;
		}
		while (lo < hi)
		{
			uint32		mid = lo + (hi - lo) / 2;

			if (sorted_members[mid] < p.member_lo)
				lo = mid + 1;
			else
				hi = mid;
		}
		for (uint32 mi = lo; mi < nmembers && sorted_members[mi] <= p.member_hi; mi++)
		{
			uint32		ng = 0;
			SiftMpostLookupStatus st = mpost_lookup_in_part(&old->member_postings, &h, data_cap, &p,
															sorted_members[mi], &grans, &gcap, &ng);

			if (st == SIFT_MPOST_CORRUPT)
			{
				ok = false;
				break;
			}
			if (st == SIFT_MPOST_FOUND)
			{
				for (uint32 q = 0; q < ng; q++)
				{
					uint32		gidx;

					if (!sift_mpost_local_to_global(&pl, grans[q], &gidx))
					{
						ok = false;
						break;
					}
					if (nhits == hcap)
						hits = sift_scope_grow_array(hits, &hcap, sizeof(*hits), "member posting staged hits");
					hits[nhits++] = (SiftMpostStagedHit) {sorted_members[mi], gidx};
				}
				if (!ok)
					break;
			}
		}
		if (ok && stage_cov != NULL)
		{
			for (uint32 e = 0; e < nparts; e++)
				if (parts[e].part_gen != 0 && (part_ids != NULL ? part_ids[e] : 0) == p.part_id)
					stage_cov[e] = true;
		}
		if (pl.spans != NULL)
			pfree(pl.spans);
	}
	if (ok)
	{
		if (stage_cov != NULL && covered != NULL)
			for (uint32 e = 0; e < nparts; e++)
				if (stage_cov[e])
					covered[e] = true;
		for (uint32 k = 0; k < nhits; k++)
			cb(cb_arg, hits[k].member, hits[k].gidx);
	}
	if (hits != NULL)
		pfree(hits);
	if (stage_cov != NULL)
		pfree(stage_cov);
	if (grans != NULL)
		pfree(grans);
	return ok;
}

static void
mw_copy_part_verbatim(SiftMpostWriter *w, const SiftScopeSection *src, const SiftMemberPostHdr *sh,
					  const SiftMemberPostPart *sp, uint64 new_gen_hash, uint32 new_base)
{
	sift_phase_visit(sift_resource_id(scope_pair_ckpt_v2, mw_copy_part_verbatim_visits, count));
	SiftMemberPostPart dst = *sp;

	dst.part_gen_hash = new_gen_hash;
	dst.base_granule = new_base;
	dst.block_first = (sp->flags & SIFT_MPOST_PART_COARSE) ? 0 : w->nblocks;
	if (!(sp->flags & SIFT_MPOST_PART_COARSE) && sp->block_count > 0)
	{
		for (uint32 b = 0; b < sp->block_count; b++)
		{
			SiftMemberPostBlock sb;
			char	   *owned = NULL;
			const char *raw;

			sift_scope_bytes_read(src, sh->blocks_off + (uint64) (sp->block_first + b) * sizeof(sb), sizeof(sb), &sb);
			raw = sift_scope_bytes_view(src, sh->data_off + sb.data_off, sb.data_len, &owned);
			sift_mpost_mw_push_block(w, sb.first_member, raw, sb.data_len, sb.nmembers);
			if (owned != NULL)
				pfree(owned);
		}
	}
	dst.block_count = (sp->flags & SIFT_MPOST_PART_COARSE) ? 0 : w->nblocks - dst.block_first;
	if (w->nparts == w->pcap)
		w->parts = sift_scope_grow_array(w->parts, &w->pcap, sizeof(*w->parts), "member posting partitions");
	w->parts[w->nparts++] = dst;
}

static bool
decode_part_to_acc(const SiftScopeSection *src, const SiftMemberPostHdr *sh, const SiftMemberPostPart *sp,
				   const SiftMpostLayout *src_pl, const SiftScopeMergeSrc *msrc, SiftMpostAcc *acc)
{
	sift_phase_visit(sift_resource_id(scope_pair_ckpt_v2, decode_part_to_acc_visits, count));
	uint32	   *grans = NULL;
	uint32		gcap = 0;
	bool		ok = true;

	if (sp->flags & SIFT_MPOST_PART_COARSE)
	{
		sift_mpost_note_coarse(acc, sp->part_id, sp->member_lo, sp->member_hi);
		return true;
	}
	for (uint32 b = 0; b < sp->block_count && ok; b++)
	{
		SiftMemberPostBlock sb;
		char	   *owned = NULL;
		const char *raw;
		WireCur		cur;
		int64		cur_mem;

		sift_scope_bytes_read(src, sh->blocks_off + (uint64) (sp->block_first + b) * sizeof(sb), sizeof(sb), &sb);
		raw = sift_scope_bytes_view(src, sh->data_off + sb.data_off, sb.data_len, &owned);
		wire_cur(&cur, raw, sb.data_len);
		cur_mem = sb.first_member;
		for (uint16 i = 0; i < sb.nmembers; i++)
		{
			uint32		ng = 0;

			if (i > 0 && !mpost_step_member(&cur, &cur_mem, sp->member_hi))
			{
				ok = false;
				break;
			}
			if (!decode_member_grans(&cur, sh->version == SIFT_MPOST_V2_VER, sp->ngranules, &grans, &gcap, &ng, true) || ng == 0)
			{
				ok = false;
				break;
			}
			for (uint32 q = 0; q < ng; q++)
			{
				uint32		gidx;

				if (!sift_mpost_local_to_global(src_pl, grans[q], &gidx))
				{
					ok = false;
					break;
				}
				if (msrc != NULL)
					gidx = sift_src_map_gidx(msrc->part_gidx_map, msrc->npart_gidx_map, msrc->gidx_shift, gidx);
				sift_mpost_note(acc, sp->part_id, cur_mem, gidx);
			}
			if (!ok)
				break;
		}
		if (ok && (cur.bad || cur.p != cur.end))
			ok = false;
		if (owned != NULL)
			pfree(owned);
	}
	if (grans != NULL)
		pfree(grans);
	return ok;
}

bool
sift_mpost_merge_sources(const SiftScopeMergeJob *job, SiftScopePool *out_pool, SiftScopeSection *out_sec)
{
	sift_phase_visit(sift_resource_id(scope_pair_ckpt_v2, mpost_merge_sources_visits, count));
	SiftMpostAcc acc;
	SiftScopePoolBudget budget = {.limit = SIFT_SCOPE_POOL_INLINE};
	bool		any = false;
	bool		ok = true;

	*out_sec = (SiftScopeSection) {0};
	if (job->nparts == 0 && (job->spec->source == NULL || job->spec->source->nparts == 0))
		return true;
	for (uint32 s = 0; s < job->nsrc; s++)
		if (job->src[s].meta->member_postings.len > 0)
			any = true;
	if (!any)
		return true;
	sift_mpost_init(&acc, CurrentMemoryContext, &budget);
	for (uint32 s = 0; s < job->nsrc && ok; s++)
	{
		const SiftScopeMeta *m = job->src[s].meta;
		SiftMemberPostHdr sh;
		uint64	   *src_pids;
		SiftScopePartMapEntry *mp;

		if (m->member_postings.len == 0)
			continue;
		if (!sift_mpost_check(&m->member_postings) || !mpost_read_hdr(&m->member_postings, &sh, NULL))
		{
			ok = false;
			break;
		}
		mp = palloc_array(SiftScopePartMapEntry, m->hdr.nparts);
		src_pids = palloc0_array(uint64, m->hdr.nparts);
		sift_v3_copy_parts(m, mp, src_pids, NULL);
		for (uint32 pi = 0; pi < sh.nparts && ok; pi++)
		{
			SiftMemberPostPart sp;
			SiftMpostLayout spl;

			sift_scope_bytes_read(&m->member_postings, sh.parts_off + (uint64) pi * sizeof(sp), sizeof(sp), &sp);
			sift_mpost_build_layout(sp.part_id, mp, src_pids, m->hdr.nparts, &spl);
			if (!decode_part_to_acc(&m->member_postings, &sh, &sp, &spl, &job->src[s], &acc))
				ok = false;
			if (spl.spans != NULL)
				pfree(spl.spans);
		}
		pfree(src_pids);
		pfree(mp);
	}
	if (ok)
		sift_mpost_finish_source(&acc, job->spec->source, job->parts, job->part_ids, job->nparts, out_pool, out_sec);
	sift_mpost_close(&acc);
	return ok;
}

static bool
decode_meta_part(const SiftScopeMeta *m, uint64 pid,
				 const SiftMemberPostHdr *h, const SiftMemberPostPart *p, SiftMpostAcc *acc)
{
	sift_phase_visit(sift_resource_id(scope_pair_ckpt_v2, decode_meta_part_visits, count));
	SiftScopePartMapEntry *parts = palloc_array(SiftScopePartMapEntry, m->hdr.nparts);
	uint64	   *pids = palloc0_array(uint64, m->hdr.nparts);
	SiftMpostLayout pl;
	bool		ok;

	sift_v3_copy_parts(m, parts, pids, NULL);
	sift_mpost_build_layout(pid, parts, pids, m->hdr.nparts, &pl);
	ok = decode_part_to_acc(&m->member_postings, h, p, &pl, NULL, acc);
	if (pl.spans != NULL)
		pfree(pl.spans);
	pfree(parts);
	pfree(pids);
	return ok;
}

bool
sift_mpost_refresh_merge(const SiftScopeMeta *old, const SiftScopeMeta *fresh,
						 const SiftRefreshJob *job, SiftScopePool *out_pool, SiftScopeSection *out_sec)
{
	sift_phase_visit(sift_resource_id(scope_pair_ckpt_v2, mpost_refresh_merge_visits, count));
	SiftMemberPostHdr oh = {0},
				fh = {0};
	bool		has_old = old->member_postings.len > 0;
	bool		has_fresh = fresh->member_postings.len > 0;
	uint64	   *live_pids = NULL;
	uint32		nlive;
	SiftMpostWriter w;
	bool		ok = true;

	*out_sec = (SiftScopeSection) {0};
	if (has_old && (!sift_mpost_check(&old->member_postings) || !mpost_read_hdr(&old->member_postings, &oh, NULL)))
		return false;
	if (has_fresh && (!sift_mpost_check(&fresh->member_postings) || !mpost_read_hdr(&fresh->member_postings, &fh, NULL)))
		return false;
	if ((!has_old && !has_fresh) || job->nparts == 0)
		return true;
	nlive = sift_mpost_collect_pids(job->parts, job->part_ids, job->nparts, &live_pids);
	if (nlive == 0)
	{
		pfree(live_pids);
		return true;
	}
	sift_mpost_mw_init(&w, CurrentMemoryContext, out_pool->limit, out_pool->shared);
	for (uint32 pi = 0; pi < nlive && ok; pi++)
	{
		uint64		pid = live_pids[pi];
		SiftMpostLayout new_pl;
		SiftMemberPostPart op = {0},
					fp = {0};
		bool		in_old = false,
					in_fresh = false;

		if (has_old)
			for (uint32 l = 0, r = oh.nparts; l < r;)
			{
				uint32		m = l + ((r - l) >> 1);

				sift_scope_bytes_read(&old->member_postings, oh.parts_off + (uint64) m * sizeof(op), sizeof(op), &op);
				if (op.part_id < pid) l = m + 1; else if (op.part_id > pid) r = m; else { in_old = true; break; }
			}
		if (has_fresh)
			for (uint32 l = 0, r = fh.nparts; l < r;)
			{
				uint32		m = l + ((r - l) >> 1);

				sift_scope_bytes_read(&fresh->member_postings, fh.parts_off + (uint64) m * sizeof(fp), sizeof(fp), &fp);
				if (fp.part_id < pid) l = m + 1; else if (fp.part_id > pid) r = m; else { in_fresh = true; break; }
			}

		sift_mpost_build_layout(pid, job->parts, job->part_ids, job->nparts, &new_pl);
		if (in_old && op.ngranules == new_pl.ngranules && op.part_gen_hash == new_pl.gen_hash &&
			(oh.version == SIFT_MPOST_V2_VER) == w.use_v2)
			mw_copy_part_verbatim(&w, &old->member_postings, &oh, &op, new_pl.gen_hash,
								  new_pl.nspans > 0 ? new_pl.spans[0].global_base : 0);
		else if (!in_old && in_fresh && fp.ngranules == new_pl.ngranules && fp.part_gen_hash == new_pl.gen_hash &&
				 (fh.version == SIFT_MPOST_V2_VER) == w.use_v2)
			mw_copy_part_verbatim(&w, &fresh->member_postings, &fh, &fp, new_pl.gen_hash,
								  new_pl.nspans > 0 ? new_pl.spans[0].global_base : 0);
		else if (in_old || in_fresh)
		{
			SiftMpostAcc acc;
			SiftScopePoolBudget budget = {.limit = SIFT_SCOPE_POOL_INLINE};
			SiftScopePool tmp_pool;
			SiftScopeSection tmp_sec = {0};

			sift_mpost_init(&acc, CurrentMemoryContext, &budget);
			if (in_old && !decode_meta_part(old, pid, &oh, &op, &acc))
				ok = false;
			if (ok && in_fresh && !decode_meta_part(fresh, pid, &fh, &fp, &acc))
				ok = false;
			if (ok)
			{
				sift_scpool_init(&tmp_pool, CurrentMemoryContext, SIFT_SCOPE_POOL_INLINE);
				sift_mpost_finish(&acc, job->parts, job->part_ids, job->nparts, &tmp_pool, &tmp_sec);
				if (tmp_sec.len > 0)
				{
					SiftMemberPostHdr th;
					SiftMemberPostPart tp;

					if (mpost_read_hdr(&tmp_sec, &th, NULL))
						for (uint32 ti = 0; ti < th.nparts; ti++)
						{
							sift_scope_bytes_read(&tmp_sec, th.parts_off + (uint64) ti * sizeof(tp), sizeof(tp), &tp);
							if (tp.part_id == pid)
							{
								mw_copy_part_verbatim(&w, &tmp_sec, &th, &tp, new_pl.gen_hash,
													  new_pl.nspans > 0 ? new_pl.spans[0].global_base : 0);
								break;
							}
						}
				}
				sift_scpool_close(&tmp_pool);
			}
			sift_mpost_close(&acc);
		}
		if (new_pl.spans != NULL)
			pfree(new_pl.spans);
	}
	if (ok && w.nparts > 0)
		sift_mpost_mw_serialize(&w, out_pool, out_sec);
	sift_mpost_mw_close(&w);
	pfree(live_pids);
	return ok;
}
