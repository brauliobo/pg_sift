/*
 * core/parbuild.h - the parallel context of a parallel CREATE INDEX, shared by the BM25 build (bm25/build/build.c) and the column build
 * (col/f1/build_par.c): the leader's set-up of the dynamic shared memory (shared state, the workers' parts, their WAL and buffer
 * usage, the snapshot of a concurrent build, the query text), the launch, and the opening of the relations in a worker.
 *
 * The shared struct of a build starts with a SiftParCommon; the build allocates its parts as the workers' slots in one chunk.
 */
#ifndef SIFT_PARBUILD_H
#define SIFT_PARBUILD_H

#include "access/parallel.h"
#include "executor/instrument.h"
#include "nodes/execnodes.h"
#include "port/atomics.h"
#include "storage/barrier.h"
#include "storage/condition_variable.h"
#include "utils/rel.h"

#include "core/maint/pace.h"

typedef struct SiftParCommon
{
	Oid			heaprelid;		/* InvalidOid: the merge of the segments of the index (bm25/merge/ranges.c), whose workers open no table */
	Oid			indexrelid;		/* InvalidOid: the workers write into the table (the load of a sift_table, table/load/write.c) and open no index */
	bool		isconcurrent;
	LOCKMODE	heaplock;		/* NoLock: derive from isconcurrent; else maintenance-compatible lock mode */
	LOCKMODE	indexlock;		/* NoLock: derive from isconcurrent; else maintenance-compatible lock mode */
	SiftParPace pace;			/* populated in sift_par_launch_workers from leader's pacing context */
} SiftParCommon;

typedef struct SiftParLeader
{
	ParallelContext *pcxt;
	int			aux_workers;
	bool		paced;
	Snapshot	snapshot;
	void	   *shared;			/* shared_size bytes, for the build to initialize before sift_par_launch */
	void	   *parts;			/* parts_size bytes */
	WalUsage   *walusage;
	BufferUsage *bufferusage;
} SiftParLeader;

/* Enters parallel mode with the snapshot of the build (the transaction's for a concurrent one, else none): table_parallelscan_estimate needs it */
extern SiftParLeader *sift_par_enter(bool concurrent);

/*
 * Creates the context of the function `worker` of pg_sift for nworkers workers, and its memory. False, with the context ended, when there is no
 * memory for it. A supplied snapshot is sent to the workers.
 */
extern bool sift_par_setup(SiftParLeader *ldr, const char *worker, int nworkers, Size shared_size, Size parts_size, Snapshot snapshot);

/* Testing: the workers the last sift_par_launch of the session started (sift.test_par_workers; a test sets it to 0 before the build: a serial build leaves it) */
extern PGDLLIMPORT int sift_test_par_workers;

extern int sift_par_launch_workers(SiftParLeader *ldr);

/* How many times faster the participants of nworkers workers do the shared work (cost_seqscan's divisor) */
extern double sift_par_divisor(int nworkers);

/* Waits for the workers and adds their WAL and buffer usage to the leader's */
extern void sift_par_wait(SiftParLeader *ldr);

/* Asks every worker to stop where it is */
extern void sift_par_terminate(SiftParLeader *ldr);

/* Stops the workers and waits until their processes are gone, the interrupts of the leader held: what they write to is the leader's alone after it */
extern void sift_par_stop(SiftParLeader *ldr);

/* Destroys the context and leaves parallel mode. An error out of a sleep on a condition variable of the segment (a cancel) leaves the sleep prepared: it is cancelled
 * before the segment goes, or the abort that follows reads the condition variable from unmapped memory */
extern void sift_par_end(SiftParLeader *ldr);

/* A worker: the shared state and parts of the build, its relations and snapshot, opened and closed as the leader locked them */
typedef struct SiftParWorker
{
	shm_toc    *toc;
	void	   *shared;
	void	   *parts;
	Relation	heap;
	Relation	index;
	IndexInfo  *info;
	Snapshot	snapshot;
	LOCKMODE	heaplock;
	LOCKMODE	indexlock;
	bool		restored;
} SiftParWorker;

extern void sift_par_worker_begin(SiftParWorker *w, shm_toc *toc);
extern void sift_par_worker_end(SiftParWorker *w);

/*
 * The barrier of the phases of a build, in shared memory: a participant joins it before its first phase and leaves it when done or on an error, so one that
 * stops early never holds the others; the leader joins first and waits for every participant to join (sift_par_barrier_await), so no phase ends without one.
 * A participant that leaves before it finished (an error, a cancel, the exit of its process) aborts the barrier first: an arrival interrupted in its wait
 * may have ended the phase without the others, who see the abort when their wait returns and stop. A worker that never joins stops on an error PostgreSQL
 * sends the leader (WaitForParallelWorkersToAttach, the error queue of the worker), which an await or an arrival of the leader raises as it sleeps.
 */
typedef struct SiftParBarrier
{
	Barrier		barrier;
	pg_atomic_uint32 joined;
	pg_atomic_uint32 aborted;
	ConditionVariable joined_cv;
} SiftParBarrier;

/*
 * A participant's place in a SiftParBarrier, in its own memory. The exit of a worker's process (a FATAL) leaves the barriers it is still joined to; the leader
 * leaves in its PG_FINALLY, and the end of its transaction ends its workers.
 */
typedef struct SiftParMember
{
	SiftParBarrier *b;
	ParallelContext *pcxt;		/* the leader's: an abort raises the error of the participant that stopped; NULL in a worker */
	bool		joined;
	struct SiftParMember *next;
} SiftParMember;

/* Starts the workers. On an error or if none start, leaves the supplied barrier and ends the parallel context. */
extern bool sift_par_launch(SiftParLeader *ldr, const char *what, Relation index, int nworkers, SiftParMember *phase);

extern void sift_par_barrier_init(SiftParBarrier *b);
extern void sift_par_barrier_join(SiftParMember *m, SiftParBarrier *b, ParallelContext *pcxt);
/* The leader: waits until nparticipants joined; raises the error of the build when one aborted */
extern void sift_par_barrier_await(SiftParMember *m, int nparticipants, uint32 wait_event);
/* A worker: arrives and waits for the phase to end; false once a participant aborted, when the worker stops */
extern bool sift_par_barrier_arrive(SiftParMember *m, uint32 wait_event);
/* The leader: arrives and waits for the phase to end; raises the error of the build when a participant aborted */
extern void sift_par_barrier_lead(SiftParMember *m, uint32 wait_event);
/* Leaves the barrier after the last phase */
extern void sift_par_barrier_finish(SiftParMember *m);
/* Leaves the barrier on the way out (PG_FINALLY): aborts it when the member had not finished; nothing when it is not joined */
extern void sift_par_barrier_leave(SiftParMember *m);

#endif							/* SIFT_PARBUILD_H */
