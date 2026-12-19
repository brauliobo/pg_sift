/*
 * test/unit/col/f2/shard_io.c - a failed directory load or allocation gives back the hot partition entry held by a flush and notes the orphans of its relation.
 */
#include "postgres.h"

#include "col/f2/l0/hot/table.c"
#include "col/f2/l0/hot/write.c"
#include "col/f2/l0/hot/promote.c"
#include "col/f2/l0/hot/flush.c"
#include "col/f2/l0/hot/read.c"

#include "test/common/check.h"
#include "test/common/pgshim.h"
#include "test/common/pgtry.h"

sigjmp_buf *PG_exception_stack;
ErrorContextCallback *error_context_stack;

bool
sift_maint_here_available(void)
{
	return false;
}

static PGAlignedBlock dir_page;
static bool fail_read;
static const RelFileLocator *noted;
static bool fail_write_part;
static bool fail_phase1_commit;
static bool phase1_post_commit;
static int	released_outputs;
static int	requeued_flushes;
static int	lock_shards_calls;
static int	unlock_shards_calls;
static bool	page_locked;

static const char *
read_dir(void *ctx, BlockNumber blk, SiftPageType type)
{
	SIFT_CHECK(blk == 7 && type == SIFT_PT_L0_SLAB);
	if (fail_read)
		pg_re_throw();
	if (ctx != NULL)
	{
		SiftHrefIo *h = ctx;

		SIFT_CHECK(!page_locked);
		page_locked = true;
		h->rd = 1;
		HOLD_INTERRUPTS();
	}
	return dir_page.data;
}

static void
unlock_dir(void *ctx, BlockNumber blk)
{
	SIFT_CHECK(blk == 7);
	if (ctx != NULL)
	{
		SiftHrefIo *h = ctx;

		SIFT_CHECK(page_locked);
		page_locked = false;
		h->rd = InvalidBuffer;
		RESUME_INTERRUPTS();
	}
}

void
sift_xlog_catch_release(SiftXlog *x, uint32 holdoff, Buffer extra)
{
	SIFT_CHECK(x->n == 0 && extra == 1 && page_locked && holdoff == 1);
	InterruptHoldoffCount = holdoff;
	page_locked = false;
}

static BlockNumber
alloc_page(void *ctx)
{
	pg_re_throw();
	return InvalidBlockNumber;
}

static bool
alloc_pooled(void *ctx, BlockNumber *blks, int n)
{
	pg_re_throw();
	return false;
}

static BlockNumber next_stub_blk = 100;
static PGAlignedBlock stub_pages[64];

static BlockNumber
alloc_ok(void *ctx)
{
	if (fail_read)
		pg_re_throw();
	return next_stub_blk++;
}

static void
noop_begin(void *ctx)
{
}

static char *
stub_record_page(void *ctx, BlockNumber blk, SiftPageType type, bool full)
{
	char	   *pg = stub_pages[blk % lengthof(stub_pages)].data;

	if (full)
	{
		PageHeader	ph = (PageHeader) pg;

		memset(pg, 0, BLCKSZ);
		ph->pd_special = ph->pd_upper = BLCKSZ - MAXALIGN(sizeof(SiftPageOpaqueData));
		ph->pd_lower = SIFT_PAGE_DATA_OFFSET;
		SiftPageGetOpaque(pg)->type = type;
	}
	return pg;
}

static void
noop_done(void *ctx)
{
}

static const char *
read_stub(void *ctx, BlockNumber blk, SiftPageType type)
{
	if (blk == 7 && fail_read)
		pg_re_throw();
	return blk == 7 ? dir_page.data : stub_pages[blk % lengthof(stub_pages)].data;
}

static void
unlock_stub(void *ctx, BlockNumber blk)
{
}

static bool fail_seal_mode;

void
sift_href_io_init(SiftHrefIo *h, Relation rel, uint32 part_id)
{
	if (fail_seal_mode)
		*h = (SiftHrefIo) {.rel = rel,.part_id = part_id,.io = {.alloc = alloc_ok,.alloc_pooled = alloc_pooled,
			.record_begin = noop_begin,.record_page = stub_record_page,.record_done = noop_done,
			.read_lock = read_stub,.read_unlock = unlock_stub}};
	else
		*h = (SiftHrefIo) {.rel = rel,.part_id = part_id,.io = {.ctx = h,.alloc = alloc_page,.alloc_pooled = alloc_pooled,.read_lock = read_dir,.read_unlock = unlock_dir}};
}

void
sift_compact_release_outputs_quiet(Relation rel, uint64 part_id, SiftPartDesc *out, int nout)
{
	released_outputs += nout;
}

void
sift_l0_slab_request_flush_ex(Relation rel, uint64 part_id, const uint8 *key_lo, bool wake_backoff)
{
	requeued_flushes++;
}

bool
sift_l0_slab_read(Relation rel, uint64 part_id, BlockNumber head, SiftRowBuf *rb, const SiftPartSpec *spec, Snapshot snap, BlockNumber **pages, int *npages)
{
	return false;
}

bool
sift_l0_slab_write_part(Relation rel, uint64 part_id, const SiftPartSpec *spec, SiftRowBuf *rb, SiftPartDesc *d, const SiftPartAdmission *admission)
{
	if (fail_write_part)
		pg_re_throw();
	d->part_gen = 99;
	return true;
}

SiftRowBuf *
sift_rowbuf_new(const SiftPartSpec *spec)
{
	return palloc0(sizeof(SiftRowBuf));
}

void
sift_rowbuf_free(SiftRowBuf *rb)
{
	pfree(rb);
}

bool
sift_manifest_find_entry(Relation rel, uint64 part_id, const uint8 *key_lo, SiftPartitionEntry *out)
{
	memset(out, 0, sizeof(*out));
	out->part_id = part_id;
	out->manifest_blk = InvalidBlockNumber;
	out->l0_slab_blk = InvalidBlockNumber;
	out->pend_del_blk = InvalidBlockNumber;
	return true;
}

void
sift_part_tail_read(Relation rel, const SiftPartitionEntry *entry, SiftPartTailView *out)
{
	memset(out, 0, sizeof(*out));
	out->tail_blk = InvalidBlockNumber;
	out->l0_head = entry->l0_slab_blk;
	out->pd_head = entry->pend_del_blk;
	out->col_delta = sift_col_delta_anchor_none();
}

void
sift_test_phase_wait(int phase)
{
	(void) phase;
}

void
sift_part_tail_commit_heads(Relation rel, const SiftPartitionEntry *entry, const SiftPartTailView *tv, const SiftManifestEdit *edit)
{
	(void) sift_manifest_commit(rel, edit);
}

uint64
sift_manifest_commit(Relation rel, const SiftManifestEdit *edit)
{
	if (edit->add_parts != NULL)
		pg_re_throw();
	if (fail_phase1_commit)
	{
		if (phase1_post_commit && edit->committed != NULL)
			*edit->committed = true;
		pg_re_throw();
	}
	if (edit->committed != NULL)
		*edit->committed = true;
	return 1;
}

bool
LWLockAcquire(LWLock *lock, LWLockMode mode)
{
	return true;
}

void
LWLockRelease(LWLock *lock)
{
}

bool
sift_part_lock_acquire(Relation rel, uint32 part_id, SiftPartLockKind kind, LOCKMODE mode, bool nowait)
{
	return true;
}

void
sift_part_lock_release(Relation rel, uint32 part_id, SiftPartLockKind kind, LOCKMODE mode)
{
}

void
sift_page_seal(Page page)
{
}

uint32
sift_l0_gc_lock_shards(SiftL0GroupCommit *gc, const RelFileLocator *loc, uint64 part_id, uint32 nshards, uint32 *held)
{
	lock_shards_calls++;
	InterruptHoldoffCount += nshards;
	return nshards;
}

void
sift_l0_gc_unlock_shards(SiftL0GroupCommit *gc, const uint32 *held, uint32 nheld)
{
	unlock_shards_calls++;
	SIFT_CHECK(InterruptHoldoffCount >= nheld);
	InterruptHoldoffCount -= nheld;
}

void
sift_fsm_note_orphans(const RelFileLocator *loc)
{
	noted = loc;
}

FullTransactionId
ReadNextFullTransactionId(void)
{
	return FullTransactionIdFromEpochAndXid(0, 1000);
}

TransactionId
GetOldestNonRemovableTransactionId(Relation rel)
{
	return 900;
}

#ifndef __SANITIZE_THREAD__
static RelationData rel;
static SiftL0Table t;
static SiftL0ShardShm entry;

static void
test_failed_flush(bool read_error)
{
	HotFlush	hf = {.rel = &rel};
	volatile bool failed = false;

	fail_read = read_error;
	noted = NULL;
	SIFT_L0_DIR(dir_page.data)->dir_magic = SIFT_L0_SHARD_DIR_MAGIC;
	SIFT_L0_DIR(dir_page.data)->nshards = 1;
	pg_atomic_init_u32(&entry.dir_blk, 3);
	pg_atomic_init_u32(&entry.active, 1);
	PG_TRY();
	{
		flush_shared(&hf, NULL, &t, hold(&entry), 7, false);
	}
	PG_CATCH();
	{
		failed = true;
	}
	PG_END_TRY();
	SIFT_CHECK(failed);
	SIFT_CHECKF(noted == &rel.rd_locator, "a failed flush notes the orphans of its relation");
	SIFT_CHECKF(nheld == 0 && pg_atomic_read_u32(&entry.active) == 0,
				"a failed flush gives its hot entry back: %d held, %u pins", nheld, pg_atomic_read_u32(&entry.active));
}

static void
init_stub_dir(void)
{
	memset(stub_pages, 0, sizeof(stub_pages));
	((PageHeader) dir_page.data)->pd_special = ((PageHeader) dir_page.data)->pd_upper = BLCKSZ - MAXALIGN(sizeof(SiftPageOpaqueData));
	((PageHeader) dir_page.data)->pd_lower = SIFT_PAGE_DATA_OFFSET;
	((PageHeader) stub_pages[8].data)->pd_special = ((PageHeader) stub_pages[8].data)->pd_upper = BLCKSZ - MAXALIGN(sizeof(SiftPageOpaqueData));
	((PageHeader) stub_pages[8].data)->pd_lower = SIFT_L0_PAGE_DATA_OFFSET + sizeof(SiftL0SlabPageData);
	SIFT_L0_SL(stub_pages[8].data)->prev_blk = InvalidBlockNumber;
	SiftPageGetOpaque(stub_pages[8].data)->type = SIFT_PT_L0_SLAB;
	next_stub_blk = 10;
	SIFT_L0_SL(dir_page.data)->flags = SIFT_L0_SLAB_SHARD_DIR;
	SIFT_L0_DIR(dir_page.data)->dir_magic = SIFT_L0_SHARD_DIR_MAGIC;
	SIFT_L0_DIR(dir_page.data)->nshards = 1;
	SIFT_L0_DIR(dir_page.data)->slab_tail[0] = 8;
	SIFT_L0_DIR(dir_page.data)->slab_pages[0] = 1;
	SIFT_L0_DIR(dir_page.data)->pd_tail[0] = InvalidBlockNumber;
	SIFT_L0_DIR(dir_page.data)->draining_slab_blk = InvalidBlockNumber;
	SIFT_L0_DIR(dir_page.data)->dir_flags = SIFT_L0_DIR_PD_PAGES;
	SiftPageGetOpaque(dir_page.data)->type = SIFT_PT_L0_SLAB;
}

/* P0-03: Phase-2 error after seal releases hf->part and re-requests SIFT_L0_FLUSH_ASYNC without losing FLUSH_RUNNING */
static void
test_phase2_error_requeues_and_releases_part(void)
{
	static const uint32 init_wants[2] = {SIFT_L0_FLUSH_QUEUED, SIFT_L0_FLUSH_RUNNING};

	for (int i = 0; i < 2; i++)
	{
		HotFlush	hf = {.rel = &rel,.part_id = 1,.seal_dir = NO_BLOCK};
		volatile bool failed = false;

		fail_seal_mode = true;
		fail_read = false;
		fail_write_part = false;
		fail_phase1_commit = false;
		released_outputs = 0;
		requeued_flushes = 0;
		noted = NULL;
		init_stub_dir();
		pg_atomic_init_u32(&entry.dir_blk, 7);
		pg_atomic_init_u32(&entry.active, 1);
		pg_atomic_init_u32(&entry.flush_wanted, init_wants[i]);

		PG_TRY();
		{
			flush_shared(&hf, NULL, &t, hold(&entry), 7, false);
		}
		PG_CATCH();
		{
			failed = true;
		}
		PG_END_TRY();
		fail_seal_mode = false;

		SIFT_CHECK(failed);
		SIFT_CHECKF(released_outputs == 1, "uncommitted hf->part released on Phase-2 failure (%d)", released_outputs);
		SIFT_CHECKF(requeued_flushes == 1, "draining slab flush re-requested on Phase-2 failure (%d)", requeued_flushes);
		SIFT_CHECKF(pg_atomic_read_u32(&entry.flush_wanted) == (i == 0 ? SIFT_L0_FLUSH_ASYNC : SIFT_L0_FLUSH_RUNNING),
					"flush_wanted preserved/reset cleanly after Phase-2 failure (got %u)",
					pg_atomic_read_u32(&entry.flush_wanted));
		SIFT_CHECKF(nheld == 0 && pg_atomic_read_u32(&entry.active) == 0,
					"hot entry unpinned after Phase-2 failure");
	}
}

/* P0-03: Phase-1 post-commit error installs active dir under lock_shards and requeues; pre-commit error leaves old_dir without requeue */
static void
test_phase1_commit_faults(void)
{
	for (int post = 0; post < 2; post++)
	{
		HotFlush	hf = {.rel = &rel,.part_id = 1,.seal_dir = NO_BLOCK};
		volatile bool failed = false;

		fail_seal_mode = true;
		fail_read = false;
		fail_write_part = false;
		fail_phase1_commit = true;
		phase1_post_commit = post != 0;
		released_outputs = 0;
		requeued_flushes = 0;
		lock_shards_calls = 0;
		unlock_shards_calls = 0;
		noted = NULL;
		init_stub_dir();
		pg_atomic_init_u32(&entry.dir_blk, 7);
		pg_atomic_init_u32(&entry.nshards, 1);
		pg_atomic_init_u32(&entry.active, 1);
		pg_atomic_init_u32(&entry.flush_wanted, SIFT_L0_FLUSH_NONE);

		PG_TRY();
		{
			flush_shared(&hf, NULL, &t, hold(&entry), 7, false);
		}
		PG_CATCH();
		{
			failed = true;
		}
		PG_END_TRY();
		fail_seal_mode = false;
		fail_phase1_commit = false;
		phase1_post_commit = false;

		SIFT_CHECK(failed);
		if (post)
		{
			SIFT_CHECKF(hf.seal_committed && hf.seal_dir != NO_BLOCK && pg_atomic_read_u32(&entry.dir_blk) == hf.seal_dir,
						"Phase-1 post-commit throw syncs shm->dir_blk (%u) to committed anchor (%u)",
						pg_atomic_read_u32(&entry.dir_blk), hf.seal_dir);
			SIFT_CHECKF(lock_shards_calls == 1 && unlock_shards_calls == 1,
						"Phase-1 pauses writers for anchor publication (%d/%d)", lock_shards_calls, unlock_shards_calls);
			SIFT_CHECKF(requeued_flushes == 1, "Phase-1 post-commit throw requeues draining flush (%d)", requeued_flushes);
		}
		else
		{
			SIFT_CHECKF(!hf.seal_committed && pg_atomic_read_u32(&entry.dir_blk) == 7,
						"Phase-1 pre-commit throw keeps shm->dir_blk at old_dir 7 (got %u)", pg_atomic_read_u32(&entry.dir_blk));
			SIFT_CHECKF(lock_shards_calls == 1 && unlock_shards_calls == 1,
						"Phase-1 pre-commit throw releases the shard locks (%d/%d)", lock_shards_calls, unlock_shards_calls);
			SIFT_CHECKF(requeued_flushes == 0, "Phase-1 pre-commit throw does not requeue (%d)", requeued_flushes);
		}
		SIFT_CHECKF(nheld == 0 && pg_atomic_read_u32(&entry.active) == 0,
					"hot entry unpinned after Phase-1 failure");
	}
}

/* P0-03: desynced shm->dir_blk != NO_BLOCK guards sift_l0_shm_load with shard locks */
static void
test_failed_sync_restores_shard_holdoff(void)
{
	SiftL0PageIO io = {.read_lock = read_dir,.read_unlock = unlock_dir};

	init_stub_dir();
	pg_atomic_init_u32(&entry.dir_blk, 3);
	pg_atomic_init_u32(&entry.nshards, 2);
	lock_shards_calls = unlock_shards_calls = 0;
	fail_read = true;
	HOLD_INTERRUPTS();
	hot_shm_load_quiet(&t, &io, &entry, &rel, 1, 7);
	SIFT_CHECK(InterruptHoldoffCount == 1);
	RESUME_INTERRUPTS();
	fail_read = false;
	SIFT_CHECK(lock_shards_calls == 1 && unlock_shards_calls == 1);
	SIFT_CHECK(pg_atomic_read_u32(&entry.dir_blk) == 3);
}

static void
fail_visitor(void *ctx, BlockNumber blk, const char *pg)
{
	SIFT_CHECK(page_locked && InterruptHoldoffCount == 2);
	pg_re_throw();
}

static void
test_failed_dir_visit_unlocks_buffer(void)
{
	volatile bool caught = false;

	init_stub_dir();
	HOLD_INTERRUPTS();
	SIFT_PG_TRY_QUIET();
	{
		sift_l0_dir_pages(&rel, 1, 7, fail_visitor, NULL);
	}
	SIFT_PG_CATCH_QUIET();
	{
		FlushErrorState();
		SIFT_CHECK(!page_locked && InterruptHoldoffCount == 1);
		caught = true;
	}
	SIFT_PG_END_TRY_QUIET();
	RESUME_INTERRUPTS();
	SIFT_CHECK(caught);
}

static void
test_desynced_shm_load_locks_shards(void)
{
	HotFlush	hf = {.rel = &rel,.part_id = 1,.seal_dir = NO_BLOCK};
	volatile bool failed = false;

	fail_seal_mode = true;
	fail_read = false;
	fail_write_part = true;
	fail_phase1_commit = false;
	lock_shards_calls = 0;
	unlock_shards_calls = 0;
	init_stub_dir();
	pg_atomic_init_u32(&entry.dir_blk, 3);
	pg_atomic_init_u32(&entry.nshards, 1);
	pg_atomic_init_u32(&entry.active, 1);

	PG_TRY();
	{
		flush_shared(&hf, NULL, &t, hold(&entry), 7, false);
	}
	PG_CATCH();
	{
		failed = true;
	}
	PG_END_TRY();
	fail_seal_mode = false;
	fail_write_part = false;

	SIFT_CHECK(failed);
	SIFT_CHECKF(lock_shards_calls >= 2 && lock_shards_calls == unlock_shards_calls,
				"desynced shm_load and flush_seal both lock/unlock shards symmetrically (%d/%d)",
				lock_shards_calls, unlock_shards_calls);
}

#endif

int
main(void)
{
	pgshim_keep();
	pgshim_error_hook = pgtry_throw;
#ifndef __SANITIZE_THREAD__
	/* ThreadSanitizer does not find the jmp_buf of a PG_TRY that the ERROR goes to */
	for (int i = 0; i <= HELD_MAX; i++)
		test_failed_flush(true);
	test_failed_flush(false);
	test_phase2_error_requeues_and_releases_part();
	test_phase1_commit_faults();
	test_failed_sync_restores_shard_holdoff();
	test_failed_dir_visit_unlocks_buffer();
	test_desynced_shm_load_locks_shards();
#endif
	return sift_check_summary();
}

/* Explicit unreached in-tree test doubles (not autostubbed) */
void sift_l0_href_format(char *pg, BlockNumber prev, uint16 chain_pages, uint32 chain_rows) { pgshim_unreached("sift_l0_href_format"); }
void sift_l0_href_seal(char *pg) { pgshim_unreached("sift_l0_href_seal"); }
void sift_span_fail(const char *what, size_t need, size_t have) { pgshim_unreached("sift_span_fail"); }
void * sift_dsm_try(const char *name, Size size, SiftDsmInit init) { pgshim_unreached("sift_dsm_try"); }
uint64 sift_f2_step_budget(void) { pgshim_unreached("sift_f2_step_budget"); }
void sift_l0_gc_init(SiftL0GroupCommit *gc) { pgshim_unreached("sift_l0_gc_init"); }
uint64 sift_maint_page_write_cost(Relation rel, uint64 pages) { pgshim_unreached("sift_maint_page_write_cost"); }
bool sift_maint_step_can_write_since(uint64 budget, uint64 bytes, bool indivisible, uint64 started) { pgshim_unreached("sift_maint_step_can_write_since"); }
void sift_manifest_find_key(Relation rel, const uint8 *key, SiftPartitionEntry *out) { pgshim_unreached("sift_manifest_find_key"); }
