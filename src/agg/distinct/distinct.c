/*
 * agg/distinct/distinct.c - the exact COUNT(DISTINCT) set (agg/distinct/distinct.h).
 */
#include "postgres.h"

#include "catalog/pg_operator_d.h"
#include "catalog/pg_type_d.h"
#include "miscadmin.h"
#include "utils/memutils.h"
#include "agg/order/bsort.h"

#include "agg/distinct/cache.h"
#include "agg/distinct/distinct.h"
#include "agg/spill.h"
#include "core/hash.h"
#include "core/memtrack.h"

#define DIST_NO_PART		UINT32_MAX
#define DIST_MIN_CAP		256
#define DIST_MAX_CHUNK		(64 * 1024)
#define DIST_MIN_CHUNK		1024
#define DIST_MIN_BUDGET		(32 * 1024)
#define DIST_SORT_EXTRA		(VARHDRSZ + sizeof(uint64) + sizeof(uint32))	/* a record of a sorted partition: its key and slot, the hash of its group and the length of its value */

typedef struct DistEntry
{
	uint64		hash;
	const uint8 *key;
	uint32		len;
	uint32		slot;
} DistEntry;

typedef struct DistChunk
{
	struct DistChunk *next;
	Size		size;
	Size		used;
	uint8		data[];
} DistChunk;

struct SiftDistinct
{
	MemoryContext cx;
	uint32		level;
	uint64		budget;
	DistEntry  *tab;
	Size		cap;
	uint64		nent;
	DistChunk  *chunks;
	uint64		arena_bytes;
	uint32		chunk_size;
	uint64	   *count;
	Size		ncount;
	SiftSpillSet *spill;
	SiftDistCache *cache;
	uint32		resident;
	bool		by_group;		/* the partitions are those of the groups: a grouped set whose table held several groups when it first spilled */
	uint8	   *scratch;
	Size		scratch_cap;
	bool		finished;
	SiftDistinctGroupHash group_hash;
	SiftDistinctKeyEqual equal;
	SiftDistinctGroupEmit emit;	/* a grouped set: the keys are [plen][prefix][value] and the counts go to emit */
	void	   *emit_arg;
	uint64	   *value_slots;	/* bitset of the slots whose keys go to value_visit when the set is finished */
	uint32		value_nwords;
	SiftDistinctVisit value_visit;
	void	   *value_arg;
	SiftDistinctStats st;
};

/* the count of the keys of one (slot, prefix) the keys of a table hold, until it is handed to emit */
typedef struct DistGroupCount
{
	uint64		hash;
	const uint8 *prefix;
	uint32		plen;
	uint32		slot;
	uint64		count;
} DistGroupCount;

/* the table a reset keeps for the next use of the set: a larger one is given back */
#define DIST_RESET_CAP		4096
#define DIST_GROUP_FIRST_CAP	512

/* MEM[MEM-AGG-08]: SiftDistinct budget accounting (table, arena, counts, spill BufFiles + staging buffers, cache, and scratch) */
static uint64
dist_bytes(const SiftDistinct *d)
{
	const uint64 spill = d->spill != NULL ? Max(sift_spill_mem_bytes(d->spill),
		(uint64) sift_spill_nparts_of(d->spill) * 8192 + (uint64) Min(sift_spill_nparts_of(d->spill), 4U) * 8200) : 0;

	return (uint64) d->cap * sizeof(DistEntry) + d->arena_bytes + (uint64) d->ncount * sizeof(uint64) +
		spill + (d->cache != NULL ? SIFT_DIST_CACHE_SLOTS * sizeof(SiftDistCache) : 0) + d->scratch_cap;
}

static void
dist_note_peak(SiftDistinct *d)
{
	d->st.peak_bytes = Max(d->st.peak_bytes, dist_bytes(d));
}

static uint64
dist_hash(const SiftDistinct *d, uint32 slot, const void *key, uint32 len)
{
	const uint8 *bytes = key;
	uint64		seed = d->level;
	uint32		prefix = 0;
	uint64		h;

	if (d->group_hash != NULL)
	{
		memcpy(&prefix, bytes, sizeof(prefix));
		prefix += sizeof(prefix);
		seed ^= d->group_hash(bytes);
	}
	h = hash_bytes_extended(bytes + prefix, (int) (len - prefix), seed);

	h ^= ((uint64) slot + 1) * UINT64_C(0x9E3779B97F4A7C15);
	h *= UINT64_C(0xD6E8FEB86659FD93);
	return h ^ (h >> 32);
}

static SiftDistinct *
dist_new(MemoryContext cx, uint32 level, uint64 budget)
{
	SiftDistinct *d = MemoryContextAllocZero(cx, sizeof(SiftDistinct));

	d->cx = cx;
	d->level = level;
	d->budget = Max(budget, DIST_MIN_BUDGET);
	d->resident = DIST_NO_PART;
	d->chunk_size = (uint32) Min(DIST_MAX_CHUNK, Max(DIST_MIN_CHUNK, d->budget / 16));
	return d;
}

SiftDistinct *
sift_distinct_create(MemoryContext cx, uint64 budget_bytes)
{
	return dist_new(cx, 0, budget_bytes);
}

void
sift_distinct_set_budget(SiftDistinct *d, uint64 budget_bytes)
{
	d->budget = Max(budget_bytes, DIST_MIN_BUDGET);
	d->chunk_size = (uint32) Min(DIST_MAX_CHUNK, Max(DIST_MIN_CHUNK, d->budget / 16));
}

SiftDistinct *
sift_distinct_create_grouped(MemoryContext cx, uint64 budget_bytes, SiftDistinctGroupEmit emit, void *emit_arg)
{
	SiftDistinct *d = dist_new(cx, 0, budget_bytes);

	d->emit = emit;
	d->emit_arg = emit_arg;
	return d;
}

void
sift_distinct_group_keys(SiftDistinct *d, SiftDistinctGroupHash hash, SiftDistinctKeyEqual equal)
{
	d->group_hash = hash;
	d->equal = equal;
}

static void
dist_free_arena(SiftDistinct *d)
{
	while (d->chunks != NULL)
	{
		DistChunk  *c = d->chunks;

		d->chunks = c->next;
		pfree(c);
	}
	d->arena_bytes = 0;
}

/* A chunk of the arena with room for a key of len bytes: a key of up to 1 GB takes a chunk of its own past MaxAllocSize */
static void
dist_chunk_new(SiftDistinct *d, uint32 len)
{
	const Size	sz = Max((Size) d->chunk_size, sizeof(DistChunk) + len);
	DistChunk  *c = MemoryContextAllocHuge(d->cx, sz);

	c->size = sz - sizeof(DistChunk);
	c->used = 0;
	c->next = d->chunks;
	d->chunks = c;
	d->arena_bytes += sz;
}

static const uint8 *
dist_arena_copy(SiftDistinct *d, const void *key, uint32 len)
{
	DistChunk  *c;
	uint8	   *dst;

	if (d->chunks == NULL || d->chunks->size - d->chunks->used < len)
		dist_chunk_new(d, len);
	c = d->chunks;
	dst = c->data + c->used;
	if (len > 0)
		memcpy(dst, key, len);
	c->used += len;
	return dst;
}

/* room for the count of slot */
static void
dist_count_grow(SiftDistinct *d, uint32 slot)
{
	Size			ncap = Max(Max(d->ncount * 2, (Size) slot + 1), 64);
	uint64	   *n;

	if (slot < d->ncount)
		return;
	n = MemoryContextAllocExtended(d->cx, sizeof(uint64) * ncap, MCXT_ALLOC_HUGE | MCXT_ALLOC_ZERO);
	if (d->count != NULL)
	{
		memcpy(n, d->count, sizeof(uint64) * d->ncount);
		pfree(d->count);
	}
	d->count = n;
	d->ncount = ncap;
}

static void
dist_tab_insert_raw(DistEntry *tab, Size cap, const DistEntry *e)
{
	Size			i = e->hash & (cap - 1);

	while (tab[i].key != NULL)
		i = (i + 1) & (cap - 1);
	tab[i] = *e;
}

/* The table at ncap entries: the budget of the set bounds it, which may be over 1 GB */
static void
dist_tab_resize(SiftDistinct *d, Size ncap)
{
	DistEntry  *n = MemoryContextAllocHuge(d->cx, mul_size(sizeof(DistEntry), ncap));

	memset(n, 0, sizeof(DistEntry) * ncap);

	for (Size i = 0; i < d->cap; i++)
		if (d->tab[i].key != NULL)
			dist_tab_insert_raw(n, ncap, &d->tab[i]);
	if (d->tab != NULL)
		pfree(d->tab);
	d->tab = n;
	d->cap = ncap;
}

#define DIST_PACK_MAX		254

/* A spilled record of at most DIST_PACK_MAX bytes is its slot and key without the zero bytes */
static uint32
dist_pack(uint8 *out, const uint8 *in, uint32 n)
{
	const uint32 m = (n + 7) / 8;
	uint32		o = 1 + m;

	out[0] = (uint8) n;
	memset(out + 1, 0, m);
	for (uint32 i = 0; i < n; i++)
		if (in[i] != 0)
			out[1 + i / 8] |= (uint8) (1 << (i % 8)), out[o++] = in[i];
	return o;
}

static const uint8 *
dist_unpack(const uint8 *in, uint32 len, uint8 *rec, uint32 *n)
{
	uint32		o;

	if (in[0] == UINT8_MAX)
		return *n = len - 1, in + 1;
	*n = in[0];
	o = 1 + (*n + 7) / 8;
	memset(rec, 0, *n);
	for (uint32 i = 0; i < *n; i++)
		if (in[1 + i / 8] & (1 << (i % 8)))
			rec[i] = in[o++];
	return rec;
}

static void
dist_scratch(SiftDistinct *d, Size need)
{
	if (need > d->scratch_cap)
	{
		if (d->scratch != NULL)
			pfree(d->scratch);
		d->scratch = NULL;
		d->scratch_cap = 0;
		d->scratch = MemoryContextAllocHuge(d->cx, Max(need, 256));
		d->scratch_cap = Max(need, 256);
	}
}

/* The bytes of a grouped key that name its group: the length of the prefix and the prefix */
static uint32
dist_group_bytes(const uint8 *key)
{
	uint32		plen;

	memcpy(&plen, key, sizeof(plen));
	return (uint32) sizeof(plen) + plen;
}

/*
 * The partition of a key: a grouped set whose groups spread over the partitions keeps the keys of a group together, so that the count of a group reaches emit once and not once a partition
 * (each piece is an upsert of the table of the groups, which spills in turn); one of fewer groups splits them by the whole key, since a partition of whole groups could not be smaller than a group
 */
static uint32
dist_group_part(const SiftDistinct *d, const uint8 *key)
{
	const uint64 h = d->group_hash != NULL ? sift_fmix64(d->group_hash(key) + d->level * SIFT_FIB64) :
		hash_bytes_extended(key, (int) dist_group_bytes(key), d->level);

	return sift_spill_part_of(h, sift_spill_nparts_of(d->spill));
}

static uint32
dist_part(const SiftDistinct *d, uint64 h, const uint8 *key)
{
	return d->by_group ? dist_group_part(d, key) : sift_spill_part_of(h, sift_spill_nparts_of(d->spill));
}

/* The keys of the table split by group no fuller than twice an even share in any partition */
static bool
dist_groups_spread(const SiftDistinct *d)
{
	const uint32 nparts = sift_spill_nparts_of(d->spill);
	uint64		keys[SIFT_SPILL_MAX_PARTS] = {0};
	uint64		fullest = 0;

	for (Size i = 0; i < d->cap; i++)
		if (d->tab[i].key != NULL)
		{
			const uint64 n = ++keys[dist_group_part(d, d->tab[i].key)];

			fullest = Max(fullest, n);
		}
	return fullest * nparts < 2 * d->nent;
}

/* The partitions the keys of a set that outgrew its budget go to: BufFiles take at most half the budget (for finish passes after staging is flushed), and BufFiles + staging stay within 3/4 during ingest */
static uint32
dist_nparts(const SiftDistinct *d)
{
	uint32		n = d->budget <= 64 * 1024 ? 2 : 4;

	while (n < SIFT_SPILL_MAX_PARTS &&
		   (uint64) n * 2 * 2 * 8192 <= d->budget &&
		   (uint64) n * 2 * 8192 + (uint64) Min(n * 2, 4U) * 8200 <= d->budget * 3 / 4)
		n <<= 1;
	return n;
}

/* The record of a key: packed after its plain bytes, or, longer than DIST_PACK_MAX, kept whole after a byte of 255 */
static void
dist_put_spill(SiftDistinct *d, uint32 part, uint64 hash, uint32 slot, const void *key, uint32 len)
{
	uint32		n;
	uint8	   *rec;

	if (sift_dist_cache_seen(d->cache, hash, slot, key, len))
		return;
	if ((uint64) len + sizeof(uint32) + DIST_SORT_EXTRA > MaxAllocSize)
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("a COUNT(DISTINCT) value is over 1 GB"),
						errdetail("A spilled value is written as one record."), errhint("Count shorter values.")));
	n = len + (uint32) sizeof(uint32);
	dist_scratch(d, n > DIST_PACK_MAX ? n + 1 : 2 * n + n / 8 + 2);
	rec = d->scratch + 1;
	memcpy(rec, &slot, sizeof(uint32));
	if (len > 0)
		memcpy(rec + sizeof(uint32), key, len);
	if (n > DIST_PACK_MAX)
	{
		d->scratch[0] = UINT8_MAX;
		sift_spill_put(d->spill, part, 0, d->scratch, n + 1);
	}
	else
		sift_spill_put(d->spill, part, 0, rec + n, dist_pack(rec + n, rec, n));
}

/*
 * The set is over its budget: the keys that are not in the resident partition go to their partition files (and are no longer counted: the partition pass counts them), and the others stay in a
 * smaller table. When the set already spills, the resident partition goes too and every row spills from now on.
 */
/* MEM[MEM-AGG-08]: dist_evict resident table (the old table and arena are live while the kept entries are copied into the new ones: old + new at once) */
static void
dist_evict(SiftDistinct *d)
{
	uint32		keep;
	DistEntry  *old = d->tab;
	Size			oldcap = d->cap;
	DistChunk  *oldchunks = d->chunks;
	uint64		kept = 0,
				kept_bytes = 0;

	if (d->spill == NULL)
	{
		d->spill = sift_spill_create(d->cx, dist_nparts(d));
		if (d->cache == NULL)
			d->cache = MemoryContextAllocZero(d->cx, SIFT_DIST_CACHE_SLOTS * sizeof(SiftDistCache));
		d->by_group = d->emit != NULL && dist_groups_spread(d);
		d->resident = 0;
	}
	else
		d->resident = DIST_NO_PART;
	keep = d->resident;
	d->st.max_level = Max(d->st.max_level, d->level + 1);

	for (Size i = 0; i < oldcap; i++)
		if (old[i].key != NULL && dist_part(d, old[i].hash, old[i].key) == keep)
			kept++, kept_bytes += old[i].len;
	if (kept > 0 && (kept == d->nent || kept_bytes + kept * 2 * sizeof(DistEntry) > d->budget / 2))
		keep = d->resident = DIST_NO_PART, kept = 0;
	d->tab = NULL; d->cap = 0; d->chunks = NULL; d->arena_bytes = 0; d->nent = 0;
	for (Size i = 0; i < oldcap; i++)
	{
		DistEntry  *e = &old[i];

		if (e->key == NULL)
			continue;
		if (dist_part(d, e->hash, e->key) == keep)
			old[d->nent++] = *e;
		else
		{
			dist_put_spill(d, dist_part(d, e->hash, e->key), e->hash, e->slot, e->key, e->len);
			if (d->emit == NULL)
				d->count[e->slot]--;
			e->key = NULL;
		}
	}
	if (d->nent > 0)
	{
		Size		ncap = DIST_MIN_CAP;
		/* check-memory: allow temporary compact array bounded by kept <= budget / 4 while freeing old table */
		DistEntry  *tmp = MemoryContextAllocHuge(d->cx, (Size) d->nent * sizeof(DistEntry));

		memcpy(tmp, old, (Size) d->nent * sizeof(DistEntry));
		pfree(old);
		old = NULL;
		for (uint64 i = 0; i < d->nent; i++)
			tmp[i].key = dist_arena_copy(d, tmp[i].key, tmp[i].len);
		while (oldchunks != NULL) { DistChunk *c = oldchunks; oldchunks = c->next; pfree(c); }
		while ((uint64) ncap * 7 < d->nent * 10 + 10)
			ncap <<= 1;
		dist_tab_resize(d, ncap);
		for (uint64 i = 0; i < d->nent; i++)
			dist_tab_insert_raw(d->tab, d->cap, &tmp[i]);
		pfree(tmp);
	}
	if (old != NULL)
		pfree(old);
	while (oldchunks != NULL) { DistChunk *c = oldchunks; oldchunks = c->next; pfree(c); }
	dist_note_peak(d);
}

/* Makes room for one more key of len bytes; false: the row went to a partition file instead of the table. Sets *rebuilt if d->tab was resized or evicted. */
static bool
dist_reserve(SiftDistinct *d, uint64 hash, uint32 slot, const void *key, uint32 len, bool *rebuilt)
{
	*rebuilt = false;
	for (;;)
	{
		bool		grow = d->cap == 0 || (d->nent + 1) * 10 > (uint64) d->cap * 7;
		bool		chunk = d->chunks == NULL || d->chunks->size - d->chunks->used < len;
		uint64		extra;

		if (!grow && !chunk)
			return true;
		extra = (grow ? (uint64) Max(d->cap * 2, DIST_MIN_CAP) * sizeof(DistEntry) : 0) + (chunk ? Max((uint64) d->chunk_size, sizeof(DistChunk) + (uint64) len) : 0);
		if (d->level < SIFT_DISTINCT_MAX_LEVEL && d->nent > 0 && dist_bytes(d) + extra > d->budget)
		{
			uint32		part;

			*rebuilt = true;
			dist_evict(d);
			part = dist_part(d, hash, key);
			if (part != d->resident)
			{
				dist_put_spill(d, part, hash, slot, key, len);
				return false;
			}
			continue;
		}
		if (grow)
		{
			*rebuilt = true;
			dist_tab_resize(d, Max(d->cap * 2, DIST_MIN_CAP));
		}
		if (chunk)
			dist_chunk_new(d, len);
		dist_note_peak(d);
	}
}

static bool
same_key(const SiftDistinct *d, const DistEntry *e, const void *key, uint32 len)
{
	return (e->len == len && (len == 0 || memcmp(e->key, key, len) == 0)) ||
		(d->equal != NULL && d->equal(d->emit_arg, e->key, e->len, key, len));
}

/* The key with its hash h, which is the same for the same bytes whatever adds them to this set */
static void
dist_add_with(SiftDistinct *d, uint64 h, uint32 slot, const void *key, uint32 len)
{
	Size			i = 0;
	const Size		old_cap = d->cap;
	bool			rebuilt = false;
	DistEntry	e;

	SIFT_INVARIANT(!d->finished, "count distinct: row added after the set was finished");
	d->st.adds++;
	if (d->spill != NULL)
	{
		uint32		part = dist_part(d, h, key);

		if (part != d->resident)
		{
			dist_put_spill(d, part, h, slot, key, len);
			return;
		}
	}
	if (old_cap > 0)
	{
		for (i = h & (old_cap - 1); d->tab[i].key != NULL; i = (i + 1) & (old_cap - 1))
			if (d->tab[i].hash == h && d->tab[i].slot == slot && same_key(d, &d->tab[i], key, len))
				return;
	}
	if (!dist_reserve(d, h, slot, key, len, &rebuilt))
		return;
	e.hash = h;
	e.key = dist_arena_copy(d, key, len);
	e.len = len;
	e.slot = slot;
	if (old_cap > 0 && !rebuilt)
		d->tab[i] = e;
	else
		dist_tab_insert_raw(d->tab, d->cap, &e);
	d->nent++;
	if (d->emit != NULL)
		return;
	dist_count_grow(d, slot);
	d->count[slot]++;
}

static void
dist_add_hashed(SiftDistinct *d, uint32 slot, const void *key, uint32 len)
{
	dist_add_with(d, dist_hash(d, slot, key, len), slot, key, len);
}

void
sift_distinct_add(SiftDistinct *d, uint32 slot, const void *key, uint32 len)
{
	dist_add_hashed(d, slot, key, len);
}

static inline bool
slot_is_valued(const SiftDistinct *d, uint32 slot)
{
	return (slot >> 6) < d->value_nwords && ((d->value_slots[slot >> 6] >> (slot & 63)) & 1) != 0;
}

void
sift_distinct_visit_values(SiftDistinct *d, const uint64 *slots, uint32 nwords, SiftDistinctVisit visit, void *arg)
{
	if (d->value_slots != NULL)
	{
		pfree(d->value_slots);
		d->value_slots = NULL;
		d->value_nwords = 0;
	}
	if (slots != NULL && nwords > 0)
	{
		d->value_slots = MemoryContextAlloc(d->cx, nwords * sizeof(uint64));
		memcpy(d->value_slots, slots, nwords * sizeof(uint64));
		d->value_nwords = nwords;
	}
	d->value_visit = visit;
	d->value_arg = arg;
}

void
sift_distinct_reset(SiftDistinct *d)
{
	if (d->spill != NULL)
		sift_spill_free(d->spill);
	d->spill = NULL;
	d->resident = DIST_NO_PART;
	if (d->cache != NULL)
		memset(d->cache, 0, SIFT_DIST_CACHE_SLOTS * sizeof(SiftDistCache));
	d->finished = false;
	if (d->tab != NULL && d->cap > DIST_RESET_CAP)
	{
		pfree(d->tab);
		d->tab = NULL;
		d->cap = 0;
	}
	else if (d->tab != NULL)
		memset(d->tab, 0, (Size) d->cap * sizeof(DistEntry));
	d->nent = 0;
	dist_free_arena(d);
	if (d->count != NULL)
		memset(d->count, 0, (Size) d->ncount * sizeof(uint64));
	d->st = (SiftDistinctStats) {0};
}

void
sift_distinct_add_u64(SiftDistinct *d, uint32 slot, uint64 v)
{
	dist_add_hashed(d, slot, &v, sizeof(v));
}

static void
dist_merge_child(SiftDistinct *d, SiftDistinct *c)
{
	for (uint32 s = 0; s < c->ncount; s++)
	{
		if (c->count[s] == 0)
			continue;
		dist_count_grow(d, s);
		d->count[s] += c->count[s];
	}
	d->st.passes += c->st.passes + 1;
	d->st.max_level = Max(d->st.max_level, c->st.max_level);
	d->st.spilled_records += c->st.spilled_records;
	d->st.spilled_bytes += c->st.spilled_bytes;
	d->st.peak_bytes = Max(d->st.peak_bytes, c->st.peak_bytes);
}

static void
dist_free_table(SiftDistinct *d)
{
	if (d->tab != NULL)
		pfree(d->tab);
	d->tab = NULL;
	d->cap = 0;
	d->nent = 0;
	dist_free_arena(d);
}

static inline DistGroupCount *
dist_group_slot(DistGroupCount *tab, Size cap, const DistGroupCount *entry)
{
	for (Size i = entry->hash & (cap - 1);; i = (i + 1) & (cap - 1))
	{
		DistGroupCount *at = &tab[i];

		if (at->prefix == NULL || (at->hash == entry->hash && at->slot == entry->slot && at->plen == entry->plen &&
								  memcmp(at->prefix, entry->prefix, at->plen) == 0))
			return at;
	}
}

static void
dist_group_flush(SiftDistinct *d, DistGroupCount *tab, Size cap)
{
	for (Size i = 0; i < cap; i++)
		if (tab[i].prefix != NULL)
		{
			d->emit(d->emit_arg, tab[i].slot, tab[i].prefix, tab[i].plen, tab[i].count);
			tab[i].prefix = NULL;
		}
}

static void
dist_group_emit(SiftDistinct *d)
{
	Size		cap = DIST_GROUP_FIRST_CAP;
	Size		n = 0;
	DistGroupCount *tab = MemoryContextAllocZero(d->cx, sizeof(*tab) * cap);

	for (Size k = 0; k < d->cap; k++)
	{
		const DistEntry *e = &d->tab[k];
		DistGroupCount entry;
		DistGroupCount *at;

		if (e->key == NULL)
			continue;
		SIFT_INVARIANT(e->len >= sizeof(uint32), "count distinct: a grouped key of %u bytes", e->len);
		memcpy(&entry.plen, e->key, sizeof(entry.plen));
		SIFT_INVARIANT(entry.plen <= e->len - sizeof(uint32), "count distinct: a prefix of %u bytes in a key of %u", entry.plen, e->len);
		entry.prefix = e->key + sizeof(entry.plen);
		entry.slot = e->slot;
		entry.hash = hash_bytes_extended(entry.prefix, (int) entry.plen, entry.slot);
		entry.count = 0;
		at = dist_group_slot(tab, cap, &entry);
		if (at->prefix == NULL)
		{
			*at = entry;
			n++;
		}
		at->count++;
		if (n >= cap * 7 / 10)
		{
			if (cap < d->cap && cap <= d->budget / 12 / sizeof(*tab))
			{
				DistGroupCount *grown = MemoryContextAllocExtended(d->cx, sizeof(*tab) * cap * 2, MCXT_ALLOC_HUGE | MCXT_ALLOC_ZERO);

				for (Size i = 0; i < cap; i++)
					if (tab[i].prefix != NULL)
						*dist_group_slot(grown, cap * 2, &tab[i]) = tab[i];
				pfree(tab);
				tab = grown;
				cap *= 2;
			}
			else
			{
				dist_group_flush(d, tab, cap);
				n = 0;
			}
		}
	}
	dist_group_flush(d, tab, cap);
	pfree(tab);
}

static void
dist_visit_values(const SiftDistinct *d)
{
	for (Size k = 0; k < d->cap; k++)
		if (d->tab[k].key != NULL && slot_is_valued(d, d->tab[k].slot))
			d->value_visit(d->value_arg, d->tab[k].slot, d->tab[k].key, d->tab[k].len);
}

/* A group of a block of a sorted partition: its bytes, the values it counted, and the run of the value it counted last */
typedef struct SortGroup
{
	uint8	   *bytes;
	uint32		len;
	uint64		count, run;
} SortGroup;

#define SORT_HEAD	(sizeof(uint32) + sizeof(uint64))

typedef struct SortBlock
{
	uint8		head[SORT_HEAD];	/* the slot and the hash of the groups */
	uint32		slot, n, cap;
	SortGroup  *group;
	MemoryContext cx;			/* the bytes of the groups, reset with each block */
} SortBlock;

/* the counts of the groups of the block (a set of no groups has one, of no bytes, for the slot) */
static void
dist_emit_sorted(SiftDistinct *d, SortBlock *b, MemoryContext cx)
{
	MemoryContext sort_cx = MemoryContextSwitchTo(cx);

	for (uint32 i = 0; i < b->n; i++)
		if (d->emit != NULL)
			d->emit(d->emit_arg, b->slot, b->group[i].bytes + sizeof(uint32), b->group[i].len - sizeof(uint32), b->group[i].count);
		else
		{
			dist_count_grow(d, b->slot);
			d->count[b->slot] += b->group[i].count;
		}
	MemoryContextSwitchTo(sort_cx);
	MemoryContextReset(b->cx);
	b->n = 0;
}

/* the group of the block the bytes g stand for: its own bytes, or a group the set takes as equal (sift_distinct_group_keys) */
static SortGroup *
dist_sort_group(const SiftDistinct *d, SortBlock *b, const uint8 *g, uint32 glen)
{
	for (uint32 i = 0; i < b->n; i++)
		if ((b->group[i].len == glen && memcmp(b->group[i].bytes, g, glen) == 0) || (d->equal != NULL && d->equal(d->emit_arg, b->group[i].bytes, b->group[i].len, g, glen)))
			return &b->group[i];
	if (b->n == b->cap)
		b->group = repalloc(b->group, (b->cap *= 2) * sizeof(SortGroup));
	b->group[b->n] = (SortGroup) {.bytes = memcpy(MemoryContextAlloc(b->cx, Max(glen, 1)), g, glen),.len = glen};
	return &b->group[b->n++];
}

static int
dist_packed_cmp(const uint8 *a, uint32 alen, uint64 ak0, const uint8 *b, uint32 blen, uint64 bk0, void *arg)
{
	const SiftDistinct *d = arg;
	uint8		ua[DIST_PACK_MAX], ub[DIST_PACK_MAX];
	uint32		na, nb, gla, glb, vla, vlb;
	uint64		ha, hb;
	const uint8 *ka = dist_unpack(a, alen, ua, &na), *kb = dist_unpack(b, blen, ub, &nb);
	int			c;

	(void) ak0; (void) bk0;
	if (d->equal == NULL)
		return (c = memcmp(ka, kb, Min(na, nb))) != 0 ? c : (na > nb) - (na < nb);
	if ((c = memcmp(ka, kb, sizeof(uint32))) != 0)
		return c;
	gla = d->emit != NULL ? dist_group_bytes(ka + sizeof(uint32)) : 0;
	glb = d->emit != NULL ? dist_group_bytes(kb + sizeof(uint32)) : 0;
	ha = d->group_hash != NULL ? d->group_hash(ka + sizeof(uint32)) : hash_bytes_extended(ka + sizeof(uint32), (int) gla, 0);
	hb = d->group_hash != NULL ? d->group_hash(kb + sizeof(uint32)) : hash_bytes_extended(kb + sizeof(uint32), (int) glb, 0);
	if (ha != hb)
		return ha < hb ? -1 : 1;
	vla = na - (uint32) sizeof(uint32) - gla, vlb = nb - (uint32) sizeof(uint32) - glb;
	if ((c = memcmp(ka + sizeof(uint32) + gla, kb + sizeof(uint32) + glb, Min(vla, vlb))) != 0)
		return c;
	return vla != vlb ? (vla < vlb ? -1 : 1) :
		((c = memcmp(ka + sizeof(uint32), kb + sizeof(uint32), Min(gla, glb))) != 0 ? c : (gla > glb) - (gla < glb));
}

/* A partition the tables did not take, counted by sorting the already-packed spill records so temp tapes stay compact */
static void
dist_sorted_partition(SiftDistinct *d, uint32 p, uint64 budget, uint8 **buf, uint32 *bufcap)
{
	MemoryContext pcx = sift_mem_allocset_create(d->cx, "sift distinct sort"), old = MemoryContextSwitchTo(pcx);
	SiftBlockSort *sort = sift_bsort_begin_raw(pcx, budget, -1, false, true, dist_packed_cmp, d);
	SortBlock	b = {.group = palloc(8 * sizeof(SortGroup)),.cap = 8,.cx = sift_mem_allocset_create(pcx, "sift distinct sort block")};
	SiftBytes	value, key;
	uint32		len, rlen;
	uint64		tag, run = 0;
	const uint8 *r;

	sift_bytes_init(&value, pcx);
	sift_bytes_init(&key, pcx);
	while (sift_spill_get(d->spill, p, &tag, buf, bufcap, &len))
	{
		CHECK_FOR_INTERRUPTS();
		sift_bsort_put_raw(sort, 0, *buf, len);
	}
	sift_spill_drop(d->spill, p);
	sift_bsort_finish(sort);
	while (sift_bsort_next_raw(sort, &r, &rlen))
	{
		uint8		unpacked[DIST_PACK_MAX], head[SORT_HEAD];
		uint32		n;
		const uint8 *k = dist_unpack(r, rlen, unpacked, &n), *g = k + sizeof(uint32);
		const uint32 glen = d->emit != NULL ? dist_group_bytes(g) : 0, vlen = n - (uint32) sizeof(uint32) - glen;
		const uint64 gh = d->group_hash != NULL ? d->group_hash(g) : hash_bytes_extended(g, (int) glen, 0);
		SortGroup  *grp;

		CHECK_FOR_INTERRUPTS();
		memcpy(head, k, sizeof(uint32));
		memcpy(head + sizeof(uint32), &gh, sizeof(gh));
		if (memcmp(head, b.head, SORT_HEAD) != 0)
		{
			dist_emit_sorted(d, &b, old);
			memcpy(b.head, head, SORT_HEAD);
			memcpy(&b.slot, k, sizeof(b.slot));
		}
		if (run == 0 || value.len != vlen || (vlen > 0 && memcmp(value.buf, g + glen, vlen) != 0))
		{
			run++;
			sift_bytes_reset(&value);
			sift_bytes_put(&value, g + glen, vlen);
		}
		grp = dist_sort_group(d, &b, g, glen);
		if (grp->run == run)
			continue;
		grp->run = run;
		grp->count++;
		if (!slot_is_valued(d, b.slot))
			continue;
		sift_bytes_reset(&key);
		sift_bytes_put(&key, grp->bytes, grp->len);
		sift_bytes_put(&key, g + glen, vlen);
		MemoryContextSwitchTo(old);
		d->value_visit(d->value_arg, b.slot, key.buf, key.len);
		MemoryContextSwitchTo(pcx);
	}
	dist_emit_sorted(d, &b, old);
	MemoryContextSwitchTo(old);
	d->st.spilled_bytes += sift_bsort_spilled_bytes(sort);
	sift_bsort_end(sort);
	MemoryContextDelete(pcx);
	d->st.passes++;
}

void
sift_distinct_finish(SiftDistinct *d)
{
	uint8	   *buf = NULL;
	uint32		bufcap = 0;
	uint32		nparts;
	uint64		total;

	if (d->finished)
		return;
	d->finished = true;
	if (d->emit != NULL)
		dist_group_emit(d);
	if (d->value_slots != NULL)
		dist_visit_values(d);
	if (d->spill == NULL)
		return;
	dist_free_table(d);
	if (d->cache != NULL)
	{
		pfree(d->cache);
		d->cache = NULL;
	}
	sift_spill_flush(d->spill);
	nparts = sift_spill_nparts_of(d->spill);
	d->st.spilled_records = total = sift_spill_total_records(d->spill);
	d->st.spilled_bytes = sift_spill_total_bytes(d->spill);
	for (uint32 p = 0; p < nparts; p++)
	{
		MemoryContext pcx;
		SiftDistinct *c;
		uint64		tag;
		uint32		len;
		const uint64 records = sift_spill_part_records(d->spill, p);
		const uint64 open_bufs = (uint64) (nparts - p) * 8192;
		const uint64 child_budget = d->budget > open_bufs + DIST_MIN_BUDGET ? d->budget - open_bufs : DIST_MIN_BUDGET;
		const uint64 part_need = records * sizeof(DistEntry) + sift_spill_part_bytes(d->spill, p);

		CHECK_FOR_INTERRUPTS();
		if (records == 0)
			continue;
		sift_spill_rewind(d->spill, p);
		if (d->level >= SIFT_DISTINCT_MAX_LEVEL - 1 || part_need > child_budget ||
			(d->by_group && records >= total - total / 4 && sift_spill_part_bytes(d->spill, p) > d->budget))
		{
			dist_sorted_partition(d, p, child_budget, &buf, &bufcap);
			continue;
		}
		pcx = sift_mem_allocset_create(d->cx, "sift distinct part");
		c = dist_new(pcx, d->level + 1, child_budget);
		c->group_hash = d->group_hash;
		c->equal = d->equal;
		c->emit = d->emit;
		c->emit_arg = d->emit_arg;
		if (d->value_slots != NULL)
			sift_distinct_visit_values(c, d->value_slots, d->value_nwords, d->value_visit, d->value_arg);
		while (sift_spill_get(d->spill, p, &tag, &buf, &bufcap, &len))
		{
			uint8		rec[DIST_PACK_MAX];
			uint32		n;
			const uint8 *key = dist_unpack(buf, len, rec, &n);
			uint32		slot;

			CHECK_FOR_INTERRUPTS();
			memcpy(&slot, key, sizeof(uint32));
			dist_add_hashed(c, slot, key + sizeof(uint32), n - (uint32) sizeof(uint32));
		}
		sift_spill_drop(d->spill, p);
		sift_distinct_finish(c);
		dist_merge_child(d, c);
		sift_distinct_free(c);
		MemoryContextDelete(pcx);
	}
	if (buf != NULL)
		pfree(buf);
	sift_spill_free(d->spill);
	d->spill = NULL;
}

uint64
sift_distinct_count(const SiftDistinct *d, uint32 slot)
{
	return slot < d->ncount ? d->count[slot] : 0;
}

uint64
sift_distinct_bytes(const SiftDistinct *d)
{
	return dist_bytes(d);
}

const SiftDistinctStats *
sift_distinct_stats(const SiftDistinct *d)
{
	return &d->st;
}

void
sift_distinct_free(SiftDistinct *d)
{
	if (d->cache != NULL)
		pfree(d->cache);
	dist_free_table(d);
	if (d->spill != NULL)
		sift_spill_free(d->spill);
	if (d->count != NULL)
		pfree(d->count);
	if (d->value_slots != NULL)
		pfree(d->value_slots);
	if (d->scratch != NULL)
		pfree(d->scratch);
	pfree(d);
}

void
sift_distinct_add_dkey(SiftDistinct *d, uint32 slot, const SiftDistinctKey *k)
{
	dist_add_hashed(d, slot, k->buf, k->len);
}
