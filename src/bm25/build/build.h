/*
 * bm25/build/build.h - the build of a sift index; the inverted buffer and the sorted runs it uses, which promotion and merge share
 * with it, are in bm25/runs.h.
 */
#ifndef SIFT_BUILD_H
#define SIFT_BUILD_H

#include "storage/sharedfileset.h"

#include "bm25/runs.h"
#include "core/test_phase.h"

#ifdef SIFT_TESTING
/* kB: the most memory a CREATE INDEX of this backend allocated since the variable was last set (to 0) */
extern PGDLLIMPORT int sift_test_build_peak;
/* bytes of the text of a heap page the build holds (0 = by memory) */
extern PGDLLIMPORT int sift_test_page_text;
/* the nth merge of a CREATE INDEX (0 = none) is cancelled after a few terms: in the leader or a serial build (1), the workers (2), any (0) */
extern PGDLLIMPORT int sift_test_fail_merge;
extern PGDLLIMPORT int sift_test_fail_who;
/* ranges of terms the participants of the last parallel CREATE INDEX of this backend wrote (0 = none) */
extern PGDLLIMPORT int sift_test_range_pieces;
extern PGDLLIMPORT int sift_test_build_worker_postings;
#endif

#endif							/* SIFT_BUILD_H */
