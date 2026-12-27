/*
 * col/f2/compact/par.h - the compaction of one group of parts by the participants of VACUUM (PARALLEL n): the granules of its inputs are one list that is cut into as many shares as there
 * are participants (a share is the granules [lo, hi) of one part or of several, so that a group of one large part is shared too), each participant reads the rows of its share and writes them
 * as parts of its own, and the leader of the compaction commits what all of them wrote in the one change of the manifest of a serial compaction.
 */
#ifndef SIFT_COMPACT_PAR_H
#define SIFT_COMPACT_PAR_H

#include "col/f2/compact/compact.h"

#ifdef SIFT_TESTING
extern int sift_test_compact_parallel_workers;
#endif

#endif							/* SIFT_COMPACT_PAR_H */
