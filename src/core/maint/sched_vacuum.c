#include "core/shm/budget.h"
#include "core/maint/sched.h"

#include "access/xact.h"
#include "miscadmin.h"
#include "access/parallel.h"
#include "storage/ipc.h"
#include "storage/latch.h"
#include "storage/proc.h"

#include "core/dispatch.h"
#include "core/sift.h"
#include "core/waits.h"

#define REL_HELD_MAX	16

typedef struct HeldRel
{
	Oid			db;
	Oid			rel;
	SubTransactionId subxid;
	uint64		sweep_seq;
	bool		settled;
} HeldRel;

static HeldRel rel_held[REL_HELD_MAX];
static int	n_rel_held;

static void
rel_hold_release_all_quiet(bool committed)
{
	SiftMaintShmem *m;

	if (n_rel_held == 0)
		return;
	if ((m = sift_maint_table()) == NULL)
	{
		n_rel_held = 0;
		return;
	}
	HOLD_INTERRUPTS();
	SIFT_PG_TRY_QUIET();
	{
		while (n_rel_held > 0)
		{
			HeldRel		h = rel_held[--n_rel_held];

			if (committed && h.settled)
				sift_maint_rel_purge_vacuum(m, h.db, h.rel, h.sweep_seq);
			sift_maint_rel_release(m, &sift_maint_server_host, h.db, h.rel);
		}
		sift_maint_wake_here();
	}
	SIFT_PG_CATCH_QUIET();
	{
		FlushErrorState();
	}
	SIFT_PG_END_TRY_QUIET();
	RESUME_INTERRUPTS();
}

static void
rel_hold_exit_cb(int code pg_attribute_unused(), Datum arg pg_attribute_unused())
{
	rel_hold_release_all_quiet(false);
}

static void
rel_hold_xact_cb(XactEvent event, void *arg pg_attribute_unused())
{
	if (n_rel_held == 0 || (event != XACT_EVENT_COMMIT && event != XACT_EVENT_ABORT && event != XACT_EVENT_PREPARE))
		return;
	rel_hold_release_all_quiet(event == XACT_EVENT_COMMIT);
}

static void
rel_hold_subxact_cb(SubXactEvent event, SubTransactionId mySubid, SubTransactionId parentSubid, void *arg pg_attribute_unused())
{
	SiftMaintShmem *m;
	bool		released = false;

	if (n_rel_held == 0 || (event != SUBXACT_EVENT_ABORT_SUB && event != SUBXACT_EVENT_COMMIT_SUB))
		return;
	if (event == SUBXACT_EVENT_COMMIT_SUB)
	{
		for (int i = 0; i < n_rel_held; i++)
			if (rel_held[i].subxid >= mySubid)
				rel_held[i].subxid = parentSubid;
		return;
	}
	if ((m = sift_maint_table()) == NULL)
	{
		for (int i = n_rel_held - 1; i >= 0; i--)
			if (rel_held[i].subxid >= mySubid)
				rel_held[i] = rel_held[--n_rel_held];
		return;
	}
	HOLD_INTERRUPTS();
	SIFT_PG_TRY_QUIET();
	{
		for (int i = n_rel_held - 1; i >= 0; i--)
			if (rel_held[i].subxid >= mySubid)
			{
				HeldRel		h = rel_held[i];

				rel_held[i] = rel_held[--n_rel_held];
				sift_maint_rel_release(m, &sift_maint_server_host, h.db, h.rel);
				released = true;
			}
		if (released)
			sift_maint_wake_here();
	}
	SIFT_PG_CATCH_QUIET();
	{
		FlushErrorState();
	}
	SIFT_PG_END_TRY_QUIET();
	RESUME_INTERRUPTS();
}

static int
held_relation(Oid relid)
{
	for (int i = n_rel_held - 1; i >= 0; i--)
		if (rel_held[i].db == MyDatabaseId && rel_held[i].rel == relid)
			return i;
	return -1;
}

bool
sift_maint_rel_vacuum_begin(Oid relid, bool capture_cutoff)
{
	static bool hooked;
	SiftMaintShmem *m;
	int held;

	if (!OidIsValid(relid) || RecoveryInProgress() || IsParallelWorker())
		return false;
	if (held_relation(relid) >= 0)
		return true;
	if ((m = sift_maint_table()) == NULL)
		return false;
	if (!hooked)
	{
		sift_shm_register_before_exit(rel_hold_exit_cb, (Datum) 0);
		sift_xact_callback(rel_hold_xact_cb, NULL);
		sift_subxact_callback(rel_hold_subxact_cb, NULL);
		hooked = true;
	}
	sift_xact_touch();
	if (n_rel_held >= REL_HELD_MAX)
		return false;
	if (!sift_maint_rel_hold(m, &sift_maint_server_host, MyDatabaseId, relid, MyProcNumber))
	{
		(void) sift_maint_reap(m, &sift_maint_server_host);
		if (!sift_maint_rel_hold(m, &sift_maint_server_host, MyDatabaseId, relid, MyProcNumber))
			return false;
	}
	held = n_rel_held++;
	rel_held[held] = (HeldRel) {.db = MyDatabaseId,.rel = relid,.subxid = GetCurrentSubTransactionId()};
	PG_TRY();
	{
		while (sift_maint_rel_claimed(m, MyDatabaseId, relid))
		{
			CHECK_FOR_INTERRUPTS();
			(void) WaitLatch(MyLatch, WL_LATCH_SET | WL_TIMEOUT | WL_EXIT_ON_PM_DEATH,
							 5, sift_wait_event(SIFT_WAIT_NAP));
			ResetLatch(MyLatch);
			(void) sift_maint_reap(m, &sift_maint_server_host);
		}
	}
	PG_CATCH();
	{
		sift_maint_rel_vacuum_end(relid, false, false);
		PG_RE_THROW();
	}
	PG_END_TRY();
	if (capture_cutoff)
		rel_held[held].sweep_seq = sift_maint_request_seq(m);
	return true;
}

void
sift_maint_rel_vacuum_compacted(Oid relid, const struct SiftU64Set *parts)
{
	int held = held_relation(relid);

	if (held >= 0)
		sift_maint_part_purge_vacuum(sift_maint_table(), MyDatabaseId, relid, parts, rel_held[held].sweep_seq);
}

void
sift_maint_rel_vacuum_end(Oid relid, bool succeeded, bool keep_hold)
{
	SiftMaintShmem *m;

	if (!OidIsValid(relid) || n_rel_held == 0)
		return;
	for (int i = n_rel_held - 1; i >= 0; i--)
	{
		if (rel_held[i].db == MyDatabaseId && rel_held[i].rel == relid)
		{
			uint64 sweep_seq = rel_held[i].sweep_seq;

			if (keep_hold)
			{
				rel_held[i].settled = succeeded;
				return;
			}
			rel_held[i] = rel_held[--n_rel_held];
			if ((m = sift_maint_table()) != NULL)
			{
				if (succeeded)
					sift_maint_rel_purge_vacuum(m, MyDatabaseId, relid, sweep_seq);
				sift_maint_rel_release(m, &sift_maint_server_host, MyDatabaseId, relid);
				sift_maint_wake_here();
			}
			break;
		}
	}
}
