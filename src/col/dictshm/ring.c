/*
 * col/dictshm/ring.c - the rings of the shards of the shared dictionary table (col/dictshm/int.h): the list of records in ring order, the place of a new record,
 * and the charged room of a shard that grows a step at a time and is given back from its tail
 */
#include "postgres.h"

#include "storage/lwlock.h"

#include "core/shm/budget.h"
#include "col/dictshm/int.h"

/* ---------- O(1) intrusive per-shard ring list (zero memmove) ---------- */

void
ord_drop(Dshm *s, int slot)
{
	DshmRingLink *links = dshm_links(s);
	DshmRingLink *lk = &links[slot];
	DshmRingShard *sh;

	if (!lk->linked)
		return;
	sh = &s->shard[dshm_shard_of_slot(s, slot)];
	if (lk->prev >= 0)
		links[lk->prev].next = lk->next;
	else
		sh->list_head = lk->next;
	if (lk->next >= 0)
		links[lk->next].prev = lk->prev;
	else
		sh->list_tail = lk->prev;
	lk->prev = lk->next = -1;
	lk->linked = false;
}

void
ord_add(Dshm *s, DshmRingShard *sh, int slot, uint64 gen)
{
	DshmRingLink *links = dshm_links(s);
	DshmRingLink *lk = &links[slot];

	Assert(!lk->linked);
	lk->gen = gen;
	lk->prev = sh->list_tail;
	lk->next = -1;
	lk->linked = true;
	if (sh->list_tail >= 0)
		links[sh->list_tail].next = slot;
	else
		sh->list_head = slot;
	sh->list_tail = slot;
}

/*
 * Check pinned records and active flights overlapping [at, at + len) inside shard `sh`.
 * Walks from sh->list_head and stops early once entries are past at + len in the current/previous wrap.
 */
static Size
ring_busy_until(Dshm *s, DshmRingShard *sh, Size at, Size len, uint64 alloc_gen)
{
	DshmRingLink *links = dshm_links(s);
	Size		next = 0;

	for (int cur = sh->list_head; cur >= 0; cur = links[cur].next)
	{
		DshmEnt    *e = &s->dir[cur];

		if (links[cur].gen == alloc_gen)
			break;
		if (links[cur].gen + 1 == alloc_gen && e->off >= at + len)
			break;
		if (ent_state(e) != E_FREE && dshm_range_overlaps(e->off, e->len, at, len) &&
			(ent_state(e) == E_INFLIGHT || pg_atomic_read_u32(&e->pins) > 0))
			next = Max(next, e->off + e->len);
	}
	for (int i = 0; i < DSHM_FLIGHT; i++)
		if (sh->flight[i].len > 0 && dshm_range_overlaps(sh->flight[i].off, sh->flight[i].len, at, len))
			next = Max(next, sh->flight[i].off + sh->flight[i].len);
	return next;
}

static Size
ring_evict(Dshm *s, DshmRingShard *sh, Size at, Size len, uint64 alloc_gen, int *evicted)
{
	DshmRingLink *links = dshm_links(s);

	for (int cur = sh->list_head; cur >= 0;)
	{
		int			nxt = links[cur].next;
		DshmEnt    *e = &s->dir[cur];
		LWLock	   *lock = bucket_lock_of(s, cur);
		Size		pinned_until = 0;

		if (links[cur].gen == alloc_gen)
			break;
		if (links[cur].gen + 1 == alloc_gen && e->off >= at + len)
			break;
		if (ent_state(e) == E_FREE)
		{
			ord_drop(s, cur);
			cur = nxt;
			continue;
		}
		if (!dshm_range_overlaps(e->off, e->len, at, len))
		{
			cur = nxt;
			continue;
		}
		LWLockAcquire(lock, LW_EXCLUSIVE);
		if (ent_state(e) == E_INFLIGHT || pg_atomic_read_u32(&e->pins) > 0)
			pinned_until = e->off + e->len;
		else
		{
			*evicted += ent_state(e) == E_LIVE;
			ent_mark(e, E_FREE);
		}
		LWLockRelease(lock);
		if (pinned_until > 0)
			return pinned_until;
		ord_drop(s, cur);
		cur = nxt;
	}
	return 0;
}

/* The charged room of the shard grows a step at a time to the end of a record of len after the head; the ring wraps where the pool has no more room. Under the lock of the shard */
void
ring_grow(Dshm *s, int sh_idx, Size len)
{
	DshmRingShard *sh = &s->shard[sh_idx];
	Size	   *cap = ring_cap(sh_idx);
	Size		want = Min(TYPEALIGN(SIFT_SHM_ARENA_STEP, sh->head + len - sh->base), sh->size);

	if (sh->head + len <= sh->base + sh->size && *cap < want &&
		sift_shm_arena_grow(ring_arena(), SIFT_SHM_COL_DICT, ring_at(sh->base) + *cap, want - *cap))
		*cap = want;
}

bool
ring_take(Dshm *s, int sh_idx, Size len, Size *off, int *flight, int *evicted)
{
	DshmRingShard *sh = &s->shard[sh_idx];
	Size		end_lim = sh->base + *ring_cap(sh_idx);
	bool		wrapped = sh->head + len > end_lim;
	Size		at = wrapped ? sh->base : sh->head;
	uint64		gen = sh->wrap_gen + (wrapped ? 1 : 0);
	int			slot = -1;

	if (len > *ring_cap(sh_idx))
		return false;
	for (int tries = 0; tries < DSHM_TRIES; tries++)
	{
		Size		next = ring_busy_until(s, sh, at, len, gen);

		if (next == 0)
			next = ring_evict(s, sh, at, len, gen, evicted);
		if (next == 0)
			break;
		at = TYPEALIGN(DSHM_ALIGN, next);
		if (at + len > end_lim)
		{
			at = sh->base;
			gen++;
		}
		if (tries == DSHM_TRIES - 1)
			return false;
	}
	for (int i = 0; i < DSHM_FLIGHT && slot < 0; i++)
		if (sh->flight[i].len == 0)
			slot = i;
	if (slot < 0)
		return false;
	sh->flight[slot] = (DshmFlight) {.off = at,.len = len};
	sh->head = at + len;
	sh->wrap_gen = gen;
	*off = at;
	*flight = slot;
	return true;
}

/*
 * The records of the shard that end past base + keep go, but those read in place or being copied in, and the pages past the last record kept go back to the pool; the head
 * wraps where it was past them. Under the lock of the shard. The bytes given back
 */
Size
ring_cut(Dshm *s, int sh_idx, Size keep)
{
	DshmRingShard *sh = &s->shard[sh_idx];
	DshmRingLink *links = dshm_links(s);
	Size	   *cap = ring_cap(sh_idx);
	Size		end = sh->base + keep;
	Size		new_cap;
	int			evicted = 0;

	for (int i = 0; i < DSHM_FLIGHT; i++)
		if (sh->flight[i].len > 0)
			end = Max(end, sh->flight[i].off + sh->flight[i].len);
	for (int cur = sh->list_head; cur >= 0;)
	{
		int			nxt = links[cur].next;
		DshmEnt    *e = &s->dir[cur];
		LWLock	   *lock = bucket_lock_of(s, cur);

		if (ent_state(e) == E_FREE)
			ord_drop(s, cur);
		else if (e->off + e->len > end)
		{
			LWLockAcquire(lock, LW_EXCLUSIVE);
			if (ent_state(e) == E_INFLIGHT || pg_atomic_read_u32(&e->pins) > 0)
				end = e->off + e->len;
			else
			{
				evicted += ent_state(e) == E_LIVE;
				ent_mark(e, E_FREE);
				ord_drop(s, cur);
			}
			LWLockRelease(lock);
		}
		cur = nxt;
	}
	new_cap = Min(TYPEALIGN(SIFT_SHM_ARENA_STEP, end - sh->base), *cap);
	if (sh->head > sh->base + new_cap)
	{
		sh->head = sh->base;
		sh->wrap_gen++;
	}
	sift_shm_note_eviction(SIFT_SHM_COL_DICT, evicted);
	if (new_cap == *cap)
		return 0;
	keep = *cap;
	*cap = new_cap;
	return sift_shm_arena_cut(ring_arena(), SIFT_SHM_COL_DICT, ring_at(sh->base) + new_cap, keep - new_cap);
}

/* A pool over its share (the limit was lowered under it) is given back from the tail of the ring that writes. Under the lock of the shard */
void
ring_fit(Dshm *s, int sh_idx)
{
	Size		over = ring_arena()->paged ? sift_shm_pool_over(SIFT_SHM_COL_DICT) : 0;
	Size		cap = *ring_cap(sh_idx);

	if (over > 0)
		ring_cut(s, sh_idx, cap > over ? TYPEALIGN_DOWN(SIFT_SHM_ARENA_STEP, cap - over) : 0);
}
