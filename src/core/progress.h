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
extern void sift_progress_step(int64 done, uint64 bytes);
extern void sift_progress_end(bool began);

extern bool sift_progress_notices;
extern void sift_progress_build(Relation rel, Relation index, const char *phase);
extern void sift_progress_build_phase(const char *phase, uint64 total);
extern void sift_progress_build_count(uint64 done, uint64 total);
extern void sift_progress_build_pages(uint32 pages);
extern void sift_progress_build_unit(void);
extern bool sift_progress_in_build(void);
extern void sift_progress_build_rows(uint32 rows);
extern void sift_progress_build_reused(uint64 copied, uint64 carried);
extern void sift_progress_build_mem(uint64 mem_bytes, uint64 mem_budget, uint64 spills);
extern void sift_progress_build_end(void);
extern SiftProgressHandle sift_progress_plan(int workers);
extern void sift_progress_launched(int workers);
extern void sift_progress_attach(SiftProgressHandle handle, int participant);
extern void sift_progress_detach(void);
extern void sift_progress_wait(uint32 event);
extern void sift_progress_spill(bool spilling);
extern void sift_progress_pause(void);
extern void sift_progress_resume(void);

extern void sift_progress_enter(Relation rel, SiftPhaseId phase, const SiftPhaseInputs *inputs);
extern void sift_progress_value(SiftResourceId id, uint64 value);
extern void sift_progress_reservation(SiftResourceId id, uint64 current, uint64 reserved);
extern void sift_progress_checkpoint(void);
extern void sift_progress_pass(SiftPhaseId phase);
extern void sift_progress_inputs(SiftPhaseId phase, uint32 units);
extern struct ProgressRow *sift_progress_finish(MemoryContext cx);
extern void sift_progress_explain(struct ExplainState *es, SiftPhaseId phase, const struct ProgressRow *row);

extern void sift_progress_page(void);
extern void sift_progress_requests(uint64 count);

#ifdef SIFT_TESTING
extern PGDLLIMPORT int sift_test_progress_gate;
extern PGDLLIMPORT bool sift_test_progress_off;
#endif

#endif
