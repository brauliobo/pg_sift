#ifndef SIFT_MAINT_CRASH_H
#define SIFT_MAINT_CRASH_H

#include "core/maint/sched.h"

extern void sift_maint_crash_begin(int worker, const SiftMaintClaim *claim);
extern void sift_maint_crash_end(int worker);
extern void sift_maint_crash_count_delete(Oid db, Oid rel, uint8 kind);
extern void sift_maint_crash_reap_leftovers(SiftMaintShmem *m, const SiftMaintHost *host);
extern bool sift_maint_crash_quarantine_reason(Oid db, Oid rel, char *buf, size_t sz);
extern void sift_maint_crash_clear_count(Oid db, Oid rel);

#endif
