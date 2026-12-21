/*
 * col/f2/scope/route_part.c - per-part granule run lookup and sparse filtering for SiftScopeRouter.
 */
#include "postgres.h"

#include "col/f2/scope/route.h"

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

		for (uint32 g = 0; g < take;)
		{
			const uint32 pos = p[i].base + g;
			const uint32 offset = pos & 63;
			const uint32 bits = Min(take - g, 64 - offset);
			uint64		word = (r->mask.want[pos >> 6] >> offset) & (bits == 64 ? ~UINT64CONST(0) : (UINT64CONST(1) << bits) - 1);

			while (word != 0)
			{
				const uint32 bit = (uint32) pg_rightmost_one_pos64(word);

				if (n == max)
					return max + 1;
				out[n++] = cur + g + bit;
				word &= word - 1;
			}
			g += bits;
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
