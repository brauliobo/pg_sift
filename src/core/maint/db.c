/*
 * core/maint/db.c - what the queue of maint_sched.h knows of each database: the backoff after a refused connection and the hold while a statement waits for the workers of the database to leave.
 */
#include "core/maint/sched.h"

#include "datatype/timestamp.h"

/* The entry of db: its own, else a free one, else the backoff that ends first (a hold is never taken from a statement that waits on it); NULL when every entry is held. The caller holds the lock of the table */
static SiftMaintDbState *
entry_of(SiftMaintShmem *m, Oid db)
{
	SiftMaintDbState *spare = NULL;

	for (int i = 0; i < SIFT_MAINT_DBSTATE; i++)
	{
		SiftMaintDbState *e = &m->dbstate[i];

		if (e->db == db)
			return e;
		if (e->holds == 0 && (spare == NULL || (spare->rescan_needed && !e->rescan_needed) ||
							  (spare->rescan_needed == e->rescan_needed && e->until < spare->until)))
			spare = e;
	}
	if (spare != NULL)
		*spare = (SiftMaintDbState) {.db = db};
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
	for (int i = 0; i < SIFT_MAINT_DBSTATE; i++)
		if (m->dbstate[i].db == db && sift_maint_db_state_blocks(&m->dbstate[i], now))
			return true;
	return false;
}

uint32
sift_maint_db_connect_failed(SiftMaintShmem *m, TimestampTz now, Oid db)
{
	SiftMaintDbState *e;
	uint32		failures = 0;

	sift_shm_lock(&m->lock);
	if ((e = entry_of(m, db)) != NULL)
	{
		failures = ++e->failures;
		e->until = now + Min((TimestampTz) SIFT_MAINT_CONNECT_BACKOFF_US << Min(failures - 1, 5), SIFT_MAINT_CONNECT_BACKOFF_MAX_US);
	}
	sift_shm_unlock(&m->lock);
	return failures;
}

static SiftMaintDbState *
existing(SiftMaintShmem *m, Oid db)
{
	for (int i = 0; i < SIFT_MAINT_DBSTATE; i++)
		if (m->dbstate[i].db == db)
			return &m->dbstate[i];
	return NULL;
}

/* The backoff of db ends; its holds stay, and an entry with none is free again */
static void
forget_backoff(SiftMaintDbState *e)
{
	e->failures = 0;
	e->until = 0;
	if (e->holds == 0 && !e->rescan_needed)
		e->db = InvalidOid;
}

void
sift_maint_db_connected(SiftMaintShmem *m, Oid db)
{
	SiftMaintDbState *e;

	sift_shm_lock(&m->lock);
	if ((e = existing(m, db)) != NULL)
		forget_backoff(e);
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
		forget_backoff(e);
	sift_shm_unlock(&m->lock);
}

int
sift_maint_db_workers(SiftMaintShmem *m, Oid db)
{
	int			n = 0;

	sift_shm_lock(&m->lock);
	for (int w = 0; w < SIFT_MAINT_MAX_WORKERS; w++)
		n += m->worker[w].state != 0 && m->worker[w].db == db;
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

	*found = false;
	for (int i = 0; i < SIFT_MAINT_DBSTATE; i++)
	{
		SiftMaintDbState *e = &m->dbstate[i];

		if (e->db == db && e->rescan_needed)
		{
			e->rescan_needed = false;
			if (e->holds == 0 && e->failures == 0)
				e->db = InvalidOid;
			*found = true;
		}
		else if (e->rescan_needed)
			any = true;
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

Oid
sift_maint_db_rescan_next(const SiftMaintShmem *m, TimestampTz now)
{
	for (int i = 0; i < SIFT_MAINT_DBSTATE; i++)
	{
		const SiftMaintDbState *e = &m->dbstate[i];

		if (e->rescan_needed && !sift_maint_db_state_blocks(e, now))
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
