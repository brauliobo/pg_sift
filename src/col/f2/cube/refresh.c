/*
 * col/f2/cube/refresh.c - brings a summary up to date without a whole-index rebuild: after pair edits (sift_scope_refresh_dirty) and after a
 * compaction of entity parts (sift_scope_refresh_parts). This file decides what goes, assemble.c rebuilds it and writes the object.
 *
 * Pair edits: of a key whose members changed, a level-1 node goes when it may hold a changed member (its range or Bloom says so) or one of its
 * granules holds one (the zone of the granule says so); the granules of those nodes and the granules that hold a member that came in are what
 * the rebuild takes. Compaction: a node goes when one of its refs is to a retired part; the rebuild takes the granules of the new parts and the
 * other refs of those nodes. Every other node, and every key with no node that goes, is copied as bytes.
 */
/* check-memory: allow-allocs the arrays follow the keys, level-1 nodes and granules of one summary, which the refresh holds by design */
#include "core/host.h"

#include "core/cmp.h"
#include "col/f2/cube/int.h"

static int
u32_cmp(const void *a, const void *b)
{
	return sift_cmp_u32(a, b);
}

static bool
in_sorted(const uint32 *v, uint32 n, uint32 x)
{
	return n > 0 && bsearch(&x, v, n, sizeof(uint32), u32_cmp) != NULL;
}

/* The first index of v[0..n) that is not less than x */
static uint32
lower_bound(const int64 *v, uint32 n, int64 x)
{
	uint32		lo = 0,
				hi = n;

	while (lo < hi)
	{
		uint32		mid = lo + (hi - lo) / 2;

		if (v[mid] < x)
			lo = mid + 1;
		else
			hi = mid;
	}
	return lo;
}

/* The union of two ascending lists, distinct; returns the count */
static uint32
union_sorted(const uint32 *a, uint32 na, const uint32 *b, uint32 nb, uint32 *out)
{
	uint32		i = 0,
				j = 0,
				n = 0;

	while (i < na || j < nb)
	{
		uint32		v = j == nb || (i < na && a[i] <= b[j]) ? a[i++] : b[j++];

		if (n == 0 || out[n - 1] != v)
			out[n++] = v;
	}
	return n;
}

/* The pairs of the new snapshot that belong to the keys (ascending): the keys of the map are ascending too, so which of them are asked is one pass over both */
static SiftScopePairMap *
key_pairs(const SiftScopePairMap *pm, const int64 *keys, uint32 nkeys, bool multiset)
{
	SiftScopeMemberKey *pairs;
	bool	   *asked = palloc0(Max(pm->nkeys, 1));
	uint64		n = 0,
				k = 0;
	SiftScopePairMap *sub;

	for (uint32 a = 0, b = 0; a < pm->nkeys && b < nkeys;)
	{
		if (pm->scope_keys[a] < keys[b])
			a++;
		else if (pm->scope_keys[a] > keys[b])
			b++;
		else
			asked[a++] = true, b++;
	}
	for (uint32 i = 0; i < pm->nmembers; i++)
		for (uint64 j = pm->offsets[i]; j < pm->offsets[i + 1]; j++)
			n += asked[pm->key_ordinals[j]];
	/* check-memory: allow subset of pairs for dirty keys may exceed 1 GiB on huge scopes */
	pairs = MemoryContextAllocHuge(CurrentMemoryContext, sizeof(*pairs) * Max(n, (uint64) 1));
	for (uint32 i = 0; i < pm->nmembers; i++)
		for (uint64 j = pm->offsets[i]; j < pm->offsets[i + 1]; j++)
			if (asked[pm->key_ordinals[j]])
				pairs[k++] = (SiftScopeMemberKey) {pm->member_ids[i], pm->scope_keys[pm->key_ordinals[j]]};
	sub = sift_spm_build(pairs, n, multiset);
	pfree(pairs);
	pfree(asked);
	return sub;
}

/* ---------------------------------------------------------------------------
 * 1. Pair edits
 * ------------------------------------------------------------------------- */

typedef struct Hits
{
	uint32	   *g;
	uint32		n;
	uint32		cap;
} Hits;

typedef struct MemberKey
{
	int64		member;
	uint32		k;
} MemberKey;

static int
member_key_cmp(const void *a, const void *b)
{
	const MemberKey *x = a,
			   *y = b;

	if (x->member != y->member)
		return x->member < y->member ? -1 : 1;
	return x->k < y->k ? -1 : x->k > y->k;
}

static uint32
member_key_lower(const MemberKey *all, uint32 n, int64 member)
{
	uint32		lo = 0;

	while (lo < n)
	{
		uint32		mid = lo + (n - lo) / 2;

		if (all[mid].member < member)
			lo = mid + 1;
		else
			n = mid;
	}
	return lo;
}

static void
hits_add(Hits *hits, uint32 *last, uint32 k, uint32 g)
{
	Hits	   *h = &hits[k];

	if (last[k] == g + 1)
		return;
	last[k] = g + 1;
	if (h->n == h->cap)
	{
		h->cap = h->cap == 0 ? 16 : h->cap * 2;
		h->g = h->g == NULL ? palloc(sizeof(uint32) * h->cap) : repalloc(h->g, sizeof(uint32) * h->cap);
	}
	h->g[h->n++] = g;
}

/* Integer zones bound journal members directly. Coded string members need the codes actually present in a granule. */
static void
granules_hit(const SiftScopePartMapEntry *parts, uint32 nparts, const SiftScopeDirty *dirty, uint32 ndirty, const SiftScopeGranSource *src, bool coded, Hits *hits)
{
	uint32		nall = 0;
	MemberKey  *all;
	uint32	   *last = palloc0(sizeof(uint32) * Max(ndirty, 1));
	SiftEntHome *runs = coded && ndirty > 0 ? palloc(sizeof(SiftEntHome) << SIFT_GRANULE_ROW_BITS) : NULL;

	for (uint32 k = 0; k < ndirty; k++)
		nall += dirty[k].nmembers;
	all = palloc(sizeof(*all) * Max(nall, 1));
	nall = 0;
	for (uint32 k = 0; k < ndirty; k++)
		for (uint32 i = 0; i < dirty[k].nmembers; i++)
			all[nall++] = (MemberKey) {dirty[k].members[i], k};
	qsort(all, nall, sizeof(*all), member_key_cmp);
	int64	   *members = NULL;
	uint32		nmembers = 0;

	if (runs != NULL && src->member_mask != NULL && nall != 0)
	{
		members = palloc(nall * sizeof(*members));
		for (uint32 i = 0; i < nall; i++)
			if (nmembers == 0 || members[nmembers - 1] != all[i].member)
				members[nmembers++] = all[i].member;
	}
	for (uint32 e = 0; nall > 0 && e < nparts; e++)
	{
		uint32		base = parts[e].base_granule_idx;
		uint32		ng = parts[e].ngranules;
		bool	   *keep = NULL;

		if (parts[e].part_gen == 0 || ng == 0)
			continue;
		if (members != NULL)
		{
			keep = palloc0(ng * sizeof(*keep));
			src->member_mask(src->arg, members, nmembers, base, ng, keep);
		}
		for (uint32 g = base; g < base + ng; g++)
		{
			SiftScopeGranHead h = {0};

			if (keep != NULL && !keep[g - base])
				continue;
			if (runs != NULL)
			{
				uint32		n = src->runs(src->arg, g, runs);

				for (uint32 i = 0; i < n; i++)
					for (uint32 j = member_key_lower(all, nall, runs[i].entity_id); j < nall && all[j].member == runs[i].entity_id; j++)
						hits_add(hits, last, all[j].k, g);
			}
			else
			{
				src->head(src->arg, g, &h);
				if (!h.member.has_min_max)
					continue;
				for (uint32 j = member_key_lower(all, nall, h.member.min); j < nall && all[j].member <= h.member.max; j++)
					hits_add(hits, last, all[j].k, g);
			}
		}
		if (keep != NULL)
			pfree(keep);
	}
	if (members != NULL)
		pfree(members);
	if (runs != NULL)
		pfree(runs);
	pfree(all);
	pfree(last);
}

/* The nodes of a dirty key that go: one that may hold a changed member, or a granule that holds one */
static void
plan_dirty_key(const SiftScopeMeta *old, const SiftScopeDirty *d, const Hits *hits, SiftKeyPlan *p)
{
	p->key = d->key;
	p->old = sift_scope_l2_find(old, d->key, &p->old_root);
	if (p->old != NULL)
	{
		p->dirty_node = palloc0(sizeof(bool) * Max(p->old->l1_count, 1));
		for (uint32 i = 0; i < p->old->l1_count; i++)
		{
			const SiftScopeL1Node *nd = sift_scope_node_at(old, p->old->l1_first + i, &(SiftScopeL1Node) {0});
			SiftScopeGranRef refs[SIFT_SCOPE_L1_CAP];

			p->dirty_node[i] = sift_scope_node_hits_any(old, nd, d->members, d->nmembers);
			SIFT_INVARIANT(nd->nrefs <= SIFT_SCOPE_L1_CAP, "scope refresh: a node of %u refs", nd->nrefs);
			sift_scope_node_refs(old, nd, refs);
			for (uint32 q = 0; q < nd->nrefs && !p->dirty_node[i]; q++)
				p->dirty_node[i] = in_sorted(hits->g, hits->n, refs[q].global_granule_idx);
		}
	}
	sift_plan_drops(old, p);
	p->mask = palloc(sizeof(uint32) * Max(p->ndrop + hits->n, 1));
	p->nmask = union_sorted(p->drop, p->ndrop, hits->g, hits->n, p->mask);
}

/* The granules a refresh passes over: every granule of a mask, once */
static uint32
pass_list(const SiftKeyPlan *plans, uint32 nplans, uint32 **out)
{
	uint32		total = 0,
				n = 0;
	uint32	   *all;

	for (uint32 p = 0; p < nplans; p++)
		total += plans[p].nmask;
	all = palloc(sizeof(uint32) * Max(total, 1));
	for (uint32 p = 0; p < nplans; p++)
		for (uint32 i = 0; i < plans[p].nmask; i++)
			all[n++] = plans[p].mask[i];
	if (n > 0)
		qsort(all, n, sizeof(uint32), u32_cmp);
	total = 0;
	for (uint32 i = 0; i < n; i++)
		if (total == 0 || all[total - 1] != all[i])
			all[total++] = all[i];
	*out = all;
	return total;
}

void
sift_scope_refresh_dirty(const SiftScopeMeta *old, const SiftScopeBuildSpec *spec, SiftScopePairMap *pm, const SiftScopeDirty *dirty, uint32 ndirty, const SiftScopeGranSource *src, StringInfo out, SiftScopeBuildStats *stats)
{
	SiftRefreshJob job;
	Hits	   *hits = palloc0(sizeof(*hits) * Max(ndirty, 1));
	int64	   *keys = palloc(sizeof(int64) * Max(ndirty, 1));
	uint32	   *pass;

	memset(&job, 0, sizeof(job));
	job.parts = palloc(sizeof(*job.parts) * Max(old->hdr.nparts, 1));
	sift_scope_bytes_read(&old->partmap, 0, sizeof(*job.parts) * old->hdr.nparts, job.parts);
	granules_hit(job.parts, old->hdr.nparts, dirty, ndirty, src, (spec->flags & SIFT_SMETA_CODED_MEM) != 0, hits);
	job.plans = palloc0(sizeof(SiftKeyPlan) * Max(ndirty, 1));
	for (uint32 k = 0; k < ndirty; k++)
	{
		keys[k] = dirty[k].key;
		plan_dirty_key(old, &dirty[k], &hits[k], &job.plans[k]);
	}
	job.nplans = ndirty;
	job.old = old;
	job.spec = *spec;
	job.pairs = pm;
	job.sub = key_pairs(pm, keys, ndirty, (spec->flags & SIFT_SMETA_MULTISET) != 0);
	job.nparts = old->hdr.nparts;
	job.total_granules = (uint32) old->hdr.total_granules;
	job.max_part_gen = old->hdr.max_part_gen;
	job.npass = pass_list(job.plans, ndirty, &pass);
	job.pass = pass;
	sift_refresh_run(&job, src, out, stats);
	sift_spm_free(job.sub);
}

/* ---------------------------------------------------------------------------
 * 2. Compaction of parts
 * ------------------------------------------------------------------------- */

typedef struct Range
{
	uint32		lo;
	uint32		hi;
} Range;

static bool
in_ranges(const Range *r, uint32 n, uint32 g)
{
	uint32		lo = 0,
				hi = n;

	while (lo < hi)
	{
		uint32		mid = lo + (hi - lo) / 2;

		if (g >= r[mid].hi)
			lo = mid + 1;
		else
			hi = mid;
	}
	return lo < n && g >= r[lo].lo;
}

/* The route of a compaction is made again from the granules of the parts that stay: the homes of the ones a rebuilt node does not pass over are noted alone */
static void
route_homes_pass(SiftRefreshJob *job, uint32 nold_parts, const uint32 *passed, uint32 npassed)
{
	uint32	   *homes = palloc(sizeof(uint32) * Max(job->all_lo, 1));
	uint32		n = 0,
				p = 0;

	for (uint32 i = 0; i < nold_parts; i++)
	{
		const SiftScopePartMapEntry *part = &job->parts[i];

		if (part->part_gen == 0)
			continue;
		for (uint32 g = part->base_granule_idx; g < part->base_granule_idx + part->ngranules; g++)
		{
			while (p < npassed && passed[p] < g)
				p++;
			if (!(p < npassed && passed[p] == g))
				homes[n++] = g;
		}
	}
	job->route_rebuild = true;
	job->homes_pass = homes;
	job->nhomes_pass = n;
}

static int
zone_cmp(const void *a, const void *b)
{
	return sift_cmp_i64(a, b);
}

/* The sorted (min, max) pairs as disjoint ascending ones; returns their count */
static uint32
merge_zones(int64 *zone, uint32 n)
{
	uint32		w = 0;

	for (uint32 i = 1; i < n; i++)
		if (zone[2 * i] <= zone[2 * w + 1])
			zone[2 * w + 1] = Max(zone[2 * w + 1], zone[2 * i + 1]);
		else
		{
			w++;
			zone[2 * w] = zone[2 * i];
			zone[2 * w + 1] = zone[2 * i + 1];
		}
	return n == 0 ? 0 : w + 1;
}

#define KEYS_TOUCHED_SCAN_GRANS 64

/* The keys that may have rows in the granules [lo, hi), ascending: those with a member inside the zone of one of them, every key of the pairs when a granule has no zone */
static int64 *
keys_touched(const SiftScopePairMap *pm, const SiftScopeGranSource *src, uint32 lo, uint32 hi, uint32 *n)
{
	int64	   *zone = palloc(sizeof(int64) * 2 * Max(hi - lo, 1));
	int64	   *keys = palloc(sizeof(int64) * Max(pm->nkeys, 1));
	bool	   *hit = palloc0(sizeof(bool) * Max(pm->nkeys, 1));
	uint32		nozone_g[KEYS_TOUCHED_SCAN_GRANS];
	uint32		nzone = 0,
				nozone = 0;

	*n = 0;
	for (uint32 g = lo; g < hi; g++)
	{
		SiftScopeGranHead h;

		memset(&h, 0, sizeof(h));
		src->head(src->arg, g, &h);
		if (!h.member.has_min_max)
		{
			if (src->runs == NULL || hi - lo > KEYS_TOUCHED_SCAN_GRANS || nozone == KEYS_TOUCHED_SCAN_GRANS)
			{
				memset(hit, true, sizeof(bool) * pm->nkeys);
				nzone = UINT32_MAX;
				break;
			}
			nozone_g[nozone++] = g;
			continue;
		}
		zone[2 * nzone] = h.member.min;
		zone[2 * nzone + 1] = h.member.max;
		nzone++;
	}
	if (nzone != UINT32_MAX)
	{
		if (nzone > 0)
		{
			qsort(zone, nzone, sizeof(int64) * 2, zone_cmp);
			nzone = merge_zones(zone, nzone);
			for (uint32 i = 0, z = 0; i < pm->nmembers; i++)
			{
				while (z < nzone && zone[2 * z + 1] < pm->member_ids[i])
					z++;
				if (z < nzone && zone[2 * z] <= pm->member_ids[i])
					for (uint64 j = pm->offsets[i]; j < pm->offsets[i + 1]; j++)
						hit[pm->key_ordinals[j]] = true;
			}
		}
		if (nozone > 0)
		{
			SiftEntHome *runs = palloc(sizeof(SiftEntHome) << SIFT_GRANULE_ROW_BITS);

			for (uint32 k = 0; k < nozone; k++)
			{
				const uint32 nr = src->runs(src->arg, nozone_g[k], runs);

				for (uint32 i = 0; i < nr; i++)
				{
					const uint32 *ords;
					uint32		no;

					if (sift_spm_slice(pm, runs[i].entity_id, &ords, &no))
						for (uint32 j = 0; j < no; j++)
							hit[ords[j]] = true;
				}
			}
			pfree(runs);
		}
	}
	for (uint32 o = 0; o < pm->nkeys; o++)
		if (hit[o])
			keys[(*n)++] = pm->scope_keys[o];
	qsort(keys, *n, sizeof(int64), sift_cmp_i64);
	pfree(zone);
	pfree(hit);
	return keys;
}

/* The plan of a key whose nodes that hold a retired granule go and that takes the new granules; false when there is nothing to do for it */
static bool
plan_key(const SiftScopeMeta *old, const SiftScopeL2Root *r, int64 key, bool takes_new, const Range *retired, uint32 nretired, SiftKeyPlan *p)
{
	bool		any = false;

	p->key = key;
	if (r != NULL)
		p->old_root = *r;
	p->old = r != NULL ? &p->old_root : NULL;
	p->dirty_node = palloc0(sizeof(bool) * Max(r == NULL ? 0 : r->l1_count, 1));
	for (uint32 i = 0; r != NULL && nretired > 0 && i < r->l1_count; i++)
	{
		const SiftScopeL1Node *nd = sift_scope_node_at(old, r->l1_first + i, &(SiftScopeL1Node) {0});
		SiftScopeGranRef refs[SIFT_SCOPE_L1_CAP];

		SIFT_INVARIANT(nd->nrefs <= SIFT_SCOPE_L1_CAP, "scope refresh: a node of %u refs", nd->nrefs);
		sift_scope_node_refs(old, nd, refs);
		for (uint32 q = 0; q < nd->nrefs && !p->dirty_node[i]; q++)
			p->dirty_node[i] = in_ranges(retired, nretired, refs[q].global_granule_idx);
		any |= p->dirty_node[i];
	}
	if (!any && !takes_new)
	{
		pfree(p->dirty_node);
		return false;
	}
	sift_plan_drops(old, p);
	p->mask = palloc(sizeof(uint32) * Max(p->ndrop, 1));
	for (uint32 i = 0; i < p->ndrop; i++)
		if (!in_ranges(retired, nretired, p->drop[i]))
			p->mask[p->nmask++] = p->drop[i];
	return true;
}

typedef struct GenAt
{
	uint64		gen;
	uint32		at;
} GenAt;

static int
gen_cmp(const void *a, const void *b)
{
	const GenAt *x = a,
			   *y = b;

	return x->gen < y->gen ? -1 : x->gen > y->gen;
}

/* parts (a copy of the part map of old): the parts of the swap are retired (part_gen 0), each found in the part map by its generation, one sort of the map for all of them */
static void
retire_parts(const SiftScopeMeta *old, const SiftScopePartSwap *swap, SiftScopePartMapEntry *parts)
{
	GenAt	   *ix = palloc(sizeof(*ix) * Max(old->hdr.nparts, 1));

	for (uint32 p = 0; p < old->hdr.nparts; p++)
		ix[p] = (GenAt) {parts[p].part_gen, p};
	qsort(ix, old->hdr.nparts, sizeof(*ix), gen_cmp);
	for (uint32 i = 0; i < swap->nold; i++)
	{
		GenAt		key = {swap->old_gens[i], 0},
				   *at = bsearch(&key, ix, old->hdr.nparts, sizeof(*ix), gen_cmp);

		SIFT_INVARIANT(at != NULL, "scope refresh: part %llu is not in the summary", (unsigned long long) swap->old_gens[i]);
		parts[at->at].part_gen = 0;
	}
	pfree(ix);
}

void
sift_scope_refresh_parts(const SiftScopeMeta *old, const SiftScopeBuildSpec *spec, SiftScopePairMap *pm, const SiftScopePartSwap *swap, const SiftScopeGranSource *src, StringInfo out, SiftScopeBuildStats *stats)
{
	SiftRefreshJob job;
	Range	   *retired = palloc(sizeof(*retired) * Max(swap->nold, 1));
	uint32		nretired = 0,
				total = (uint32) old->hdr.total_granules,
				nkeys = 0,
				ntouched,
				npass = 0;
	int64	   *keys,
			   *touched;
	uint32	   *pass;

	memset(&job, 0, sizeof(job));
	job.parts = palloc(sizeof(*job.parts) * (old->hdr.nparts + swap->nadded + 1));
	sift_scope_bytes_read(&old->partmap, 0, sizeof(*job.parts) * old->hdr.nparts, job.parts);
	retire_parts(old, swap, job.parts);
	for (uint32 p = 0; p < old->hdr.nparts; p++)
		if (job.parts[p].part_gen == 0 && sift_scope_part_at(old, p, &(SiftScopePartMapEntry) {0})->part_gen != 0)
			retired[nretired++] = (Range) {job.parts[p].base_granule_idx, job.parts[p].base_granule_idx + job.parts[p].ngranules};
	job.nparts = old->hdr.nparts;
	job.max_part_gen = old->hdr.max_part_gen;
	for (uint32 i = 0; i < swap->nadded; i++)
	{
		job.parts[job.nparts++] = (SiftScopePartMapEntry) {swap->added[i].part_gen, total, swap->added[i].ngranules};
		total += swap->added[i].ngranules;
		job.max_part_gen = Max(job.max_part_gen, swap->added[i].part_gen);
	}
	job.total_granules = total;
	job.all_lo = (uint32) old->hdr.total_granules;
	job.all_hi = total;

	touched = keys_touched(pm, src, job.all_lo, job.all_hi, &ntouched);
	job.plans = palloc0(sizeof(SiftKeyPlan) * Max(old->hdr.nkeys + ntouched, 1));
	keys = palloc(sizeof(int64) * Max(old->hdr.nkeys + ntouched, 1));
	for (uint32 ik = 0, it = 0; ik < old->hdr.nkeys || it < ntouched;)
	{
		const SiftScopeL2Root *peek = ik < old->hdr.nkeys ? sift_scope_root_at(old, ik, &(SiftScopeL2Root) {0}) : NULL;
		const SiftScopeL2Root *r = peek != NULL && (it == ntouched || peek->scope_key <= touched[it]) ? peek : NULL;
		int64		key = r != NULL ? r->scope_key : touched[it];
		bool		takes_new = it < ntouched && touched[it] == key;

		it += takes_new;
		ik += r != NULL;
		if (plan_key(old, r, key, takes_new, retired, nretired, &job.plans[nkeys]))
			keys[nkeys++] = key;
	}
	job.nplans = nkeys;
	job.old = old;
	job.spec = *spec;
	job.pairs = pm;
	job.sub = key_pairs(pm, keys, nkeys, (spec->flags & SIFT_SMETA_MULTISET) != 0);
	npass = pass_list(job.plans, nkeys, &pass);
	pass = repalloc(pass, sizeof(uint32) * (npass + (job.all_hi - job.all_lo) + 1));
	for (uint32 g = job.all_lo; g < job.all_hi; g++)
		pass[npass++] = g;
	job.pass = pass;
	job.npass = npass;
	if (old->ent_route.len != 0)
		route_homes_pass(&job, old->hdr.nparts, pass, npass - (job.all_hi - job.all_lo));
	sift_refresh_run(&job, src, out, stats);
	sift_spm_free(job.sub);
}

/* ---------------------------------------------------------------------------
 * 3. A compaction and pair edits in one pass
 * ------------------------------------------------------------------------- */

/* The plan of a key: the nodes that hold a retired granule go, and with the pair edits of d (NULL: none) those that may hold one of its members or a granule of h; false when nothing is to be done for the key */
static bool
plan_combined_key(const SiftScopeMeta *old, const SiftScopeL2Root *r, int64 key, bool takes_new, const SiftScopeDirty *d, const Hits *h, const Range *retired, uint32 nretired, SiftKeyPlan *p)
{
	bool		any = false;
	uint32	   *kept;
	uint32		nkept = 0;

	p->key = key;
	if (r != NULL)
		p->old_root = *r;
	p->old = r != NULL ? &p->old_root : NULL;
	p->dirty_node = palloc0(sizeof(bool) * Max(r == NULL ? 0 : r->l1_count, 1));
	for (uint32 i = 0; r != NULL && (nretired > 0 || d != NULL) && i < r->l1_count; i++)
	{
		const SiftScopeL1Node *nd = sift_scope_node_at(old, r->l1_first + i, &(SiftScopeL1Node) {0});
		SiftScopeGranRef refs[SIFT_SCOPE_L1_CAP];

		if (nretired > 0 || (d != NULL && h->n > 0))
		{
			SIFT_INVARIANT(nd->nrefs <= SIFT_SCOPE_L1_CAP, "scope refresh: a node of %u refs", nd->nrefs);
			sift_scope_node_refs(old, nd, refs);
			for (uint32 q = 0; q < nd->nrefs && !p->dirty_node[i]; q++)
				p->dirty_node[i] = in_ranges(retired, nretired, refs[q].global_granule_idx) || (d != NULL && in_sorted(h->g, h->n, refs[q].global_granule_idx));
		}
		if (d != NULL && !p->dirty_node[i])
			p->dirty_node[i] = sift_scope_node_hits_any(old, nd, d->members, d->nmembers);
		any |= p->dirty_node[i];
	}
	if (!any && !takes_new && d == NULL)
	{
		pfree(p->dirty_node);
		return false;
	}
	sift_plan_drops(old, p);
	kept = palloc(sizeof(uint32) * Max(p->ndrop, 1));
	for (uint32 i = 0; i < p->ndrop; i++)
		if (!in_ranges(retired, nretired, p->drop[i]))
			kept[nkept++] = p->drop[i];
	p->mask = palloc(sizeof(uint32) * Max(nkept + (h != NULL ? h->n : 0), 1));
	p->nmask = union_sorted(kept, nkept, h != NULL ? h->g : NULL, h != NULL ? h->n : 0, p->mask);
	pfree(kept);
	return true;
}

void
sift_scope_refresh_combined(const SiftScopeMeta *old, const SiftScopeBuildSpec *spec, SiftScopePairMap *pm, const SiftScopePartSwap *swap, const SiftScopeDirty *dirty, uint32 ndirty, const SiftScopeGranSource *src, StringInfo out, SiftScopeBuildStats *stats)
{
	SiftRefreshJob job;
	Range	   *retired = palloc(sizeof(*retired) * Max(swap->nold, 1));
	Hits	   *hits = palloc0(sizeof(*hits) * Max(ndirty, 1));
	uint32		nretired = 0,
				total = (uint32) old->hdr.total_granules,
				nkeys = 0,
				ntouched,
				npass;
	int64	   *keys,
			   *touched;
	uint32	   *pass;

	memset(&job, 0, sizeof(job));
	job.parts = palloc(sizeof(*job.parts) * (old->hdr.nparts + swap->nadded + 1));
	sift_scope_bytes_read(&old->partmap, 0, sizeof(*job.parts) * old->hdr.nparts, job.parts);
	retire_parts(old, swap, job.parts);
	for (uint32 p = 0; p < old->hdr.nparts; p++)
		if (job.parts[p].part_gen == 0 && sift_scope_part_at(old, p, &(SiftScopePartMapEntry) {0})->part_gen != 0)
			retired[nretired++] = (Range) {job.parts[p].base_granule_idx, job.parts[p].base_granule_idx + job.parts[p].ngranules};
	job.nparts = old->hdr.nparts;
	job.max_part_gen = old->hdr.max_part_gen;
	for (uint32 i = 0; i < swap->nadded; i++)
	{
		job.parts[job.nparts++] = (SiftScopePartMapEntry) {swap->added[i].part_gen, total, swap->added[i].ngranules};
		total += swap->added[i].ngranules;
		job.max_part_gen = Max(job.max_part_gen, swap->added[i].part_gen);
	}
	job.total_granules = total;
	job.all_lo = (uint32) old->hdr.total_granules;
	job.all_hi = total;

	granules_hit(job.parts, old->hdr.nparts, dirty, ndirty, src, (spec->flags & SIFT_SMETA_CODED_MEM) != 0, hits);
	touched = keys_touched(pm, src, job.all_lo, job.all_hi, &ntouched);
	job.plans = palloc0(sizeof(SiftKeyPlan) * Max(old->hdr.nkeys + ntouched + ndirty, 1));
	keys = palloc(sizeof(int64) * Max(old->hdr.nkeys + ntouched + ndirty, 1));
	for (uint32 ik = 0, it = 0, id = 0; ik < old->hdr.nkeys || it < ntouched || id < ndirty;)
	{
		const bool	has_old = ik < old->hdr.nkeys,
					has_new = it < ntouched,
					has_dirty = id < ndirty;
		const SiftScopeL2Root *peek = has_old ? sift_scope_root_at(old, ik, &(SiftScopeL2Root) {0}) : NULL;
		int64		key = has_old ? peek->scope_key : has_new ? touched[it] : dirty[id].key;
		const SiftScopeL2Root *r;
		const SiftScopeDirty *d;
		bool		takes_new;

		if (has_new)
			key = Min(key, touched[it]);
		if (has_dirty)
			key = Min(key, dirty[id].key);
		r = has_old && peek->scope_key == key ? peek : NULL;
		ik += r != NULL;
		takes_new = has_new && touched[it] == key;
		it += takes_new;
		d = has_dirty && dirty[id].key == key ? &dirty[id] : NULL;
		if (plan_combined_key(old, r, key, takes_new, d, d != NULL ? &hits[id] : NULL, retired, nretired, &job.plans[nkeys]))
			keys[nkeys++] = key;
		id += d != NULL;
	}
	job.nplans = nkeys;
	job.old = old;
	job.spec = *spec;
	job.pairs = pm;
	job.sub = key_pairs(pm, keys, nkeys, (spec->flags & SIFT_SMETA_MULTISET) != 0);
	npass = pass_list(job.plans, nkeys, &pass);
	pass = repalloc(pass, sizeof(uint32) * (npass + (job.all_hi - job.all_lo) + 1));
	for (uint32 g = job.all_lo; g < job.all_hi; g++)
		pass[npass++] = g;
	job.pass = pass;
	job.npass = npass;
	if (old->ent_route.len != 0 && (swap->nold > 0 || swap->nadded > 0))
		route_homes_pass(&job, old->hdr.nparts, pass, npass - (job.all_hi - job.all_lo));
	sift_refresh_run(&job, src, out, stats);
	sift_spm_free(job.sub);
}

/* ---------------------------------------------------------------------------
 * 4. The keys a set of changed members may touch
 * ------------------------------------------------------------------------- */

typedef struct Noted
{
	SiftScopeMemberKey *v;
	uint32		n;
	uint32		cap;
} Noted;

static void
note(Noted *c, int64 key, int64 member)
{
	if (c->n == c->cap)
		c->v = repalloc(c->v, sizeof(SiftScopeMemberKey) * (c->cap *= 2));
	c->v[c->n++] = (SiftScopeMemberKey) {member, key};
}

static int
noted_order(const void *a, const void *b)
{
	const SiftScopeMemberKey *x = a,
			   *y = b;

	if (x->key != y->key)
		return x->key < y->key ? -1 : 1;
	return x->member < y->member ? -1 : x->member > y->member;
}

uint32
sift_scope_dirty_fast(const SiftScopeMeta *old, SiftScopePairMap *pm, const int64 *members, uint32 nm, SiftScopeDirty **out)
{
	int64	   *sorted = palloc(sizeof(int64) * Max(nm, 1));
	Noted		c = {palloc(sizeof(SiftScopeMemberKey) * 64), 0, 64};
	SiftScopeDirty *dd;
	int64	   *mem;
	uint32		nd = 0;

	memcpy(sorted, members, sizeof(int64) * nm);
	qsort(sorted, nm, sizeof(int64), sift_cmp_i64);
	if (old->member_keys.len > 0)
		for (uint32 i = 0; i < nm; i++)
		{
			int64		local[16];
			int64	   *keys = local;
			uint32		n = sift_ent_route_lookup(&old->member_keys, sorted[i], local, lengthof(local));

			if (n > lengthof(local))
			{
				keys = palloc(n * sizeof(*keys));
				(void) sift_ent_route_lookup(&old->member_keys, sorted[i], keys, n);
			}
			for (uint32 k = 0; k < n; k++)
				note(&c, keys[k], sorted[i]);
			if (keys != local)
				pfree(keys);
		}
	else
	{
		for (uint32 k = 0; k < old->hdr.nkeys; k++)
		{
			const SiftScopeL2Root *root = sift_scope_root_at(old, k, &(SiftScopeL2Root) {0});

			for (uint32 v = 0; v < root->l1_count; v++)
			{
				const SiftScopeL1Node *nd1 = sift_scope_node_at(old, root->l1_first + v, &(SiftScopeL1Node) {0});

				for (uint32 j = lower_bound(sorted, nm, nd1->member_lo); j < nm && sorted[j] <= nd1->member_hi; j++)
					if (sift_scope_node_has_member(old, nd1, sorted[j]))
						note(&c, root->scope_key, sorted[j]);
			}
		}
	}
	for (uint32 i = 0; i < nm; i++)
	{
		uint64		lo,
					hi;

		if (sift_spm_find(pm, sorted[i], &lo, &hi))
			for (uint64 q = lo; q < hi; q++)
				note(&c, pm->scope_keys[pm->key_ordinals[q]], sorted[i]);
	}
	qsort(c.v, c.n, sizeof(SiftScopeMemberKey), noted_order);
	dd = palloc(Max(c.n, 1) * sizeof(SiftScopeDirty));
	mem = palloc(Max(c.n, 1) * sizeof(int64));
	for (uint32 i = 0, u = 0; i < c.n; i++)
	{
		if (i > 0 && noted_order(&c.v[i - 1], &c.v[i]) == 0)
			continue;
		mem[u] = c.v[i].member;
		if (nd == 0 || dd[nd - 1].key != c.v[i].key)
			dd[nd++] = (SiftScopeDirty) {.key = c.v[i].key,.members = &mem[u],.nmembers = 0};
		dd[nd - 1].nmembers++;
		u++;
	}
	pfree(c.v);
	pfree(sorted);
	*out = dd;
	return nd;
}
