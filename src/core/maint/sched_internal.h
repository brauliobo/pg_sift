/*
 * core/maint/sched_internal.h - internal helpers shared between
 * sched.c and sched_kick.c.
 */
#ifndef SIFT_CORE_MAINT_SCHED_INTERNAL_H
#define SIFT_CORE_MAINT_SCHED_INTERNAL_H

#include "core/maint/sched.h"

extern int sift_maint_worker_for(const SiftMaintShmem *m, Oid db);

#endif
