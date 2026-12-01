/*
 * agg/distinct/distinct.c - the exact COUNT(DISTINCT) set (agg/distinct/distinct.h).
 */
#include "postgres.h"

#include "miscadmin.h"
#include "catalog/pg_type_d.h"
#include "utils/memutils.h"
#include "utils/fmgrprotos.h"
#include "utils/uuid.h"

#include "agg/dictseen.h"
#include "agg/distinct/distinct.h"
#include "agg/spill.h"

#define DIST_NO_PART		UINT32_MAX
#define DIST_MIN_CAP		256
#define DIST_MAX_CHUNK		(64 * 1024)
#define DIST_MIN_CHUNK		1024
#define DIST_MIN_BUDGET		(32 * 1024)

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
	uint32		size;
	uint32		used;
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
	uint32		resident;
	bool		by_group;		/* the partitions are those of the groups: a grouped set whose table held several groups when it first spilled */
	uint8	   *scratch;
	uint32		scratch_cap;
	bool		finished;
	SiftDistinctGroupEmit emit;	/* a grouped set: the keys are [plen][prefix][value] and the counts go to emit */
	void	   *emit_arg;
	uint32		value_slots;	/* the slots whose keys go to value_visit when the set is finished */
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

/* MEM[MEM-AGG-08]: SiftDistinct budget accounting (table, arena, counts, the partition files of the spill set at 8KB a BufFile, and the spill scratch; was without the last two) */
static uint64
dist_bytes(const SiftDistinct *d)
{
	return (uint64) d->cap * sizeof(DistEntry) + d->arena_bytes + (uint64) d->ncount * sizeof(uint64) +
		(d->spill != NULL ? (uint64) sift_spill_nparts_of(d->spill) * 8192 : 0) + d->scratch_cap;
}

static void
dist_note_peak(SiftDistinct *d)
{
	d->st.peak_bytes = Max(d->st.peak_bytes, dist_bytes(d));
}

static uint64
dist_hash(const SiftDistinct *d, uint32 slot, const void *key, uint32 len)
{
	uint64		h = hash_bytes_extended((const unsigned char *) key, (int) len, d->level);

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

SiftDistinct *
sift_distinct_create_grouped(MemoryContext cx, uint64 budget_bytes, SiftDistinctGroupEmit emit, void *emit_arg)
{
	SiftDistinct *d = dist_new(cx, 0, budget_bytes);

	d->emit = emit;
	d->emit_arg = emit_arg;
	return d;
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

static uint32
dist_chunk_alloc_size(const SiftDistinct *d, uint32 len)
{
	return Max(d->chunk_size, (uint32) sizeof(DistChunk) + len);
}

static const uint8 *
dist_arena_copy(SiftDistinct *d, const void *key, uint32 len)
{
	DistChunk  *c = d->chunks;
	uint8	   *dst;

	if (c == NULL || c->size - c->used < len)
	{
		uint32		sz = dist_chunk_alloc_size(d, len);

		c = MemoryContextAlloc(d->cx, sz);
		c->size = sz - (uint32) sizeof(DistChunk);
		c->used = 0;
		c->next = d->chunks;
		d->chunks = c;
		d->arena_bytes += sz;
	}
	dst = c->data + c->used;
	if (len > 0)
		memcpy(dst, key, len);
	c->used += len;
	return dst;
}

static void
dist_count_grow(SiftDistinct *d, uint32 slot)
{
	Size			ncap = Max(Max(d->ncount * 2, (Size) slot + 1), 64);
	uint64	   *n = MemoryContextAllocExtended(d->cx, sizeof(uint64) * ncap, MCXT_ALLOC_HUGE | MCXT_ALLOC_ZERO);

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

/* A spilled record of at most DIST_PACK_MAX bytes is its slot and key without the zero bytes (the integers of a key are mostly zeros): its length, a bitmap of the bytes that are not zero, and those */
static uint32
dist_pack(uint8 *out, const uint8 *in, uint32 n)
{
	const uint32 m = (n + 7) / 8;
	uint32		o = 1 + m;

	out[0] = (uint8) n;
	memset(out + 1, 0, m);
	for (uint32 i = 0; i < n; i++)
		if (in[i] != 0)
		{
			out[1 + i / 8] |= (uint8) (1 << (i % 8));
			out[o++] = in[i];
		}
	return o;
}

/* The n bytes of the record of len bytes dist_pack made: in rec (DIST_PACK_MAX bytes), or where they are when it is whole */
static const uint8 *
dist_unpack(const uint8 *in, uint32 len, uint8 *rec, uint32 *n)
{
	uint32		o;

	if (in[0] == UINT8_MAX)
	{
		*n = len - 1;
		return in + 1;
	}
	*n = in[0];
	o = 1 + (*n + 7) / 8;
	memset(rec, 0, *n);
	for (uint32 i = 0; i < *n; i++)
		if (in[1 + i / 8] & (1 << (i % 8)))
			rec[i] = in[o++];
	return rec;
}

static void
dist_scratch(SiftDistinct *d, uint32 need)
{
	if (need > d->scratch_cap)
	{
		if (d->scratch != NULL)
			pfree(d->scratch);
		d->scratch_cap = Max(need, 256);
		d->scratch = MemoryContextAlloc(d->cx, d->scratch_cap);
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
	return sift_spill_part_of(hash_bytes_extended(key, (int) dist_group_bytes(key), d->level), sift_spill_nparts_of(d->spill));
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
			fullest = Max(fullest, ++keys[dist_group_part(d, d->tab[i].key)]);
	return fullest * nparts < 2 * d->nent;
}

/* The partitions the keys of a set that outgrew its budget go to: their buffers (8 KB each) take at most half the budget, and the more of them, the likelier a partition fits the budget when it is read back */
static uint32
dist_nparts(const SiftDistinct *d)
{
	uint32		n = SIFT_SPILL_MIN_PARTS;

	while (n < SIFT_SPILL_MAX_PARTS && (uint64) n * 2 * 2 * 8192 <= d->budget)
		n <<= 1;
	return n;
}

/* The record of a key: packed after its plain bytes, or, longer than DIST_PACK_MAX, kept whole after a byte of 255 */
static void
dist_put_spill(SiftDistinct *d, uint32 part, uint32 slot, const void *key, uint32 len)
{
	const uint32 n = len + (uint32) sizeof(uint32);
	uint8	   *rec;

	if ((uint64) n + 1 > MaxAllocSize)
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("a COUNT(DISTINCT) value is over 1 GB"),
						errdetail("A spilled value is written as one record."), errhint("Count shorter values.")));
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
	uint64		kept = 0;

	if (d->spill == NULL)
	{
		d->spill = sift_spill_create(d->cx, dist_nparts(d));
		d->by_group = d->emit != NULL && dist_groups_spread(d);
		d->resident = 0;
	}
	else
		d->resident = DIST_NO_PART;
	keep = d->resident;
	d->st.max_level = Max(d->st.max_level, d->level + 1);

	for (Size i = 0; i < oldcap; i++)
		if (old[i].key != NULL && dist_part(d, old[i].hash, old[i].key) == keep)
			kept++;
	d->tab = NULL;
	d->cap = 0;
	d->chunks = NULL;
	d->arena_bytes = 0;
	if (kept > 0)
	{
		Size			ncap = DIST_MIN_CAP;

		while ((uint64) ncap * 7 < kept * 10 + 10)
			ncap <<= 1;
		dist_tab_resize(d, ncap);
	}
	d->nent = 0;
	for (Size i = 0; i < oldcap; i++)
	{
		DistEntry  *e = &old[i];

		if (e->key == NULL)
			continue;
		if (dist_part(d, e->hash, e->key) == keep)
		{
			DistEntry	ne = *e;

			ne.key = dist_arena_copy(d, e->key, e->len);
			dist_tab_insert_raw(d->tab, d->cap, &ne);
			d->nent++;
		}
		else
		{
			dist_put_spill(d, dist_part(d, e->hash, e->key), e->slot, e->key, e->len);
			if (d->emit == NULL)
				d->count[e->slot]--;
		}
	}
	if (old != NULL)
		pfree(old);
	while (oldchunks != NULL)
	{
		DistChunk  *c = oldchunks;

		oldchunks = c->next;
		pfree(c);
	}
	dist_note_peak(d);
}

/* Makes room for one more key of len bytes; false: the row went to a partition file instead of the table */
static bool
dist_reserve(SiftDistinct *d, uint64 hash, uint32 slot, const void *key, uint32 len)
{
	for (;;)
	{
		bool		grow = d->cap == 0 || (d->nent + 1) * 10 > (uint64) d->cap * 7;
		bool		chunk = d->chunks == NULL || d->chunks->size - d->chunks->used < len;
		uint64		extra;

		if (!grow && !chunk)
			return true;
		extra = (grow ? (uint64) Max(d->cap * 2, DIST_MIN_CAP) * sizeof(DistEntry) : 0) + (chunk ? dist_chunk_alloc_size(d, len) : 0);
		if (d->level < SIFT_DISTINCT_MAX_LEVEL && d->nent > 0 && dist_bytes(d) + extra > d->budget)
		{
			uint32		part;

			dist_evict(d);
			part = dist_part(d, hash, key);
			if (part != d->resident)
			{
				dist_put_spill(d, part, slot, key, len);
				return false;
			}
			continue;
		}
		if (grow)
			dist_tab_resize(d, Max(d->cap * 2, DIST_MIN_CAP));
		if (chunk)
		{
			uint32		sz = dist_chunk_alloc_size(d, len);
			DistChunk  *c = MemoryContextAlloc(d->cx, sz);

			c->size = sz - (uint32) sizeof(DistChunk);
			c->used = 0;
			c->next = d->chunks;
			d->chunks = c;
			d->arena_bytes += sz;
		}
		dist_note_peak(d);
	}
}

/* The key with its hash h, which is the same for the same bytes whatever adds them to this set */
static void
dist_add_with(SiftDistinct *d, uint64 h, uint32 slot, const void *key, uint32 len)
{
	Size			i;
	DistEntry	e;

	SIFT_INVARIANT(!d->finished, "count distinct: row added after the set was finished");
	d->st.adds++;
	if (d->spill != NULL)
	{
		uint32		part = dist_part(d, h, key);

		if (part != d->resident)
		{
			dist_put_spill(d, part, slot, key, len);
			return;
		}
	}
	if (d->cap > 0)
	{
		for (i = h & (d->cap - 1); d->tab[i].key != NULL; i = (i + 1) & (d->cap - 1))
			if (d->tab[i].hash == h && d->tab[i].slot == slot && d->tab[i].len == len && (len == 0 || memcmp(d->tab[i].key, key, len) == 0))
				return;
	}
	if (!dist_reserve(d, h, slot, key, len))
		return;
	e.hash = h;
	e.key = dist_arena_copy(d, key, len);
	e.len = len;
	e.slot = slot;
	dist_tab_insert_raw(d->tab, d->cap, &e);
	d->nent++;
	if (d->emit != NULL)
		return;
	if (slot >= d->ncount)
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

void
sift_distinct_add_prehashed(SiftDistinct *d, uint32 slot, const void *key, uint32 len, uint64 hash)
{
	dist_add_with(d, hash, slot, key, len);
}

void
sift_distinct_foreach(const SiftDistinct *d, SiftDistinctVisit visit, void *arg)
{
	for (Size i = 0; i < d->cap; i++)
		if (d->tab[i].key != NULL)
			visit(arg, d->tab[i].slot, d->tab[i].key, d->tab[i].len);
}

void
sift_distinct_visit_values(SiftDistinct *d, uint32 slots, SiftDistinctVisit visit, void *arg)
{
	d->value_slots = slots;
	d->value_visit = visit;
	d->value_arg = arg;
}

void
sift_distinct_foreach_hashed(const SiftDistinct *d, SiftDistinctVisitHashed visit, void *arg)
{
	for (Size i = 0; i < d->cap; i++)
		if (d->tab[i].key != NULL)
			visit(arg, d->tab[i].slot, d->tab[i].key, d->tab[i].len, d->tab[i].hash);
}

void
sift_distinct_reset(SiftDistinct *d)
{
	if (d->spill != NULL)
		sift_spill_free(d->spill);
	d->spill = NULL;
	d->resident = DIST_NO_PART;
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
		if (s >= d->ncount)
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
		if (d->tab[k].key != NULL && (d->value_slots >> d->tab[k].slot) & 1)
			d->value_visit(d->value_arg, d->tab[k].slot, d->tab[k].key, d->tab[k].len);
}

void
sift_distinct_finish(SiftDistinct *d)
{
	uint8	   *buf = NULL;
	uint32		bufcap = 0;
	uint32		nparts;

	if (d->finished)
		return;
	d->finished = true;
	if (d->emit != NULL)
		dist_group_emit(d);
	if (d->value_slots != 0)
		dist_visit_values(d);
	if (d->spill == NULL)
		return;
	dist_free_table(d);
	nparts = sift_spill_nparts_of(d->spill);
	d->st.spilled_records = sift_spill_total_records(d->spill);
	d->st.spilled_bytes = sift_spill_total_bytes(d->spill);
	for (uint32 p = 0; p < nparts; p++)
	{
		SiftDistinct *c;
		uint64		tag;
		uint32		len;

		CHECK_FOR_INTERRUPTS();
		if (sift_spill_part_records(d->spill, p) == 0)
			continue;
		sift_spill_rewind(d->spill, p);
		c = dist_new(d->cx, d->level + 1, d->budget);
		c->emit = d->emit;
		c->emit_arg = d->emit_arg;
		c->value_slots = d->value_slots;
		c->value_visit = d->value_visit;
		c->value_arg = d->value_arg;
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

uint32
sift_distinct_nslots(const SiftDistinct *d)
{
	return d->ncount;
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
	dist_free_table(d);
	if (d->spill != NULL)
		sift_spill_free(d->spill);
	if (d->count != NULL)
		pfree(d->count);
	if (d->scratch != NULL)
		pfree(d->scratch);
	pfree(d);
}

void
sift_dkey_init(SiftDistinctKey *k, MemoryContext cx)
{
	sift_bytes_init(k, cx);
}

void
sift_dkey_reset(SiftDistinctKey *k)
{
	sift_bytes_reset(k);
}

void
sift_dkey_free(SiftDistinctKey *k)
{
	sift_bytes_free(k);
}

void
sift_dkey_null(SiftDistinctKey *k)
{
	sift_bytes_put1(k, 0);
}

void
sift_dkey_i64(SiftDistinctKey *k, int64 v)
{
	sift_bytes_put1(k, 1);
	sift_bytes_put(k, &v, sizeof(v));
}

void
sift_dkey_f64(SiftDistinctKey *k, double v)
{
	int64		bits;

	if (v != v)
		bits = INT64_C(0x7FF8000000000000);
	else if (v == 0)
		bits = 0;
	else
		memcpy(&bits, &v, sizeof(bits));
	sift_dkey_i64(k, bits);
}

void
sift_dkey_bytes(SiftDistinctKey *k, const void *p, uint32 len)
{
	sift_bytes_put1(k, 2);
	sift_bytes_put(k, &len, sizeof(len));
	sift_bytes_put(k, p, len);
}

void
sift_dkey_uuid(SiftDistinctKey *k, const SiftUuid16 *u)
{
	sift_bytes_put1(k, 1);
	sift_bytes_put(k, u, sizeof(*u));
}

bool
sift_dkey_datum_type(Oid typid)
{
	return typid == NUMERICOID || typid == UUIDOID;
}

void
sift_dkey_datum(SiftDistinctKey *k, Oid typid, Datum d)
{
	bytea	   *wire;

	if (typid == UUIDOID)
	{
		sift_dkey_uuid(k, (const SiftUuid16 *) DatumGetUUIDP(d));
		return;
	}
	SIFT_INVARIANT(typid == NUMERICOID, "count distinct: a key from a datum of type %u", typid);
	wire = DatumGetByteaP(DirectFunctionCall1(numeric_send, d));
	/* Numeric's wire header has ndigits, weight, sign and display scale. */
	memset(VARDATA(wire) + 6, 0, sizeof(uint16));
	sift_dkey_bytes(k, VARDATA(wire), VARSIZE(wire) - VARHDRSZ);
	pfree(wire);
}

void
sift_dkey_group(SiftDistinctKey *k, const void *prefix, uint32 plen)
{
	sift_bytes_reset(k);
	sift_bytes_put(k, &plen, sizeof(plen));
	sift_bytes_put(k, prefix, plen);
}

void
sift_dkey_vec(SiftDistinctKey *k, const SiftVec *v, uint32 row, const char *slab)
{
	if (!sift_vec_valid_at(v, row))
	{
		sift_dkey_null(k);
		return;
	}
	switch (v->type)
	{
		case SVEC_I32:
			sift_dkey_i64(k, ((const int32 *) v->data)[row]);
			break;
		case SVEC_BOOL:
			sift_dkey_i64(k, ((const uint8 *) v->data)[row]);
			break;
		case SVEC_I64:
		case SVEC_NUM64:
			sift_dkey_i64(k, ((const int64 *) v->data)[row]);
			break;
		case SVEC_F64:
			sift_dkey_f64(k, ((const double *) v->data)[row]);
			break;
		case SVEC_UUID:
			sift_dkey_uuid(k, &((const SiftUuid16 *) v->data)[row]);
			break;
		case SVEC_DICT32:
			{
				const SiftDictSrc *ds = v->dict;
				const uint32 c = ((const uint32 *) v->data)[row];

				sift_dkey_bytes(k, ds->bytes + ds->off[c], ds->off[c + 1] - ds->off[c]);
			}
			break;
		case SVEC_STRVIEW:
			{
				const SiftStrView *s = &((const SiftStrView *) v->data)[row];

				sift_dkey_bytes(k, s->len <= 12 ? (const void *) s->prefix : slab != NULL ? (const void *) (slab + s->u.offset) : (const void *) s->u.ptr, s->len);
			}
			break;
		case SVEC_DATUM:
			sift_dkey_datum(k, v->typid, ((const Datum *) v->data)[row]);
			break;
		default:
			SIFT_INVARIANT(false, "count distinct: a key from a vector of type %d", (int) v->type);
	}
}

void
sift_distinct_add_dkey(SiftDistinct *d, uint32 slot, const SiftDistinctKey *k)
{
	dist_add_hashed(d, slot, k->buf, k->len);
}

static inline uint32
dist_slot(const uint32 *gid, uint32 base, uint32 r)
{
	return base + (gid != NULL ? gid[r] : 0);
}

void
sift_distinct_add_i64(SiftDistinct *d, const SiftBatchSel *bs, const uint32 *gid, uint32 slot_base, const SiftVec *v)
{
	const int64 *x = v->data;
	SiftBatchIter it;
	uint32		r;

	sift_batch_iter_init(&it, bs);
	while (sift_batch_iter_next(&it, &r))
		if (sift_vec_valid_at(v, r))
			sift_distinct_add_u64(d, dist_slot(gid, slot_base, r), (uint64) x[r]);
}

void
sift_distinct_add_i32(SiftDistinct *d, const SiftBatchSel *bs, const uint32 *gid, uint32 slot_base, const SiftVec *v)
{
	const int32 *x = v->data;
	SiftBatchIter it;
	uint32		r;

	sift_batch_iter_init(&it, bs);
	while (sift_batch_iter_next(&it, &r))
		if (sift_vec_valid_at(v, r))
			sift_distinct_add_u64(d, dist_slot(gid, slot_base, r), (uint64) (int64) x[r]);
}

void
sift_distinct_add_uuid(SiftDistinct *d, const SiftBatchSel *bs, const uint32 *gid, uint32 slot_base, const SiftVec *v)
{
	const SiftUuid16 *x = v->data;
	SiftBatchIter it;
	uint32		r;

	sift_batch_iter_init(&it, bs);
	while (sift_batch_iter_next(&it, &r))
		if (sift_vec_valid_at(v, r))
			sift_distinct_add(d, dist_slot(gid, slot_base, r), &x[r], sizeof(SiftUuid16));
}

void
sift_distinct_add_str(SiftDistinct *d, const SiftBatchSel *bs, const uint32 *gid, uint32 slot_base, const SiftVec *v, const char *slab)
{
	const SiftStrView *x = v->data;
	SiftBatchIter it;
	uint32		r;

	sift_batch_iter_init(&it, bs);
	while (sift_batch_iter_next(&it, &r))
	{
		const SiftStrView *s = &x[r];
		const void *bytes;

		if (!sift_vec_valid_at(v, r))
			continue;
		if (s->len <= 12)
			bytes = s->prefix;
		else
			bytes = slab != NULL ? slab + s->u.offset : (const void *) s->u.ptr;
		sift_distinct_add(d, dist_slot(gid, slot_base, r), bytes, s->len);
	}
}
