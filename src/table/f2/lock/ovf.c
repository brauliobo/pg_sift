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
#include "storage/dsm.h"
#include "storage/lwlock.h"
#include "utils/memutils.h"
#include "utils/resowner.h"

#include "core/shm/dsmreg.h"
#include "core/cachebudget.h"
#include "core/compat.h"
#include "table/f2/lock/esc.h"
#include "table/f2/lock/ovf.h"
#include "table/f2/lock/ovf_hash.h"

SIFT_BACKEND_LOCAL dsa_area *area = NULL;
SIFT_BACKEND_LOCAL dsa_pointer emptied = InvalidDsaPointer;	/* the blocks removes emptied under the stripe lock, linked at offset 0 */
SIFT_BACKEND_LOCAL dsa_pointer spare = InvalidDsaPointer;	/* the block a request took for a full stripe before it locked it */
SIFT_BACKEND_LOCAL SiftRowLockTable *owner = NULL;	/* the table of the area */

static dsm_handle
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
	pg_atomic_init_u32(&t->area_handle, DSM_HANDLE_INVALID);
	pg_atomic_init_u32(&t->chunks_out, 0);
}

/* The area made or attached, with the attempt in a resource owner of its own (the descriptor that a failed one leaves is released here); NULL where the system has no dynamic shared memory for it */
static dsa_area *
area_try(SiftRowLockTable *t, bool make, bool allow_shortage)
{
	MemoryContext cx = CurrentMemoryContext;
	ResourceOwner res = CurrentResourceOwner,
				attempt = ResourceOwnerCreate(res, "sift row lock area");
	dsa_area   *a;
	volatile dsm_handle pinned = DSM_HANDLE_INVALID;
	uint32		holdoff = InterruptHoldoffCount;

	CurrentResourceOwner = attempt;
	PG_TRY();
	{
		dsm_segment *seg;

		if (make)
		{
			/* MEM[MEM-SHM-16]: the initial segment of the DSA that holds the row lock chunks */
			seg = dsm_create(DSA_DEFAULT_INIT_SEGMENT_SIZE, 0);
			dsm_pin_segment(seg);
			pinned = dsm_segment_handle(seg);
#ifdef SIFT_TESTING
			if (sift_test_dsm_fail != NULL && strstr(sift_test_dsm_fail, "sift_rowlock_area") != NULL)
				ereport(ERROR, (errcode(ERRCODE_INSUFFICIENT_RESOURCES), errmsg("could not create the area of the row lock chunks (test)")));
#endif
			a = dsa_create_in_place(dsm_segment_address(seg), DSA_DEFAULT_INIT_SEGMENT_SIZE, t->area_lock.tranche, seg);
			dsa_pin(a);
		}
		else
		{
#ifdef SIFT_TESTING
			if (sift_test_dsm_fail != NULL && strstr(sift_test_dsm_fail, "sift_rowlock_attach") != NULL)
				ereport(ERROR, (errcode(ERRCODE_INSUFFICIENT_RESOURCES), errmsg("could not attach the area of the row lock chunks (test)")));
#endif
			seg = dsm_attach(handle_of(t));
			if (seg == NULL)
				ereport(ERROR, (errcode(ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE), errmsg("could not attach to dynamic shared area"),
								errdetail("The pinned row lock segment no longer exists.")));
			a = dsa_attach_in_place(dsm_segment_address(seg), seg);
		}
		dsa_pin_mapping(a);
		dsm_pin_mapping(seg);
		if (make)
			pg_atomic_write_membarrier_u32(&t->area_handle, pinned);
	}
	PG_CATCH();
	{
		bool		shortage = ERRCODE_TO_CATEGORY(geterrcode()) == ERRCODE_INSUFFICIENT_RESOURCES;

		MemoryContextSwitchTo(cx);
		InterruptHoldoffCount = holdoff;
		CurrentResourceOwner = res;
		if (pinned != DSM_HANDLE_INVALID)
			dsm_unpin_segment(pinned);
		ResourceOwnerRelease(attempt, RESOURCE_RELEASE_BEFORE_LOCKS, false, false);
		ResourceOwnerDelete(attempt);
		if (!allow_shortage || !shortage)
			PG_RE_THROW();
		FlushErrorState();
		return NULL;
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
		if (create && handle_of(t) == DSM_HANDLE_INVALID)
		{
			LWLockAcquire(&t->area_lock, LW_EXCLUSIVE);
			uint32 holdoff = InterruptHoldoffCount;

			PG_TRY(_create);
			{
				if (handle_of(t) == DSM_HANDLE_INVALID)
					area = area_try(t, true, true);
			}
			PG_FINALLY(_create);
			{
				InterruptHoldoffCount = Max(InterruptHoldoffCount, holdoff);
				LWLockRelease(&t->area_lock);
			}
			PG_END_TRY(_create);
		}
		if (area == NULL && handle_of(t) != DSM_HANDLE_INVALID)
			area = area_try(t, false, create);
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
	if (area == NULL && handle_of(t) != DSM_HANDLE_INVALID && IsTransactionState())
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

static inline void
push_emptied(dsa_area *a, dsa_pointer p)
{
	*(dsa_pointer *) dsa_get_address(a, p) = emptied;
	emptied = p;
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
		return ovf_hash_find(area, r, k, NULL, NULL, NULL, tag);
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
	return r->nchunks + 1 >= root_chunk_cap(r) && r->ndir_pages < OVF_CUR_DIR_PAGES;
}

static bool
root_needs_hash_spare(const OvfRoot *r)
{
	return r->nhash_pages == 0 ||
		(r->nhash_pages < OVF_CUR_HASH_PAGES && r->nentries >= r->nhash_pages * (OVF_HPAGE_CAP / 2) && r->nalloc_hash < 2 * r->nhash_pages);
}

static bool
root_at_cap(const OvfRoot *r)
{
	const SiftRowLockChunk *head = r->nchunks > 0 ? root_chunk(area, r, r->nchunks - 1) : NULL;
	bool		need_chunk = head == NULL || head->n >= SIFT_ROWLOCK_CHUNK_ENTRIES;

	if (r->nentries >= root_max_entries())
		return true;
	if (need_chunk && r->nchunks >= root_chunk_cap(r))
		return true;
	return false;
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
	if (r->nchunks == 0 || r->nentries >= root_max_entries() || root_chunk(area, r, r->nchunks - 1)->n >= SIFT_ROWLOCK_CHUNK_ENTRIES)
		return false;
	return !root_needs_dir_spare(r) && !root_needs_hash_spare(r);
}

bool
sift_rowlock_stripe_at_cap(SiftRowLockTable *t, int si)
{
	dsa_pointer ovf = t->hdr[si].overflow;
	void	   *p;

	if (t->hdr[si].table_n < SIFT_ROWLOCK_BUCKETS || ovf == InvalidDsaPointer || area == NULL)
		return false;
	p = dsa_get_address(area, ovf);
	return is_root(p) && root_at_cap((const OvfRoot *) p);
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

	if (root_at_cap(r))
		return NULL;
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
	else if (root_needs_dir_spare(r) && r->ndir_pages < OVF_CUR_DIR_PAGES)
	{
		r->chunk_dirs[r->ndir_pages++] = ovf_take_spare();
	}
	else if (root_needs_hash_spare(r) && r->nalloc_hash < OVF_CUR_HASH_PAGES)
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
	if (e != NULL)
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
