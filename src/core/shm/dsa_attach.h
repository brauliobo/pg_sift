#ifndef SIFT_SHM_DSA_ATTACH_H
#define SIFT_SHM_DSA_ATTACH_H

#include "access/xlog.h"
#include "miscadmin.h"
#include "storage/lwlock.h"
#include "utils/dsa.h"
#include "utils/memutils.h"

#include "core/shm/budget.h"
#include "core/shm/dsmreg.h"

typedef struct SiftShmDsa
{
	/* The first aligned word of a warm DSM control lets the registry unpin its DSA across builds. */
	dsa_handle	handle;
	LWLock		lock;
	bool		pinned;
	uint32		users;
} SiftShmDsa;

static inline void
sift_shm_dsa_init(SiftShmDsa *shared, int tranche)
{
	LWLockInitialize(&shared->lock, tranche);
	shared->handle = DSA_HANDLE_INVALID;
}

static inline dsa_area *
sift_shm_dsa_attach(SiftShmDsa *shared, int tranche, dsa_area **local, MemoryContext *cx, bool *registered,
				   bool create, bool keep, const char *ctx_name, const char *test_name,
				   pg_on_exit_callback leave, Datum arg)
{
	MemoryContext old = CurrentMemoryContext;
	dsa_area   *volatile a = NULL;
	uint32		holdoff;

	if (*local != NULL || sift_shm_is_exiting())
		return *local;
	LWLockAcquire(&shared->lock, LW_EXCLUSIVE);
	if (!create && shared->handle == DSA_HANDLE_INVALID)
	{
		LWLockRelease(&shared->lock);
		return NULL;
	}
	holdoff = InterruptHoldoffCount;
	PG_TRY();
	{
#if defined(SIFT_TESTING) && !defined(SIFT_BC_STANDALONE)
		if (test_name != NULL && sift_test_dsm_fail != NULL && strstr(sift_test_dsm_fail, test_name) != NULL)
			ereport(ERROR, (errcode(ERRCODE_INSUFFICIENT_RESOURCES), errmsg("sift test: DSA attach failed (%s)", test_name)));	/* check-errors: allow */
#endif
		/* MEM[MEM-IDLE-13]: backend-local handles for shared DSA caches */
		*cx = sift_shm_create_context(ctx_name);
		MemoryContextSwitchTo(*cx);
		if (shared->handle != DSA_HANDLE_INVALID)
			a = dsa_attach(shared->handle);
		else
		{
			/* MEM[MEM-CORE-10]: DSM-backed areas for shared snapshots, blocks, hashes and leases */
			a = dsa_create(tranche);
			if (keep || RecoveryInProgress())
			{
				dsa_pin(a);
				shared->pinned = true;
			}
			shared->handle = dsa_get_handle(a);
		}
		dsa_pin_mapping(a);
	}
	PG_CATCH();
	{
		ErrorData  *e;
		bool		shortage;

		InterruptHoldoffCount = holdoff;
		LWLockRelease(&shared->lock);
		MemoryContextSwitchTo(old);
		sift_shm_drop_context(cx);
		e = CopyErrorData();
		shortage = ERRCODE_TO_CATEGORY(e->sqlerrcode) == ERRCODE_INSUFFICIENT_RESOURCES;
		FreeErrorData(e);
		if (!shortage)
			PG_RE_THROW();
		FlushErrorState();
		a = NULL;
	}
	PG_END_TRY();
	if (a == NULL)
		return NULL;
	*local = a;
	shared->users++;
	LWLockRelease(&shared->lock);
	MemoryContextSwitchTo(old);
	if (!*registered)
	{
		sift_shm_register_dsa_exit(leave, arg);
		*registered = true;
	}
	return a;
}

#endif
