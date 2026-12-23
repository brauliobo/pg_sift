/*
 * col/f2/cube/refresh.c - brings a summary up to date without a whole-index rebuild.
 */
/* check-memory: allow-allocs the arrays follow the keys, level-1 nodes and granules of one summary, which the refresh holds by design */
#include "core/host.h"

#include "core/bounds.h"
#include "core/cmp.h"
#include "core/memtrack.h"
#include "core/popcount.h"
#include "col/f2/cube/int.h"
#include "col/f2/cube/kept.h"
#include "col/f2/cube/native_v3.h"
#include "col/f2/cube/mpost.h"
#include "col/f2/cube/pair_ckpt.h"
#include "col/f2/cube/part_contrib.h"
#include "col/f2/cube/probe.h"

static int u32_cmp(const void *a, const void *b) { return sift_cmp_u32(a, b); }
static bool in_sorted(const uint32 *v, uint32 n, uint32 x) { return n > 0 && bsearch(&x, v, n, sizeof(uint32), u32_cmp) != NULL; }

/* The union of two ascending lists, distinct; returns the count */
static uint32
union_sorted(const uint32 *a, uint32 na, const uint32 *b, uint32 nb, uint32 *out)
{
	uint32		i = 0, j = 0, n = 0;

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
	if (pm->probe != NULL)
		return sift_spm_probed_subset(pm, keys, nkeys);
	SiftScopeMemberKey *pairs;
	bool	   *asked = palloc0(Max(pm->nkeys, 1));
	uint64		n = 0, k = 0;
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

static void
hits_add(Hits *hits, uint32 *last, uint32 k, uint32 g)
{
	Hits	   *h = &hits[k];
	if (last[k] == g + 1) return;
	last[k] = g + 1;
	if (h->n == h->cap)
	{
		h->cap = h->cap == 0 ? 16 : h->cap * 2;
		h->g = h->g == NULL ? palloc(sizeof(uint32) * h->cap) : repalloc(h->g, sizeof(uint32) * h->cap);
	}
	h->g[h->n++] = g;
}

/* Adds to the hits of each dirty key (ascending) the granules below `below` where the rows of its held members changed (a part swap reads the granules from below on whole): returned, key k's at [off[k], off[k + 1]) */
static uint32 *
held_granules_hit(const SiftScopeBuildSpec *spec, const SiftScopeDirty *dirty, uint32 ndirty, uint32 below, Hits *hits, uint32 **off_out)
{
	uint32	   *off = NULL;
	uint32	   *g = spec->held != NULL ? sift_scope_held_granules(spec->held, dirty, ndirty, &off) : NULL;

	sift_phase_visit(sift_resource_id(scope_refresh_absorb, held_granules_hit_visits, count));
	for (uint32 k = 0; g != NULL && k < ndirty; k++)
	{
		uint32		end = off[k + 1];
		uint32	   *u;

		while (end > off[k] && g[end - 1] >= below)
			end--;
		u = palloc_array(uint32, hits[k].n + end - off[k] + 1);
		hits[k].n = union_sorted(hits[k].g, hits[k].n, g + off[k], end - off[k], u);
		if (hits[k].g != NULL)
			pfree(hits[k].g);
		hits[k].g = u;
		hits[k].cap = hits[k].n;
	}
	*off_out = off;
	return g;
}

typedef struct MpostHitCtx { const MemberKey *all; uint32 nall; uint64 *pairs; uint32 n, cap; } MpostHitCtx;
static void
mpost_hit_cb(void *arg, int64 member, uint32 gidx)
{
	sift_phase_visit(sift_resource_id(scope_pair_ckpt_v2, mpost_hit_cb_visits, count));
	MpostHitCtx *c = arg;
	for (uint32 j = sift_scope_member_lower(c->all, sizeof(MemberKey), c->nall, member); j < c->nall && c->all[j].member == member; j++)
	{
		if (c->n == c->cap)
			c->pairs = sift_scope_grow_array(c->pairs, &c->cap, sizeof(*c->pairs), "member posting hits");
		c->pairs[c->n++] = ((uint64) gidx << 32) | c->all[j].k;
	}
}
static void
granules_hit(const SiftScopeMeta *old, const SiftScopePartMapEntry *parts, const uint64 *part_ids, uint32 nparts, const SiftScopeDirty *dirty, uint32 ndirty, const SiftScopeGranSource *src, bool coded, Hits *hits)
{
	sift_phase_visit(sift_resource_id(scope_pair_ckpt_v2, granules_hit_visits, count));
	uint32		nall = 0, nmembers = 0, mi = 0;
	MemberKey  *all;
	uint32	   *last = palloc0(sizeof(uint32) * Max(ndirty, 1));
	SiftEntHome *runs = coded && ndirty > 0 ? palloc(sizeof(SiftEntHome) << SIFT_GRANULE_ROW_BITS) : NULL;
	int64	   *members = NULL;
	bool	   *covered = NULL;
	MpostHitCtx ctx = {0};
	uint32	   *order;

	for (uint32 k = 0; k < ndirty; k++) nall += dirty[k].nmembers;
	all = palloc(sizeof(*all) * Max(nall, 1));
	nall = 0;
	for (uint32 k = 0; k < ndirty; k++)
		for (uint32 i = 0; i < dirty[k].nmembers; i++) all[nall++] = (MemberKey) {dirty[k].members[i], k};
	qsort(all, nall, sizeof(*all), member_key_cmp);
	if (nall != 0 && ((runs != NULL && src->member_mask != NULL) || old->member_postings.len > 0))
	{
		members = palloc(nall * sizeof(*members));
		for (uint32 i = 0; i < nall; i++)
			if (nmembers == 0 || members[nmembers - 1] != all[i].member) members[nmembers++] = all[i].member;
	}
	if (nall != 0 && old->member_postings.len > 0 && nparts > 0)
	{
		ctx.all = all; ctx.nall = nall;
		covered = palloc0(nparts * sizeof(*covered));
		if (!sift_mpost_lookup_parts(old, parts, part_ids, nparts, members, nmembers, covered, mpost_hit_cb, &ctx))
			SIFT_DAMAGE_INDEX(NULL, errmsg("corrupt scope object: malformed member postings section"));
		if (ctx.n > 1) qsort(ctx.pairs, ctx.n, sizeof(uint64), sift_cmp_u64);
	}
	order = nall > 0 ? sift_scope_parts_base_order(parts, nparts) : NULL;
	for (uint32 o = 0; nall > 0 && o < nparts; o++)
	{
		const uint32 e = order[o];
		uint32		base = parts[e].base_granule_idx, ng = parts[e].ngranules;
		bool	   *keep = NULL;
		while (mi < ctx.n && (uint32) (ctx.pairs[mi] >> 32) < base)
			{ hits_add(hits, last, (uint32) ctx.pairs[mi], (uint32) (ctx.pairs[mi] >> 32)); mi++; }
		if (parts[e].part_gen == 0 || ng == 0 || (covered != NULL && covered[e])) continue;
		if (runs != NULL && src->member_mask != NULL && members != NULL)
		{
			keep = palloc0(ng * sizeof(*keep));
			src->member_mask(src->arg, members, nmembers, base, ng, keep);
		}
		for (uint32 g = base; g < base + ng; g++)
		{
			SiftScopeGranHead h = {0};
			if (keep != NULL && !keep[g - base]) continue;
			if (runs != NULL)
			{
				uint32 n = src->runs(src->arg, g, runs);
				for (uint32 i = 0; i < n; i++)
					for (uint32 j = sift_scope_member_lower(all, sizeof(MemberKey), nall, runs[i].entity_id); j < nall && all[j].member == runs[i].entity_id; j++)
						hits_add(hits, last, all[j].k, g);
			}
			else
			{
				src->head(src->arg, g, &h);
				if (!h.member.has_min_max) continue;
				for (uint32 j = sift_scope_member_lower(all, sizeof(MemberKey), nall, h.member.min); j < nall && all[j].member <= h.member.max; j++)
					hits_add(hits, last, all[j].k, g);
			}
		}
		if (keep != NULL) pfree(keep);
	}
	while (mi < ctx.n) { hits_add(hits, last, (uint32) ctx.pairs[mi], (uint32) (ctx.pairs[mi] >> 32)); mi++; }
	if (ctx.pairs != NULL) { pfree(ctx.pairs); } if (covered != NULL) { pfree(covered); }
	if (members != NULL) { pfree(members); } if (runs != NULL) { pfree(runs); } if (order != NULL) { pfree(order); } pfree(all); pfree(last);
}

/* The nodes of a dirty key that go: one that may hold a changed member, or a granule that holds one; a key that only lost rows keeps them all */
static void
plan_dirty_key(const SiftScopeMeta *old, const SiftScopeBuildSpec *spec, const SiftScopePairMap *pm,
			   const SiftScopeDirty *d, const SiftScopeGranSource *src, const Hits *hits,
			   const uint32 *held, uint32 nheld, SiftKeyPlan *p, uint64 *sub_granules, SiftRefreshJob *job)
{
	const bool	meas_only = (old->hdr.flags & SIFT_SMETA_L1_MEAS_ONLY) != 0;
	const SiftScopeMeta *key_old = sift_plan_resolve_old(old, d->key, &p->old_root, &p->old_ord, &p->from_overlay);

	p->key = d->key;
	p->old = key_old != NULL ? &p->old_root : NULL;
	if (p->old != NULL)
	{
		p->dirty_node = palloc0(sizeof(bool) * Max(p->old->l1_count, 1));
		if (meas_only)
			p->dirty_refs = palloc0(sizeof(uint64) * Max(p->old->l1_count, 1));
		if (meas_only && sift_scope_take_rows(key_old, spec, pm, d, src, held, nheld, hits->g, hits->n, p, job))
			return;
		if (meas_only && nheld == 0 && sift_scope_patch_membership(key_old, spec, pm, d, src, hits->g, hits->n, p, job))
			return;
		for (uint32 i = 0; i < p->old->l1_count; i++)
		{
			const SiftScopeL1Node *nd = sift_scope_node_at(key_old, p->old->l1_first + i, &(SiftScopeL1Node) {0});
			SiftScopeGranRef refs[SIFT_SCOPE_L1_CAP];
			const bool	hits_node = sift_scope_node_hits_any(key_old, nd, d->members, d->nmembers);

			SIFT_INVARIANT(nd->nrefs <= SIFT_SCOPE_L1_CAP, "scope refresh: a node of %u refs", nd->nrefs);
			if (meas_only)
			{
				uint32		nt = 0;

				if (hits_node || hits->n > 0)
				{
					sift_scope_node_refs(key_old, nd, refs);
					for (uint32 q = 0; q < nd->nrefs; q++)
						if (in_sorted(hits->g, hits->n, refs[q].global_granule_idx))
						{
							p->dirty_refs[i] |= UINT64_C(1) << q;
							nt++;
						}
				}
				if (nt == nd->nrefs)
				{
					p->dirty_node[i] = true;
					p->dirty_refs[i] = 0;
				}
			}
			else
			{
				p->dirty_node[i] = hits_node;
				sift_scope_node_refs(key_old, nd, refs);
				for (uint32 q = 0; q < nd->nrefs && !p->dirty_node[i]; q++)
					p->dirty_node[i] = in_sorted(hits->g, hits->n, refs[q].global_granule_idx);
			}
		}
	}
	sift_plan_drops_ex(key_old != NULL ? key_old : old, spec, pm, d, src, NULL, 0, p, sub_granules, job);
	p->mask = palloc(sizeof(uint32) * Max(p->ndrop + hits->n, 1));
	p->nmask = union_sorted(p->drop, p->ndrop, hits->g, hits->n, p->mask);
}

/* The granules a refresh passes over: every granule of a mask and of [all_lo, all_hi), once (total_granules-bit bitset) */
static uint32
pass_list(const SiftRefreshJob *job, const SiftKeyPlan *plans, uint32 nplans, uint32 **out)
{
	const uint32 total_granules = job->total_granules;
	const uint64 nwords = ((uint64) total_granules + 63) / 64;
	uint64	   *bits = palloc0(sizeof(uint64) * Max(nwords, (uint64) 1));
	uint32		count = 0,
				n = 0;
	uint32	   *all;

	for (uint32 p = 0; p < nplans; p++)
		for (uint32 i = 0; i < plans[p].nmask; i++)
		{
			uint32		g = plans[p].mask[i];

			SIFT_INVARIANT(g < total_granules, "scope refresh: granule %u out of %u", g, total_granules);
			bits[g >> 6] |= UINT64CONST(1) << (g & 63);
		}
	for (uint32 g = job->all_lo; g < job->all_hi; g++)
		bits[g >> 6] |= UINT64CONST(1) << (g & 63);
	for (uint64 w = 0; w < nwords; w++)
		count += sift_pc64(bits[w]);
	all = palloc(sizeof(uint32) * Max(count, 1));
	for (uint64 w = 0; w < nwords; w++)
	{
		uint64		v = bits[w];

		while (v != 0)
		{
			all[n++] = (uint32) (w * 64 + (uint64) __builtin_ctzll(v));
			v &= v - 1;
		}
	}
	pfree(bits);
	*out = all;
	return count;
}

static void
free_hits(Hits *hits, uint32 ndirty)
{
	for (uint32 i = 0; hits != NULL && i < ndirty; i++)
		if (hits[i].g != NULL) pfree(hits[i].g);
	if (hits != NULL) pfree(hits);
}

void
sift_scope_refresh_dirty(const SiftScopeMeta *old, const SiftScopeBuildSpec *spec, SiftScopePairMap *pm, const SiftScopeDirty *dirty, uint32 ndirty, const SiftScopeGranSource *src, StringInfo out, SiftScopeBuildStats *stats)
{
	SiftRefreshJob job;
	Hits	   *hits = palloc0(sizeof(*hits) * Max(ndirty, 1));
	int64	   *keys = palloc(sizeof(int64) * Max(ndirty, 1));
	uint32	   *pass;
	uint32	   *held_off;
	uint32	   *held;

	memset(&job, 0, sizeof(job));
	sift_phase_visit(sift_resource_id(scope_refresh_part_local, refresh_dirty_visits, count));
	job.parts = palloc(sizeof(*job.parts) * Max(old->hdr.nparts, 1));
	if (sift_scope_is_part_aligned(old))
	{
		job.part_ids = palloc0(sizeof(uint64) * Max(old->hdr.nparts, 1));
		job.part_phys_first = palloc0(sizeof(uint32) * Max(old->hdr.nparts, 1));
	}
	sift_v3_copy_parts(old, job.parts, job.part_ids, job.part_phys_first);
	sift_refresh_kept_init(&job, spec);
	granules_hit(old, job.parts, job.part_ids, old->hdr.nparts, dirty, ndirty, src, (spec->flags & SIFT_SMETA_CODED_MEM) != 0, hits);
	held = held_granules_hit(spec, dirty, ndirty, (uint32) old->hdr.total_granules, hits, &held_off);
	job.plans = palloc0(sizeof(SiftKeyPlan) * Max(ndirty, 1));
	for (uint32 k = 0; k < ndirty; k++)
	{
		keys[k] = dirty[k].key;
		plan_dirty_key(old, spec, pm, &dirty[k], src, &hits[k], held != NULL ? held + held_off[k] : NULL,
					   held != NULL ? held_off[k + 1] - held_off[k] : 0, &job.plans[k], &job.sub_granules, &job);
	}
	free_hits(hits, ndirty);
	if (held != NULL) { pfree(held); pfree(held_off); }
	job.nplans = ndirty;
	job.old = old;
	job.spec = *spec;
	job.pairs = pm;
	job.sub = key_pairs(pm, keys, ndirty, (spec->flags & SIFT_SMETA_MULTISET) != 0);
	pfree(keys);
	job.nparts = old->hdr.nparts;
	job.total_granules = (uint32) old->hdr.total_granules;
	job.max_part_gen = old->hdr.max_part_gen;
	job.npass = pass_list(&job, job.plans, ndirty, &pass);
	job.pass = pass;
	sift_refresh_job_changed(&job, dirty, ndirty);
	sift_refresh_run(&job, src, out, stats);
#ifdef SIFT_TESTING
	if (stats != NULL)
	{
		stats->exact_posting_hit_granules += job.exact_posting_hit_granules;
		stats->granules_after_part_expand += job.granules_after_part_expand;
		stats->granules_after_key_expand += job.granules_after_key_expand;
		stats->em_repair_rows += job.em_repair_rows;
	}
#endif
	sift_spm_free(job.sub);
	pfree(pass);
	sift_refresh_free_plans(&job);
	pfree(job.parts);
	if (job.part_ids != NULL) pfree(job.part_ids);
	if (job.part_phys_first != NULL) pfree(job.part_phys_first);
	if (job.changed != NULL) pfree(job.changed);
}


typedef SiftScopeGranRange Range;

static int
gran_range_cmp(const void *a, const void *b)
{
	const Range *x = a, *y = b;

	return x->lo < y->lo ? -1 : x->lo > y->lo;
}

static inline bool
in_ranges(const Range *r, uint32 n, uint32 g)
{
	return sift_gran_in_ranges(r, n, g);
}

static void
mark_member_keys(const SiftScopePairMap *pm, int64 member, bool *hit)
{
	SiftScopeOwners it = sift_spm_owners(pm, member);
	uint32		ord;

	while (sift_spm_next(&it, &ord))
		hit[ord] = true;
}

/* The keys that actually have rows in the granules [lo, hi), ascending: uses exact members (single-member zone, runs, or rows) instead of coarse zone ranges */
static void
refresh_touched_member_cb(const SiftScopePairMap *pm, int64 m, void *arg)
{
	mark_member_keys(pm, m, (bool *) arg);
}

static bool
refresh_touched_fallback_cb(const SiftScopePairMap *pm, bool has_mm, int64 lo_m, int64 hi_m, void *arg)
{
	bool	   *hit = (bool *) arg;

	if (!has_mm)
	{
		memset(hit, true, sizeof(bool) * pm->nkeys);
		return false;
	}
	for (uint32 i = sift_spm_member_lower_bound(pm, lo_m); i < pm->nmembers; i++)
	{
		SiftScopeMemberSpan span = sift_spm_member_at(pm, i);

		if (span.id > hi_m)
			break;
		for (uint64 j = span.first; j < span.end; j++)
			hit[sift_spm_ordinal_at(pm, j)] = true;
	}
	return true;
}

static int64 *
keys_touched(const SiftScopePairMap *pm, const SiftScopeGranSource *src, uint32 lo, uint32 hi, uint32 *n)
{
	if (pm->probe != NULL && pm->probe->lazy_keys)
		return sift_pck2_keys_touched(pm, src, lo, hi, n);
	int64	   *keys = palloc(sizeof(int64) * Max(pm->nkeys, 1));
	bool	   *hit = palloc0(sizeof(bool) * Max(pm->nkeys, 1));
	*n = 0;
	if (pm->nkeys == 0 || lo >= hi)
	{
		pfree(hit);
		return keys;
	}
	sift_pck2_walk_touched(pm, src, lo, hi, refresh_touched_member_cb, refresh_touched_fallback_cb, hit);
	for (uint32 o = 0; o < pm->nkeys; o++)
		if (hit[o])
			keys[(*n)++] = sift_spm_key_of(pm, o);
	qsort(keys, *n, sizeof(int64), sift_cmp_i64);
	pfree(hit);
	return keys;
}

/* Remapping wrapper that compacts live parts into contiguous [0..live_granules) for full rebuild */
typedef struct RemapRun
{
	uint32		new_base;
	uint32		old_base;
	uint32		ng;
} RemapRun;

typedef struct RemapSrc
{
	const SiftScopeGranSource *inner;
	RemapRun   *runs;
	uint32		nruns;
} RemapSrc;

static uint32
remap_gidx(const RemapSrc *rs, uint32 gidx)
{
	uint32		lo = 0,
				hi = rs->nruns;

	while (lo < hi)
	{
		uint32		mid = lo + (hi - lo) / 2;

		if (rs->runs[mid].new_base + rs->runs[mid].ng <= gidx)
			lo = mid + 1;
		else
			hi = mid;
	}
	SIFT_INVARIANT(lo < rs->nruns && gidx >= rs->runs[lo].new_base && gidx < rs->runs[lo].new_base + rs->runs[lo].ng,
				   "scope refresh compact: granule %u out of range", gidx);
	return rs->runs[lo].old_base + (gidx - rs->runs[lo].new_base);
}

static void retire_parts(const SiftScopeMeta *old, const SiftScopePartSwap *swap, SiftScopePartMapEntry *parts);

static void remap_head(void *arg, uint32 g, SiftScopeGranHead *h) { const RemapSrc *rs = arg; rs->inner->head(rs->inner->arg, remap_gidx(rs, g), h); }
static void remap_cube(void *arg, uint32 g, SiftScopeGranCube *c) { const RemapSrc *rs = arg; rs->inner->cube(rs->inner->arg, remap_gidx(rs, g), c); }
static uint32 remap_tail_ring(void *arg, uint32 g, uint32 ring, uint32 max, SiftScopeTail *out) { const RemapSrc *rs = arg; return rs->inner->tail_ring(rs->inner->arg, remap_gidx(rs, g), ring, max, out); }
static void remap_rows(void *arg, uint32 g, SiftScopeRows *r, const SiftScopeDictMap **map) { const RemapSrc *rs = arg; rs->inner->rows(rs->inner->arg, remap_gidx(rs, g), r, map); }
static uint32 remap_runs(void *arg, uint32 g, SiftEntHome *out) { const RemapSrc *rs = arg; return rs->inner->runs(rs->inner->arg, remap_gidx(rs, g), out); }
static bool remap_part_preagg(void *arg, uint32 base_gidx, uint32 ngranules, SiftScopePreaggCellFn emit, void *ctx) { const RemapSrc *rs = arg; return rs->inner->part_preagg(rs->inner->arg, remap_gidx(rs, base_gidx), ngranules, emit, ctx); }

static void
remap_member_mask(void *arg, const int64 *members, uint32 n, uint32 first, uint32 ng, bool *keep)
{
	const RemapSrc *rs = arg;

	for (uint32 pos = 0; pos < ng;)
	{
		uint32		lo = 0, hi = rs->nruns, chunk;

		while (lo < hi)
		{
			uint32		mid = lo + (hi - lo) / 2;

			if (rs->runs[mid].new_base + rs->runs[mid].ng <= first + pos)
				lo = mid + 1;
			else
				hi = mid;
		}
		SIFT_INVARIANT(lo < rs->nruns, "scope refresh compact: member_mask granule out of range");
		chunk = Min(ng - pos, rs->runs[lo].new_base + rs->runs[lo].ng - (first + pos));
		rs->inner->member_mask(rs->inner->arg, members, n, rs->runs[lo].old_base + (first + pos - rs->runs[lo].new_base), chunk, keep + pos);
		pos += chunk;
	}
}

static bool
needs_part_compaction(const SiftScopePartMapEntry *parts, uint32 nparts, uint64 total64)
{
	uint64		live_granules = 0;

	for (uint32 i = 0; i < nparts; i++)
	{
		if (parts[i].part_gen != 0)
			live_granules += parts[i].ngranules;
	}
	if (live_granules > UINT32_MAX)
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
						errmsg("scope summary live granule count %llu exceeds %u limit",
							   (unsigned long long) live_granules, UINT32_MAX),
						errhint("Partition the table or reduce rows per scope summary.")));
	return total64 > UINT32_MAX;
}

static void
compact_full_rebuild(const SiftScopeMeta *old, const SiftScopeBuildSpec *spec, SiftScopePairMap *pm,
					 const SiftScopePartMapEntry *parts, const uint64 *part_ids, const uint32 *part_phys_first,
					 uint32 nparts, const SiftScopeGranSource *src, StringInfo out, SiftScopeBuildStats *stats,
					 const char *reason)
{
	if (spec->defer_rebuild != NULL)
	{
		*spec->defer_rebuild = true;
		if (spec->defer_rebuild_reason != NULL)
			*spec->defer_rebuild_reason = reason;
#ifdef SIFT_TESTING
		if (stats != NULL)
			stats->internal_rebuild_reason = reason;
#endif
		return;
	}
	SiftScopeBuildSpec bs = *spec;
	SiftScopeBuild *b;
	RemapRun   *runs = palloc(sizeof(*runs) * Max(nparts, 1));
	RemapSrc	rs = {.inner = src, .runs = runs, .nruns = 0};
	SiftScopeGranSource rsrc = {
		.arg = &rs, .head = remap_head,
		.cube = src->cube != NULL ? remap_cube : NULL,
		.tail_ring = src->tail_ring != NULL ? remap_tail_ring : NULL,
		.rows = src->rows != NULL ? remap_rows : NULL,
		.runs = src->runs != NULL ? remap_runs : NULL,
		.member_mask = src->member_mask != NULL ? remap_member_mask : NULL,
		.part_preagg = src->part_preagg != NULL ? remap_part_preagg : NULL
	};
	uint32		cur = 0;

	SiftScopePairMap *mat = (pm->probe != NULL && pm->probe->materialize != NULL) ? pm->probe->materialize(pm->probe->arg) : NULL;

	bs.flags |= old->hdr.flags & (SIFT_SMETA_ENTITY_MONTH | SIFT_SMETA_EM_DAY_MASKS | SIFT_SMETA_L1_MEAS_ONLY);
	b = sift_scope_build_begin(&bs, mat != NULL ? mat : pm);
	sift_scope_build_seed_dict(b, old);
	for (uint32 i = 0; i < nparts; i++)
	{
		if (parts[i].part_gen == 0)
			continue;
		runs[rs.nruns++] = (RemapRun) {cur, parts[i].base_granule_idx, parts[i].ngranules};
		sift_scope_build_add_part_owned(b, parts[i].part_gen, parts[i].ngranules, part_ids != NULL ? part_ids[i] : 0);
		if (part_phys_first != NULL)
			sift_scope_build_set_last_phys_first(b, part_phys_first[i]);
		cur += parts[i].ngranules;
	}
	sift_scope_build_pass2(b, &rsrc);
	sift_scope_build_end(b, out, stats);
	if (mat != NULL) sift_spm_free(mat);
	SIFT_SCOPE_INTERNAL_REBUILD(stats, reason);
	pfree(runs);
}

static void
free_part_swap_arrays(SiftRefreshJob *job)
{
	pfree(job->parts);
	if (job->part_ids != NULL) pfree(job->part_ids);
	if (job->part_phys_first != NULL) pfree(job->part_phys_first);
	if (job->dirty_part_ids != NULL) pfree(job->dirty_part_ids);
}

/* Prepare the new part map, compacting ordinal space when the additions would exhaust it. */
static bool
prepare_part_swap(const SiftScopeMeta *old, const SiftScopeBuildSpec *spec, SiftScopePairMap *pm,
				  const SiftScopePartSwap *swap, const SiftScopeGranSource *src, StringInfo out,
				  SiftScopeBuildStats *stats, SiftRefreshJob *job, Range **retired_out, uint32 *nretired_out)
{
	Range	   *retired = palloc(sizeof(*retired) * Max(old->hdr.nparts, 1));
	uint32		nretired = 0;
	uint64		total64 = old->hdr.total_granules;

	memset(job, 0, sizeof(*job));
	sift_phase_visit(sift_resource_id(scope_refresh_part_local, prepare_part_swap_visits, count));
	job->parts = palloc(sizeof(*job->parts) * (old->hdr.nparts + swap->nadded + 1));
	if (sift_scope_is_part_aligned(old))
	{
		job->part_ids = palloc0(sizeof(uint64) * (old->hdr.nparts + swap->nadded + 1));
		job->part_phys_first = palloc0(sizeof(uint32) * (old->hdr.nparts + swap->nadded + 1));
		job->dirty_part_ids = palloc(sizeof(uint64) * Max(old->hdr.nparts + swap->nadded, 1));
	}
	sift_v3_copy_parts(old, job->parts, job->part_ids, job->part_phys_first);
	retire_parts(old, swap, job->parts);
	for (uint32 p = 0; p < old->hdr.nparts; p++)
		if (job->parts[p].part_gen == 0 && sift_scope_part_at(old, p, &(SiftScopePartMapEntry) {0})->part_gen != 0)
		{
			retired[nretired++] = (Range) {job->parts[p].base_granule_idx, job->parts[p].base_granule_idx + job->parts[p].ngranules};
			if (job->part_ids != NULL && job->part_ids[p] != 0)
				job->dirty_part_ids[job->ndirty_part_ids++] = job->part_ids[p];
		}
	if (nretired > 1)
		qsort(retired, nretired, sizeof(*retired), gran_range_cmp);
	job->nparts = old->hdr.nparts;
	job->max_part_gen = old->hdr.max_part_gen;
	for (uint32 i = 0; i < swap->nadded; i++)
	{
		if (job->part_ids != NULL)
		{
			job->part_ids[job->nparts] = swap->added[i].part_id;
			if (swap->added[i].part_id != 0)
				job->dirty_part_ids[job->ndirty_part_ids++] = swap->added[i].part_id;
		}
		if (job->part_phys_first != NULL)
			job->part_phys_first[job->nparts] = swap->added[i].phys_first;
		job->parts[job->nparts++] = (SiftScopePartMapEntry) {swap->added[i].part_gen, (uint32) total64, swap->added[i].ngranules};
		total64 += swap->added[i].ngranules;
		job->max_part_gen = Max(job->max_part_gen, swap->added[i].part_gen);
	}
	if (job->dirty_part_ids != NULL)
		job->ndirty_part_ids = sift_u64_sort_dedup(job->dirty_part_ids, job->ndirty_part_ids);
	if (needs_part_compaction(job->parts, job->nparts, total64))
	{
		compact_full_rebuild(old, spec, pm, job->parts, job->part_ids, job->part_phys_first, job->nparts, src, out, stats, "part_compaction");
		free_part_swap_arrays(job);
		pfree(retired);
		return false;
	}
	job->total_granules = (uint32) total64;
	job->all_lo = (uint32) old->hdr.total_granules;
	job->all_hi = (uint32) total64;
	sift_refresh_kept_init(job, spec);
	*retired_out = retired;
	*nretired_out = nretired;
	return true;
}

static void
finish_part_swap_job(SiftRefreshJob *job, const SiftScopeMeta *old, const SiftScopeBuildSpec *spec,
					 SiftScopePairMap *pm, const SiftScopePartSwap *swap, int64 *keys, uint32 nkeys,
					 const SiftScopeGranSource *src, StringInfo out, SiftScopeBuildStats *stats)
{
	uint32	   *pass, npass;
	uint64		live = 0;
	bool		rebuild;

	job->nplans = nkeys;
	job->old = old;
	job->spec = *spec;
	job->pairs = pm;
	job->sub = key_pairs(pm, keys, nkeys, (spec->flags & SIFT_SMETA_MULTISET) != 0);
	npass = pass_list(job, job->plans, nkeys, &pass);
	job->pass = pass;
	job->npass = npass;
	job->retired_gens = swap->old_gens;
	job->nretired_gens = swap->nold;
	for (uint32 i = 0; i < job->nparts; i++)
		if (job->parts[i].part_gen != 0)
			live += job->parts[i].ngranules;
	{
		const uint64 cost_granules = (job->nchanged == 0 && spec->remapped_compaction) ?
			(uint64) (job->all_hi - job->all_lo) : (uint64) npass;

		rebuild = sift_refresh_all_parts_dirty(job) && spec->rebuild_cost != NULL &&
			spec->rebuild_cost(spec->rebuild_arg, keys, nkeys, cost_granules, live);
	}
	if (rebuild)
		compact_full_rebuild(old, spec, pm, job->parts, job->part_ids, job->part_phys_first, job->nparts, src, out, stats, "rebuild_cost");
	else
	{
		uint64		total_mask = 0;

		for (uint32 p = 0; p < job->nplans; p++)
			total_mask += job->plans[p].nmask;
		if (spec->defer_rebuild != NULL && spec->mem_budget > 0 &&
			total_mask > spec->mem_budget / sizeof(uint32))
		{
			rebuild = true;
			compact_full_rebuild(old, spec, pm, job->parts, job->part_ids, job->part_phys_first, job->nparts, src, out, stats, "refresh_budget");
		}
		else
		{
			sift_refresh_run(job, src, out, stats);
#ifdef SIFT_TESTING
			if (stats != NULL)
			{
				stats->exact_posting_hit_granules += job->exact_posting_hit_granules;
				stats->granules_after_part_expand += job->granules_after_part_expand;
				stats->granules_after_key_expand += job->granules_after_key_expand;
				stats->em_repair_rows += job->em_repair_rows;
			}
#endif
		}
	}
	sift_spm_free(job->sub);
	pfree(pass);
	sift_refresh_free_plans(job);
	free_part_swap_arrays(job);
	if (job->changed != NULL) pfree(job->changed);
	if (!rebuild && spec->dirty_keys_out != NULL)
		*spec->dirty_keys_out = keys, *spec->ndirty_keys_out = nkeys;
	else
		pfree(keys);
}

static void
mark_node_dirty(SiftKeyPlan *p, uint32 i, bool meas_only, uint32 nt, uint32 nrefs, bool *any)
{
	*any = true;
	if (!meas_only || nt == nrefs)
	{
		p->dirty_node[i] = true;
		if (p->dirty_refs != NULL)
			p->dirty_refs[i] = 0;
	}
}

/* The plan of a key: the nodes that hold a retired granule go, and with the pair edits of d (NULL: none) those that may hold one of its members or a granule of h; false when nothing is to be done for the key */
static bool
plan_combined_key(const SiftScopeMeta *old, const SiftScopeBuildSpec *spec, const SiftScopePairMap *pm,
				  const SiftScopeL2Root *r, uint32 r_ord, int64 key, bool takes_new,
				  const SiftScopeDirty *d, const Hits *h, const uint32 *held, uint32 nheld,
				  const SiftScopeGranSource *src,
				  const Range *retired, uint32 nretired, SiftKeyPlan *p, uint64 *sub_granules,
				  SiftRefreshJob *job);

typedef struct GenAt
{
	uint64		gen;
	uint32		at;
} GenAt;

static int
gen_cmp(const void *a, const void *b)
{
	const GenAt *x = a, *y = b;

	return x->gen < y->gen ? -1 : x->gen > y->gen;
}

/* parts (a copy of the part map of old): the parts of the swap are retired (part_gen 0), each found in the part map by its generation, one sort of the map for all of them */
static void
retire_parts(const SiftScopeMeta *old, const SiftScopePartSwap *swap, SiftScopePartMapEntry *parts)
{
	GenAt	   *ix = palloc(sizeof(*ix) * Max(old->hdr.nparts, 1));

	sift_phase_visit(sift_resource_id(scope_native_v3, retire_parts_visits, count));

	for (uint32 p = 0; p < old->hdr.nparts; p++)
		ix[p] = (GenAt) {parts[p].part_gen, p};
	qsort(ix, old->hdr.nparts, sizeof(*ix), gen_cmp);
	for (uint32 i = 0; i < swap->nold; i++)
	{
		GenAt		key = {swap->old_gens[i], 0}, *at = bsearch(&key, ix, old->hdr.nparts, sizeof(*ix), gen_cmp);

		SIFT_INVARIANT(at != NULL, "scope refresh: part %llu is not in the summary", (unsigned long long) swap->old_gens[i]);
		for (GenAt *q = at; q >= ix && q->gen == swap->old_gens[i]; q--)
			parts[q->at].part_gen = 0;
		for (GenAt *q = at + 1; q < ix + old->hdr.nparts && q->gen == swap->old_gens[i]; q++)
			parts[q->at].part_gen = 0;
	}
	pfree(ix);
}

void
sift_scope_refresh_parts(const SiftScopeMeta *old, const SiftScopeBuildSpec *spec, SiftScopePairMap *pm, const SiftScopePartSwap *swap, const SiftScopeGranSource *src, StringInfo out, SiftScopeBuildStats *stats)
{
	SiftRefreshJob job;
	Range	   *retired;
	uint32		nretired, nkeys = 0, ntouched;
	int64	   *keys, *touched;

	if (!prepare_part_swap(old, spec, pm, swap, src, out, stats, &job, &retired, &nretired))
		return;
	touched = keys_touched(pm, src, job.all_lo, job.all_hi, &ntouched);
	if (nretired == 0)
	{
		job.plans = palloc0(sizeof(SiftKeyPlan) * Max(ntouched, 1));
		keys = palloc(sizeof(int64) * Max(ntouched, 1));
		for (uint32 it = 0; it < ntouched; it++)
		{
			SiftScopeL2Root rbuf = {0};
			uint32		r_ord = UINT32_MAX;
			const SiftScopeL2Root *r = sift_scope_l2_find_ord(old, touched[it], &rbuf, &r_ord);

			if (plan_combined_key(old, spec, pm, r, r_ord, touched[it], true, NULL, NULL, NULL, 0, src, retired, 0, &job.plans[nkeys], &job.sub_granules, &job))
				keys[nkeys++] = touched[it];
		}
	}
	else
	{
		job.plans = palloc0(sizeof(SiftKeyPlan) * Max(old->hdr.nkeys + ntouched, 1));
		keys = palloc(sizeof(int64) * Max(old->hdr.nkeys + ntouched, 1));
		for (uint32 ik = 0, it = 0; ik < old->hdr.nkeys || it < ntouched;)
		{
			const SiftScopeL2Root *peek = ik < old->hdr.nkeys ? sift_scope_root_at(old, ik, &(SiftScopeL2Root) {0}) : NULL;
			const uint32 r_ord = ik;
			const SiftScopeL2Root *r = peek != NULL && (it == ntouched || peek->scope_key <= touched[it]) ? peek : NULL;
			int64		key = r != NULL ? r->scope_key : touched[it];
			bool		takes_new = it < ntouched && touched[it] == key;

			it += takes_new;
			ik += r != NULL;
			if (plan_combined_key(old, spec, pm, r, r_ord, key, takes_new, NULL, NULL, NULL, 0, src, retired, nretired, &job.plans[nkeys], &job.sub_granules, &job))
				keys[nkeys++] = key;
		}
	}
	pfree(touched);
	pfree(retired);
	finish_part_swap_job(&job, old, spec, pm, swap, keys, nkeys, src, out, stats);
}


/* The plan of a key: the nodes that hold a retired granule go, and with the pair edits of d (NULL: none) those that may hold one of its members or a granule of h; false when nothing is to be done for the key */
static bool
plan_combined_key(const SiftScopeMeta *old, const SiftScopeBuildSpec *spec, const SiftScopePairMap *pm,
				  const SiftScopeL2Root *r, uint32 r_ord, int64 key, bool takes_new,
				  const SiftScopeDirty *d, const Hits *h, const uint32 *held, uint32 nheld,
				  const SiftScopeGranSource *src,
				  const Range *retired, uint32 nretired, SiftKeyPlan *p, uint64 *sub_granules,
				  SiftRefreshJob *job)
{
	const bool	meas_only = (old->hdr.flags & SIFT_SMETA_L1_MEAS_ONLY) != 0;
	const SiftScopeMeta *key_old = old;
	bool		any = false;
	uint32	   *kept, nkept = 0;

	p->key = key;
	if (r != NULL)
	{
		if (old->delta_overlay != NULL)
		{
			key_old = sift_plan_resolve_old(old, key, &p->old_root, &r_ord, &p->from_overlay);
			r = &p->old_root;
		}
		else
			p->old_root = *r;
	}
	p->old = r != NULL ? &p->old_root : NULL;
	p->old_ord = r != NULL ? r_ord : UINT32_MAX;
	p->dirty_node = palloc0(sizeof(bool) * Max(r == NULL ? 0 : r->l1_count, 1));
	if (meas_only && r != NULL) p->dirty_refs = palloc0(sizeof(uint64) * Max(r->l1_count, 1));
	if (meas_only && r != NULL && d != NULL && nretired == 0 && nheld > 0 &&
		sift_scope_take_rows(key_old, spec, pm, d, src, held, nheld, h != NULL ? h->g : NULL, h != NULL ? h->n : 0, p, job))
		return true;
	for (uint32 i = 0; r != NULL && (nretired > 0 || d != NULL) && i < r->l1_count; i++)
	{
		const SiftScopeL1Node *nd = sift_scope_node_at(key_old, r->l1_first + i, &(SiftScopeL1Node) {0});
		SiftScopeGranRef refs[SIFT_SCOPE_L1_CAP];
		const bool	hits_node = d != NULL && sift_scope_node_hits_any(key_old, nd, d->members, d->nmembers);
		uint32		nt = 0;

		SIFT_INVARIANT(nd->nrefs <= SIFT_SCOPE_L1_CAP, "scope refresh: a node of %u refs", nd->nrefs);
		if (nretired > 0 || (h != NULL && h->n > 0))
		{
			sift_scope_node_refs(key_old, nd, refs);
			for (uint32 q = 0; q < nd->nrefs; q++)
				if (in_ranges(retired, nretired, refs[q].global_granule_idx) ||
					(h != NULL && in_sorted(h->g, h->n, refs[q].global_granule_idx)))
				{
					if (meas_only)
						p->dirty_refs[i] |= UINT64_C(1) << q;
					nt++;
				}
		}
		if (nt > 0 || (!meas_only && hits_node))
			mark_node_dirty(p, i, meas_only, nt, nd->nrefs, &any);
	}
	if (!any && !takes_new && d == NULL)
	{
		if (p->dirty_refs != NULL) pfree(p->dirty_refs);
		pfree(p->dirty_node);
		*p = (SiftKeyPlan) {0};
		return false;
	}
	sift_plan_drops_ex(key_old, spec, pm, d, src, retired, nretired, p, sub_granules, job);
	kept = palloc(sizeof(uint32) * Max(p->ndrop, 1));
	for (uint32 i = 0; i < p->ndrop; i++)
		if (!in_ranges(retired, nretired, p->drop[i]))
			kept[nkept++] = p->drop[i];
	if (h == NULL || h->n == 0)
	{
		p->mask = kept;
		p->nmask = nkept;
		return true;
	}
	p->mask = palloc(sizeof(uint32) * Max(nkept + h->n, 1));
	p->nmask = union_sorted(kept, nkept, h->g, h->n, p->mask);
	pfree(kept);
	return true;
}

void
sift_scope_refresh_combined(const SiftScopeMeta *old, const SiftScopeBuildSpec *spec, SiftScopePairMap *pm, const SiftScopePartSwap *swap, const SiftScopeDirty *dirty, uint32 ndirty, const SiftScopeGranSource *src, StringInfo out, SiftScopeBuildStats *stats)
{
	SiftRefreshJob job;
	Range	   *retired;
	Hits	   *hits;
	uint32	   *held, *held_off;
	uint32		nretired, nkeys = 0, ntouched;
	int64	   *keys, *touched;

	if (!prepare_part_swap(old, spec, pm, swap, src, out, stats, &job, &retired, &nretired))
		return;
	hits = palloc0(sizeof(*hits) * Max(ndirty, 1));
	granules_hit(old, job.parts, job.part_ids, old->hdr.nparts, dirty, ndirty, src, (spec->flags & SIFT_SMETA_CODED_MEM) != 0, hits);
	held = held_granules_hit(spec, dirty, ndirty, job.all_lo, hits, &held_off);
	touched = keys_touched(pm, src, job.all_lo, job.all_hi, &ntouched);
	job.plans = palloc0(sizeof(SiftKeyPlan) * Max(old->hdr.nkeys + ntouched + ndirty, 1));
	keys = palloc(sizeof(int64) * Max(old->hdr.nkeys + ntouched + ndirty, 1));
	for (uint32 ik = 0, it = 0, id = 0; ik < old->hdr.nkeys || it < ntouched || id < ndirty;)
	{
		const bool	has_old = ik < old->hdr.nkeys, has_new = it < ntouched, has_dirty = id < ndirty;
		const SiftScopeL2Root *peek = has_old ? sift_scope_root_at(old, ik, &(SiftScopeL2Root) {0}) : NULL;
		int64		key = has_old ? peek->scope_key : has_new ? touched[it] : dirty[id].key;
		const SiftScopeL2Root *r;
		uint32		r_ord = ik;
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
		if (plan_combined_key(old, spec, pm, r, r_ord, key, takes_new, d, d != NULL ? &hits[id] : NULL,
							  d != NULL && held != NULL ? held + held_off[id] : NULL,
							  d != NULL && held != NULL ? held_off[id + 1] - held_off[id] : 0,
							  src, retired, nretired, &job.plans[nkeys], &job.sub_granules, &job))
			keys[nkeys++] = key;
		id += d != NULL;
	}
	free_hits(hits, ndirty);
	if (held != NULL) { pfree(held); pfree(held_off); }
	pfree(touched);
	pfree(retired);
	sift_refresh_job_changed(&job, dirty, ndirty);
	finish_part_swap_job(&job, old, spec, pm, swap, keys, nkeys, src, out, stats);
}
