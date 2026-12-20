/*
 * core/maint/sched_index.c - the intrusive index of the maintenance queue: (db, rel) hash buckets, the per-db directory, and the eviction, ready and delay heaps.
 */
#include "core/maint/sched_pick.h"

uint32
sift_maint_rel_bucket(Oid db, Oid rel)
{
	uint64		k = ((uint64) db << 32) | rel;

	return (uint32) (sift_fmix64(k) & (SIFT_MAINT_REL_BUCKETS - 1));
}

static inline void
heap_set_pos(SiftMaintShmem *m, HeapKind kind, uint16 slot_idx, uint16 pos)
{
	SiftMaintSlot *s = &m->slot[slot_idx];

	if (kind == HK_EVICT)
		s->evict_pos = pos;
	else if (kind == HK_READY_AGE)
		s->age_pos = pos;
	else
		s->ready_pos = pos;
}

static void
heap_sift_up(SiftMaintShmem *m, HeapKind kind, uint16 *h, uint32 pos)
{
	uint16		slot_idx = h[pos];

	while (pos > 0)
	{
		uint32		parent = (pos - 1) >> 1;

		if (!heap_cmp(m, kind, slot_idx, h[parent]))
			break;
		h[pos] = h[parent];
		heap_set_pos(m, kind, h[pos], (uint16) pos);
		pos = parent;
	}
	h[pos] = slot_idx;
	heap_set_pos(m, kind, slot_idx, (uint16) pos);
}

static void
heap_sift_down(SiftMaintShmem *m, HeapKind kind, uint16 *h, uint32 n, uint32 pos)
{
	uint16		slot_idx = h[pos];

	for (;;)
	{
		uint32		left = (pos << 1) + 1;
		uint32		right = left + 1;
		uint32		best = pos;

		if (left < n && heap_cmp(m, kind, h[left], slot_idx))
			best = left;
		if (right < n && heap_cmp(m, kind, h[right], best == pos ? slot_idx : h[best]))
			best = right;
		if (best == pos)
			break;
		h[pos] = h[best];
		heap_set_pos(m, kind, h[pos], (uint16) pos);
		pos = best;
	}
	h[pos] = slot_idx;
	heap_set_pos(m, kind, slot_idx, (uint16) pos);
}

static void
heap_push(SiftMaintShmem *m, HeapKind kind, uint16 *h, uint32 *n, uint16 slot_idx)
{
	uint32		pos = (*n)++;

	h[pos] = slot_idx;
	heap_sift_up(m, kind, h, pos);
}

static void
heap_remove_at(SiftMaintShmem *m, HeapKind kind, uint16 *h, uint32 *n, uint32 pos)
{
	uint32		last = --(*n);

	if (pos == last)
		return;
	h[pos] = h[last];
	heap_set_pos(m, kind, h[pos], (uint16) pos);
	if (pos > 0 && heap_cmp(m, kind, h[pos], h[(pos - 1) >> 1]))
		heap_sift_up(m, kind, h, pos);
	else
		heap_sift_down(m, kind, h, last, pos);
}

void
sift_maint_idx_init(SiftMaintShmem *m)
{
	m->nevict = 0;
	m->ndelay = 0;
	m->nready_max[0] = m->nready_max[1] = 0;
	m->nready_age[0] = m->nready_age[1] = 0;
	m->db_dir_overflow = 0;
	m->dbstate_active = 0;
	memset(m->rel_head, 0xFF, sizeof(m->rel_head));
	memset(m->db_dir_hash, 0xFF, sizeof(m->db_dir_hash));
	memset(m->db_dir_free, 0xFF, sizeof(m->db_dir_free));
	memset(m->dbstate_hash, 0xFF, sizeof(m->dbstate_hash));
	for (int i = 0; i < SIFT_MAINT_DB_DIR_CAP; i++)
		m->db_dir[i].head = -1;
}

void
sift_maint_idx_insert(SiftMaintShmem *m, int i)
{
	SiftMaintSlot *s = &m->slot[i];
	uint32		rb = sift_maint_rel_bucket(s->db, s->rel);
	int			d;
	int			cold = s->tier > SIFT_TIER_P1 ? 1 : 0;

	/* Link into (db, rel) hash bucket dlist. */
	s->rel_prev = -1;
	s->rel_next = m->rel_head[rb];
	if (m->rel_head[rb] >= 0)
		m->slot[m->rel_head[rb]].rel_prev = i;
	m->rel_head[rb] = i;

	/* Link into per-db directory dlist. */
	d = sift_maint_db_dir_acquire(m, s->db);
	if (d >= 0)
	{
		SiftMaintDbDir *dir = &m->db_dir[d];

		s->db_dir_idx = (uint16) d;
		s->db_prev = -1;
		s->db_next = dir->head;
		if (dir->head >= 0)
			m->slot[dir->head].db_prev = i;
		dir->head = i;
		dir->count++;
		if (cold)
			dir->cold_count++;
		dir->tier_count[s->tier]++;
	}
	else
	{
		s->db_dir_idx = SIFT_MAINT_NO_POS;
		s->db_prev = s->db_next = -1;
		m->db_dir_overflow++;
	}

	/* Insert into eviction min-heap and ready/delay heaps. */
	s->heap_flags = cold ? SIFT_HEAP_COLD : 0;
	heap_push(m, HK_EVICT, m->evict_heap, &m->nevict, (uint16) i);
	if (s->not_before > 0)
	{
		s->heap_flags |= SIFT_HEAP_IN_DELAY;
		heap_push(m, HK_DELAY, m->delay_heap, &m->ndelay, (uint16) i);
	}
	else
	{
		heap_push(m, HK_READY_MAX, m->ready_max[cold], &m->nready_max[cold], (uint16) i);
		heap_push(m, HK_READY_AGE, m->ready_age[cold], &m->nready_age[cold], (uint16) i);
	}
}

void
sift_maint_idx_remove(SiftMaintShmem *m, int i)
{
	SiftMaintSlot *s = &m->slot[i];
	uint32		rb = sift_maint_rel_bucket(s->db, s->rel);
	int			cold = (s->heap_flags & SIFT_HEAP_COLD) != 0 ? 1 : 0;

	/* Unlink from (db, rel) hash bucket dlist. */
	if (s->rel_prev >= 0)
		m->slot[s->rel_prev].rel_next = s->rel_next;
	else
		m->rel_head[rb] = s->rel_next;
	if (s->rel_next >= 0)
		m->slot[s->rel_next].rel_prev = s->rel_prev;
	s->rel_prev = s->rel_next = -1;

	/* Unlink from per-db directory dlist. */
	if (s->db_dir_idx != SIFT_MAINT_NO_POS)
	{
		int			d = s->db_dir_idx;
		SiftMaintDbDir *dir = &m->db_dir[d];

		if (s->db_prev >= 0)
			m->slot[s->db_prev].db_next = s->db_next;
		else
			dir->head = s->db_next;
		if (s->db_next >= 0)
			m->slot[s->db_next].db_prev = s->db_prev;
		dir->count--;
		if (cold)
			dir->cold_count--;
		dir->tier_count[s->tier]--;
		if (dir->count == 0)
			sift_maint_db_dir_release(m, d);
		s->db_dir_idx = SIFT_MAINT_NO_POS;
		s->db_prev = s->db_next = -1;
	}
	else if (m->db_dir_overflow > 0)
		m->db_dir_overflow--;

	/* Remove from eviction heap and ready/delay heaps. */
	heap_remove_at(m, HK_EVICT, m->evict_heap, &m->nevict, s->evict_pos);
	if (s->heap_flags & SIFT_HEAP_IN_DELAY)
		heap_remove_at(m, HK_DELAY, m->delay_heap, &m->ndelay, s->ready_pos);
	else
	{
		heap_remove_at(m, HK_READY_MAX, m->ready_max[cold], &m->nready_max[cold], s->ready_pos);
		heap_remove_at(m, HK_READY_AGE, m->ready_age[cold], &m->nready_age[cold], s->age_pos);
	}
	s->heap_flags = 0;
}

int
sift_maint_evict_victim(const SiftMaintShmem *m, uint32 score)
{
	int			v;

	if (m->nevict == 0)
		return -1;
	v = m->evict_heap[0];
	if (m->slot[v].kind == SIFT_MK_QUARANTINE_MARK)
		return -1;
	return m->slot[v].score < score ? v : -1;
}
