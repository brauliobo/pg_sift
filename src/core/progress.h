#ifndef SIFT_PROGRESS_H
#define SIFT_PROGRESS_H

#include "datatype/timestamp.h"
#include "core/bounds.h"
#include "core/worker.h"

#define SIFT_PROGRESS_UNITS 4096

struct ExplainState;
struct ProgressRow;

typedef struct SiftProgressHandle
{
	uint64		generation;
	TimestampTz epoch;
	int			slot;
} SiftProgressHandle;

extern bool sift_progress_begin(Relation index, SiftJob job);
extern void sift_progress_phase(Relation index, const char *phase);
extern void sift_progress_end(bool began);
extern void sift_progress_end_more(bool began, bool more);

extern bool sift_progress_notices;
extern void sift_progress_build(Relation rel, Relation index, const char *phase);
extern void sift_progress_build_phase(const char *phase, uint64 total);
extern void sift_progress_build_count(uint64 done, uint64 total);
extern void sift_progress_build_pages(uint32 pages);
extern void sift_progress_build_unit(void);
extern void sift_progress_build_rows(uint32 rows);
extern void sift_progress_build_inputs(uint64 published, uint64 remaining);

extern void sift_progress_build_mem(uint64 mem_bytes, uint64 mem_budget, uint64 spills);
extern void sift_progress_build_end(void);

extern void sift_progress_enter(Relation rel, SiftPhaseId phase, const SiftPhaseInputs *inputs);
extern void sift_progress_value(SiftResourceId id, uint64 value);
extern void sift_progress_pass(SiftPhaseId phase);

extern void sift_progress_page(void);
extern void sift_progress_requests(uint64 count);

#ifdef SIFT_TESTING
extern PGDLLIMPORT int sift_test_progress_gate;
extern PGDLLIMPORT bool sift_test_progress_off;
#endif

#endif
