/*
 * core/maint/db.c - what the queue of sched.h knows of each database: the backoff after a failed connection and the hold while a statement waits for the workers of the database to leave.
 */
#include "core/maint/sched_pick.h"

#include "datatype/timestamp.h"

static void
dbs_hash_insert(SiftMaintShmem *m, int idx, Oid db)
{
	uint32		mask = SIFT_MAINT_DBSTATE_HASH - 1;
	uint32		p = sift_fmix32(db) & mask;

	while (m->dbstate_hash[p] >= 0)
		p = (p + 1) & mask;
	m->dbstate_hash[p] = (int16) idx;
	m->dbstate_active++;
}

static void
dbs_hash_remove(SiftMaintShmem *m, int idx, Oid db)
{
	uint32		mask = SIFT_MAINT_DBSTATE_HASH - 1;
	uint32		hole = sift_fmix32(db) & mask;

	while (m->dbstate_hash[hole] != idx)
		hole = (hole + 1) & mask;
	for (uint32 p = (hole + 1) & mask; m->dbstate_hash[p] >= 0; p = (p + 1) & mask)
	{
		uint32		home = sift_fmix32(m->dbstate[m->dbstate_hash[p]].db) & mask;

		if (((p - home) & mask) >= ((p - hole) & mask))
		{
			m->dbstate_hash[hole] = m->dbstate_hash[p];
			hole = p;
		}
	}
	m->dbstate_hash[hole] = -1;
	m->dbstate_active--;
}

static int
dbs_hash_find(const SiftMaintShmem *m, Oid db)
{
	uint32		mask = SIFT_MAINT_DBSTATE_HASH - 1;
	uint32		p;

	if (m->dbstate_active == 0 || !OidIsValid(db))
		return -1;
	p = sift_fmix32(db) & mask;
	for (; m->dbstate_hash[p] >= 0; p = (p + 1) & mask)
	{
		int			idx = m->dbstate_hash[p];

		if (m->dbstate[idx].db == db)
			return idx;
	}
	return -1;
}

/* The entry of db: its own, else a free one, else the backoff that ends first (a hold is never taken from a statement that waits on it); NULL when every entry is held. The caller holds the lock of the table */
static SiftMaintDbState *
entry_of(SiftMaintShmem *m, Oid db)
{
	int			idx = dbs_hash_find(m, db);
	SiftMaintDbState *spare = NULL;
	int			spare_idx = -1;

	if (idx >= 0)
		return &m->dbstate[idx];
	for (int i = 0; i < SIFT_MAINT_DBSTATE; i++)
	{
		SiftMaintDbState *e = &m->dbstate[i];

		if (e->db == InvalidOid)
		{
			spare = e;
			spare_idx = i;
			break;
		}
		bool		keep_e = e->rescan_needed || e->tail_deferred;
		bool		keep_spare = spare != NULL && (spare->rescan_needed || spare->tail_deferred);

		if (e->holds == 0 && (spare == NULL || (keep_spare && !keep_e) ||
							  (keep_spare == keep_e && e->until < spare->until)))
		{
			spare = e;
			spare_idx = i;
		}
	}
	if (spare != NULL)
	{
		if (spare->db != InvalidOid)
			dbs_hash_remove(m, spare_idx, spare->db);
		*spare = (SiftMaintDbState) {.db = db};
		dbs_hash_insert(m, spare_idx, db);
	}
	return spare;
}

bool
sift_maint_db_state_blocks(const SiftMaintDbState *e, TimestampTz now)
{
	return e->holds > 0 || e->until > now;
}

bool
sift_maint_db_held(const SiftMaintShmem *m, Oid db, TimestampTz now)
{
	int			idx = dbs_hash_find(m, db);

	return idx >= 0 && sift_maint_db_state_blocks(&m->dbstate[idx], now);
}

/* The queued requests of db say why they wait: their workers cannot connect */
static void
note_backoff(SiftMaintShmem *m, Oid db)
{
	int			d = m->db_dir_overflow == 0 ? sift_maint_db_dir_find(m, db) : -1;

	if (m->db_dir_overflow == 0)
		for (int i = d >= 0 ? m->db_dir[d].head : -1; i >= 0; i = m->slot[i].db_next)
			m->slot[i].last_skip = SIFT_SKIP_DB_CONNECT_BACKOFF;
	else
		for (uint32 at = 0; at < m->nqueued; at++)
			if (m->slot[m->queued[at]].db == db)
				m->slot[m->queued[at]].last_skip = SIFT_SKIP_DB_CONNECT_BACKOFF;
}

void
sift_maint_db_connect_failed(SiftMaintShmem *m, TimestampTz now, Oid db)
{
	SiftMaintDbState *e;

	sift_maint_begin(m);
	if ((e = entry_of(m, db)) != NULL)
	{
		e->backoff_us = e->backoff_us == 0 ? SIFT_MAINT_CONNECT_BACKOFF_US : Min(2 * e->backoff_us, SIFT_MAINT_CONNECT_BACKOFF_MAX_US);
		e->until = now + e->backoff_us;
		note_backoff(m, db);
	}
	sift_maint_end(m);
}

static SiftMaintDbState *
existing(SiftMaintShmem *m, Oid db)
{
	int			idx = dbs_hash_find(m, db);

	return idx >= 0 ? &m->dbstate[idx] : NULL;
}

/* The backoff of db ends; its holds stay, and an entry with none is free again */
static void
forget_backoff(SiftMaintShmem *m, SiftMaintDbState *e)
{
	e->backoff_us = 0;
	e->until = 0;
	if (e->holds == 0 && !e->rescan_needed && !e->tail_deferred && e->db != InvalidOid)
	{
		dbs_hash_remove(m, (int) (e - m->dbstate), e->db);
		e->db = InvalidOid;
	}
}

void
sift_maint_db_connected(SiftMaintShmem *m, Oid db)
{
	SiftMaintDbState *e;

	sift_shm_lock(&m->lock);
	if ((e = existing(m, db)) != NULL)
		forget_backoff(m, e);
	sift_shm_unlock(&m->lock);
}

bool
sift_maint_db_hold(SiftMaintShmem *m, Oid db)
{
	SiftMaintDbState *e;

	sift_shm_lock(&m->lock);
	if ((e = entry_of(m, db)) != NULL)
		e->holds++;
	sift_shm_unlock(&m->lock);
	return e != NULL;
}

void
sift_maint_db_release(SiftMaintShmem *m, Oid db)
{
	SiftMaintDbState *e;

	sift_shm_lock(&m->lock);
	e = existing(m, db);
	Assert(e != NULL && e->holds > 0);
	if (--e->holds == 0)
		forget_backoff(m, e);
	sift_shm_unlock(&m->lock);
}

StaticAssertDecl(sizeof(SiftMaintRelHold) == 24, "a rel hold is 24 bytes");

bool
sift_maint_rel_hold(SiftMaintShmem *m, const SiftMaintHost *host, Oid db, Oid rel, int procno)
{
	int			pid = host->self_pid();
	int			free_idx = -1;

	if (!OidIsValid(db) || !OidIsValid(rel))
		return false;
	sift_maint_begin(m);
	for (int i = 0; i < SIFT_MAINT_REL_HOLDS; i++)
	{
		SiftMaintRelHold *h = &m->rel_holds[i];

		if (h->count > 0 && h->db == db && h->rel == rel && h->pid == pid)
		{
			h->count++;
			h->procno = procno;
			sift_maint_end(m);
			return true;
		}
		if (h->count == 0 && free_idx < 0)
			free_idx = i;
	}
	if (free_idx >= 0 && m->rel_holds_active < SIFT_MAINT_REL_HOLDS)
	{
		m->rel_holds[free_idx] = (SiftMaintRelHold) {.db = db,.rel = rel,.pid = pid,.procno = procno,.count = 1};
		m->rel_holds_active++;
		sift_maint_end(m);
		return true;
	}
	sift_maint_end(m);
	return false;
}

void
sift_maint_rel_release(SiftMaintShmem *m, const SiftMaintHost *host, Oid db, Oid rel)
{
	int			pid = host->self_pid();

	sift_maint_begin(m);
	for (int i = 0; i < SIFT_MAINT_REL_HOLDS; i++)
	{
		SiftMaintRelHold *h = &m->rel_holds[i];

		if (h->count > 0 && h->db == db && h->rel == rel && h->pid == pid)
		{
			if (--h->count == 0)
			{
				memset(h, 0, sizeof(*h));
				m->rel_holds_active--;
			}
			break;
		}
	}
	sift_maint_end(m);
}

bool
sift_maint_rel_held(const SiftMaintShmem *m, Oid db, Oid rel)
{
	if (m->rel_holds_active == 0)
		return false;
	for (int i = 0; i < SIFT_MAINT_REL_HOLDS; i++)
	{
		const SiftMaintRelHold *h = &m->rel_holds[i];

		if (h->count > 0 && h->db == db && h->rel == rel)
			return true;
	}
	return false;
}

bool
sift_maint_rel_held_locked(SiftMaintShmem *m, Oid db, Oid rel)
{
	bool		held;

	sift_shm_lock_shared(&m->lock);
	held = sift_maint_rel_held(m, db, rel);
	sift_shm_unlock(&m->lock);
	return held;
}

bool
sift_maint_rel_claimed(SiftMaintShmem *m, Oid db, Oid rel)
{
	bool		found = false;

	sift_shm_lock_shared(&m->lock);
	for (uint32 k = 0; k < m->nclaimed; k++)
	{
		const SiftMaintSlot *s = &m->slot[m->claimed[k]];

		if (s->db == db && s->rel == rel)
		{
			found = true;
			break;
		}
	}
	sift_shm_unlock(&m->lock);
	return found;
}

int
sift_maint_rel_hold_wakes(const SiftMaintShmem *m, Oid db, Oid rel, int *procnos)
{
	int			n = 0;

	if (m->rel_holds_active == 0)
		return 0;
	for (int i = 0; i < SIFT_MAINT_REL_HOLDS; i++)
	{
		const SiftMaintRelHold *h = &m->rel_holds[i];

		if (h->count > 0 && h->procno >= 0 && (!OidIsValid(rel) || (h->db == db && h->rel == rel)))
			procnos[n++] = h->procno;
	}
	return n;
}

int
sift_maint_db_worker_count(const SiftMaintShmem *m, Oid db)
{
	int			n = 0;

	for (int w = 0; w < SIFT_MAINT_MAX_WORKERS; w++)
		n += m->worker[w].state != 0 && m->worker[w].db == db;
	return n;
}

int
sift_maint_db_workers(SiftMaintShmem *m, Oid db)
{
	int			n;

	sift_shm_lock(&m->lock);
	n = sift_maint_db_worker_count(m, db);
	sift_shm_unlock(&m->lock);
	return n;
}

void
sift_maint_db_mark_rescan(SiftMaintShmem *m, Oid db)
{
	SiftMaintDbState *e = entry_of(m, db);

	m->rescan_needed = true;
	if (e != NULL)
		e->rescan_needed = true;
}

static bool
clear_db_rescan(SiftMaintShmem *m, Oid db, bool *found)
{
	bool		any = false;
	int			idx = OidIsValid(db) ? dbs_hash_find(m, db) : -1;

	if (found != NULL)
		*found = false;
	if (idx >= 0 && m->dbstate[idx].rescan_needed)
	{
		SiftMaintDbState *e = &m->dbstate[idx];

		e->rescan_needed = false;
		if (e->holds == 0 && e->backoff_us == 0 && !e->tail_deferred)
		{
			dbs_hash_remove(m, idx, e->db);
			e->db = InvalidOid;
		}
		if (found != NULL)
			*found = true;
	}
	if (m->dbstate_active > 0)
	{
		for (int i = 0; i < SIFT_MAINT_DBSTATE; i++)
		{
			SiftMaintDbState *e = &m->dbstate[i];

			if (!OidIsValid(db) && e->db != InvalidOid && e->tail_deferred)
			{
				e->tail_deferred = false;
				e->rescan_needed = true;
			}
			if (e->rescan_needed)
			{
				any = true;
				if (OidIsValid(db))
					break;
			}
		}
	}
	return any;
}

void
sift_maint_db_clear_rescan(SiftMaintShmem *m, Oid db)
{
	bool		found;

	m->rescan_needed = clear_db_rescan(m, db, &found);
}

bool
sift_maint_take_rescan(SiftMaintShmem *m, Oid db)
{
	bool		take = false;

	if (!m->rescan_needed)
		return false;
	sift_maint_begin(m);
	if (m->rescan_needed && m->nrefused == 0 && m->nqueued + m->nclaimed < SIFT_MAINT_COALESCE_OCCUPANCY)
	{
		bool		found;
		bool		any = clear_db_rescan(m, db, &found);

		if (found || !any)
		{
			m->rescan_needed = any;
			take = true;
		}
	}
	sift_maint_end(m);
	return take;
}

bool
sift_maint_db_mark_tail_deferred(SiftMaintShmem *m, Oid db)
{
	SiftMaintDbState *e;
	bool		first = false;

	if (m == NULL || !OidIsValid(db))
		return false;
	sift_maint_begin(m);
	first = !m->tail_deferred;
	e = entry_of(m, db);
	m->tail_deferred = true;
	if (e != NULL)
		e->tail_deferred = true;
	sift_maint_end(m);
	return first;
}

void
sift_maint_db_promote_tail_deferred(SiftMaintShmem *m)
{
	if (m == NULL || !m->tail_deferred)
		return;
	sift_maint_begin(m);
	if (m->tail_deferred)
	{
		m->tail_deferred = false;
		m->rescan_needed = clear_db_rescan(m, InvalidOid, NULL);
		for (int i = 0; i < SIFT_MAINT_RECENT; i++)
			if (m->recent[i].skip == SIFT_SKIP_STANDBY_STREAM)
				m->recent[i].skip = SIFT_SKIP_NONE;
	}
	sift_maint_end(m);
}

Oid
sift_maint_db_rescan_next(const SiftMaintShmem *m, TimestampTz now, Oid skip)
{
	if (!m->rescan_needed || m->dbstate_active == 0)
		return InvalidOid;
	for (int i = 0; i < SIFT_MAINT_DBSTATE; i++)
	{
		const SiftMaintDbState *e = &m->dbstate[i];

		if (e->rescan_needed && e->db != skip && !sift_maint_db_state_blocks(e, now))
		{
			bool		has_worker = false;

			for (int w = 0; w < SIFT_MAINT_MAX_WORKERS && !has_worker; w++)
				has_worker = m->worker[w].state != 0 && m->worker[w].db == e->db;
			if (!has_worker)
				return e->db;
		}
	}
	return InvalidOid;
}

bool
sift_maint_has_work(SiftMaintShmem *m, const SiftMaintHost *host, Oid db, bool allow_cold)
{
	TimestampTz now = host->now();
	bool		found;

	sift_shm_lock(&m->lock);
	found = sift_maint_pick(m, db, allow_cold, false, now, PICK_BEST, NULL) >= 0;
	sift_shm_unlock(&m->lock);
	return found;
}

/* A request of the database is queued to run within SIFT_MAINT_DEFER_US (a step that found its lock busy or deferred itself): a dynamic worker that left now would leave it to no one */
bool
sift_maint_due_soon(SiftMaintShmem *m, const SiftMaintHost *host, Oid db)
{
	TimestampTz horizon = host->now() + SIFT_MAINT_DEFER_US;
	bool		found;

	sift_shm_lock(&m->lock);
	found = sift_maint_due_soon_idx(m, db, horizon);
	sift_shm_unlock(&m->lock);
	return found;
}

int
sift_maint_effective_max(int configured, int max_worker_processes, int bgworkers_other)
{
	int			reserve = max_worker_processes <= 3 ? 1 : Max(2, max_worker_processes / 4);

	return Max(0, Min(Min(sift_maint_workers_cap(configured, max_worker_processes), SIFT_MAINT_MAX_WORKERS), max_worker_processes - reserve - bgworkers_other));
}

SiftMaintMode
sift_maint_mode(bool async_maintenance, bool preloaded, bool table_ok, int worker_limit)
{
	if (!async_maintenance || worker_limit <= 0)
		return SIFT_MAINT_MODE_OFF;
	if (!table_ok)
		return SIFT_MAINT_MODE_LOCAL;
	return preloaded ? SIFT_MAINT_MODE_LAUNCHER : SIFT_MAINT_MODE_DYNAMIC;
}

bool
sift_maint_rel_has_other(SiftMaintShmem *m, Oid db, Oid rel, SiftMaintKind kind, uint64 skip_part_id)
{
	uint32		rb;
	bool		found = false;

	if (m == NULL)
		return false;
	rb = sift_maint_rel_bucket(db, rel);
	sift_shm_lock(&m->lock);
	for (int i = m->rel_head[rb]; i >= 0; i = m->slot[i].rel_next)
	{
		const SiftMaintSlot *s = &m->slot[i];

		if (s->db == db && s->rel == rel && s->state == SIFT_SLOT_QUEUED &&
			(s->kind == kind || s->kind == SIFT_MK_SLAB_FLUSH) &&
			(skip_part_id == 0 || s->part_id != skip_part_id))
		{
			found = true;
			break;
		}
	}
	for (uint32 k = 0; !found && k < m->nclaimed; k++)
	{
		const SiftMaintSlot *s = &m->slot[m->claimed[k]];

		if (s->db == db && s->rel == rel &&
			(s->kind == kind || s->kind == SIFT_MK_SLAB_FLUSH) &&
			s->part_id != skip_part_id)
			found = true;
	}
	sift_shm_unlock(&m->lock);
	return found;
}

static uint32
db_dir_slot(const SiftMaintShmem *m, Oid db)
{
	const uint32 mask = SIFT_MAINT_DB_DIR_HASH - 1;
	uint32		p = sift_fmix32(db) & mask;

	for (uint32 n = 0; n < SIFT_MAINT_DB_DIR_HASH; n++, p = (p + 1) & mask)
	{
		const int idx = m->db_dir_hash[p];

		if (idx < 0 || m->db_dir[idx].db == db)
			return p;
	}
	pg_unreachable();
}

int
sift_maint_db_dir_find(const SiftMaintShmem *m, Oid db)
{
	return m->db_dir_hash[db_dir_slot(m, db)];
}

int
sift_maint_db_dir_acquire(SiftMaintShmem *m, Oid db)
{
	const uint32 p = db_dir_slot(m, db);
	int			free_idx = -1;

	if (m->db_dir_hash[p] >= 0)
		return m->db_dir_hash[p];
	for (int w = 0; w < SIFT_MAINT_DB_DIR_WORDS; w++)
	{
		if (m->db_dir_free[w] != 0)
		{
			free_idx = w * 64 + pg_rightmost_one_pos64(m->db_dir_free[w]);
			m->db_dir_free[w] &= ~(UINT64CONST(1) << (free_idx % 64));
			break;
		}
	}
	if (free_idx < 0)
		return -1;
	m->db_dir[free_idx] = (SiftMaintDbDir) {.db = db,.count = 0,.cold_count = 0,.head = -1};
	m->db_dir_hash[p] = (int16) free_idx;
	return free_idx;
}

void
sift_maint_db_dir_release(SiftMaintShmem *m, int idx)
{
	uint32		mask = SIFT_MAINT_DB_DIR_HASH - 1;
	uint32		hole = db_dir_slot(m, m->db_dir[idx].db);

	Assert(m->db_dir_hash[hole] == idx);
	for (uint32 p = (hole + 1) & mask; m->db_dir_hash[p] >= 0; p = (p + 1) & mask)
	{
		uint32		home = sift_fmix32(m->db_dir[m->db_dir_hash[p]].db) & mask;

		if (((p - home) & mask) >= ((p - hole) & mask))
		{
			m->db_dir_hash[hole] = m->db_dir_hash[p];
			hole = p;
		}
	}
	m->db_dir_hash[hole] = -1;
	m->db_dir[idx] = (SiftMaintDbDir) {.db = InvalidOid,.head = -1};
	m->db_dir_free[idx / 64] |= UINT64CONST(1) << (idx % 64);
}
