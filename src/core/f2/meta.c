/*
 * core/meta.c - the checksum, the page layout of format 2 and the open of its metapage (core/meta.h).
 */
#include "core/host.h"
#include "core/progress.h"

#include "port/pg_crc32c.h"

#include "access/xlog.h"
#include "access/xloginsert.h"
#include "miscadmin.h"
#include "storage/buf_internals.h"
#include "storage/spin.h"

#include "core/shm/dsmreg.h"
#include "col/f2/meta.h"
#include "core/extlock.h"
#include "core/f2/manifest/manifest.h"
#include "core/maint/pacer.h"
#include "core/maint/sched.h"
#include "core/f2/meta.h"
#include "core/page_io.h"
#include "core/ring.h"
#include "core/sift.h"

uint32
sift_crc32c(const void *data, Size len)
{
	pg_crc32c	crc;

	INIT_CRC32C(crc);
	COMP_CRC32C(crc, data, len);
	FIN_CRC32C(crc);
	return crc;
}

void
sift_page_init_part(Page page, SiftPageType type, uint64 gen, uint32 part_id)
{
	sift_page_init(page, type, gen);
	SiftPageGetOpaque(page)->part_id = part_id;
}

static uint32
page_payload_crc(const Page page)
{
	const PageHeaderData *h = (const PageHeaderData *) page;
	pg_crc32c	crc;

	INIT_CRC32C(crc);
	COMP_CRC32C(crc, SiftPageGetData(page) + SIFT_PAGE_CRC_FROM, SiftPageGetUsed(page) - SIFT_PAGE_CRC_FROM);
	COMP_CRC32C(crc, page + h->pd_upper, h->pd_special - h->pd_upper);
	FIN_CRC32C(crc);
	return crc;
}

void
sift_page_seal(Page page)
{
	uint32	   *crc = (uint32 *) (SiftPageGetData(page) + SIFT_PAGE_CRC_OFF);

	*crc = page_payload_crc(page);
}

bool
sift_page_sum_ok(const Page page)
{
	const uint32 *crc = (const uint32 *) (SiftPageGetData(page) + SIFT_PAGE_CRC_OFF);

	return SiftPageGetUsed(page) >= SIFT_PAGE_CRC_FROM &&
		*crc == page_payload_crc(page);
}

Buffer
sift_blk_pin(Relation rel, BlockNumber blk)
{
	if (blk == InvalidBlockNumber)
		SIFT_CORRUPT(rel, "A link names the invalid block number %u.", blk);
	sift_progress_requests(1);
	Buffer		buf = ReadBufferExtended(rel, MAIN_FORKNUM, blk, RBM_NORMAL, sift_maint_ring);

	sift_progress_page();
	return buf;
}

Buffer
sift_blk_read(Relation rel, BlockNumber blk, int lockmode)
{
	Buffer		buf = sift_blk_pin(rel, blk);

	LockBuffer(buf, lockmode);
	return buf;
}

Buffer
sift_blk_new(Relation rel, BlockNumber blk)
{
	Buffer		buf;

	if (blk < sift_main_nblocks(rel))
	{
		buf = ReadBufferExtended(rel, MAIN_FORKNUM, blk, RBM_ZERO_AND_LOCK, sift_maint_ring);
		return buf;
	}
	return sift_extend_zeroed_to(rel, blk + 1);
}

static BlockNumber
blk_last(const BlockNumber *blks, int n)
{
	BlockNumber last = 0;

	for (int i = 0; i < n; i++)
		last = Max(last, blks[i]);
	return last;
}

bool
sift_blk_covered(Relation rel, const BlockNumber *blks, int n)
{
	return n == 0 || blk_last(blks, n) < sift_main_nblocks(rel);
}

void
sift_blk_cover(Relation rel, const BlockNumber *blks, int n)
{
	if (!sift_blk_covered(rel, blks, n))
		UnlockReleaseBuffer(sift_extend_zeroed_to(rel, blk_last(blks, n) + 1));
}

void
sift_blk_extend_logged(Relation rel, BlockNumber nblocks)
{
	Buffer		last;

	if (sift_main_nblocks(rel) >= nblocks)
		return;
	last = sift_extend_zeroed_to(rel, nblocks);
	if (RelationNeedsWAL(rel))
	{
		START_CRIT_SECTION();
		MarkBufferDirty(last);
		log_newpage_buffer(last, false);
		END_CRIT_SECTION();
	}
	UnlockReleaseBuffer(last);
}

/* Block 0 locked in share mode when that is free now; the content lock of a buffer is no LWLock in PostgreSQL 19, whose bufmgr.h tries only an exclusive one (ConditionalLockBuffer), which stands in for it */
bool
sift_blk_share_now(Buffer buf)
{
	if (BufferIsLocal(buf))
		return true;
	Assert(!sift_blk_locked_by_me(buf));
#if PG_VERSION_NUM >= 190000
	return ConditionalLockBuffer(buf);
#else
	return LWLockConditionalAcquire(BufferDescriptorGetContentLock(GetBufferDescriptor(buf - 1)), LW_SHARED);
#endif
}

/* Whether this backend holds the content lock of buf: PostgreSQL 19 traps a second lock of it, earlier majors let a nested share lock pass, so the assertions ask on every major */
bool
sift_blk_locked_by_me(Buffer buf)
{
	if (BufferIsLocal(buf))
		return false;
#if PG_VERSION_NUM >= 190000
	return BufferIsLockedByMe(buf);
#else
	return LWLockHeldByMe(BufferDescriptorGetContentLock(GetBufferDescriptor(buf - 1)));
#endif
}

/* What the content lock of buf adds to InterruptHoldoffCount: a shared buffer's holds interrupts off, a local buffer takes no lock */
uint32
sift_blk_holdoff(Buffer buf)
{
	return buf != InvalidBuffer && !BufferIsLocal(buf);
}

/* What the content locks of the buffers of x add to InterruptHoldoffCount */
static uint32
xlog_holdoff(const SiftXlog *x)
{
	uint32		held = 0;

	for (int i = 0; i < x->n; i++)
		held += sift_blk_holdoff(x->buf[i]);
	return held;
}

/* The manifest version on Block 0 when a struct read of this backend holds it or its content lock is free now (false: replay or a writer holds it). Never waited for: the caller may hold the lock of another page, and replay locks Block 0 first */
static bool
meta_version_now(Relation rel, uint64 *version)
{
	Buffer		held = sift_struct_read_meta(rel);
	Buffer		buf;
	bool		got;

	if (held != InvalidBuffer)
	{
		*version = SIFT_COL_META(BufferGetPage(held))->manifest_version;
		return true;
	}
	buf = ReadBufferExtended(rel, MAIN_FORKNUM, SIFT_METAPAGE_BLKNO, RBM_NORMAL, NULL);
	got = sift_blk_share_now(buf);

	if (got)
	{
		*version = SIFT_COL_META(BufferGetPage(buf))->manifest_version;
		LockBuffer(buf, BUFFER_LOCK_UNLOCK);
	}
	ReleaseBuffer(buf);
	return got;
}

/* The blocks that failed on this standby, with their stamp: a client retries on a new session as often as on the same one, so the memory of a failure is the server's */
#define RECYCLED_SEEN	1024

typedef struct RecycledSeen
{
	RelFileLocator file;
	BlockNumber blk;
	uint64		stamp;
} RecycledSeen;

typedef struct RecycledShm
{
	slock_t		lock;
	SiftRing	next;
	RecycledSeen seen[RECYCLED_SEEN];
} RecycledShm;

static void
recycled_init(SIFT_DSM_INIT_ARGS)
{
	RecycledShm *r = ptr;

	memset(r, 0, sizeof(*r));
	SpinLockInit(&r->lock);
}

static RecycledShm *recycled;

/* On a standby, the table of the blocks that failed, mapped while no page is locked: a reader locks Block 0 before any other page, a parallel worker that locks none opens the store of the relation first, and a block fails under the lock of its page */
void
sift_standby_recycled_attach(void)
{
	static bool tried;

	if (tried || !RecoveryInProgress())
		return;
	tried = true;
	recycled = sift_dsm_try("sift_standby_recycled", sizeof(RecycledShm), recycled_init);
}

/* Whether the block failed with this stamp before (and it is remembered now); false where the server has no room for the table: a retry, as before the table */
static bool
failed_before(Relation rel, BlockNumber blk, uint64 stamp)
{
	RecycledShm *r = recycled;
	bool		seen = false;

	if (r == NULL)
		return false;
	SpinLockAcquire(&r->lock);
	for (int i = 0; i < RECYCLED_SEEN && !seen; i++)
		seen = RelFileLocatorEquals(r->seen[i].file, rel->rd_locator) && r->seen[i].blk == blk && r->seen[i].stamp == stamp;
	if (!seen)
		r->seen[SIFT_RING_SLOT(r->next, RECYCLED_SEEN)] = (RecycledSeen) {rel->rd_locator, blk, stamp};
	SpinLockRelease(&r->lock);
	return seen;
}

/*
 * A standby replays the primary's records while a scan reads: a block the scan's manifest names may be recycled (or cut off) by a record replayed since, and then it holds another
 * page, or none. That is a retry, not damage. A reader that knows its manifest version retries when the version on Block 0 moved since, and reports damage when it did not. One that
 * does not know it, or finds Block 0 locked by replay, retries the first time a block fails with a stamp (its page LSN, or the anchor of a chain that failed to read): the same block
 * failing again with the same stamp was not rewritten by replay in between, and is damage.
 */
bool
sift_standby_recycled(Relation rel, BlockNumber blk, uint64 stamp, uint64 snap_manifest_ver)
{
	uint64		now;

	if (!RecoveryInProgress())
		return false;
	if (snap_manifest_ver != 0 && meta_version_now(rel, &now))
		return now != snap_manifest_ver;
	return !failed_before(rel, blk, stamp);
}

static void
standby_retry(Relation rel, Page page, BlockNumber blk, SiftPageType type, uint64 gen, uint64 snap_manifest_ver)
{
	if (sift_standby_recycled(rel, blk, PageGetLSN(page), snap_manifest_ver))
		ereport(ERROR,
				(errcode(ERRCODE_T_R_SERIALIZATION_FAILURE),
				 errmsg("sift index \"%s\": a page was recycled during the scan, retry", RelationGetRelationName(rel)),
				 errdetail("Block %u, expected page type %d generation %llu; manifest %llu.", blk, (int) type, (unsigned long long) gen, (unsigned long long) snap_manifest_ver),
				 errhint("Set hot_standby_feedback = on, or keep sift.standby_conflicts on at the primary.")));
}

/* The pages a reader cannot name the generation of, which every writer stamps with one from the counter of the metapage: a page that holds none was never written as one of these */
static bool
page_is_recycled_by_gen(SiftPageType type)
{
	return type == SIFT_PT_PARTDIR || type == SIFT_PT_L0_SLAB || type == SIFT_PT_PEND_DEL ||
		type == SIFT_PT_COL_DELTA || type == SIFT_PT_COL_DELTA_DIR || type == SIFT_PT_PART_TAIL;
}

void
sift_page_expect_snap(Relation rel, Page page, BlockNumber blk, SiftPageType type, uint64 gen, uint32 part_id, uint64 snap_manifest_ver)
{
	const SiftPageOpaqueData *o;

	if (!sift_page_layout_ok(page))
	{
		standby_retry(rel, page, blk, type, gen, snap_manifest_ver);
		SIFT_CORRUPT(rel, "Block %u has an invalid page layout.", blk);
	}
	o = SiftPageGetOpaque(page);
	if (o->type != type || (part_id != SIFT_PART_ID_ANY && o->part_id != part_id) || (gen != 0 && o->gen != gen) || (gen == 0 && o->gen == 0 && page_is_recycled_by_gen(type)) || o->flags != 0)
	{
		standby_retry(rel, page, blk, type, gen, snap_manifest_ver);
		SIFT_CORRUPT(rel, "Block %u: expected page type %d of partition %u, found type %d of partition %u generation %llu.",
					 blk, type, part_id, o->type, o->part_id, (unsigned long long) o->gen);
	}
}

void
sift_page_expect(Relation rel, Page page, BlockNumber blk, SiftPageType type, uint64 gen, uint32 part_id)
{
	sift_page_expect_snap(rel, page, blk, type, gen, part_id, 0);
}

static bool
rel_is_table(Relation rel)
{
	return rel->rd_rel->relkind == RELKIND_RELATION || rel->rd_rel->relkind == RELKIND_MATVIEW;
}

static const char *
rebuild_hint(Relation rel)
{
	return rel_is_table(rel) ? "Rebuild the table with VACUUM FULL or dump and reload it before upgrading."
		: psprintf("Run REINDEX INDEX %s to rebuild it in format major %u.", sift_index_ident(rel), SIFT_FORMAT2_MAJOR);
}

static void
refuse_other_major(Relation rel, const SiftMetaCommon *hdr)
{
	ereport(ERROR,
			(errcode(ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE),
			 errmsg("%s \"%s\" uses on-disk format major %u.%u, but this pg_sift requires format major %u",
					rel_is_table(rel) ? "sift_table" : "sift index", RelationGetRelationName(rel),
					hdr->format_major, hdr->format_minor, SIFT_FORMAT2_MAJOR),
			 errhint("%s", rebuild_hint(rel))));
}

static void
refuse_old_layout(Relation rel, const SiftMetaCommon *hdr, Size min_size)
{
	ereport(ERROR,
			(errcode(ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE),
			 errmsg("%s \"%s\" has a metapage of %u bytes, written by a pre-release layout of format major %u; this pg_sift needs %zu bytes",
					rel_is_table(rel) ? "sift_table" : "sift index", RelationGetRelationName(rel), hdr->struct_size, SIFT_FORMAT2_MAJOR, min_size),
			 errhint("%s", rebuild_hint(rel))));
}

static void
sift_meta_check_compat(Relation rel, const SiftMetaCommon *hdr, uint64 known_compat, bool for_write)
{
	if ((hdr->compat_flags & ~known_compat) != 0)
		ereport(ERROR,
				(errcode(ERRCODE_FEATURE_NOT_SUPPORTED),
				 errmsg("sift index \"%s\" needs features this pg_sift does not have", RelationGetRelationName(rel)),
				 errdetail("Required feature bits 0x%llx are unknown.", (unsigned long long) (hdr->compat_flags & ~known_compat)),
				 errhint("Install the pg_sift release that wrote the index.")));
	if (for_write && (hdr->ro_compat_flags & ~SIFT_KNOWN_ROCOMPAT_MASK) != 0)
		ereport(ERROR,
				(errcode(ERRCODE_FEATURE_NOT_SUPPORTED),
				 errmsg("sift index \"%s\" can be read but not written by this pg_sift", RelationGetRelationName(rel)),
				 errdetail("Write-protected feature bits 0x%llx are unknown.", (unsigned long long) (hdr->ro_compat_flags & ~SIFT_KNOWN_ROCOMPAT_MASK)),
				 errhint("Install the pg_sift release that wrote the index.")));
}

#ifdef SIFT_TESTING
#include "fmgr.h"

#include "access/genam.h"

#include "core/catname.h"

PG_FUNCTION_INFO_V1(sift_test_f2_require_compat);

Datum
sift_test_f2_require_compat(PG_FUNCTION_ARGS)
{
	Relation	rel = index_open(sift_rel_must_exist(PG_GETARG_OID(0)), AccessShareLock);
	const uint64 known_compat = PG_GETARG_INT64(1);
	SiftColMetaPageData meta = sift_col_meta_read(rel);

	sift_meta_check_compat(rel, &meta.common, known_compat, false);
	index_close(rel, AccessShareLock);
	PG_RETURN_VOID();
}
#endif

const SiftMetaCommon *
sift_store_open_meta(Relation rel, Page page, SiftAmKind am, Size min_size, bool for_write)
{
	const SiftMetaCommon *hdr = (const SiftMetaCommon *) SiftPageGetData(page);

	if (!sift_page_layout_ok(page) || SiftPageGetOpaque(page)->type != SIFT_PT_META || SiftPageGetUsed(page) < offsetof(SiftMetaCommon, struct_size))
		SIFT_CORRUPT(rel, "Block %u is not a metapage.", SIFT_METAPAGE_BLKNO);
	if (hdr->magic != SIFT_MAGIC)
		SIFT_CORRUPT(rel, "The metapage magic 0x%08x does not match 0x%08x.", hdr->magic, SIFT_MAGIC);
	if (hdr->format_major != SIFT_FORMAT2_MAJOR)
		refuse_other_major(rel, hdr);
	if (hdr->format_minor > SIFT_FORMAT2_MINOR)
		ereport(ERROR,
				(errcode(ERRCODE_FEATURE_NOT_SUPPORTED),
				 errmsg("%s \"%s\" uses on-disk format %u.%u, but this pg_sift reads up to %u.%u",
						rel_is_table(rel) ? "sift_table" : "sift index", RelationGetRelationName(rel),
						hdr->format_major, hdr->format_minor, SIFT_FORMAT2_MAJOR, SIFT_FORMAT2_MINOR),
				 errhint("Install the pg_sift release that wrote the relation.")));
	if (hdr->am_kind != am)
		SIFT_CORRUPT(rel, "The metapage is of access method %u, not %u.", hdr->am_kind, am);
	if (SiftPageGetUsed(page) != hdr->struct_size || hdr->struct_size < sizeof(SiftMetaCommon))
		SIFT_CORRUPT(rel, "The metapage holds %u bytes in a struct of %u bytes.", SiftPageGetUsed(page), hdr->struct_size);
	if (hdr->crc32c != sift_crc32c((const char *) hdr + SIFT_META_CRC_FROM, hdr->struct_size - SIFT_META_CRC_FROM))
		SIFT_CORRUPT(rel, "The metapage checksum does not match its bytes.");
	if (hdr->struct_size < min_size)
		refuse_old_layout(rel, hdr, min_size);
	sift_meta_check_compat(rel, hdr, SIFT_KNOWN_COMPAT_MASK, for_write);
	return hdr;
}

void
sift_meta_seal(Page page, Size struct_size)
{
	SiftMetaCommon *hdr = (SiftMetaCommon *) SiftPageGetData(page);

	hdr->struct_size = struct_size;
	SiftPageSetUsed(page, struct_size);
	hdr->crc32c = sift_crc32c((const char *) hdr + SIFT_META_CRC_FROM, struct_size - SIFT_META_CRC_FROM);
}

static Relation tracked_metadata;

Relation
sift_f2_track_metadata(Relation rel)
{
	Relation	prev = tracked_metadata;

	tracked_metadata = rel;
	return prev;
}

void
sift_xlog_done(SiftXlog *x)
{
	sift_xlog_finish(x);
	if (tracked_metadata != NULL && tracked_metadata == x->index)
		sift_maint_written((uint64) x->n * BLCKSZ);
	sift_xlog_release(x);
}

void
sift_xlog_catch_release(SiftXlog *x, uint32 holdoff, Buffer extra)
{
	InterruptHoldoffCount = Max(InterruptHoldoffCount, holdoff + xlog_holdoff(x) + sift_blk_holdoff(extra));
	sift_xlog_abort_release(x);
	if (extra != InvalidBuffer)
		UnlockReleaseBuffer(extra);
}

void
sift_newlog_end(SiftNewPageLog *l)
{
	if (l->x.n == 0)
		return;
	sift_xlog_done(&l->x);
	l->x.n = 0;
}

Page
sift_newlog_page(SiftNewPageLog *l, BlockNumber blk)
{
	if (l->x.n == MAX_GENERIC_XLOG_PAGES)
		sift_newlog_end(l);
	if (l->x.n == 0)
		l->x = sift_xlog_start(l->index);
	return sift_xlog_register(&l->x, sift_blk_new(l->index, blk), GENERIC_XLOG_FULL_IMAGE);
}
