/*
 * col/f2/gbuf/int.h - what f2_gbuf.c (the part pins and the decoded granules) and f2_locate.c (the lookups of rows by address) share: the one relcache callback that drops what an
 * invalidated relation left in either cache, and the lists of the entries of a cache by relation.
 */
#ifndef SIFT_F2_GBUF_INT_H
#define SIFT_F2_GBUF_INT_H

#include "postgres.h"

#include "lib/ilist.h"
#include "nodes/pg_list.h"
#include "utils/hsearch.h"

#include "col/f2/gbuf/gbuf.h"
#include "col/f2/store/store.h"

/* Reads the header (and optional wanted chunks) of a granule into per-column slices in gb->cx without monolithic gd->data_len allocation. */
extern void sift_f2_gbuf_init_sliced(Relation rel, SiftF2GranuleBuf *gb, const bool *want, bool load_chunks);

/* Registers the invalidator once (sift_f2_invalidator_register): it calls f2_gbuf_invalidate_pins and f2_locate_invalidate for the relations the hash value names (0: every one) */
extern void f2_gbuf_register_invalidation(void);

/* Retires a cached pin out of the cache budget as uncached when in-place growth exceeds the cache budget. */
extern void sift_f2_pin_uncache(SiftF2PartPin *pin);

/* Subtransaction/transaction tracking for TopTransactionContext-owned granule buffers and uncached pins. */
extern void sift_f2_gbuf_track_xact(SiftF2GranuleBuf *gb);
extern void sift_f2_gbuf_untrack_xact(SiftF2GranuleBuf *gb);
extern void sift_f2_pin_track_xact(SiftF2PartPin *pin);
extern void sift_f2_pin_untrack_xact(SiftF2PartPin *pin);

/* Drops the pins of the relation that nobody holds and marks the others stale; the address indexes of the relation, unless a visit reads one */
extern void f2_locate_invalidate(Oid relid);
extern void f2_locate_forget(const RelFileLocator *locator);
extern void f2_locate_invalidate_hits(uint32 hashvalue);

#endif							/* SIFT_F2_GBUF_INT_H */
