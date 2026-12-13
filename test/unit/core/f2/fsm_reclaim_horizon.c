#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "access/xact.h"
#include "miscadmin.h"
#include "catalog/pg_class.h"
#include "catalog/index.h"
#include "storage/bufmgr.h"
#include "storage/lock.h"
#include "storage/proc.h"
#include "utils/rel.h"
#include "col/f2/scope/bridge.h"
#include "core/dispatch.h"
#include "test/common/check.h"
#include "test/common/pgshim.h"

/* Mock PG lock manager and proc array before including horizon.c & reclaim.c */
static FullTransactionId mock_next_xid;
static FullTransactionId mock_oldest_xid;
static FullTransactionId mock_bridge_fence;
static FullTransactionId mock_standby_horizon;
static bool mock_standby_streams = false;
static bool mock_other_vac_read = false;
static bool mock_self_vac_share = false;
static bool mock_self_vac_excl = false;
static int mock_lock_count = 0;
static int mock_xlog_finishes = 0;
static int mock_queue_pages, mock_queue_reads;
static XLogRecPtr mock_write_lsn;
static uint64 mock_struct_floor;
static int mock_buf0_releases = 0;
static int mock_orphan_notes = 0;
static bool mock_xlog_start_fail = false;
static bool mock_xlog_finish_fail = false;
static bool mock_part_open_fail = false;
static bool mock_track_holdoff = false;
static bool mock_check_deadlock = false;
static int	mock_buf_locks[256];
static SubTransactionId mock_subxid = 1;
static XactCallback mock_xact_cb = NULL;
static void *mock_xact_arg = NULL;
static SubXactCallback mock_subxact_cb = NULL;
static void *mock_subxact_arg = NULL;

typedef struct MockShareLock
{
	Oid			relId;
	int			count;
} MockShareLock;
static MockShareLock mock_share_locks[64];

static void mock_share_locks_reset(void)
{
	memset(mock_share_locks, 0, sizeof(mock_share_locks));
	mock_self_vac_share = false;
	mock_lock_count = 0;
}
static int *
mock_share_slot(Oid relId, bool create)
{
	int			free_i = -1;
	for (int i = 0; i < 64; i++)
	{
		if (mock_share_locks[i].count > 0 && mock_share_locks[i].relId == relId)
			return &mock_share_locks[i].count;
		if (mock_share_locks[i].count == 0 && free_i < 0)
			free_i = i;
	}
	if (!create || free_i < 0)
		return NULL;
	mock_share_locks[free_i].relId = relId;
	return &mock_share_locks[free_i].count;
}

int
sift_xact_callback(XactCallback fn, void *arg)
{
	mock_xact_cb = fn;
	mock_xact_arg = arg;
	return 0;
}

void
sift_subxact_callback(SubXactCallback fn, void *arg)
{
	mock_subxact_cb = fn;
	mock_subxact_arg = arg;
}

SubTransactionId
GetCurrentSubTransactionId(void)
{
	return mock_subxid;
}
static FormData_pg_class mock_heap_rel = {.relkind = RELKIND_RELATION};
static FormData_pg_class mock_idx_rel = {.relkind = RELKIND_INDEX};
static FormData_pg_index mock_index_info = {.indrelid = 100};
static RelationData mock_heap = {.rd_rel = &mock_heap_rel};
static RelationData mock_rel = {
	.rd_id = 200,
	.rd_rel = &mock_idx_rel,
	.rd_index = &mock_index_info,
	.rd_lockInfo = {.lockRelId = {.dbId = 1, .relId = 200}},
	.rd_smgr = NULL
};
static PGPROC mock_proc = {0};
PGPROC *MyProc = &mock_proc;

FullTransactionId ReadNextFullTransactionId(void) { return mock_next_xid; }
TransactionId GetOldestNonRemovableTransactionId(Relation rel pg_attribute_unused()) { return XidFromFullTransactionId(mock_oldest_xid); }
Relation RelationIdGetRelation(Oid relationId pg_attribute_unused()) { return &mock_heap; }
void RelationClose(Relation relation pg_attribute_unused()) {}
bool GlobalVisCheckRemovableFullXid(Relation rel pg_attribute_unused(), FullTransactionId xid) { return FullTransactionIdPrecedes(xid, mock_oldest_xid); }

bool
LockHeldByMe(const LOCKTAG *locktag, LOCKMODE lockmode, bool sessionLock)
{
	(void) sessionLock;
	if (lockmode != ShareLock)
		return mock_self_vac_excl;
	if (locktag != NULL)
	{
		int		   *cnt = mock_share_slot((Oid) locktag->locktag_field2, false);
		return cnt != NULL && *cnt > 0;
	}
	return mock_self_vac_share;
}

LockAcquireResult
LockAcquire(const LOCKTAG *locktag, LOCKMODE lockmode, bool sessionLock, bool dontWait)
{
	(void) sessionLock;
	if (lockmode == ExclusiveLock)
	{
		if (dontWait && mock_other_vac_read)
			return LOCKACQUIRE_NOT_AVAIL;
		mock_self_vac_excl = true;
		return LOCKACQUIRE_OK;
	}
	if (locktag != NULL)
	{
		int		   *cnt = mock_share_slot((Oid) locktag->locktag_field2, true);
		if (cnt != NULL)
			(*cnt)++;
	}
	mock_self_vac_share = true;
	mock_lock_count++;
	return LOCKACQUIRE_OK;
}

bool
LockRelease(const LOCKTAG *locktag, LOCKMODE lockmode, bool sessionLock)
{
	(void) sessionLock;
	if (lockmode == ExclusiveLock)
		mock_self_vac_excl = false;
	else
	{
		if (locktag != NULL)
		{
			int		   *cnt = mock_share_slot((Oid) locktag->locktag_field2, false);
			if (cnt != NULL && *cnt > 0)
				(*cnt)--;
		}
		if (mock_lock_count > 0)
			mock_lock_count--;
		if (mock_lock_count == 0)
			mock_self_vac_share = false;
	}
	return true;
}

void
LockPage(Relation relation, BlockNumber blkno, LOCKMODE lockmode)
{
	LOCKTAG		tag;
	if (relation != NULL)
		SET_LOCKTAG_PAGE(tag, relation->rd_lockInfo.lockRelId.dbId, relation->rd_lockInfo.lockRelId.relId, blkno);
	(void) LockAcquire(relation != NULL ? &tag : NULL, lockmode, false, false);
}

bool
ConditionalLockPage(Relation relation, BlockNumber blkno, LOCKMODE lockmode)
{
	LOCKTAG		tag;
	if (relation != NULL)
		SET_LOCKTAG_PAGE(tag, relation->rd_lockInfo.lockRelId.dbId, relation->rd_lockInfo.lockRelId.relId, blkno);
	return LockAcquire(relation != NULL ? &tag : NULL, lockmode, false, true) == LOCKACQUIRE_OK;
}

void
UnlockPage(Relation relation, BlockNumber blkno, LOCKMODE lockmode)
{
	LOCKTAG		tag;
	if (relation != NULL)
		SET_LOCKTAG_PAGE(tag, relation->rd_lockInfo.lockRelId.dbId, relation->rd_lockInfo.lockRelId.relId, blkno);
	(void) LockRelease(relation != NULL ? &tag : NULL, lockmode, false);
}

void sift_f2s_bridge_attach(void) {}
bool		sift_standby_conflicts = true;
bool IsInParallelMode(void) { return false; }
bool sift_maint_standby_streams(void) { return mock_standby_streams; }
FullTransactionId sift_standby_safe_horizon(Relation rel pg_attribute_unused(), bool write_log pg_attribute_unused()) { return mock_standby_horizon; }
bool
sift_f2s_bridge_fence(Relation rel pg_attribute_unused(), BlockNumber start, uint32 nblocks, FullTransactionId safexid)
{
	return FullTransactionIdIsValid(mock_bridge_fence) && !FullTransactionIdPrecedes(safexid, mock_bridge_fence) &&
		start <= 200 && nblocks > 200 - start;
}

/* Mock minimal buffer pool for reclaim.c */
#define MOCK_NBLOCKS 256
static PGAlignedBlock mock_pages[MOCK_NBLOCKS];
char *BufferBlocks = (char *) mock_pages;
int NBuffers = MOCK_NBLOCKS;

void
PageInit(Page page, Size pageSize, Size specialSize)
{
	PageHeader p = (PageHeader) page;
	memset(p, 0, pageSize);
	p->pd_lower = SizeOfPageHeaderData;
	p->pd_upper = p->pd_special = (uint16) (pageSize - specialSize);
	PageSetPageSizeAndVersion(page, pageSize, PG_PAGE_LAYOUT_VERSION);
}

Buffer
ReadBufferExtended(Relation reln pg_attribute_unused(), ForkNumber forkNum pg_attribute_unused(), BlockNumber blockNum, ReadBufferMode mode, BufferAccessStrategy strategy pg_attribute_unused())
{
	if (mode == RBM_ZERO_AND_LOCK)
	{
		if (mock_track_holdoff)
			HOLD_INTERRUPTS();
		if (mock_check_deadlock)
		{
			BlockNumber b = blockNum == P_NEW ? 0 : blockNum;
			SIFT_CHECKF(mock_buf_locks[b] == 0, "self-deadlock on block %u (RBM_ZERO_AND_LOCK)", b);
			mock_buf_locks[b]++;
		}
	}
	if (blockNum == P_NEW)
		return 1;
	SIFT_CHECK(blockNum < MOCK_NBLOCKS);
	if (blockNum >= 3 && blockNum < 3 + (BlockNumber) mock_queue_pages)
		mock_queue_reads++;
	return (Buffer) (blockNum + 1);
}

void
LockBuffer(Buffer buffer, int mode)
{
	if (mock_check_deadlock && buffer != InvalidBuffer)
	{
		int			idx = (int) buffer - 1;
		if (mode == BUFFER_LOCK_UNLOCK)
			mock_buf_locks[idx]--;
		else
		{
			SIFT_CHECKF(mock_buf_locks[idx] == 0, "self-deadlock on block %d", idx);
			mock_buf_locks[idx]++;
		}
	}
	if (!mock_track_holdoff)
		return;
	if (mode == BUFFER_LOCK_UNLOCK)
		RESUME_INTERRUPTS();
	else
		HOLD_INTERRUPTS();
}

void
UnlockReleaseBuffer(Buffer buffer)
{
	if (mock_check_deadlock && buffer != InvalidBuffer)
		mock_buf_locks[(int) buffer - 1]--;
	if (mock_track_holdoff && buffer != InvalidBuffer)
		RESUME_INTERRUPTS();
	if (buffer == 1)
		mock_buf0_releases++;
}

BlockNumber
BufferGetBlockNumber(Buffer buffer)
{
	return buffer == InvalidBuffer ? InvalidBlockNumber : (BlockNumber) (buffer - 1);
}

BlockNumber RelationGetNumberOfBlocksInFork(Relation relation pg_attribute_unused(), ForkNumber forkNum pg_attribute_unused()) { return 200; }
bool sift_wal_snapshot_conflict(Relation rel pg_attribute_unused(), BlockNumber blk pg_attribute_unused(), FullTransactionId xid pg_attribute_unused()) { return false; }

#include "access/generic_xlog.h"
#include "core/horizon.c"
#include "core/f2/fsm/fsm.c"
#include "core/f2/fsm/reclaim.c"
#include "core/f2/fsm/slab.c"
#include "core/f2/fsm/chain.c"
#include "core/f2/fsm/release_guard.c"
#include "test/common/pgtry.h"

bool sift_struct_epoch_attach(void) { return true; }
uint64 sift_struct_epoch_floor(Relation rel) { return mock_struct_floor; }
void sift_fsm_struct_reuse_log(Relation rel, const SiftFsmExtent *ext, uint32 n) {}
void sift_fsm_quarantine_note(SiftFsmRootV2 *v2 pg_attribute_unused(), FullTransactionId xid pg_attribute_unused()) {}
void sift_fsm_quarantine_refresh(Relation rel pg_attribute_unused(), SiftFsmRootV2 *v2 pg_attribute_unused(),
	const SiftFsmPageData *queue pg_attribute_unused(), SiftFsmQuarantineTail *tail pg_attribute_unused()) {}
void sift_fsm_root_v2_init(Page root, SiftFsmRootV2 summary) { *FSMV2(root) = summary; FSMM(root)->version = SIFT_FSM_VERSION_V2;
	FSMM(root)->window_first = FSMM(root)->window_target = 0;
	for (int k = 0; k < SIFT_FSM_WINDOW_CLASSES; k++) FSMV2(root)->window_prev[k] = InvalidBlockNumber; }
void sift_fsm_note_orphans(const RelFileLocator *loc pg_attribute_unused()) { mock_orphan_notes++; }
void sift_fsm_release_unpublished(Relation rel, SiftExtent *ext, int *n) { if (n != NULL && *n > 0) { sift_fsm_release(rel, ext, *n, InvalidFullTransactionId); *n = 0; } }
void sift_fsm_release_unpublished_quiet(Relation rel, SiftExtent *ext, int *n) { if (n != NULL && *n > 0) { sift_fsm_release_quiet(rel, ext, *n, InvalidFullTransactionId); *n = 0; } }

static SiftPart mock_guard_part = {0};

SiftPart *
sift_part_open(Relation rel, BlockNumber header_blk, uint64 part_gen, uint32 part_id)
{
	(void) rel;
	(void) part_id;
	if (mock_part_open_fail)
		ereport(ERROR, (errmsg("mock part open fail")));
	mock_guard_part.header_blk = header_blk;
	mock_guard_part.hdr.part_gen = part_gen;
	return &mock_guard_part;
}

SiftExtent *
sift_part_blocks(const SiftPart *part, int *n)
{
	SiftExtent *out = palloc(sizeof(SiftExtent));

	*out = (SiftExtent) {.start = part->header_blk,.nblocks = 2};
	*n = 1;
	return out;
}
static SMgrRelationData mock_smgr = {0};
SMgrRelation smgropen(RelFileLocator r pg_attribute_unused(), ProcNumber b pg_attribute_unused()) { return &mock_smgr; }
BlockNumber smgrnblocks(SMgrRelation r pg_attribute_unused(), ForkNumber f pg_attribute_unused()) { return 200; }
void smgrpin(SMgrRelation r pg_attribute_unused()) {}
bool ConditionalLockRelation(Relation r pg_attribute_unused(), LOCKMODE m pg_attribute_unused()) { return true; }
void UnlockRelation(Relation r pg_attribute_unused(), LOCKMODE m pg_attribute_unused()) {}
TimestampTz GetCurrentTimestamp(void) { return 1000000; }
const char *sift_index_ident(Relation r pg_attribute_unused()) { return "mock_idx"; }
bool sift_f2_maint_request(Relation r pg_attribute_unused(), SiftMaintKind k pg_attribute_unused(), uint64 p pg_attribute_unused(), const uint8 *key pg_attribute_unused()) { return true; }
void ReleaseBuffer(Buffer b pg_attribute_unused()) {}
bool RecoveryInProgress(void) { return false; }

static Buffer mock_xlog_bufs[8];
static char mock_xlog_copy[8][BLCKSZ];
static int mock_xlog_n = 0;

GenericXLogState *
GenericXLogStart(Relation relation)
{
	(void) relation;
	if (mock_xlog_start_fail)
		ereport(ERROR, (errmsg("mock xlog start fail")));
	mock_xlog_n = 0;
	return (GenericXLogState *) (uintptr_t) 1;
}

Page
GenericXLogRegisterBuffer(GenericXLogState *state, Buffer buffer, int flags)
{
	int			i = mock_xlog_n++;
	(void) state;
	(void) flags;
	SIFT_CHECK(i < 8);
	mock_xlog_bufs[i] = buffer;
	memcpy(mock_xlog_copy[i], BufferGetPage(buffer), BLCKSZ);
	return mock_xlog_copy[i];
}

XLogRecPtr
GenericXLogFinish(GenericXLogState *state)
{
	(void) state;
	if (mock_xlog_finish_fail)
		ereport(ERROR, (errmsg("mock xlog finish fail")));
	for (int i = 0; i < mock_xlog_n; i++)
	{
		Page page = BufferGetPage(mock_xlog_bufs[i]);

		memcpy(page, mock_xlog_copy[i], BLCKSZ);
		if (mock_write_lsn != InvalidXLogRecPtr)
			PageSetLSN(page, mock_write_lsn);
	}
	mock_xlog_n = 0;
	mock_xlog_finishes++;
	return 1;
}

void
GenericXLogAbort(GenericXLogState *state)
{
	(void) state;
	mock_xlog_n = 0;
}

Buffer
sift_col_meta_lock(Relation rel pg_attribute_unused(), int mode pg_attribute_unused())
{
	if (mock_check_deadlock)
	{
		SIFT_CHECKF(mock_buf_locks[0] == 0, "self-deadlock on block 0");
		mock_buf_locks[0]++;
	}
	if (mock_track_holdoff)
		HOLD_INTERRUPTS();
	return (Buffer) 1;
}

bool sift_xid_unassignable(void) { return false; }
bool sift_fsm_meta_move_active(Relation rel pg_attribute_unused()) { return false; }
int sift_lease_page_drain(const RelFileLocator *loc pg_attribute_unused(), BlockNumber *pages) { pages[0] = InvalidBlockNumber; return 0; }
bool sift_lease_page_room(const RelFileLocator *loc pg_attribute_unused(), bool *lost) { if (lost) *lost = false; return false; }
uint64 sift_cache_tick(void) { return 0; }
bool sift_cache_commit(void) { return false; }
MemoryContext sift_mem_allocset_create(MemoryContext parent, const char *name pg_attribute_unused()) { return AllocSetContextCreate(parent, "fsm_reclaim_horizon", ALLOCSET_DEFAULT_SIZES); }
Size MemoryContextMemAllocated(MemoryContext context pg_attribute_unused(), bool recurse pg_attribute_unused()) { return 0; }
void sift_mem_release_os(Size freed pg_attribute_unused()) {}

static void
setup_mock_fsm(BlockNumber hw, uint64 qblocks, FullTransactionId q_xid)
{
	Page p0 = mock_pages[0].data;
	Page p1 = mock_pages[1].data;
	Page pq = mock_pages[2].data;
	SiftColMetaPageData *m0;
	SiftFsmMetaPageData *m1;
	memset(mock_pages, 0, sizeof(mock_pages));
	sift_page_init_part(p0, SIFT_PT_META, 0, 0);
	m0 = SIFT_COL_META(p0);
	m0->common.struct_size = sizeof(SiftColMetaPageData);
	m0->high_water = hw;
	sift_meta_seal(p0, m0->common.struct_size);
	sift_fsm_build_root(p1, 2);
	m1 = FSMM(p1);
	if (qblocks > 0)
	{
		sift_fsm_init_list_page(pq, SIFT_FSM_CLASS_QUEUE, SIFT_FSM_PAGE_DEFERRED, InvalidBlockNumber);
		FSMP(pq)->nentries = 1;
		FSMP(pq)->ext[0] = (SiftFsmExtent) {.start = 50, .nblocks = (uint32) qblocks, .safexid = q_xid};
		sift_fsm_list_seal(pq);
		m1->quarantine_head = 2;
		m1->quarantine_tail = 2;
		m1->quarantine_extents = 1;
		m1->quarantine_blocks = qblocks;
		SLABS(p1)->slab[0].free[0] &= ~(UINT64CONST(1) << 1); /* mark blk 2 used */
		m1->meta_free_count--;
	}
	sift_fsm_root_seal(p1);
}
static void test_vacuum_read_fence(void)
{
	FullTransactionId fence = InvalidFullTransactionId;
	FsmCtx c = {.rel = &mock_rel};
	mock_other_vac_read = false;
	mock_self_vac_share = false;
	mock_lock_count = 0;
	mock_next_xid = FullTransactionIdFromEpochAndXid(0, 200);
	mock_oldest_xid = FullTransactionIdFromEpochAndXid(0, 150);
	setup_mock_fsm(200, 16, FullTransactionIdFromEpochAndXid(0, 120));

	/* Unheld: not blocked, no fence */
	SIFT_CHECK(!sift_horizon_vacuum_reading_other(&mock_rel, &fence));
	SIFT_CHECK(!FullTransactionIdIsValid(fence));

	/* Another backend holds ShareLock: blocked */
	mock_other_vac_read = true;
	SIFT_CHECK(sift_horizon_vacuum_reading_other(&mock_rel, &fence));
	mock_other_vac_read = false;

	/* This backend enters vacuum_read_begin at oldest=150 -> fence=150 */
	sift_horizon_vacuum_read_begin(&mock_rel);
	SIFT_CHECK(sift_horizon_vacuum_reading(&mock_rel));
	SIFT_CHECK(!sift_horizon_vacuum_reading_other(&mock_rel, &fence));
	SIFT_CHECK(FullTransactionIdEquals(fence, FullTransactionIdFromEpochAndXid(0, 150)));

	/* Global horizon advances to 190 while self holds vacuum_read_begin; ctx_horizon clamps to 150 */
	mock_oldest_xid = FullTransactionIdFromEpochAndXid(0, 190);
	sift_fsm_ctx_horizon(&c);
	SIFT_CHECK(!c.vacuum_reading);
	SIFT_CHECK(FullTransactionIdEquals(c.horizon, FullTransactionIdFromEpochAndXid(0, 150)));
	/* Pre-begin extent (120 < 150) IS matured; post-begin extent (160 >= 150) is NOT matured */
	SIFT_CHECK(matured(&c, &(SiftFsmExtent) {.start = 200,.nblocks = 16,.safexid = FullTransactionIdFromEpochAndXid(0, 120)}, InvalidFullTransactionId));
	SIFT_CHECK(!matured(&c, &(SiftFsmExtent) {.start = 200,.nblocks = 16,.safexid = FullTransactionIdFromEpochAndXid(0, 160)}, InvalidFullTransactionId));

	/* Nested reader pin forces block_all = true */
	sift_horizon_vacuum_read_pin(&mock_rel);
	SIFT_CHECK(sift_horizon_vacuum_reading_other(&mock_rel, &fence));
	sift_horizon_vacuum_read_end(&mock_rel);
	sift_horizon_vacuum_read_end(&mock_rel);
	SIFT_CHECK(!sift_horizon_vacuum_reading(&mock_rel));
}
static void test_bridge_fence(void)
{
	FsmCtx c = {.rel = &mock_rel};
	mock_next_xid = FullTransactionIdFromEpochAndXid(0, 200);
	mock_oldest_xid = FullTransactionIdFromEpochAndXid(0, 190);
	mock_bridge_fence = FullTransactionIdFromEpochAndXid(0, 150);
	setup_mock_fsm(200, 16, mock_bridge_fence);
	sift_fsm_ctx_horizon(&c);
	SIFT_CHECK(FullTransactionIdEquals(c.horizon, mock_oldest_xid));
	SIFT_CHECK(!c.vacuum_reading);
	for (TransactionId xid = 149; xid <= 151; xid++)
	{
		SiftFsmExtent extent = {.start = 200,.nblocks = 16,.safexid = FullTransactionIdFromEpochAndXid(0, xid)};

		SIFT_CHECK(matured(&c, &extent, InvalidFullTransactionId) == (xid < 150));
		extent.start = 216;
		SIFT_CHECK(matured(&c, &extent, InvalidFullTransactionId));
	}

	mock_bridge_fence = InvalidFullTransactionId;
}
static void test_quarantine_backpressure(void)
{
	mock_other_vac_read = false;
	mock_self_vac_share = false;
	mock_lock_count = 0;
	mock_next_xid = FullTransactionIdFromEpochAndXid(0, 200);
	mock_oldest_xid = FullTransactionIdFromEpochAndXid(0, 100);
	setup_mock_fsm(500, 0, InvalidFullTransactionId);
	FSMSTRUCT(mock_pages[1].data)->blocks = 256;
	sift_fsm_root_seal(mock_pages[1].data);
	SIFT_CHECK(!sift_fsm_quarantine_backpressure(&mock_rel));
	setup_mock_fsm(60, 31, FullTransactionIdFromEpochAndXid(0, 150));
	SIFT_CHECK(!sift_fsm_quarantine_backpressure(&mock_rel));
	setup_mock_fsm(142, 32, FullTransactionIdFromEpochAndXid(0, 150));
	SIFT_CHECK(!sift_fsm_quarantine_backpressure(&mock_rel));

	/* Idle primary waiting only on NextXID (oldest == next_xid, safexid == next_xid) is NOT pinned -> false */
	mock_next_xid = FullTransactionIdFromEpochAndXid(0, 200);
	mock_oldest_xid = FullTransactionIdFromEpochAndXid(0, 200);
	setup_mock_fsm(138, 32, FullTransactionIdFromEpochAndXid(0, 200));
	SIFT_CHECK(!sift_fsm_quarantine_backpressure(&mock_rel));

	mock_oldest_xid = FullTransactionIdFromEpochAndXid(0, 100);
	setup_mock_fsm(232, 32, FullTransactionIdFromEpochAndXid(0, 150));
	FSMSTRUCT(mock_pages[1].data)->blocks = 100;
	sift_fsm_root_seal(mock_pages[1].data);
	SIFT_CHECK(sift_fsm_quarantine_backpressure(&mock_rel));

	/* Horizon advances past 150 -> backpressure clears and quarantine is reclaimed! */
	mock_oldest_xid = FullTransactionIdFromEpochAndXid(0, 180);
	SIFT_CHECK(!sift_fsm_quarantine_backpressure(&mock_rel));
	SIFT_CHECK(FSMM(mock_pages[1].data)->quarantine_blocks == 0);
}

static void test_rotate_past_unmatured_head(void)
{
	Page p0 = mock_pages[0].data;
	Page p1 = mock_pages[1].data;
	Page pq2 = mock_pages[2].data;
	Page pq3 = mock_pages[3].data;
	SiftColMetaPageData *m0;
	SiftFsmMetaPageData *m1;

	mock_other_vac_read = false;
	mock_self_vac_share = false;
	mock_lock_count = 0;
	mock_next_xid = FullTransactionIdFromEpochAndXid(0, 200);
	mock_oldest_xid = FullTransactionIdFromEpochAndXid(0, 140);

	memset(mock_pages, 0, sizeof(mock_pages));
	sift_page_init_part(p0, SIFT_PT_META, 0, 0);
	m0 = SIFT_COL_META(p0);
	m0->common.struct_size = sizeof(SiftColMetaPageData);
	m0->high_water = 200;
	sift_meta_seal(p0, m0->common.struct_size);

	sift_fsm_build_root(p1, 2);
	m1 = FSMM(p1);

	/* Head page pq2 has 10 unmatured extents (xid=160); tail page pq3 has 33 matured extents (xid=100) so fits_repack is false */
	sift_fsm_init_list_page(pq2, SIFT_FSM_CLASS_QUEUE, SIFT_FSM_PAGE_DEFERRED, 3);
	for (int i = 0; i < 10; i++)
		FSMP(pq2)->ext[i] = (SiftFsmExtent) {.start = (BlockNumber) (50 + i), .nblocks = 1, .safexid = FullTransactionIdFromEpochAndXid(0, 160)};
	FSMP(pq2)->nentries = 10;
	sift_fsm_list_seal(pq2);

	sift_fsm_init_list_page(pq3, SIFT_FSM_CLASS_QUEUE, SIFT_FSM_PAGE_DEFERRED, InvalidBlockNumber);
	for (int i = 0; i < 33; i++)
		FSMP(pq3)->ext[i] = (SiftFsmExtent) {.start = (BlockNumber) (80 + i), .nblocks = 1, .safexid = FullTransactionIdFromEpochAndXid(0, 100)};
	FSMP(pq3)->nentries = 33;
	sift_fsm_list_seal(pq3);

	m1->quarantine_head = 2;
	m1->quarantine_tail = 3;
	m1->quarantine_extents = 43;
	m1->quarantine_blocks = 43;
	SLABS(p1)->slab[0].free[0] &= ~((UINT64CONST(1) << 1) | (UINT64CONST(1) << 2));
	m1->meta_free_count -= 2;
	sift_fsm_root_seal(p1);

	/* Reclaim batch must rotate past unmatured page 2 and drain matured entries on page 3 */
	{
		FsmCtx		c = sift_fsm_ctx_open(&mock_rel);

		sift_fsm_reclaim_batch(&c);
		sift_fsm_ctx_close(&c);
	}
	SIFT_CHECK(FSMM(p1)->quarantine_blocks == 10);
	SIFT_CHECK(sift_fsm_reclaim(&mock_rel) == 0);
	SIFT_CHECK(FSMM(p1)->quarantine_blocks == 10);

	/* Even with SLABS(p1)->chain != 0, sift_fsm_coalesce_lists must proceed when list_extents fits */
	{
		Page		pc = mock_pages[10].data;
		SiftFsmChainPageData *cp = CHAINP(pc);
		FsmCtx		c;

		sift_page_init_part(pc, SIFT_PT_FSM_SLABS, 0, 0);
		cp->magic = SIFT_FSM_CHAIN_MAGIC;
		cp->slabs.nslabs = 1;
		cp->slabs.slab[0] = (SiftFsmSlab) {.start = 10, .nblocks = 8, .free = {UINT64CONST(0xFE)}};
		sift_fsm_slab_page_seal(pc);
		SLABS(p1)->chain = 10;
		FSMM(p1)->meta_free_count += 7;
		sift_fsm_root_seal(p1);

		c = sift_fsm_ctx_open(&mock_rel);
		SIFT_CHECK(sift_fsm_coalesce_lists(&c, 0));
		sift_fsm_ctx_close(&c);
	}
}

static void
test_vacuum_read_subxact_and_aborts(void)
{
	FullTransactionId fence = InvalidFullTransactionId;

	mock_other_vac_read = false;
	mock_share_locks_reset();
	mock_subxid = 1;
	mock_next_xid = FullTransactionIdFromEpochAndXid(0, 300);
	mock_oldest_xid = FullTransactionIdFromEpochAndXid(0, 220);

	/* 40 aborted transactions across distinct relations must not exhaust vacuum_holds[32] */
	for (Oid r = 1001; r <= 1040; r++)
	{
		RelationData rel = mock_rel;

		rel.rd_id = r;
		rel.rd_lockInfo.lockRelId.relId = r;
		sift_horizon_vacuum_read_begin(&rel);
		SIFT_CHECK(!sift_horizon_vacuum_reading_other(&rel, &fence));
		SIFT_CHECK(FullTransactionIdEquals(fence, FullTransactionIdFromEpochAndXid(0, 220)));
		SIFT_CHECK(mock_xact_cb != NULL);
		mock_xact_cb(XACT_EVENT_ABORT, mock_xact_arg);
		mock_share_locks_reset();
	}

	/* Nested begin -> pin -> end must clear pin_depth while keeping outer fence */
	sift_horizon_vacuum_read_begin(&mock_rel);
	SIFT_CHECK(!sift_horizon_vacuum_reading_other(&mock_rel, &fence));
	SIFT_CHECK(FullTransactionIdEquals(fence, FullTransactionIdFromEpochAndXid(0, 220)));
	sift_horizon_vacuum_read_pin(&mock_rel);
	SIFT_CHECK(sift_horizon_vacuum_reading_other(&mock_rel, &fence));
	sift_horizon_vacuum_read_end(&mock_rel);
	SIFT_CHECK(!sift_horizon_vacuum_reading_other(&mock_rel, &fence));
	SIFT_CHECK(FullTransactionIdEquals(fence, FullTransactionIdFromEpochAndXid(0, 220)));

	/* Subxact abort inside outer hold unwinds only subxact's pin frame */
	mock_subxid = 2;
	sift_horizon_vacuum_read_pin(&mock_rel);
	SIFT_CHECK(sift_horizon_vacuum_reading_other(&mock_rel, &fence));
	SIFT_CHECK(mock_subxact_cb != NULL);
	mock_subxact_cb(SUBXACT_EVENT_ABORT_SUB, 2, 1, mock_subxact_arg);
	UnlockPage(&mock_rel, SIFT_F2_VACUUM_READ_LOCK_BLKNO, ShareLock);
	mock_subxid = 1;
	SIFT_CHECK(!sift_horizon_vacuum_reading_other(&mock_rel, &fence));
	SIFT_CHECK(FullTransactionIdEquals(fence, FullTransactionIdFromEpochAndXid(0, 220)));

	sift_horizon_vacuum_read_end(&mock_rel);
	SIFT_CHECK(!sift_horizon_vacuum_reading(&mock_rel));
}

static void
test_two_page_pinned_rotation_stops_on_wraparound(void)
{
	Page		p0 = mock_pages[0].data;
	Page		p1 = mock_pages[1].data;
	Page		pq2 = mock_pages[2].data;
	Page		pq3 = mock_pages[3].data;
	SiftColMetaPageData *m0;
	SiftFsmMetaPageData *m1;

	mock_other_vac_read = false;
	mock_share_locks_reset();
	mock_next_xid = FullTransactionIdFromEpochAndXid(0, 200);
	mock_oldest_xid = FullTransactionIdFromEpochAndXid(0, 140);

	memset(mock_pages, 0, sizeof(mock_pages));
	sift_page_init_part(p0, SIFT_PT_META, 0, 0);
	m0 = SIFT_COL_META(p0);
	m0->common.struct_size = sizeof(SiftColMetaPageData);
	m0->high_water = 200;
	sift_meta_seal(p0, m0->common.struct_size);

	sift_fsm_build_root(p1, 2);
	m1 = FSMM(p1);

	/* Both pq2 and pq3 hold unmatured extents (xid=160); 2-page queue must stop at wraparound (2 rotations, not 17) */
	sift_fsm_init_list_page(pq2, SIFT_FSM_CLASS_QUEUE, SIFT_FSM_PAGE_DEFERRED, 3);
	for (int i = 0; i < 20; i++)
		FSMP(pq2)->ext[i] = (SiftFsmExtent) {.start = (BlockNumber) (50 + i), .nblocks = 1, .safexid = FullTransactionIdFromEpochAndXid(0, 160)};
	FSMP(pq2)->nentries = 20;
	sift_fsm_list_seal(pq2);

	sift_fsm_init_list_page(pq3, SIFT_FSM_CLASS_QUEUE, SIFT_FSM_PAGE_DEFERRED, InvalidBlockNumber);
	for (int i = 0; i < 20; i++)
		FSMP(pq3)->ext[i] = (SiftFsmExtent) {.start = (BlockNumber) (80 + i), .nblocks = 1, .safexid = FullTransactionIdFromEpochAndXid(0, 160)};
	FSMP(pq3)->nentries = 20;
	sift_fsm_list_seal(pq3);

	m1->quarantine_head = 2;
	m1->quarantine_tail = 3;
	m1->quarantine_extents = 40;
	m1->quarantine_blocks = 40;
	SLABS(p1)->slab[0].free[0] &= ~((UINT64CONST(1) << 1) | (UINT64CONST(1) << 2));
	m1->meta_free_count -= 2;
	sift_fsm_root_seal(p1);

	mock_xlog_finishes = 0;
	{
		FsmCtx		c = sift_fsm_ctx_open(&mock_rel);

		sift_fsm_reclaim_batch(&c);
		sift_fsm_ctx_close(&c);
	}
	SIFT_CHECK(mock_xlog_finishes == 2);
	SIFT_CHECK(FSMM(p1)->quarantine_head == 2);
	SIFT_CHECK(FSMM(p1)->quarantine_tail == 3);
}

static void
release_should_fail(void *arg)
{
	const SiftExtent ext = {.start = 20,.nblocks = 2};

	(void) arg;
	sift_fsm_release(&mock_rel, &ext, 1, InvalidFullTransactionId);
}

static void
test_sift_fsm_release_error_unwinds_block0(void)
{
	setup_mock_fsm(200, 0, InvalidFullTransactionId);
	pgshim_error_hook = pgtry_throw;
	mock_buf0_releases = 0;
	mock_xlog_start_fail = true;
	mock_track_holdoff = true;
	InterruptHoldoffCount = 0;
	SIFT_CHECK(!pgshim_try(release_should_fail, NULL));
	SIFT_CHECKF(mock_buf0_releases == 1, "block 0 released on sift_fsm_release error (%d)", mock_buf0_releases);
	SIFT_CHECKF(InterruptHoldoffCount == 0, "interrupt holdoff restored after catch (%u)", InterruptHoldoffCount);
	mock_track_holdoff = false;
	mock_xlog_start_fail = false;
	pgshim_error_hook = NULL;
	pgshim_reset();
}

static void
test_uncommitted_guard_release_and_disarm(void)
{
	SiftUncommittedGuard g;
	SiftExtent			many[10];
	BlockNumber			blks[3] = {40, InvalidBlockNumber, 42};
	uint64				expected = 0;
	const SiftFsmMetaPageData *m1 = FSMM(mock_pages[1].data);

	setup_mock_fsm(200, 0, InvalidFullTransactionId);
	pgshim_error_hook = pgtry_throw;
	mock_track_holdoff = true;
	InterruptHoldoffCount = 0;

	/* 1. Disarm suppresses later abort_quiet across >8 inline extents & >4 inline parts */
	sift_uncommitted_guard_init(&g, &mock_rel);
	for (int i = 0; i < 10; i++)
		many[i] = (SiftExtent) {.start = (BlockNumber) (10 + i * 2),.nblocks = 1};
	sift_uncommitted_guard_track_extents(&g, many, 10);
	sift_uncommitted_guard_track_blocks(&g, blks, 3);
	for (int i = 0; i < 5; i++)
	{
		SiftPartDesc d = {.header_blk = (BlockNumber) (60 + i * 4),.part_gen = (uint64) (i + 1)};

		sift_uncommitted_guard_track_part(&g, &d, 1);
	}
	sift_uncommitted_guard_finish(&g, true);
	sift_uncommitted_guard_abort_quiet(&g);
	SIFT_CHECK(m1->quarantine_blocks == 0);
	SIFT_CHECK(InterruptHoldoffCount == 0);

	/* 2. Uncommitted abort_quiet releases extents, non-invalid blocks, and local parts (skipping SIFT_PART_EXT_REMOTE) */
	sift_uncommitted_guard_init(&g, &mock_rel);
	for (int i = 0; i < 9; i++)
	{
		many[i] = (SiftExtent) {.start = (BlockNumber) (100 + i * 3),.nblocks = 2};
		expected += 2;
	}
	sift_uncommitted_guard_track_extents(&g, many, 9);
	sift_uncommitted_guard_track_blocks(&g, blks, 3);
	expected += 2;				/* blocks 40 and 42; InvalidBlockNumber skipped */
	{
		SiftPartDesc local_p = {.header_blk = 150,.part_gen = 11};
		SiftPartDesc remote_p = {.header_blk = 160,.part_gen = 12,.ext_flags = SIFT_PART_EXT_REMOTE};

		sift_uncommitted_guard_track_part(&g, &local_p, 1);
		sift_uncommitted_guard_track_part(&g, &remote_p, 1);
		expected += 2;			/* remote part skipped */
	}
	sift_uncommitted_guard_finish(&g, false);
	SIFT_CHECKF(m1->quarantine_blocks == expected, "released %llu blocks into quarantine (expected %llu)",
				(unsigned long long) m1->quarantine_blocks, (unsigned long long) expected);
	SIFT_CHECK(InterruptHoldoffCount == 0);

	/* 3. Release errors inside _quiet paths swallow cleanly and call sift_fsm_note_orphans */
	mock_orphan_notes = 0;
	mock_xlog_start_fail = true;
	mock_part_open_fail = true;
	sift_uncommitted_guard_init(&g, &mock_rel);
	sift_uncommitted_guard_track_extents(&g, many, 1);
	sift_uncommitted_guard_track_part(&g, &(SiftPartDesc) {.header_blk = 170,.part_gen = 13}, 1);
	sift_uncommitted_guard_finish(&g, false);
	SIFT_CHECKF(mock_orphan_notes == 2, "noted orphans for both failing releases (%d)", mock_orphan_notes);
	SIFT_CHECK(InterruptHoldoffCount == 0);

	mock_track_holdoff = false;
	mock_xlog_start_fail = false;
	mock_part_open_fail = false;
	pgshim_error_hook = NULL;
	pgshim_reset();
}

static void
test_sift_fsm_release_quiet_corrupt_tail_no_deadlock(void)
{
	const SiftExtent ext1 = {.start = 20,.nblocks = 2};
	const SiftExtent ext2 = {.start = 30,.nblocks = 3};
	uint32		saved_magic;

	setup_mock_fsm(200, 0, InvalidFullTransactionId);
	memset(mock_buf_locks, 0, sizeof(mock_buf_locks));
	pgshim_error_hook = pgtry_throw;
	mock_track_holdoff = true;
	mock_check_deadlock = true;
	mock_orphan_notes = 0;
	InterruptHoldoffCount = 0;

	/* 1. Corrupt quarantine tail throws inside sift_fsm_release_room -> queue_tail_with_room */
	FSMM(mock_pages[1].data)->quarantine_tail = 5;
	sift_fsm_root_seal(mock_pages[1].data);
	memset(mock_pages[5].data, 0, BLCKSZ);
	sift_fsm_release_quiet(&mock_rel, &ext1, 1, InvalidFullTransactionId);
	SIFT_CHECKF(mock_buf_locks[0] == 0 && mock_buf_locks[SIFT_FSM_BLKNO] == 0 && mock_buf_locks[5] == 0,
				"locks leaked after release_room throw: b0=%d b1=%d b5=%d", mock_buf_locks[0], mock_buf_locks[1], mock_buf_locks[5]);
	SIFT_CHECK(InterruptHoldoffCount == 0 && mock_orphan_notes == 1);

	/* 2. Corrupt Block 1 throws inside sift_fsm_lock_root -> sift_fsm_check_root */
	saved_magic = FSMM(mock_pages[1].data)->magic;
	FSMM(mock_pages[1].data)->quarantine_tail = InvalidBlockNumber;
	FSMM(mock_pages[1].data)->magic = 0;
	sift_fsm_release_quiet(&mock_rel, &ext1, 1, InvalidFullTransactionId);
	SIFT_CHECKF(mock_buf_locks[0] == 0 && mock_buf_locks[SIFT_FSM_BLKNO] == 0,
				"locks leaked after corrupt root throw: b0=%d b1=%d", mock_buf_locks[0], mock_buf_locks[1]);
	SIFT_CHECK(InterruptHoldoffCount == 0 && mock_orphan_notes == 2);

	/* 3. Subsequent quiet release acquires Block 1 cleanly without self-deadlock */
	FSMM(mock_pages[1].data)->magic = saved_magic;
	sift_fsm_root_seal(mock_pages[1].data);
	sift_fsm_release_quiet(&mock_rel, &ext2, 1, InvalidFullTransactionId);
	SIFT_CHECK(mock_buf_locks[0] == 0 && mock_buf_locks[SIFT_FSM_BLKNO] == 0);
	SIFT_CHECK(InterruptHoldoffCount == 0 && FSMM(mock_pages[1].data)->quarantine_blocks == 3);

	mock_check_deadlock = false;
	mock_track_holdoff = false;
	pgshim_error_hook = NULL;
	pgshim_reset();
}

static void alloc_fail_cb(void *a pg_attribute_unused()) { (void) sift_fsm_alloc(&mock_rel, 1); }
static void alloc_stream_fail_cb(void *a pg_attribute_unused()) { SiftExtent out[4]; (void) sift_fsm_alloc_stream(&mock_rel, 4, out, 4); }
static void alloc_below_fail_cb(void *a pg_attribute_unused()) { SiftExtent out[2]; (void) sift_fsm_alloc_below(&mock_rel, 1, 200, true, out, 2); }
static void free_meta_batch_fail_cb(void *a pg_attribute_unused()) { const BlockNumber b[1] = {3}; sift_fsm_free_meta_batch(&mock_rel, b, 1); }
static void reclaim_fail_cb(void *a pg_attribute_unused()) { (void) sift_fsm_reclaim(&mock_rel); }

static void
check_all_buf_locks_zero(const char *ctx)
{
	for (int i = 0; i < MOCK_NBLOCKS; i++)
		SIFT_CHECKF(mock_buf_locks[i] == 0, "%s: leaked lock on block %d (%d)", ctx, i, mock_buf_locks[i]);
	SIFT_CHECKF(InterruptHoldoffCount == 0, "%s: interrupt holdoff leaked (%u)", ctx, InterruptHoldoffCount);
}

static void
test_fsm_alloc_and_batch_error_unwinds_block0(void)
{
	static const struct { const char *name; void (*fn)(void *); BlockNumber hw; uint64 qblocks; bool start_fail, finish_fail, corrupt_root, guard; } cases[] = {
		{"alloc xlog_start", alloc_fail_cb, 200, 0, true, false, false, true},
		{"alloc high_water_check", alloc_fail_cb, SIFT_F2_LOCK_FLOOR - 1, 0, false, false, false, false},
		{"alloc_stream xlog_start", alloc_stream_fail_cb, 200, 0, true, false, false, false},
		{"free_meta_batch xlog_start", free_meta_batch_fail_cb, 200, 0, true, false, false, false},
		{"alloc_below corrupt_root", alloc_below_fail_cb, 200, 0, false, false, true, false},
		{"repack_lists newlog_finish", reclaim_fail_cb, 200, 16, false, true, false, false},
	};
	const SiftExtent ext_guard = {.start = 10,.nblocks = 2};
	const SiftExtent ext_rel = {.start = 20,.nblocks = 2};

	memset(mock_buf_locks, 0, sizeof(mock_buf_locks));
	pgshim_error_hook = pgtry_throw;
	mock_track_holdoff = true;
	mock_check_deadlock = true;
	InterruptHoldoffCount = 0;
	mock_next_xid = FullTransactionIdFromEpochAndXid(0, 200);
	mock_oldest_xid = FullTransactionIdFromEpochAndXid(0, 150);

	for (int i = 0; i < lengthof(cases); i++)
	{
		SiftUncommittedGuard g;

		setup_mock_fsm(cases[i].hw, cases[i].qblocks, FullTransactionIdFromEpochAndXid(0, 100));
		if (cases[i].corrupt_root)
			FSMM(mock_pages[1].data)->magic = 0;
		if (cases[i].guard)
		{
			sift_uncommitted_guard_init(&g, &mock_rel);
			sift_uncommitted_guard_track_extents(&g, &ext_guard, 1);
		}
		mock_xlog_start_fail = cases[i].start_fail;
		mock_xlog_finish_fail = cases[i].finish_fail;
		SIFT_CHECK(!pgshim_try(cases[i].fn, NULL));
		check_all_buf_locks_zero(cases[i].name);
		mock_xlog_start_fail = false;
		mock_xlog_finish_fail = false;
		if (cases[i].guard)
			sift_uncommitted_guard_finish(&g, false);
		else if (!cases[i].corrupt_root && cases[i].hw == 200)
			sift_fsm_release_quiet(&mock_rel, &ext_rel, 1, InvalidFullTransactionId);
		check_all_buf_locks_zero(cases[i].name);
	}

	mock_check_deadlock = false;
	mock_track_holdoff = false;
	pgshim_error_hook = NULL;
	pgshim_reset();
}

static void
test_fragmented_stream(void)
{
	SiftExtent ext[40];
	Page root = mock_pages[SIFT_FSM_BLKNO].data;
	setup_mock_fsm(250, 0, InvalidFullTransactionId);
	sift_fsm_slab_add(root, 10, 16);
	sift_fsm_root_seal(root);
	FsmCtx c = sift_fsm_ctx_open(&mock_rel);
	for (int i = 0; i < 32; i++)
		sift_fsm_push_free_run(&c, 70 + 5 * i, 4);
	sift_fsm_ctx_close(&c);
	SIFT_CHECK(sift_fsm_alloc_stream(&mock_rel, 128, ext, lengthof(ext)) == 32);
	for (int i = 0; i < 32; i++)
		SIFT_CHECK(ext[i].start == 70 + 5 * i && ext[i].nblocks == 4);
	c = sift_fsm_ctx_open(&mock_rel); sift_fsm_push_free_run(&c, 48, 8); sift_fsm_ctx_close(&c);
	SIFT_CHECK(sift_fsm_alloc_below(&mock_rel, 3, 51, true, ext, 1) == 1 && ext[0].start == 48 && ext[0].nblocks == 3);
	SIFT_CHECK(sift_fsm_alloc_below(&mock_rel, 5, 56, false, ext, 2) == 2 && SIFT_COL_META(mock_pages[0].data)->high_water == 250);
}

#include "fsm_reuse_cases.h"

int
main(void)
{
	test_vacuum_read_fence();
	test_bridge_fence();
	test_vacuum_read_subxact_and_aborts();
	test_quarantine_backpressure();
	test_pinned_quarantine_reads();
	test_alloc_shrink_blocked();
	test_shrink_flag_clears_after_idle_pass();
	test_rotate_past_unmatured_head();
	test_two_page_pinned_rotation_stops_on_wraparound();
	test_sift_fsm_release_error_unwinds_block0();
	test_uncommitted_guard_release_and_disarm();
	test_sift_fsm_release_quiet_corrupt_tail_no_deadlock();
	test_fsm_alloc_and_batch_error_unwinds_block0();
	test_fragmented_stream();
	test_retired_pool_batches();
	test_struct_replay_batches();
	test_recycle_slab_reserve();
	test_orphan_hints_isolated();
	test_exclusive_reclaim_honors_standby_horizon();
	return sift_check_summary();
}
