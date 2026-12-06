/*
 * table/f2/lock/ovf.c - see f2_lock_ovf.h.
 *
 * The area is made by the first stripe that fills, pinned, and lives as long as the server: the entries of a prepared transaction outlive its backend. A backend maps it the first time it locks
 * a row once it exists, and keeps the mapping until it exits.
 *
 * A stripe with a single overflow chunk stores a plain SiftRowLockChunk at hdr[si].overflow. Once it approaches a second chunk, hdr[si].overflow promotes to an 8 KB OvfRoot holding a packed
 * array of chunk pointers (inline + 8 KB directory pages) and a resizable power-of-two array of 8 KB open-addressing hash pages so lookup, reset, and removal stay O(1) under stripe LWLock.
 * Every structure is an 8 KB block taken one spare at a time before locking the stripe, and every block returns to the area when the stripe drains.
 */
#include "postgres.h"

#include "access/xact.h"
#include "storage/lwlock.h"
#include "utils/memutils.h"
#include "utils/resowner.h"

#include "core/shm/dsmreg.h"
#include "core/cachebudget.h"
#include "core/compat.h"
#include "table/f2/lock/esc.h"
#include "table/f2/lock/ovf.h"

#define OVF_ROOT_MAGIC			0x524C4F56U
#define OVF_HPAGE_SHIFT			11
#define OVF_HPAGE_CAP			(1U << OVF_HPAGE_SHIFT)
#define OVF_HPAGE_MASK			(OVF_HPAGE_CAP - 1)
#define OVF_DIR_CAP				1024U
#define OVF_ROOT_HASH_PAGES		512U
#define OVF_ROOT_INLINE_CHUNKS	256U
#define OVF_ROOT_DIR_PAGES		248U

/* Occupied hash slot: (chunk_id << 14) | (tag << 6) | (entry_idx + 1). Low 6 bits are 1..63, never 0. */
#define OVF_SLOT_EMPTY			0U
#define OVF_SLOT_TOMB			64U
#define OVF_SLOT_PACK(cid, tg, idx)	(((uint32) (cid) << 14) | ((uint32) (tg) << 6) | (uint32) ((idx) + 1))
#define OVF_SLOT_CID(s)			((s) >> 14)
#define OVF_SLOT_TAG(s)			(((s) >> 6) & 0xFFU)
#define OVF_SLOT_IDX(s)			(((s) & 0x3FU) - 1U)

typedef struct OvfHashPage
{
	uint32		slots[OVF_HPAGE_CAP];
} OvfHashPage;

typedef struct OvfChunkDirPage
{
	dsa_pointer chunks[OVF_DIR_CAP];
} OvfChunkDirPage;

typedef struct OvfRoot
{
	dsa_pointer free_next;		/* offset 0: matches SiftRowLockChunk.next for emptied list */
	uint32		magic;			/* offset 8: OVF_ROOT_MAGIC (> SIFT_ROWLOCK_CHUNK_ENTRIES) */
	uint32		nchunks;
	uint32		nentries;
	uint32		nhash_pages;
	uint32		nalloc_hash;
	uint32		nused;
	uint32		ntomb;
	uint32		ndir_pages;
	uint32		hash_full;		/* fallback flag if single-stripe entries ever exceed 1M hash slots */
	uint32		_pad[5];
	dsa_pointer hash_pages[OVF_ROOT_HASH_PAGES];
	dsa_pointer chunks[OVF_ROOT_INLINE_CHUNKS];
	dsa_pointer chunk_dirs[OVF_ROOT_DIR_PAGES];
} OvfRoot;

StaticAssertDecl(sizeof(OvfHashPage) == sizeof(SiftRowLockChunk), "OvfHashPage must fit one spare chunk");
StaticAssertDecl(sizeof(OvfChunkDirPage) == sizeof(SiftRowLockChunk), "OvfChunkDirPage must fit one spare chunk");
StaticAssertDecl(sizeof(OvfRoot) == sizeof(SiftRowLockChunk), "OvfRoot must fit one spare chunk");
StaticAssertDecl(offsetof(OvfRoot, magic) == offsetof(SiftRowLockChunk, n), "OvfRoot.magic must overlay SiftRowLockChunk.n");

SIFT_BACKEND_LOCAL dsa_area *area = NULL;
SIFT_BACKEND_LOCAL dsa_pointer emptied = InvalidDsaPointer;	/* the blocks removes emptied under the stripe lock, linked at offset 0 */
SIFT_BACKEND_LOCAL dsa_pointer spare = InvalidDsaPointer;	/* the block a request took for a full stripe before it locked it */
SIFT_BACKEND_LOCAL SiftRowLockTable *owner = NULL;	/* the table of the area */

static dsa_handle
handle_of(SiftRowLockTable *t)
{
	return pg_atomic_read_membarrier_u32(&t->area_handle);
}

void
sift_rowlock_table_init(SiftRowLockTable *t, int tranche)
{
	memset(t, 0, sizeof(*t));
	for (int i = 0; i < SIFT_ROWLOCK_PARTITIONS; i++)
	{
		LWLockInitialize(&t->hdr[i].lock, tranche);
		LWLockInitialize(&t->grow_lock[i], tranche);
		pg_atomic_init_u32(&t->hdr[i].total_n, 0);
		pg_atomic_init_u64(&t->kept[i], 0);
		t->hdr[i].overflow = InvalidDsaPointer;
	}
	LWLockInitialize(&t->area_lock, tranche);
	pg_atomic_init_u32(&t->area_handle, DSA_HANDLE_INVALID);
	pg_atomic_init_u32(&t->chunks_out, 0);
}

/* The area made or attached, with the attempt in a resource owner of its own (the descriptor that a failed one leaves is released here); NULL where the system has no dynamic shared memory for it */
static dsa_area *
area_try(SiftRowLockTable *t, bool make)
{
	MemoryContext cx = CurrentMemoryContext;
	ResourceOwner res = CurrentResourceOwner,
				attempt = ResourceOwnerCreate(res, "sift row lock area");
	dsa_area   *a = NULL;
	uint32		holdoff = InterruptHoldoffCount;

	CurrentResourceOwner = attempt;
	PG_TRY();
	{
#ifdef SIFT_TESTING
		if (make && sift_test_dsm_fail != NULL && strstr(sift_test_dsm_fail, "sift_rowlock_area") != NULL)
			ereport(ERROR, (errcode(ERRCODE_INSUFFICIENT_RESOURCES), errmsg("could not create the area of the row lock chunks (test)")));
		if (!make && sift_test_dsm_fail != NULL && strstr(sift_test_dsm_fail, "sift_rowlock_attach") != NULL)
			ereport(ERROR, (errcode(ERRCODE_INSUFFICIENT_RESOURCES), errmsg("could not attach the area of the row lock chunks (test)")));
#endif
		/* MEM[MEM-SHM-16]: DSM-backed dsa_create for the row lock entries of the stripes that are full (8 KB chunks, freed when empty) */
		a = make ? dsa_create(t->area_lock.tranche) : dsa_attach(handle_of(t));
		if (make)
			dsa_pin(a);
		dsa_pin_mapping(a);
	}
	PG_CATCH();
	{
		ErrorData  *e;

		MemoryContextSwitchTo(cx);
		e = CopyErrorData();
		if (ERRCODE_TO_CATEGORY(e->sqlerrcode) != ERRCODE_INSUFFICIENT_RESOURCES)
		{
			FreeErrorData(e);
			PG_RE_THROW();
		}
		FlushErrorState();
		InterruptHoldoffCount = holdoff;
		ResourceOwnerRelease(attempt, RESOURCE_RELEASE_BEFORE_LOCKS, false, false);
		FreeErrorData(e);
		a = NULL;
	}
	PG_END_TRY();
	CurrentResourceOwner = res;
	ResourceOwnerDelete(attempt);
	return a;
}

SIFT_BACKEND_LOCAL MemoryContext area_cx;

/* The one area of the table, mapped for the life of the backend: made here when create and nobody has made it. NULL only where create and the server has no memory for it: the caller then keeps the lock in the lock manager of PostgreSQL */
static dsa_area *
area_of(SiftRowLockTable *t, bool create)
{
	MemoryContext old;

	owner = t;
	if (area != NULL)
		return area;
	/* MEM[MEM-SHM-16]: the descriptor of the area of the row lock chunks, one for each backend that locks rows, kept until it exits */
	if (area_cx == NULL)
		area_cx = sift_cache_create_context("sift cache row lock area");
	old = MemoryContextSwitchTo(area_cx);
	PG_TRY();
	{
		if (create && handle_of(t) == DSA_HANDLE_INVALID)
		{
			LWLockAcquire(&t->area_lock, LW_EXCLUSIVE);
			if (handle_of(t) == DSA_HANDLE_INVALID && (area = area_try(t, true)) != NULL)
				pg_atomic_write_membarrier_u32(&t->area_handle, dsa_get_handle(area));
			LWLockRelease(&t->area_lock);
		}
		if (area == NULL && handle_of(t) != DSA_HANDLE_INVALID)
		{
#ifdef SIFT_TESTING
			if (!create && sift_test_dsm_fail != NULL && strstr(sift_test_dsm_fail, "sift_rowlock_attach") != NULL)
				ereport(ERROR, (errcode(ERRCODE_INSUFFICIENT_RESOURCES), errmsg("could not attach the area of the row lock chunks (test)")));
#endif
			area = create ? area_try(t, false) : dsa_attach(handle_of(t));
		}
		if (area != NULL)
			dsa_pin_mapping(area);
	}
	PG_FINALLY();
	{
		MemoryContextSwitchTo(old);
	}
	PG_END_TRY();
	return area;
}

void
sift_rowlock_area_map(SiftRowLockTable *t)
{
	if (area == NULL && handle_of(t) != DSA_HANDLE_INVALID && IsTransactionState())
		(void) area_of(t, true);
}

bool
sift_rowlock_area_mapped(void)
{
	return area != NULL;
}

void
sift_rowlock_stripe_acquire(SiftRowLockTable *t, int si, LWLockMode mode)
{
	LWLockAcquire(&t->hdr[si].lock, mode);
	if (area != NULL || t->hdr[si].overflow == InvalidDsaPointer || !IsTransactionState())
		return;
	LWLockRelease(&t->hdr[si].lock);
	(void) area_of(t, false);
	LWLockAcquire(&t->hdr[si].lock, mode);
}

static inline SiftRowLockChunk *
chunk_at(dsa_area *a, dsa_pointer p)
{
	return dsa_get_address(a, p);
}

static inline bool
is_root(const void *p)
{
	return ((const OvfRoot *) p)->magic == OVF_ROOT_MAGIC;
}

static inline void
push_emptied(dsa_area *a, dsa_pointer p)
{
	*(dsa_pointer *) dsa_get_address(a, p) = emptied;
	emptied = p;
}

static inline uint32
ovf_hash(const SiftRowLockKey *k)
{
	uint64		h = (k->tid ^ ((uint64) k->locator.relNumber << 32) ^ ((uint64) k->locator.dbOid << 16)) * UINT64CONST(0x9E3779B97F4A7C15);

	h ^= h >> 33;
	h *= UINT64CONST(0xFF51AFD7ED558CCD);
	h ^= h >> 33;
	return (uint32) h;
}

static inline dsa_pointer
root_chunk_dp(dsa_area *a, const OvfRoot *r, uint32 cid)
{
	if (cid < OVF_ROOT_INLINE_CHUNKS)
		return r->chunks[cid];
	return ((const OvfChunkDirPage *) dsa_get_address(a, r->chunk_dirs[(cid - OVF_ROOT_INLINE_CHUNKS) / OVF_DIR_CAP]))->chunks[(cid - OVF_ROOT_INLINE_CHUNKS) % OVF_DIR_CAP];
}

static inline void
root_chunk_set(dsa_area *a, OvfRoot *r, uint32 cid, dsa_pointer dp)
{
	if (cid < OVF_ROOT_INLINE_CHUNKS)
		r->chunks[cid] = dp;
	else
		((OvfChunkDirPage *) dsa_get_address(a, r->chunk_dirs[(cid - OVF_ROOT_INLINE_CHUNKS) / OVF_DIR_CAP]))->chunks[(cid - OVF_ROOT_INLINE_CHUNKS) % OVF_DIR_CAP] = dp;
}

static inline SiftRowLockChunk *
root_chunk(dsa_area *a, const OvfRoot *r, uint32 cid)
{
	return chunk_at(a, root_chunk_dp(a, r, cid));
}

static inline uint32
root_chunk_cap(const OvfRoot *r)
{
	return OVF_ROOT_INLINE_CHUNKS + r->ndir_pages * OVF_DIR_CAP;
}

static void
ovf_hash_insert(dsa_area *a, OvfRoot *r, const SiftRowLockKey *k, uint32 cid, uint32 idx, uint8 tg)
{
	uint32		cap = r->nhash_pages << OVF_HPAGE_SHIFT;
	uint32		mask = cap - 1;
	uint32		pos = ovf_hash(k) & mask;
	uint32		first_tomb = UINT32_MAX;
	uint32		cur_pg = UINT32_MAX;
	OvfHashPage *hp = NULL;

	if (r->nused >= cap - 1)
	{
		r->hash_full = 1;
		return;
	}
	for (uint32 step = 0; step < cap; step++)
	{
		uint32		p = (pos + step) & mask;
		uint32		pg = p >> OVF_HPAGE_SHIFT;
		uint32		slot;

		if (pg != cur_pg)
		{
			cur_pg = pg;
			hp = dsa_get_address(a, r->hash_pages[pg]);
		}
		slot = hp->slots[p & OVF_HPAGE_MASK];
		if (slot == OVF_SLOT_EMPTY)
		{
			if (first_tomb != UINT32_MAX)
			{
				p = first_tomb;
				pg = p >> OVF_HPAGE_SHIFT;
				if (pg != cur_pg)
					hp = dsa_get_address(a, r->hash_pages[pg]);
				r->ntomb--;
			}
			hp->slots[p & OVF_HPAGE_MASK] = OVF_SLOT_PACK(cid, tg, idx);
			r->nused++;
			return;
		}
		if (slot == OVF_SLOT_TOMB && first_tomb == UINT32_MAX)
			first_tomb = p;
	}
	if (first_tomb != UINT32_MAX)
	{
		hp = dsa_get_address(a, r->hash_pages[first_tomb >> OVF_HPAGE_SHIFT]);
		hp->slots[first_tomb & OVF_HPAGE_MASK] = OVF_SLOT_PACK(cid, tg, idx);
		r->ntomb--;
		r->nused++;
	}
	else
		r->hash_full = 1;
}

static void
ovf_hash_rebuild(dsa_area *a, OvfRoot *r, uint32 new_pages)
{
	r->nhash_pages = new_pages;
	r->nused = 0;
	r->ntomb = 0;
	r->hash_full = 0;
	for (uint32 p = 0; p < new_pages; p++)
		memset(dsa_get_address(a, r->hash_pages[p]), 0, sizeof(OvfHashPage));
	for (uint32 cid = 0; cid < r->nchunks; cid++)
	{
		SiftRowLockChunk *c = root_chunk(a, r, cid);

		for (uint32 i = 0; i < c->n; i++)
			ovf_hash_insert(a, r, &c->entries[i].key, cid, i, c->tags[i]);
	}
}

static SiftRowLockEntry *
ovf_hash_find(dsa_area *a, const OvfRoot *r, const SiftRowLockKey *k, uint32 *out_pos, uint32 *out_cid, uint32 *out_idx, uint8 **tag)
{
	uint32		cap = r->nhash_pages << OVF_HPAGE_SHIFT;
	uint32		mask = cap - 1;
	uint32		pos = ovf_hash(k) & mask;
	uint8		tg = sift_rowlock_tag(k);
	uint32		cur_pg = UINT32_MAX;
	OvfHashPage *hp = NULL;

	for (uint32 step = 0; step < cap; step++)
	{
		uint32		p = (pos + step) & mask;
		uint32		pg = p >> OVF_HPAGE_SHIFT;
		uint32		slot;

		if (pg != cur_pg)
		{
			cur_pg = pg;
			hp = dsa_get_address(a, r->hash_pages[pg]);
		}
		slot = hp->slots[p & OVF_HPAGE_MASK];
		if (slot == OVF_SLOT_EMPTY)
			return NULL;
		if (slot == OVF_SLOT_TOMB || OVF_SLOT_TAG(slot) != tg)
			continue;
		{
			uint32		cid = OVF_SLOT_CID(slot);
			uint32		idx = OVF_SLOT_IDX(slot);
			SiftRowLockChunk *c = root_chunk(a, r, cid);

			if (memcmp(&c->entries[idx].key, k, sizeof(*k)) == 0)
			{
				if (out_pos != NULL)
					*out_pos = p;
				if (out_cid != NULL)
					*out_cid = cid;
				if (out_idx != NULL)
					*out_idx = idx;
				if (tag != NULL)
					*tag = &c->tags[idx];
				return &c->entries[idx];
			}
		}
	}
	return NULL;
}

static void
ovf_hash_delete_pos(dsa_area *a, OvfRoot *r, uint32 p)
{
	OvfHashPage *hp = dsa_get_address(a, r->hash_pages[p >> OVF_HPAGE_SHIFT]);

	hp->slots[p & OVF_HPAGE_MASK] = OVF_SLOT_TOMB;
	r->nused--;
	r->ntomb++;
}

static bool
ovf_hash_delete_key(dsa_area *a, OvfRoot *r, const SiftRowLockKey *k, uint32 *out_cid, uint32 *out_idx)
{
	uint32		pos;

	if (ovf_hash_find(a, r, k, &pos, out_cid, out_idx, NULL) == NULL)
		return false;
	ovf_hash_delete_pos(a, r, pos);
	return true;
}

#define TAG_ONES	UINT64CONST(0x0101010101010101)
#define TAG_HIGHS	UINT64CONST(0x8080808080808080)

/* The entry of the n whose tag is the key's, eight tags to a compare: every byte of the word that is zero after the xor shows its high bit, and a byte that only looks like it is told apart by the key */
static SiftRowLockEntry *
find_tagged(uint8 *tags, uint32 n, SiftRowLockEntry *entries, const SiftRowLockKey *k, uint8 **tag)
{
	uint64		want = sift_rowlock_tag(k) * TAG_ONES;

	for (uint32 w = 0; w < n; w += 8)
	{
		uint64		hit;

		memcpy(&hit, &tags[w], sizeof(hit));
		hit ^= want;
		for (hit = (hit - TAG_ONES) & ~hit & TAG_HIGHS; hit != 0; hit &= hit - 1)
		{
			uint32		i = w + pg_rightmost_one_pos64(hit) / 8;

			if (i < n && memcmp(&entries[i].key, k, sizeof(*k)) == 0)
			{
				if (tag != NULL)
					*tag = &tags[i];
				return &entries[i];
			}
		}
	}
	return NULL;
}

static SiftRowLockEntry *
root_linear_find(dsa_area *a, const OvfRoot *r, const SiftRowLockKey *k, uint8 **tag)
{
	for (uint32 cid = 0; cid < r->nchunks; cid++)
	{
		SiftRowLockChunk *c = root_chunk(a, r, cid);
		SiftRowLockEntry *e = find_tagged(c->tags, c->n, c->entries, k, tag);

		if (e != NULL)
			return e;
	}
	return NULL;
}

SiftRowLockEntry *
sift_rowlock_find_tagged(SiftRowLockTable *t, int si, const SiftRowLockKey *k, uint8 **tag)
{
	SiftRowLockEntry *e = find_tagged(t->hdr[si].tags, t->hdr[si].table_n, t->stripes[si].entries, k, tag);
	dsa_pointer ovf = t->hdr[si].overflow;
	void	   *p;

	if (e != NULL || ovf == InvalidDsaPointer || area == NULL)
		return e;
	p = dsa_get_address(area, ovf);
	if (!is_root(p))
	{
		SiftRowLockChunk *c = p;

		return find_tagged(c->tags, c->n, c->entries, k, tag);
	}
	{
		const OvfRoot *r = p;

		if (r->nhash_pages == 0)
			return root_linear_find(area, r, k, tag);
		e = ovf_hash_find(area, r, k, NULL, NULL, NULL, tag);
		if (e == NULL && r->hash_full)
			e = root_linear_find(area, r, k, tag);
		return e;
	}
}

SiftRowLockEntry *
sift_rowlock_find(SiftRowLockTable *t, int si, const SiftRowLockKey *k)
{
	return sift_rowlock_find_tagged(t, si, k, NULL);
}

static bool
root_needs_dir_spare(const OvfRoot *r)
{
	return r->nchunks + 1 >= root_chunk_cap(r) && r->ndir_pages < OVF_ROOT_DIR_PAGES;
}

static bool
root_needs_hash_spare(const OvfRoot *r)
{
	return r->nhash_pages == 0 ||
		(r->nhash_pages < OVF_ROOT_HASH_PAGES && r->nentries >= r->nhash_pages * (OVF_HPAGE_CAP / 2) && r->nalloc_hash < 2 * r->nhash_pages);
}

bool
sift_rowlock_has_room(SiftRowLockTable *t, int si)
{
	dsa_pointer ovf = t->hdr[si].overflow;
	void	   *p;
	const OvfRoot *r;

	if (t->hdr[si].table_n < SIFT_ROWLOCK_BUCKETS)
		return true;
	if (ovf == InvalidDsaPointer || area == NULL)
		return false;
	p = dsa_get_address(area, ovf);
	if (!is_root(p))
		return ((const SiftRowLockChunk *) p)->n < SIFT_ROWLOCK_CHUNK_ENTRIES - 2;
	r = p;
	if (r->nchunks == 0 || root_chunk(area, r, r->nchunks - 1)->n >= SIFT_ROWLOCK_CHUNK_ENTRIES)
		return false;
	return !root_needs_dir_spare(r) && !root_needs_hash_spare(r);
}

bool
sift_rowlock_spare_take(SiftRowLockTable *t)
{
	dsa_area   *a = spare == InvalidDsaPointer ? area_of(t, true) : NULL;

	if (a != NULL && (spare = dsa_allocate_extended(a, sizeof(SiftRowLockChunk), DSA_ALLOC_NO_OOM)) != InvalidDsaPointer)
		pg_atomic_fetch_add_u32(&t->chunks_out, 1);
	SIFT_POINT("sift-rowlock-spare-taken");
	return spare != InvalidDsaPointer;
}

bool
sift_rowlock_has_spare(void)
{
	return spare != InvalidDsaPointer;
}

static void
give_back(dsa_pointer p)
{
	dsa_free(area, p);
	pg_atomic_fetch_sub_u32(&owner->chunks_out, 1);
}

uint32
sift_rowlock_chunks_out(SiftRowLockTable *t)
{
	return pg_atomic_read_u32(&t->chunks_out);
}

static void
count_entry(SiftRowLockTable *t, int si, int delta)
{
	pg_atomic_write_u32(&t->hdr[si].total_n, pg_atomic_read_u32(&t->hdr[si].total_n) + delta);
}

static bool
in_table(const SiftRowLockStripe *s, const SiftRowLockEntry *e)
{
	return e >= s->entries && e < s->entries + SIFT_ROWLOCK_BUCKETS;
}

/* The byte that keeps the tag of entry e of the stripe: in its header for the table, in the header of the chunk that holds it */
static uint8 *
tag_of(SiftRowLockTable *t, int si, const SiftRowLockEntry *e)
{
	void	   *p;
	uint8	   *tg = NULL;

	if (in_table(&t->stripes[si], e))
		return &t->hdr[si].tags[e - t->stripes[si].entries];
	p = dsa_get_address(area, t->hdr[si].overflow);
	if (!is_root(p))
	{
		SiftRowLockChunk *c = p;

		return &c->tags[e - c->entries];
	}
	{
		const OvfRoot *r = p;

		if (r->nhash_pages > 0 && ovf_hash_find(area, r, &e->key, NULL, NULL, NULL, &tg) == e)
			return tg;
		for (uint32 cid = 0; cid < r->nchunks; cid++)
		{
			SiftRowLockChunk *c = root_chunk(area, r, cid);

			if (e >= c->entries && e < c->entries + SIFT_ROWLOCK_CHUNK_ENTRIES)
				return &c->tags[e - c->entries];
		}
	}
	SIFT_INVARIANT(false, "row lock entry not found in stripe overflow");
	return NULL;
}

static void
reset_tagged(SiftRowLockEntry *e, uint8 *tag, const SiftRowLockKey *k)
{
	memset(e, 0, sizeof(*e));
	e->key = *k;
	*tag = sift_rowlock_tag(k);
}

void
sift_rowlock_reset(SiftRowLockTable *t, int si, SiftRowLockEntry *e, const SiftRowLockKey *k)
{
	void	   *p = !in_table(&t->stripes[si], e) && t->hdr[si].overflow != InvalidDsaPointer && area != NULL ? dsa_get_address(area, t->hdr[si].overflow) : NULL;
	OvfRoot    *r = p != NULL && is_root(p) ? p : NULL;
	uint32		cid,
				idx;

	if (r != NULL && r->nhash_pages > 0 && ovf_hash_delete_key(area, r, &e->key, &cid, &idx))
	{
		SiftRowLockChunk *c = root_chunk(area, r, cid);

		reset_tagged(e, &c->tags[idx], k);
		ovf_hash_insert(area, r, k, cid, idx, c->tags[idx]);
		if ((r->nused + r->ntomb) * 4 >= (r->nhash_pages << OVF_HPAGE_SHIFT) * 3)
			ovf_hash_rebuild(area, r, r->nhash_pages);
		return;
	}
	reset_tagged(e, tag_of(t, si, e), k);
}

static dsa_pointer
ovf_take_spare(void)
{
	dsa_pointer p = spare;

	Assert(p != InvalidDsaPointer);
	spare = InvalidDsaPointer;
	return p;
}

static SiftRowLockEntry *
root_add(OvfRoot *r, const SiftRowLockKey *k)
{
	SiftRowLockChunk *head = r->nchunks > 0 ? root_chunk(area, r, r->nchunks - 1) : NULL;
	uint32		cid,
				idx;
	SiftRowLockEntry *e;

	if (head == NULL || head->n >= SIFT_ROWLOCK_CHUNK_ENTRIES)
	{
		dsa_pointer dp = ovf_take_spare();

		head = chunk_at(area, dp);
		Assert((uintptr_t) head % PG_CACHE_LINE_SIZE == 0);
		head->next = InvalidDsaPointer;
		head->n = 0;
		root_chunk_set(area, r, r->nchunks++, dp);
	}
	else if (r->nhash_pages == 0)
	{
		r->hash_pages[0] = ovf_take_spare();
		r->nalloc_hash = 1;
		ovf_hash_rebuild(area, r, 1);
	}
	else if (root_needs_dir_spare(r) && r->ndir_pages < OVF_ROOT_DIR_PAGES)
	{
		r->chunk_dirs[r->ndir_pages++] = ovf_take_spare();
	}
	else if (root_needs_hash_spare(r) && r->nalloc_hash < OVF_ROOT_HASH_PAGES)
	{
		r->hash_pages[r->nalloc_hash++] = ovf_take_spare();
		if (r->nalloc_hash == 2 * r->nhash_pages)
			ovf_hash_rebuild(area, r, r->nalloc_hash);
	}
	if (r->nhash_pages > 0 && (r->nused + r->ntomb) * 4 >= (r->nhash_pages << OVF_HPAGE_SHIFT) * 3)
		ovf_hash_rebuild(area, r, r->nhash_pages);
	cid = r->nchunks - 1;
	idx = head->n++;
	e = &head->entries[idx];
	reset_tagged(e, &head->tags[idx], k);
	r->nentries++;
	if (r->nhash_pages > 0)
		ovf_hash_insert(area, r, k, cid, idx, head->tags[idx]);
	return e;
}

SiftRowLockEntry *
sift_rowlock_add(SiftRowLockTable *t, int si, const SiftRowLockKey *k)
{
	SiftRowLockStripeHdr *h = &t->hdr[si];
	SiftRowLockEntry *e;

	if (h->table_n < SIFT_ROWLOCK_BUCKETS)
	{
		uint16		idx = h->table_n++;

		e = &t->stripes[si].entries[idx];
		reset_tagged(e, &h->tags[idx], k);
	}
	else if (h->overflow == InvalidDsaPointer)
	{
		dsa_pointer dp = ovf_take_spare();
		SiftRowLockChunk *c = chunk_at(area, dp);

		Assert((uintptr_t) c % PG_CACHE_LINE_SIZE == 0);
		c->next = InvalidDsaPointer;
		c->n = 1;
		h->overflow = dp;
		e = &c->entries[0];
		reset_tagged(e, &c->tags[0], k);
	}
	else
	{
		void	   *p = dsa_get_address(area, h->overflow);

		if (!is_root(p))
		{
			SiftRowLockChunk *c = p;

			if (c->n < SIFT_ROWLOCK_CHUNK_ENTRIES - 2)
			{
				uint32		idx = c->n++;

				e = &c->entries[idx];
				reset_tagged(e, &c->tags[idx], k);
			}
			else
			{
				dsa_pointer rdp = ovf_take_spare();
				OvfRoot    *r = dsa_get_address(area, rdp);
				uint32		idx = c->n++;

				memset(r, 0, offsetof(OvfRoot, hash_pages));
				r->magic = OVF_ROOT_MAGIC;
				r->nchunks = 1;
				r->nentries = c->n;
				r->chunks[0] = h->overflow;
				h->overflow = rdp;
				e = &c->entries[idx];
				reset_tagged(e, &c->tags[idx], k);
			}
		}
		else
			e = root_add(p, k);
	}
	count_entry(t, si, 1);
	return e;
}

static void
root_drain_all(SiftRowLockStripeHdr *h, OvfRoot *r)
{
	dsa_pointer rdp = h->overflow;

	for (uint32 i = 0; i < r->nalloc_hash; i++)
		push_emptied(area, r->hash_pages[i]);
	for (uint32 i = 0; i < r->ndir_pages; i++)
		push_emptied(area, r->chunk_dirs[i]);
	h->overflow = InvalidDsaPointer;
	push_emptied(area, rdp);
}

static void
root_maybe_shrink(OvfRoot *r)
{
	while (r->ndir_pages > 0 && r->nchunks + 1 < root_chunk_cap(r) - OVF_DIR_CAP)
		push_emptied(area, r->chunk_dirs[--r->ndir_pages]);
	if (r->nhash_pages > 1 && r->nalloc_hash == r->nhash_pages && r->nentries * 8 < (r->nhash_pages << OVF_HPAGE_SHIFT))
	{
		uint32		half = r->nhash_pages / 2;

		for (uint32 i = half; i < r->nalloc_hash; i++)
			push_emptied(area, r->hash_pages[i]);
		r->nalloc_hash = half;
		ovf_hash_rebuild(area, r, half);
	}
	else if (r->nhash_pages > 0 && (r->nused + r->ntomb) * 4 >= (r->nhash_pages << OVF_HPAGE_SHIFT) * 3)
		ovf_hash_rebuild(area, r, r->nhash_pages);
}

static void
remove_from_root(SiftRowLockTable *t, int si, OvfRoot *r, SiftRowLockEntry *e, uint8 *tag)
{
	SiftRowLockStripeHdr *h = &t->hdr[si];
	bool		e_in_tbl = in_table(&t->stripes[si], e);
	uint32		last_cid = r->nchunks - 1;
	SiftRowLockChunk *head = root_chunk(area, r, last_cid);
	uint32		last_idx;
	SiftRowLockEntry *last;
	uint32		e_cid = 0,
				e_idx = 0;
	bool		have_e_loc = false;

	if (head->n == 0 || head->n > SIFT_ROWLOCK_CHUNK_ENTRIES)
		return;
	last_idx = head->n - 1;
	last = &head->entries[last_idx];
	if (r->nhash_pages > 0)
	{
		if (!e_in_tbl)
			have_e_loc = ovf_hash_delete_key(area, r, &e->key, &e_cid, &e_idx);
		if (e != last)
			(void) ovf_hash_delete_key(area, r, &last->key, NULL, NULL);
	}
	head->n--;
	r->nentries--;
	if (e != last)
	{
		*e = *last;
		*tag = head->tags[last_idx];
		if (r->nhash_pages > 0 && !e_in_tbl)
		{
			for (uint32 cid = 0; !have_e_loc && cid < r->nchunks; cid++)
			{
				SiftRowLockChunk *c = root_chunk(area, r, cid);

				if (e >= c->entries && e < c->entries + SIFT_ROWLOCK_CHUNK_ENTRIES)
				{
					e_cid = cid;
					e_idx = (uint32) (e - c->entries);
					have_e_loc = true;
				}
			}
			ovf_hash_insert(area, r, &e->key, e_cid, e_idx, *tag);
		}
	}
	count_entry(t, si, -1);
	if (head->n == 0)
	{
		dsa_pointer hdp = root_chunk_dp(area, r, last_cid);

		r->nchunks--;
		push_emptied(area, hdp);
		if (r->nchunks == 0)
		{
			root_drain_all(h, r);
			return;
		}
	}
	root_maybe_shrink(r);
}

static void
remove_tagged(SiftRowLockTable *t, int si, SiftRowLockEntry *e, uint8 *tag)
{
	SiftRowLockStripeHdr *h = &t->hdr[si];
	SiftRowLockStripe *s = &t->stripes[si];
	dsa_pointer head = area != NULL ? h->overflow : InvalidDsaPointer;
	SiftRowLockChunk *c;
	SiftRowLockEntry *last;

	Assert(in_table(s, e) || head != InvalidDsaPointer);
	if (head != InvalidDsaPointer)
	{
		void	   *p = dsa_get_address(area, head);

		if (is_root(p))
		{
			remove_from_root(t, si, p, e, tag);
			return;
		}
		c = p;
	}
	else
		c = NULL;
	last = c != NULL ? &c->entries[--c->n] : &s->entries[--h->table_n];
	if (e != last)
	{
		*e = *last;
		*tag = c != NULL ? c->tags[c->n] : h->tags[h->table_n];
	}
	count_entry(t, si, -1);
	if (c != NULL && c->n == 0)
	{
		h->overflow = c->next;
		push_emptied(area, head);
	}
}

void
sift_rowlock_remove_tagged(SiftRowLockTable *t, int si, SiftRowLockEntry *e, uint8 *tag)
{
	remove_tagged(t, si, e, tag);
}

void
sift_rowlock_remove(SiftRowLockTable *t, int si, SiftRowLockEntry *e)
{
	remove_tagged(t, si, e, tag_of(t, si, e));
}

void
sift_rowlock_free_emptied(void)
{
	while (emptied != InvalidDsaPointer)
	{
		dsa_pointer p = emptied;

		emptied = *(dsa_pointer *) dsa_get_address(area, p);
		give_back(p);
	}
}

void
sift_rowlock_chunks_release(void)
{
	sift_rowlock_free_emptied();
	if (spare != InvalidDsaPointer)
		give_back(spare);
	spare = InvalidDsaPointer;
}

static FullTransactionId sift_rowlock_kept(SiftRowLockTable *t, int si);

void
sift_rowlock_keep(SiftRowLockTable *t, int si, FullTransactionId updater)
{
	FullTransactionId kept = sift_rowlock_kept(t, si);

	if (t->hdr[si].overflow != InvalidDsaPointer && (!FullTransactionIdIsValid(kept) || FullTransactionIdPrecedes(updater, kept)))
		pg_atomic_write_u64(&t->kept[si], U64FromFullTransactionId(updater));
}

static FullTransactionId
sift_rowlock_kept(SiftRowLockTable *t, int si)
{
	return FullTransactionIdFromU64(pg_atomic_read_u64(&t->kept[si]));
}

FullTransactionId
sift_rowlock_kept_at_end(SiftRowLockTable *t, int si, bool touched, TransactionId xmin)
{
	FullTransactionId kept = sift_rowlock_kept(t, si);

	return touched || TransactionIdPrecedesOrEquals(xmin, XidFromFullTransactionId(kept)) ? kept : InvalidFullTransactionId;
}

/* The committed update no snapshot may need yet that the entry keeps, if older than *oldest */
static void
note_kept(const SiftRowLockEntry *e, FullTransactionId *oldest)
{
	if ((e->flags & SIFT_ROWLOCK_COMMITTED_UPD) != 0 && sift_rowlock_unheld(e) &&
		(!FullTransactionIdIsValid(*oldest) || FullTransactionIdPrecedes(e->updater_fxid, *oldest)))
		*oldest = e->updater_fxid;
}

void
sift_rowlock_sweep(SiftRowLockTable *t, int si, SiftRowLockSweepFn drop, void *arg)
{
	FullTransactionId oldest = InvalidFullTransactionId;
	dsa_area   *a;

	for (int i = 0; i < t->hdr[si].table_n;)
		if (drop(&t->stripes[si].entries[i], arg))
			remove_tagged(t, si, &t->stripes[si].entries[i], &t->hdr[si].tags[i]);
		else
			note_kept(&t->stripes[si].entries[i++], &oldest);
	a = t->hdr[si].overflow != InvalidDsaPointer ? area : NULL;
	if (a != NULL && t->hdr[si].overflow != InvalidDsaPointer)
	{
		void	   *p = dsa_get_address(a, t->hdr[si].overflow);
		OvfRoot    *r = is_root(p) ? p : NULL;
		uint32		nc = r != NULL ? r->nchunks : 1;

		for (uint32 cid = 0; t->hdr[si].overflow != InvalidDsaPointer && cid < (r != NULL ? r->nchunks : nc); cid++)
		{
			SiftRowLockChunk *c = r != NULL ? root_chunk(a, r, cid) : p;

			for (uint32 i = 0; t->hdr[si].overflow != InvalidDsaPointer && (r == NULL || cid < r->nchunks) && i < c->n;)
				if (!drop(&c->entries[i], arg))
					note_kept(&c->entries[i++], &oldest);
				else
					remove_tagged(t, si, &c->entries[i], &c->tags[i]);
		}
	}
	if (a != NULL || t->hdr[si].overflow == InvalidDsaPointer)
		pg_atomic_write_u64(&t->kept[si], t->hdr[si].overflow == InvalidDsaPointer ? 0 : U64FromFullTransactionId(oldest));
}

SiftRowLockCount
sift_rowlock_count(SiftRowLockTable *t, int si)
{
	SiftRowLockCount n = {.in_table = t->hdr[si].table_n};
	dsa_pointer ovf = t->hdr[si].overflow;
	void	   *p;

	if (ovf == InvalidDsaPointer || area == NULL)
		return n;
	p = dsa_get_address(area, ovf);
	n.in_chunks = is_root(p) ? ((const OvfRoot *) p)->nentries : ((const SiftRowLockChunk *) p)->n;
	n.chunks = is_root(p) ? ((const OvfRoot *) p)->nchunks : 1;
	return n;
}
