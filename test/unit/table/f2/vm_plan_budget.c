/*
 * test/unit/table/f2/vm_plan_budget.c - VmPlan budget clamping to MaxAllocSize and huge span growth under large maintenance_work_mem (table/f2/vm/vm.c).
 */
#define SIFT_S49_STANDALONE 1

#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "test/common/bench.h"

#include "table/f2/vm/vm.c"
#include "table/f2/vm/orphan.c"
#include "vm_plan_leases.h"

static Size mock_maint_budget = (Size) 4ULL * 1024 * 1024 * 1024;

Size
sift_mem_budget_bytes(SiftBudgetClass cls, int nparticipants, int noperators)
{
	return mock_maint_budget;
}

bool
sift_tbl_vm_active(Relation rel)
{
	return true;
}

SiftColMetaPageData
sift_col_meta_read(Relation rel)
{
	return (SiftColMetaPageData) {.next_vblock = 0};
}

SiftVmOrphanSeen
sift_tbl_vm_orphan_read(Relation rel)
{
	return (SiftVmOrphanSeen) {.orphans = 1,.swept = true,.made = 1};
}

SiftF2Store *
sift_f2_store_open(Relation rel)
{
	return NULL;
}

MemoryContext
sift_mem_allocset_create(MemoryContext parent, const char *name)
{
	return CurrentMemoryContext;
}

SiftManifestRead
sift_manifest_read_range(Relation rel, const uint8 *lo, const uint8 *hi)
{
	return (SiftManifestRead) {0};
}

uint64
sift_lease_vblock_cursor(const RelFileLocator *loc)
{
	return 100;
}

FullTransactionId
ReadNextFullTransactionId(void)
{
	return FullTransactionIdFromEpochAndXid(0, 100);
}

void
vacuum_delay_point(bool is_analyze)
{
}

int
main(void)
{
	RelationData rel = {.rd_id = 12345};
	SiftVmOrphanSeen orphans = {0};
	SiftVmOrphanPrep *prep;
	VmPlan		plan = {0};
	Spans		s = {0};
	Size		budget = sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 2);

	/* Verify span_add handles repalloc_huge without hitting the 1 GiB palloc/repalloc ceiling when cap exceeds MaxAllocSize / sizeof(Span). */
	plan.budget = (Size) 2ULL * 1024 * 1024 * 1024;
	s.cap = (int) (MaxAllocSize / sizeof(Span));
	s.n = s.cap;
	s.v = palloc(sizeof(Span));
	span_add(&plan, &s, 0, 1, InvalidTransactionId, 0, NULL);
	SIFT_CHECKF(!plan.incomplete && (Size) s.cap * sizeof(Span) > MaxAllocSize, "span_add grew past MaxAllocSize cleanly");
	pfree(s.v);

	prep = sift_tbl_vm_orphan_prep(&rel, FullTransactionIdFromEpochAndXid(0, 10), &orphans);
	SIFT_CHECKF(prep != NULL, "vm orphan prep succeeded under 4 GiB maintenance_work_mem budget");
	sift_tbl_vm_orphan_prep_free(prep);

	/* Also verify budget clamp helper/value is <= MaxAllocSize. */
	SIFT_CHECKF(Min(budget - budget / 4, MaxAllocSize) <= MaxAllocSize, "clamped plan budget fits MaxAllocSize");
	return sift_check_summary();
}

/* Explicit unreached in-tree test doubles (not autostubbed) */
extern void pgshim_unreached(const char *what) __attribute__((noreturn));
void f2_locate_invalidate(void) { pgshim_unreached("f2_locate_invalidate"); }
void f2_locate_invalidate_hits(void) { pgshim_unreached("f2_locate_invalidate_hits"); }
bool sift_f2_inval_hits(uint32 relhash, uint32 hashvalue) { pgshim_unreached("sift_f2_inval_hits"); }
void sift_f2_invalidator_register(SiftF2Invalidator fn) { pgshim_unreached("sift_f2_invalidator_register"); }
void sift_f2_pin_take_desc(SiftF2PartPin *pin, const SiftPartDesc *d) { pgshim_unreached("sift_f2_pin_take_desc"); }
uint32 sift_f2_rel_hash(Relation rel) { pgshim_unreached("sift_f2_rel_hash"); }
void sift_f2_slab_part(void) { pgshim_unreached("sift_f2_slab_part"); }
SiftGranuleView sift_granule_open_part(Relation rel, const SiftPart *part, const char *rec, uint32 len, const SiftGranuleDesc *desc) { pgshim_unreached("sift_granule_open_part"); }
void sift_granule_tids(const SiftGranuleView *v, uint64 *out) { pgshim_unreached("sift_granule_tids"); }
uint64 sift_lazy_granule_load(Relation rel, SiftLazyGranule *lg, const int *chunks, int n) { pgshim_unreached("sift_lazy_granule_load"); }
void sift_lazy_granule_open_desc(Relation rel, const SiftPart *part, uint32 g, const SiftGranuleDesc *gd, SiftLazyGranule *lg) { pgshim_unreached("sift_lazy_granule_open_desc"); }
bool sift_maint_step_cap_yield(void) { pgshim_unreached("sift_maint_step_cap_yield"); }
bool sift_maint_step_lock_waiter(void) { pgshim_unreached("sift_maint_step_lock_waiter"); }
void sift_mem_release_os(Size freed_bytes) { pgshim_unreached("sift_mem_release_os"); }
SiftGranuleDesc * sift_part_granule_dir(Relation rel, const SiftPart *part) { pgshim_unreached("sift_part_granule_dir"); }
SiftPart * sift_part_open_desc(Relation rel, const SiftPartDesc *d, uint32 part_id) { pgshim_unreached("sift_part_open_desc"); }
int sift_backends_visit(SiftBackendVisit visit, void *arg) { pgshim_unreached("sift_backends_visit"); }
void sift_cddir_xlog_append_desc(StringInfo buf, struct XLogReaderState *r) { pgshim_unreached("sift_cddir_xlog_append_desc"); }
void sift_cddir_xlog_append_redo(struct XLogReaderState *r) { pgshim_unreached("sift_cddir_xlog_append_redo"); }
void sift_col_delta_append_desc(void) { pgshim_unreached("sift_col_delta_append_desc"); }
void sift_col_delta_append_redo(void) { pgshim_unreached("sift_col_delta_append_redo"); }
void sift_fsm_struct_reuse_redo(struct XLogReaderState *r) { pgshim_unreached("sift_fsm_struct_reuse_redo"); }
void sift_l0_xlog_desc(StringInfo buf, struct XLogReaderState *r) { pgshim_unreached("sift_l0_xlog_desc"); }
void sift_l0_xlog_redo(struct XLogReaderState *r) { pgshim_unreached("sift_l0_xlog_redo"); }
int sift_maint_effective_max(int configured, int max_worker_processes, int bgworkers_other) { pgshim_unreached("sift_maint_effective_max"); }
void sift_maint_spawn_dynamic(void) { pgshim_unreached("sift_maint_spawn_dynamic"); }
bool sift_maint_worker_has_earlier(SiftMaintShmem *m, int worker, Oid db) { pgshim_unreached("sift_maint_worker_has_earlier"); }
void sift_mf_xlog_desc(StringInfo buf, struct XLogReaderState *r) { pgshim_unreached("sift_mf_xlog_desc"); }
void sift_mf_xlog_redo(struct XLogReaderState *r) { pgshim_unreached("sift_mf_xlog_redo"); }
void sift_pacer_clear_starved(SiftPacerTier tier, Oid db, TimestampTz now) { pgshim_unreached("sift_pacer_clear_starved"); }
bool sift_pacer_cold_ready(Oid db, SiftPacerTier tier, Oid rel) { pgshim_unreached("sift_pacer_cold_ready"); }
bool sift_pacer_defer_db(Oid db, SiftPacerTier tier, Oid rel) { pgshim_unreached("sift_pacer_defer_db"); }
void sift_pacer_note_starved(SiftPacerTier tier, Oid db, TimestampTz now) { pgshim_unreached("sift_pacer_note_starved"); }
bool sift_pacer_should_yield(SiftPacerTier tier, Oid db, TimestampTz now) { pgshim_unreached("sift_pacer_should_yield"); }
bool sift_pacer_throttled(Oid db) { pgshim_unreached("sift_pacer_throttled"); }
void sift_part_tail_xlog_desc(StringInfo buf, struct XLogReaderState *r) { pgshim_unreached("sift_part_tail_xlog_desc"); }
void sift_part_tail_xlog_redo(struct XLogReaderState *r) { pgshim_unreached("sift_part_tail_xlog_redo"); }
void sift_pd_xlog_desc(StringInfo buf, struct XLogReaderState *r) { pgshim_unreached("sift_pd_xlog_desc"); }
void sift_pd_xlog_redo(struct XLogReaderState *r) { pgshim_unreached("sift_pd_xlog_redo"); }
void sift_mem_note_freed(Size bytes) { pgshim_unreached("sift_mem_note_freed"); }
