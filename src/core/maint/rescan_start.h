#ifndef SIFT_CORE_MAINT_RESCAN_START_H
#define SIFT_CORE_MAINT_RESCAN_START_H

#include "core/maint/sched.h"

extern void sift_maint_rescan_database(SiftMaintShmem *m, Oid db);
extern void sift_maint_rescan_every_database(SiftMaintShmem *m);

#endif
