/*
 * shm_port.h - the host services the shared-memory write layer needs: a lock, a wake-up, a wait, interrupt holding, an exit callback and
 * error cleanup. The server build maps them to LWLock and latches; SIFT_SHM_STANDALONE maps them to pthreads so the same
 * combiner code runs under a multi-threaded sanitizer test without a server.
 */
#ifndef SIFT_SHM_PORT_H
#define SIFT_SHM_PORT_H

#include "postgres.h"

#include "port/atomics.h"
#include "port/pg_bitutils.h"

#ifdef SIFT_SHM_STANDALONE

#include <pthread.h>
#include <sched.h>
#include <semaphore.h>
#include <setjmp.h>

#define SIFT_SHM_MAX_PROCS	128

typedef pthread_mutex_t SiftShmLock;

extern sem_t sift_shm_sems[SIFT_SHM_MAX_PROCS];
extern __thread int sift_shm_procno;
extern __thread sigjmp_buf *sift_shm_jmp;

/* The harness wakes the waiters and runs the exit callbacks of its threads */
extern void sift_shm_wake(int procno);
extern void sift_shm_before_exit(void (*fn) (int code, Datum arg));

#define SIFT_SHM_BACKEND_LOCAL	static __thread


static inline int
sift_shm_my_procno(void)
{
	return sift_shm_procno;
}

static inline void
sift_shm_lock_init(SiftShmLock *lock, int tranche_id)
{
	(void) tranche_id;
	pthread_mutex_init(lock, NULL);
}

static inline void
sift_shm_lock(SiftShmLock *lock)
{
	pthread_mutex_lock(lock);
}

static inline void
sift_shm_lock_shared(SiftShmLock *lock)
{
	pthread_mutex_lock(lock);
}

static inline bool
sift_shm_lock_try(SiftShmLock *lock)
{
	return pthread_mutex_trylock(lock) == 0;
}

static inline void
sift_shm_unlock(SiftShmLock *lock)
{
	pthread_mutex_unlock(lock);
}

static inline void
sift_shm_wait(void)
{
	while (sem_wait(&sift_shm_sems[sift_shm_procno]) != 0)
		;
}

static inline void
sift_shm_wait_done(void)
{
}

#define SIFT_SHM_HOLD_INTERRUPTS()
#define SIFT_SHM_RESUME_INTERRUPTS()
#ifndef SIFT_SHM_INTERRUPTS_HOOK
static inline bool
sift_shm_interrupts_pending(void)
{
	return false;
}

static inline void
sift_shm_check_interrupts(void)
{
}
#endif
static inline void
sift_shm_backoff(int tries)
{
	(void) tries;
}
#define SIFT_SHM_TRY()		do { sigjmp_buf *sift_shm_save = sift_shm_jmp; sigjmp_buf sift_shm_here; if (sigsetjmp(sift_shm_here, 0) == 0) { sift_shm_jmp = &sift_shm_here;
#define SIFT_SHM_CATCH()	sift_shm_jmp = sift_shm_save; } else { sift_shm_jmp = sift_shm_save;
#define SIFT_SHM_END_TRY()	} } while (0)
#define SIFT_SHM_RETHROW()	siglongjmp(*sift_shm_jmp, 1)

#else

#include "miscadmin.h"
#include "storage/s_lock.h"
#include "storage/ipc.h"
#include "storage/latch.h"
#include "storage/lwlock.h"
#include "storage/proc.h"
#include "storage/procnumber.h"
#include "utils/wait_event.h"

#include "core/shm/budget.h"

typedef LWLock SiftShmLock;

#define SIFT_SHM_BACKEND_LOCAL	static

static inline int
sift_shm_my_procno(void)
{
	return MyProcNumber;
}

static inline void
sift_shm_lock_init(SiftShmLock *lock, int tranche_id)
{
	LWLockInitialize(lock, tranche_id);
}

static inline void
sift_shm_lock(SiftShmLock *lock)
{
	LWLockAcquire(lock, LW_EXCLUSIVE);
}

static inline void
sift_shm_lock_shared(SiftShmLock *lock)
{
	LWLockAcquire(lock, LW_SHARED);
}

static inline bool
sift_shm_lock_try(SiftShmLock *lock)
{
	return LWLockConditionalAcquire(lock, LW_EXCLUSIVE);
}

static inline void
sift_shm_unlock(SiftShmLock *lock)
{
	LWLockRelease(lock);
}

static inline void
sift_shm_wake(int procno)
{
	SetLatch(&GetPGProcByNumber(procno)->procLatch);
}

static inline void
sift_shm_wait(void)
{
	static uint32 wait_event;

	if (wait_event == 0)
		wait_event = WaitEventExtensionNew("SiftShmCombiner");
	(void) WaitLatch(MyLatch, WL_LATCH_SET | WL_TIMEOUT | WL_EXIT_ON_PM_DEATH, 10, wait_event);
	ResetLatch(MyLatch);
}

static inline void
sift_shm_backoff(int tries)
{
	static uint32 wait_event;

	if (tries < 8)
		return;
	if (wait_event == 0)
		wait_event = WaitEventExtensionNew("SiftShmCombiner");
	(void) WaitLatch(MyLatch, WL_LATCH_SET | WL_TIMEOUT | WL_EXIT_ON_PM_DEATH, Min(tries - 7, 10), wait_event);
	ResetLatch(MyLatch);
}

static inline bool
sift_shm_interrupts_pending(void)
{
	return InterruptHoldoffCount == 0 &&
		((QueryCancelPending && QueryCancelHoldoffCount == 0) || ProcDiePending);
}

static inline void
sift_shm_check_interrupts(void)
{
	CHECK_FOR_INTERRUPTS();
}

static inline void
sift_shm_before_exit(void (*fn) (int code, Datum arg))
{
	sift_shm_register_before_exit(fn, (Datum) 0);
}

/* ResetLatch above may have swallowed a wake-up meant for the interrupt handlers: hand it back */
static inline void
sift_shm_wait_done(void)
{
	SetLatch(MyLatch);
}

#define SIFT_SHM_HOLD_INTERRUPTS()		HOLD_INTERRUPTS()
#define SIFT_SHM_RESUME_INTERRUPTS()	RESUME_INTERRUPTS()
#define SIFT_SHM_TRY()					PG_TRY()
#define SIFT_SHM_CATCH()				PG_CATCH()
#define SIFT_SHM_END_TRY()				PG_END_TRY()
#define SIFT_SHM_RETHROW()				PG_RE_THROW()

#endif							/* SIFT_SHM_STANDALONE */

/* Non-interruptible spin backoff for exclusive LWLock, xact-end, and shmem-exit critical sections (pure delay, no CFI/usleep). */
static inline void
sift_spin_backoff_no_cfi(uint32 *spins)
{
	uint32		n = *spins;
	uint32		delay = UINT32_C(1) << (n < 6 ? n : 6);

	for (uint32 k = 0; k < delay; k++)
#ifndef SIFT_SHM_STANDALONE
		pg_spin_delay();
#else
		sched_yield();
#endif
	*spins = n + 1;
}

/* Bounded exponential backoff with interrupt check for unlocked SHM spin/CAS/seqlock loops. */
static inline void
sift_spin_backoff(uint32 *spins)
{
#ifndef SIFT_SHM_STANDALONE
	uint32		n = *spins;

	CHECK_FOR_INTERRUPTS();
#endif
	sift_spin_backoff_no_cfi(spins);
#ifndef SIFT_SHM_STANDALONE
	if (n >= 10)
		pg_usleep(10);
	CHECK_FOR_INTERRUPTS();
#endif
}

#endif							/* SIFT_SHM_PORT_H */
