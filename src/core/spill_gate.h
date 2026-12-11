#ifndef SIFT_CORE_SPILL_GATE_H
#define SIFT_CORE_SPILL_GATE_H

#include "core/test_phase.h"

#ifdef SIFT_TESTING
extern void sift_test_bm25_spool_wait(void);

#define SIFT_SPILL_GATE(phase) sift_test_phase_wait(phase)
#define SIFT_BM25_SPOOL_GATE() sift_test_bm25_spool_wait()
#else
#define SIFT_SPILL_GATE(phase) ((void) 0)
#define SIFT_BM25_SPOOL_GATE() ((void) 0)
#endif

#endif
