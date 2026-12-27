#ifndef SIFT_COL_SCOPE_FFI_H
#define SIFT_COL_SCOPE_FFI_H

#include "utils/memutils.h"
#include "core/cachebudget.h"
#include "host_pg/ffi_pg.h"
#include "nodes/pg_list.h"
#include "utils/snapshot.h"

typedef struct SiftScopeMemoSlot
{
	MemoryContext cx;			/* NULL: the slot was never filled */
	uint64		used;
} SiftScopeMemoSlot;

typedef struct SiftScopeMemoRing
{
	void	   *ring;
	Size		stride;
	int			n;
} SiftScopeMemoRing;

#define SIFT_SCOPE_MEMO_RING(arr) {(arr), sizeof((arr)[0]), lengthof(arr)}
#define SIFT_SCOPE_MEMO_KIND(kind_name, ring_ptr) {(kind_name), sift_scope_memo_oldest, sift_scope_memo_evict_oldest, NULL, NULL, NULL, (ring_ptr)}

/* The slot keeps cx, filled under the statement (sift_cache_create_context_in), in place of what it kept; returns true if kept, false if adopted in TopTransactionContext and slot cleared */
extern bool sift_scope_memo_publish(SiftScopeMemoSlot *slot, MemoryContext cx);
extern uint64 sift_scope_memo_oldest(void *ctx);
extern bool sift_scope_memo_evict_oldest(void *ctx);
extern void sift_scope_memo_register(bool *registered, const SiftCacheKind *kind);

extern void sift_scope_journal_fill(Oid heap, const List *journals, Snapshot snap);

extern bool sift_rs_f2b_managed_journal_comment(const char *comment);
extern void sift_rs_f2b_pending_journal_add(uint32 index_oid, uint32 subxid);
extern void sift_rs_f2b_pending_journal_forget(uint32 index_oid);
extern void sift_rs_f2b_pending_journal_subxact(bool is_abort, uint32 subxid, uint32 parent_subxid);
extern void sift_rs_f2b_plan_journal_fill(const int16 (*indkeys)[2], uint32 n, uint32 blocks,
										  bool can_parallel, int32 max_pw, int32 max_pmw,
										  int32 maint_kb, int16 *attrs_out, int32 *nattrs_out,
										  int16 (*lanes_out)[2], int32 *workers_out,
										  int32 *work_kb_out);
extern uint32 sift_rs_f2b_journal_range_start(uint32 blocks, int32 workers, int32 worker);

#endif
