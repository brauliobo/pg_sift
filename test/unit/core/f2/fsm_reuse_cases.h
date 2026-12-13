#include "core/f2/fsm/check.c"
#include "core/f2/fsm/shrink.c"
#include "core/f2/block_walk.c"
void sweep_note_orphans(const RelFileLocator *loc);
#define sift_fsm_note_orphans sweep_note_orphans
#include "core/f2/fsm/sweep.c"
#undef sift_fsm_note_orphans

#include "core/shm/lease_retired.c"
#include "test/unit/core/shm/stub_lwlock.h"

SiftStructEpochStats sift_struct_epoch_stats;
static SiftRetiredPools retired_pools;
static RetiredOverflowVal overflow_value;
static RelFileLocator overflow_key;
static bool overflow_live;

void
sift_shm_dhash_ctrl_init(SiftShmDHashCtrl *ctrl, int tranche, uint32 key_size, uint32 val_size)
{
	*ctrl = (SiftShmDHashCtrl) {.key_size = key_size,.val_size = val_size};
}

bool
sift_shm_dhash_attach(SiftShmDHashLocal *local, SiftShmDHashCtrl *ctrl, bool create, const char *name)
{
	local->ctrl = ctrl;
	return true;
}

bool
sift_shm_dhash_mutate(SiftShmDHashLocal *local, const void *key, uint64 hash, bool insert, SiftShmDHashMutateFn fn, void *arg, bool *created)
{
	SIFT_CHECK(insert && !overflow_live);
	memcpy(&overflow_key, key, sizeof(overflow_key));
	fn(&overflow_value, true, arg);
	overflow_live = true;
	return true;
}

bool
sift_shm_dhash_take(SiftShmDHashLocal *local, const void *key, uint64 hash, void *out)
{
	if (!overflow_live || !RelFileLocatorEquals(overflow_key, *(const RelFileLocator *) key))
		return false;
	memcpy(out, &overflow_value, sizeof(overflow_value));
	overflow_live = false;
	return true;
}

int
sift_lease_retired_drain(const RelFileLocator *loc, BlockNumber *pages)
{
	return sift_retired_pool_take(&retired_pools, loc, pages);
}

SiftColMetaPageData sift_col_meta_read(Relation rel) { return *SIFT_COL_META(mock_pages[0].data); }
BlockNumber *sift_manifest_tier_blocks(Relation rel, const SiftColMetaPageData *meta, int *n) { *n = 0; return NULL; }
SiftManifestScopeRef *sift_manifest_read_scopes(Relation rel, const SiftColMetaPageData *meta, int *n) { *n = 0; return NULL; }
SiftPartDesc *sift_manifest_read_parts(Relation rel, const SiftPartitionEntry *entry, int *n) { *n = 0; return palloc(sizeof(SiftPartDesc)); }
void
sift_part_tail_read(Relation rel, const SiftPartitionEntry *entry, SiftPartTailView *out)
{
	*out = (SiftPartTailView) {.l0_head = InvalidBlockNumber,.pd_head = InvalidBlockNumber,.col_delta = {.delta_head_blkno = InvalidBlockNumber}};
}
SiftColDeltaPageReader sift_col_delta_disk_reader(SiftColDeltaDiskReader *disk) { return (SiftColDeltaPageReader) {0}; }
bool CheckRelationLockedByMe(Relation rel, LOCKMODE mode, bool orstronger) { return false; }
bool sift_cache_room(Size bytes) { return false; }
bool sift_shm_is_exiting(void) { return false; }
static OrphanHints mock_orphan_hints;
static bool mock_orphan_hints_enabled;
void *
sift_dsm_try(const char *name, Size size, SiftDsmInit init)
{
	if (mock_orphan_hints_enabled && strcmp(name, "sift_orphan_hint_1") == 0)
	{
		SIFT_CHECK(size == sizeof(mock_orphan_hints));
		init(&mock_orphan_hints);
		return &mock_orphan_hints;
	}
	return NULL;
}
void sift_shm_register_before_exit(pg_on_exit_callback cb, Datum arg) {}
bool IsTransactionState(void) { return false; }
TimestampTz GetCurrentStatementStartTimestamp(void) { return GetCurrentTimestamp(); }


static void
test_retired_pool_batches(void)
{
	const RelFileLocator *loc = &mock_rel.rd_locator;
	BlockNumber retired[40];
	RelFileLocator discarded;
	Page root = mock_pages[SIFT_FSM_BLKNO].data;
	Page partdir = mock_pages[2].data;
	SiftColMetaPageData *meta;
	SiftRetiredPool *slot;

	setup_mock_fsm(74, 0, InvalidFullTransactionId);
	mock_index_info.indisready = true;
	meta = SIFT_COL_META(mock_pages[0].data);
	meta->partdir_root_blk = 2;
	meta->scope_dir_blk = meta->jrnl_blk = InvalidBlockNumber;
	meta->common.compat_flags = SIFT_COMPAT_FSM_STRUCT_Q;
	meta->common.ro_compat_flags = SIFT_ROCOMPAT_FSM_ROOT_V2;
	sift_meta_seal(mock_pages[0].data, sizeof(*meta));
	sift_page_init_part(partdir, SIFT_PT_PARTDIR, 0, 0);
	*PDIR(partdir) = (SiftPartDirPageData) {.magic = SIFT_PARTDIR_MAGIC,.nentries = 1};
	LEAF(partdir)[0] = (SiftPartitionEntry) {.manifest_blk = InvalidBlockNumber};
	SiftPageSetUsed(partdir, sizeof(SiftPartDirPageData) + sizeof(SiftPartitionEntry));
	sift_page_seal(partdir);
	sift_fsm_slab_add(root, 10, 64);
	for (int i = 0; i < lengthof(retired); i++)
	{
		retired[i] = 10 + i;
		SLABS(root)->slab[1].free[0] &= ~(UINT64CONST(1) << i);
		FSMM(root)->meta_free_count--;
	}
	FSMM(root)->pool_lo = retired[SIFT_LEASE_PAGES];
	FSMM(root)->pool_mask = 255;
	sift_fsm_root_seal(root);

	sift_retired_pool_init(&retired_pools, 0);
	for (int i = 0; i < SIFT_RETIRED_PROBES; i++)
	{
		slot = retired_slot_at(&retired_pools, retired_hash(loc), i);
		slot->locator = (RelFileLocator) {.dbOid = 1,.relNumber = i + 1};
		slot->n = 1;
	}
	pg_atomic_write_u32(&retired_pools.count, SIFT_RETIRED_PROBES);
	SIFT_CHECK(!sift_retired_pool_put(&retired_pools, loc, retired + SIFT_LEASE_PAGES, lengthof(retired) - SIFT_LEASE_PAGES, &discarded));
	slot->n = -1;
	pg_atomic_fetch_sub_u32(&retired_pools.count, 1);
	SIFT_CHECK(!sift_retired_pool_put(&retired_pools, loc, retired, SIFT_LEASE_PAGES, &discarded));
	SIFT_CHECK(overflow_live && slot->n == SIFT_LEASE_PAGES);

	SIFT_CHECKF(sift_fsm_sweep_orphans(&mock_rel) == 0, "the sweep has no orphans once the retired pools are drained");
	SIFT_CHECK(FSMM(root)->swept_start == server_start());
	SIFT_CHECKF(!overflow_live, "both retired pools were drained before the sweep");
	sift_fsm_meta_pool_drain(&mock_rel);
	SIFT_CHECK(sift_fsm_check(&mock_rel).meta_free == 71);
	mock_index_info.indisready = false;
}

static void
test_recycle_slab_reserve(void)
{
	Page root = mock_pages[SIFT_FSM_BLKNO].data;
	FsmCtx c = {.rel = &mock_rel,.buf0 = 1};

	setup_mock_fsm(34, 0, InvalidFullTransactionId);
	sift_fsm_slab_add(root, 10, 8);
	sift_fsm_slab_add(root, 18, 16);
	SLABS(root)->slab[0].free[0] = 0;
	SLABS(root)->slab[1].free[0] = 0;
	FSMM(root)->meta_free_count = 16;
	sift_fsm_root_seal(root);
	SIFT_CHECKF(sift_fsm_recycle_empty_slabs(&c, 1) == 0, "the last free slab is retained");
	SIFT_CHECKF(FSMM(root)->meta_free_count == 16, "retained slab keeps its free count");
	SLABS(root)->slab[1].free[0] = 255;
	FSMM(root)->meta_free_count = 24;
	sift_fsm_root_seal(root);
	SIFT_CHECKF(sift_fsm_recycle_empty_slabs(&c, 1) == 16, "the tail slab drops at the reserve");
	SIFT_CHECKF(FSMM(root)->meta_free_count == SIFT_FSM_SMALL_META_RESERVE, "the full reserve remains after recycling");
}

int max_wal_senders = 1;
static WalSndCtlData mock_replication = {.walsnds = {{0}}};
WalSndCtlData *WalSndCtl = &mock_replication;

static void
test_struct_replay_batches(void)
{
	const uint32 entries = 2 * SIFT_FSM_STRUCT_RECLAIM_MAX_PAGES + 2;
	const BlockNumber head = 10;
	const BlockNumber tail = head + entries + 2;
	Page root = mock_pages[SIFT_FSM_BLKNO].data;
	Page page = mock_pages[head].data;
	Page next = mock_pages[tail].data;
	FsmCtx c = {.rel = &mock_rel,.buf0 = 1};

	setup_mock_fsm(200, 0, InvalidFullTransactionId);
	sift_fsm_root_struct_init(root);
	sift_fsm_slab_add(root, head, 256);
	SpinLockInit(&WalSndCtl->walsnds[0].mutex);
	WalSndCtl->walsnds[0].pid = 1;
	WalSndCtl->walsnds[0].kind = REPLICATION_KIND_PHYSICAL;
	WalSndCtl->walsnds[0].apply = 99;
	mock_idx_rel.relpersistence = RELPERSISTENCE_PERMANENT;
	sift_struct_epoch_stats = (SiftStructEpochStats) {0};
	mock_struct_floor = 1;
	mock_write_lsn = 300;
	*FSMSTRUCT(root) = (SiftFsmStructQueue) {.struct_epoch = 1,.head = head,.tail = tail,.extents = entries,.blocks = entries};
	SLABS(root)->slab[1].free[0] = 0;
	SLABS(root)->slab[1].free[1] = 0;
	SLABS(root)->slab[1].free[2] &= ~UINT64CONST(31);
	FSMM(root)->meta_free_count -= entries + 3;
	sift_fsm_root_seal(root);
	PageSetLSN(root, 100);
	sift_fsm_init_list_page(page, SIFT_FSM_CLASS_STRUCT_Q, SIFT_FSM_PAGE_DEFERRED | SIFT_FSM_PAGE_STRUCT_BATCH, tail);
	sift_fsm_init_list_page(next, SIFT_FSM_CLASS_STRUCT_Q, SIFT_FSM_PAGE_DEFERRED | SIFT_FSM_PAGE_STRUCT_BATCH, InvalidBlockNumber);
	for (uint32 i = 0; i < entries; i++)
	{
		SiftFsmPageData *p = FSMP(i + 1 == entries ? next : page);

		p->ext[p->nentries++] = (SiftFsmExtent) {.start = head + 1 + i,.nblocks = 1,.retire_epoch = 1};
	}
	sift_fsm_list_seal(page);
	sift_fsm_list_seal(next);
	PageSetLSN(page, 90);
	PageSetLSN(next, 91);

	SIFT_CHECK(sift_fsm_reclaim_struct_batch(&c, PG_UINT32_MAX) == 0);
	SIFT_CHECK(sift_struct_epoch_stats.reader_blocked == 1 && sift_struct_epoch_stats.replay_blocked == 0);
	mock_struct_floor = 3;
	SIFT_CHECKF(sift_fsm_reclaim_struct_batch(&c, PG_UINT32_MAX) == 0, "detached pages wait for the publication record");
	SIFT_CHECK(sift_struct_epoch_stats.reader_blocked == 1 && sift_struct_epoch_stats.replay_blocked == 1);
	FSMSTRUCT(root)->struct_epoch++;
	FSMSTRUCT(root)->blocks++;
	FSMSTRUCT(root)->extents++;
	FSMP(next)->ext[FSMP(next)->nentries++] = (SiftFsmExtent) {.start = tail - 1,.nblocks = 1,.retire_epoch = 2};
	sift_fsm_root_seal(root);
	sift_fsm_list_seal(next);
	PageSetLSN(root, 200);
	PageSetLSN(next, 200);
	WalSndCtl->walsnds[0].apply = 100;
	SIFT_CHECKF(sift_fsm_reclaim_struct_batch(&c, PG_UINT32_MAX) == entries + 1, "one replay position covers all records of the old batch");
	SIFT_CHECK(FSMSTRUCT(root)->blocks == 1 && FSMSTRUCT(root)->head == tail);
	WalSndCtl->walsnds[0].apply = 200;
	SIFT_CHECK(sift_fsm_reclaim_struct_batch(&c, PG_UINT32_MAX) == 2);
	SIFT_CHECK(FSMSTRUCT(root)->blocks == 0 && FSMSTRUCT(root)->head == InvalidBlockNumber);
	mock_struct_floor = 0;
	mock_write_lsn = InvalidXLogRecPtr;
	mock_idx_rel.relpersistence = 0;
	WalSndCtl->walsnds[0].pid = 0;
}

static void
test_pinned_quarantine_reads(void)
{
	const int sizes[] = {1, 4};
	const FullTransactionId pinned = FullTransactionIdFromEpochAndXid(0, 150);
	Page root = mock_pages[SIFT_FSM_BLKNO].data;

	for (int i = 0; i < lengthof(sizes); i++)
	{
		const int pages = sizes[i];

		setup_mock_fsm(200, 0, InvalidFullTransactionId);
		sift_fsm_slab_add(root, 10, 16);
		for (int k = 0; k < pages; k++)
		{
			Page q = mock_pages[3 + k].data;

			sift_fsm_init_list_page(q, SIFT_FSM_CLASS_QUEUE, SIFT_FSM_PAGE_DEFERRED,
									k + 1 < pages ? 4 + k : InvalidBlockNumber);
			FSMP(q)->ext[0] = (SiftFsmExtent) {.start = 50 + 2 * k,.nblocks = 1,.safexid = pinned};
			FSMP(q)->nentries = 1;
			sift_fsm_list_seal(q);
			SLABS(root)->slab[0].free[0] &= ~(UINT64CONST(1) << (k + 1));
		}
		FSMM(root)->quarantine_head = 3;
		FSMM(root)->quarantine_tail = 2 + pages;
		FSMM(root)->quarantine_extents = FSMM(root)->quarantine_blocks = pages;
		FSMM(root)->meta_free_count -= pages;
		FSMV2(root)->quarantine_min_safexid = pinned;
		FSMV2(root)->quarantine_min_count = pages;
		sift_fsm_root_seal(root);

		mock_next_xid = FullTransactionIdFromEpochAndXid(0, 200);
		mock_oldest_xid = pinned;
		mock_queue_pages = pages;
		mock_queue_reads = 0;
		SIFT_CHECK(sift_fsm_reclaim(&mock_rel) == 0);
		SIFT_CHECK(FSMM(root)->quarantine_blocks == pages && sift_fsm_root_reusable(FSMM(root)) == 0);
		printf("pinned MVCC queue with %d page(s): %d page visits\n", pages, mock_queue_reads);
		SIFT_CHECKF(mock_queue_reads == 0, "pinned MVCC queue must not be walked");

		mock_oldest_xid = FullTransactionIdFromEpochAndXid(0, 151);
		SIFT_CHECK(sift_fsm_reclaim(&mock_rel) == pages);
		SIFT_CHECK(FSMM(root)->quarantine_blocks == 0 && sift_fsm_root_reusable(FSMM(root)) == pages);
		mock_queue_pages = 0;
	}
}

static void
test_alloc_shrink_blocked(void)
{
	const uint32 sizes[] = {32, 64};
	const BlockNumber high_water = 220;
	Page root = mock_pages[SIFT_FSM_BLKNO].data;
	Page meta = mock_pages[0].data;

	for (int i = 0; i < lengthof(sizes); i++)
	{
		setup_mock_fsm(high_water, 0, InvalidFullTransactionId);
		SIFT_COL_META(meta)->shrink_blocked = 1;
		sift_meta_seal(meta, SIFT_COL_META(meta)->common.struct_size);
		sift_fsm_slab_add(root, 10, 16);
		sift_fsm_root_seal(root);

		FsmCtx c = sift_fsm_ctx_open(&mock_rel);

		sift_fsm_push_free_run(&c, 70, sizes[i]);
		sift_fsm_push_free_run(&c, 180, 1);
		sift_fsm_push_free_run(&c, 160, 1);
		sift_fsm_ctx_close(&c);

		const SiftExtent small = sift_fsm_alloc(&mock_rel, 1);
		const SiftExtent large = sift_fsm_alloc(&mock_rel, sizes[i]);
		const BlockNumber growth = SIFT_COL_META(meta)->high_water - high_water;

		printf("blocked shrink, 1 then %u blocks: %u high-water growth\n", sizes[i], growth);
		SIFT_CHECKF(growth == 0, "both allocations must fit below the high-water mark");
		SIFT_CHECKF(small.start == 160 && large.start == 70, "smallest fitting class, then lowest address");
	}
}

void sift_test_phase_wait(int phase pg_attribute_unused()) {}
bool sift_maint_standby_blocks_tail(void) { return false; }

static BlockNumber
lowest_free_start(void)
{
	FsmCtx		c = sift_fsm_ctx_open(&mock_rel);
	BlockNumber lowest = InvalidBlockNumber, start;

	for (int k = 0; k < SIFT_FSM_NCLASSES; k++)
		if (peek_lowest(&c, FSMM(mock_pages[SIFT_FSM_BLKNO].data), k, &start) && (lowest == InvalidBlockNumber || start < lowest))
			lowest = start;
	sift_fsm_ctx_close(&c);
	return lowest;
}

static void
test_shrink_flag_clears_after_idle_pass(void)
{
	Page root = mock_pages[SIFT_FSM_BLKNO].data;
	Page meta = mock_pages[0].data;
	SiftTailShrinkResult res;

	/* Interior holes below live blocks cannot be cut and must not take the exclusive lock even while scanned */
	setup_mock_fsm(220, 0, InvalidFullTransactionId);
	sift_fsm_slab_add(root, 10, 16);
	sift_fsm_root_seal(root);
	{
		FsmCtx c0 = sift_fsm_ctx_open(&mock_rel);

		sift_fsm_push_free_run(&c0, 70, 32);
		sift_fsm_push_free_run(&c0, 160, 1);
		sift_fsm_ctx_close(&c0);
	}
	mock_rel.rd_refcnt = 2;
	res = sift_fsm_tail_shrink(&mock_rel, false);
	mock_rel.rd_refcnt = 0;
	SIFT_CHECKF(!res.lock_skipped && res.blocks_truncated == 0 && SIFT_COL_META(meta)->shrink_blocked == 0,
				"interior holes alone skip the lock without blocking");

	/* An idle primary: the quarantine was released at the next xid, which only the lock of a cut lets mature */
	mock_next_xid = mock_oldest_xid = FullTransactionIdFromEpochAndXid(0, 200);
	setup_mock_fsm(220, 8, mock_next_xid);
	sift_fsm_slab_add(root, 10, 16);
	sift_fsm_root_seal(root);

	FsmCtx c = sift_fsm_ctx_open(&mock_rel);

	sift_fsm_push_free_run(&c, 70, 32);
	sift_fsm_push_free_run(&c, 160, 1);
	sift_fsm_ctx_close(&c);

	SIFT_COL_META(meta)->common.compat_flags |= SIFT_COMPAT_PACK_OWNERS;
	sift_meta_seal(meta, SIFT_COL_META(meta)->common.struct_size);
	PageSetLSN(meta, 100);
	WalSnd	   *sender = &WalSndCtl->walsnds[0];

	SpinLockInit(&sender->mutex);
	sender->pid = 1;
	sender->kind = REPLICATION_KIND_PHYSICAL;
	sender->apply = 99;
	mock_idx_rel.relpersistence = RELPERSISTENCE_PERMANENT;
	mock_rel.rd_refcnt = 2;
	res = sift_fsm_tail_shrink(&mock_rel, false);
	SIFT_CHECKF(!res.lock_skipped && !SIFT_COL_META(meta)->shrink_blocked, "unreplayed payload cannot justify a cut lock");
	SIFT_CHECK(FSMM(root)->quarantine_blocks == 8);
	sender->apply = 100;
	res = sift_fsm_tail_shrink(&mock_rel, false);
	mock_idx_rel.relpersistence = 0;
	sender->pid = 0;
	mock_rel.rd_refcnt = 0;
	SIFT_CHECKF(res.lock_skipped && SIFT_COL_META(meta)->shrink_blocked == 1, "a scanned relation blocks the shrink");

	res = sift_fsm_tail_shrink(&mock_rel, false);
	printf("locked pass with nothing to cut: %lu blocks cut, shrink_blocked %u\n",
		   (unsigned long) res.blocks_truncated, SIFT_COL_META(meta)->shrink_blocked);
	SIFT_CHECKF(!res.lock_skipped && res.blocks_truncated == 0, "the lock is taken and nothing is cut");
	SIFT_CHECKF(SIFT_COL_META(meta)->shrink_blocked == 0, "a finished shrink pass clears the blocked mark");

	const BlockNumber lowest = lowest_free_start();

	SIFT_CHECKF(sift_fsm_alloc(&mock_rel, 1).start == lowest, "allocation packs at the lowest free address again");

	/* A vacuum read pin holds matured quarantine back until the exclusive pass, so preview still reports the scan block */
	mock_next_xid = FullTransactionIdFromEpochAndXid(0, 200);
	mock_oldest_xid = FullTransactionIdFromEpochAndXid(0, 190);
	setup_mock_fsm(220, 8, FullTransactionIdFromEpochAndXid(0, 150));
	sift_fsm_slab_add(root, 10, 16);
	sift_fsm_root_seal(root);
	sift_horizon_vacuum_read_pin(&mock_rel);
	res = sift_fsm_tail_shrink(&mock_rel, false);
	sift_horizon_vacuum_read_end(&mock_rel);
	SIFT_CHECKF(res.lock_skipped && SIFT_COL_META(meta)->shrink_blocked == 1, "a vacuum read pin blocks the shrink");
	res = sift_fsm_tail_shrink(&mock_rel, false);
	SIFT_CHECKF(!res.lock_skipped && res.blocks_truncated == 0 && SIFT_COL_META(meta)->shrink_blocked == 0,
				"releasing the pin lets the shrink clear the blocked mark");
}

static void
test_orphan_hints_isolated(void)
{
	Page		root = mock_pages[SIFT_FSM_BLKNO].data;
	bool		ovf = false;
	uint64		seen;

	hints = NULL;
	hints_tried = false;
	mock_orphan_hints_enabled = true;
	setup_mock_fsm(200, 0, InvalidFullTransactionId);
	sift_fsm_mark_clean_init(&mock_rel);
	SIFT_CHECKF(!sift_fsm_sweep_due(&mock_rel), "clean-initialized relation has no sweep due");

	/* Note orphans across 64 unrelated relations: tagged hints must not trigger a spurious sweep on mock_rel */
	for (Oid r = 1000; r < 1064; r++)
	{
		RelFileLocator other = {.spcOid = 1663,.dbOid = 5,.relNumber = r};

		sweep_note_orphans(&other);
	}
	SIFT_CHECKF(!sift_fsm_sweep_due(&mock_rel), "unrelated orphan notes do not trigger sweep on mock_rel");

	/* Note an orphan on mock_rel itself: sweep_due becomes true until cleared */
	sweep_note_orphans(&mock_rel.rd_locator);
	SIFT_CHECKF(sift_fsm_sweep_due(&mock_rel), "orphan note for mock_rel triggers sweep");
	seen = orphan_hint_read(&mock_rel, &ovf);
	SIFT_CHECK(!ovf && (seen & ORPHAN_CNT_MASK) == 1);
	orphan_hint_clear(&mock_rel, seen, ovf);
	SIFT_CHECKF(!sift_fsm_sweep_due(&mock_rel), "cleared orphan hint leaves sweep_due false");
	(void) root;
	hints = NULL;
	hints_tried = false;
	mock_orphan_hints_enabled = false;
}

static void
test_exclusive_reclaim_honors_standby_horizon(void)
{
	mock_standby_streams = true;
	sift_standby_conflicts = false;
	mock_next_xid = FullTransactionIdFromEpochAndXid(0, 200);
	mock_oldest_xid = FullTransactionIdFromEpochAndXid(0, 190);
	mock_standby_horizon = FullTransactionIdFromEpochAndXid(0, 150);

	setup_mock_fsm(200, 8, FullTransactionIdFromEpochAndXid(0, 150));
	SIFT_CHECK(sift_fsm_reclaim_exclusive(&mock_rel, true) == 0);
	SIFT_CHECK(FSMM(mock_pages[SIFT_FSM_BLKNO].data)->quarantine_blocks == 8);

	mock_standby_horizon = FullTransactionIdFromEpochAndXid(0, 151);
	SIFT_CHECK(sift_fsm_reclaim_exclusive(&mock_rel, true) == 8);
	SIFT_CHECK(FSMM(mock_pages[SIFT_FSM_BLKNO].data)->quarantine_blocks == 0);

	/* Idle primary with no standby pin frees at next_xid under conflicts off */
	mock_standby_horizon = mock_next_xid;
	setup_mock_fsm(200, 8, mock_next_xid);
	SIFT_CHECK(sift_fsm_reclaim_exclusive(&mock_rel, true) == 8);
	SIFT_CHECK(FSMM(mock_pages[SIFT_FSM_BLKNO].data)->quarantine_blocks == 0);

	mock_standby_streams = false;
	mock_standby_horizon = InvalidFullTransactionId;
	sift_standby_conflicts = true;
}

static void
test_advancing_minimum(void)
{
	Page		root = mock_pages[1].data;
	Page		head = mock_pages[2].data;

	setup_mock_fsm(200, 1, FullTransactionIdFromEpochAndXid(0, 90));
	mock_idx_rel.relpersistence = RELPERSISTENCE_PERMANENT;
	PageSetLSN(root, 100);
	FSMP(head)->next_blk = 3;
	for (int k = 3; k <= 6; k++)
	{
		Page		page = mock_pages[k].data;

		sift_fsm_init_list_page(page, SIFT_FSM_CLASS_QUEUE, SIFT_FSM_PAGE_DEFERRED,
								k == 6 ? InvalidBlockNumber : k + 1);
		FSMP(page)->nentries = 3;
		for (int i = 0; i < 3; i++)
			FSMP(page)->ext[i] = (SiftFsmExtent) {.start = 60 + 3 * k + i, .nblocks = 1,
				.safexid = FullTransactionIdFromEpochAndXid(0, i ? 150 : 180)};
		sift_fsm_list_seal(page);
	}
	mock_queue_reads = 0;
	mock_queue_pages = 4;
	for (int xid = 100; xid <= 160; xid += 10)
	{
		FSMP(head)->ext[0].safexid = FullTransactionIdFromEpochAndXid(0, xid);
		sift_fsm_list_seal(head);
		sift_fsm_quarantine_refresh(&mock_rel, root, FSMP(head));
		SIFT_CHECK(XidFromFullTransactionId(FSMV2(root)->quarantine_min_safexid) == Min(xid, 150));
		SIFT_CHECK(FSMV2(root)->quarantine_min_count == (xid < 150 ? 1 : xid == 150 ? 9 : 8));
		SIFT_CHECK(mock_queue_reads == 4);
	}
	PageSetLSN(root, 101);
	FSMP(mock_pages[4].data)->ext[0].safexid = FullTransactionIdFromEpochAndXid(0, 120);
	sift_fsm_list_seal(mock_pages[4].data);
	sift_fsm_quarantine_refresh(&mock_rel, root, FSMP(head));
	SIFT_CHECK(mock_queue_reads == 8);
	SIFT_CHECK(XidFromFullTransactionId(FSMV2(root)->quarantine_min_safexid) == 120);
	mock_queue_pages = 0;
	mock_idx_rel.relpersistence = 0;
}
