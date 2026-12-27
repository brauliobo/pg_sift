/*
 * core/manifest/manifest_int.h - what the files of the manifest share: the vectors of blocks, the directory as read, a change of it and the page helpers (core/manifest.c).
 */
#ifndef SIFT_MANIFEST_INT_H
#define SIFT_MANIFEST_INT_H

#include "core/host.h"

#include "col/f2/meta.h"
#include "col/f2/part/format.h"
#include "core/f2/manifest/manifest.h"
#include "core/f2/meta.h"
#include "core/shm/ffi.h"

static const uint8 sift_mf_zero_bound[SIFT_BOUND_BYTES];

extern uint64 sift_mf_recheck_version(const SiftStructRead *read);

/* log.c: Format 2.1 log-structured manifest deltas and compact custom-RMGR manifest page WAL */
extern void sift_mf_xlog_init_page(Relation rel, BlockNumber blk, const char *image);

extern void sift_mf_walk_owners(Relation rel, void (*visit) (void *, BlockNumber), void *arg);

extern void sift_mf_write_image(Relation rel, BlockNumber blk, const char *image);

#endif							/* SIFT_MANIFEST_INT_H */
