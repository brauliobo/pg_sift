/*
 * col/col_meta.c - open, read and build the metapage of a sift_col index or sift_table of format major 2 (col/col_meta.h).
 */
#include "core/host.h"
#include "core/f2/manifest/owners.h"

#include "access/genam.h"
#include "access/table.h"
#include "access/xact.h"
#include "access/xloginsert.h"
#include "catalog/pg_index.h"
#include "mb/pg_wchar.h"
#include "miscadmin.h"
#include "storage/bulk_write.h"
#include "storage/lmgr.h"
#include "storage/procarray.h"
#include "utils/memutils.h"
#include "utils/snapmgr.h"
#include "utils/syscache.h"
#include "utils/timestamp.h"

#include "col/f2/derived/derived.h"
#include "col/f2/f2.h"
#include "col/f2/journal.h"
#include "col/f2/meta.h"
#include "col/f2/vacuum/run.h"
#include "core/cachebudget.h"
#include "core/extlock.h"
#include "core/f2/fsm/fsm.h"
#include "core/f2/gate.h"
#include "core/f2/manifest/manifest.h"
#include "core/maint/sched.h"
#include "core/meta_peek.h"
#include "core/page_io.h"
#include "core/sift.h"

#ifdef SIFT_TESTING
bool sift_test_legacy_part_tail = false;
#endif

#define INLINE_HDR(p)	((const SiftMetaInlineHeader *) (SiftPageGetData(p) + SIFT_COL_META(p)->inline_off))

static void
check_inline(Relation rel, Page page, const SiftColMetaPageData *m)
{
	const SiftMetaInlineHeader *h = INLINE_HDR(page);
	const Size	base_end = (Size) m->inline_off + m->inline_len;
	const bool	allow_tail = (m->common.compat_flags & SIFT_F24_PLANNER_COST_SYNOPSIS) != 0;

	if (!(m->common.ro_compat_flags & SIFT_ROCOMPAT_META_INLINE) || m->inline_off != sift_col_meta_size(m) ||
		(allow_tail ? m->common.struct_size < base_end : m->common.struct_size != base_end) ||
		m->inline_len < sizeof(SiftMetaInlineHeader) || h->magic != SIFT_META_INLINE_MAGIC || h->version != SIFT_META_INLINE_VERSION || h->parts_off != sizeof(SiftMetaInlineHeader) ||
		h->n_inline_parts > SIFT_META_INLINE_MAX_PARTS || m->inline_len != sizeof(SiftMetaInlineHeader) + h->n_inline_parts * sizeof(SiftPartitionEntry) || h->n_inline_parts != m->npartitions)
		SIFT_CORRUPT(rel, "The inline summary of the metapage is damaged (%u bytes at %u, %u partitions of %u).", m->inline_len, m->inline_off, h->n_inline_parts, m->npartitions);
}

SiftShmIndexMeta
sift_col_meta_shm(const Relation rel, const SiftColMetaPageData *m)
{
	return (SiftShmIndexMeta) {
		.locator = rel->rd_locator, .manifest_version = m->manifest_version, .scope_dir_gen = m->scope_dir_gen, .partdir_root_blk = m->partdir_root_blk,
		.scope_dir_blk = m->scope_dir_blk, .partdir_level = m->partdir_level, .nscopes = m->nscopes, .npartitions = m->npartitions, .total_rows = m->total_rows,
		.total_dead = m->total_dead, .total_bytes = m->total_bytes, .oldest_active_xid = XidFromFullTransactionId(m->oldest_active_xid), .meta_flags = m->state_flags,
		.compat_flags = m->common.compat_flags, .ro_compat_flags = m->common.ro_compat_flags,
		.l0_count_plus_one = (m->state_flags & SIFT_META_FLAG_L0_COUNT) ? m->total_l0 + 1 : (m->manifest_version == 1 ? 1 : 0),
		.vm_all_visible_vblocks = m->vm_all_visible_vblocks, .vm_all_frozen_vblocks = m->vm_all_frozen_vblocks, .vm_total_vblocks = m->vm_total_vblocks,
		.state_flags = rel->rd_rel->relpersistence == RELPERSISTENCE_TEMP ? SIFT_SHM_SLOT_PRIVATE : 0
	};
}

static const SiftColMetaPageData *
sift_col_meta_validate(Relation rel, Page page, bool for_write)
{
	const SiftColMetaPageData *m;
	SiftAmKind  am = sift_derived_kind(rel->rd_rel->relam);

	if (!sift_am_is_derived(am))
		am = rel->rd_rel->relkind == RELKIND_INDEX ? SIFT_AM_COL : SIFT_AM_TABLE;
	(void) sift_store_open_meta(rel, page, am, sizeof(SiftColMetaPageData), for_write);
	m = SIFT_COL_META(page);
	if (m->common.compat_flags & SIFT_COMPAT_PACK_OWNERS)
	{
		const SiftOwnerRoot *root = SIFT_OWNER_ROOT(m);

		if (BLCKSZ != 8192 || m->common.struct_size != sift_col_meta_size(m) + m->inline_len ||
			root->layout != SIFT_OWNER_LAYOUT || root->height != SIFT_OWNER_HEIGHT || root->reserved ||
			(root->blk == InvalidBlockNumber ? root->gen != 0 : root->gen == 0 || root->blk < SIFT_FIRST_SLAB_BLKNO || root->blk >= m->high_water))
			SIFT_CORRUPT(rel, "The packed ownership root is invalid.");
	}
	if (m->inline_len == 0 && m->inline_off != 0)
		SIFT_CORRUPT(rel, "The absent inline summary has a nonzero offset.");
	if (m->inline_len != 0)
	{
		if (m->inline_off != sift_col_meta_size(m) || m->inline_len < sizeof(SiftMetaInlineHeader))
			SIFT_CORRUPT(rel, "The inline summary offset or length is invalid.");
		check_inline(rel, page, m);
	}
	if (m->partdir_level > SIFT_PARTDIR_MAX_LEVEL || m->fsm_meta_blk != SIFT_FSM_BLKNO || m->high_water < SIFT_FIRST_SLAB_BLKNO ||
		m->meta_slab_end > m->high_water || m->partdir_root_blk == InvalidBlockNumber || m->partdir_root_blk >= m->high_water)
		SIFT_CORRUPT(rel, "The metapage anchors are out of range (partition directory %u at level %u, allocator %u, high water %u).",
					 m->partdir_root_blk, m->partdir_level, m->fsm_meta_blk, m->high_water);
	if (sift_am_is_derived(am))
	{
		if ((m->common.compat_flags & SIFT_F21_DERIVED_INDEX) == 0 ||
			(m->derived_link_blk == InvalidBlockNumber ? m->nderived_links != 0 || m->derived_link_gen != 0 :
			 m->derived_link_blk >= m->high_water || m->derived_link_gen == 0))
			SIFT_CORRUPT(rel, "The derived link ledger anchor is invalid.");
	}
	else if (m->derived_link_blk != InvalidBlockNumber || m->nderived_links != 0 || m->derived_link_gen != 0)
		SIFT_CORRUPT(rel, "The derived link ledger anchor is set on a non-derived relation (%u links, ledger %u).", m->nderived_links, m->derived_link_blk);
	if (m->jrnl_blk != InvalidBlockNumber && m->jrnl_blk >= m->high_water)
		SIFT_CORRUPT(rel, "The key journal anchor is out of range (block %u, high water %u).", m->jrnl_blk, m->high_water);
	return m;
}

#define META_PLAN_CACHE_SLOTS 16

typedef struct MetaPlanSlot
{
	uint64		gen;
	RelFileLocator locator;
	bool		has_peek;
	SiftMetaPeek peek;
	bool		has_meta;
	SiftColMetaPageData meta;
	bool		has_tail;
	Size		tail_len;
	char		tail[SIFT_PAGE_PAYLOAD];
} MetaPlanSlot;

static MetaPlanSlot meta_plan_slots[META_PLAN_CACHE_SLOTS];
static int	meta_plan_depth;
static uint64 meta_plan_gen = 1;

static inline MetaPlanSlot *
meta_plan_bucket(const RelFileLocator *locator)
{
	uint32		h = (uint32) locator->relNumber ^ ((uint32) locator->dbOid * 2654435761u);

	return &meta_plan_slots[h & (META_PLAN_CACHE_SLOTS - 1)];
}

static inline MetaPlanSlot *
meta_plan_find(const RelFileLocator *locator)
{
	MetaPlanSlot *slot = meta_plan_bucket(locator);

	if (slot->gen == meta_plan_gen && RelFileLocatorEquals(slot->locator, *locator))
		return slot;
	return NULL;
}

static inline MetaPlanSlot *
meta_plan_slot(const RelFileLocator *locator)
{
	MetaPlanSlot *slot = meta_plan_bucket(locator);

	if (slot->gen != meta_plan_gen || !RelFileLocatorEquals(slot->locator, *locator))
		*slot = (MetaPlanSlot) {.gen = meta_plan_gen,.locator = *locator};
	return slot;
}

static void
meta_plan_put(const RelFileLocator *locator, const SiftColMetaPageData *m)
{
	MetaPlanSlot *slot = meta_plan_slot(locator);

	slot->has_meta = true;
	slot->meta = *m;
	slot->has_tail = false;
	slot->tail_len = 0;
	slot->has_peek = true;
	slot->peek = (SiftMetaPeek) {
		.status = SIFT_FMT_KNOWN,
		.major = m->common.format_major,
		.minor = m->common.format_minor,
		.flags = (m->state_flags & SIFT_F2_META_PREFIX_QUARANTINED) ? SIFT_META_QUARANTINED : 0,
	};
}

void
sift_meta_plan_cache_begin(void)
{
	meta_plan_depth++;
}

void
sift_meta_plan_cache_end(void)
{
	if (--meta_plan_depth <= 0)
	{
		meta_plan_depth = 0;
		meta_plan_gen++;
	}
}

void
sift_col_meta_plan_cache_invalidate(const RelFileLocator *locator)
{
	if (meta_plan_depth <= 0)
		return;
	if (locator == NULL)
	{
		meta_plan_gen++;
		return;
	}
	{
		MetaPlanSlot *slot = meta_plan_find(locator);

		if (slot != NULL)
			slot->gen = 0;
	}
}

bool
sift_col_meta_plan_cache_peek(const RelFileLocator *locator, SiftMetaPeek *out)
{
	MetaPlanSlot *slot;

	if (meta_plan_depth <= 0)
		return false;
	slot = meta_plan_find(locator);
	if (slot == NULL || !slot->has_peek)
		return false;
	*out = slot->peek;
	return true;
}

void
sift_col_meta_plan_cache_put_peek(const RelFileLocator *locator, SiftMetaPeek peek)
{
	MetaPlanSlot *slot;

	if (meta_plan_depth <= 0)
		return;
	slot = meta_plan_slot(locator);
	slot->has_peek = true;
	slot->peek = peek;
}

static inline Buffer
lock_meta(Relation rel, int lockmode, bool recheck pg_attribute_unused())
{
	Buffer		buf;

	Assert(!sift_extension_any_held());
	if (lockmode == BUFFER_LOCK_EXCLUSIVE)
		sift_col_meta_plan_cache_invalidate(&rel->rd_locator);
	sift_standby_recycled_attach();
	buf = sift_blk_pin(rel, SIFT_METAPAGE_BLKNO);
#ifdef SIFT_TESTING
	if (recheck)
		SIFT_F2_GATE(SIFT_F2_GATE_LOCATE_META);
#endif
	Assert(!sift_blk_locked_by_me(buf));
	{
		uint32		holdoff = InterruptHoldoffCount;

		LockBuffer(buf, lockmode);
		PG_TRY();
		{
			sift_col_meta_validate(rel, BufferGetPage(buf), lockmode == BUFFER_LOCK_EXCLUSIVE);
		}
		PG_CATCH();
		{
			sift_xlog_catch_release(&(SiftXlog) {0}, holdoff, buf);
			PG_RE_THROW();
		}
		PG_END_TRY();
	}
	return buf;
}

Buffer
sift_col_meta_lock(Relation rel, int lockmode)
{
	return lock_meta(rel, lockmode, false);
}

uint64
sift_col_meta_recheck_version(Relation rel)
{
	Buffer		buf = lock_meta(rel, BUFFER_LOCK_SHARE, true);
	uint64		version = SIFT_COL_META(BufferGetPage(buf))->manifest_version;

	UnlockReleaseBuffer(buf);
	return version;
}

SiftColMetaPageData
sift_col_meta_read(Relation rel)
{
	SiftStructRead read;
	SiftColMetaPageData copy;

	/* Never serve pre-epoch cached metadata inside an active SiftStructRead: structural pages from an earlier manifest may already be recycled. */
	if (meta_plan_depth > 0 && !sift_struct_read_active())
	{
		const MetaPlanSlot *slot = meta_plan_find(&rel->rd_locator);

		if (slot != NULL && slot->has_meta)
			return slot->meta;
	}
	sift_struct_read_lock(rel, &read);
	copy = *SIFT_COL_META(BufferGetPage(read.meta));
	sift_struct_read_end(&read);
	if (meta_plan_depth > 0)
		meta_plan_put(&rel->rd_locator, &copy);
	return copy;
}

bool
sift_col_meta_preagg_extrema(Relation rel)
{
	return (sift_col_meta_read(rel).common.ro_compat_flags & SIFT_ROCOMPAT_PREAGG_EXTREMA) != 0;
}

bool
sift_col_meta_read_now(Relation rel, SiftColMetaPageData *meta)
{
	Buffer		buf;

	buf = sift_struct_read_meta(rel);
	if (buf != InvalidBuffer)
	{
		*meta = *SIFT_COL_META(BufferGetPage(buf));
		return true;
	}
	if (meta_plan_depth > 0 && !sift_struct_read_active())
	{
		const MetaPlanSlot *slot = meta_plan_find(&rel->rd_locator);

		if (slot != NULL && slot->has_meta)
		{
			*meta = slot->meta;
			return true;
		}
	}
	sift_standby_recycled_attach();
	buf = ReadBuffer(rel, SIFT_METAPAGE_BLKNO);
	if (!sift_blk_share_now(buf))
	{
		ReleaseBuffer(buf);
		return false;
	}
	*meta = *sift_col_meta_validate(rel, BufferGetPage(buf), false);
	UnlockReleaseBuffer(buf);
	if (meta_plan_depth > 0)
		meta_plan_put(&rel->rd_locator, meta);
	return true;
}

static void
meta_set_heard(Relation rel, Buffer buf, bool heard, uint32 witness, TransactionId xid)
{
	SiftXlog	x = sift_xlog_start(rel);
	Page		page = sift_xlog_register(&x, buf, 0);
	SiftColMetaPageData *m = SIFT_COL_META(page);

	m->state_flags = heard ? m->state_flags | SIFT_META_FLAG_DELETES_HEARD | SIFT_META_FLAG_TRACK_PROBED :
		m->state_flags & ~(SIFT_META_FLAG_DELETES_HEARD | SIFT_META_FLAG_TRACK_PROBED);
	m->track_witness = heard ? witness : 0;
	m->track_xid = heard ? xid : InvalidTransactionId;
	sift_meta_seal(page, m->common.struct_size);
	sift_xlog_done(&x);
}

void
sift_col_meta_set_heard(Relation rel, bool heard, uint32 witness, TransactionId xid)
{
	meta_set_heard(rel, sift_col_meta_lock(rel, BUFFER_LOCK_EXCLUSIVE), heard, witness, xid);
}

bool
sift_col_meta_try_heard(Relation rel, uint32 witness, TransactionId xid)
{
	Buffer		buf = ReadBuffer(rel, SIFT_METAPAGE_BLKNO);
	const SiftColMetaPageData *m;

	if (!ConditionalLockBuffer(buf))
	{
		ReleaseBuffer(buf);
		return false;
	}
	m = sift_col_meta_validate(rel, BufferGetPage(buf), true);
	if ((m->state_flags & (SIFT_META_FLAG_TRACK_PROBED | SIFT_META_FLAG_QUARANTINED)) != SIFT_META_FLAG_TRACK_PROBED ||
		m->track_witness != witness || m->track_xid != xid)
	{
		UnlockReleaseBuffer(buf);
		return false;
	}
	meta_set_heard(rel, buf, true, witness, xid);
	return true;
}

void
sift_col_meta_set_probed(Relation rel, uint32 witness, TransactionId xid)
{
	Buffer		buf = sift_col_meta_lock(rel, BUFFER_LOCK_EXCLUSIVE);
	const SiftColMetaPageData *cur = SIFT_COL_META(BufferGetPage(buf));

	if ((cur->state_flags & SIFT_META_FLAG_TRACK_PROBED) != 0 && cur->track_witness == witness && cur->track_xid == xid &&
		(cur->state_flags & SIFT_META_FLAG_DELETES_HEARD) == 0)
	{
		UnlockReleaseBuffer(buf);
		return;
	}
	{
		SiftXlog	x = sift_xlog_start(rel);
		Page		page = sift_xlog_register(&x, buf, 0);
		SiftColMetaPageData *m = SIFT_COL_META(page);

		m->state_flags = (m->state_flags | SIFT_META_FLAG_TRACK_PROBED) & ~SIFT_META_FLAG_DELETES_HEARD;
		m->track_witness = witness;
		m->track_xid = xid;
		sift_meta_seal(page, m->common.struct_size);
		sift_xlog_done(&x);
	}
}

typedef struct PendingTrackSeal
{
	Oid			index;
	uint32		witness;
	bool		reindex;
} PendingTrackSeal;

static List *pending_track_seals;
static MemoryContext pending_track_cx;

/* A journal whose witness the swap dropped is made again under ShareRowExclusiveLock, the lock a trigger takes. */
static void
journal_after_swap(Relation heap, Relation index)
{
	SiftTrackWitness witness;

	LockRelationOid(RelationGetRelid(heap), ShareRowExclusiveLock);
	PushActiveSnapshot(GetTransactionSnapshot());
	sift_f2_track_install(heap, index, true);
	if (sift_f2_track_trigger_witness(heap, index, &witness))
		sift_f2_journal_enable(heap, index, InvalidAttrNumber);
	PopActiveSnapshot();
}

/* The proof spans the validation commit and the validity commit, which can arrive in separate protocol messages. */
static void
concurrent_seal_xact(XactEvent event, void *arg)
{
	if (event == XACT_EVENT_PRE_COMMIT && TransactionIdIsValid(GetTopTransactionIdIfAny()))
	{
		CommandCounterIncrement();
		foreach_ptr(PendingTrackSeal, proof, pending_track_seals)
		{
			HeapTuple	tuple = SearchSysCache1(INDEXRELID, ObjectIdGetDatum(proof->index));

			if (HeapTupleIsValid(tuple))
			{
				Form_pg_index form = (Form_pg_index) GETSTRUCT(tuple);
				Oid			heap_oid = form->indisvalid ? form->indrelid : InvalidOid;
				Relation	heap;
				Relation	index;
				SiftTrackWitness witness;

				ReleaseSysCache(tuple);
				if (!OidIsValid(heap_oid))
					continue;
				heap = table_open(heap_oid, AccessShareLock);
				index = index_open(proof->index, AccessShareLock);
				if (proof->witness == 0)
					journal_after_swap(heap, index);
				if (sift_f2_track_trigger_witness(heap, index, &witness) && witness.id == proof->witness &&
					(!proof->reindex || witness.xmin == FrozenTransactionId || TransactionIdPrecedes(witness.xmin, GetOldestNonRemovableTransactionId(heap))))
				{
					TransactionId xid = GetTopTransactionId();

					if (!proof->reindex && sift_maint_workers_disabled())
						sift_col_meta_set_probed(index, witness.id, xid);
					else
						sift_col_meta_set_heard(index, true, witness.id, xid);
				}
				else
					(void) sift_f2_maint_request(index, SIFT_MK_TRACK_SEAL, 0, NULL);
				index_close(index, AccessShareLock);
				table_close(heap, AccessShareLock);
			}
			pfree(proof);
			pending_track_seals = foreach_delete_current(pending_track_seals, proof);
		}
	}
	if (event == XACT_EVENT_ABORT || pending_track_seals == NIL)
	{
		UnregisterXactCallback(concurrent_seal_xact, NULL);
		sift_cache_delete_context(pending_track_cx);
		pending_track_cx = NULL;
		pending_track_seals = NIL;
	}
}

void
sift_f2_track_defer_seal(Relation index, uint32 witness, bool reindex)
{
	MemoryContext old;
	PendingTrackSeal *proof;

	if (pending_track_cx == NULL)
	{
		RegisterXactCallback(concurrent_seal_xact, NULL);
		pending_track_cx = sift_cache_create_context("sift concurrent track seals");
	}
	old = MemoryContextSwitchTo(pending_track_cx);
	proof = palloc(sizeof(*proof));
	*proof = (PendingTrackSeal) {RelationGetRelid(index), witness, reindex};
	pending_track_seals = lappend(pending_track_seals, proof);
	MemoryContextSwitchTo(old);
}

/* The metapage as a step of the maintenance leaves it: fn changes the copy under the exclusive lock of block 0, one generic WAL record */
static void
meta_note(Relation rel, void (*fn) (SiftColMetaPageData *m, const void *arg), const void *arg)
{
	Buffer		buf;
	SiftXlog	x;
	Page		page;
	SiftColMetaPageData *m;

	if (RecoveryInProgress())
		return;
	buf = sift_col_meta_lock(rel, BUFFER_LOCK_EXCLUSIVE);
	x = sift_xlog_start(rel);
	page = sift_xlog_register(&x, buf, 0);
	m = SIFT_COL_META(page);
	fn(m, arg);
	sift_meta_seal(page, m->common.struct_size);
	sift_xlog_done(&x);
}

/* Check the marker before opening a candidate: another invalid index might
 * be unreadable and has no part in the trigger's write. */
bool
sift_col_meta_copies_trigger(Relation rel, Oid trigger)
{
	Buffer		buf = ReadBuffer(rel, SIFT_METAPAGE_BLKNO);
	Page		page;
	const SiftColMetaPageData *m;
	bool		copy;

	LockBuffer(buf, BUFFER_LOCK_SHARE);
	page = BufferGetPage(buf);
	m = SIFT_COL_META(page);
	copy = sift_page_layout_ok(page) && SiftPageGetOpaque(page)->type == SIFT_PT_META &&
		SiftPageGetUsed(page) >= sizeof(*m) && m->common.magic == SIFT_MAGIC &&
		m->common.format_major == SIFT_FORMAT2_MAJOR && m->track_copy_trigger == trigger;
	UnlockReleaseBuffer(buf);
	return copy;
}

static void
note_copy_trigger(SiftColMetaPageData *m, const void *arg)
{
	m->track_copy_trigger = *(const Oid *) arg;
}

void
sift_col_meta_set_copy_trigger(Relation rel, Oid trigger)
{
	meta_note(rel, note_copy_trigger, &trigger);
}

typedef struct OkNote
{
	SiftJob		job;
	TimestampTz at;
	uint32		ms;
} OkNote;

static void
note_ok(SiftColMetaPageData *m, const void *arg)
{
	const OkNote *n = arg;

	m->maint_ok_at = n->at;
	m->maint_ok_job = (uint16) n->job;
	m->maint_ok_ms = n->ms;
	m->failures_consec = 0;
}

void
sift_col_meta_note_ok(Relation rel, SiftJob job, TimestampTz start, bool burst)
{
	TimestampTz now = GetCurrentTimestamp();
	SiftColMetaPageData cur = sift_col_meta_read(rel);
	OkNote		n = {job, now, (uint32) Min(Max(now - start, 0) / 1000, PG_UINT32_MAX)};

	if (burst && cur.failures_consec == 0 && cur.maint_ok_at != 0 && now - cur.maint_ok_at < SIFT_META_OK_BURST_US)
		return;
	meta_note(rel, note_ok, &n);
	if (job == SIFT_JOB_ROLLUP && sift_am_is_derived(cur.common.am_kind))
	{
		SiftMaintShmem *m = sift_maint_table();

		if (m != NULL)
			sift_maint_clear_job_err(m, MyDatabaseId, RelationGetRelid(rel), SIFT_MK_DERIVED_REFRESH);
	}
}

static void
note_failure(SiftColMetaPageData *m, const void *arg)
{
	const ErrorData *err = arg;
	bool		keep_first = m->failures_consec > 0 && m->maint_errcode == (uint32) err->sqlerrcode && m->maint_errmsg[0] != '\0';

	m->failures_consec = Min(m->failures_consec + 1, PG_UINT32_MAX - 1);
	m->failures_total = Min(m->failures_total + 1, PG_UINT32_MAX - 1);
	m->maint_failed_at = GetCurrentTimestamp();
	if ((m->state_flags & SIFT_META_FLAG_QUARANTINE_INFO) != 0 || keep_first)
		return;
	m->maint_errcode = (uint32) err->sqlerrcode;
	memset(m->maint_errmsg, 0, sizeof(m->maint_errmsg));
	if (err->detail != NULL && err->detail[0] != '\0')
	{
		char		buf[SIFT_COL_MAINT_ERR_LEN * 2];
		int			n = snprintf(buf, sizeof(buf), "%s: %s", err->message, err->detail);

		if (n > 0)
			memcpy(m->maint_errmsg, buf, pg_mbcliplen(buf, strlen(buf), sizeof(m->maint_errmsg) - 1));
	}
	else
		memcpy(m->maint_errmsg, err->message, pg_mbcliplen(err->message, strlen(err->message), sizeof(m->maint_errmsg) - 1));
}

void
sift_col_meta_note_failure(Relation rel, const ErrorData *err)
{
	meta_note(rel, note_failure, err);
}

const SiftPartitionEntry *
sift_col_meta_inline(Page page)
{
	const SiftMetaInlineHeader *h = INLINE_HDR(page);

	return (const SiftPartitionEntry *) ((const char *) h + h->parts_off);
}

void
sift_col_meta_copy_inline(Page page, SiftPartitionEntry **inline_entries, int *n)
{
	const SiftColMetaPageData *meta = SIFT_COL_META(page);

	*inline_entries = NULL;
	*n = 0;
	if (meta->inline_len != 0)
	{
		*n = INLINE_HDR(page)->n_inline_parts;
		*inline_entries = palloc(Max(*n, 1) * sizeof(SiftPartitionEntry));
		memcpy(*inline_entries, sift_col_meta_inline(page), *n * sizeof(SiftPartitionEntry));
	}
}

SiftColMetaPageData
sift_col_meta_read_inline(Relation rel, SiftPartitionEntry **inline_entries, int *n)
{
	SiftStructRead read;
	SiftColMetaPageData copy;

	sift_struct_read_lock(rel, &read);
	PG_TRY();
	{
		copy = *SIFT_COL_META(BufferGetPage(read.meta));
		sift_col_meta_copy_inline(BufferGetPage(read.meta), inline_entries, n);
	}
	PG_FINALLY();
	{
		sift_struct_read_end(&read);
	}
	PG_END_TRY();
	if (meta_plan_depth > 0)
		meta_plan_put(&rel->rd_locator, &copy);
	return copy;
}

SiftColMetaPageData
sift_col_meta_read_tail(Relation rel, void *tail_buf, Size tail_cap, Size *tail_len_out)
{
	SiftStructRead read;
	SiftColMetaPageData copy;
	Size		tlen = 0;
	bool		tail_ok = true;

	if (meta_plan_depth > 0)
	{
		MetaPlanSlot *slot = meta_plan_find(&rel->rd_locator);

		if (slot != NULL && slot->has_meta && slot->has_tail && slot->tail_len <= tail_cap)
		{
			if (tail_buf != NULL && slot->tail_len > 0)
				memcpy(tail_buf, slot->tail, slot->tail_len);
			if (tail_len_out != NULL)
				*tail_len_out = slot->tail_len;
			return slot->meta;
		}
	}
	sift_struct_read_lock(rel, &read);
	PG_TRY();
	{
		const Page	page = BufferGetPage(read.meta);
		const Size	base_end = sift_col_meta_base_size(SIFT_COL_META(page));

		copy = *SIFT_COL_META(page);
		if (tail_buf != NULL && copy.common.struct_size > base_end)
		{
			const Size	avail = (Size) copy.common.struct_size - base_end;

			if (avail <= tail_cap)
			{
				memcpy(tail_buf, SiftPageGetData(page) + base_end, avail);
				tlen = avail;
			}
			else
				tail_ok = false;
		}
		else if (copy.common.struct_size > base_end)
			tail_ok = false;
	}
	PG_FINALLY();
	{
		sift_struct_read_end(&read);
	}
	PG_END_TRY();
	if (tail_len_out != NULL)
		*tail_len_out = tlen;
	if (meta_plan_depth > 0)
	{
		MetaPlanSlot *slot = meta_plan_slot(&rel->rd_locator);

		meta_plan_put(&rel->rd_locator, &copy);
		if (tail_ok && tlen <= sizeof(slot->tail))
		{
			if (tail_buf != NULL && tlen > 0)
				memcpy(slot->tail, tail_buf, tlen);
			slot->tail_len = tlen;
			slot->has_tail = true;
		}
	}
	return copy;
}

void
sift_col_meta_set_inline(Page p0, const SiftPartitionEntry *ents, int n)
{
	SiftColMetaPageData *m = SIFT_COL_META(p0);
	SiftMetaInlineHeader *h = (SiftMetaInlineHeader *) ((char *) m + sift_col_meta_size(m));

	Assert(n <= SIFT_META_INLINE_MAX_PARTS);
	m->common.compat_flags &= ~SIFT_F24_PLANNER_COST_SYNOPSIS;
	if (n < 0)
	{
		m->inline_off = m->inline_len = 0;
		memset(h, 0, sizeof(SiftMetaInlineHeader) + SIFT_META_INLINE_MAX_PARTS * sizeof(SiftPartitionEntry));
		sift_meta_seal(p0, sift_col_meta_size(m));
		return;
	}
	*h = (SiftMetaInlineHeader) {.magic = SIFT_META_INLINE_MAGIC,.version = SIFT_META_INLINE_VERSION,.flags = SIFT_META_INLINE_PARTDIR,.time_leaf = {-1, -1},.n_inline_parts = n,
	.parts_off = sizeof(SiftMetaInlineHeader)};
	memcpy((char *) h + sizeof(SiftMetaInlineHeader), ents, n * sizeof(SiftPartitionEntry));
	memset((char *) h + sizeof(SiftMetaInlineHeader) + n * sizeof(SiftPartitionEntry), 0, (SIFT_META_INLINE_MAX_PARTS - n) * sizeof(SiftPartitionEntry));
	m->inline_off = sift_col_meta_size(m);
	m->inline_len = sizeof(SiftMetaInlineHeader) + n * sizeof(SiftPartitionEntry);
	m->common.ro_compat_flags |= SIFT_ROCOMPAT_META_INLINE;
	sift_meta_seal(p0, (Size) m->inline_off + m->inline_len);
}

static void
build_pages(Page p0, Page p1, Page p2, SiftAmKind am, uint64 compat_flags, uint32 schema_hash, uint32 state_flags)
{
	SiftColMetaPageData *m;
	const uint16 minor = sift_am_is_derived(am) ? (uint16) sift_format_write_ceiling : sift_new_relation_format_minor();
	bool		tail_backed = true;
	BlockNumber high_water = (BlockNumber) ((uint64) SIFT_FIRST_SLAB_BLKNO + SIFT_FIRST_SLAB_BLOCKS);

#ifdef SIFT_TESTING
	tail_backed = !sift_test_legacy_part_tail;
#endif
	sift_page_init_part(p0, SIFT_PT_META, 0, 0);
	m = SIFT_COL_META(p0);
	m->common = (SiftMetaCommon) {.magic = SIFT_MAGIC,.format_major = SIFT_FORMAT2_MAJOR,.format_minor = minor,.am_kind = am,
	.compat_flags = compat_flags | SIFT_COMPAT_PARTITIONED | SIFT_COMPAT_TIME_BOUNDS | SIFT_COMPAT_FSM_STRUCT_Q | SIFT_COMPAT_PART_L1_COUNT |
		(tail_backed ? (SIFT_COMPAT_PART_TAIL | (minor >= SIFT_F2_FMT_2_3 ? SIFT_F23_PTAL_V2 : 0)) : 0) |
		(am == SIFT_AM_SCOPE ? SIFT_F23_SCOPE_NATIVE : 0) |
		(minor >= SIFT_F2_FMT_2_4 ? SIFT_F24_LOGICAL_LINEAGE : 0),
	.ro_compat_flags = SIFT_ROCOMPAT_FSM_ROOT_V2 | (minor >= SIFT_F2_FMT_2_1 ? SIFT_ROCOMPAT_PREAGG_EXTREMA : 0)};
	if (am == SIFT_AM_COL || am == SIFT_AM_TABLE)
	{
		if (BLCKSZ != 8192)
			ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("sift: packed ownership requires 8 KiB database pages"),
							errdetail("This server uses %d-byte pages.", BLCKSZ)));
		m->common.compat_flags |= SIFT_COMPAT_PACK_OWNERS;
		*SIFT_OWNER_ROOT(m) = (SiftOwnerRoot) {.blk = InvalidBlockNumber,.layout = SIFT_OWNER_LAYOUT,.height = SIFT_OWNER_HEIGHT};
	}
	m->schema_hash = schema_hash;
	m->state_flags = state_flags | SIFT_META_FLAG_L0_COUNT;
	m->next_gen = 1;
	m->next_part_id = 2;
	m->manifest_version = 1;
	m->partdir_root_blk = SIFT_FIRST_SLAB_BLKNO;
	m->fsm_meta_blk = SIFT_FSM_BLKNO;
	m->high_water = m->meta_slab_end = high_water;
	m->npartitions = 1;
	m->oldest_active_xid = InvalidFullTransactionId;
	m->scope_dir_blk = InvalidBlockNumber;
	m->derived_link_blk = InvalidBlockNumber;
	m->tier_dir_blk = InvalidBlockNumber;
	m->jrnl_blk = InvalidBlockNumber;
	sift_partdir_build_root(p1, tail_backed);
	sift_col_meta_set_inline(p0, (const SiftPartitionEntry *) (SiftPageGetData(p1) + sizeof(SiftPartDirPageData)), 1);
	sift_fsm_build_root(p2, SIFT_FIRST_SLAB_BLKNO);
}

/* The last block of the zeroed first slab, logged: its replay extends the file of a standby or of a recovery to the high water mark the metapage names */
static void
log_extension_end(Relation rel, Buffer last)
{
	if (RelationNeedsWAL(rel))
	{
		START_CRIT_SECTION();
		MarkBufferDirty(last);
		log_newpage_buffer(last, false);
		END_CRIT_SECTION();
	}
	UnlockReleaseBuffer(last);
}

void
sift_col_meta_init(Relation rel, SiftAmKind am, uint64 compat_flags, uint32 schema_hash, uint32 state_flags)
{
	SiftXlog	x;
	Page		p0,
				p1,
				p2;
	BlockNumber high_water = (BlockNumber) ((uint64) SIFT_FIRST_SLAB_BLKNO + SIFT_FIRST_SLAB_BLOCKS);

	if (sift_main_nblocks(rel) < high_water)
		log_extension_end(rel, sift_extend_zeroed_to(rel, high_water));
	x = sift_xlog_start(rel);
	p0 = sift_xlog_register(&x, sift_blk_new(rel, SIFT_METAPAGE_BLKNO), GENERIC_XLOG_FULL_IMAGE);
	p1 = sift_xlog_register(&x, sift_blk_new(rel, SIFT_FIRST_SLAB_BLKNO), GENERIC_XLOG_FULL_IMAGE);
	p2 = sift_xlog_register(&x, sift_blk_new(rel, SIFT_FSM_BLKNO), GENERIC_XLOG_FULL_IMAGE);
	build_pages(p0, p1, p2, am, compat_flags, schema_hash, state_flags);
	sift_xlog_done(&x);
}

/* The init fork of an unlogged index: the three pages the index starts with and the zeros of the first slab, written through the bulk writer, which logs each page before it checksums and writes it, and syncs the fork */
void
sift_col_meta_init_fork(Relation rel, SiftAmKind am, uint64 compat_flags, uint32 schema_hash, uint32 state_flags)
{
	sift_col_meta_init_smgr(RelationGetSmgr(rel), INIT_FORKNUM, true, am, compat_flags, schema_hash, state_flags);
}

void
sift_col_meta_init_smgr(SMgrRelation srel, ForkNumber fork, bool use_wal, SiftAmKind am, uint64 compat_flags, uint32 schema_hash, uint32 state_flags)
{
	BulkWriteState *bulk = smgr_bulk_start_smgr(srel, fork, use_wal);
	BulkWriteBuffer buf[SIFT_FIRST_SLAB_BLKNO + SIFT_FIRST_SLAB_BLOCKS];

	for (BlockNumber b = 0; b < lengthof(buf); b++)
	{
		buf[b] = smgr_bulk_get_buf(bulk);
		memset(buf[b]->data, 0, BLCKSZ);
	}
	build_pages(buf[SIFT_METAPAGE_BLKNO]->data, buf[SIFT_FIRST_SLAB_BLKNO]->data, buf[SIFT_FSM_BLKNO]->data, am, compat_flags, schema_hash, state_flags);
	for (BlockNumber b = 0; b < lengthof(buf); b++)
		smgr_bulk_write(bulk, b, buf[b], true);
	smgr_bulk_finish(bulk);
}

static void
set_schema_hash(Page p0, uint32 schema_hash)
{
	SiftColMetaPageData *m = SIFT_COL_META(p0);

	m->schema_hash = schema_hash;
	sift_meta_seal(p0, m->common.struct_size);
}

/* The init fork of an unlogged index names the columns as Block 0 does: a crash resets the index from it. Its pages are logged whatever the persistence of the index */
static void
init_fork_set_schema_hash(Relation rel, uint32 schema_hash)
{
	Buffer		buf = ReadBufferExtended(rel, INIT_FORKNUM, SIFT_METAPAGE_BLKNO, RBM_NORMAL, NULL);

	LockBuffer(buf, BUFFER_LOCK_EXCLUSIVE);
	START_CRIT_SECTION();
	set_schema_hash(BufferGetPage(buf), schema_hash);
	MarkBufferDirty(buf);
	log_newpage_buffer(buf, true);
	END_CRIT_SECTION();
	UnlockReleaseBuffer(buf);
}

void
sift_col_meta_set_schema_hash(Relation rel, uint32 schema_hash)
{
	Buffer		buf = sift_col_meta_lock(rel, BUFFER_LOCK_EXCLUSIVE);
	SiftXlog	x = sift_xlog_start(rel);

	set_schema_hash(sift_xlog_register(&x, buf, 0), schema_hash);
	sift_xlog_done(&x);
	if (rel->rd_rel->relpersistence == RELPERSISTENCE_UNLOGGED)
		init_fork_set_schema_hash(rel, schema_hash);
}

void
sift_col_meta_upgrade_minor(Relation rel, uint16 target_minor, uint64 add_compat_flags)
{
	Buffer		buf;
	const SiftColMetaPageData *cur;

	if (target_minor > SIFT_FORMAT2_MINOR)
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED),
						errmsg("sift: target format minor %u exceeds supported %u.%u",
							   target_minor, SIFT_FORMAT2_MAJOR, SIFT_FORMAT2_MINOR),
						errhint("Upgrade pg_sift or pass a supported Format Major %u minor up to %u.",
								SIFT_FORMAT2_MAJOR, SIFT_FORMAT2_MINOR)));
	if ((add_compat_flags & ~SIFT_KNOWN_COMPAT_MASK) != 0)
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED),
						errmsg("sift: unknown format capability bits 0x%llx",
							   (unsigned long long) (add_compat_flags & ~SIFT_KNOWN_COMPAT_MASK)),
						errhint("Pass only capability bits supported by this pg_sift release.")));

	buf = sift_col_meta_lock(rel, BUFFER_LOCK_EXCLUSIVE);
	cur = SIFT_COL_META(BufferGetPage(buf));
	if (add_compat_flags & ~cur->common.compat_flags & SIFT_COMPAT_PACK_OWNERS)
	{
		UnlockReleaseBuffer(buf);
		sift_manifest_require_owners(rel);
		pg_unreachable();
	}
	if (cur->common.format_minor >= target_minor && (cur->common.compat_flags & add_compat_flags) == add_compat_flags)
	{
		UnlockReleaseBuffer(buf);
		return;
	}
	{
		SiftXlog	x = sift_xlog_start(rel);
		Page		p0 = sift_xlog_register(&x, buf, 0);
		SiftColMetaPageData *m = SIFT_COL_META(p0);

		if (m->common.format_minor < target_minor)
			m->common.format_minor = target_minor;
		m->common.compat_flags |= add_compat_flags;
		sift_meta_seal(p0, m->common.struct_size);
		sift_xlog_done(&x);
		sift_meta_memo_inval(rel);
	}
}

void
sift_col_meta_maybe_upgrade_24(Relation rel)
{
	uint16		minor;

	if (sift_format_write_ceiling < SIFT_F2_FMT_2_4 || sift_format_version < SIFT_F2_FMT_2_4)
		return;
	if (rel == NULL || RelationGetNumberOfBlocks(rel) == 0 || !sift_meta_is_f2(rel))
		return;
	minor = sift_meta_resolve_minor(rel);
	if (minor >= SIFT_F2_FMT_2_1 && minor < SIFT_F2_FMT_2_4)
		sift_col_meta_upgrade_minor(rel, SIFT_F2_FMT_2_4, 0);
}

const SiftColMetaPageData *
sift_col_open_meta(Relation rel, SiftColMetaPageData *out)
{
	*out = sift_col_meta_read(rel);
	return out;
}

#ifdef SIFT_TESTING
#include "fmgr.h"

#include "core/catname.h"

PG_FUNCTION_INFO_V1(sift_test_f2_init_fork_hash_agrees);

/* (index): whether the metapage of the init fork of an unlogged index names the schema Block 0 names */
Datum
sift_test_f2_init_fork_hash_agrees(PG_FUNCTION_ARGS)
{
	Relation	rel = index_open(sift_rel_must_exist(PG_GETARG_OID(0)), AccessShareLock);
	Buffer		buf = ReadBufferExtended(rel, INIT_FORKNUM, SIFT_METAPAGE_BLKNO, RBM_NORMAL, NULL);
	bool		agrees;

	LockBuffer(buf, BUFFER_LOCK_SHARE);
	agrees = SIFT_COL_META(BufferGetPage(buf))->schema_hash == sift_col_meta_read(rel).schema_hash;
	UnlockReleaseBuffer(buf);
	index_close(rel, AccessShareLock);
	PG_RETURN_BOOL(agrees);
}
#endif
