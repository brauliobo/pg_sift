#ifndef SIFT_CORE_SPILL_GATE_H
#define SIFT_CORE_SPILL_GATE_H

#ifdef SIFT_TESTING
extern void sift_test_phase_wait(int phase);
extern void sift_test_bm25_spool_wait(void);

#define SIFT_GATE_BM25_MERGE_SPILL	18
#define SIFT_GATE_COL_SORT_SPILL		19
#define SIFT_SPILL_GATE(phase) sift_test_phase_wait(phase)
#define SIFT_BM25_SPOOL_GATE() sift_test_bm25_spool_wait()
#else
#define SIFT_SPILL_GATE(phase) ((void) 0)
#define SIFT_BM25_SPOOL_GATE() ((void) 0)
#endif

#endif
