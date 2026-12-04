/*
 * col/f2/cube/mask.c - the granule mask of a scan for some keys of a summary (col/f2/cube/mask.h).
 */
/* check-memory: allow-allocs the arrays follow the granules and the keys of one summary */
#include "core/host.h"

#include "col/f2/cube/mask.h"
#include "col/f2/cube/span.h"
#include "core/popcount.h"

static void
set_bit(uint64 *bits, uint32 g)
{
	bits[g >> 6] |= UINT64CONST(1) << (g & 63);
}

static void
mark_months(const SiftScopeMeta *m, const SiftScopeL2Root *r, const SiftScopeSpan *span,
			uint32 nmonths, const SiftScopeGranRef *refs, SiftScopeReadMask *k)
{
	const uint32 cap = sift_scope_monthmap_ngranules(m, r);
	SiftScopeMonthBucket *buckets = palloc(sizeof(*buckets) * nmonths);
	uint32	   *ords = palloc(sizeof(*ords) * cap);
	int32		lo,
				hi;

	sift_scope_monthmap_buckets(m, r, buckets, nmonths);
	lo = span->lo == PG_INT64_MIN ? buckets[nmonths - 1].month_id : sift_scope_month_of(span->lo);
	hi = span->hi_open ? buckets[0].month_id : sift_scope_month_of(span->hi - 1);
	for (uint32 b = 0; b < nmonths && buckets[b].month_id >= lo; b++)
		if (buckets[b].month_id <= hi)
		{
			const uint32 n = sift_scope_monthmap_bucket_granules(m, r, &buckets[b], ords, cap);

			for (uint32 i = 0; i < n; i++)
				set_bit(k->want, refs[ords[i]].global_granule_idx);
		}
	pfree(ords);
	pfree(buckets);
}

static void
mark_key(const SiftScopeMeta *m, const SiftScopeL2Root *r, const SiftScopeSpan *span, SiftScopeReadMask *k)
{
	const uint32 nmonths = span->all ? 0 : sift_scope_monthmap_nmonths(m, r);

	if (nmonths == 0)
	{
		SiftScopeGranRef stk[128];
		uint32		cap = lengthof(stk);
		SiftScopeGranRef *buf = stk;

		for (uint32 i = 0; i < r->l1_count; i++)
		{
			SiftScopeL1Node scratch;
			const SiftScopeL1Node *nd = sift_scope_node_at(m, r->l1_first + i, &scratch);

			if (nd->nrefs > cap)
			{
				if (buf != stk)
					pfree(buf);
				cap = nd->nrefs;
				buf = palloc(sizeof(*buf) * cap);
			}
			sift_scope_node_refs(m, nd, buf);
			for (uint32 j = 0; j < nd->nrefs; j++)
				set_bit(k->want, buf[j].global_granule_idx);
		}
		if (buf != stk)
			pfree(buf);
		return;
	}
	if (!sift_scope_span_empty(*span))
	{
		uint32		nrefs = 0;
		uint32		cap = Max(r->l1_count * 64, 64);
		SiftScopeGranRef *refs = palloc(sizeof(*refs) * cap);

		for (uint32 i = 0; i < r->l1_count; i++)
		{
			SiftScopeL1Node scratch;
			const SiftScopeL1Node *nd = sift_scope_node_at(m, r->l1_first + i, &scratch);

			if (nrefs + nd->nrefs > cap)
			{
				cap = Min(Max(cap * 2, nrefs + nd->nrefs), (uint32) (MaxAllocSize / sizeof(*refs)));
				refs = repalloc(refs, sizeof(*refs) * cap);
			}
			sift_scope_node_refs(m, nd, refs + nrefs);
			nrefs += nd->nrefs;
		}
		mark_months(m, r, span, nmonths, refs, k);
		pfree(refs);
	}
}

static bool
members_hit(const int64 *v, uint32 n, int64 lo, int64 hi)
{
	uint32		a = 0,
				b = n;

	while (a < b)
	{
		const uint32 mid = a + (b - a) / 2;

		if (v[mid] < lo)
			a = mid + 1;
		else
			b = mid;
	}
	return a < n && v[a] <= hi;
}

/* A granule whose member zone holds a changed member may hold rows of a member that came in the keys */
static void
mark_changed(const SiftScopeMeta *m, const int64 *changed, uint32 nchanged, const SiftScopeGranSource *src, SiftScopeSpan span, SiftScopeReadMask *k)
{
	for (uint32 e = 0; e < m->hdr.nparts; e++)
	{
		const SiftScopePartMapEntry *part = sift_scope_part_at(m, e, &(SiftScopePartMapEntry) {0});

		if (part->part_gen == 0)
			continue;
		for (uint32 g = part->base_granule_idx; g < part->base_granule_idx + part->ngranules; g++)
		{
			SiftScopeGranHead h = {0};

			src->head(src->arg, g, &h);
			if (!span.all && (!h.time.has_min_max || !sift_scope_span_meets(&span, h.time.min, h.time.max)))
				continue;
			if (!h.member.has_min_max || members_hit(changed, nchanged, h.member.min, h.member.max))
				set_bit(k->want, g);
		}
	}
}

static void
rmask_new(const SiftScopeMeta *m, SiftScopeReadMask *out)
{
	const uint32 words = (uint32) ((m->hdr.total_granules + 63) / 64);

	*out = (SiftScopeReadMask) {.n = (uint32) m->hdr.total_granules,.want = palloc0(sizeof(uint64) * Max(words, 1))};
}

static void
mark_keys(const SiftScopeMeta *m, const int64 *keys, uint32 nkeys, const SiftScopeSpan *span, SiftScopeReadMask *out)
{
	for (uint32 i = 0; i < nkeys; i++)
	{
		SiftScopeL2Root scratch;
		const SiftScopeL2Root *r = sift_scope_l2_find(m, keys[i], &scratch);

		if (r != NULL)
			mark_key(m, r, span, out);
	}
}

static void
rmask_count(SiftScopeReadMask *out)
{
	for (uint32 w = 0; w < (out->n + 63) / 64; w++)
		out->kept += (uint64) sift_pc64(out->want[w]);
}

void
sift_scope_rmask_build(const SiftScopeMeta *m, const int64 *keys, uint32 nkeys, const int64 *changed, uint32 nchanged, const SiftScopeGranSource *src, const SiftScopeSpan *span, SiftScopeReadMask *out)
{
	rmask_new(m, out);
	if (nkeys > 0)
		mark_keys(m, keys, nkeys, span, out);
	else
		for (uint32 i = 0; i < m->hdr.nkeys; i++)
			mark_key(m, sift_scope_root_at(m, i, &(SiftScopeL2Root) {0}), span, out);
	if (nchanged > 0)
		mark_changed(m, changed, nchanged, src, *span, out);
	rmask_count(out);
}

void
sift_scope_rmask_members(const SiftScopeMeta *m, const int64 *keys, uint32 nkeys, const int64 *members, uint32 nmembers, const SiftScopeGranSource *src, SiftScopeReadMask *out)
{
	const SiftScopeSpan all = SIFT_SPAN_ALL;

	rmask_new(m, out);
	mark_keys(m, keys, nkeys, &all, out);
	if (nmembers > 0)
		mark_changed(m, members, nmembers, src, all, out);
	rmask_count(out);
}

bool
sift_rmask_want_span(const SiftScopeReadMask *k, uint32 first, uint32 n)
{
	const uint64 end = (uint64) first + n;
	uint32		word = first >> 6;
	uint32		offset = first & 63;

	if (end > k->n)
		return true;
	while ((uint64) word * 64 + offset < end)
	{
		const uint32 bits = (uint32) Min(end - (uint64) word * 64 - offset, 64 - offset);

		if ((k->want[word] >> offset) << (64 - bits))
			return true;
		word++;
		offset = 0;
	}
	return false;
}
