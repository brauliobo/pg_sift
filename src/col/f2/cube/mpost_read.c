/*
 * col/f2/cube/mpost_read.c - validation, lookup, merge and refresh-merge for
 * partition-local physical member postings (SEC_SCOPE_MEMBER_POSTINGS, 0x0420).
 */
#include "core/host.h"
#include "core/bounds.h"

#include "core/cmp.h"
#include "col/f2/cube/mpost.h"
#include "col/f2/cube/wire.h"

static bool
mpost_read_hdr(const SiftScopeSection *s, SiftMemberPostHdr *h, uint64 *total_blocks)
{
	uint64		parts_end;
	uint64		nb;

	if (s->len < sizeof(*h))
		return false;
	sift_scope_bytes_read(s, 0, sizeof(*h), h);
	if (h->magic != SIFT_MPOST_MAGIC || h->version != SIFT_MPOST_VER || h->flags != 0 ||
		h->parts_off != sizeof(*h) || h->parts_off > s->len)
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

bool
sift_mpost_check(const SiftScopeSection *s)
{
	sift_phase_visit(sift_resource_id(scope_pair_ckpt_v2, mpost_check_visits, count));
	SiftMemberPostHdr h;
	uint64		nb = 0;
	uint64		data_cap;

	if (!mpost_read_hdr(s, &h, &nb))
		return false;
	data_cap = s->len - h.data_off;
	for (uint32 i = 0; i < h.nparts; i++)
	{
		SiftMemberPostPart p;

		sift_scope_bytes_read(s, h.parts_off + (uint64) i * sizeof(p), sizeof(p), &p);
		if ((uint64) p.block_first + p.block_count > nb)
			return false;
	}
	for (uint64 i = 0; i < nb; i++)
	{
		SiftMemberPostBlock b;

		sift_scope_bytes_read(s, h.blocks_off + i * sizeof(b), sizeof(b), &b);
		if (b.nmembers == 0 || b.nmembers > SIFT_MPOST_BLOCK ||
			b.data_off > data_cap || b.data_len > data_cap - b.data_off)
			return false;
	}
	return true;
}

static bool
decode_member_grans(WireCur *cur, uint32 **grans, uint32 *gcap, uint32 *ng_out, bool emit)
{
	sift_phase_visit(sift_resource_id(scope_pair_ckpt_v2, decode_member_grans_visits, count));
	uint64		tag = wire_get_var(cur);
	uint32		ng = 0;

	if (cur->bad)
		return false;
	if (tag & 1)
	{
		uint64		nbits = tag >> 1;
		uint64		nbytes = (nbits + 7) / 8;

		if (cur->p + nbytes > cur->end)
		{
			cur->bad = true;
			return false;
		}
		if (emit)
		{
			const uint8 *bm = (const uint8 *) cur->p;

			for (uint64 bi = 0; bi < nbytes; bi++)
			{
				uint8		v = bm[bi];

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
		}
		cur->p += nbytes;
	}
	else
	{
		uint64		nruns = tag >> 1;
		uint32		prev_end = 0;

		for (uint64 r = 0; r < nruns && !cur->bad; r++)
		{
			uint32		delta = (uint32) wire_get_var(cur);
			uint32		rlen = (uint32) wire_get_var(cur) + 1;
			uint32		start = prev_end + delta;

			if (emit)
			{
				if (ng + rlen > *gcap)
				{
					uint32		need = ng + rlen;

					*gcap = Max(Max(*gcap * 2, need), 64U);
					*grans = *grans == NULL ? palloc(sizeof(uint32) * (*gcap)) : repalloc(*grans, sizeof(uint32) * (*gcap));
				}
				for (uint32 q = 0; q < rlen; q++)
					(*grans)[ng++] = start + q;
			}
			prev_end = start + rlen;
		}
	}
	if (ng_out != NULL)
		*ng_out = ng;
	return !cur->bad;
}

static bool
mpost_lookup_in_part(const SiftScopeSection *s, const SiftMemberPostHdr *h, const SiftMemberPostPart *p,
					 int64 member, uint32 **grans, uint32 *gcap, uint32 *ng_out)
{
	sift_phase_visit(sift_resource_id(scope_pair_ckpt_v2, mpost_lookup_in_part_visits, count));
	uint32		lo = 0,
				hi = p->block_count;
	SiftMemberPostBlock blk;
	char	   *owned = NULL;
	const char *raw;
	WireCur		cur;
	int64		cur_mem;

	*ng_out = 0;
	if (p->block_count == 0 || member < p->member_lo || member > p->member_hi)
		return false;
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
		return false;
	sift_scope_bytes_read(s, h->blocks_off + (uint64) (p->block_first + lo - 1) * sizeof(blk), sizeof(blk), &blk);
	raw = sift_scope_bytes_view(s, h->data_off + blk.data_off, blk.data_len, &owned);
	wire_cur(&cur, raw, blk.data_len);
	cur_mem = blk.first_member;
	for (uint16 i = 0; i < blk.nmembers && !cur.bad; i++)
	{
		if (i > 0)
			cur_mem = (int64) ((uint64) cur_mem + wire_get_var(&cur));
		if (cur_mem == member)
		{
			bool		ok = decode_member_grans(&cur, grans, gcap, ng_out, true);

			if (owned != NULL)
				pfree(owned);
			return ok && *ng_out > 0;
		}
		if (cur_mem > member)
			break;
		if (!decode_member_grans(&cur, grans, gcap, NULL, false))
			break;
	}
	if (owned != NULL)
		pfree(owned);
	return false;
}

void
sift_mpost_lookup_parts(const SiftScopeMeta *old, const SiftScopePartMapEntry *parts,
						const uint64 *part_ids, uint32 nparts,
						const int64 *sorted_members, uint32 nmembers,
						bool *covered, SiftMpostHitCb cb, void *cb_arg)
{
	sift_phase_visit(sift_resource_id(scope_pair_ckpt_v2, mpost_lookup_parts_visits, count));
	SiftMemberPostHdr h;
	uint32	   *grans = NULL;
	uint32		gcap = 0;

	if (old->member_postings.len == 0 || !mpost_read_hdr(&old->member_postings, &h, NULL))
		return;
	for (uint32 pi = 0; pi < h.nparts; pi++)
	{
		SiftMemberPostPart p;
		SiftMpostLayout pl;
		uint32		lo = 0,
					hi = nmembers;

		sift_scope_bytes_read(&old->member_postings, h.parts_off + (uint64) pi * sizeof(p), sizeof(p), &p);
		if (p.flags & SIFT_MPOST_PART_COARSE)
			continue;
		sift_mpost_build_layout(p.part_id, parts, part_ids, nparts, &pl);
		if (pl.ngranules != p.ngranules || pl.gen_hash != p.part_gen_hash)
		{
			if (pl.spans != NULL)
				pfree(pl.spans);
			continue;
		}
		for (uint32 e = 0; e < nparts; e++)
			if (parts[e].part_gen != 0 && (part_ids != NULL ? part_ids[e] : 0) == p.part_id)
				covered[e] = true;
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

			if (mpost_lookup_in_part(&old->member_postings, &h, &p, sorted_members[mi], &grans, &gcap, &ng))
				for (uint32 q = 0; q < ng; q++)
				{
					uint32		gidx;

					if (sift_mpost_local_to_global(&pl, grans[q], &gidx))
						cb(cb_arg, sorted_members[mi], gidx);
				}
		}
		if (pl.spans != NULL)
			pfree(pl.spans);
	}
	if (grans != NULL)
		pfree(grans);
}

static void
mw_copy_part_verbatim(SiftMpostWriter *w, const SiftScopeSection *src, const SiftMemberPostHdr *sh,
					  const SiftMemberPostPart *sp, uint64 new_gen_hash, uint32 new_base)
{
	sift_phase_visit(sift_resource_id(scope_pair_ckpt_v2, mw_copy_part_verbatim_visits, count));
	SiftMemberPostPart dst = *sp;

	dst.part_gen_hash = new_gen_hash;
	dst.base_granule = new_base;
	dst.block_first = w->nblocks;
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
	dst.block_count = w->nblocks - dst.block_first;
	if (w->nparts == w->pcap)
	{
		w->pcap = w->pcap ? w->pcap * 2 : 8;
		w->parts = w->parts ? repalloc(w->parts, sizeof(*w->parts) * w->pcap) : palloc(sizeof(*w->parts) * w->pcap);
	}
	w->parts[w->nparts++] = dst;
}

static void
decode_part_to_acc(const SiftScopeSection *src, const SiftMemberPostHdr *sh, const SiftMemberPostPart *sp,
				   const SiftMpostLayout *src_pl, const SiftScopeMergeSrc *msrc, SiftMpostAcc *acc)
{
	sift_phase_visit(sift_resource_id(scope_pair_ckpt_v2, decode_part_to_acc_visits, count));
	uint32	   *grans = NULL;
	uint32		gcap = 0;

	if (sp->flags & SIFT_MPOST_PART_COARSE)
	{
		sift_mpost_note_coarse(acc, sp->part_id, sp->member_lo, sp->member_hi);
		return;
	}
	for (uint32 b = 0; b < sp->block_count; b++)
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
		for (uint16 i = 0; i < sb.nmembers && !cur.bad; i++)
		{
			uint32		ng = 0;

			if (i > 0)
				cur_mem = (int64) ((uint64) cur_mem + wire_get_var(&cur));
			if (decode_member_grans(&cur, &grans, &gcap, &ng, true))
				for (uint32 q = 0; q < ng; q++)
				{
					uint32		gidx;

					if (sift_mpost_local_to_global(src_pl, grans[q], &gidx))
					{
						if (msrc != NULL)
							gidx = sift_src_map_gidx(msrc->part_gidx_map, msrc->npart_gidx_map, msrc->gidx_shift, gidx);
						sift_mpost_note(acc, sp->part_id, cur_mem, gidx);
					}
				}
		}
		if (owned != NULL)
			pfree(owned);
	}
	if (grans != NULL)
		pfree(grans);
}

void
sift_mpost_merge_sources(const SiftScopeMergeJob *job, SiftScopePool *out_pool, SiftScopeSection *out_sec)
{
	sift_phase_visit(sift_resource_id(scope_pair_ckpt_v2, mpost_merge_sources_visits, count));
	SiftMpostAcc acc;
	SiftScopePoolBudget budget = {SIFT_SCOPE_POOL_INLINE, 0};
	bool		any = false;

	*out_sec = (SiftScopeSection) {0};
	if (job->nparts == 0 && (job->spec->source == NULL || job->spec->source->nparts == 0))
		return;
	for (uint32 s = 0; s < job->nsrc; s++)
		if (job->src[s].meta->member_postings.len > 0)
			any = true;
	if (!any)
		return;
	sift_mpost_init(&acc, CurrentMemoryContext, &budget);
	for (uint32 s = 0; s < job->nsrc; s++)
	{
		const SiftScopeMeta *m = job->src[s].meta;
		SiftMemberPostHdr sh;
		uint64	   *src_pids = NULL;
		SiftScopePartMapEntry *mp_owned = NULL;
		const SiftScopePartMapEntry *mp;

		if (m->member_postings.len == 0 || !mpost_read_hdr(&m->member_postings, &sh, NULL))
			continue;
		if (m->parts != NULL || m->hdr.nparts == 0)
			mp = m->parts;
		else
		{
			mp_owned = palloc(sizeof(SiftScopePartMapEntry) * m->hdr.nparts);
			sift_scope_bytes_read(&m->partmap, 0, (uint64) m->hdr.nparts * sizeof(SiftScopePartMapEntry), mp_owned);
			mp = mp_owned;
		}
		if (m->part_owner.len == (uint64) m->hdr.nparts * sizeof(uint64) && m->hdr.nparts > 0)
		{
			src_pids = palloc(m->part_owner.len);
			sift_scope_bytes_read(&m->part_owner, 0, m->part_owner.len, src_pids);
		}
		for (uint32 pi = 0; pi < sh.nparts; pi++)
		{
			SiftMemberPostPart sp;
			SiftMpostLayout spl;

			sift_scope_bytes_read(&m->member_postings, sh.parts_off + (uint64) pi * sizeof(sp), sizeof(sp), &sp);
			sift_mpost_build_layout(sp.part_id, mp, src_pids, m->hdr.nparts, &spl);
			decode_part_to_acc(&m->member_postings, &sh, &sp, &spl, &job->src[s], &acc);
			if (spl.spans != NULL)
				pfree(spl.spans);
		}
		if (src_pids != NULL)
			pfree(src_pids);
		if (mp_owned != NULL)
			pfree(mp_owned);
	}
	sift_mpost_finish_source(&acc, job->spec->source, job->parts, job->part_ids, job->nparts, out_pool, out_sec);
	sift_mpost_close(&acc);
}

static void
decode_meta_part(const SiftScopeMeta *m, const uint64 *pids, uint64 pid,
				 const SiftMemberPostHdr *h, const SiftMemberPostPart *p, SiftMpostAcc *acc)
{
	sift_phase_visit(sift_resource_id(scope_pair_ckpt_v2, decode_meta_part_visits, count));
	SiftScopePartMapEntry *owned = NULL;
	const SiftScopePartMapEntry *parts = m->parts;

	if (parts == NULL && m->hdr.nparts > 0)
	{
		owned = palloc(sizeof(SiftScopePartMapEntry) * m->hdr.nparts);
		sift_scope_bytes_read(&m->partmap, 0, (uint64) m->hdr.nparts * sizeof(SiftScopePartMapEntry), owned);
		parts = owned;
	}
	SiftMpostLayout pl;

	sift_mpost_build_layout(pid, parts, pids, m->hdr.nparts, &pl);
	decode_part_to_acc(&m->member_postings, h, p, &pl, NULL, acc);
	if (pl.spans != NULL)
		pfree(pl.spans);
	if (owned != NULL)
		pfree(owned);
}

void
sift_mpost_refresh_merge(const SiftScopeMeta *old, const SiftScopeMeta *fresh,
						 const SiftRefreshJob *job, SiftScopePool *out_pool, SiftScopeSection *out_sec)
{
	sift_phase_visit(sift_resource_id(scope_pair_ckpt_v2, mpost_refresh_merge_visits, count));
	SiftMemberPostHdr oh = {0},
				fh = {0};
	bool		has_old = old->member_postings.len > 0 && mpost_read_hdr(&old->member_postings, &oh, NULL);
	bool		has_fresh = fresh->member_postings.len > 0 && mpost_read_hdr(&fresh->member_postings, &fh, NULL);
	uint64	   *live_pids = NULL;
	uint32		nlive;
	uint64	   *old_pids = NULL;
	uint64	   *fresh_pids = NULL;
	SiftMpostWriter w;

	*out_sec = (SiftScopeSection) {0};
	if ((!has_old && !has_fresh) || job->nparts == 0)
		return;
	nlive = sift_mpost_collect_pids(job->parts, job->part_ids, job->nparts, &live_pids);
	if (nlive == 0)
	{
		pfree(live_pids);
		return;
	}
	if (old->part_owner.len == (uint64) old->hdr.nparts * sizeof(uint64) && old->hdr.nparts > 0)
	{
		old_pids = palloc(old->part_owner.len);
		sift_scope_bytes_read(&old->part_owner, 0, old->part_owner.len, old_pids);
	}
	if (fresh->part_owner.len == (uint64) fresh->hdr.nparts * sizeof(uint64) && fresh->hdr.nparts > 0)
	{
		fresh_pids = palloc(fresh->part_owner.len);
		sift_scope_bytes_read(&fresh->part_owner, 0, fresh->part_owner.len, fresh_pids);
	}
	sift_mpost_mw_init(&w, CurrentMemoryContext);
	for (uint32 pi = 0; pi < nlive; pi++)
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
		if (in_old && op.ngranules == new_pl.ngranules && op.part_gen_hash == new_pl.gen_hash)
			mw_copy_part_verbatim(&w, &old->member_postings, &oh, &op, new_pl.gen_hash,
								  new_pl.nspans > 0 ? new_pl.spans[0].global_base : 0);
		else if (in_fresh && fp.ngranules == new_pl.ngranules && fp.part_gen_hash == new_pl.gen_hash)
			mw_copy_part_verbatim(&w, &fresh->member_postings, &fh, &fp, new_pl.gen_hash,
								  new_pl.nspans > 0 ? new_pl.spans[0].global_base : 0);
		else if (in_old || in_fresh)
		{
			SiftMpostAcc acc;
			SiftScopePoolBudget budget = {SIFT_SCOPE_POOL_INLINE, 0};
			SiftScopePool tmp_pool;
			SiftScopeSection tmp_sec = {0};

			sift_mpost_init(&acc, CurrentMemoryContext, &budget);
			if (in_old)
				decode_meta_part(old, old_pids, pid, &oh, &op, &acc);
			if (in_fresh)
				decode_meta_part(fresh, fresh_pids, pid, &fh, &fp, &acc);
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
			sift_mpost_close(&acc);
		}
		if (new_pl.spans != NULL)
			pfree(new_pl.spans);
	}
	if (w.nparts > 0)
		sift_mpost_mw_serialize(&w, out_pool, out_sec);
	sift_mpost_mw_close(&w);
	if (old_pids != NULL)
		pfree(old_pids);
	if (fresh_pids != NULL)
		pfree(fresh_pids);
	pfree(live_pids);
}
