/*
 * col/f2/scope/route_part.c - per-part granule run lookup and sparse filtering for SiftScopeRouter.
 */
#include "postgres.h"

#include "utils/memutils.h"

#include "col/f2/scope/route.h"
#include "core/simd_kern.h"

static const SiftScopeRoutePart *
route_part_runs(const SiftScopeRouter *r, uint64 part_gen, uint32 *nruns)
{
	uint32		lo = 0,
				hi = r->nparts,
				end;

	while (lo < hi)
	{
		const uint32 mid = lo + (hi - lo) / 2;

		if (r->parts[mid].part_gen < part_gen)
			lo = mid + 1;
		else
			hi = mid;
	}
	if (lo == r->nparts || r->parts[lo].part_gen != part_gen)
	{
		*nruns = 0;
		return NULL;
	}
	end = lo + 1;
	while (end < r->nparts && r->parts[end].part_gen == part_gen)
		end++;
	*nruns = end - lo;
	return &r->parts[lo];
}

static bool
route_runs_cover(const SiftScopeRoutePart *p, uint32 nruns, uint32 ngranules)
{
	uint32		cur = 0;

	for (uint32 i = 0; i < nruns && cur < ngranules; i++)
	{
		if (p[i].phys_first != cur)
			return false;
		cur += Min(ngranules - cur, p[i].ngranules);
	}
	return cur >= ngranules;
}

uint32
sift_scope_router_nparts(const SiftScopeRouter *r) { return r->parts_touched; }

uint32
sift_scope_router_part_ngranules(const SiftScopeRouter *r, uint64 part_gen)
{
	uint32		nruns,
				total = 0;
	const SiftScopeRoutePart *p = route_part_runs(r, part_gen, &nruns);

	for (uint32 i = 0; i < nruns; i++)
		total += p[i].ngranules;
	return total;
}

bool
sift_scope_router_equal(const SiftScopeRouter *a, const SiftScopeRouter *b)
{
	uint32		words;

	if (a == b)
		return true;
	if (a == NULL || b == NULL || a->mask.n != b->mask.n || a->mask.kept != b->mask.kept || a->nparts != b->nparts)
		return false;
	words = (uint32) ((a->mask.n + 63) / 64);
	if (words > 0 && memcmp(a->mask.want, b->mask.want, (Size) words * sizeof(uint64)) != 0)
		return false;
	for (uint32 i = 0; i < a->nparts; i++)
		if (a->parts[i].part_gen != b->parts[i].part_gen || a->parts[i].base != b->parts[i].base ||
			a->parts[i].phys_first != b->parts[i].phys_first ||
			a->parts[i].ngranules != b->parts[i].ngranules || a->parts[i].wanted != b->parts[i].wanted)
			return false;
	return true;
}

bool
sift_scope_router_wants_part(const SiftScopeRouter *r, uint64 part_gen)
{
	uint32		nruns;
	const SiftScopeRoutePart *p = route_part_runs(r, part_gen, &nruns);

	if (p == NULL)
		return true;
	for (uint32 i = 0; i < nruns; i++)
		if (p[i].wanted)
			return true;
	return false;
}

bool
sift_scope_router_wants(const SiftScopeRouter *r, uint64 part_gen, uint32 granule)
{
	uint32		nruns;
	const SiftScopeRoutePart *p = route_part_runs(r, part_gen, &nruns);

	if (p == NULL)
		return true;
	for (uint32 i = 0; i < nruns; i++)
	{
		if (granule < p[i].phys_first)
			return true;
		if (granule - p[i].phys_first < p[i].ngranules)
			return sift_rmask_want(&r->mask, p[i].base + (granule - p[i].phys_first));
	}
	return true;
}

static bool
sift_scope_router_wants_any(const SiftScopeReadMask *mask, const SiftScopeRoutePart *p, uint32 nruns, uint32 lo, uint32 hi)
{
	uint32		cur = lo;

	for (uint32 i = 0; i < nruns && cur < hi; i++)
	{
		const uint32 run_end = p[i].phys_first + p[i].ngranules;

		if (run_end <= cur)
			continue;
		if (p[i].phys_first > cur)
			return true;
		{
			const uint32 ov_hi = Min(run_end, hi);

			if (sift_rmask_want_span(mask, p[i].base + (cur - p[i].phys_first), ov_hi - cur))
				return true;
			cur = ov_hi;
		}
	}
	return cur < hi;
}

int
sift_scope_router_filter_spans(const SiftScopeRouter *r, uint64 part_gen, uint32 spans[][2], int nspans)
{
	uint32		nruns;
	const SiftScopeRoutePart *p = route_part_runs(r, part_gen, &nruns);
	int			n = 0;

	if (p == NULL)
		return nspans;
	for (int i = 0; i < nspans; i++)
		if (sift_scope_router_wants_any(&r->mask, p, nruns, spans[i][0], spans[i][1]))
			spans[n][0] = spans[i][0], spans[n++][1] = spans[i][1];
	return n;
}

static bool
extract_words(const uint64 *words, uint32 nw, uint32 base, uint32 *out, uint32 *n, uint32 max)
{
	const uint64 add = sift_colk->bits_count(words, nw);

	if (add == 0)
		return true;
	if (add > max - *n)
		return false;
	if (add + SIFT_COL_IDXPAD <= max - *n)
	{
		*n += sift_colk->bits_to_idx(words, nw, base, out + *n);
		return true;
	}
	for (uint32 w = 0; w < nw; w++)
	{
		uint32		tmp[64 + SIFT_COL_IDXPAD];
		const uint32 k = sift_colk->bits_to_idx(&words[w], 1, base + w * 64, tmp);

		memcpy(out + *n, tmp, k * sizeof(uint32));
		*n += k;
	}
	return true;
}

uint32
sift_scope_router_part_granules(const SiftScopeRouter *r, uint64 part_gen, uint32 ngranules, uint32 *out, uint32 max)
{
	uint32		nruns,
				n = 0,
				cur = 0;
	const SiftScopeRoutePart *p = route_part_runs(r, part_gen, &nruns);

	if (p == NULL || !route_runs_cover(p, nruns, ngranules))
		return UINT32_MAX;
	for (uint32 i = 0; i < nruns && cur < ngranules; i++)
	{
		const uint32 take = Min(ngranules - cur, p[i].ngranules);
		uint32		g = 0;

		if (g < take && ((p[i].base + g) & 63) != 0)
		{
			const uint32 pos = p[i].base + g;
			const uint32 offset = pos & 63;
			const uint32 bits = Min(take - g, 64 - offset);
			const uint64 word = (r->mask.want[pos >> 6] >> offset) & (bits == 64 ? ~UINT64CONST(0) : (UINT64CONST(1) << bits) - 1);

			if (!extract_words(&word, 1, cur + g, out, &n, max))
				return max + 1;
			g += bits;
		}
		if (take - g >= 64)
		{
			const uint32 nw = (take - g) >> 6;

			if (!extract_words(r->mask.want + ((p[i].base + g) >> 6), nw, cur + g, out, &n, max))
				return max + 1;
			g += nw << 6;
		}
		if (g < take)
		{
			const uint32 bits = take - g;
			const uint64 word = r->mask.want[(p[i].base + g) >> 6] & ((UINT64CONST(1) << bits) - 1);

			if (!extract_words(&word, 1, cur + g, out, &n, max))
				return max + 1;
		}
		cur += take;
	}
	return n;
}

bool
sift_scope_router_sparse(const SiftScopeRouter *r, uint64 part_gen, uint32 ngranules)
{
	uint32		nruns,
				cur = 0,
				n = 0;
	const SiftScopeRoutePart *p = route_part_runs(r, part_gen, &nruns);

	if (p == NULL || !route_runs_cover(p, nruns, ngranules))
		return ngranules <= 8;
	for (uint32 i = 0; i < nruns && cur < ngranules && n <= 8; i++)
	{
		const uint32 take = Min(ngranules - cur, p[i].ngranules);

		for (uint32 g = p[i].base, end = g + take; g < end && n <= 8;)
		{
			const uint32 offset = g & 63;
			const uint32 bits = Min(end - g, 64 - offset);

			n += sift_pc64((r->mask.want[g >> 6] >> offset) << (64 - bits));
			g += bits;
		}
		cur += take;
	}
	return n <= 8;
}

static uint32
wanted_named_parts(const SiftScopeRouter *r)
{
	uint32		n = 0;

	for (uint32 i = 0; i < r->nparts;)
	{
		const uint64 gen = r->parts[i].part_gen;
		bool		wanted = false;

		while (i < r->nparts && r->parts[i].part_gen == gen)
			wanted |= r->parts[i++].wanted;
		n += wanted;
	}
	return n;
}

static uint32
part_gen_end(const SiftScopeRouter *r, uint32 start)
{
	const uint64 gen = r->parts[start].part_gen;
	uint32		end = start + 1;

	while (end < r->nparts && r->parts[end].part_gen == gen)
		end++;
	return end;
}

static inline uint64
rmask_load_word(const SiftScopeReadMask *m, uint32 bit_pos, uint32 nbits)
{
	uint32		avail;
	uint32		wi;
	uint32		sh;
	uint64		w;

	if (m == NULL || bit_pos >= m->n)
		return ~UINT64CONST(0);
	avail = Min(nbits, m->n - bit_pos);
	wi = bit_pos >> 6;
	sh = bit_pos & 63u;
	w = m->want[wi] >> sh;
	if (sh != 0 && avail > 64u - sh)
		w |= m->want[wi + 1] << (64u - sh);
	if (avail < nbits)
		w |= ~((UINT64CONST(1) << avail) - 1u);
	return w;
}

static uint64
intersect_seg_bits(uint64 *dst, uint32 dst_base,
				   const SiftScopeReadMask *ma, uint32 a_base,
				   const SiftScopeReadMask *mb, uint32 b_base, uint32 len)
{
	uint64		kept = 0;
	uint32		g = 0;

	if (g < len && ((dst_base + g) & 63u) != 0)
	{
		const uint32 pos = dst_base + g;
		const uint32 dst_off = pos & 63u;
		const uint32 take = Min(len - g, 64u - dst_off);
		const uint64 mask = take == 64u ? ~UINT64CONST(0) : (UINT64CONST(1) << take) - 1u;
		const uint64 w = rmask_load_word(ma, a_base + g, take) &
			rmask_load_word(mb, b_base + g, take) & mask;

		if (w != 0)
		{
			dst[pos >> 6] |= w << dst_off;
			kept += sift_pc64(w);
		}
		g += take;
	}
	if (len - g >= 64u &&
		(ma == NULL || (((a_base + g) & 63u) == 0 && a_base + len <= ma->n)) &&
		(mb == NULL || (((b_base + g) & 63u) == 0 && b_base + len <= mb->n)))
	{
		const uint32 nw = (len - g) >> 6;
		uint64	   *dw = dst + ((dst_base + g) >> 6);

		if (ma != NULL && mb != NULL)
		{
			memcpy(dw, ma->want + ((a_base + g) >> 6), (Size) nw * sizeof(uint64));
			sift_colk->bits_and(dw, mb->want + ((b_base + g) >> 6), nw);
			kept += sift_colk->bits_count(dw, nw);
		}
		else if (ma != NULL)
		{
			memcpy(dw, ma->want + ((a_base + g) >> 6), (Size) nw * sizeof(uint64));
			kept += sift_colk->bits_count(dw, nw);
		}
		else if (mb != NULL)
		{
			memcpy(dw, mb->want + ((b_base + g) >> 6), (Size) nw * sizeof(uint64));
			kept += sift_colk->bits_count(dw, nw);
		}
		else
		{
			memset(dw, 0xFF, (Size) nw * sizeof(uint64));
			kept += (uint64) nw * 64u;
		}
		g += nw << 6;
	}
	while (g < len)
	{
		const uint32 pos = dst_base + g;
		const uint32 take = Min(len - g, 64u);
		const uint64 mask = take == 64u ? ~UINT64CONST(0) : (UINT64CONST(1) << take) - 1u;
		const uint64 w = rmask_load_word(ma, a_base + g, take) &
			rmask_load_word(mb, b_base + g, take) & mask;

		if (w != 0)
		{
			dst[pos >> 6] |= w;
			kept += sift_pc64(w);
		}
		g += take;
	}
	return kept;
}

static void
intersect_part_runs(uint64 gen,
					const SiftScopeReadMask *ma, const SiftScopeRoutePart *pa, uint32 na,
					const SiftScopeReadMask *mb, const SiftScopeRoutePart *pb, uint32 nb,
					SiftScopeRouter *out, uint32 *nruns, uint32 *ngrans)
{
	uint32		i = 0,
				j = 0,
				cur = 0;

	while (true)
	{
		bool		in_a,
					in_b;
		uint32		seg_hi,
					len;

		while (i < na && pa[i].phys_first + pa[i].ngranules <= cur)
			i++;
		while (j < nb && pb[j].phys_first + pb[j].ngranules <= cur)
			j++;
		if (i == na && j == nb)
			break;
		in_a = i < na && pa[i].phys_first <= cur;
		in_b = j < nb && pb[j].phys_first <= cur;
		if (!in_a && !in_b)
		{
			const uint32 next_a = i < na ? pa[i].phys_first : UINT32_MAX;
			const uint32 next_b = j < nb ? pb[j].phys_first : UINT32_MAX;

			cur = Min(next_a, next_b);
			continue;
		}
		if (in_a && in_b)
			seg_hi = Min(pa[i].phys_first + pa[i].ngranules, pb[j].phys_first + pb[j].ngranules);
		else if (in_a)
		{
			seg_hi = pa[i].phys_first + pa[i].ngranules;
			if (j < nb && pb[j].phys_first < seg_hi)
				seg_hi = pb[j].phys_first;
		}
		else
		{
			seg_hi = pb[j].phys_first + pb[j].ngranules;
			if (i < na && pa[i].phys_first < seg_hi)
				seg_hi = pa[i].phys_first;
		}
		len = seg_hi - cur;
		if (out != NULL)
		{
			const uint32 base = *ngrans;
			const uint64 kept = intersect_seg_bits(out->mask.want, base,
												   in_a ? ma : NULL, in_a ? pa[i].base + (cur - pa[i].phys_first) : 0,
												   in_b ? mb : NULL, in_b ? pb[j].base + (cur - pb[j].phys_first) : 0,
												   len);

			out->parts[*nruns] = (SiftScopeRoutePart) {
				.part_gen = gen,
				.base = base,
				.phys_first = cur,
				.ngranules = len,
				.wanted = kept > 0
			};
			out->mask.kept += kept;
		}
		(*nruns)++;
		*ngrans += len;
		cur = seg_hi;
	}
}

static void
intersect_pass(const SiftScopeRouter *a, const SiftScopeRouter *b,
			   SiftScopeRouter *out, uint32 *nruns, uint32 *ngrans)
{
	uint32		ia = 0,
				ib = 0;

	*nruns = 0;
	*ngrans = 0;
	while (ia < a->nparts || ib < b->nparts)
	{
		const bool	has_a = ia < a->nparts;
		const bool	has_b = ib < b->nparts;
		const uint64 gen_a = has_a ? a->parts[ia].part_gen : UINT64_MAX;
		const uint64 gen_b = has_b ? b->parts[ib].part_gen : UINT64_MAX;

		if (has_a && (!has_b || gen_a < gen_b))
		{
			const uint32 ea = part_gen_end(a, ia);

			intersect_part_runs(gen_a, &a->mask, &a->parts[ia], ea - ia, NULL, NULL, 0, out, nruns, ngrans);
			ia = ea;
		}
		else if (has_b && (!has_a || gen_b < gen_a))
		{
			const uint32 eb = part_gen_end(b, ib);

			intersect_part_runs(gen_b, NULL, NULL, 0, &b->mask, &b->parts[ib], eb - ib, out, nruns, ngrans);
			ib = eb;
		}
		else
		{
			const uint32 ea = part_gen_end(a, ia);
			const uint32 eb = part_gen_end(b, ib);

			intersect_part_runs(gen_a, &a->mask, &a->parts[ia], ea - ia, &b->mask, &b->parts[ib], eb - ib, out, nruns, ngrans);
			ia = ea;
			ib = eb;
		}
	}
}

const SiftScopeRouter *
sift_scope_router_intersect(const SiftScopeRouter *a, const SiftScopeRouter *b, MemoryContext cx)
{
	SiftScopeRouter *out;
	uint32		nruns,
				ngrans;
	uint32		wa,
				wb,
				ea,
				eb;

	if (a == NULL)
		return b;
	if (b == NULL || a == b)
		return a;
	intersect_pass(a, b, NULL, &nruns, &ngrans);
	out = MemoryContextAllocZero(cx, sizeof(SiftScopeRouter));
	out->mask.n = ngrans;
	out->mask.want = MemoryContextAllocZero(cx, Max((ngrans + UINT64CONST(63)) / 64, 1) * sizeof(uint64));
	out->parts = MemoryContextAlloc(cx, Max(nruns, 1) * sizeof(SiftScopeRoutePart));
	intersect_pass(a, b, out, &nruns, &ngrans);
	out->nparts = nruns;
	wa = wanted_named_parts(a);
	wb = wanted_named_parts(b);
	ea = a->parts_touched > wa ? a->parts_touched - wa : 0;
	eb = b->parts_touched > wb ? b->parts_touched - wb : 0;
	out->parts_touched = wanted_named_parts(out) + Min(ea, eb);
	return out;
}
