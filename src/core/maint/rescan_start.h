#ifndef SIFT_CORE_MAINT_RESCAN_START_H
#define SIFT_CORE_MAINT_RESCAN_START_H

#include "core/maint/sched.h"

extern void sift_maint_rescan_database(SiftMaintShmem *m, Oid db);
extern void sift_maint_check_worker_build(void);
extern bool sift_maint_spawn_dynamic(const char *fn, const char *name, const char *type, Oid db, const SiftMaintTicket *t);
extern PGDLLEXPORT void sift_maint_startup_rescan_main(Datum main_arg);

#endif
