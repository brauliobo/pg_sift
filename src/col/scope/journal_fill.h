#ifndef SIFT_SCOPE_JOURNAL_FILL_H
#define SIFT_SCOPE_JOURNAL_FILL_H

#include "host_pg/ffi_pg.h"
#include "nodes/pg_list.h"
#include "utils/snapshot.h"

extern void sift_scope_journal_fill(Oid heap, const List *journals, Snapshot snap);

extern bool sift_rs_f2b_managed_journal_comment(const char *comment);
extern void sift_rs_f2b_pending_journal_add(uint32 index_oid, uint32 subxid);
extern void sift_rs_f2b_pending_journal_forget(uint32 index_oid);
extern bool sift_rs_f2b_pending_journal_has(uint32 index_oid);
extern void sift_rs_f2b_pending_journal_subxact(bool is_abort, uint32 subxid, uint32 parent_subxid);
extern void sift_rs_f2b_pending_journal_clear(void);
extern SiftStatus sift_rs_f2b_pending_journal_list(uint32 **oids_out, uint32 *n_out, SiftErrBuf *err);
extern uint32 sift_rs_f2b_group_journals_by_heap(const uint32 *joids, const uint32 *heaps, uint32 n,
												 uint32 *sorted_joids_out, uint32 *group_heaps_out,
												 uint32 *group_starts_out);
extern void sift_rs_f2b_plan_journal_fill(const int16 (*indkeys)[2], uint32 n, uint32 blocks,
										  bool can_parallel, int32 max_pw, int32 max_pmw,
										  int32 maint_kb, int16 *attrs_out, int32 *nattrs_out,
										  int16 (*lanes_out)[2], int32 *workers_out,
										  int32 *work_kb_out);
extern uint32 sift_rs_f2b_journal_range_start(uint32 blocks, int32 workers, int32 worker);

#endif
