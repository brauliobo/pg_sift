/*
 * col/l0_slab.c - the OLTP micro-slab of a partition (col/l0_slab.h).
 */
#include "core/host.h"
#include "core/limits.h"

#include "access/xlog.h"
#include "lib/stringinfo.h"
#include "storage/lmgr.h"

#include "col/f2/cache.h"
#include "core/errctx.h"
#include "core/shm/dsmreg.h"
#include "col/f2/vacuum/run.h"
#include "col/f2/agg/col_synopsis.h"
#include "col/f2/compact/compact.h"
#include "col/f2/key_sig.h"
#include "col/f2/l0/batch_codec.h"
#include "col/f2/l0/href_fetch.h"
#include "col/f2/l0/shard_dir.h"
#include "col/f2/l0/slab.h"
#include "core/damage.h"
#include "core/derived.h"
#include "core/f2/gate.h"
#include "core/maint/pacer.h"
#include "core/maint/sched.h"
#include "core/f2/vm_xlog.h"
#include "core/f2/walk.h"
#include "core/f2/fsm/fsm.h"
#include "core/f2/fsm/release_guard.h"
#include "core/horizon.h"
#include "core/wal_conflict.h"
#include "core/memtrack.h"
#include "core/page_io.h"

#define SL(p)	((SiftL0SlabPageData *) SiftPageGetData(p))
#define SLAB_ROOM	SIFT_L0_SLAB_ROOM

static void
slab_seal(Page page, uint32 used)
{
	SiftPageSetUsed(page, used);
	sift_page_seal(page);
}

static void
slab_init(Page page, uint64 gen, uint32 part_id, BlockNumber next)
{
	sift_page_init_part(page, SIFT_PT_L0_SLAB, gen, part_id);
	SL(page)->magic = SIFT_L0_SLAB_MAGIC;
	SL(page)->next_blk = next;
	SL(page)->min_xid = SL(page)->max_xid = InvalidFullTransactionId;
}

bool
sift_l0_slab_sum_ok(Page page, bool allow_dir)
{
	uint16		flags = SL(page)->flags;
	bool		unsummed = (flags & SIFT_L0_SLAB_SEALED) == 0 && (flags & (SIFT_L0_SLAB_NOCRC_OPEN | SIFT_L0_SLAB_SHARD_DIR)) != 0 && SL(page)->crc32c == 0;
	return (allow_dir || (flags & SIFT_L0_SLAB_SHARD_DIR) == 0) && (unsummed || sift_page_sum_ok(page));
}

static void
check_slab(Relation rel, Buffer buf, uint32 part_id)
{
	Page		page = BufferGetPage(buf);
	BlockNumber blk = BufferGetBlockNumber(buf);
	sift_page_expect(rel, page, blk, SIFT_PT_L0_SLAB, 0, part_id);
	if (SL(page)->magic != SIFT_L0_SLAB_MAGIC || !sift_l0_slab_sum_ok(page, false) || SiftPageGetUsed(page) < sizeof(SiftL0SlabPageData))
		SIFT_CORRUPT(rel, "Block %u: the slab of partition %u is damaged.", blk, part_id);
}

static Buffer
lock_slab(Relation rel, BlockNumber blk, uint32 part_id, int lockmode)
{
	Buffer		buf = sift_blk_read(rel, blk, lockmode);
	check_slab(rel, buf, part_id);
	return buf;
}

static void
widen(Page page, const SiftL0BatchHeader *b)
{
	FullTransactionId f = sift_xid_to_fxid(b->xmin);
	if (!FullTransactionIdIsValid(SL(page)->min_xid) || FullTransactionIdPrecedes(f, SL(page)->min_xid))
		SL(page)->min_xid = f;
	if (!FullTransactionIdIsValid(SL(page)->max_xid) || FullTransactionIdFollows(f, SL(page)->max_xid))
		SL(page)->max_xid = f;
}

static void
add_batch(Page page, const char *rec)
{
	const SiftL0BatchHeader *b = (const SiftL0BatchHeader *) rec;
	uint32		used = SiftPageGetUsed(page);
	memcpy(SiftPageGetData(page) + used, rec, b->bytes);
	SL(page)->nbatches++;
	SL(page)->page_rows += b->nrows;
	widen(page, b);
	SiftPageSetUsed(page, used + b->bytes);
}


/* What the chain at head holds: its tail, pages and rows; true when its tail is sealed, so that it takes no more batches before it is flushed */
static bool
chain_totals(Relation rel, uint32 part_id, BlockNumber head, BlockNumber *tail, int *pages, uint32 *rows, bool *reverse)
{
	bool		sealed = false;
	SiftWalk	w = SIFT_WALK_INIT(rel, "the L0 slab chain");

	*pages = 0;
	*rows = 0;
	for (BlockNumber blk = head; sift_walk_on(&w, blk);)
	{
		Buffer		buf = lock_slab(rel, blk, part_id, BUFFER_LOCK_SHARE);
		const SiftL0SlabPageData *sl = SL(BufferGetPage(buf));

		*tail = blk;
		*reverse = (sl->flags & SIFT_L0_SLAB_REV) != 0;
		sealed = (sl->flags & SIFT_L0_SLAB_SEALED) != 0;
		if (*reverse)
		{
			*pages = sl->chain_pages;
			*rows = sl->chain_rows;
			UnlockReleaseBuffer(buf);
			break;
		}
		(*pages)++;
		*rows += sl->page_rows;
		blk = sl->next_blk;
		UnlockReleaseBuffer(buf);
	}
	return sealed;
}

uint64
sift_l0_slab_rows(Relation rel, uint64 part_id, BlockNumber head)
{
	BlockNumber tail;
	int			pages;
	uint32		rows;
	bool		reverse;
	if (sift_l0_slab_is_dir(rel, part_id, head))
		return sift_l0_dir_rows(rel, part_id, head);
	if (sift_l0_slab_is_href(rel, part_id, head))
		return sift_l0_href_chain_rows(rel, part_id, head);
	(void) chain_totals(rel, (uint32) part_id, head, &tail, &pages, &rows, &reverse);
	return rows;
}

SiftChainStamp
sift_l0_slab_stamp(Relation rel, uint64 part_id, BlockNumber head)
{
	SiftChainStamp st = {0};
	SiftWalk	w = SIFT_WALK_INIT(rel, "the L0 slab chain");
	Buffer		first = sift_blk_read(rel, head, BUFFER_LOCK_SHARE);
	if (sift_l0_page_is_dir((const char *) BufferGetPage(first)))
	{
		UnlockReleaseBuffer(first);
		return sift_l0_dir_stamp(rel, part_id, head);
	}
	for (BlockNumber blk = head; sift_walk_on(&w, blk);)
	{
		Buffer		buf = blk == head ? first : sift_blk_read(rel, blk, BUFFER_LOCK_SHARE);
		Page		pg = BufferGetPage(buf);
		const SiftL0SlabPageData *sl = SL(pg);
		sift_page_expect(rel, pg, blk, SIFT_PT_L0_SLAB, 0, (uint32) part_id);
		if (sl->magic != SIFT_L0_SLAB_MAGIC || !sift_l0_slab_sum_ok(pg, false))
			SIFT_CORRUPT(rel, "Block %u: the slab of partition %u is damaged.", blk, (uint32) part_id);
		st.lsn += PageGetLSN(pg);
		st.count += sl->page_rows;
		st.pages++;
		if (!FullTransactionIdIsValid(st.max_xid) || FullTransactionIdFollows(sl->max_xid, st.max_xid))
			st.max_xid = sl->max_xid;
		blk = sl->next_blk;
		UnlockReleaseBuffer(buf);
	}
	return st;
}

static bool
batch_fits(Page page, const char *rec)
{
	return SiftPageGetUsed(page) + ((const SiftL0BatchHeader *) rec)->bytes <= SIFT_PAGE_PAYLOAD;
}

/*
 * Adaptive L0 slab limits: honors explicit sift.test_limits overrides strictly; in normal
 * operation scales slab headroom from 4 MB (512 pages) up to 32 MB (4096 pages) when async
 * maintenance is active so foreground writers absorb ingest bursts without synchronous stalls,
 * while the early watchdog triggers async P0 flush at 1 MB / 4096 rows.
 */
void
sift_l0_slab_eff_limits(uint32 *max_pages, uint32 *flush_rows)
{
	uint32		lim_rows = (uint32) sift_limit(l0_slab_flush_rows, SIFT_L0_SLAB_FLUSH_ROWS);

	if (lim_rows < SIFT_L0_SLAB_FLUSH_ROWS)
	{
		*max_pages = SIFT_L0_SLAB_MAX_PAGES;
		*flush_rows = lim_rows;
		return;
	}
	if (sift_maint_here_available())
	{
		int			active = sift_maint_active_workers();
		uint32		scale = active >= 2 ? 8 : (active >= 1 ? 4 : 2);

		*max_pages = Min((uint32) SIFT_L0_SLAB_MAX_PAGES * scale, (uint32) SIFT_L0_SLAB_ADAPT_MAX_PAGES);
		*flush_rows = SIFT_L0_SLAB_FLUSH_ROWS * scale * 2;
	}
	else
	{
		*max_pages = SIFT_L0_SLAB_WATCHDOG_PAGES;
		*flush_rows = SIFT_L0_SLAB_FLUSH_ROWS * 4;
	}
}

/* Adds the batch to the tail page of the chain (pages, nrows: what the chain holds before it), which is sealed when the chain has reached its limits */
static void
place_batch(Page pg, const char *rec, int pages, uint32 nrows)
{
	uint32		max_pages,
				flush_rows;

	sift_l0_slab_eff_limits(&max_pages, &flush_rows);
	add_batch(pg, rec);
	if ((SL(pg)->flags & SIFT_L0_SLAB_REV) != 0)
		SL(pg)->chain_rows = nrows + ((const SiftL0BatchHeader *) rec)->nrows;
	if ((uint32) pages >= max_pages || nrows + ((const SiftL0BatchHeader *) rec)->nrows >= flush_rows)
		SL(pg)->flags |= SIFT_L0_SLAB_SEALED;
	slab_seal(pg, SiftPageGetUsed(pg));
}

/* A chain of batches as an append finds it: read once, then kept up to date in memory as the append places its batches */
typedef struct SlabChain
{
	BlockNumber tail;			/* InvalidBlockNumber: no chain */
	int			pages;
	uint32		rows;
	bool		sealed;
	bool		reverse;
	bool		live;			/* a flush left a directory that took writes meanwhile: the chain is not the first of an empty partition */
} SlabChain;

static SlabChain
chain_of(Relation rel, uint32 part_id, BlockNumber head)
{
	SlabChain	c = {.tail = InvalidBlockNumber,.reverse = true};

	if (head != InvalidBlockNumber)
		c.sealed = chain_totals(rel, part_id, head, &c.tail, &c.pages, &c.rows, &c.reverse);
	return c;
}

/* The chain is not sealed and nbatches more pages keep it within the adaptive slab page limit */
static bool
chain_has_room(const SlabChain *c, int nbatches)
{
	uint32		max_pages,
				flush_rows;

	sift_l0_slab_eff_limits(&max_pages, &flush_rows);
	return !c->sealed && (uint32) (c->pages + nbatches) <= max_pages;
}

static SlabChain
chain_to_append(Relation rel, uint64 part_id, BlockNumber head)
{
	if (head == InvalidBlockNumber)
		return (SlabChain) {.tail = InvalidBlockNumber,.reverse = true};
	if (sift_l0_slab_is_dir(rel, part_id, head) || sift_l0_slab_is_href(rel, part_id, head))
		return (SlabChain) {.tail = InvalidBlockNumber,.live = true};
	return chain_of(rel, (uint32) part_id, head);
}

/* The record as one batch of the tail page of chain c (one with room, chain_has_room), registered in x with its buffer locked; false, with nothing registered, when the tail page has no room */
static bool
slab_place(SiftXlog *x, Relation rel, uint64 part_id, const SlabChain *c, const char *rec)
{
	Buffer		buf = lock_slab(rel, c->tail, (uint32) part_id, BUFFER_LOCK_EXCLUSIVE);

	if (!batch_fits(BufferGetPage(buf), rec))
	{
		UnlockReleaseBuffer(buf);
		return false;
	}
	place_batch(sift_xlog_register(x, buf, 0), rec, c->pages, c->rows);
	return true;
}

/* A first page of the slab holding the record, registered in x: its block, for the manifest entry of the partition */
static BlockNumber
slab_first(SiftXlog *x, Relation rel, SiftMetaNew page, uint64 part_id, const char *rec)
{
	Page		pg = sift_xlog_register(x, sift_blk_new(rel, page.blk), GENERIC_XLOG_FULL_IMAGE);

	slab_init(pg, page.gen, (uint32) part_id, InvalidBlockNumber);
	SL(pg)->flags = SIFT_L0_SLAB_REV;
	SL(pg)->chain_pages = 1;
	slab_seal(pg, sizeof(SiftL0SlabPageData));
	place_batch(pg, rec, 1, 0);
	return page.blk;
}

/* A new reverse tail links to the former tail. A forward chain keeps its original anchor. */
static void
add_page(SiftXlog *x, SiftUncommittedGuard *guard, Relation rel, uint64 part_id, SlabChain *c, const char *rec, volatile bool *committed)
{
	SiftMetaNew page = sift_meta_new(rel, guard);
	BlockNumber blk = page.blk;
	uint32		max_pages,
				flush_rows;
	uint32		new_rows = c->rows + ((const SiftL0BatchHeader *) rec)->nrows;
	bool		seal;

	sift_l0_slab_eff_limits(&max_pages, &flush_rows);
	seal = (uint32) (c->pages + 1) >= max_pages || new_rows >= flush_rows;

	if (c->reverse && sift_vm_rmgr_active())
	{
		Buffer		buf = sift_blk_new(rel, blk);

		sift_l0_xlog_append(rel, buf, page.gen, (uint32) part_id, c->tail, (uint16) (c->pages + 1), new_rows, SIFT_L0_SLAB_REV, true, seal, rec);
		UnlockReleaseBuffer(buf);
		c->tail = blk;
		c->pages++;
		return;
	}
	{
		Page pg;

		*x = sift_xlog_start(rel);
		pg = sift_xlog_register(x, sift_blk_new(rel, blk), GENERIC_XLOG_FULL_IMAGE);

		slab_init(pg, page.gen, (uint32) part_id, c->reverse ? c->tail : InvalidBlockNumber);
		if (c->reverse)
		{
			SL(pg)->flags = SIFT_L0_SLAB_REV;
			SL(pg)->chain_pages = c->pages + 1;
		}
		slab_seal(pg, sizeof(SiftL0SlabPageData));
		place_batch(pg, rec, c->pages + 1, c->rows);
		if (!c->reverse)
		{
			Page		prev = sift_xlog_register(x, lock_slab(rel, c->tail, (uint32) part_id, BUFFER_LOCK_EXCLUSIVE), 0);

			SL(prev)->next_blk = blk;
			SL(prev)->flags |= SIFT_L0_SLAB_SEALED;
			slab_seal(prev, SiftPageGetUsed(prev));
		}
		sift_xlog_finish(x);
		if (!c->reverse)
		{
			sift_uncommitted_guard_disarm(guard);
			sift_uncommitted_guard_init(guard, rel);
			if (committed != NULL)
				*committed = true;
		}
		sift_xlog_release(x);
		c->tail = blk;
		c->pages++;
	}
}

/* The batch at the end of the tail page when it fits there, else in a page of its own; c follows the chain */
static void
place_or_add(SiftXlog *x, SiftUncommittedGuard *guard, Relation rel, uint64 part_id, SlabChain *c, const char *rec, BlockNumber anchor, volatile bool *committed)
{
	Buffer		buf = InvalidBuffer;

	Assert(x->state == NULL);
	if (c->tail != InvalidBlockNumber)
	{
		*x = sift_xlog_start(rel);
		buf = lock_slab(rel, c->tail, (uint32) part_id, BUFFER_LOCK_EXCLUSIVE);
	}
	if (BufferIsValid(buf) && batch_fits(BufferGetPage(buf), rec))
	{
		uint32		max_pages,
					flush_rows;
		uint32		new_rows = c->rows + ((const SiftL0BatchHeader *) rec)->nrows;
		bool		seal;

		sift_l0_slab_eff_limits(&max_pages, &flush_rows);
		seal = (uint32) c->pages >= max_pages || new_rows >= flush_rows;

		if (sift_vm_rmgr_active())
		{
			sift_xlog_abort(x);
			sift_l0_xlog_append(rel, buf, 0, (uint32) part_id, InvalidBlockNumber, (uint16) c->pages, new_rows, 0, false, seal, rec);
			UnlockReleaseBuffer(buf);
		}
		else
		{
			place_batch(sift_xlog_register(x, buf, 0), rec, c->pages, c->rows);
			sift_xlog_done(x);
		}
		if ((!c->reverse || c->tail == anchor) && committed != NULL)
			*committed = true;
	}
	else
	{
		if (BufferIsValid(buf))
			UnlockReleaseBuffer(buf);
		sift_xlog_abort(x);
		add_page(x, guard, rel, part_id, c, rec, committed);
	}
	c->rows += ((const SiftL0BatchHeader *) rec)->nrows;
}

static void
recs_free(StringInfo *recs, int nrecs)
{
	for (int i = 0; i < nrecs; i++)
		destroyStringInfo(recs[i]);
	pfree(recs);
}

/* The batch records of the rows, of one transaction batch, which work_mem bounds; NULL when a batch cannot be a record of a slab */
static StringInfo *
recs_encode(const SiftRowBuf *rows, int *nrecs)
{
	/* check-memory: allow the rows of one transaction batch, which work_mem bounds */
	StringInfo *recs = palloc((rows->n + 1) * sizeof(StringInfo));

	if (sift_l0_encode_batches(rows, recs, nrecs))
		return recs;
	recs_free(recs, *nrecs);
	return NULL;
}

static SiftL0Append
append_recs(Relation rel, uint64 part_id, const uint8 *key_lo, const uint8 *key_hi, const SiftPartSpec *spec, const SiftL0Bounds *bounds, StringInfo *recs, int nrecs, volatile bool *committed)
{
	bool		hot_ok,
				first;
	SiftPartitionEntry e;
	SiftPartTailView tv;
	SlabChain	c;
	BlockNumber anchor;

	for (int i = 0; i < nrecs; i++)
		if (recs[i]->len > SLAB_ROOM)
			return SIFT_L0_NO_ROOM;
	hot_ok = nrecs == 1 && recs[0]->len <= SIFT_L0_GC_MAX_BYTES;
	bool		ready = false;

	while (!ready)
	{
		const SiftL0BatchHeader *rec = (const SiftL0BatchHeader *) recs[0]->data;
		SiftL0Append result;
		uint32		applied,
					hot;
		bool		busy;

		CHECK_FOR_INTERRUPTS();
		hot = hot_ok ? sift_l0_hot_batches(rel, part_id, key_lo, key_hi, &rec, 1, bounds, &applied, committed) : SIFT_L0_NOT_HOT;
		if (sift_l0_hot_result(hot, &result))
			return result;
		busy = sift_l0_lock_busy(rel, part_id);
		if (!sift_l0_lock_range(rel, part_id, key_lo, key_hi, &e))
			return SIFT_L0_MOVED;
		if (hot_ok)
		{
			SiftL0Route route = sift_l0_settle(rel, part_id, key_lo, &e, false, busy);

			if (route == SIFT_L0_HOT)
			{
				sift_part_lock_release(rel, part_id, SIFT_PART_CHANGE, ExclusiveLock);
				continue;
			}
			if (route == SIFT_L0_REFUSED)
			{
				sift_part_lock_release(rel, part_id, SIFT_PART_CHANGE, ExclusiveLock);
				return SIFT_L0_NO_ROOM;
			}
		}
		sift_part_tail_read(rel, &e, &tv);
		if (tv.l0_head != InvalidBlockNumber && sift_l0_slab_is_dir(rel, part_id, tv.l0_head))
		{
			sift_part_lock_release(rel, part_id, SIFT_PART_CHANGE, ExclusiveLock);
			return SIFT_L0_NO_ROOM;
		}
		c = chain_to_append(rel, part_id, tv.l0_head);
		if (!c.live && chain_has_room(&c, nrecs))
			break;
		sift_part_lock_release(rel, part_id, SIFT_PART_CHANGE, ExclusiveLock);
		if (tv.l0_head == InvalidBlockNumber)
			return SIFT_L0_NO_ROOM;
		(void) sift_l0_slab_flush_at(rel, part_id, key_lo, spec, tv.l0_head);
	}
	first = c.tail == InvalidBlockNumber;
	anchor = c.tail;
	if (!first && bounds != NULL)
		sift_part_tail_widen_l0_bounds(rel, &e, &tv, bounds);
	SiftUncommittedGuard *guard = palloc(sizeof(*guard));
	SiftXlog *x = palloc0(sizeof(*x));
	uint32		holdoff = InterruptHoldoffCount;
	volatile bool published = false;

	sift_uncommitted_guard_init(guard, rel);
	PG_TRY();
	{
		uint64		appended_bytes = 0;

		for (int i = 0; i < nrecs; i++)
		{
			place_or_add(x, guard, rel, part_id, &c, recs[i]->data, anchor, committed);
			appended_bytes += (uint64) recs[i]->len;
		}
		if (appended_bytes > 0)
			sift_pacer_note_rel_write(RelationGetRelid(rel), appended_bytes);
		if (c.reverse && c.tail != anchor)
			sift_part_tail_commit_heads(rel, &e, &tv, &(SiftManifestEdit) {.part_id = part_id,.key_lo = key_lo,.set_l0_slab = true,
				.new_l0_slab_blk = c.tail,.new_l0_pages = (uint32) c.pages,.new_l0_rows = c.rows,
				.set_l0_bounds = bounds != NULL,.new_l0_bounds = sift_l0_bounds_widen(!first, &tv.l0_bounds, bounds),.committed = &published});
	}
	PG_CATCH();
	{
		sift_xlog_catch_release(x, holdoff, InvalidBuffer);
		if (published && committed != NULL)
			*committed = true;
		sift_uncommitted_guard_rethrow(guard, published);
	}
	PG_END_TRY();
	sift_xlog_abort_release(x);
	sift_uncommitted_guard_finish(guard, published);
	if (published && committed != NULL)
		*committed = true;
	pfree(x);
	pfree(guard);
	sift_part_lock_release(rel, part_id, SIFT_PART_CHANGE, ExclusiveLock);
	{
		bool		watchdog = c.rows >= (uint32) (sift_limit(l0_slab_flush_rows, SIFT_L0_SLAB_FLUSH_ROWS) / 2) ||
			c.pages >= SIFT_L0_SLAB_WATCHDOG_PAGES || c.sealed;

		if (first || watchdog)
			sift_l0_slab_request_flush_ex(rel, part_id, key_lo, watchdog);
	}
	return SIFT_L0_APPENDED;
}

SiftL0Append
sift_l0_slab_append(Relation rel, uint64 part_id, const uint8 *key_lo, const uint8 *key_hi, const SiftRowBuf *rows, const SiftPartSpec *spec, const SiftL0Bounds *bounds, volatile bool *committed)
{
	int			nrecs;
	StringInfo *recs = recs_encode(rows, &nrecs);
	SiftL0Append res;
	if (recs == NULL)
		return SIFT_L0_NO_ROOM;
	res = append_recs(rel, part_id, key_lo, key_hi, spec, bounds, recs, nrecs, committed);
	recs_free(recs, nrecs);
	return res;
}

static SiftL0Append
append_deleting_recs(Relation rel, uint64 part_id, const uint8 *key_lo, const uint8 *key_hi, const SiftL0Bounds *bounds, StringInfo *recs, int nrecs, const SiftPendDelRec *dels, int ndel, volatile bool *committed)
{
	SiftPartitionEntry e;
	SiftPartTailView tv;
	volatile bool published = false;
	SiftManifestEdit edit = {.part_id = part_id,.key_lo = key_lo,.committed = &published};
	volatile bool		fused;

	if (nrecs != 1 || recs[0]->len > SLAB_ROOM)
		return SIFT_L0_NO_ROOM;
	if (!sift_l0_lock_range(rel, part_id, key_lo, key_hi, &e))
		return SIFT_L0_MOVED;
	sift_part_tail_read(rel, &e, &tv);
	SlabChain	c = chain_to_append(rel, part_id, tv.l0_head);

	if (c.live || !chain_has_room(&c, 1) || !sift_pend_del_can_place(rel, &e, &tv, dels, ndel))
	{
		sift_part_lock_release(rel, part_id, SIFT_PART_CHANGE, ExclusiveLock);
		return SIFT_L0_NO_ROOM;
	}
	if (tv.l0_head != InvalidBlockNumber && bounds != NULL)
		sift_part_tail_widen_l0_bounds(rel, &e, &tv, bounds);
	SiftUncommittedGuard *guard = palloc(sizeof(*guard));
	SiftXlog *x = palloc0(sizeof(*x));
	uint32		holdoff = InterruptHoldoffCount;

	sift_uncommitted_guard_init(guard, rel);
	PG_TRY();
	{
		SiftMetaNew slab_page = {InvalidBlockNumber},
					pend_page = {InvalidBlockNumber};

		if (tv.l0_head == InvalidBlockNumber)
			slab_page = sift_meta_new(rel, guard);
		if (tv.pd_head == InvalidBlockNumber)
			pend_page = sift_meta_new(rel, guard);
#ifdef SIFT_TESTING
		if (sift_test_dsm_fail != NULL && strstr(sift_test_dsm_fail, "l0_slab_append") != NULL)
			ereport(ERROR, (errcode(ERRCODE_DISK_FULL), errmsg("sift test: the pages of a new slab were taken and its append failed (l0_slab_append)")));	/* check-errors: allow */
#endif
		*x = sift_xlog_start(rel);
		if (tv.pd_head != InvalidBlockNumber)
			(void) sift_pend_del_place(x, rel, &e, &tv, InvalidBuffer, dels, ndel);
		if (tv.l0_head == InvalidBlockNumber)
		{
			edit.set_l0_slab = true;
			edit.new_l0_slab_blk = slab_first(x, rel, slab_page, part_id, recs[0]->data);
			edit.new_l0_pages = 1;
			edit.new_l0_rows = ((const SiftL0BatchHeader *) recs[0]->data)->nrows;
			edit.set_l0_bounds = bounds != NULL;
			if (bounds != NULL)
				edit.new_l0_bounds = *bounds;
			fused = true;
		}
		else
			fused = slab_place(x, rel, part_id, &c, recs[0]->data);
		if (fused && tv.pd_head == InvalidBlockNumber)
		{
			edit.set_pend_del = true;
			edit.new_pend_del_blk = sift_pend_del_first(x, rel, pend_page, part_id, dels, ndel);
			edit.new_pend_del_pages = 1;
			edit.new_pend_del_recs = (uint64) ndel;
		}
		if (fused)
		{
			sift_xlog_done(x);
			if (!edit.set_l0_slab && committed != NULL)
				*committed = true;
			if (edit.set_l0_slab || edit.set_pend_del)
				sift_part_tail_commit_heads(rel, &e, &tv, &edit);
		}
	}
	PG_CATCH();
	{
		sift_xlog_catch_release(x, holdoff, InvalidBuffer);
		if (published && committed != NULL)
			*committed = true;
		sift_uncommitted_guard_rethrow(guard, published);
	}
	PG_END_TRY();
	sift_xlog_abort_release(x);
	sift_uncommitted_guard_finish(guard, published);
	if (published && committed != NULL)
		*committed = true;
	pfree(x);
	pfree(guard);
	if (fused && ndel > 0)
		sift_pend_del_request_ready(rel, part_id, key_lo);
	sift_part_lock_release(rel, part_id, SIFT_PART_CHANGE, ExclusiveLock);
	if (fused && edit.set_l0_slab)
		sift_l0_slab_request_flush(rel, part_id, key_lo);
	return fused ? SIFT_L0_APPENDED : SIFT_L0_NO_ROOM;
}

SiftL0Append
sift_l0_slab_append_deleting(Relation rel, uint64 part_id, const uint8 *key_lo, const uint8 *key_hi, const SiftRowBuf *rows, const SiftL0Bounds *bounds, const SiftPendDelRec *dels, int ndel, volatile bool *committed)
{
	int			nrecs;
	StringInfo *recs = recs_encode(rows, &nrecs);
	SiftL0Append res;
	if (recs == NULL)
		return SIFT_L0_NO_ROOM;
	res = append_deleting_recs(rel, part_id, key_lo, key_hi, bounds, recs, nrecs, dels, ndel, committed);
	recs_free(recs, nrecs);
	return res;
}

typedef struct DirDecode
{
	Relation	rel;
	SiftRowBuf *rb;
	const SiftPartSpec *spec;
	const bool *want_cols;
	BlockNumber *pages;
	uint64		tid;
	int			start_n;
	int			np;
	int			cap;
} DirDecode;

static void
dir_page(void *ctx, BlockNumber blk, const char *pg)
{
	DirDecode  *d = ctx;

	if (d->pages == NULL)
		return;
	if (d->np == d->cap)
		d->pages = repalloc(d->pages, (d->cap *= 2) * sizeof(BlockNumber));
	d->pages[d->np++] = blk;
}

static bool
dir_stop(void *ctx)
{
	const DirDecode *d = ctx;

	return d->tid != 0 && d->rb->n > d->start_n;
}

static void
dir_batch(void *ctx, const SiftL0BatchHeader *b)
{
	DirDecode  *d = ctx;

	if (dir_stop(d))
		return;
	sift_l0_decode_batch_cols(d->rel, d->rb, d->spec, b, d->tid, d->want_cols);
}

static void
read_dir_batches(Relation rel, uint64 part_id, BlockNumber anchor, SiftRowBuf *rb, const SiftPartSpec *spec, uint64 tid, const bool *want_cols, BlockNumber **pages, int *npages)
{
	SiftHrefIo	h;
	DirDecode	d = {.rel = rel,.rb = rb,.spec = spec,.want_cols = want_cols,.tid = tid,.start_n = rb->n,.pages = pages != NULL ? palloc(SIFT_L0_SHARD_ABS_MAX * sizeof(BlockNumber)) : NULL,.cap = SIFT_L0_SHARD_ABS_MAX};
	SiftL0ScanVisitor v = {.batch = dir_batch,.page = dir_page,.stop = dir_stop,.ctx = &d};

	sift_href_io_init(&h, rel, (uint32) part_id);
	sift_l0_scan(&h.io, anchor, &v, true);
	if (pages != NULL)
		*pages = d.pages;
	if (npages != NULL)
		*npages = d.np;
}

const SiftL0BatchHeader *
sift_l0_page_batch_at(Relation rel, BlockNumber blk, int i, const char *data, uint32 used, uint32 off)
{
	const SiftL0BatchHeader *b = (const SiftL0BatchHeader *) (data + off);
	bool		compact;

	if (off + SIFT_L0_COMPACT_HDR > used)
		SIFT_CORRUPT(rel, "Block %u: batch %d of the slab is outside the page.", blk, i);
	compact = (b->flags & SIFT_L0_BATCH_ROW_COMPACT) != 0;
	if (b->bytes % 8 != 0 || b->bytes > used - off || b->bytes <= (compact ? SIFT_L0_COMPACT_HDR : sizeof(SiftL0BatchHeader)))
		SIFT_CORRUPT(rel, "Block %u: batch %d of the slab is outside the page.", blk, i);
	return b;
}

static void
read_batches(Relation rel, uint64 part_id, BlockNumber head, SiftRowBuf *rb, const SiftPartSpec *spec, uint64 tid, const bool *want_cols, Buffer first, BlockNumber **pages, int *npages)
{
	int			np = 0,
				cap = SIFT_L0_SLAB_MAX_PAGES;
	int			start_n = rb->n;
	bool		found = false;
	SiftWalk	w = SIFT_WALK_INIT(rel, "the L0 slab chain");

	if (sift_l0_page_is_dir(BufferGetPage(first)))
	{
		UnlockReleaseBuffer(first);
		read_dir_batches(rel, part_id, head, rb, spec, tid, want_cols, pages, npages);
		return;
	}
	check_slab(rel, first, (uint32) part_id);
	if (pages != NULL)
		*pages = palloc(cap * sizeof(BlockNumber));
	for (BlockNumber blk = head; sift_walk_on(&w, blk);)
	{
		Buffer		buf = blk == head ? first : lock_slab(rel, blk, (uint32) part_id, BUFFER_LOCK_SHARE);
		Page		pg = BufferGetPage(buf);
		uint32		used = SiftPageGetUsed(pg),
					off = sizeof(SiftL0SlabPageData);

		for (int i = 0; i < SL(pg)->nbatches; i++)
		{
			const SiftL0BatchHeader *b = sift_l0_page_batch_at(rel, blk, i, SiftPageGetData(pg), used, off);

			sift_l0_decode_batch_cols(rel, rb, spec, b, tid, want_cols);
			off += b->bytes;
			if (tid != 0 && rb->n > start_n)
			{
				found = true;
				break;
			}
		}
		if (pages != NULL)
		{
			if (np == cap)
				*pages = repalloc(*pages, (cap *= 2) * sizeof(BlockNumber));
			(*pages)[np] = blk;
		}
		np++;
		blk = SL(pg)->next_blk;
		UnlockReleaseBuffer(buf);
		if (found)
			break;
	}
	if (npages != NULL)
		*npages = np;
}

typedef struct SlabTidBounds
{
	Relation	rel;
	const SiftPartSpec *spec;
	SiftChainStamp stamp;
	uint64		tid_min;
	uint64		tid_max;
} SlabTidBounds;

static void
bounds_page(void *ctx, BlockNumber blk, const char *pg)
{
	SlabTidBounds *st = ctx;
	const SiftL0SlabPageData *sl = SL(pg);

	st->stamp.lsn += PageGetLSN((Page) pg);
	st->stamp.pages++;
	if (SiftPageGetOpaque((Page) pg)->type != SIFT_PT_L0_SLAB || sift_l0_page_is_dir(pg))
		return;
	st->stamp.count += sl->page_rows;
	if (!FullTransactionIdIsValid(st->stamp.max_xid) || FullTransactionIdFollows(sl->max_xid, st->stamp.max_xid))
		st->stamp.max_xid = sl->max_xid;
}

static void
bounds_batch(void *ctx, const SiftL0BatchHeader *b)
{
	SlabTidBounds *st = ctx;

	sift_l0_batch_tid_bounds(st->rel, b, st->spec, &st->tid_min, &st->tid_max);
}

static void
bounds_refs(void *ctx, const SiftL0HeapRef *refs, uint32 n)
{
	SlabTidBounds *st = ctx;

	for (uint32 i = 0; i < n; i++)
	{
		uint64		tid = sift_f2_tid(&refs[i].ctid);

		st->tid_min = Min(st->tid_min, tid);
		st->tid_max = Max(st->tid_max, tid);
	}
}

void
sift_l0_slab_tid_bounds(Relation rel, uint64 part_id, BlockNumber head, const SiftPartSpec *spec, SiftChainStamp *stamp, uint64 *tid_min, uint64 *tid_max)
{
	Buffer		first = sift_blk_read(rel, head, BUFFER_LOCK_SHARE);
	Page		page = BufferGetPage(first);
	SlabTidBounds st = {.rel = rel,.spec = spec,.tid_min = UINT64_MAX,.tid_max = 0};
	SiftWalk	w = SIFT_WALK_INIT(rel, "the L0 slab chain");

	if (sift_l0_page_is_dir(page))
	{
		SiftHrefIo	h;
		SiftL0ScanVisitor v = {.batch = bounds_batch,.refs = bounds_refs,.page = bounds_page,.ctx = &st};

		UnlockReleaseBuffer(first);
		sift_href_io_init(&h, rel, (uint32) part_id);
		sift_l0_scan(&h.io, head, &v, true);
	}
	else if (sift_l0_href_is(page))
	{
		for (BlockNumber blk = head; sift_walk_on(&w, blk);)
		{
			Buffer		buf = blk == head ? first : sift_blk_read(rel, blk, BUFFER_LOCK_SHARE);
			const char *pg = (const char *) BufferGetPage(buf);
			const SiftL0SlabPageData *sl = SL(pg);

			sift_page_expect(rel, (Page) pg, blk, SIFT_PT_L0_SLAB, 0, (uint32) part_id);
			if (sl->magic != SIFT_L0_SLAB_MAGIC || sl->page_rows > SIFT_L0_HEAPREF_CAP)
				SIFT_CORRUPT(rel, "Block %u: the reference page of partition %u holds %u references.", blk, (uint32) part_id, sl->page_rows);
			if (!sift_l0_slab_sum_ok((Page) pg, false))
				SIFT_CORRUPT(rel, "Block %u: the reference page of partition %u fails its checksum.", blk, (uint32) part_id);
			bounds_page(&st, blk, pg);
			bounds_refs(&st, SIFT_L0_HREF_PTR(pg), sl->page_rows);
			blk = sl->next_blk;
			UnlockReleaseBuffer(buf);
		}
	}
	else
	{
		check_slab(rel, first, (uint32) part_id);
		for (BlockNumber blk = head; sift_walk_on(&w, blk);)
		{
			Buffer		buf = blk == head ? first : lock_slab(rel, blk, (uint32) part_id, BUFFER_LOCK_SHARE);
			Page		pg = BufferGetPage(buf);
			uint32		used = SiftPageGetUsed(pg),
						off = sizeof(SiftL0SlabPageData);

			bounds_page(&st, blk, (const char *) pg);
			for (int i = 0; i < SL(pg)->nbatches; i++)
			{
				const SiftL0BatchHeader *b = sift_l0_page_batch_at(rel, blk, i, SiftPageGetData(pg), used, off);

				sift_l0_batch_tid_bounds(rel, b, spec, &st.tid_min, &st.tid_max);
				off += b->bytes;
			}
			blk = SL(pg)->next_blk;
			UnlockReleaseBuffer(buf);
		}
	}
	if (stamp != NULL)
		*stamp = st.stamp;
	*tid_min = st.tid_min;
	*tid_max = st.tid_max;
}

static bool
read_slab(Relation rel, uint64 part_id, BlockNumber head, SiftRowBuf *rb, const SiftPartSpec *spec, Snapshot snap, uint64 tid, const bool *want_cols, BlockNumber **pages, int *npages)
{
	Buffer first = sift_blk_read(rel, head, BUFFER_LOCK_SHARE);
	Page page = BufferGetPage(first);
	bool href = sift_l0_page_is_dir(page) ? (SIFT_L0_DIR(page)->dir_flags & SIFT_L0_DIR_HEAPREF) != 0 : sift_l0_href_is(page);

	if (href)
	{
		UnlockReleaseBuffer(first);
		sift_l0_href_read(rel, part_id, head, rb, snap, want_cols, pages, npages);
	}
	else
		read_batches(rel, part_id, head, rb, spec, tid, want_cols, first, pages, npages);
	return href;
}

bool
sift_l0_slab_read(Relation rel, uint64 part_id, BlockNumber head, SiftRowBuf *rb, const SiftPartSpec *spec, Snapshot snap, BlockNumber **pages, int *npages)
{ return read_slab(rel, part_id, head, rb, spec, snap, 0, NULL, pages, npages); }
bool
sift_l0_slab_read_cols(Relation rel, uint64 part_id, BlockNumber head, SiftRowBuf *rb, const SiftPartSpec *spec, Snapshot snap, const bool *want_cols)
{ return read_slab(rel, part_id, head, rb, spec, snap, 0, want_cols, NULL, NULL); }
bool
sift_l0_slab_read_tid(Relation rel, uint64 part_id, BlockNumber head, SiftRowBuf *rb, const SiftPartSpec *spec, Snapshot snap, uint64 tid)
{ return read_slab(rel, part_id, head, rb, spec, snap, tid, NULL, NULL, NULL); }

bool
sift_l0_slab_write_part(Relation rel, uint64 part_id, const SiftPartSpec *spec, SiftRowBuf *rb, SiftPartDesc *d, const SiftPartAdmission *admission)
{
	SiftCompressTier tier = rb->n >= SIFT_L0_TO_L1_DIRECT_ROWS ? SIFT_TIER_WARM_L1 : SIFT_TIER_HOT_L0;
	SiftColIn  *cols;
	SiftRows	r;

	if (rb->n == 0)
	{
		d->header_blk = InvalidBlockNumber;
		if (admission != NULL && !sift_part_admission_accept(rel, admission, 0))
			return false;
	}
	else
	{
		cols = palloc(Max(spec->ncols, 1) * sizeof(SiftColIn));
		sift_rowbuf_sort(rb, spec);
		sift_rowbuf_cluster(rb, spec, tier);
		r = sift_rowbuf_rows(rb, cols, spec);
		r.admission = admission;
		*d = sift_part_write_rows(rel, (uint32) part_id, admission == NULL ? sift_manifest_new_gen(rel, 1) : 0, tier == SIFT_TIER_WARM_L1 ? 1 : 0, tier, &r);
		if (!BlockNumberIsValid(d->header_blk))
			return false;
		SIFT_L0_NOTE_IF(tier == SIFT_TIER_WARM_L1, SIFT_L0_EV_DIRECT_L1);
	}
	if (rb->dropped_refs)
	{
		FullTransactionId horizon = sift_horizon(rel);

		FullTransactionIdRetreat(&horizon);
		(void) sift_wal_snapshot_conflict(rel, InvalidBlockNumber, horizon);
	}
	return true;
}
bool
sift_l0_slab_publish(Relation rel, uint64 part_id, const uint8 *key_lo, const SiftPartSpec *spec, SiftRowBuf *rb, const BlockNumber *pages, int npages, const uint64 *started)
{
	SiftExtent *rel_ext = palloc(Max(npages, 1) * sizeof(SiftExtent));
	SiftPartDesc d = {0};
	volatile int written = 0;
	volatile bool committed = false;
	bool		admitted;
	const SiftPartAdmission admission = {.started = started != NULL ? *started : 0};
	SiftManifestEdit e = {.part_id = part_id,.key_lo = key_lo,.set_l0_slab = true,.new_l0_slab_blk = InvalidBlockNumber,.add_parts = &d,.key_sig = sift_f2_spec_key_sig(spec),.committed = &committed};
	MemoryContext old_cx = CurrentMemoryContext;
	for (int i = 0; i < npages; i++)
		rel_ext[i] = (SiftExtent) {pages[i], 1};
	e.release = rel_ext, e.nrelease = npages;
	PG_TRY();
	{
		admitted = sift_l0_slab_write_part(rel, part_id, spec, rb, &d, started != NULL ? &admission : NULL);
		if (admitted) { e.nadd = written = BlockNumberIsValid(d.header_blk); sift_manifest_commit(rel, &e); written = 0; }
	}
	PG_CATCH();
	{
		ErrorData  *edata;
		MemoryContextSwitchTo(old_cx);
		edata = CopyErrorData();
		FlushErrorState();
		HOLD_INTERRUPTS();
		if (written > 0 && !committed)
			sift_compact_release_outputs_quiet(rel, part_id, &d, written);
		else if (written == 0)
			sift_fsm_note_orphans(&rel->rd_locator);
		RESUME_INTERRUPTS();
		sift_error_rethrow(edata);
	}
	PG_END_TRY();
	pfree(rel_ext);
	if (admitted && BlockNumberIsValid(d.header_blk))
		sift_col_plan_synopsis_refresh(rel, rel->rd_rel->relkind != RELKIND_INDEX, true),
			sift_derived_request_for_base_part(rel, d.level > 0 ? SIFT_BASE_COMPRESSED : SIFT_BASE_L0_PUBLISHED, 0);
	return admitted;
}
