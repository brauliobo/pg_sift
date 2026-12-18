/*
 * core/maint/snapshot.c - the coherent copy of the queue of maint_sched.h that sift.activity and sift.maint_pacer read.
 */
#include "core/maint/sched_pick.h"

#include "datatype/timestamp.h"

#include "core/hash.h"

SiftMaintRecent *
sift_maint_recent(SiftMaintShmem *m, Oid db, Oid rel, SiftMaintKind kind)
{
	uint32		i = sift_fmix64(sift_fold64(((uint64) db << 32) | rel, kind)) & (SIFT_MAINT_RECENT - 1);

	return &m->recent[i];
}

TimestampTz
sift_maint_debounce(SiftMaintShmem *m, const SiftMaintSlot *s, TimestampTz now)
{
	const SiftMaintRecent *r;
	TimestampTz until;

	if (s->kind == SIFT_MK_DERIVED_REFRESH)
		return sift_maint_refresh_debounce(m->part_key[s - m->slot].refresh, now);
	if (s->kind != SIFT_MK_TAIL_SHRINK)
		return 0;
	r = sift_maint_recent(m, s->db, s->rel, s->kind);
	if (r->skip != SIFT_SKIP_STANDBY_STREAM)
		return 0;
	until = r->at + 60 * USECS_PER_SEC;
	return r->db == s->db && r->rel == s->rel && r->kind == s->kind && until > now ? until : 0;
}

static int
row_order(const void *a, const void *b)
{
	const SiftMaintRow *x = a, *y = b;

	if (x->queued != y->queued)
		return x->queued ? 1 : -1;
	return x->priority != y->priority ? (x->priority < y->priority ? 1 : -1) : (x->rel > y->rel) - (x->rel < y->rel);
}

/* Why queued slot i waits now: the admission test it fails, named after what its last claim met while its deadline is ahead */
static SiftMaintSkip
queued_blocker(const SiftMaintShmem *m, const SiftMaintAdmission *a, int i, TimestampTz *until)
{
	static const SiftMaintSkip met[SIFT_MAINT_OUTCOMES] = {
		[SIFT_MSTEP_DONE] = SIFT_SKIP_DEBOUNCE, [SIFT_MSTEP_MORE] = SIFT_SKIP_DEBOUNCE, [SIFT_MSTEP_BUSY] = SIFT_SKIP_PEER,
		[SIFT_MSTEP_DEFERRED] = SIFT_SKIP_PACER_OLTP, [SIFT_MSTEP_FAILED] = SIFT_SKIP_ERROR, [SIFT_MSTEP_GONE] = SIFT_SKIP_DEBOUNCE,
		[SIFT_MAINT_REAPED] = SIFT_SKIP_ERROR
	};
	const SiftMaintSlot *s = &m->slot[i];
	SiftMaintSkip why = sift_maint_admission_blocker(m, a, i);

	*until = why == SIFT_SKIP_DEBOUNCE ? s->not_before : 0;
	if (why != SIFT_SKIP_DEBOUNCE)
		return why;
	return s->last_skip != SIFT_SKIP_NONE ? (SiftMaintSkip) s->last_skip : met[m->tally[i].last];
}

static int
copy_slot(const SiftMaintShmem *m, const SiftMaintAdmission *a, int i, SiftMaintRow *rows, SiftMaintStatus *st, int *n)
{
	const SiftMaintSlot *s = &m->slot[i];

	if (m->khash[i] == 0 || s->state == SIFT_SLOT_FREE)
		return 0;
	if (s->tier >= SIFT_TIERS)
		return -1;
	if (rows != NULL)
	{
		TimestampTz now = a->now;
		TimestampTz until = 0;
		SiftMaintSkip blocker = s->state == SIFT_SLOT_QUEUED ? queued_blocker(m, a, i, &until) : SIFT_SKIP_NONE;

		if (*n >= SIFT_MAINT_SLOTS)
			return -1;
		SiftMaintLive live = s->state == SIFT_SLOT_CLAIMED ?
			m->live[s->active_pos % SIFT_MAINT_MAX_WORKERS] : (SiftMaintLive) {0};
		uint64		done = s->state == SIFT_SLOT_CLAIMED ? s->done + live.done : s->done;
		uint64		total = s->state == SIFT_SLOT_CLAIMED && live.total > 0 ?
			Max(s->total, s->done + live.total) : s->total;
		uint64		bytes_written = s->state == SIFT_SLOT_CLAIMED ?
			s->bytes_written + live.bytes_written : s->bytes_written;

		if (total > 0)
			total = Max(total, done);
		rows[(*n)++] = (SiftMaintRow) {
			.pid = s->pid, .db = s->db, .rel = s->rel, .part_id = s->part_id, .kind = (SiftMaintKind) s->kind,
			.tier = (SiftPacerTier) s->tier, .phase = (SiftMaintPhase) s->phase, .done = done, .total = total,
			.bytes_written = bytes_written, .live = live, .queued = s->state == SIFT_SLOT_QUEUED,
			.priority = s->state == SIFT_SLOT_QUEUED ? sift_maint_aged_score(s->score, (SiftPacerTier) s->tier, s->enqueued_at, now) : s->score,
			.started_at = s->state == SIFT_SLOT_QUEUED ? s->enqueued_at : s->claimed_at,
			.not_before = s->state == SIFT_SLOT_QUEUED ? s->not_before : 0,
			.last_skip = (SiftMaintSkip) s->last_skip, .last_sqlstate = s->last_sqlstate,
			.blocker = blocker, .blocked_until = until, .first_due = m->first_due[i], .tally = m->tally[i]};
	}
	if (s->state == SIFT_SLOT_QUEUED)
		st->queued[s->tier]++;
	else
		st->claimed++;
	return 0;
}

static int
copy_rows(SiftMaintShmem *m, TimestampTz now, SiftMaintRow *rows, SiftMaintStatus *st)
{
	uint32		nq = m->nqueued,
				nc = m->nclaimed;
	int			n = 0;
	SiftMaintAdmission a;

	memset(st, 0, sizeof(*st));
	if (nq > SIFT_MAINT_SLOTS || nc > SIFT_MAINT_SLOTS || nc > SIFT_MAINT_MAX_WORKERS)
		return -1;
	StaticAssertDecl(SIFT_MAINT_SLOTS <= PG_UINT16_MAX + 1, "queued/claimed slot indexes fit in uint16");
	if (rows != NULL)
		sift_maint_admission(m, now, &a);
	for (uint32 at = 0; at < nq; at++)
		if (copy_slot(m, &a, m->queued[at], rows, st, &n) < 0)
			return -1;
	for (uint32 at = 0; at < nc; at++)
		if (copy_slot(m, &a, m->claimed[at], rows, st, &n) < 0)
			return -1;
	for (int i = 0; rows != NULL && n < SIFT_MAINT_SLOTS && i < SIFT_MAINT_RECENT; i++)
	{
		const SiftMaintRecent *r = &m->recent[i];

		if (r->skip == SIFT_SKIP_STANDBY_STREAM)
			rows[n++] = (SiftMaintRow) {.db = r->db,.rel = r->rel,.kind = r->kind,.tier = SIFT_TIER_P3,
				.phase = SIFT_PHASE_TRUNCATE,.started_at = r->at,.last_skip = r->skip};
	}
	st->stats = m->stats;
	for (int i = 0; i < SIFT_MAINT_COALESCED_SHARDS; i++)
		st->stats.coalesced += pg_atomic_read_u64(&m->coalesced[i].n);
	return n;
}

/* A P2 or P3 job the other tests let through still waits while the pacer holds the cold work of its database back: the probe of the picker, read only, once per database in a row */
static void
pacer_blockers(const SiftMaintHost *host, SiftMaintRow *rows, int n, TimestampTz now)
{
	Oid			db = InvalidOid;
	bool		waits = false;

	for (int k = 0; k < n && host->defer_cold != NULL; k++)
	{
		const SiftMaintRow *r = &rows[k];

		if (!r->queued || r->blocker != SIFT_SKIP_NONE || r->tier <= SIFT_TIER_P1 || sift_maint_defer_starved(r->first_due, now))
			continue;
		if (rows[k].db != db)
			waits = host->defer_cold(db = rows[k].db);
		if (waits)
			rows[k].blocker = SIFT_SKIP_PACER_OLTP;
	}
}

int
sift_maint_snapshot(SiftMaintShmem *m, const SiftMaintHost *host, SiftMaintRow *rows, SiftMaintStatus *status)
{
	TimestampTz now = host->now();
	int			n = -1;

	for (int t = 0; t < SIFT_MAINT_SNAP_TRIES && n < 0; t++)
	{
		uint32		seq = pg_atomic_read_u32(&m->seq);
		int			got;

		if (seq & 1)
			continue;
		pg_read_barrier();
		got = copy_rows(m, now, rows, status);
		pg_read_barrier();
		if (got >= 0 && pg_atomic_read_u32(&m->seq) == seq)
			n = got;
	}
	if (n < 0)
	{
		sift_shm_lock(&m->lock);
		n = copy_rows(m, now, rows, status);
		sift_shm_unlock(&m->lock);
	}
	status->workers_active = pg_atomic_read_u32(&m->active_workers);
	status->workers_max = pg_atomic_read_u32(&m->max_workers);
	if (rows == NULL)
		return n;
	pacer_blockers(host, rows, n, now);
	qsort(rows, n, sizeof(SiftMaintRow), row_order);
	return n;
}

static void
clear_job_err_locked(SiftMaintShmem *m, Oid db, Oid rel, SiftMaintKind kind)
{
	for (int i = 0; i < SIFT_MAINT_JOB_ERRS; i++)
		if (m->job_errs[i].sqlstate != 0 && m->job_errs[i].db == db &&
			m->job_errs[i].rel == rel && m->job_errs[i].kind == (uint8) kind)
			memset(&m->job_errs[i], 0, sizeof(m->job_errs[i]));
}

void
sift_maint_note_job_err(SiftMaintShmem *m, Oid db, Oid rel, SiftMaintKind kind, uint32 sqlstate, const char *detail)
{
	int			free_idx = -1;
	int			idx = -1;

	if (m == NULL || sqlstate == 0)
		return;
	sift_maint_begin(m);
	for (int i = 0; i < SIFT_MAINT_JOB_ERRS; i++)
	{
		if (m->job_errs[i].sqlstate != 0 && m->job_errs[i].db == db &&
			m->job_errs[i].rel == rel && m->job_errs[i].kind == (uint8) kind)
		{
			idx = i;
			break;
		}
		if (free_idx < 0 && m->job_errs[i].sqlstate == 0)
			free_idx = i;
	}
	if (idx < 0)
	{
		idx = free_idx >= 0 ? free_idx : (int) sift_ring_take(&m->job_errs_next, SIFT_MAINT_JOB_ERRS - 1, "maint_job_errs");
		memset(&m->job_errs[idx], 0, sizeof(m->job_errs[idx]));
		m->job_errs[idx].db = db;
		m->job_errs[idx].rel = rel;
		m->job_errs[idx].kind = (uint8) kind;
	}
	m->job_errs[idx].sqlstate = sqlstate;
	if (m->job_errs[idx].detail[0] == '\0' && detail != NULL && detail[0] != '\0')
	{
		Size		len = strlen(detail);

		if (len >= SIFT_MAINT_ERR_DETAIL_LEN)
			len = SIFT_MAINT_ERR_DETAIL_LEN - 1;
		memcpy(m->job_errs[idx].detail, detail, len);
		m->job_errs[idx].detail[len] = '\0';
	}
	sift_maint_end(m);
}

void
sift_maint_clear_job_err(SiftMaintShmem *m, Oid db, Oid rel, SiftMaintKind kind)
{
	if (m == NULL)
		return;
	sift_maint_begin(m);
	clear_job_err_locked(m, db, rel, kind);
	for (int i = m->rel_head[sift_maint_rel_bucket(db, rel)]; i >= 0; i = m->slot[i].rel_next)
	{
		SiftMaintSlot *s = &m->slot[i];

		if (s->db == db && s->rel == rel && s->kind == (uint8) kind && s->state != SIFT_SLOT_FREE)
		{
			s->last_sqlstate = 0;
			if (s->last_skip == SIFT_SKIP_ERROR)
				s->last_skip = SIFT_SKIP_NONE;
		}
	}
	sift_maint_end(m);
}

SiftMaintRelState
sift_maint_rel_state(SiftMaintShmem *m, Oid db, Oid rel)
{
	SiftMaintRelState st = {0};
	TimestampTz last = 0;
	uint32		err_sqlstate = 0;
	const SiftMaintRecent *r;

	sift_shm_lock(&m->lock);
	for (int i = m->rel_head[sift_maint_rel_bucket(db, rel)]; i >= 0; i = m->slot[i].rel_next)
	{
		const SiftMaintSlot *s = &m->slot[i];

		if (s->db != db || s->rel != rel || s->state == SIFT_SLOT_FREE)
			continue;
		st.running |= s->state == SIFT_SLOT_CLAIMED;
		if (s->state == SIFT_SLOT_QUEUED && s->not_before > 0 && (st.next_retry == 0 || s->not_before < st.next_retry))
			st.next_retry = s->not_before;
		if (s->last_sqlstate != 0)
			err_sqlstate = s->last_sqlstate;
		if (s->last_skip != SIFT_SKIP_NONE && s->enqueued_at >= last)
		{
			last = s->enqueued_at;
			st.last_skip = (SiftMaintSkip) s->last_skip;
			st.last_sqlstate = s->last_sqlstate;
		}
	}
	r = sift_maint_recent(m, db, rel, SIFT_MK_TAIL_SHRINK);
	if (r->db == db && r->rel == rel && r->kind == SIFT_MK_TAIL_SHRINK && r->at >= last && r->skip != SIFT_SKIP_NONE)
		st.last_skip = r->skip;
	if (st.last_sqlstate == 0)
		st.last_sqlstate = err_sqlstate;
	for (int i = 0; i < SIFT_MAINT_JOB_ERRS; i++)
	{
		if (m->job_errs[i].sqlstate != 0 && m->job_errs[i].db == db && m->job_errs[i].rel == rel)
		{
			if (st.last_sqlstate == 0)
				st.last_sqlstate = m->job_errs[i].sqlstate;
			if (st.err_detail[0] == '\0' && m->job_errs[i].detail[0] != '\0')
				memcpy(st.err_detail, m->job_errs[i].detail, sizeof(st.err_detail));
			break;
		}
	}
	sift_shm_unlock(&m->lock);
	return st;
}

const char *
sift_maint_skip_name(SiftMaintSkip why)
{
	static const char *const names[SIFT_SKIP_N] = {
		[SIFT_SKIP_NONE] = "none", [SIFT_SKIP_LOCK_BUSY] = "lock_busy", [SIFT_SKIP_PACER_OLTP] = "pacer_oltp", [SIFT_SKIP_UNSETTLED_DV] = "unsettled_dv",
		[SIFT_SKIP_ERROR] = "error", [SIFT_SKIP_DB_CONNECT_BACKOFF] = "db_connect_backoff", [SIFT_SKIP_QUARANTINED] = "quarantined",
		[SIFT_SKIP_PREPARED_XACT] = "prepared_xact", [SIFT_SKIP_STANDBY_STREAM] = "standby_stream", [SIFT_SKIP_STANDBY_LAG] = "standby_lag",
		[SIFT_SKIP_STORAGE_BACKPRESSURE] = "storage_backpressure",
		[SIFT_SKIP_INSUFFICIENT_RELOC_SPACE] = "insufficient_reloc_space",
		[SIFT_SKIP_SNAPSHOT_HELD] = "snapshot_held",
		[SIFT_SKIP_DEP_QUARANTINED] = "dep_quarantined",
		[SIFT_SKIP_UNSUPPORTED_CAP] = "unsupported_cap",
		[SIFT_SKIP_CAP_REACHED] = "cap_reached",
		[SIFT_SKIP_PAUSED] = "paused",
		[SIFT_SKIP_BUDGET_EXHAUSTED] = "budget_exhausted",
		[SIFT_SKIP_ALREADY_CLEAN] = "already_clean", [SIFT_SKIP_DEBOUNCE] = "debounce", [SIFT_SKIP_PEER] = "peer"
	};

	return (unsigned) why < SIFT_SKIP_N ? names[why] : "unknown";
}

void
sift_maint_note_skip(SiftMaintShmem *m, const SiftMaintClaim *claim, int pid, SiftMaintSkip why, uint32 sqlstate)
{
	SiftMaintSlot *s = &m->slot[claim->slot];

	sift_maint_begin(m);
	if (s->state == SIFT_SLOT_CLAIMED && s->gen == claim->gen && s->pid == pid)
	{
		s->last_skip = (uint8) why;
		s->last_sqlstate = why == SIFT_SKIP_NONE ? 0 : sqlstate != 0 ? sqlstate : s->last_sqlstate;
		if (why == SIFT_SKIP_NONE)
			clear_job_err_locked(m, s->db, s->rel, (SiftMaintKind) s->kind);
	}
	sift_maint_end(m);
}

void
sift_maint_note_unsettled(SiftMaintShmem *m, const SiftMaintClaim *claim, int pid, uint64 horizon)
{
	SiftMaintSlot *s = &m->slot[claim->slot];

	sift_maint_begin(m);
	if (s->state == SIFT_SLOT_CLAIMED && s->gen == claim->gen && s->pid == pid)
		m->unsettled_horizon[claim->slot] = horizon;
	sift_maint_end(m);
}

void
sift_maint_progress(SiftMaintShmem *m, const SiftMaintClaim *claim, SiftMaintPhase phase, uint64 done, uint64 total, uint64 bytes, const SiftMaintLive *live)
{
	SiftMaintSlot *s = &m->slot[claim->slot];

	sift_maint_begin(m);
	if (s->state == SIFT_SLOT_CLAIMED && s->gen == claim->gen)
	{
		SiftMaintLive *lv = &m->live[s->active_pos % SIFT_MAINT_MAX_WORKERS];

		s->phase = phase;
		lv->done = Max(lv->done, done);
		lv->total = total > 0 ? Max(lv->total, Max(total, lv->done)) : lv->total;
		lv->bytes_written = Max(lv->bytes_written, bytes);
		lv->wal_bytes = live->wal_bytes;
		lv->object_bytes = live->object_bytes;
		lv->aux_workers = live->aux_workers;
	}
	sift_maint_end(m);
}

const char *
sift_maint_outcome_name(int outcome)
{
	static const char *const names[SIFT_MAINT_OUTCOMES] = {
		[SIFT_MSTEP_DONE] = "done", [SIFT_MSTEP_MORE] = "more", [SIFT_MSTEP_BUSY] = "busy", [SIFT_MSTEP_DEFERRED] = "deferred",
		[SIFT_MSTEP_FAILED] = "failed", [SIFT_MSTEP_GONE] = "gone", [SIFT_MAINT_REAPED] = "reaped"
	};

	return (unsigned) outcome < SIFT_MAINT_OUTCOMES ? names[outcome] : "unknown";
}

void
sift_maint_tally_end(SiftMaintShmem *m, int i, int outcome, uint64 wal_bytes)
{
	SiftMaintTally *t = &m->tally[i];

	t->outcome[outcome]++;
	t->last = (uint8) outcome;
	t->wal_bytes += wal_bytes;
}
