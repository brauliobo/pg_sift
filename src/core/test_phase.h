#ifndef SIFT_CORE_TEST_PHASE_H
#define SIFT_CORE_TEST_PHASE_H

#ifdef SIFT_TESTING
extern PGDLLIMPORT int sift_test_phase_gate;
extern void sift_test_phase_wait(int phase);

#define SIFT_TEST_PHASE_QUARANTINE_NO_SNAPSHOT	40
#define SIFT_TEST_PHASE_MAINT_SLAB_SNAPSHOT	41
#endif

#endif
