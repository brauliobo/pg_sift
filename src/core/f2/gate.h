#ifndef SIFT_CORE_F2_GATE_H
#define SIFT_CORE_F2_GATE_H

#include "core/test_phase.h"

#ifdef SIFT_TESTING
#define SIFT_F2_GATE(phase)		sift_test_phase_wait(phase)
#else
#define SIFT_F2_GATE(phase)		((void) 0)
#endif

#endif
