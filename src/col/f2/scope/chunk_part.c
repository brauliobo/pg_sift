/*
 * col/f2/scope/chunk_part.c - Key-range-aligned stream partitioning for Chunked/Page-Tree scope summaries.
 *
 * Splits each HOT (L2, L2_YEAR, DAYBLOCKS, EXCL) and COLD (L0_SLICE, L1, TOPK, MONTHMAP) stream
 * along exact section and key-range boundaries, keeping descriptor footers in dedicated chunks
 * outside payload ranges so touching 1 key leaves >= 90% of compressed chunks byte-identical.
 */
#include "postgres.h"

#include "col/f2/cube/emit_stream.h"
#include "col/f2/scope/chunk_tree.h"

typedef struct SecPlan
{
	SiftScopeSecEntry sec;
	uint64		span_end;
	uint64		payload_len;
	uint64		recs_off;
	uint32		nrec;
	bool		key_split;
	bool		has_footer;
	uint32		chunks;
} SecPlan;

static void
raw_read(const SiftScopeSection *s, uint64 off, uint64 len, void *dst)
{
	if (s->p != NULL)
		memcpy(dst, s->p + off, len);
	else if (len > 0)
		s->read(s->arg, s->off + off, len, dst);
}

bool
sift_scope_read_footer_meta(const SiftScopeSection *obj, const SiftScopeSecEntry *e, uint32 rec_size,
							uint32 *nrec, uint64 *recs_off, uint64 *pool_len, bool *off64)
{
	uint32		f[2];
	uint64		pool,
				extra,
				rbytes;

	if (e->len < 16)
		return false;
	raw_read(obj, e->off + e->len - 16, sizeof(f), f);
	raw_read(obj, e->off + e->len - 8, sizeof(pool), &pool);
	extra = (f[1] & SIFT_SEC_FOOTER_OFF64) != 0 ? (uint64) f[0] * sizeof(uint32) : 0;
	rbytes = (uint64) f[0] * rec_size;
	if (rbytes > e->len - 16 || extra > e->len - 16 - rbytes || pool > e->len - 16 - extra - rbytes)
		return false;
	*nrec = f[0];
	*recs_off = e->off + e->len - 16 - extra - rbytes;
	*pool_len = pool;
	if (off64 != NULL)
		*off64 = (f[1] & SIFT_SEC_FOOTER_OFF64) != 0;
	return true;
}

static uint64
key_off_in_sec(const ScopeKeyLayout *kl, const SecPlan *sp, uint32 key_ord)
{
	if (key_ord == 0)
		return 0;
	if (key_ord >= kl->nkeys)
		return sp->payload_len;
	switch (sp->sec.tag)
	{
		case SEC_SCOPE_L2:
			{
				SiftScopeL2Root r;

				raw_read(kl->obj, kl->l2_roots_base + (uint64) key_ord * sizeof(r), sizeof(r), &r);
				return Min(sift_scope_l2_base(&r), sp->payload_len);
			}
		case SEC_SCOPE_L1:
			for (uint32 k = key_ord; k < kl->nkeys; k++)
			{
				SiftScopeL2Root r;

				raw_read(kl->obj, kl->l2_roots_base + (uint64) k * sizeof(r), sizeof(r), &r);
				if (r.l1_count > 0 && r.l1_first < kl->l1_nnodes)
				{
					SiftScopeL1Node nd;
					uint64		off;

					raw_read(kl->obj, kl->l1_descs_base + (uint64) r.l1_first * sizeof(nd), sizeof(nd), &nd);
					if ((nd.flags & SIFT_L1_REL_OFF) != 0 && kl->l1_off64)
					{
						uint32		hi;

						raw_read(kl->obj, kl->l1_hi_base + (uint64) nd.node_id * sizeof(uint32), sizeof(hi), &hi);
						off = ((uint64) hi << 32) | nd.ref_off;
					}
					else
						off = (uint64) nd.ref_off;
					return Min(off, sp->payload_len);
				}
			}
			return sp->payload_len;
		case SEC_SCOPE_TOPK:
			for (uint32 k = key_ord; k < kl->nkeys; k++)
			{
				SiftScopeL2Root r;

				raw_read(kl->obj, kl->l2_roots_base + (uint64) k * sizeof(r), sizeof(r), &r);
				if (r.flags & SIFT_L2_HAS_TOPK)
					return Min(sift_scope_ring_offset(&r), sp->payload_len);
			}
			return sp->payload_len;
		case SEC_SCOPE_MONTHMAP:
			for (uint32 k = key_ord; k < kl->nkeys; k++)
			{
				SiftScopeL2Root r;

				raw_read(kl->obj, kl->l2_roots_base + (uint64) k * sizeof(r), sizeof(r), &r);
				if (r.flags & SIFT_L2_HAS_MONTHMAP)
				{
					uint64		off = ((r.reserved1[1] & UINT64CONST(0xFFFFFFFF)) << 32) | r.monthmap_off;

					return Min(off, sp->payload_len);
				}
			}
			return sp->payload_len;
		case SEC_SCOPE_L2_YEAR:
			{
				uint32		lo = 0,
							hi = sp->nrec;

				while (lo < hi)
				{
					uint32		mid = lo + (hi - lo) / 2;
					SiftScopeYearCell c;

					raw_read(kl->obj, sp->recs_off + (uint64) mid * sizeof(c), sizeof(c), &c);
					if (c.key_ord < key_ord)
						lo = mid + 1;
					else
						hi = mid;
				}
				if (lo < sp->nrec)
				{
					SiftScopeYearCell c;

					raw_read(kl->obj, sp->recs_off + (uint64) lo * sizeof(c), sizeof(c), &c);
					return Min(c.cube_off, sp->payload_len);
				}
				return sp->payload_len;
			}
		case SEC_SCOPE_DAYBLOCKS:
			{
				uint32		lo = 0,
							hi = sp->nrec;

				while (lo < hi)
				{
					uint32		mid = lo + (hi - lo) / 2;
					SiftScopeDayBlockEntry e;

					raw_read(kl->obj, sp->recs_off + (uint64) mid * sizeof(e), sizeof(e), &e);
					if (e.key_ord < key_ord)
						lo = mid + 1;
					else
						hi = mid;
				}
				if (lo < sp->nrec)
				{
					SiftScopeDayBlockEntry e;

					raw_read(kl->obj, sp->recs_off + (uint64) lo * sizeof(e), sizeof(e), &e);
					return Min(e.off, sp->payload_len);
				}
				return sp->payload_len;
			}
		case SEC_SCOPE_EXCL:
			{
				uint32		lo = 0,
							hi = sp->nrec;

				while (lo < hi)
				{
					uint32		mid = lo + (hi - lo) / 2;
					SiftScopeExclKey ek;

					raw_read(kl->obj, sp->recs_off + (uint64) mid * sizeof(ek), sizeof(ek), &ek);
					if (ek.key_ord < key_ord)
						lo = mid + 1;
					else
						hi = mid;
				}
				if (lo < sp->nrec)
				{
					SiftScopeExclKey ek;

					raw_read(kl->obj, sp->recs_off + (uint64) lo * sizeof(ek), sizeof(ek), &ek);
					return Min(ek.all_off, sp->payload_len);
				}
				return sp->payload_len;
			}
		default:
			return sp->payload_len;
	}
}

uint16
sift_scope_partition_stream(const ScopeKeyLayout *kl, const SiftScopeSecEntry *dir, uint32 nsec,
							uint64 stream_start, uint64 stream_end, uint16 target, ScopeStreamSeg *segs)
{
	SecPlan		sp[SIFT_SCOPE_SECTIONS_CAP];
	uint32		nsp = 0,
				nfixed = 0;
	uint64		total_split_w = 0;
	uint16		nsegs = 0;

	if (stream_end <= stream_start)
		return 0;
	if (target <= 1 || kl->nkeys <= 1 || kl->l2_roots_base == 0)
	{
		segs[0] = (ScopeStreamSeg) {.off = stream_start, .len = stream_end - stream_start, .k0 = 0, .k1 = kl->nkeys, .has_keys = kl->nkeys > 0};
		return 1;
	}
	for (uint32 i = 0; i < nsec && nsp < SIFT_SCOPE_SECTIONS_CAP; i++)
		if (dir[i].off >= stream_start && dir[i].off < stream_end)
			sp[nsp++] = (SecPlan) {.sec = dir[i], .span_end = dir[i].off + dir[i].len};
	if (nsp == 0)
	{
		segs[0] = (ScopeStreamSeg) {.off = stream_start, .len = stream_end - stream_start};
		return 1;
	}
	if (sp[0].sec.off > stream_start)
	{
		sp[0].sec.len += sp[0].sec.off - stream_start;
		sp[0].sec.off = stream_start;
	}
	for (uint32 i = 0; i < nsp; i++)
		sp[i].span_end = i + 1 < nsp ? sp[i + 1].sec.off : stream_end;

	for (uint32 i = 0; i < nsp; i++)
	{
		uint64		pool = 0,
					roff = 0;
		uint32		nrec = 0;

		switch (sp[i].sec.tag)
		{
			case SEC_SCOPE_L1:
				if (sift_scope_read_footer_meta(kl->obj, &sp[i].sec, sizeof(SiftScopeL1Node), &nrec, &roff, &pool, NULL) && pool > 0)
				{
					sp[i].payload_len = pool;
					sp[i].recs_off = roff;
					sp[i].nrec = nrec;
					sp[i].key_split = true;
				}
				break;
			case SEC_SCOPE_L2:
				if (sift_scope_read_footer_meta(kl->obj, &sp[i].sec, sizeof(SiftScopeL2Root), &nrec, &roff, &pool, NULL) && pool > 0)
				{
					sp[i].payload_len = pool;
					sp[i].recs_off = roff;
					sp[i].nrec = nrec;
					sp[i].key_split = true;
				}
				break;
			case SEC_SCOPE_L2_YEAR:
				if (sift_scope_read_footer_meta(kl->obj, &sp[i].sec, sizeof(SiftScopeYearCell), &nrec, &roff, &pool, NULL) && pool > 0)
				{
					sp[i].payload_len = pool;
					sp[i].recs_off = roff;
					sp[i].nrec = nrec;
					sp[i].key_split = true;
				}
				break;
			case SEC_SCOPE_DAYBLOCKS:
				if (sift_scope_read_footer_meta(kl->obj, &sp[i].sec, sizeof(SiftScopeDayBlockEntry), &nrec, &roff, &pool, NULL) && pool > 0)
				{
					sp[i].payload_len = pool;
					sp[i].recs_off = roff;
					sp[i].nrec = nrec;
					sp[i].key_split = true;
				}
				break;
			case SEC_SCOPE_EXCL:
				if (sp[i].sec.len >= sizeof(SiftScopeExclFooter))
				{
					SiftScopeExclFooter ft;

					raw_read(kl->obj, sp[i].sec.off + sp[i].sec.len - sizeof(ft), sizeof(ft), &ft);
					if (ft.keys_off > 0 && ft.keys_off <= sp[i].sec.len - sizeof(ft) && ft.nkeys > 0)
					{
						sp[i].payload_len = ft.keys_off;
						sp[i].recs_off = sp[i].sec.off + ft.keys_off;
						sp[i].nrec = ft.nkeys;
						sp[i].key_split = true;
					}
				}
				break;
				case SEC_SCOPE_TOPK:
				if (sp[i].sec.flags == 0 && sp[i].sec.len > 0)
				{
					sp[i].payload_len = sp[i].sec.len;
					sp[i].key_split = true;
				}
				break;
			case SEC_SCOPE_MONTHMAP:
				if (sp[i].sec.len > 0)
				{
					sp[i].payload_len = sp[i].sec.len;
					sp[i].key_split = true;
				}
				break;
			default:
				break;
		}
		if (sp[i].key_split)
		{
			sp[i].has_footer = sp[i].sec.off + sp[i].payload_len < sp[i].span_end;
			sp[i].chunks = 1;
			nfixed += 1 + (sp[i].has_footer ? 1 : 0);
			total_split_w += Max((sp[i].payload_len + 32768) / 65536, (uint64) 1);
		}
		else if (sp[i].span_end > sp[i].sec.off)
			nfixed += 1;
	}
	if (nfixed > target)
	{
		segs[0] = (ScopeStreamSeg) {.off = stream_start, .len = stream_end - stream_start};
		return 1;
	}
	if (total_split_w > 0 && target > nfixed)
	{
		uint32		extra = target - nfixed;
		uint32		rem = extra;

		for (uint32 i = 0; i < nsp && rem > 0; i++)
		{
			if (!sp[i].key_split)
				continue;
			uint64		w = Max((sp[i].payload_len + 32768) / 65536, (uint64) 1);
			uint32		add = (uint32) ((extra * w) / total_split_w);

			add = Min(add, rem);
			add = Min(add, kl->nkeys > sp[i].chunks ? kl->nkeys - sp[i].chunks : 0);
			sp[i].chunks += add;
			rem -= add;
		}
		while (rem > 0)
		{
			uint32		best = UINT32_MAX;
			uint64		best_per = 0;

			for (uint32 i = 0; i < nsp; i++)
			{
				if (!sp[i].key_split || sp[i].chunks >= kl->nkeys)
					continue;
				uint64		per = sp[i].payload_len / sp[i].chunks;

				if (per > best_per)
				{
					best_per = per;
					best = i;
				}
			}
			if (best == UINT32_MAX)
				break;
			sp[best].chunks++;
			rem--;
		}
	}
	for (uint32 i = 0; i < nsp; i++)
	{
		if (sp[i].key_split)
		{
			uint64		prev = 0;

			for (uint32 j = 0; j < sp[i].chunks; j++)
			{
				uint32		k0 = (uint32) (((uint64) kl->nkeys * j) / sp[i].chunks);
				uint32		k1 = (uint32) (((uint64) kl->nkeys * (j + 1)) / sp[i].chunks);
				uint64		b1 = (j + 1 == sp[i].chunks) ? sp[i].payload_len : key_off_in_sec(kl, &sp[i], k1);

				if (b1 < prev)
					b1 = prev;
				if (b1 > sp[i].payload_len)
					b1 = sp[i].payload_len;
				segs[nsegs++] = (ScopeStreamSeg) {
					.off = sp[i].sec.off + prev, .len = b1 - prev,
					.k0 = k0, .k1 = k1, .has_keys = k1 > k0
				};
				prev = b1;
			}
			if (sp[i].has_footer)
				segs[nsegs++] = (ScopeStreamSeg) {
					.off = sp[i].sec.off + sp[i].payload_len,
					.len = sp[i].span_end - (sp[i].sec.off + sp[i].payload_len)
				};
		}
		else if (sp[i].span_end > sp[i].sec.off)
			segs[nsegs++] = (ScopeStreamSeg) {.off = sp[i].sec.off, .len = sp[i].span_end - sp[i].sec.off};
	}
	return nsegs;
}

bool
sift_scope_l1_exact_delta(char *to, const char *from, uint64 off, uint32 len, uint64 cold_end,
						  const ScopePlaneSpan *spans, uint32 nspans, bool put)
{
	const ScopePlaneSpan *l1_span = NULL;
	uint64		footer_off,
				pool_len = 0,
				padded_pool,
				l1_off;
	uint32		footer_nrec = 0,
				footer_flags = 0;
	bool		moved = false;

	for (uint32 i = 0; i < nspans; i++)
		if (spans[i].width == sizeof(SiftScopeL1Node) && (uint64) spans[i].off < cold_end)
		{
			l1_span = &spans[i];
			break;
		}
	if (l1_span == NULL || l1_span->nrec == 0)
		return false;
	footer_off = (uint64) l1_span->off + (uint64) l1_span->nrec * sizeof(SiftScopeL1Node);
	if ((uint64) l1_span->off < off || footer_off + 16 > off + len)
		return false;
	memcpy(&footer_nrec, from + (footer_off - off), sizeof(footer_nrec));
	memcpy(&footer_flags, from + (footer_off - off) + 4, sizeof(footer_flags));
	memcpy(&pool_len, from + (footer_off - off) + 8, sizeof(pool_len));
	padded_pool = (pool_len + 7) & ~UINT64CONST(7);
	if (footer_nrec != l1_span->nrec || (footer_flags & SIFT_SEC_FOOTER_OFF64) != 0 || padded_pool > l1_span->off)
		return false;
	l1_off = (uint64) l1_span->off - padded_pool;
	if (l1_off < off)
		return false;
	for (uint32 r = 0; r < l1_span->nrec; r++)
	{
		SiftScopeL1Node nd;
		uint32		nm,
					at;
		uint64		stack_buf[SIFT_SCOPE_EXACT_MEMBERS];
		uint64	   *tmp;

		memcpy(&nd, from + ((uint64) l1_span->off - off) + (uint64) r * sizeof(nd), sizeof(nd));
		if (nd.bloom_len == 0 || (nd.flags & SIFT_L1_HAS_BLOOM) || (nd.bloom_len & 7) != 0)
			continue;
		nm = nd.bloom_len / 8;
		if (nm <= 1 || (uint64) nd.bloom_off + nd.bloom_len > pool_len)
			continue;
		if (!moved)
		{
			if (to != from)
				memcpy(to, from, len);
			moved = true;
		}
		at = (uint32) (l1_off + nd.bloom_off - off);
		tmp = nm <= SIFT_SCOPE_EXACT_MEMBERS ? stack_buf : palloc((Size) nm * sizeof(uint64));
		if (put)
		{
			uint64		prev = 0;

			for (uint32 j = 0; j < nm; j++)
			{
				uint64		v;

				memcpy(&v, from + at + (Size) j * 8, 8);
				tmp[j] = v - prev;
				prev = v;
			}
			for (uint32 j = 0; j < nm; j++)
				for (uint32 b = 0; b < 8; b++)
					to[at + b * nm + j] = ((const char *) tmp)[(Size) j * 8 + b];
		}
		else
		{
			uint64		acc = 0;

			for (uint32 j = 0; j < nm; j++)
				for (uint32 b = 0; b < 8; b++)
					((char *) tmp)[(Size) j * 8 + b] = from[at + b * nm + j];
			for (uint32 j = 0; j < nm; j++)
			{
				acc += tmp[j];
				memcpy(to + at + (Size) j * 8, &acc, 8);
			}
		}
		if (tmp != stack_buf)
			pfree(tmp);
	}
	return moved;
}
