/*
 * test/unit/table/f2/vm_scale.c - VM vacuum non-poisoning and sweep-line scaling (table/f2/vm/vm.c):
 * 1. span_of_tids emits gap-split spans (no giant [min,max] poisoning between extremes),
 *    and masks pending-delete flag bits (SIFT_PD_TID_UPDATED / SIFT_PD_TID_SUCC).
 * 2. Already-frozen VM pages skip publish_page / sift_vm_apply_set completely.
 */
#define SIFT_S49_STANDALONE 1

#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "test/common/check.h"
#include "test/common/pgshim.h"
#include "storage/bufmgr.h"

static uint8 vm_page_buf[BLCKSZ];
#define BufferGetPage(buf) ((Page) vm_page_buf)
#include "table/f2/vm/vm.c"
#include "table/f2/vm/orphan.c"
#undef BufferGetPage

static int	vm_apply_calls = 0;
static bool vm_page_exists = false;

uint8
visibilitymap_get_status(Relation rel, BlockNumber heapBlk, Buffer *vmbuf)
{
	(void) rel;
	(void) heapBlk;
	*vmbuf = vm_page_exists ? 1 : InvalidBuffer;
	return 0;
}

void
visibilitymap_pin(Relation rel, BlockNumber heapBlk, Buffer *vmbuf)
{
	(void) rel;
	(void) heapBlk;
	*vmbuf = 1;
}

void
ReleaseBuffer(Buffer buf)
{
	(void) buf;
}

bool
ConditionalLockPage(Relation rel, BlockNumber blkno, LOCKMODE lockmode)
{
	(void) rel;
	(void) blkno;
	(void) lockmode;
	return true;
}

void
UnlockPage(Relation rel, BlockNumber blkno, LOCKMODE lockmode)
{
	(void) rel;
	(void) blkno;
	(void) lockmode;
}

uint64
sift_shm_tid_vm_changes(const RelFileLocator *loc, uint32 stripe, bool clear)
{
	(void) loc;
	(void) stripe;
	(void) clear;
	return 0;
}

uint64
sift_vm_page_word(Page page, int word)
{
	const uint8 *map = (const uint8 *) PageGetContents(page) + (Size) word * sizeof(uint64);
	uint64		w = 0;

	for (int b = 0; b < (int) sizeof(uint64); b++)
		w |= (uint64) map[b] << (b * 8);
	return w;
}

bool
sift_vm_apply_set(Relation rel, Buffer vmbuf, uint8 flags, TransactionId horizon, const uint16 *word_idx, const uint64 *bit_or, int nwords)
{
	(void) rel;
	(void) vmbuf;
	(void) flags;
	(void) horizon;
	(void) word_idx;
	(void) bit_or;
	(void) nwords;
	vm_apply_calls++;
	return true;
}

int
main(void)
{
	VmPlan		plan = {0};
	SiftPendDelRec recs[3];

	plan.budget = 16 * 1024 * 1024;
	plan.limit = 200;
	plan.floor = 200;

	/* Extreme pending deletes at vblock 0 and vblock 150 (with UPDATED flag bit set on one) */
	recs[0] = (SiftPendDelRec) {.tid = ((uint64) 0 << 16) | 1,.xmax = 10};
	recs[1] = (SiftPendDelRec) {.tid = (((uint64) 150 << 16) | 1) | SIFT_PD_TID_UPDATED,.xmax = 20};
	recs[2] = (SiftPendDelRec) {.tid = (((uint64) 151 << 16) | 1) | SIFT_PD_TID_SUCC,.xmax = 0};

	span_of_tids(&plan, &recs[0].tid, 3, sizeof(SiftPendDelRec));

	/* Must NOT poison middle vblocks 1..149 */
	{
		uint64		unfit[SIFT_VM_WORDS_PER_PAGE] = {0};
		uint64		poisoned = 0;

		for (int i = 0; i < plan.unfit.n; i++)
			sift_vm_words_mark(unfit, 0, plan.unfit.v[i].lo, plan.unfit.v[i].hi);
		for (int w = 0; w < (int) SIFT_VM_WORDS_PER_PAGE; w++)
			poisoned += pg_popcount64(unfit[w]);
		SIFT_CHECKF(poisoned == 3,
					"expected exactly 3 unfit vblocks (0, 150, 151), got %llu (giant [min,max] poisoning!)",
					(unsigned long long) poisoned);
	}

	/* Verify already-frozen VM page skips publish_page completely */
	{
		RelationData rel = {.rd_id = 100};
		VmPlan		fp = {0};
		CountWindow win = {.base = 0,.nvblocks = SIFT_VM_BLOCKS_PER_PAGE,.counted = true};
		VmPartials	partial = {.max = 64};
		VmFlushCtx	fc = {.rel = &rel,.plan = &fp,.partial = &partial};

		VmSweep		sw = {0};

		fp.budget = 16 * 1024 * 1024;
		fp.limit = 64;
		fp.floor = 64;
		span_add(&fp, &fp.clean, 0, 63, InvalidTransactionId, 0, NULL);
		plan_prepare(&fp);

		/* Mark vblocks 0..63 already all-visible + all-frozen in vm_page_buf */
		memset(vm_page_buf, 0, sizeof(vm_page_buf));
		memset((uint8 *) PageGetContents((Page) vm_page_buf), 0xFF, 16);
		vm_page_exists = true;
		vm_apply_calls = 0;

		(void) set_page(&rel, NULL, &fp, &sw, 0, &win, &partial, &fc, CurrentMemoryContext, NULL);
		if (sw.active != NULL)
			pfree(sw.active);
		SIFT_CHECKF(vm_apply_calls == 0,
					"already-frozen VM page should skip publish_page, got %d sift_vm_apply_set calls",
					vm_apply_calls);
	}

	pgshim_reset();
	return sift_check_summary();
}

/* Explicit unreached in-tree test doubles (not autostubbed) */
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
SiftGranuleDesc * sift_part_granule_dir(Relation rel, const SiftPart *part) { pgshim_unreached("sift_part_granule_dir"); }
SiftPart * sift_part_open_desc(Relation rel, const SiftPartDesc *d, uint32 part_id) { pgshim_unreached("sift_part_open_desc"); }
int sift_backends_visit(SiftBackendVisit visit, void *arg) { pgshim_unreached("sift_backends_visit"); }
int sift_maint_effective_max(int configured, int max_worker_processes, int bgworkers_other) { pgshim_unreached("sift_maint_effective_max"); }
void sift_maint_spawn_dynamic(void) { pgshim_unreached("sift_maint_spawn_dynamic"); }
bool sift_maint_worker_has_earlier(SiftMaintShmem *m, int worker, Oid db) { pgshim_unreached("sift_maint_worker_has_earlier"); }
void sift_pacer_clear_starved(SiftPacerTier tier, Oid db, TimestampTz now) { pgshim_unreached("sift_pacer_clear_starved"); }
bool sift_pacer_cold_ready(Oid db, SiftPacerTier tier, Oid rel) { pgshim_unreached("sift_pacer_cold_ready"); }
bool sift_pacer_defer_db(Oid db, SiftPacerTier tier, Oid rel) { pgshim_unreached("sift_pacer_defer_db"); }
void sift_pacer_note_starved(SiftPacerTier tier, Oid db, TimestampTz now) { pgshim_unreached("sift_pacer_note_starved"); }
bool sift_pacer_should_yield(SiftPacerTier tier, Oid db, TimestampTz now) { pgshim_unreached("sift_pacer_should_yield"); }
bool sift_pacer_throttled(Oid db) { pgshim_unreached("sift_pacer_throttled"); }

