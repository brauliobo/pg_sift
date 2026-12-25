/*
 * core/maint/sched_internal.h - internal helpers shared between
 * sched.c and sched_kick.c.
 */
#ifndef SIFT_CORE_MAINT_SCHED_INTERNAL_H
#define SIFT_CORE_MAINT_SCHED_INTERNAL_H

#include "core/maint/sched.h"

extern bool sift_rs_maint_acct_begin(uint64 wal_bytes);
extern bool sift_rs_maint_acct_end(int *peak_aux_out);
extern void sift_rs_maint_acct_start_paced(int64 started_at);
extern bool sift_rs_maint_acct_stop_paced(int64 *started_out, uint64 *written_out, uint64 *wal_at_out);
extern bool sift_rs_maint_acct_set_stage(uint32 phase, uint64 done, uint64 total);
extern bool sift_rs_maint_acct_set_phase(uint32 phase);
extern void sift_rs_maint_acct_note_written(uint64 bytes);
extern void sift_rs_maint_acct_note_cut(void);
extern bool sift_rs_maint_acct_note_objects(uint64 bytes);
extern bool sift_rs_maint_acct_note_aux_workers(int change);
extern bool sift_rs_maint_acct_active(void);
extern bool sift_rs_maint_acct_progressed(void);
extern uint64 sift_rs_maint_acct_step_bytes(uint64 cur_wal);
extern bool sift_rs_maint_acct_budget_spent(uint64 budget, uint64 cur_wal);
extern bool sift_rs_maint_acct_can_write(uint64 budget, uint64 bytes, bool indivisible, uint64 started, uint64 cur_wal, bool commit);
extern void sift_rs_maint_acct_note_skip(uint32 why, uint64 horizon);
extern uint32 sift_rs_maint_acct_skip_of(uint32 outcome);
extern uint32 sift_rs_maint_acct_finalize_outcome(uint32 raw_outcome, bool lock_yielded, bool cap_yielded);
extern bool sift_rs_maint_acct_take_last_yielded(void);
extern bool sift_rs_maint_acct_snapshot(uint64 cur_wal, uint32 *phase_out, uint64 *done_out, uint64 *total_out, uint64 *written_out, uint64 *objects_out, uint64 *wal_delta_out, int *aux_out, uint64 *horizon_out);
extern uint64 sift_rs_maint_page_write_cost(uint64 pages, bool needs_wal, uint64 blcksz, uint64 xlog_image);
extern uint32 sift_rs_maint_classify_unconnected(bool terminated, bool db_valid, int sqlstate);
extern const char *sift_rs_maint_blocker_slug(int max_workers, bool has_table, bool launcher_registered, uint32 launcher_val, uint32 launcher_async, bool reset_async_off, int effective_max);

#endif
