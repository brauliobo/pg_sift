/*
 * core/build_guard.h - a worker runs the build of pg_sift of the process that started it, or stops with an ERROR before it reads what that process shared.
 *
 * A parallel worker and a dynamic background worker load the library from its file again: after the file is replaced under a running server (a package upgrade without a
 * restart) they get another build, whose shared structs need not match the ones the leader or the registrar laid out. A session sends the identity of its build to its parallel
 * workers in the setting sift.session_build; a registrar writes it into the tail of bgw_extra.
 */
#ifndef SIFT_BUILD_GUARD_H
#define SIFT_BUILD_GUARD_H

#include "postmaster/bgworker.h"

#include "core/shm/dsmreg.h"

/* Where bgw_extra holds the identity of the registrar's build: what a worker passes in it must end before */
#define SIFT_BGW_BUILD_OFFSET (BGW_EXTRALEN - SIFT_DSM_CODE_ID_BYTES)

extern void sift_build_guard_init(void);
/* In a parallel worker: ERROR when the leader runs another build. Called before the worker reads the leader's shared memory */
extern void sift_parallel_check_build(void);
extern void sift_bgw_stamp_build(BackgroundWorker *bw);
/* In a dynamic background worker: ERROR when its registrar runs another build. Called before the worker reads bgw_extra or shared memory */
extern void sift_bgw_check_build(void);

#endif
