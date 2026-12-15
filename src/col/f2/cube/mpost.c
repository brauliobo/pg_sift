/*
 * col/f2/cube/mpost.c - partition-local physical member postings writer (SEC_SCOPE_MEMBER_POSTINGS, 0x0420).
 *
 * Each base partition stores independently decodable 256-member blocks with delta-varint member IDs
 * and either delta-varint granule runs [(granule_delta, run_len - 1)] or a dense bitmap when smaller.
 * Partitions exceeding the per-partition storage budget degrade explicitly to a COARSE range fence.
 */
#include "core/memtrack.h"
#include "core/host.h"
#include "core/bounds.h"

#include "core/cmp.h"
#include "col/f2/cube/mpost.h"
#include "col/f2/cube/part_contrib.h"
#include "col/f2/cube/wire.h"
#include "col/f2/rdep.h"

#define MPOST_PART_BUDGET(ng)	Min((uint64) (16U << 20), Max((uint64) 65536, (uint64) (ng) * 512))

static const SiftMpostCoarse *find_coarse(const SiftMpostAcc *a, uint64 part_id);

static int
mpost_rec_cmp(const void *a, const void *b)
{
	const SiftMpostRec *x = a,
			   *y = b;

	if (x->part_id != y->part_id)
		return x->part_id < y->part_id ? -1 : 1;
	if (x->member != y->member)
		return x->member < y->member ? -1 : 1;
	return (x->gidx > y->gidx) - (x->gidx < y->gidx);
}

void
sift_mpost_init(SiftMpostAcc *a, MemoryContext mcxt, SiftScopePoolBudget *budget)
{
	const uint64 inline_cap = sift_scope_inline_pool_cap(SIFT_SCOPE_POOL_INLINE);
	uint64		lim = Min((uint64) 65536, inline_cap / (2 * sizeof(SiftMpostRec)));

	memset(a, 0, sizeof(*a));
	a->active = true;
	a->mcxt = mcxt;
	a->budget = budget;
	if (budget != NULL && budget->limit > 0)
		lim = Min(lim, budget->limit / (4 * sizeof(SiftMpostRec)));
	sift_scsort_init(&a->recs, mcxt, budget, sizeof(SiftMpostRec), mpost_rec_cmp, true);
	a->rec_limit = Min(lim, (uint64) a->recs.cap);
}

void
sift_mpost_close(SiftMpostAcc *a)
{
	if (!a->active)
		return;
	sift_scsort_close(&a->recs);
	if (a->coarse != NULL)
		pfree(a->coarse);
	memset(a, 0, sizeof(*a));
}

void
sift_mpost_close_files(SiftMpostAcc *a, void (*close_file) (BufFile *volatile *))
{
	if (!a->active)
		return;
	close_file(&a->recs.pool[0].spill.file);
	close_file(&a->recs.pool[1].spill.file);
}

void
sift_mpost_note(SiftMpostAcc *a, uint64 part_id, int64 member, uint32 gidx)
{
	SiftMpostRec rec = {part_id, member, gidx, 0};

	if (!a->active)
		return;
	sift_scsort_put(&a->recs, &rec);
}

void
sift_mpost_note_coarse(SiftMpostAcc *a, uint64 part_id, int64 lo, int64 hi)
{
	sift_phase_visit(sift_resource_id(scope_pair_ckpt_v2, mpost_note_coarse_visits, count));
	if (!a->active)
		return;
	for (uint32 i = 0; i < a->ncoarse; i++)
		if (a->coarse[i].part_id == part_id)
		{
			a->coarse[i].member_lo = Min(a->coarse[i].member_lo, lo);
			a->coarse[i].member_hi = Max(a->coarse[i].member_hi, hi);
			return;
		}
	if (a->ncoarse == a->ccap)
	{
		const Size bytes = sift_alloc_grow(a->ccap * sizeof(*a->coarse),
					((Size) a->ccap + 1) * sizeof(*a->coarse), "coarse member postings");

		SIFT_REGROW_IN(a->mcxt, a->coarse, bytes);
		a->ccap = bytes / sizeof(*a->coarse);
	}
	a->coarse[a->ncoarse++] = (SiftMpostCoarse) {part_id, lo, hi};
}

static bool
mpost_can_fit(const SiftMpostAcc *a, uint32 extra)
{
	const SiftScopePoolBudget *b = a->budget;

	if (a->recs.n + extra > a->rec_limit)
		return false;
	if (b != NULL && b->limit > 0 && b->used + (uint64) extra * sizeof(SiftMpostRec) > b->limit / 2)
		return false;
	return true;
}

static void
mpost_degrade_granule(SiftMpostAcc *a, uint64 part_id, const SiftScopeGranHead *h)
{
	if (h->member.has_min_max)
		sift_mpost_note_coarse(a, part_id, h->member.min, h->member.max);
	else
		sift_mpost_note_coarse(a, part_id, PG_INT64_MIN, PG_INT64_MAX);
}

static bool
mpost_begin_granule(SiftMpostAcc *a, uint64 part_id, const SiftScopeGranHead *h, bool has_rows)
{
	sift_phase_visit(sift_resource_id(scope_pair_ckpt_v2, mpost_note_granule_visits, count));
	if (!a->active || !has_rows)
		return false;
	if (!mpost_can_fit(a, 1) || find_coarse(a, part_id) != NULL)
	{
		mpost_degrade_granule(a, part_id, h);
		return false;
	}
	return true;
}

void
sift_mpost_note_granule(SiftMpostAcc *a, uint64 part_id, uint32 gidx,
						const SiftScopeGranHead *h, const SiftScopeGranSource *src,
						const SiftHomeSet *homes, MemoryContext caller)
{
	if (!mpost_begin_granule(a, part_id, h, h->nrows > 0 && h->member.nnull != h->nrows))
		return;
	if (h->member.has_min_max && h->member.nnull == 0 && h->member.min == h->member.max)
	{
		sift_mpost_note(a, part_id, h->member.min, gidx);
		return;
	}
	if (homes != NULL && homes->nruns > 0)
	{
		if (!mpost_can_fit(a, homes->nruns))
		{
			mpost_degrade_granule(a, part_id, h);
			return;
		}
		for (uint32 i = 0; i < homes->nruns; i++)
			sift_mpost_note(a, part_id, homes->runs[i].entity_id, gidx);
		return;
	}
	if (src != NULL && src->runs != NULL)
	{
		/* check-memory: allow at most SIFT_GRANULE_ROWS runs from one granule */
		SiftEntHome *runs = palloc((Size) h->nrows * sizeof(*runs));
		MemoryContext old = MemoryContextSwitchTo(caller);
		uint32		nruns = src->runs(src->arg, gidx, runs);

		MemoryContextSwitchTo(old);
		if (nruns > 0 && mpost_can_fit(a, nruns))
		{
			for (uint32 i = 0; i < nruns; i++)
				sift_mpost_note(a, part_id, runs[i].entity_id, gidx);
			pfree(runs);
			return;
		}
		pfree(runs);
	}
	mpost_degrade_granule(a, part_id, h);
}

void
sift_mpost_note_rows(SiftMpostAcc *a, uint64 part_id, uint32 gidx,
					 const int64 *members, const uint8 *member_null, uint32 n,
					 const SiftScopeGranHead *h)
{
	int64	   *uniq;
	uint32		nu = 0;

	if (!mpost_begin_granule(a, part_id, h, n > 0 && members != NULL))
		return;
	uniq = palloc((Size) n * sizeof(int64));
	for (uint32 i = 0; i < n; i++)
		if (member_null == NULL || !member_null[i])
			uniq[nu++] = members[i];
	if (nu == 0)
	{
		pfree(uniq);
		return;
	}
	nu = sift_i64_sort_unique(uniq, nu);
	if (!mpost_can_fit(a, nu))
	{
		const int64 lo = uniq[0],
					hi = uniq[nu - 1];

		pfree(uniq);
		if (h->member.has_min_max)
			sift_mpost_note_coarse(a, part_id, h->member.min, h->member.max);
		else
			sift_mpost_note_coarse(a, part_id, lo, hi);
		return;
	}
	for (uint32 j = 0; j < nu; j++)
		sift_mpost_note(a, part_id, uniq[j], gidx);
	pfree(uniq);
}

/* ---------------------------------------------------------------------------
 * 1. Partition coordinate mapping (global gidx <-> partition-local granule)
 * ------------------------------------------------------------------------- */

void
sift_mpost_build_layout(uint64 part_id, const SiftScopePartMapEntry *parts, const uint64 *part_ids,
						uint32 nparts, SiftMpostLayout *pl)
{
	sift_phase_visit(sift_resource_id(scope_pair_ckpt_v2, mpost_build_layout_visits, count));
	uint32		cnt = 0;
	uint32		local = 0;
	uint64		hash = UINT64CONST(0x9E3779B97F4A7C15);

	memset(pl, 0, sizeof(*pl));
	pl->part_id = part_id;
	for (uint32 e = 0; e < nparts; e++)
	{
		uint64		pid = part_ids != NULL ? part_ids[e] : 0;

		if (parts[e].part_gen != 0 && parts[e].ngranules > 0 && pid == part_id)
			cnt++;
	}
	if (cnt == 0)
		return;
	pl->spans = palloc(sizeof(SiftMpostSpan) * cnt);
	for (uint32 e = 0; e < nparts; e++)
	{
		uint64		pid = part_ids != NULL ? part_ids[e] : 0;

		if (parts[e].part_gen != 0 && parts[e].ngranules > 0 && pid == part_id)
		{
			pl->spans[pl->nspans++] = (SiftMpostSpan) {parts[e].base_granule_idx, local, parts[e].ngranules};
			local += parts[e].ngranules;
			hash = (hash * UINT64CONST(1315423911)) ^ parts[e].part_gen ^ ((uint64) parts[e].ngranules << 32);
		}
	}
	pl->ngranules = local;
	pl->gen_hash = hash;
}

static inline uint32
varint_bytes(uint64 v)
{
	return v < (UINT64CONST(1) << 7) ? 1 : v < (UINT64CONST(1) << 14) ? 2 :
		v < (UINT64CONST(1) << 21) ? 3 : v < (UINT64CONST(1) << 28) ? 4 :
		v < (UINT64CONST(1) << 35) ? 5 : v < (UINT64CONST(1) << 42) ? 6 :
		v < (UINT64CONST(1) << 49) ? 7 : v < (UINT64CONST(1) << 56) ? 8 : 10;
}

static void
encode_member_grans(StringInfo dst, StringInfo run_tmp, const uint32 *grans, uint32 ng, bool use_v2, bool *used_bitmap)
{
	sift_phase_visit(sift_resource_id(scope_pair_ckpt_v2, encode_member_grans_visits, count));
	uint32		nruns = 0;
	uint32		max_g;
	uint32		bm_bytes;
	uint64		bm_tag;
	uint64		run_tag;

	SIFT_INVARIANT(ng > 0, "mpost: empty granule list");
	if (use_v2 && ng == 1)
	{
		wire_put_var(dst, (uint64) grans[0] << 1);
		return;
	}
	resetStringInfo(run_tmp);
	for (uint32 i = 0; i < ng;)
	{
		uint32		start = grans[i];
		uint32		prev_end = i == 0 ? 0 : grans[i - 1] + 1;
		uint32		j = i + 1;

		while (j < ng && grans[j] == grans[j - 1] + 1)
			j++;
		wire_put_var(run_tmp, start - prev_end);
		wire_put_var(run_tmp, (uint64) (j - i - 1));
		nruns++;
		i = j;
	}
	max_g = grans[ng - 1];
	bm_bytes = (max_g + 8) / 8;
	if (use_v2)
	{
		bm_tag = (((uint64) max_g + 1) << 2) | 3;
		run_tag = ((uint64) nruns << 2) | 1;
	}
	else
	{
		bm_tag = (((uint64) max_g + 1) << 1) | 1;
		run_tag = (uint64) nruns << 1;
	}
	if (varint_bytes(bm_tag) + bm_bytes < varint_bytes(run_tag) + (uint32) run_tmp->len)
	{
		uint8	   *bm = palloc0(bm_bytes);

		for (uint32 i = 0; i < ng; i++)
			bm[grans[i] >> 3] |= (uint8) (1U << (grans[i] & 7));
		wire_put_var(dst, bm_tag);
		appendBinaryStringInfo(dst, (const char *) bm, (int) bm_bytes);
		pfree(bm);
		*used_bitmap = true;
	}
	else
	{
		wire_put_var(dst, run_tag);
		appendBinaryStringInfo(dst, run_tmp->data, run_tmp->len);
	}
}

bool
sift_mpost_local_to_global(const SiftMpostLayout *pl, uint32 lg, uint32 *global_out)
{
	sift_phase_visit(sift_resource_id(scope_pair_ckpt_v2, mpost_local_to_global_visits, count));
	uint32		l = 0,
				r = pl->nspans;

	while (l < r)
	{
		uint32		m = l + ((r - l) >> 1);
		const SiftMpostSpan *sp = &pl->spans[m];

		if (lg < sp->local_base)
			r = m;
		else if (lg >= sp->local_base + sp->ngranules)
			l = m + 1;
		else
		{
			*global_out = sp->global_base + (lg - sp->local_base);
			return true;
		}
	}
	return false;
}

void
sift_mpost_mw_init(SiftMpostWriter *w, MemoryContext mcxt, uint64 pool_limit, SiftScopePoolBudget *budget)
{
	memset(w, 0, sizeof(*w));
	w->use_v2 = sift_mpost_write_v2();
	sift_scpool_init(&w->data, mcxt, pool_limit > 0 ? pool_limit : SIFT_SCOPE_POOL_INLINE);
	if (budget != NULL)
		sift_scpool_attach_budget(&w->data, budget);
}

static bool
mpost_skip_gran_list(WireCur *cur, bool is_v2)
{
	uint64		tag = wire_get_var(cur);
	bool		is_bitmap;
	uint64		payload_n;

	if (cur->bad)
		return false;
	if (is_v2 && (tag & 1) == 0)
		return true;
	is_bitmap = is_v2 ? ((tag & 3) == 3) : ((tag & 1) != 0);
	payload_n = is_v2 ? (tag >> 2) : (tag >> 1);
	if (is_bitmap)
	{
		uint64		nbytes = (payload_n + 7) / 8;

		if ((uint64) (cur->end - cur->p) < nbytes)
		{
			cur->bad = true;
			return false;
		}
		cur->p += nbytes;
	}
	else
	{
		for (uint64 r = 0; r < payload_n && !cur->bad; r++)
		{
			(void) wire_get_var(cur);
			(void) wire_get_var(cur);
		}
	}
	return !cur->bad;
}

static void *
mpost_build_rdep(SiftMpostWriter *w, const SiftScopeSection *dsec, uint64 *rdep_len_out)
{
	SiftRdepBuilder rdep;
	uint64		max_bytes = Min((uint64) (32U << 20), Max((uint64) (256U << 10), dsec->len * 4 + (uint64) w->nparts * 1024));
	void	   *out;

	*rdep_len_out = 0;
	if (w->nparts <= 1 || w->nblocks == 0)
		return NULL;
	sift_rdep_builder_init(&rdep, CurrentMemoryContext, max_bytes);
	for (uint32 pi = 0; pi < w->nparts && !rdep.overflow; pi++)
	{
		const SiftMemberPostPart *p = &w->parts[pi];

		if ((p->flags & SIFT_MPOST_PART_COARSE) || p->block_count == 0)
			continue;
		for (uint32 b = 0; b < p->block_count && !rdep.overflow; b++)
		{
			const SiftMemberPostBlock *blk = &w->blocks[p->block_first + b];
			char	   *owned = NULL;
			const char *raw = sift_scope_bytes_view(dsec, blk->data_off, blk->data_len, &owned);
			WireCur		cur;
			int64		cur_mem = blk->first_member;

			wire_cur(&cur, raw, blk->data_len);
			for (uint16 i = 0; i < blk->nmembers && !cur.bad && !rdep.overflow; i++)
			{
				if (i > 0)
					cur_mem = (int64) ((uint64) cur_mem + wire_get_var(&cur));
				sift_rdep_add_i64(&rdep, SIFT_RDEP_DOMAIN_SCOPE_MEMBER, 0, cur_mem, pi);
				if (!mpost_skip_gran_list(&cur, w->use_v2))
					break;
			}
			if (owned != NULL)
				pfree(owned);
		}
	}
	out = sift_rdep_builder_finish(&rdep, w->nparts, rdep_len_out);
	sift_rdep_builder_free(&rdep);
	if (out != NULL && *rdep_len_out > PG_UINT32_MAX)
	{
		pfree(out);
		*rdep_len_out = 0;
		return NULL;
	}
	return out;
}

void
sift_mpost_mw_serialize(SiftMpostWriter *w, SiftScopePool *out_pool, SiftScopeSection *out_sec)
{
	SiftMemberPostHdr hdr = {0};
	SiftScopeSection dsec = sift_scpool_section(&w->data);
	uint64		rdep_len = 0;
	void	   *rdep_buf = mpost_build_rdep(w, &dsec, &rdep_len);

	hdr.magic = w->use_v2 ? SIFT_MPOST_V2_MAGIC : SIFT_MPOST_MAGIC;
	hdr.version = w->use_v2 ? SIFT_MPOST_V2_VER : SIFT_MPOST_VER;
	hdr.flags = rdep_buf != NULL ? SIFT_MPOST_HDR_RDEP : 0;
	hdr.nparts = w->nparts;
	hdr.reserved = (uint32) rdep_len;
	hdr.parts_off = sizeof(hdr);
	hdr.blocks_off = hdr.parts_off + (uint64) w->nparts * sizeof(SiftMemberPostPart);
	hdr.data_off = hdr.blocks_off + (uint64) w->nblocks * sizeof(SiftMemberPostBlock);
	sift_scpool_append(out_pool, &hdr, sizeof(hdr));
	if (w->nparts > 0)
		sift_scpool_append(out_pool, w->parts, (uint64) w->nparts * sizeof(SiftMemberPostPart));
	if (w->nblocks > 0)
		sift_scpool_append(out_pool, w->blocks, (uint64) w->nblocks * sizeof(SiftMemberPostBlock));
	if (w->data.len > 0)
		sift_scpool_append_section(out_pool, &dsec, 0, dsec.len);
	if ((out_pool->len & 7) != 0)
	{
		static const char zeros[8] = {0};

		sift_scpool_append(out_pool, zeros, 8 - (out_pool->len & 7));
	}
	if (rdep_buf != NULL)
	{
		sift_scpool_append(out_pool, rdep_buf, rdep_len);
		pfree(rdep_buf);
	}
	*out_sec = sift_scpool_section(out_pool);
}

void
sift_mpost_mw_close(SiftMpostWriter *w)
{
	sift_scpool_close(&w->data);
	if (w->parts != NULL)
		pfree(w->parts);
	if (w->blocks != NULL)
		pfree(w->blocks);
}

/* ---------------------------------------------------------------------------
 * 3. Finish accumulator into SEC_SCOPE_MEMBER_POSTINGS
 * ------------------------------------------------------------------------- */

static const SiftMpostCoarse *
find_coarse(const SiftMpostAcc *a, uint64 part_id)
{
	sift_phase_visit(sift_resource_id(scope_pair_ckpt_v2, find_coarse_visits, count));
	for (uint32 i = 0; i < a->ncoarse; i++)
		if (a->coarse[i].part_id == part_id)
			return &a->coarse[i];
	return NULL;
}

typedef struct PartBuildState
{
	SiftMpostWriter *w;
	SiftMemberPostPart part;
	uint64		budget;
	uint64		start_data_len;
	uint32		start_nblocks;
	bool		over_budget;
	bool		has_any;
	bool		used_bitmap;
	StringInfoData blk_buf;
	StringInfoData run_tmp;
	int64		blk_first;
	int64		blk_prev;
	uint16		blk_nmem;
} PartBuildState;

static void
pbs_init(PartBuildState *ps, SiftMpostWriter *w, const SiftMpostLayout *pl, bool force_coarse, int64 clo, int64 chi)
{
	memset(ps, 0, sizeof(*ps));
	ps->w = w;
	ps->part.part_id = pl->part_id;
	ps->part.part_gen_hash = pl->gen_hash;
	ps->part.base_granule = pl->nspans > 0 ? pl->spans[0].global_base : 0;
	ps->part.ngranules = pl->ngranules;
	ps->part.block_first = w->nblocks;
	ps->budget = MPOST_PART_BUDGET(pl->ngranules);
	ps->start_data_len = w->data.len;
	ps->start_nblocks = w->nblocks;
	ps->over_budget = force_coarse;
	if (force_coarse)
	{
		ps->has_any = true;
		ps->part.member_lo = clo;
		ps->part.member_hi = chi;
	}
	initStringInfo(&ps->blk_buf);
	initStringInfo(&ps->run_tmp);
}

static void
pbs_flush_block(PartBuildState *ps)
{
	if (ps->blk_nmem == 0)
		return;
	if (!ps->over_budget)
	{
		if ((ps->w->data.len - ps->start_data_len) + (uint64) ps->blk_buf.len > ps->budget)
		{
			ps->over_budget = true;
			ps->w->nblocks = ps->start_nblocks;
			ps->w->data.len = ps->start_data_len;
		}
		else
			sift_mpost_mw_push_block(ps->w, ps->blk_first, ps->blk_buf.data, (uint32) ps->blk_buf.len, ps->blk_nmem);
	}
	resetStringInfo(&ps->blk_buf);
	ps->blk_nmem = 0;
}

static void
pbs_add_member(PartBuildState *ps, int64 member, const uint32 *grans, uint32 ng)
{
	if (ng == 0)
		return;
	if (!ps->has_any)
	{
		ps->part.member_lo = ps->part.member_hi = member;
		ps->has_any = true;
	}
	else
	{
		ps->part.member_lo = Min(ps->part.member_lo, member);
		ps->part.member_hi = Max(ps->part.member_hi, member);
	}
	ps->part.nmembers++;
	if (ps->over_budget)
		return;
	if (ps->blk_nmem == 0)
		ps->blk_first = member;
	else
		wire_put_var(&ps->blk_buf, (uint64) member - (uint64) ps->blk_prev);
	ps->blk_prev = member;
	encode_member_grans(&ps->blk_buf, &ps->run_tmp, grans, ng, ps->w->use_v2, &ps->used_bitmap);
	ps->blk_nmem++;
	if (ps->blk_nmem == SIFT_MPOST_BLOCK || ps->blk_buf.len >= 32768)
		pbs_flush_block(ps);
}

void
sift_mpost_finish_ver(SiftMpostAcc *a, const SiftScopePartMapEntry *parts,
					  const uint64 *part_ids, uint32 nparts, bool use_v2,
					  SiftScopePool *out_pool, SiftScopeSection *out_sec)
{
	sift_phase_visit(sift_resource_id(scope_pair_ckpt_v2, mpost_finish_visits, count));
	SiftMpostWriter w;
	SiftScopeSection sorted;
	uint64		nrecs;
	uint64	   *live_pids = NULL;
	uint32		nlive = 0;
	uint32	   *grans = NULL;
	uint32		gcap = 0;
	uint64		ri = 0;

	*out_sec = (SiftScopeSection) {0};
	if (!a->active || nparts == 0)
		return;
	nlive = sift_mpost_collect_pids(parts, part_ids, nparts, &live_pids);
	if (nlive == 0)
	{
		pfree(live_pids);
		return;
	}
	sorted = sift_scsort_finish(&a->recs);
	nrecs = sorted.len / sizeof(SiftMpostRec);
	sift_mpost_mw_init(&w, CurrentMemoryContext, out_pool->limit, a->budget != NULL ? a->budget : out_pool->shared);
	w.use_v2 = use_v2;

	for (uint32 pi = 0; pi < nlive; pi++)
	{
		uint64		pid = live_pids[pi];
		SiftMpostLayout pl;
		const SiftMpostCoarse *c = find_coarse(a, pid);
		PartBuildState ps;
		SiftMpostRec rec;

		sift_mpost_build_layout(pid, parts, part_ids, nparts, &pl);
		pbs_init(&ps, &w, &pl, c != NULL, c != NULL ? c->member_lo : 0, c != NULL ? c->member_hi : 0);
		while (ri < nrecs)
		{
			sift_scope_bytes_read(&sorted, ri * sizeof(rec), sizeof(rec), &rec);
			if (rec.part_id < pid)
			{
				ri++;
				continue;
			}
			if (rec.part_id > pid)
				break;
			{
				int64		mem = rec.member;
				uint32		ng = 0;

				while (ri < nrecs)
				{
					uint32		lg = 0;
					bool		found_lg = false;

					sift_scope_bytes_read(&sorted, ri * sizeof(rec), sizeof(rec), &rec);
					if (rec.part_id != pid || rec.member != mem)
						break;
					for (uint32 si = 0; si < pl.nspans; si++)
						if (rec.gidx >= pl.spans[si].global_base &&
							rec.gidx < pl.spans[si].global_base + pl.spans[si].ngranules)
						{
							lg = pl.spans[si].local_base + (rec.gidx - pl.spans[si].global_base);
							found_lg = true;
							break;
						}
					if (found_lg)
					{
						if (ng == gcap)
						{
							gcap = gcap == 0 ? 64 : gcap * 2;
							grans = grans == NULL ? palloc(sizeof(uint32) * gcap) : repalloc(grans, sizeof(uint32) * gcap);
						}
						if (ng == 0 || grans[ng - 1] != lg)
							grans[ng++] = lg;
					}
					ri++;
				}
				if (ng > 0)
					pbs_add_member(&ps, mem, grans, ng);
			}
		}
	pbs_flush_block(&ps);
	if (ps.has_any)
	{
		if (ps.over_budget)
		{
			ps.part.flags |= SIFT_MPOST_PART_COARSE;
			ps.part.block_first = 0;
			ps.part.block_count = 0;
		}
		else
		{
			if (ps.used_bitmap)
				ps.part.flags |= SIFT_MPOST_PART_BITMAP;
			ps.part.block_count = w.nblocks - ps.part.block_first;
		}
		if (w.nparts == w.pcap)
		{
			const Size bytes = sift_alloc_grow(w.pcap * sizeof(*w.parts),
					((Size) w.pcap + 1) * sizeof(*w.parts), "member posting partitions");

			SIFT_REGROW_IN(CurrentMemoryContext, w.parts, bytes);
			w.pcap = bytes / sizeof(*w.parts);
		}
		w.parts[w.nparts++] = ps.part;
	}
	pfree(ps.blk_buf.data);
	pfree(ps.run_tmp.data);
		if (pl.spans != NULL)
			pfree(pl.spans);
	}
	if (w.nparts > 0)
		sift_mpost_mw_serialize(&w, out_pool, out_sec);
	if (grans != NULL)
		pfree(grans);
	pfree(live_pids);
	sift_mpost_mw_close(&w);
}

void
sift_mpost_finish(SiftMpostAcc *a, const SiftScopePartMapEntry *parts,
				  const uint64 *part_ids, uint32 nparts,
				  SiftScopePool *out_pool, SiftScopeSection *out_sec)
{
	sift_mpost_finish_ver(a, parts, part_ids, nparts, sift_mpost_write_v2(), out_pool, out_sec);
}

void
sift_mpost_finish_source(SiftMpostAcc *a, const SiftScopePartSource *src,
						 const SiftScopePartMapEntry *parts, const uint64 *part_ids,
						 uint32 nparts, SiftScopePool *out_pool, SiftScopeSection *out_sec)
{
	if (src == NULL || src->nparts == 0)
	{
		sift_mpost_finish(a, parts, part_ids, nparts, out_pool, out_sec);
		return;
	}
	{
		StringInfoData pbuf,
					obuf = {0};
		SiftScopeWrite pw;

		initStringInfo(&pbuf);
		pw = (SiftScopeWrite) {.append = sift_scope_write_flat, .arg = &pbuf, .len = 0};
		src->write(src->arg, &pw);
		if (src->write_owners != NULL)
		{
			SiftScopeWrite ow;

			initStringInfo(&obuf);
			ow = (SiftScopeWrite) {.append = sift_scope_write_flat, .arg = &obuf, .len = 0};
			src->write_owners(src->arg, &ow);
		}
		sift_mpost_finish(a, (const SiftScopePartMapEntry *) pbuf.data,
						  (const uint64 *) obuf.data, src->nparts, out_pool, out_sec);
		if (obuf.data != NULL)
			pfree(obuf.data);
		pfree(pbuf.data);
	}
}
