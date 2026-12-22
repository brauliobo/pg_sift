/*
 * col/f2/scope/pairs.c - the pair map of a scope kept by the backend for the statements that follow. A summary read for rows it does not hold needs the pairs to tell which keys a row
 * counts for; while the journals of every key say the pairs are those the object was built from, the map of one object is the map of every statement that reads it, so it is read from the
 * pair relation once, until the object is replaced or the budget of the backend caches asks for the memory. The journal identifies members whose pairs may differ from this base.
 * A read patches those members and uses the summary's nodes to establish any old membership the base cannot tell.
 */
/* check-memory: allow-allocs the arrays follow the pairs of the scope relation, which the build holds in memory by design */
#include "postgres.h"

#include "access/genam.h"
#include "access/relation.h"
#include "access/skey.h"
#include "access/stratnum.h"
#include "access/table.h"
#include "access/tableam.h"
#include "miscadmin.h"
#include "utils/fmgroids.h"
#include "catalog/pg_type.h"
#include "utils/memutils.h"

#include "col/ixscan.h"
#include "col/scope/scope.h"

#include "col/f2/cube/pair_ckpt.h"
#include "col/f2/cube/probe.h"
#include "col/f2/scope/int.h"
#include "col/f2/scope/mem.h"
#include "col/f2/scope/spool.h"
#include "core/cache_slot.h"
#include "core/cachebudget.h"
#include "core/cmp.h"

typedef struct PairsCache
{
	SiftCacheSlot slot;
	Oid			index;
	RelFileNumber relnumber;
	uint64		gen;
	SiftScopePairMap *pm;
	int64	   *keys;
	uint32		nkeys;
	int64	   *unknown;
	uint32		nunknown;
} PairsCache;

static PairsCache cache[16];
static SiftPinCache pairs_pool = SIFT_PIN_CACHE(cache, NULL);
static bool registered;
static SiftCacheCounts cache_counts;
static const SiftCacheKind cache_kind = SIFT_PIN_CACHE_KIND("scope_pairs", &pairs_pool, &cache_counts);

static SiftScopePairMap *
copy_map(const SiftScopePairMap *pm, MemoryContext cx)
{
	SiftScopePairMap *c = MemoryContextAllocZero(cx, sizeof(*c));

	c->nmembers = pm->nmembers;
	c->npairs = pm->npairs;
	c->nkeys = pm->nkeys;
	c->from_btree = pm->from_btree;
	/* MEM[MEM-SCOPE-01]: cached member_ids nmembers * 8 B (was npairs * 8 B: 20x at 20 keys/member) */
	/* check-memory: allow bytes admitted by sift_cache_room above; huge allocation supports 134M+ members / 268M+ pairs */
	c->member_ids = MemoryContextAllocHuge(cx, sizeof(int64) * Max(pm->nmembers, 1));
	/* check-memory: allow bytes admitted by sift_cache_room above */
	c->offsets = MemoryContextAllocHuge(cx, sizeof(uint64) * ((Size) pm->nmembers + 1));
	/* check-memory: allow bytes admitted by sift_cache_room above */
	c->key_ordinals = MemoryContextAllocHuge(cx, sizeof(uint32) * Max((Size) pm->npairs, 1));
	/* check-memory: allow bytes admitted by sift_cache_room above */
	c->scope_keys = MemoryContextAllocHuge(cx, sizeof(int64) * Max(pm->nkeys, 1));
	memcpy(c->member_ids, pm->member_ids, sizeof(int64) * pm->nmembers);
	memcpy(c->offsets, pm->offsets, sizeof(uint64) * ((Size) pm->nmembers + 1));
	memcpy(c->key_ordinals, pm->key_ordinals, sizeof(uint32) * (Size) pm->npairs);
	memcpy(c->scope_keys, pm->scope_keys, sizeof(int64) * pm->nkeys);
	return c;
}

static Size
map_bytes(const SiftScopePairMap *pm)
{
	return sizeof(*pm) + sizeof(int64) * (Max((Size) pm->nmembers, 1) + Max((Size) pm->nkeys, 1)) +
		sizeof(uint64) * ((Size) pm->nmembers + 1) + sizeof(uint32) * Max((Size) pm->npairs, 1);
}

static SiftScopePairMap *
cache_pin(PairsCache *slot, MemoryContext reader)
{
	(void) sift_pin_cache_pin(&pairs_pool, &slot->slot, reader);
	(void) sift_cache_commit();
	return slot->pm;
}

static PairsCache *
cache_match(const SiftF2ScopeParts *p)
{
	for (int i = 0; i < lengthof(cache); i++)
	{
		PairsCache *slot = &cache[i];

		if (sift_cache_slot_live(&slot->slot) && slot->index == RelationGetRelid(p->sc->owner != NULL ? p->sc->owner : p->rel) && slot->relnumber == p->sc->summary.relNumber && slot->gen == p->membership_epoch &&
			(slot->nkeys == 0 || (slot->nkeys == p->nfkeys && memcmp(slot->keys, p->fkeys, p->nfkeys * sizeof(int64)) == 0)) &&
			(p->nfkeys > 0 || slot->nunknown == 0))
			return slot;
	}
	return NULL;
}

static void
patch_members(SiftF2ScopeParts *p, const PairsCache *slot)
{
	p->pair_changed = p->changed;
	p->npair_changed = p->nchanged;
	if (slot->nunknown > 0)
	{
		int64	   *members = palloc((p->nchanged + slot->nunknown) * sizeof(int64));

		memcpy(members, slot->unknown, slot->nunknown * sizeof(int64));
		if (p->nchanged > 0)
			memcpy(members + slot->nunknown, p->changed, p->nchanged * sizeof(int64));
		p->pair_changed = members;
		p->npair_changed = sift_conn_keys_sort_unique(members, p->nchanged + slot->nunknown);
	}
}

static bool key_asked(const int64 *keys, uint32 nkeys, int64 key);
static SiftScopePairMap *patch_with(const SiftScopePairMap *object, const int64 *changed, uint32 nchanged, SiftScopeMemberKey *now, uint32 n);
static void now_add(SiftScopeMemberKey **now, uint32 *n, uint32 *cap, int64 member, int64 key);

static SiftScopePairMap *
object_pairs_from_meta(SiftF2ScopeParts *p, const SiftScopePairMap *live, bool probed, const int64 *changed, uint32 nchanged, bool *exact)
{
	SiftScopeMemberKey *old_pairs = NULL;
	uint32		n = 0,
				cap = 0;
	int64		stack_keys[64];
	int64	   *kbuf = stack_keys;
	uint32		kcap = lengthof(stack_keys);
	SiftScopeMemberKey *flat;
	uint64		total = 0;
	SiftScopePairMap *out;

	const bool	multiset = sift_scope_pairs_multiset(p->sc->owner != NULL ? p->sc->owner : p->rel, p->sc->spec);

	*exact = false;
	if (nchanged == 0)
	{
		*exact = true;
		return (SiftScopePairMap *) live;
	}
	if (live == NULL || live->base != NULL || live->probe != NULL ||
		p->meta == NULL || (p->meta->pair_ckpt_v2.len == 0 && p->meta->member_keys.len == 0) || (multiset && !sift_scope_member_keys_exact(p->meta)))
		return (SiftScopePairMap *) live;
	for (uint32 i = 0; i < nchanged; i++)
	{
		int64		member = changed[i];
		uint32		nk = sift_scope_member_keys(p->meta, member, kbuf, kcap);

		if (nk > kcap)
		{
			if (kbuf != stack_keys)
				pfree(kbuf);
			kcap = nk;
			kbuf = palloc(kcap * sizeof(int64));
			nk = sift_scope_member_keys(p->meta, member, kbuf, kcap);
		}
		for (uint32 j = 0; j < nk; j++)
			if (!probed || key_asked(p->fkeys, p->nfkeys, kbuf[j]))
				now_add(&old_pairs, &n, &cap, member, kbuf[j]);
	}
	if (kbuf != stack_keys)
		pfree(kbuf);
	/* check-memory: allow flat object pair map follows the live pair map size */
	flat = MemoryContextAllocHuge(CurrentMemoryContext, sizeof(*flat) * Max(live->npairs + (uint64) n, (uint64) 1));
	for (uint32 i = 0; i < live->nmembers; i++)
	{
		const int64 member = live->member_ids[i];

		if (bsearch(&member, changed, nchanged, sizeof(int64), sift_cmp_i64) != NULL)
			continue;
		for (uint64 q = live->offsets[i]; q < live->offsets[i + 1]; q++)
			flat[total++] = (SiftScopeMemberKey) {member, live->scope_keys[live->key_ordinals[q]]};
	}
	for (uint32 i = 0; i < n; i++)
		flat[total++] = old_pairs[i];
	if (old_pairs != NULL)
		pfree(old_pairs);
	out = sift_spm_build(flat, total, multiset);
	pfree(flat);
	*exact = true;
	return out;
}

/* The pairs of the map with one of the keys; returns NULL when a paged map's subset exceeds one run */
static SiftScopePairMap *
keys_only(const SiftScopePairMap *pm, const int64 *keys, uint32 nkeys, bool multiset)
{
	const uint64 cap = pm->probe != NULL ? SIFT_PAIR_RUN_ROWS : pm->npairs;
	SiftScopeMemberKey *flat = sift_f2s_pairs_array(cap, sizeof(*flat));
	SiftScopePairMap *out;
	uint64		n = 0;

	for (uint32 i = 0; i < pm->nmembers; i++)
	{
		SiftScopeMemberSpan span = sift_spm_member_at(pm, i);

		CHECK_FOR_INTERRUPTS();
		for (uint64 q = span.first; q < span.end; q++)
		{
			const int64 key = sift_spm_key_of(pm, sift_spm_ordinal_at(pm, q));

			if (key_asked(keys, nkeys, key))
			{
				if (pm->probe != NULL && n == cap)
				{
					pfree(flat);
					return NULL;
				}
				flat[n++] = (SiftScopeMemberKey) {span.id, key};
			}
		}
	}
	out = sift_spm_build(flat, n, multiset);
	pfree(flat);
	return out;
}

/*
 * Keeps the object map of the read for the statements that follow: the probed pairs of the keys of the read, or every pair while the edits of every key can be told; past that, the pairs of
 * the keys of the read, as a probe would have kept them
 */
static void
cache_keep(SiftF2ScopeParts *p, const SiftScopePairMap *live, const SiftScopePairMap *obj, bool probed, bool exact_obj)
{
	int64	   *all_changed;
	const int64 *unknown = exact_obj ? NULL : p->changed;
	uint32		nunknown = exact_obj ? 0 : p->nchanged;
	uint32		nkeys = probed ? p->nfkeys : 0;
	const SiftScopePairMap *store_pm = probed ? obj : live;
	const SiftScopePairMap *pm = store_pm;
	SiftScopePairMap *rebuilt = NULL;
	SiftScopePairMap *kept;
	int64	   *keys,
			   *kept_unknown;
	MemoryContext cx;
	PairsCache *slot;

	if ((live->probe != NULL && (probed || p->nfkeys == 0)) ||
		sift_f2s_mem_transient(p->sc->mem) || (p->km != NULL && sift_keymap_transient_n(p->km) > 0))
		return;
	if (!probed && live->probe == NULL && sift_f2s_all_pair_edits(p, &all_changed, &nunknown))
	{
		unknown = all_changed;
		if (nunknown > 0)
		{
			bool		rebuilt_exact = false;

			rebuilt = object_pairs_from_meta(p, pm, false, all_changed, nunknown, &rebuilt_exact);
			if (rebuilt_exact)
			{
				store_pm = rebuilt;
				unknown = NULL;
				nunknown = 0;
			}
		}
	}
	else if (!probed)
	{
		if (p->nfkeys == 0)
			return;
		store_pm = rebuilt = keys_only(obj, p->fkeys, p->nfkeys, sift_scope_pairs_multiset(p->sc->owner != NULL ? p->sc->owner : p->rel, p->sc->spec));
		if (rebuilt == NULL)
			return;
		nkeys = p->nfkeys;
		unknown = exact_obj ? NULL : p->changed;
		nunknown = exact_obj ? 0 : p->nchanged;
	}
	if (nunknown > 0 && sift_scope_pairs_multiset(p->sc->owner != NULL ? p->sc->owner : p->rel, p->sc->spec))
	{
		if (rebuilt != NULL && rebuilt != pm)
			sift_spm_free(rebuilt);
		return;
	}
	/* MEM[MEM-SCOPE-02]: cached pair map charged to the cache budget (room, then commit) */
	if (!sift_cache_room(map_bytes(store_pm) + (nkeys + nunknown) * sizeof(int64)))
	{
		if (rebuilt != NULL && rebuilt != pm)
			sift_spm_free(rebuilt);
		return;
	}
	cx = sift_cache_create_context_in(CurrentMemoryContext, "sift cache scope pairs");
	kept = copy_map(store_pm, cx);
	keys = nkeys > 0 ? memcpy(MemoryContextAlloc(cx, nkeys * sizeof(int64)), p->fkeys, nkeys * sizeof(int64)) : NULL;
	kept_unknown = nunknown > 0 ? memcpy(MemoryContextAlloc(cx, nunknown * sizeof(int64)), unknown, nunknown * sizeof(int64)) : NULL;
	if (rebuilt != NULL && rebuilt != pm)
		sift_spm_free(rebuilt);
	if ((slot = (PairsCache *) sift_pin_cache_claim(&pairs_pool)) == NULL)
	{
		MemoryContextDelete(cx);
		return;
	}
	sift_cache_adopt(cx);
	sift_pin_cache_fill(&pairs_pool, &slot->slot, cx);
	*slot = (PairsCache) {.slot = slot->slot,.index = RelationGetRelid(p->sc->owner != NULL ? p->sc->owner : p->rel),.relnumber = p->sc->summary.relNumber,.gen = p->membership_epoch,
		.pm = kept,.keys = keys,.nkeys = nkeys,.unknown = kept_unknown,.nunknown = nunknown};
	if (!sift_cache_commit())
		sift_pin_cache_drop(&pairs_pool, &slot->slot);
}

static int
index_position(const Relation ix, AttrNumber att)
{
	int			i = 0;

	while (i < ix->rd_index->indnkeyatts && ix->rd_index->indkey.values[i] != att)
		i++;
	SIFT_INVARIANT(i < ix->rd_index->indnkeyatts, "sift: the pairs of the scope are read through a btree that does not have column %d", att);
	return i + 1;
}

static int
now_cmp(const void *a, const void *b)
{
	const SiftScopeMemberKey *x = a,
			   *y = b;

	if (x->member != y->member)
		return x->member < y->member ? -1 : 1;
	return x->key < y->key ? -1 : x->key > y->key;
}

static bool
key_asked(const int64 *keys, uint32 nkeys, int64 key)
{
	return bsearch(&key, keys, nkeys, sizeof(int64), sift_cmp_i64) != NULL;
}

/* The pairs now, one entry for each (member, key), ascending: the patch of the object takes them as they are */
static SiftScopePairMap *
patch_with(const SiftScopePairMap *object, const int64 *changed, uint32 nchanged, SiftScopeMemberKey *now, uint32 n)
{
	uint32		u = 0;
	SiftScopePairMap *pm;

	qsort(now, n, sizeof(*now), now_cmp);
	for (uint32 i = 0; i < n; i++)
		if (u == 0 || now_cmp(&now[u - 1], &now[i]) != 0)
			now[u++] = now[i];
	pm = sift_spm_patched(object, changed, nchanged, now, u);
	pfree(now);
	return pm;
}

static void
now_add(SiftScopeMemberKey **now, uint32 *n, uint32 *cap, int64 member, int64 key)
{
	if (*n == *cap)
	{
		*cap = Max(*cap * 2, 64);
		*now = *now == NULL ? palloc(sizeof(**now) * *cap) : repalloc(*now, sizeof(**now) * *cap);
	}
	(*now)[(*n)++] = (SiftScopeMemberKey) {member, key};
}

static void
hold(SiftKeyMap *m)
{
	if (m != NULL)
		sift_keymap_hold(m);
}

static void
release(SiftKeyMap *m)
{
	if (m != NULL)
		sift_keymap_release(m);
}

static SiftScopePairMap *
edited_one_hop(SiftF2ScopeParts *p, const SiftScopePairMap *object)
{
	Relation	prel;
	AttrNumber	a, b;
	Relation	ix = index_open(sift_scope_relation_index(p->heap, p->sc->owner != NULL ? p->sc->owner : p->rel, p->sc->spec, &prel, &a, &b), AccessShareLock);
	Form_pg_attribute ma = TupleDescAttr(prel->rd_att, a - 1);
	Form_pg_attribute ka = TupleDescAttr(prel->rd_att, b - 1);
	const int	member_pos = index_position(ix, a);
	const int	key_pos = index_position(ix, b);
	const bool	by_member = member_pos == 1;
	SiftKeyMap *mm = sift_f2s_mem_map(p->sc->mem);
	SiftIxScan s;
	SiftScopeMemberKey *now = NULL;
	uint32		n = 0, cap = 0;
	ScanKeyData sk[2];
	ScanKey		member_sk = &sk[!by_member];
	ScanKey		key_sk = &sk[by_member];
	Datum		x, y;
	bool		nx, ny;

	hold(mm);
	hold(p->km);
	sift_ixscan_init2(&s, prel, ix, p->snap, by_member ? 1 : 2, a, b);
	sift_scope_key_eq_init(member_sk, member_pos, ma->atttypid, ma->attcollation, 0);
	sift_scope_key_eq_init(key_sk, key_pos, ka->atttypid, ka->attcollation, 0);
	for (uint32 i = 0; i < p->npair_changed; i++)
	{
		const int64	member = p->pair_changed[i];

		CHECK_FOR_INTERRUPTS();
		member_sk->sk_argument = sift_scope_key_datum(ma->atttypid, mm, member);
		if (by_member)
		{
			sift_ixscan_rescan(&s, sk);
			while (sift_ixscan_next(&s, &x, &nx, &y, &ny))
			{
				const int64 key = ny ? 0 : sift_scope_key_code(ka->atttypid, p->km, y);

				CHECK_FOR_INTERRUPTS();
				if (!ny && key_asked(p->fkeys, p->nfkeys, key))
					now_add(&now, &n, &cap, member, key);
			}
		}
		else
			for (uint32 k = 0; k < p->nfkeys; k++)
			{
				key_sk->sk_argument = sift_scope_key_datum(ka->atttypid, p->km, p->fkeys[k]);
				sift_ixscan_rescan(&s, sk);
				if (sift_ixscan_next(&s, &x, &nx, &y, &ny))
					now_add(&now, &n, &cap, member, p->fkeys[k]);
				if (!ka->attbyval)
					pfree(DatumGetPointer(key_sk->sk_argument));
			}
		if (!ma->attbyval)
			pfree(DatumGetPointer(member_sk->sk_argument));
	}
	sift_ixscan_end(&s);
	release(p->km);
	release(mm);
	index_close(ix, NoLock);
	table_close(prel, NoLock);
	return patch_with(object, p->pair_changed, p->npair_changed, now == NULL ? palloc(sizeof(*now)) : now, n);
}

static SiftScopePairMap *
read_pairs(SiftF2ScopeParts *p, bool *probed)
{
	SiftScopePairMap *pm = sift_f2s_probe_pairs(p->heap, p->sc->owner != NULL ? p->sc->owner : p->rel, p->sc, p->snap, p->km, p->fkeys, p->nfkeys);

	*probed = pm != NULL;
	return pm != NULL ? pm : sift_f2s_load_pairs(p->heap, p->sc->owner != NULL ? p->sc->owner : p->rel, p->sc, p->snap, p->km, false);
}

static SiftScopePairMap *
edited_two_hop(SiftF2ScopeParts *p, const SiftScopePairMap *object)
{
	bool		probed;
	SiftScopePairMap *live = sift_f2s_probe_edited(p);
	SiftScopeMemberKey *now = NULL;
	uint32		n = 0, cap = 0;

	probed = live != NULL;
	if (!probed)
		live = read_pairs(p, &probed);
	for (uint32 i = 0; i < p->npair_changed; i++)
	{
		int64		member = p->pair_changed[i];
		SiftScopeOwners it = sift_spm_owners(live, member);
		uint32		ord;

		while (sift_spm_next(&it, &ord))
		{
			int64		key = sift_spm_key_of(live, ord);

			if (probed || key_asked(p->fkeys, p->nfkeys, key))
				now_add(&now, &n, &cap, member, key);
		}
	}
	sift_spm_free(live);
	return patch_with(object, p->pair_changed, p->npair_changed, now == NULL ? palloc(sizeof(*now)) : now, n);
}

/* The view of the pairs through the keys of the read: a keyed read numbers only its own keys, a read of every key takes the checkpoint's keys by value, member by member */
static SiftScopePairMap *
read_keys(const SiftF2ScopeParts *p, SiftScopePairMap *pm)
{
	return p->nfkeys > 0 ? sift_spm_probed_subset(pm, p->fkeys, p->nfkeys) : pm;
}

/*
 * The pairs of a read whose summary keeps the exact pairs it was built from and has no pair edits: the checkpoint is read member by member with no map of the live pairs.
 * Reads with pair edits keep the live pair map path so paged pair maps, journal error-context checks, and edited-member bounds stay intact.
 */
static SiftScopePairMap *
checkpoint_pairs(SiftF2ScopeParts *p)
{
	const SiftScopeSection *ckpt = &p->meta->pair_ckpt_v2;

	if (p->nchanged > 0 || p->nfkeys > 0 || ckpt->len == 0 || !sift_pck2_exact(ckpt))
		return NULL;
	p->pair_changed = NULL;
	p->npair_changed = 0;
	p->pair_unknown = NULL;
	p->npair_unknown = 0;
	p->pm_object = read_keys(p, sift_pck2_overlay_pairmap(ckpt, NULL, NULL, 0, p->meta->hdr.nkeys));
	return p->pm_object;
}

SiftScopePairMap *
sift_f2s_object_pairs(SiftF2ScopeParts *p)
{
	MemoryContext reader = GetMemoryChunkContext(p);
	MemoryContext old = MemoryContextSwitchTo(reader);
	SiftScopePairMap *pm;
	PairsCache *slot;
	bool		probed;

	if (!registered)
	{
		sift_cache_register(&cache_kind);
		registered = true;
	}
	if (sift_cache_counted(&cache_counts, (slot = cache_match(p)) != NULL))
	{
		p->pm_object = cache_pin(slot, reader);
		p->pair_unknown = slot->unknown;
		p->npair_unknown = slot->nunknown;
		patch_members(p, slot);
		if (p->npair_changed == 0)
			pm = p->pm_object;
		else if (p->nfkeys == 0 || sift_scope_pairs_multiset(p->sc->owner != NULL ? p->sc->owner : p->rel, p->sc->spec))
			pm = read_pairs(p, &probed);
		else if (p->sc->spec->joined == NULL)
			pm = edited_one_hop(p, p->pm_object);
		else
			pm = edited_two_hop(p, p->pm_object);
	}
	else if ((pm = checkpoint_pairs(p)) == NULL)
	{
		bool		exact_obj = false;
		SiftScopePairMap *obj_pm;

		pm = read_pairs(p, &probed);
		p->pair_changed = p->changed;
		p->npair_changed = p->nchanged;
		obj_pm = object_pairs_from_meta(p, pm, probed, p->changed, p->nchanged, &exact_obj);
		p->pm_object = obj_pm;
		p->pair_unknown = exact_obj ? NULL : p->changed;
		p->npair_unknown = exact_obj ? 0 : p->nchanged;
		cache_keep(p, pm, obj_pm, probed, exact_obj);
	}
	MemoryContextSwitchTo(old);
	return pm;
}

bool
sift_f2s_int_type(Oid type)
{
	return type == INT2OID || type == INT4OID || type == INT8OID;
}

SiftKeyMap *
sift_f2s_key_map(Relation heap, Relation index, const SiftScopeSpec *spec, bool write)
{
	Relation	rel;
	AttrNumber	member,
				key;
	SiftKeyMap *km;

	if (heap == index)
		(void) sift_scope_relation_index(heap, index, spec, &rel, &member, &key);
	else
		sift_scope_relation(heap, index, spec, &rel, &member, &key);
	km = sift_keymap_open(rel, key, write);
	table_close(rel, NoLock);
	return km;
}
