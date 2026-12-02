/*
 * col/f2/cube/route.c - SEC_SCOPE_ENT_ROUTE: where the rows of an entity are stored in a scope clustered by primary key.
 *
 * A query for one entity cannot use the key order of the parts: it asks this section, which holds for every entity the key its rows are stored
 * under (nearly always one, the entity's first key), and reads the granules of that key only. An entity whose rows are stored under several keys
 * (some were written before a mapping change moved the entity and have not been compacted yet) lists all of them in the overflow pool, so the
 * answer is never narrower than the rows. The section is sorted by entity with a fence every SIFT_ENT_ROUTE_FENCE entities: a lookup is a search
 * of the fences, then of one block of 256 ids. Portable.
 */
/* check-memory: allow-allocs the arrays follow the entities of one scope, which the build holds by design (16 bytes a run, 12 an entity) */
#include "core/host.h"

#include "core/cmp.h"
#include "col/f2/cube/int.h"
#include "col/f2/cube/wire.h"

typedef struct RouteView
{
	SiftEntRouteHeader h;
	const SiftScopeSection *s;
	uint64		keys;			/* int64[nhome_keys] */
	uint64		fences;			/* int64[nfences] */
	uint64		ids;			/* int64[nentities] */
	uint64		refs;			/* uint32[nentities] */
	uint64		over;			/* uint32[noverflow] */
} RouteView;

static inline uint64
pad8(uint64 n)
{
	return (n + 7) & ~UINT64CONST(7);
}

static int
home_cmp(const void *a, const void *b)
{
	const SiftEntHome *x = a,
			   *y = b;

	if (x->entity_id != y->entity_id)
		return x->entity_id < y->entity_id ? -1 : 1;
	return x->home < y->home ? -1 : x->home > y->home;
}

void
sift_homes_init(SiftHomeSet *s, MemoryContext mcxt)
{
	memset(s, 0, sizeof(*s));
	s->mcxt = mcxt;
	s->runs = MemoryContextAlloc(mcxt, sizeof(SiftEntHome) << SIFT_GRANULE_ROW_BITS);
}

static void
home_note(SiftHomeSet *s, int64 entity, int64 home)
{
	if (s->nhomes > 0 && s->homes[s->nhomes - 1].entity_id == entity && s->homes[s->nhomes - 1].home == home)
		return;
	if (s->nhomes == s->caphomes)
	{
		s->caphomes = s->caphomes == 0 ? 256 : s->caphomes * 2;
		/* check-memory: allow entity homes follow the clustered entities of a scope */
		s->homes = s->homes == NULL ? MemoryContextAllocHuge(s->mcxt, (Size) s->caphomes * sizeof(SiftEntHome)) : repalloc_huge(s->homes, (Size) s->caphomes * sizeof(SiftEntHome));
	}
	s->homes[s->nhomes++] = (SiftEntHome) {entity, home};
}

void
sift_homes_runs(SiftHomeSet *s, const SiftScopeGranSource *src, uint32 gidx, const SiftScopeGranHead *h, MemoryContext caller)
{
	if (h->member.has_min_max && h->member.nnull == 0 && h->member.min == h->member.max && h->has_key_zone && h->key.nnull == 0 && h->key.min == h->key.max)
	{
		s->runs[0] = (SiftEntHome) {h->member.min, h->key.min};
		s->nruns = 1;
	}
	else
	{
		MemoryContext old = MemoryContextSwitchTo(caller);

		SIFT_INVARIANT(src->runs != NULL, "scope build: a clustered scope reads the entity runs of its granules");
		s->nruns = src->runs(src->arg, gidx, s->runs);
		MemoryContextSwitchTo(old);
		SIFT_INVARIANT(s->nruns <= h->nrows, "scope build: %u entity runs in a granule of %u rows", s->nruns, h->nrows);
	}
}

void
sift_homes_keep(SiftHomeSet *s)
{
	for (uint32 i = 0; i < s->nruns; i++)
		home_note(s, s->runs[i].entity_id, s->runs[i].home);
}

void
sift_homes_keep_part(SiftHomeSet *s, uint64 part_gen)
{
	sift_homes_keep(s);
	for (uint32 i = 0; i < s->nruns; i++)
	{
		if (s->npart_recs > 0)
		{
			const SiftEntRoutePartRec *last = &s->part_recs[s->npart_recs - 1];

			if (last->entity_id == s->runs[i].entity_id && last->home == s->runs[i].home && last->part_gen == part_gen)
				continue;
		}
		if (s->npart_recs == s->cap_part_recs)
		{
			s->cap_part_recs = s->cap_part_recs == 0 ? 256 : s->cap_part_recs * 2;
			/* check-memory: allow entity part provenance follows clustered entity homes */
			s->part_recs = s->part_recs == NULL ? MemoryContextAllocHuge(s->mcxt, (Size) s->cap_part_recs * sizeof(SiftEntRoutePartRec)) : repalloc_huge(s->part_recs, (Size) s->cap_part_recs * sizeof(SiftEntRoutePartRec));
		}
		s->part_recs[s->npart_recs++] = (SiftEntRoutePartRec) {s->runs[i].entity_id, s->runs[i].home, part_gen};
	}
}

uint32
sift_homes_fit(const SiftHomeSet *s, SiftScopePairMap *pm, uint32 ord)
{
	uint32		fit = 0;

	for (uint32 i = 0; i < s->nruns; i++)
	{
		uint64		lo,
					hi;
		bool		has = false;

		if (sift_spm_find(pm, s->runs[i].entity_id, &lo, &hi))
		{
			for (uint64 q = lo; q < hi; q++)
			{
				has |= pm->key_ordinals[q] == ord;
				fit |= pm->key_ordinals[q] != ord ? SIFT_HOMES_OTHER : 0;
			}
		}
		if (!has && ord != UINT32_MAX)
			fit |= SIFT_HOMES_LACK;
	}
	return fit;
}

static uint32
key_index(const int64 *keys, uint32 nkeys, int64 key)
{
	const int64 *at = bsearch(&key, keys, nkeys, sizeof(int64), sift_cmp_i64);

	SIFT_INVARIANT(at != NULL, "scope route: a home that is not among the keys");
	return (uint32) (at - keys);
}

static void
route_write_flat(void *arg, const void *bytes, uint64 n)
{
	appendBinaryStringInfo(arg, bytes, (int) n);
}

static void
write_route_body(SiftScopeWrite *out, SiftEntHome *h, uint64 n, uint64 max_part_gen, uint16 hdr_flags)
{
	uint64		u = 0,
				nent = 0,
				words = 0;
	uint32		nkeys = 0,
				overflow = 0;
	int64	   *keys;
	SiftEntRouteHeader hd = {SIFT_ENT_ROUTE_MAGIC, SIFT_ENT_ROUTE_VER, hdr_flags, 0, 0, 0, 0, max_part_gen};

	if (n > 0)
		qsort(h, n, sizeof(*h), home_cmp);
	for (uint64 i = 0; i < n; i++)
		if (i == 0 || home_cmp(&h[i - 1], &h[i]) != 0)
			h[u++] = h[i];
	n = u;
	/* check-memory: allow temporary home key sort buffer follows route homes */
	keys = MemoryContextAllocHuge(CurrentMemoryContext, sizeof(int64) * Max(n, (uint64) 1));
	for (uint64 i = 0; i < n; i++)
		keys[i] = h[i].home;
	if (n > 0)
		qsort(keys, n, sizeof(int64), sift_cmp_i64);
	for (uint64 i = 0; i < n; i++)
		if (nkeys == 0 || keys[nkeys - 1] != keys[i])
			keys[nkeys++] = keys[i];
	for (uint64 i = 0, j; i < n; i = j)
	{
		for (j = i + 1; j < n && h[j].entity_id == h[i].entity_id; j++)
			;
		nent++;
		words += j - i > 1 ? 1 + (j - i) : 0;
	}
	if (nent > UINT32_MAX || nkeys >= SIFT_ENT_ROUTE_MULTI || words >= SIFT_ENT_ROUTE_MULTI)
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
						errmsg("scope entity route exceeds limit (%llu entities, %u keys, %llu overflow words)",
							   (unsigned long long) nent, nkeys, (unsigned long long) words),
						errhint("Use fewer entities or keys, or disable primary-key clustering.")));
	hd.nentities = (uint32) nent;
	hd.noverflow = (uint32) words;
	hd.nhome_keys = nkeys;
	hd.nfences = (hd.nentities + SIFT_ENT_ROUTE_FENCE - 1) / SIFT_ENT_ROUTE_FENCE;
	sift_scope_write(out, &hd, sizeof(hd));
	sift_scope_write(out, keys, (uint64) nkeys * sizeof(int64));
	for (uint64 i = 0, j, e = 0; i < n; i = j, e++)
	{
		for (j = i + 1; j < n && h[j].entity_id == h[i].entity_id; j++)
			;
		if (e % SIFT_ENT_ROUTE_FENCE == 0)
			sift_scope_write(out, &h[i].entity_id, sizeof(int64));
	}
	for (uint64 i = 0, j; i < n; i = j)
	{
		for (j = i + 1; j < n && h[j].entity_id == h[i].entity_id; j++)
			;
		sift_scope_write(out, &h[i].entity_id, sizeof(int64));
	}
	for (uint64 i = 0, j; i < n; i = j)
	{
		uint32		ref;

		for (j = i + 1; j < n && h[j].entity_id == h[i].entity_id; j++)
			;
		if (j - i == 1)
			ref = key_index(keys, nkeys, h[i].home);
		else
		{
			ref = overflow | SIFT_ENT_ROUTE_MULTI;
			overflow += (uint32) (1 + (j - i));
		}
		sift_scope_write(out, &ref, sizeof(ref));
	}
	sift_scope_write_pad(out);
	for (uint64 i = 0, j; i < n; i = j)
	{
		for (j = i + 1; j < n && h[j].entity_id == h[i].entity_id; j++)
			;
		if (j - i > 1)
		{
			uint32		cnt = (uint32) (j - i);

			sift_scope_write(out, &cnt, sizeof(cnt));
			for (uint64 q = i; q < j; q++)
			{
				uint32		k = key_index(keys, nkeys, h[q].home);

				sift_scope_write(out, &k, sizeof(k));
			}
		}
	}
	sift_scope_write_pad(out);
	pfree(keys);
}

void
sift_ent_route_write_stream(SiftScopeWrite *out, SiftEntHome *h, uint64 n, uint64 max_part_gen)
{
	write_route_body(out, h, n, max_part_gen, 0);
}

void
sift_ent_route_write(StringInfo out, SiftEntHome *h, uint64 n, uint64 max_part_gen)
{
	SiftScopeWrite local = {.append = route_write_flat, .arg = out, .len = (uint64) out->len};

	sift_ent_route_write_stream(&local, h, n, max_part_gen);
}

static uint64
route_base_len(const SiftEntRouteHeader *h)
{
	return sizeof(*h) + 8 * ((uint64) h->nhome_keys + h->nfences + h->nentities) + pad8((uint64) 4 * h->nentities) +
		pad8((uint64) 4 * h->noverflow);
}

static bool
view_open(const SiftScopeSection *s, RouteView *v)
{
	uint64		len;

	if (s->len < sizeof(v->h))
		return false;
	sift_scope_bytes_read(s, 0, sizeof(v->h), &v->h);
	if (v->h.magic != SIFT_ENT_ROUTE_MAGIC || v->h.version != SIFT_ENT_ROUTE_VER ||
		(v->h.flags & ~SIFT_ENT_ROUTE_HAS_PARTS) != 0 ||
		v->h.nfences != ((uint64) v->h.nentities + SIFT_ENT_ROUTE_FENCE - 1) / SIFT_ENT_ROUTE_FENCE)
		return false;
	len = route_base_len(&v->h);
	if (v->h.flags & SIFT_ENT_ROUTE_HAS_PARTS)
	{
		SiftEntRoutePartsHdr ph;
		uint64		tail;

		if (len + sizeof(ph) > s->len)
			return false;
		sift_scope_bytes_read(s, len, sizeof(ph), &ph);
		tail = sizeof(ph) + (uint64) ph.nparts * sizeof(uint64) + (uint64) ph.nentries * sizeof(SiftEntRoutePartTriple);
		if (ph.magic != SIFT_ENT_ROUTE_PARTS_MAGIC || len + pad8(tail) != s->len)
			return false;
	}
	else if (len != s->len)
		return false;
	v->s = s;
	v->keys = sizeof(v->h);
	v->fences = v->keys + (uint64) 8 * v->h.nhome_keys;
	v->ids = v->fences + (uint64) 8 * v->h.nfences;
	v->refs = v->ids + (uint64) 8 * v->h.nentities;
	v->over = v->refs + pad8((uint64) 4 * v->h.nentities);
	return true;
}

bool
sift_ent_route_check(const SiftScopeSection *s)
{
	RouteView	v;

	return view_open(s, &v);
}

static inline int64
get_i64(const SiftScopeSection *s, uint64 base, uint32 i)
{
	int64		x;

	sift_scope_bytes_read(s, base + (uint64) i * 8, 8, &x);
	return x;
}

static inline uint32
get_u32(const SiftScopeSection *s, uint64 base, uint32 i)
{
	uint32		x;

	sift_scope_bytes_read(s, base + (uint64) i * 4, 4, &x);
	return x;
}

/* The homes of the entity at index at: how many, and the first max of them */
static uint32
view_homes(const RouteView *v, uint32 at, int64 *homes, uint32 max)
{
	uint32		ref = get_u32(v->s, v->refs, at),
				cnt = 1,
				off = 0;

	if (ref & SIFT_ENT_ROUTE_MULTI)
	{
		off = ref & ~SIFT_ENT_ROUTE_MULTI;
		SIFT_INVARIANT(off < v->h.noverflow, "scope route: a reference outside the overflow pool");
		cnt = get_u32(v->s, v->over, off++);
		SIFT_INVARIANT(cnt > 1 && (uint64) off + cnt <= v->h.noverflow, "scope route: an overflow record that does not fit the pool");
	}
	for (uint32 i = 0; i < cnt && i < max; i++)
	{
		uint32		k = ref & SIFT_ENT_ROUTE_MULTI ? get_u32(v->s, v->over, off + i) : ref;

		SIFT_INVARIANT(k < v->h.nhome_keys, "scope route: a home that is not among the keys");
		homes[i] = get_i64(v->s, v->keys, k);
	}
	return cnt;
}

uint32
sift_ent_route_lookup(const SiftScopeSection *section, int64 entity_id, int64 *homes, uint32 max)
{
	RouteView	v;
	uint32		lo = 0,
				hi,
				f;

	if (!view_open(section, &v) || v.h.nentities == 0)
		return 0;
	hi = v.h.nfences;
	while (lo < hi)
	{
		uint32		mid = lo + (hi - lo) / 2;

		if (get_i64(v.s, v.fences, mid) <= entity_id)
			lo = mid + 1;
		else
			hi = mid;
	}
	if (lo == 0)
		return 0;
	f = lo - 1;
	lo = f * SIFT_ENT_ROUTE_FENCE;
	hi = Min(v.h.nentities, lo + SIFT_ENT_ROUTE_FENCE);
	while (lo < hi)
	{
		uint32		mid = lo + (hi - lo) / 2;
		int64		id = get_i64(v.s, v.ids, mid);

		if (id == entity_id)
			return view_homes(&v, mid, homes, max);
		if (id < entity_id)
			lo = mid + 1;
		else
			hi = mid;
	}
	return 0;
}

SiftEntRouteKind
sift_scope_ent_route(const SiftScopeMeta *m, int64 entity_id, int64 *homes, uint32 max, uint32 *nhomes)
{
	*nhomes = sift_ent_route_lookup(&m->ent_route, entity_id, homes, max);
	return *nhomes == 0 ? SIFT_ROUTE_NONE : *nhomes == 1 ? SIFT_ROUTE_PURE : SIFT_ROUTE_SPILL;
}

uint32
sift_scope_member_keys(const SiftScopeMeta *m, int64 member, int64 *keys, uint32 max)
{
	return sift_ent_route_lookup(&m->member_keys, member, keys, max);
}

static uint32
pair_keys(const SiftScopePairMap *pm, uint32 member)
{
	uint64		start = pm->offsets[member];
	uint64		end = pm->offsets[member + 1];
	uint32		n = 1;

	for (uint64 i = start + 1; i < end; i++)
		n += pm->key_ordinals[i] != pm->key_ordinals[i - 1];
	return n;
}

void
sift_ent_route_write_pairs(SiftScopeWrite *out, const SiftScopePairMap *pm, uint64 gen)
{
	SiftEntRouteHeader h = {.magic = SIFT_ENT_ROUTE_MAGIC, .version = SIFT_ENT_ROUTE_VER, .nentities = pm->nmembers,
		.nhome_keys = pm->nkeys, .max_part_gen = gen};
	uint64		words = 0;
	uint32		overflow = 0;

	h.nfences = (h.nentities + SIFT_ENT_ROUTE_FENCE - 1) / SIFT_ENT_ROUTE_FENCE;
	for (uint32 m = 0; m < pm->nmembers; m++)
	{
		uint32		n = pair_keys(pm, m);

		if (n > 1)
			words += (uint64) n + 1;
	}
	if (h.nhome_keys >= SIFT_ENT_ROUTE_MULTI || words >= SIFT_ENT_ROUTE_MULTI)
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
						errmsg("scope entity route exceeds reference limit (%u keys, %llu overflow words)", h.nhome_keys, (unsigned long long) words),
						errhint("Use fewer keys per member or disable primary-key clustering.")));
	h.noverflow = (uint32) words;
	sift_scope_write(out, &h, sizeof(h));
	sift_scope_write(out, pm->scope_keys, (uint64) pm->nkeys * sizeof(int64));
	for (uint32 m = 0; m < pm->nmembers; m += SIFT_ENT_ROUTE_FENCE)
		sift_scope_write(out, &pm->member_ids[m], sizeof(int64));
	sift_scope_write(out, pm->member_ids, (uint64) pm->nmembers * sizeof(int64));
	for (uint32 m = 0; m < pm->nmembers; m++)
	{
		uint32		n = pair_keys(pm, m);
		uint32		ref = n == 1 ? pm->key_ordinals[pm->offsets[m]] : overflow | SIFT_ENT_ROUTE_MULTI;

		sift_scope_write(out, &ref, sizeof(ref));
		if (n > 1)
			overflow += n + 1;
	}
	sift_scope_write_pad(out);
	for (uint32 m = 0; m < pm->nmembers; m++)
	{
		uint32		n = pair_keys(pm, m);

		if (n > 1)
		{
			uint64		start = pm->offsets[m];

			sift_scope_write(out, &n, sizeof(n));
			for (uint64 i = start; i < pm->offsets[m + 1]; i++)
				if (i == start || pm->key_ordinals[i] != pm->key_ordinals[i - 1])
					sift_scope_write(out, &pm->key_ordinals[i], sizeof(uint32));
		}
	}
	sift_scope_write_pad(out);
}

bool
sift_scope_ent_route_gen(const SiftScopeMeta *m, uint64 *max_part_gen)
{
	RouteView	v;

	if (!view_open(&m->ent_route, &v))
		return false;
	*max_part_gen = v.h.max_part_gen;
	return true;
}

/* Every (entity, home) of a route, appended to *out (grown as needed) */
static void
view_expand(const RouteView *v, SiftEntHome **out, uint64 *n, uint64 *cap)
{
	int64		ids[SIFT_ENT_ROUTE_FENCE];
	uint32		refs[SIFT_ENT_ROUTE_FENCE];
	char	   *keys_owned,
			   *over_owned;
	const char *keys = sift_scope_bytes_view(v->s, v->keys, (uint64) v->h.nhome_keys * sizeof(int64), &keys_owned);
	const char *over = sift_scope_bytes_view(v->s, v->over, (uint64) v->h.noverflow * sizeof(uint32), &over_owned);

	for (uint32 base = 0; base < v->h.nentities;)
	{
		uint32		count = Min(lengthof(ids), v->h.nentities - base);

		sift_scope_bytes_read(v->s, v->ids + (uint64) base * sizeof(*ids), count * sizeof(*ids), ids);
		sift_scope_bytes_read(v->s, v->refs + (uint64) base * sizeof(*refs), count * sizeof(*refs), refs);
		for (uint32 i = 0; i < count; i++)
		{
			uint32		ref = refs[i];
			uint32		cnt = 1, off = 0;

			if (ref & SIFT_ENT_ROUTE_MULTI)
			{
				off = ref & ~SIFT_ENT_ROUTE_MULTI;
				SIFT_INVARIANT(off < v->h.noverflow, "scope route: a reference outside the overflow pool");
				memcpy(&cnt, over + (uint64) off++ * sizeof(cnt), sizeof(cnt));
				SIFT_INVARIANT(cnt > 1 && (uint64) off + cnt <= v->h.noverflow, "scope route: an overflow record that does not fit the pool");
			}
			if (*n + cnt > *cap)
			{
				*cap = Max(*cap * 2, *n + cnt);
				/* check-memory: allow merged route expansion follows the entities of one scope */
				*out = *out == NULL ? MemoryContextAllocHuge(CurrentMemoryContext, (Size) *cap * sizeof(SiftEntHome)) : repalloc_huge(*out, (Size) *cap * sizeof(SiftEntHome));
			}
			for (uint32 q = 0; q < cnt; q++)
			{
				uint32		key = ref;
				int64		home;

				if (ref & SIFT_ENT_ROUTE_MULTI)
					memcpy(&key, over + (uint64) (off + q) * sizeof(key), sizeof(key));
				SIFT_INVARIANT(key < v->h.nhome_keys, "scope route: a home that is not among the keys");
				memcpy(&home, keys + (uint64) key * sizeof(home), sizeof(home));
				(*out)[(*n)++] = (SiftEntHome) {ids[i], home};
			}
		}
		base += count;
	}
	if (keys_owned != NULL)
		pfree(keys_owned);
	if (over_owned != NULL)
		pfree(over_owned);
}

SiftScopePairMap *
sift_scope_member_pairmap(const SiftScopeMeta *m)
{
	SiftEntHome *all = NULL;
	uint64		n = 0,
				cap = 0;
	RouteView	v;
	SiftScopeMemberKey *pairs;
	SiftScopePairMap *pm;

	if (!view_open(&m->member_keys, &v))
		return NULL;
	view_expand(&v, &all, &n, &cap);
	/* check-memory: allow the pairs of one summary, which its member keys section holds */
	pairs = MemoryContextAllocHuge(CurrentMemoryContext, (Size) Max(n, 1) * sizeof(SiftScopeMemberKey));
	for (uint64 i = 0; i < n; i++)
		pairs[i] = (SiftScopeMemberKey) {all[i].entity_id, all[i].home};
	if (all != NULL)
		pfree(all);
	pm = sift_spm_build(pairs, n, false);
	pfree(pairs);
	return pm;
}

void
sift_ent_route_merge_stream(SiftScopeWrite *out, const SiftScopeSection *a, const SiftScopeSection *b, uint64 max_part_gen)
{
	SiftEntHome *all = NULL;
	uint64		n = 0,
				cap = 0;
	RouteView	v;

	if (view_open(a, &v))
		view_expand(&v, &all, &n, &cap);
	if (view_open(b, &v))
		view_expand(&v, &all, &n, &cap);
	sift_ent_route_write_stream(out, all, n, max_part_gen);
	if (all != NULL)
		pfree(all);
}

void
sift_ent_route_merge(const SiftScopeSection *a, const SiftScopeSection *b, uint64 max_part_gen, StringInfo out)
{
	SiftScopeWrite local = {.append = route_write_flat, .arg = out, .len = (uint64) out->len};

	sift_ent_route_merge_stream(&local, a, b, max_part_gen);
}

static int
part_rec_cmp(const void *a, const void *b)
{
	const SiftEntRoutePartRec *x = a,
			   *y = b;

	if (x->entity_id != y->entity_id)
		return x->entity_id < y->entity_id ? -1 : 1;
	if (x->home != y->home)
		return x->home < y->home ? -1 : 1;
	return (x->part_gen > y->part_gen) - (x->part_gen < y->part_gen);
}

static uint32
u64_index(const uint64 *v, uint32 n, uint64 x)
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
	SIFT_INVARIANT(lo < n && v[lo] == x, "scope route: part_gen missing from table");
	return lo;
}

static uint32
i64_index(const int64 *v, uint32 n, int64 x)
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
	SIFT_INVARIANT(lo < n && v[lo] == x, "scope route: home key missing from table");
	return lo;
}

void
sift_ent_route_write_parts(SiftScopeWrite *out, SiftEntRoutePartRec *recs, uint64 n, uint64 max_part_gen)
{
	SiftEntHome *homes;
	uint64		u = 0,
				nh = 0;
	uint64	   *pgens;
	uint32		np = 0;
	SiftEntRoutePartsHdr ph = {.magic = SIFT_ENT_ROUTE_PARTS_MAGIC};
	int64	   *keys,
			   *eids;
	uint32		nk = 0,
				ne = 0,
				e_idx = 0;

	if (n == 0)
	{
		SiftEntRouteHeader hd = {SIFT_ENT_ROUTE_MAGIC, SIFT_ENT_ROUTE_VER, SIFT_ENT_ROUTE_HAS_PARTS, 0, 0, 0, 0, max_part_gen};

		sift_scope_write(out, &hd, sizeof(hd));
		sift_scope_write(out, &ph, sizeof(ph));
		sift_scope_write_pad(out);
		return;
	}
	qsort(recs, n, sizeof(*recs), part_rec_cmp);
	for (uint64 i = 0; i < n; i++)
		if (i == 0 || part_rec_cmp(&recs[i - 1], &recs[i]) != 0)
			recs[u++] = recs[i];
	n = u;
	homes = MemoryContextAllocHuge(CurrentMemoryContext, (Size) n * sizeof(*homes));	/* check-memory: allow bounded by route part provenance */
	pgens = MemoryContextAllocHuge(CurrentMemoryContext, (Size) n * sizeof(uint64));	/* check-memory: allow bounded by route part provenance */
	keys = MemoryContextAllocHuge(CurrentMemoryContext, (Size) n * sizeof(int64));	/* check-memory: allow bounded by route part provenance */
	eids = MemoryContextAllocHuge(CurrentMemoryContext, (Size) n * sizeof(int64));	/* check-memory: allow bounded by route part provenance */
	for (uint64 i = 0; i < n; i++)
	{
		if (nh == 0 || homes[nh - 1].entity_id != recs[i].entity_id || homes[nh - 1].home != recs[i].home)
			homes[nh++] = (SiftEntHome) {recs[i].entity_id, recs[i].home};
		pgens[i] = recs[i].part_gen;
		keys[i] = recs[i].home;
		if (ne == 0 || eids[ne - 1] != recs[i].entity_id)
			eids[ne++] = recs[i].entity_id;
	}
	qsort(pgens, n, sizeof(uint64), sift_cmp_u64);
	for (uint64 i = 0; i < n; i++)
		if (np == 0 || pgens[np - 1] != pgens[i])
			pgens[np++] = pgens[i];
	qsort(keys, n, sizeof(int64), sift_cmp_i64);
	for (uint64 i = 0; i < n; i++)
		if (nk == 0 || keys[nk - 1] != keys[i])
			keys[nk++] = keys[i];

	write_route_body(out, homes, nh, max_part_gen, SIFT_ENT_ROUTE_HAS_PARTS);
	ph.nparts = np;
	ph.nentries = (uint32) n;
	sift_scope_write(out, &ph, sizeof(ph));
	sift_scope_write(out, pgens, (uint64) np * sizeof(uint64));
	for (uint64 i = 0; i < n; i++)
	{
		while (e_idx + 1 < ne && eids[e_idx] < recs[i].entity_id)
			e_idx++;
		SiftEntRoutePartTriple tr = {
			.entity_idx = e_idx,
			.home_idx = i64_index(keys, nk, recs[i].home),
			.part_idx = u64_index(pgens, np, recs[i].part_gen)
		};

		sift_scope_write(out, &tr, sizeof(tr));
	}
	sift_scope_write_pad(out);
	pfree(homes);
	pfree(pgens);
	pfree(keys);
	pfree(eids);
}

static bool
gen_in_sorted(const uint64 *sorted, uint32 n, uint64 g)
{
	return n > 0 && bsearch(&g, sorted, n, sizeof(uint64), sift_cmp_u64) != NULL;
}

static uint32
extract_part_recs(const SiftScopeSection *sec, const uint64 *retired_gens, uint32 nretired, uint64 fallback_gen,
				  SiftEntRoutePartRec **out, uint64 *n, uint64 *cap)
{
	RouteView	v;
	uint64	   *ret_sorted = NULL;

	if (sec == NULL || sec->len == 0 || !view_open(sec, &v))
		return 0;
	if (nretired > 0)
	{
		ret_sorted = memcpy(palloc(nretired * sizeof(uint64)), retired_gens, nretired * sizeof(uint64));
		qsort(ret_sorted, nretired, sizeof(uint64), sift_cmp_u64);
	}
	if (v.h.flags & SIFT_ENT_ROUTE_HAS_PARTS)
	{
		uint64		tail_off = route_base_len(&v.h);
		SiftEntRoutePartsHdr ph;
		uint64	   *pgens;
		bool	   *is_ret;
		int64	   *keys,
				   *eids;
		SiftEntRoutePartTriple *tr;
		uint32		added = 0;

		sift_scope_bytes_read(sec, tail_off, sizeof(ph), &ph);
		pgens = palloc(Max(ph.nparts, 1) * sizeof(uint64));
		is_ret = palloc0(Max(ph.nparts, 1));
		keys = palloc(Max(v.h.nhome_keys, 1) * sizeof(int64));
		eids = MemoryContextAllocHuge(CurrentMemoryContext, Max(v.h.nentities, 1) * sizeof(int64));	/* check-memory: allow bounded by old route section */
		tr = MemoryContextAllocHuge(CurrentMemoryContext, Max(ph.nentries, 1) * sizeof(SiftEntRoutePartTriple));	/* check-memory: allow bounded by old route section */

		if (ph.nparts > 0)
			sift_scope_bytes_read(sec, tail_off + sizeof(ph), (uint64) ph.nparts * sizeof(uint64), pgens);
		for (uint32 i = 0; i < ph.nparts; i++)
			is_ret[i] = gen_in_sorted(ret_sorted, nretired, pgens[i]);
		if (v.h.nhome_keys > 0)
			sift_scope_bytes_read(sec, v.keys, (uint64) v.h.nhome_keys * sizeof(int64), keys);
		if (v.h.nentities > 0)
			sift_scope_bytes_read(sec, v.ids, (uint64) v.h.nentities * sizeof(int64), eids);
		if (ph.nentries > 0)
			sift_scope_bytes_read(sec, tail_off + sizeof(ph) + (uint64) ph.nparts * sizeof(uint64),
								  (uint64) ph.nentries * sizeof(SiftEntRoutePartTriple), tr);

		if (*n + ph.nentries > *cap)
		{
			*cap = Max(*cap * 2, *n + ph.nentries);
			*out = *out == NULL ? MemoryContextAllocHuge(CurrentMemoryContext, (Size) *cap * sizeof(**out)) :	/* check-memory: allow bounded by route delta merge */
				repalloc_huge(*out, (Size) *cap * sizeof(**out));	/* check-memory: allow bounded by route delta merge */
		}
		for (uint32 i = 0; i < ph.nentries; i++)
			if (!is_ret[tr[i].part_idx])
			{
				(*out)[(*n)++] = (SiftEntRoutePartRec) {
					.entity_id = eids[tr[i].entity_idx],
					.home = keys[tr[i].home_idx],
					.part_gen = pgens[tr[i].part_idx]
				};
				added++;
			}
		pfree(pgens);
		pfree(is_ret);
		pfree(keys);
		pfree(eids);
		pfree(tr);
		if (ret_sorted != NULL)
			pfree(ret_sorted);
		return added;
	}
	else
	{
		SiftEntHome *eh = NULL;
		uint64		neh = 0,
					eh_cap = 0;

		view_expand(&v, &eh, &neh, &eh_cap);
		if (*n + neh > *cap)
		{
			*cap = Max(*cap * 2, *n + neh);
			*out = *out == NULL ? MemoryContextAllocHuge(CurrentMemoryContext, (Size) *cap * sizeof(**out)) :	/* check-memory: allow bounded by route delta merge */
				repalloc_huge(*out, (Size) *cap * sizeof(**out));	/* check-memory: allow bounded by route delta merge */
		}
		for (uint64 i = 0; i < neh; i++)
			(*out)[(*n)++] = (SiftEntRoutePartRec) {eh[i].entity_id, eh[i].home, fallback_gen};
		if (eh != NULL)
			pfree(eh);
		if (ret_sorted != NULL)
			pfree(ret_sorted);
		return (uint32) neh;
	}
}

void
sift_ent_route_delta_merge(SiftScopeWrite *out, const SiftScopeSection *old_sec,
						   const SiftScopeSection *new_sec,
						   const uint64 *retired_gens, uint32 nretired,
						   uint64 max_part_gen)
{
	SiftEntRoutePartRec *all = NULL;
	uint64		n = 0,
				cap = 0;

	extract_part_recs(old_sec, retired_gens, nretired, max_part_gen, &all, &n, &cap);
	extract_part_recs(new_sec, NULL, 0, max_part_gen, &all, &n, &cap);
	sift_ent_route_write_parts(out, all, n, max_part_gen);
	if (all != NULL)
		pfree(all);
}

void
sift_ent_route_union(SiftScopeWrite *out, const SiftScopeSection *secs, uint32 nsecs, uint64 max_part_gen)
{
	SiftEntRoutePartRec *all = NULL;
	uint64		n = 0,
				cap = 0;

	for (uint32 i = 0; i < nsecs; i++)
		extract_part_recs(&secs[i], NULL, 0, max_part_gen, &all, &n, &cap);
	sift_ent_route_write_parts(out, all, n, max_part_gen);
	if (all != NULL)
		pfree(all);
}
