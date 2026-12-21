/*
 * col/f2/scope/chunk_part.c - Key-range-aligned stream partitioning for Chunked/Page-Tree scope summaries.
 *
 * Splits each HOT (L2, L2_YEAR, DAYBLOCKS, EXCL) and COLD (L0_SLICE, L1, TOPK, MONTHMAP) stream
 * along exact section and key-range boundaries, keeping descriptor footers in dedicated chunks
 * outside payload ranges so touching 1 key leaves >= 90% of compressed chunks byte-identical.
 */
#include "postgres.h"

#include "col/compress.h"
#include "col/f2/cube/emit_stream.h"
#include "col/f2/scope/chunk_cow.h"
#include "col/f2/scope/chunk_tree.h"
#include "core/cmp.h"

typedef struct SecPlan
{
	SiftScopeSecEntry sec;
	uint64		span_end;
	uint64		payload_len;
	uint64		footer_len;
	uint64		recs_off;
	uint32		nrec;
	bool		key_split;
	bool		has_footer;
	uint32		chunks;
	uint32		footer_chunks;
	uint32		bin_first;
	uint32		nbins;
} SecPlan;

typedef struct KeyBin
{
	uint32		k0;
	uint32		k1;
	uint64		b0;
	uint64		b1;
	uint32		slots;
	bool		oversize_key;
} KeyBin;

typedef struct PlanItem
{
	uint64		bytes;
	uint32	   *slots_ptr;
	uint32		max_slots;
} PlanItem;

static inline uint64
ceil_div_u64(uint64 a, uint64 b)
{
	return a == 0 ? 0 : (a - 1) / b + 1;
}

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

/* Emit [off, off + len) split into n chunks (each <= eff_max) on SIFT_SCOPE_CHUNK_BYTES boundaries */
static uint16
emit_byte_split(ScopeStreamSeg *segs, uint16 nsegs, uint64 off, uint64 len,
				uint32 n, uint64 eff_max, uint32 k0, uint32 k1, bool has_keys)
{
	uint64		nb,
				max_b,
				pos = 0;
	uint32		min_n;

	if (len == 0)
		return nsegs;
	nb = ceil_div_u64(len, SIFT_SCOPE_CHUNK_BYTES);
	max_b = Max((uint64) 1, eff_max / SIFT_SCOPE_CHUNK_BYTES);
	min_n = (uint32) Max((uint64) 1, ceil_div_u64(nb, max_b));
	if (n < min_n)
		n = min_n;
	if ((uint64) n > nb)
		n = (uint32) nb;
	for (uint32 j = 0; j < n; j++)
	{
		uint64		b_end = (j + 1 == n) ? len : (((nb * (uint64) (j + 1)) / n) * (uint64) SIFT_SCOPE_CHUNK_BYTES);

		if (b_end > len)
			b_end = len;
		segs[nsegs++] = (ScopeStreamSeg) {
			.off = off + pos,
			.len = b_end - pos,
			.k0 = k0,
			.k1 = k1,
			.has_keys = has_keys
		};
		pos = b_end;
	}
	return nsegs;
}

static uint32
footer_rec_size(uint16 tag)
{
	switch (tag)
	{
		case SEC_SCOPE_L1:
			return sizeof(SiftScopeL1Node);
		case SEC_SCOPE_L2:
			return sizeof(SiftScopeL2Root);
		case SEC_SCOPE_L2_YEAR:
			return sizeof(SiftScopeYearCell);
		case SEC_SCOPE_DAYBLOCKS:
			return sizeof(SiftScopeDayBlockEntry);
		case SEC_SCOPE_EXCL:
			return sizeof(SiftScopeExclKey);
		default:
			return 0;
	}
}

/* Emit a key-split section's footer split on record boundaries into n chunks (each <= eff_max) */
static uint16
emit_footer_split(ScopeStreamSeg *segs, uint16 nsegs, const SecPlan *sp,
				  uint32 n, uint64 eff_max)
{
	uint64		foff = sp->sec.off + sp->payload_len;
	uint64		flen = sp->footer_len;
	uint32		rec_size = footer_rec_size(sp->sec.tag);
	uint64		recs_rel,
				recs_end,
				pos = 0;

	if (flen == 0)
		return nsegs;
	if (n <= 1 || rec_size == 0 || sp->nrec <= 1 || sp->recs_off < foff)
		return emit_byte_split(segs, nsegs, foff, flen, n, eff_max, 0, 0, false);

	recs_rel = sp->recs_off - foff;
	recs_end = recs_rel + (uint64) sp->nrec * rec_size;
	if (recs_end > flen)
		return emit_byte_split(segs, nsegs, foff, flen, n, eff_max, 0, 0, false);

	if (n > sp->nrec)
		n = sp->nrec;
	for (uint32 j = 0; j < n; j++)
	{
		uint32		r1 = (uint32) (((uint64) sp->nrec * (j + 1)) / n);
		uint64		b_end = (j + 1 == n) ? flen : recs_rel + (uint64) r1 * rec_size;

		if (b_end > flen)
			b_end = flen;
		if (b_end <= pos)
			continue;
		segs[nsegs++] = (ScopeStreamSeg) {
			.off = foff + pos,
			.len = b_end - pos,
			.k0 = 0,
			.k1 = 0,
			.has_keys = false
		};
		pos = b_end;
	}
	return nsegs;
}

/* Partition a key-splittable payload into feasible bins (each <= eff_max, or single-key > eff_max marked oversize_key) */
static uint32
plan_key_bins(const ScopeKeyLayout *kl, const SecPlan *sp, uint64 eff_max,
			  KeyBin *bins, uint32 cap, uint32 *nbins_out)
{
	uint32		k = 0,
				nb = 0,
				total_slots = 0;
	uint64		off = 0;

	if (sp->payload_len <= eff_max)
	{
		if (cap == 0)
			return UINT32_MAX;
		bins[0] = (KeyBin) {
			.k0 = 0, .k1 = kl->nkeys,
			.b0 = 0, .b1 = sp->payload_len,
			.slots = 1, .oversize_key = false
		};
		*nbins_out = 1;
		return 1;
	}
	while (k < kl->nkeys && off < sp->payload_len)
	{
		uint32		lo,
					hi;

		if (sp->payload_len - off <= eff_max)
		{
			if (nb >= cap || total_slots + 1 > cap)
				return UINT32_MAX;
			bins[nb++] = (KeyBin) {
				.k0 = k, .k1 = kl->nkeys,
				.b0 = off, .b1 = sp->payload_len,
				.slots = 1, .oversize_key = false
			};
			total_slots += 1;
			off = sp->payload_len;
			break;
		}
		lo = k;
		hi = kl->nkeys;
		while (lo < hi)
		{
			uint32		mid = lo + (hi - lo + 1) / 2;
			uint64		moff = key_off_in_sec(kl, sp, mid);

			if (moff < off)
				moff = off;
			if (moff - off <= eff_max)
				lo = mid;
			else
				hi = mid - 1;
		}
		if (lo > k)
		{
			uint64		next_off = key_off_in_sec(kl, sp, lo);

			if (next_off < off)
				next_off = off;
			if (next_off > sp->payload_len)
				next_off = sp->payload_len;
			if (next_off == off)
			{
				k = lo;
				continue;
			}
			if (nb >= cap || total_slots + 1 > cap)
				return UINT32_MAX;
			bins[nb++] = (KeyBin) {
				.k0 = k, .k1 = lo,
				.b0 = off, .b1 = next_off,
				.slots = 1, .oversize_key = false
			};
			total_slots += 1;
			k = lo;
			off = next_off;
		}
		else
		{
			uint64		next_off = key_off_in_sec(kl, sp, k + 1);
			uint64		klen;
			uint32		sub;

			if (next_off < off)
				next_off = off;
			if (next_off > sp->payload_len)
				next_off = sp->payload_len;
			klen = next_off - off;
			sub = (uint32) Max((uint64) 1, ceil_div_u64(klen, eff_max));
			if (nb >= cap || total_slots + sub > cap)
				return UINT32_MAX;
			bins[nb++] = (KeyBin) {
				.k0 = k, .k1 = k + 1,
				.b0 = off, .b1 = next_off,
				.slots = sub, .oversize_key = klen > eff_max
			};
			total_slots += sub;
			k += 1;
			off = next_off;
		}
	}
	*nbins_out = nb;
	return total_slots;
}

/*
 * Split a feasible KeyBin (b1 - b0 <= eff_max) into slots key-aligned chunks.
 * Pass 1 (plan_key_bins) already binary-searched key_off_in_sec to guarantee b1 - b0 <= eff_max,
 * so subdividing by key count inside the bin keeps every chunk <= eff_max while keeping chunk
 * key boundaries completely stable across 1-key incremental refreshes (high chunk_dirty reuse).
 */
static uint16
emit_key_bin(const ScopeKeyLayout *kl, const SecPlan *sp, const KeyBin *bin,
			 ScopeStreamSeg *segs, uint16 nsegs)
{
	uint32		slots = bin->slots;
	uint32		nkeys = bin->k1 - bin->k0;
	uint64		cur_b = bin->b0;

	if (slots <= 1 || nkeys <= 1)
	{
		segs[nsegs++] = (ScopeStreamSeg) {
			.off = sp->sec.off + bin->b0,
			.len = bin->b1 - bin->b0,
			.k0 = bin->k0,
			.k1 = bin->k1,
			.has_keys = nkeys > 0
		};
		return nsegs;
	}
	slots = Min(slots, nkeys);
	for (uint32 j = 0; j < slots; j++)
	{
		uint32		k0 = bin->k0 + (uint32) (((uint64) nkeys * j) / slots);
		uint32		k1 = bin->k0 + (uint32) (((uint64) nkeys * (j + 1)) / slots);
		uint64		next_b = (j + 1 == slots) ? bin->b1 : key_off_in_sec(kl, sp, k1);

		if (next_b < cur_b)
			next_b = cur_b;
		if (next_b > bin->b1)
			next_b = bin->b1;
		segs[nsegs++] = (ScopeStreamSeg) {
			.off = sp->sec.off + cur_b,
			.len = next_b - cur_b,
			.k0 = k0,
			.k1 = k1,
			.has_keys = k1 > k0
		};
		cur_b = next_b;
	}
	return nsegs;
}

static bool
append_bin_items(KeyBin *bins, uint32 nb, bool stable, bool boost_l2,
				 PlanItem *items, uint32 *nitems)
{
	for (uint32 b = 0; b < nb; b++)
	{
		KeyBin	   *kb = &bins[b];
		uint64		blen = kb->b1 - kb->b0;
		uint32		max_s = kb->oversize_key ? kb->slots : (kb->k1 - kb->k0);
		uint64		weight = boost_l2 ? (blen > UINT64_MAX / 4 ? UINT64_MAX : blen * 4) : blen;

		if (*nitems >= SIFT_SCOPE_CTREE_MAX_CHUNKS)
			return false;
		items[(*nitems)++] = (PlanItem) {
			.bytes = stable ? max_s : weight,
			.slots_ptr = &kb->slots,
			.max_slots = Max(kb->slots, max_s)
		};
	}
	return true;
}

static bool
plan_stream_items(const ScopeKeyLayout *kl, SecPlan *sp, uint32 nsp, uint64 eff_max, bool stable,
				  KeyBin *all_bins, PlanItem *items, uint32 *nitems_out, uint32 *nfixed_out)
{
	uint32		nall_bins = 0,
				nitems = 0,
				nfixed = 0;

	for (uint32 i = 0; i < nsp; i++)
	{
		sp[i].chunks = 0;
		sp[i].footer_chunks = 0;
		sp[i].bin_first = 0;
		sp[i].nbins = 0;
		if (sp[i].key_split)
		{
			uint32		nb = 0;
			uint32		min_s = plan_key_bins(kl, &sp[i], eff_max,
											  all_bins + nall_bins,
											  SIFT_SCOPE_CTREE_MAX_CHUNKS - nall_bins,
											  &nb);

			if (min_s == UINT32_MAX || nfixed + min_s > SIFT_SCOPE_CTREE_MAX_CHUNKS)
				return false;
			sp[i].bin_first = nall_bins;
			sp[i].nbins = nb;
			if (!append_bin_items(all_bins + nall_bins, nb, stable,
								  !stable && sp[i].sec.tag == SEC_SCOPE_L2,
								  items, &nitems))
				return false;
			nall_bins += nb;
			nfixed += min_s;
			if (sp[i].has_footer)
			{
				uint32		fmin = (uint32) Max((uint64) 1, ceil_div_u64(sp[i].footer_len, eff_max));

				if (nfixed + fmin > SIFT_SCOPE_CTREE_MAX_CHUNKS || nitems >= SIFT_SCOPE_CTREE_MAX_CHUNKS)
					return false;
				sp[i].footer_chunks = fmin;
				items[nitems++] = (PlanItem) {
					.bytes = sp[i].footer_len,
					.slots_ptr = &sp[i].footer_chunks,
					.max_slots = fmin
				};
				nfixed += fmin;
			}
		}
		else if (sp[i].span_end > sp[i].sec.off)
		{
			uint64		slen = sp[i].span_end - sp[i].sec.off;
			uint32		smin = (uint32) Max((uint64) 1, ceil_div_u64(slen, eff_max));

			if (nfixed + smin > SIFT_SCOPE_CTREE_MAX_CHUNKS || nitems >= SIFT_SCOPE_CTREE_MAX_CHUNKS)
				return false;
			sp[i].chunks = smin;
			items[nitems++] = (PlanItem) {
				.bytes = slen,
				.slots_ptr = &sp[i].chunks,
				.max_slots = (sp[i].sec.tag == SEC_SCOPE_L0_SLICE || sp[i].sec.tag == SEC_SCOPE_TOPK) ?
					Min(ceil_div_u64(slen, SIFT_SCOPE_CHUNK_BYTES), SIFT_SCOPE_CTREE_MAX_CHUNKS) : smin
			};
			nfixed += smin;
		}
	}
	*nitems_out = nitems;
	*nfixed_out = nfixed;
	return true;
}

uint16
sift_scope_partition_stream_ex(const ScopeKeyLayout *kl, const SiftScopeSecEntry *dir, uint32 nsec,
							   uint64 stream_start, uint64 stream_end, uint16 target,
							   uint64 max_raw, bool stable, ScopeStreamSeg *segs)
{
	SecPlan		sp[SIFT_SCOPE_SECTIONS_CAP];
	KeyBin		all_bins[SIFT_SCOPE_CTREE_MAX_CHUNKS];
	PlanItem	items[SIFT_SCOPE_CTREE_MAX_CHUNKS];
	uint32		nsp = 0,
				nitems = 0,
				nfixed = 0,
				budget,
				rem;
	uint64		stream_len,
				cap_limit,
				eff_max;
	uint16		nsegs = 0;

	if (stream_end <= stream_start)
		return 0;
	stream_len = stream_end - stream_start;
	cap_limit = ((uint64) UINT32_MAX - (UINT64CONST(16) << 20)) & ~(uint64) (SIFT_SCOPE_CHUNK_BYTES - 1);
	eff_max = max_raw > 0 ? max_raw : SIFT_SCOPE_CHUNK_MAX_RAW;
	if (eff_max < SIFT_SCOPE_CHUNK_BYTES)
		eff_max = SIFT_SCOPE_CHUNK_BYTES;
	eff_max = (eff_max / SIFT_SCOPE_CHUNK_BYTES) * SIFT_SCOPE_CHUNK_BYTES;
	if (eff_max > cap_limit)
		eff_max = cap_limit;
	if (stream_len > (uint64) SIFT_SCOPE_CTREE_MAX_CHUNKS * cap_limit)
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
						errmsg("scope summary stream exceeds maximum chunk capacity"),
						errhint("Use fewer keys per member or cluster the scope.")));
	if (stream_len > (uint64) SIFT_SCOPE_CTREE_MAX_CHUNKS * eff_max)
	{
		uint64		need = ceil_div_u64(stream_len, SIFT_SCOPE_CTREE_MAX_CHUNKS);

		eff_max = Min(cap_limit, ceil_div_u64(need, SIFT_SCOPE_CHUNK_BYTES) * SIFT_SCOPE_CHUNK_BYTES);
	}
	if (stream_len <= eff_max && (target <= 1 || kl->nkeys <= 1 || kl->l2_roots_base == 0))
	{
		segs[0] = (ScopeStreamSeg) {.off = stream_start, .len = stream_len, .k0 = 0, .k1 = kl->nkeys, .has_keys = kl->nkeys > 0};
		return 1;
	}
	for (uint32 i = 0; i < nsec && nsp < SIFT_SCOPE_SECTIONS_CAP; i++)
		if (dir[i].len > 0 && dir[i].off >= stream_start && dir[i].off < stream_end)
			sp[nsp++] = (SecPlan) {.sec = dir[i], .span_end = dir[i].off + dir[i].len};
	for (uint32 i = 1; i < nsp; i++)
	{
		SecPlan		cur = sp[i];
		uint32		j = i;

		while (j > 0 && sp[j - 1].sec.off > cur.sec.off)
		{
			sp[j] = sp[j - 1];
			j--;
		}
		sp[j] = cur;
	}
	if (nsp == 0)
		return emit_byte_split(segs, 0, stream_start, stream_len,
							   (uint32) ceil_div_u64(stream_len, eff_max), eff_max, 0, 0, false);
	if (sp[0].sec.off > stream_start)
	{
		if (nsp < SIFT_SCOPE_SECTIONS_CAP)
		{
			memmove(&sp[1], &sp[0], (Size) nsp * sizeof(sp[0]));
			sp[0] = (SecPlan) {.sec = {.off = stream_start, .len = sp[1].sec.off - stream_start}};
			nsp++;
		}
		else
			return emit_byte_split(segs, 0, stream_start, stream_len,
								   (uint32) ceil_div_u64(stream_len, eff_max), eff_max, 0, 0, false);
	}
	for (uint32 i = 0; i < nsp; i++)
		sp[i].span_end = i + 1 < nsp ? sp[i + 1].sec.off : stream_end;

	for (uint32 i = 0; i < nsp; i++)
	{
		uint64		pool = 0,
					roff = 0;
		uint32		nrec = 0;
		bool		have_l2 = kl->nkeys > 0 && kl->l2_roots_base > 0;

		switch (sp[i].sec.tag)
		{
			case SEC_SCOPE_L1:
				if (have_l2 &&
					sift_scope_read_footer_meta(kl->obj, &sp[i].sec, sizeof(SiftScopeL1Node), &nrec, &roff, &pool, NULL) &&
					pool > 0 && sp[i].sec.off + pool <= sp[i].span_end)
				{
					sp[i].payload_len = pool;
					sp[i].recs_off = roff;
					sp[i].nrec = nrec;
					sp[i].key_split = true;
				}
				break;
			case SEC_SCOPE_L2:
				if (have_l2 &&
					sift_scope_read_footer_meta(kl->obj, &sp[i].sec, sizeof(SiftScopeL2Root), &nrec, &roff, &pool, NULL) &&
					pool > 0 && sp[i].sec.off + pool <= sp[i].span_end)
				{
					sp[i].payload_len = pool;
					sp[i].recs_off = roff;
					sp[i].nrec = nrec;
					sp[i].key_split = true;
				}
				break;
			case SEC_SCOPE_L2_YEAR:
				if (kl->nkeys > 0 &&
					sift_scope_read_footer_meta(kl->obj, &sp[i].sec, sizeof(SiftScopeYearCell), &nrec, &roff, &pool, NULL) &&
					pool > 0 && sp[i].sec.off + pool <= sp[i].span_end)
				{
					sp[i].payload_len = pool;
					sp[i].recs_off = roff;
					sp[i].nrec = nrec;
					sp[i].key_split = true;
				}
				break;
			case SEC_SCOPE_DAYBLOCKS:
				if (kl->nkeys > 0 &&
					sift_scope_read_footer_meta(kl->obj, &sp[i].sec, sizeof(SiftScopeDayBlockEntry), &nrec, &roff, &pool, NULL) &&
					pool > 0 && sp[i].sec.off + pool <= sp[i].span_end)
				{
					sp[i].payload_len = pool;
					sp[i].recs_off = roff;
					sp[i].nrec = nrec;
					sp[i].key_split = true;
				}
				break;
			case SEC_SCOPE_EXCL:
				if (kl->nkeys > 0 && sp[i].sec.len >= sizeof(SiftScopeExclFooter))
				{
					SiftScopeExclFooter ft;

					raw_read(kl->obj, sp[i].sec.off + sp[i].sec.len - sizeof(ft), sizeof(ft), &ft);
					if (ft.keys_off > 0 && ft.keys_off <= sp[i].sec.len - sizeof(ft) &&
						ft.nkeys > 0 && sp[i].sec.off + ft.keys_off <= sp[i].span_end)
					{
						sp[i].payload_len = ft.keys_off;
						sp[i].recs_off = sp[i].sec.off + ft.keys_off;
						sp[i].nrec = ft.nkeys;
						sp[i].key_split = true;
					}
				}
				break;
			case SEC_SCOPE_TOPK:
				if (have_l2 && sp[i].sec.flags == 0 && sp[i].sec.len > 0 &&
					sp[i].sec.off + sp[i].sec.len <= sp[i].span_end)
				{
					sp[i].payload_len = sp[i].sec.len;
					sp[i].key_split = true;
				}
				break;
			case SEC_SCOPE_MONTHMAP:
				if (have_l2 && sp[i].sec.len > 0 &&
					sp[i].sec.off + sp[i].sec.len <= sp[i].span_end)
				{
					sp[i].payload_len = sp[i].sec.len;
					sp[i].key_split = true;
				}
				break;
			case SEC_SCOPE_L0_SLICE:
			default:
				/* Non-key-ordered (L0 slices, blocked/LZ4 TopK): byte-split on 64 KiB boundaries */
				break;
		}
		if (sp[i].key_split)
		{
			sp[i].has_footer = sp[i].sec.off + sp[i].payload_len < sp[i].span_end;
			sp[i].footer_len = sp[i].has_footer ? sp[i].span_end - (sp[i].sec.off + sp[i].payload_len) : 0;
		}
	}

	if (!plan_stream_items(kl, sp, nsp, eff_max, stable, all_bins, items, &nitems, &nfixed))
	{
		if (eff_max < cap_limit &&
			plan_stream_items(kl, sp, nsp, cap_limit, stable, all_bins, items, &nitems, &nfixed))
			eff_max = cap_limit;
		else
			return emit_byte_split(segs, 0, stream_start, stream_len,
								   (uint32) ceil_div_u64(stream_len, cap_limit), cap_limit, 0, 0, false);
	}

	budget = Min((uint32) SIFT_SCOPE_CTREE_MAX_CHUNKS, Max((uint32) target, nfixed));
	rem = budget > nfixed ? budget - nfixed : 0;
	while (rem > 0)
	{
		uint32		best = UINT32_MAX;
		uint64		best_per = 0;

		for (uint32 k = 0; k < nitems; k++)
		{
			uint64		per;

			if (*items[k].slots_ptr >= items[k].max_slots)
				continue;
			per = items[k].bytes / *items[k].slots_ptr;
			if (per > best_per)
			{
				best_per = per;
				best = k;
			}
		}
		if (best == UINT32_MAX)
			break;
		(*items[best].slots_ptr)++;
		rem--;
	}

	for (uint32 i = 0; i < nsp; i++)
	{
		if (sp[i].key_split)
		{
			for (uint32 b = 0; b < sp[i].nbins; b++)
			{
				const KeyBin *kb = &all_bins[sp[i].bin_first + b];

				if (kb->oversize_key)
					nsegs = emit_byte_split(segs, nsegs, sp[i].sec.off + kb->b0, kb->b1 - kb->b0,
											kb->slots, eff_max, kb->k0, kb->k1, true);
				else
					nsegs = emit_key_bin(kl, &sp[i], kb, segs, nsegs);
			}
			if (sp[i].has_footer)
				nsegs = emit_footer_split(segs, nsegs, &sp[i], sp[i].footer_chunks, eff_max);
		}
		else if (sp[i].span_end > sp[i].sec.off)
			nsegs = emit_byte_split(segs, nsegs, sp[i].sec.off, sp[i].span_end - sp[i].sec.off,
									sp[i].chunks, eff_max, 0, 0, false);
	}
	return nsegs;
}

uint16
sift_scope_partition_stream(const ScopeKeyLayout *kl, const SiftScopeSecEntry *dir, uint32 nsec,
							uint64 stream_start, uint64 stream_end, uint16 target, ScopeStreamSeg *segs)
{
	return sift_scope_partition_stream_ex(kl, dir, nsec, stream_start, stream_end, target,
										  SIFT_SCOPE_CHUNK_MAX_RAW, false, segs);
}

uint16
sift_scope_preserve_stream(const SiftScopeSection *obj, const ScopeChunkReader *old, bool hot,
						   ScopeStreamSeg *segs, uint16 nsegs)
{
	const SiftScopePool *p = obj->arg;
	const uint64 *start = hot ? old->hot_start : old->cold_start;
	const uint64 base = hot ? old->cold_end : 0;
	ScopeStreamSeg result[SIFT_SCOPE_CTREE_MAX_CHUNKS];
	bool		selected[SIFT_SCOPE_CTREE_MAX_CHUNKS] = {0};
	uint64		cursor;
	uint16		n = 0, next = 0;

	if (nsegs == 0 || start == NULL || obj->read != sift_scpool_read || p->borrow_source != old)
		return nsegs;
	cursor = segs[0].off;
	for (uint32 i = 0; i < p->nrefs; i++)
	{
		const SiftScopePoolRef *ref = &p->refs[i];
		const uint64 from = ref->source.off;
		uint16		k = sift_u64_lower_bound(start, old->hdr.nchunks, Max(from, base) - base);

		for (; k < old->hdr.nchunks && base + start[k + 1] <= from + ref->len; k++)
		{
			const ScopeKeyRangeChunk *was = &old->chunks[k];
			const uint64 src = base + start[k];
			const uint64 len = start[k + 1] - start[k];
			const uint64 dst = ref->off + (src - from) - obj->off;
			const uint64 packed = hot ? was->hot_off : was->cold_off;
			const uint32 packed_len = hot ? was->hot_len : was->cold_len;
			const bool	reusable = (packed & SIFT_SCOPE_EXTENT_BIT) != 0 ||
				(old->cow != NULL && packed_len > 0 &&
				 sift_scope_cow_has_range(old->cow, packed, packed_len, SEC_SCOPE_COW_CHUNK));

			if (selected[k] || !reusable || dst < cursor ||
				dst + len > segs[nsegs - 1].off + segs[nsegs - 1].len)
				continue;
			while (cursor < dst)
			{
				const uint64 end = Min(dst, cursor + SIFT_SCOPE_CHUNK_MAX_RAW);
				const ScopeStreamSeg *first = &segs[next];

				if (n == lengthof(result))
					return nsegs;
				result[n++] = (ScopeStreamSeg) {.off = cursor,.len = end - cursor,
					.k0 = first->k0,.k1 = first->k1,.has_keys = first->has_keys};
				cursor = end;
				while (next < nsegs && segs[next].off + segs[next].len <= cursor)
					next++;
			}
			if (n == lengthof(result))
				return nsegs;
			result[n++] = (ScopeStreamSeg) {.off = dst,.len = len,.reused = k + 1,
				.k0 = was->key_first,.k1 = was->key_first + was->key_count,.has_keys = was->key_count > 0};
			selected[k] = true;
			cursor = dst + len;
			while (next < nsegs && segs[next].off + segs[next].len <= cursor)
				next++;
		}
	}
	if (n == 0 || n + nsegs - next > lengthof(result))
		return nsegs;
	for (; next < nsegs; next++)
	{
		ScopeStreamSeg tail = segs[next];
		const uint64 end = tail.off + tail.len;

		tail.off = Max(tail.off, cursor);
		tail.len = end - tail.off;
		result[n++] = tail;
	}
	memcpy(segs, result, n * sizeof(*segs));
	return n;
}


uint32
sift_scope_chunk_key_bound(const ScopeKeyLayout *kl, int64 key, bool upper)
{
	uint32		lo = 0, hi = kl->nkeys;

	while (lo < hi)
	{
		const uint32 mid = lo + (hi - lo) / 2;
		SiftScopeL2Root root;

		raw_read(kl->obj, kl->l2_roots_base + (uint64) mid * sizeof(root), sizeof(root), &root);
		if (root.scope_key < key || (upper && root.scope_key == key))
			lo = mid + 1;
		else
			hi = mid;
	}
	return lo;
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
	if (footer_nrec != l1_span->nrec || (footer_flags & SIFT_SEC_FOOTER_OFF64) != 0 || pool_len > l1_span->off)
		return false;
	padded_pool = (pool_len + 7) & ~UINT64CONST(7);
	if (padded_pool > l1_span->off)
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

void
sift_scope_lz4_pack(const char *raw, uint64 len, StringInfo out)
{
	const Size	cap = len > 0 && sift_colz_available(SIFT_CC_ALG_LZ4) ? sift_colz_bound(SIFT_CC_ALG_LZ4, len) : 0;
	Size		clen = 0;
	char	   *packed = NULL;

	if (len >= MaxAllocSize)
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
						errmsg("scope summary hot header exceeds size limit"),
						errhint("Use fewer keys per member or cluster the scope.")));
	initStringInfo(out);
	if (cap > 0 && cap <= MaxAllocSize)
	{
		packed = palloc(cap);
		clen = sift_colz_compress(SIFT_CC_ALG_LZ4, 9, raw, len, packed, cap);
	}
	if (clen > 0 && clen < (Size) len)
		appendBinaryStringInfo(out, packed, (int) clen);
	else
		appendBinaryStringInfo(out, raw, (int) len);
	if (packed != NULL)
		pfree(packed);
}
