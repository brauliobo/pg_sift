/*
 * col/f2/check_int.h - what the files of sift.check() for format major 2 share: a part checked whole (col/f2/check.c), the chunks of its granules decoded against the sections that describe
 * them (col/f2/check_chunks.c: SEC_GRANULES and the pages of its extents keep no checksum, and the one of a granule covers its header and its table only), and the objects outside the
 * partitions, scopes and projections, with the checksums of every section (col/f2/check_objects.c).
 */
#ifndef SIFT_F2_CHECK_INT_H
#define SIFT_F2_CHECK_INT_H

#include "core/host.h"

#include "col/f2/key/marks.h"
#include "col/f2/rowbuf/rowbuf.h"
#include "col/granule/granule.h"
#include "core/f2/manifest/manifest.h"

/* Part d of partition e checked whole against spec (the shape it was written with), *granules and *rows counted */
extern void sift_f2_check_part(Relation rel, const SiftPartSpec *spec, const SiftPartitionEntry *e, const SiftPartDesc *d, uint64 *granules, uint64 *rows);

/* Every section of the part that keeps a checksum read against it, a window at a time */
extern void sift_f2_check_section_sums(Relation rel, const SiftPart *part);

/* The micro-slab and the pending deletes of partition e decoded whole: every page against its checksum, every batch and record */
extern void sift_f2_check_l0(Relation rel, const SiftPartSpec *spec, const SiftPartitionEntry *e);

/* The summaries of the scopes and the parts of the projections: their sections, their streams and, for a projection whose definition is known, every granule */
extern void sift_f2_check_objects(Relation rel);

#endif							/* SIFT_F2_CHECK_INT_H */
