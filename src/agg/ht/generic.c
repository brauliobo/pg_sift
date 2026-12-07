/*
 * agg/ht/generic.c - the interner of the group keys of a type with no bytewise equality (agg/ht/generic.h).
 */
/* check-memory: allow-allocs every array here follows the distinct values of one key column of one statement, which the memory of the group table accounts for (sift_genkey_bytes) */
#include "postgres.h"

#include "access/detoast.h"
#include "access/hash.h"
#include "catalog/pg_type_d.h"
#include "fmgr.h"
#include "utils/datum.h"
#include "utils/lsyscache.h"
#include "utils/typcache.h"

#include "agg/ht/generic.h"
#include "core/memtrack.h"

#define GEN_FIRST_TABLE	64

struct SiftGenKey
{
	Oid			typid;
	Oid			collid;
	int16		typlen;
	bool		typbyval;
	bool		by_image;		/* the type has no hash function and equal values are equal bytes: the hash is the one of the bytes */
	FmgrInfo	hash_fn;
	FmgrInfo	eq_fn;
	FmgrInfo	cmp_fn;
	MemoryContext cx;
	MemoryContext vcx;			/* the copies of the values: reset with the interner */
	uint32		count;
	uint32		cap;			/* entries vals and hashes have room for */
	Datum	   *vals;			/* the value of code c is vals[c - 1] */
	uint32	   *hashes;
	uint32		slots;			/* a power of 2 */
	uint32	   *tab;			/* the code at each slot, 0 for an empty one */
	uint64		value_bytes;
};

static TypeCacheEntry *
type_entry(Oid typid)
{
	return lookup_type_cache(typid, TYPECACHE_HASH_PROC_FINFO | TYPECACHE_EQ_OPR_FINFO | TYPECACHE_CMP_PROC_FINFO);
}

/* money, bit and bit varying have a btree operator class and no hash one; their equal values are equal bytes (a bit string keeps the unused bits of its last byte zero) */
static bool
image_equality(Oid typid)
{
	return typid == CASHOID || typid == BITOID || typid == VARBITOID;
}

bool
sift_genkey_supported(Oid typid)
{
	const TypeCacheEntry *te = type_entry(typid);

	return OidIsValid(te->eq_opr) && (OidIsValid(te->hash_proc) || image_equality(typid));
}

SiftGenKey *
sift_genkey_new(MemoryContext cx, Oid typid, Oid collid)
{
	TypeCacheEntry *te = type_entry(typid);
	SiftGenKey *k = MemoryContextAllocZero(cx, sizeof(SiftGenKey));

	Assert(OidIsValid(te->eq_opr));
	k->by_image = !OidIsValid(te->hash_proc);
	k->typid = typid;
	k->collid = collid;
	k->typlen = te->typlen;
	k->typbyval = te->typbyval;
	k->cx = cx;
	k->vcx = sift_mem_allocset_create(cx, "sift generic key values");
	fmgr_info_copy(&k->hash_fn, &te->hash_proc_finfo, cx);
	fmgr_info_copy(&k->eq_fn, &te->eq_opr_finfo, cx);
	if (OidIsValid(te->cmp_proc))
		fmgr_info_copy(&k->cmp_fn, &te->cmp_proc_finfo, cx);
	k->slots = GEN_FIRST_TABLE;
	k->tab = MemoryContextAllocZero(cx, k->slots * sizeof(uint32));
	return k;
}

void
sift_genkey_presize(SiftGenKey *k, uint32 n)
{
	uint32		slots = k->slots;
	uint32		cap;

	if (k->count > 0)
		return;
	n = Min(n, (uint32) 65536);
	while (slots < 65536 && (uint64) n * 2 > slots)
		slots <<= 1;
	if (slots > k->slots)
	{
		uint32	   *ntab = MemoryContextAllocExtended(k->cx, (Size) slots * sizeof(uint32), MCXT_ALLOC_HUGE | MCXT_ALLOC_ZERO);

		pfree(k->tab);
		k->slots = slots;
		k->tab = ntab;
	}
	cap = Min(n, (uint32) 65536);
	if (k->vals == NULL && cap > GEN_FIRST_TABLE)
	{
		k->cap = cap;
		k->vals = MemoryContextAllocExtended(k->cx, (Size) cap * sizeof(Datum), MCXT_ALLOC_HUGE);
		k->hashes = MemoryContextAllocExtended(k->cx, (Size) cap * sizeof(uint32), MCXT_ALLOC_HUGE);
	}
}

static uint32
value_hash(SiftGenKey *k, Datum value)
{
	if (k->by_image && k->typbyval)
		return DatumGetUInt32(hash_bytes((const unsigned char *) &value, k->typlen));
	if (k->by_image)
		return DatumGetUInt32(hash_bytes((const unsigned char *) VARDATA_ANY(DatumGetPointer(value)), VARSIZE_ANY_EXHDR(DatumGetPointer(value))));
	return DatumGetUInt32(FunctionCall1Coll(&k->hash_fn, k->collid, value));
}

bool
sift_genkey_equal(SiftGenKey *k, Datum a, Datum b)
{
	return DatumGetBool(FunctionCall2Coll(&k->eq_fn, k->collid, a, b));
}

static inline uint32
slot_of(uint32 hash, uint32 slots)
{
	hash ^= hash >> 16;
	hash *= 0x85ebca6bU;
	hash ^= hash >> 13;
	return hash & (slots - 1);
}

static void
grow_table(SiftGenKey *k)
{
	uint32		slots;
	uint32	   *tab;

	if (k->slots > PG_UINT32_MAX / 2)
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
						errmsg("an aggregate key column has more distinct values than one interner holds"),
						errhint("Group by fewer keys, or run the statement with sift.enable_agg = off.")));
	slots = k->slots * 2;
	tab = MemoryContextAllocExtended(k->cx, slots * sizeof(uint32), MCXT_ALLOC_HUGE | MCXT_ALLOC_ZERO);

	for (uint32 c = 1; c <= k->count; c++)
	{
		uint32		at = slot_of(k->hashes[c - 1], slots);

		while (tab[at] != 0)
			at = (at + 1) & (slots - 1);
		tab[at] = c;
	}
	pfree(k->tab);
	k->tab = tab;
	k->slots = slots;
}

static void
grow_values(SiftGenKey *k)
{
	uint32		cap;

	if (k->cap > PG_UINT32_MAX / 2)
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
						errmsg("an aggregate key column has more distinct values than one interner holds"),
						errhint("Group by fewer keys, or run the statement with sift.enable_agg = off.")));
	cap = Max(k->cap * 2, GEN_FIRST_TABLE);

	if (k->vals == NULL)
	{
		k->vals = MemoryContextAllocExtended(k->cx, cap * sizeof(Datum), MCXT_ALLOC_HUGE);
		k->hashes = MemoryContextAllocExtended(k->cx, cap * sizeof(uint32), MCXT_ALLOC_HUGE);
	}
	else
	{
		k->vals = repalloc_extended(k->vals, cap * sizeof(Datum), MCXT_ALLOC_HUGE);
		k->hashes = repalloc_extended(k->hashes, cap * sizeof(uint32), MCXT_ALLOC_HUGE);
	}
	k->cap = cap;
}

static uint32
genkey_find_slot(SiftGenKey *k, Datum value, uint32 hash, uint32 *at_out)
{
	uint32		at = slot_of(hash, k->slots);

	for (uint32 c = k->tab[at]; c != 0; c = k->tab[at])
	{
		if (k->hashes[c - 1] == hash && sift_genkey_equal(k, k->vals[c - 1], value))
			return c;
		at = (at + 1) & (k->slots - 1);
	}
	*at_out = at;
	return 0;
}

uint32
sift_genkey_find(SiftGenKey *k, Datum value)
{
	uint32		at;

	return genkey_find_slot(k, value, value_hash(k, value), &at);
}

uint32
sift_genkey_value_hash(SiftGenKey *k, Datum value)
{
	return value_hash(k, value);
}

uint32
sift_genkey_intern(SiftGenKey *k, Datum value)
{
	const uint32 hash = value_hash(k, value);
	uint32		at;
	uint32		found;
	MemoryContext old;

	if ((found = genkey_find_slot(k, value, hash, &at)) != 0)
		return found;
	if (k->count == k->cap)
		grow_values(k);
	old = MemoryContextSwitchTo(k->vcx);
	k->vals[k->count] = datumCopy(value, k->typbyval, k->typlen);
	MemoryContextSwitchTo(old);
	k->hashes[k->count] = hash;
	k->value_bytes += k->typbyval ? 0 :
		(k->typlen == -1 && !VARATT_IS_EXTERNAL(DatumGetPointer(k->vals[k->count]))) ?
		VARSIZE_ANY(DatumGetPointer(k->vals[k->count])) :
		datumGetSize(k->vals[k->count], k->typbyval, k->typlen);
	k->tab[at] = ++k->count;
	if ((uint64) k->count * 2 > k->slots)
		grow_table(k);
	return k->count;
}

Datum
sift_genkey_datum(const SiftGenKey *k, uint32 code)
{
	Assert(code >= 1 && code <= k->count);
	return k->vals[code - 1];
}

uint32
sift_genkey_code_hash(const SiftGenKey *k, uint32 code)
{
	Assert(code >= 1 && code <= k->count);
	return k->hashes[code - 1];
}

void
sift_genkey_reset(SiftGenKey *k)
{
	MemoryContextReset(k->vcx);
	if (k->vals != NULL)
	{
		pfree(k->vals);
		pfree(k->hashes);
	}
	pfree(k->tab);
	k->vals = NULL;
	k->hashes = NULL;
	k->count = k->cap = 0;
	k->value_bytes = 0;
	k->slots = GEN_FIRST_TABLE;
	k->tab = MemoryContextAllocZero(k->cx, k->slots * sizeof(uint32));
}

uint64
sift_genkey_bytes(const SiftGenKey *k)
{
	return k->value_bytes + (uint64) k->cap * (sizeof(Datum) + sizeof(uint32)) + (uint64) k->slots * sizeof(uint32);
}

void
sift_genkey_free(SiftGenKey *k)
{
	MemoryContextDelete(k->vcx);
	if (k->vals != NULL)
	{
		pfree(k->vals);
		pfree(k->hashes);
	}
	pfree(k->tab);
	pfree(k);
}
