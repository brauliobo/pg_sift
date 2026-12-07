/*
 * agg/ht/rawkey.c - the codes of a generic key by the bytes of its native values (agg/ht/rawkey.h).
 */
/* check-memory: allow-allocs every array here follows the distinct byte strings of one key column of one statement, which the memory of the group table accounts for (sift_agg_genkeys_bytes) */
#include "postgres.h"

#include "common/hashfn.h"

#include "agg/ht/rawkey.h"

#define RAW_FIRST_TABLE	64
#define RAW_INLINE		8

/* a byte string of at most RAW_INLINE bytes is kept in at, a longer one at the offset at of the arena */
typedef struct RawEntry
{
	uint64		at;
	uint32		len;
	uint32		hash;
	uint32		code;
} RawEntry;

struct SiftRawKeys
{
	MemoryContext cx;
	uint32		count;
	uint32		cap;
	uint32		slots;			/* a power of 2 */
	uint32	   *tab;			/* the entry at each slot plus one, 0 for an empty one */
	RawEntry   *ent;
	char	   *bytes;
	uint64		nbytes;
	uint64		bytes_cap;
};

SiftRawKeys *
sift_rawkeys_new(MemoryContext cx)
{
	SiftRawKeys *m = MemoryContextAllocZero(cx, sizeof(SiftRawKeys));

	m->cx = cx;
	m->slots = RAW_FIRST_TABLE;
	m->tab = MemoryContextAllocZero(cx, m->slots * sizeof(uint32));
	return m;
}

void
sift_rawkeys_presize(SiftRawKeys *m, uint32 n)
{
	uint32		slots = m->slots;
	uint32		cap;

	if (m->count > 0)
		return;
	n = Min(n, (uint32) 65536);
	while (slots < 65536 && (uint64) n * 2 > slots)
		slots <<= 1;
	if (slots > m->slots)
	{
		uint32	   *ntab = MemoryContextAllocExtended(m->cx, (Size) slots * sizeof(uint32), MCXT_ALLOC_HUGE | MCXT_ALLOC_ZERO);

		pfree(m->tab);
		m->slots = slots;
		m->tab = ntab;
	}
	cap = Min(n, (uint32) 65536);
	if (m->ent == NULL && cap > RAW_FIRST_TABLE)
	{
		m->cap = cap;
		m->ent = MemoryContextAllocExtended(m->cx, (Size) cap * sizeof(RawEntry), MCXT_ALLOC_HUGE);
	}
}

static inline uint64
raw_mix64(uint64 x)
{
	x ^= x >> 33;
	x *= UINT64CONST(0xff51afd7ed558ccd);
	x ^= x >> 33;
	x *= UINT64CONST(0xc4ceb9fe1a85ec53);
	return x ^ (x >> 33);
}

static inline uint32
raw_hash(const void *p, uint32 len)
{
	uint64		a = 0;
	uint64		b = 0;

	if (len > 16)
		return hash_bytes(p, (int) len);
	memcpy(&a, p, Min(len, 8));
	if (len > 8)
		memcpy(&b, (const char *) p + 8, len - 8);
	return (uint32) raw_mix64(a ^ raw_mix64(b ^ len));
}

static inline const void *
raw_entry_bytes(const SiftRawKeys *m, const RawEntry *e)
{
	return e->len <= RAW_INLINE ? (const void *) &e->at : (const void *) (m->bytes + e->at);
}

static void
raw_too_many(void)
{
	ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
					errmsg("an aggregate key column has more distinct values than one interner holds"),
					errhint("Group by fewer keys, or run the statement with sift.enable_agg = off.")));
}

static void
raw_grow_table(SiftRawKeys *m)
{
	const uint32 slots = m->slots * 2;
	uint32	   *tab;

	if (m->slots > PG_UINT32_MAX / 2)
		raw_too_many();
	tab = MemoryContextAllocExtended(m->cx, slots * sizeof(uint32), MCXT_ALLOC_HUGE | MCXT_ALLOC_ZERO);
	for (uint32 e = 0; e < m->count; e++)
	{
		uint32		at = m->ent[e].hash & (slots - 1);

		while (tab[at] != 0)
			at = (at + 1) & (slots - 1);
		tab[at] = e + 1;
	}
	pfree(m->tab);
	m->tab = tab;
	m->slots = slots;
}

static void
raw_grow_entries(SiftRawKeys *m)
{
	if (m->cap > PG_UINT32_MAX / 2)
		raw_too_many();
	m->cap = Max(m->cap * 2, RAW_FIRST_TABLE);
	m->ent = m->ent == NULL ? MemoryContextAllocExtended(m->cx, m->cap * sizeof(RawEntry), MCXT_ALLOC_HUGE)
		: repalloc_extended(m->ent, m->cap * sizeof(RawEntry), MCXT_ALLOC_HUGE);
}

static uint64
raw_keep_bytes(SiftRawKeys *m, const void *p, uint32 len)
{
	const uint64 at = m->nbytes;

	if (m->nbytes + len > m->bytes_cap)
	{
		m->bytes_cap = Max(m->bytes_cap * 2, m->nbytes + len + 1024);
		m->bytes = m->bytes == NULL ? MemoryContextAllocExtended(m->cx, m->bytes_cap, MCXT_ALLOC_HUGE)
			: repalloc_extended(m->bytes, m->bytes_cap, MCXT_ALLOC_HUGE);
	}
	memcpy(m->bytes + at, p, len);
	m->nbytes += len;
	return at;
}

uint32 *
sift_rawkeys_code(SiftRawKeys *m, const void *p, uint32 len)
{
	const uint32 hash = raw_hash(p, len);
	uint32		at = hash & (m->slots - 1);
	RawEntry   *e;

	for (uint32 i = m->tab[at]; i != 0; i = m->tab[at])
	{
		e = &m->ent[i - 1];
		if (e->hash == hash && e->len == len && memcmp(raw_entry_bytes(m, e), p, len) == 0)
			return &e->code;
		at = (at + 1) & (m->slots - 1);
	}
	if (m->count == m->cap)
		raw_grow_entries(m);
	e = &m->ent[m->count];
	*e = (RawEntry) {.len = len,.hash = hash};
	if (len <= RAW_INLINE)
		memcpy(&e->at, p, len);
	else
		e->at = raw_keep_bytes(m, p, len);
	m->tab[at] = ++m->count;
	if ((uint64) m->count * 2 > m->slots)
		raw_grow_table(m);
	return &m->ent[m->count - 1].code;
}

uint64
sift_rawkeys_bytes(const SiftRawKeys *m)
{
	return m->bytes_cap + (uint64) m->cap * sizeof(RawEntry) + (uint64) m->slots * sizeof(uint32);
}

static void
raw_release(SiftRawKeys *m)
{
	if (m->ent != NULL)
		pfree(m->ent);
	if (m->bytes != NULL)
		pfree(m->bytes);
	pfree(m->tab);
}

void
sift_rawkeys_reset(SiftRawKeys *m)
{
	raw_release(m);
	*m = (SiftRawKeys) {.cx = m->cx,.slots = RAW_FIRST_TABLE};
	m->tab = MemoryContextAllocZero(m->cx, m->slots * sizeof(uint32));
}

void
sift_rawkeys_free(SiftRawKeys *m)
{
	raw_release(m);
	pfree(m);
}
