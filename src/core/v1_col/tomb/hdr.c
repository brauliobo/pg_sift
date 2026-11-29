/*
 * core/v1_col/tomb/hdr.c - the header page of the tombstone log (core/v1_col/tomb/tomb.h): the record of its completeness, the record of its key journal, and the format of its segment.
 */
#include "postgres.h"

#include "access/generic_xlog.h"
#include "access/transam.h"
#include "access/xlog.h"
#include "storage/bufmgr.h"
#include "storage/lmgr.h"
#include "utils/rel.h"

#include "core/v1_col/tomb/int.h"
#include "core/damage.h"

#define corrupt(rel, ...) \
	SIFT_DAMAGE_DATA(rel, errmsg("relation \"%s\" has a corrupted tombstone log", RelationGetRelationName(rel)), errdetail(__VA_ARGS__))

/* The directory and snapshot protect the header. A table reader on the primary needs only its atomic append count. */
bool
tomb_table_count(Relation rel, const SiftSegEntry *e, const SiftTombLog *t, uint64 *n)
{
#ifdef PG_HAVE_8BYTE_SINGLE_COPY_ATOMICITY
	Buffer		buf;

	StaticAssertDecl((SIFT_PAGE_DATA_OFFSET + MAXALIGN(sizeof(SiftWbufHeaderData)) + offsetof(SiftTombHdr, nentries)) % 8 == 0,
					 "the tombstone append count must be aligned");
	if (e->kind != SIFT_SEG_WBUF_OPEN || e->header_blk != t->hdr || !BlockNumberIsValid(t->last) || RecoveryInProgress())
		return false;
	buf = ReadBuffer(rel, e->header_blk);
	pg_read_barrier();
	sift_store_check_page(rel, buf, SIFT_PT_WBUFHEADER, e->gen);
	*n = __atomic_load_n(&SIFT_TOMB_HDR(BufferGetPage(buf))->nentries, __ATOMIC_ACQUIRE);
	ReleaseBuffer(buf);
	return true;
#else
	return false;
#endif
}

void
tomb_read_page(Relation rel, uint64 gen, BlockNumber blk, uint32 from,
			   bool published, uint64 remaining, SiftTombPageRead *read)
{
	Buffer		buf = published ? ReadBuffer(rel, blk) : sift_lane_read_locked(rel, blk, BUFFER_LOCK_SHARE);
	Page		page = BufferGetPage(buf);
	const SiftTombPage *tp = SIFT_TOMB_PAGE(page);

	sift_store_check_page(rel, buf, SIFT_PT_WBUFDATA, gen);
	read->nent = __atomic_load_n(&tp->nent, __ATOMIC_RELAXED);
	if (read->nent > SIFT_TOMB_CAP || from > read->nent)
		corrupt(rel, "Tombstone page %u lists %u entries, %u fit.", blk, read->nent, (uint32) SIFT_TOMB_CAP);
	/* The acquired header count publishes both the entries and any links needed to reach them. */
	if (published && read->nent - from >= remaining)
	{
		read->nent = from + remaining;
		read->next = InvalidBlockNumber;
	}
	else
	{
		read->next = tp->next;
		if (published && !BlockNumberIsValid(read->next))
			corrupt(rel, "Tombstone log ends before its published entry count.");
	}
	memcpy(read->entries, SIFT_TOMB_ENTS(page) + from, (read->nent - from) * sizeof(SiftTomb));
	if (!published)
		LockBuffer(buf, BUFFER_LOCK_UNLOCK);
	ReleaseBuffer(buf);
}

/* The completeness the record says is the same; VACUUM freezing the transaction that made the log complete says nothing new */
static bool
chan_same(const SiftTombChan *old, const SiftTombChan *new)
{
	return old->flags == new->flags && old->witness[0] == new->witness[0] && old->witness[1] == new->witness[1] &&
		(old->base_xid == new->base_xid || new->base_xid == FrozenTransactionId);
}

/*
 * The journal vouches for the horizons from the transaction that changed the completeness of the log on: what the log did not hear before is not in the journal either, so a
 * stamp older than that is not vouched (the next transaction id is above the transaction that makes the change).
 */
void
sift_tomb_set_chan(Relation rel, SiftTombLog *t, const SiftTombChan *c)
{
	const SiftSegEntry *e;
	Buffer		hbuf;
	SiftPageEdit ed;
	bool		trim;

	LockPage(rel, SIFT_TOMB_LOCK_BLKNO, ShareLock);
	sift_dir_reload(rel, t->dir, t->cxt);
	if ((e = sift_tomb_find_seg(*t->dir)) == NULL)
		corrupt(rel, "There is no tombstone segment.");
	hbuf = sift_lane_read_locked(rel, e->header_blk, BUFFER_LOCK_EXCLUSIVE);
	trim = SiftPageGetUsed(BufferGetPage(hbuf)) >= MAXALIGN(sizeof(SiftWbufHeaderData)) + sizeof(SiftTombHdr) && SIFT_TOMB_HDR(BufferGetPage(hbuf))->keys.lineage != 0 &&
		!chan_same(&SIFT_TOMB_HDR(BufferGetPage(hbuf))->chan, c);
	sift_page_edit_begin(&ed, hbuf, SIFT_PAGE_DATA_OFFSET);
	sift_page_edit_extra(&ed, (char *) &SIFT_TOMB_HDR(ed.page)->chan - (char *) ed.page,
						 trim ? sizeof(SiftTombChan) + sizeof(SiftTombKeys) : sizeof(SiftTombChan));
	SIFT_TOMB_HDR(ed.page)->chan = *c;
	if (trim)
		SIFT_TOMB_HDR(ed.page)->keys.trim = ReadNextTransactionId();
	sift_page_edit_end(rel, &ed, 1);
	if (trim)
		t->keys.trim = SIFT_TOMB_HDR(BufferGetPage(hbuf))->keys.trim;
	UnlockReleaseBuffer(hbuf);
	UnlockPage(rel, SIFT_TOMB_LOCK_BLKNO, ShareLock);
	t->chan = *c;
}

void
sift_tomb_set_keys(Relation rel, SiftTombLog *t, const SiftTombKeys *k)
{
	const SiftSegEntry *e;
	Buffer		hbuf;
	SiftPageEdit ed;

	LockPage(rel, SIFT_TOMB_LOCK_BLKNO, ShareLock);
	sift_dir_reload(rel, t->dir, t->cxt);
	if ((e = sift_tomb_find_seg(*t->dir)) == NULL)
		corrupt(rel, "There is no tombstone segment.");
	hbuf = sift_lane_read_locked(rel, e->header_blk, BUFFER_LOCK_EXCLUSIVE);
	if (SiftPageGetUsed(BufferGetPage(hbuf)) < MAXALIGN(sizeof(SiftWbufHeaderData)) + sizeof(SiftTombHdr))
		corrupt(rel, "The tombstone header does not hold a key journal record.");
	sift_page_edit_begin(&ed, hbuf, SIFT_PAGE_DATA_OFFSET);
	sift_page_edit_extra(&ed, (char *) &SIFT_TOMB_HDR(ed.page)->keys - (char *) ed.page, sizeof(SiftTombKeys));
	SIFT_TOMB_HDR(ed.page)->keys = *k;
	sift_page_edit_end(rel, &ed, 1);
	UnlockReleaseBuffer(hbuf);
	UnlockPage(rel, SIFT_TOMB_LOCK_BLKNO, ShareLock);
	t->keys = *k;
	t->keys_cover = true;
}

static void
set_tomb_format(SiftMetaPageData *meta, SiftDirectoryData *dir, Page extra, void *arg)
{
	for (int i = 0; i < dir->nsegs; i++)
		if (sift_tomb_is_seg(&dir->segs[i]))
			dir->segs[i].format = Max(dir->segs[i].format, *(uint8 *) arg);
}

void
sift_tomb_set_format(Relation rel, uint8 format)
{
	sift_dir_update(rel, &(SiftDirChange) {.fn = set_tomb_format,.arg = &format,.extra = InvalidBuffer});
}

bool
sift_tomb_peek_keys(Relation rel, const SiftDirSnapshot *dir, SiftTombKeys *k, uint64 *nentries)
{
	const SiftSegEntry *e = sift_tomb_find_seg(dir);
	Buffer		buf;
	Page		page;
	bool		cover;

	memset(k, 0, sizeof(*k));
	*nentries = 0;
	if (e == NULL)
		return false;
	buf = sift_lane_read_locked(rel, e->header_blk, BUFFER_LOCK_SHARE);
	sift_store_check_page(rel, buf, SIFT_PT_WBUFHEADER, e->gen);
	page = BufferGetPage(buf);
	cover = SiftPageGetUsed(page) >= MAXALIGN(sizeof(SiftWbufHeaderData)) + sizeof(SiftTombHdr);
	*nentries = SIFT_TOMB_HDR(page)->nentries;
	if (cover)
		*k = SIFT_TOMB_HDR(page)->keys;
	UnlockReleaseBuffer(buf);
	return cover;
}

/* A new empty log segment: its header page names the first data page */
SiftSegEntry
sift_tomb_new_segment(Relation rel, SiftSegKind kind, uint8 format)
{
	uint64		gen = sift_store_new_gen(rel);
	Buffer		hbuf = sift_alloc_page(rel, SIFT_PT_WBUFHEADER, gen);
	Buffer		dbuf = sift_alloc_page(rel, SIFT_PT_WBUFDATA, gen);
	SiftXlog state = sift_xlog_start(rel);
	Page		hp = sift_xlog_register(&state, hbuf, 0);
	Page		dp = sift_xlog_register(&state, dbuf, 0);
	SiftSegEntry e = {.gen = gen,.kind = kind,.flags = SIFT_TBL_SEG_TOMB,.format = format,.header_blk = BufferGetBlockNumber(hbuf)};

	sift_lane_init_header(hp, gen, BufferGetBlockNumber(dbuf), 1);
	SIFT_TOMB_HDR(hp)->magic = SIFT_TOMB_MAGIC;
	SiftPageSetUsed(hp, MAXALIGN(sizeof(SiftWbufHeaderData)) + sizeof(SiftTombHdr));
	sift_lane_init_page(dp, SIFT_TOMB_PAGE_INIT);
	sift_xlog_finish(&state);
	UnlockReleaseBuffer(hbuf);
	UnlockReleaseBuffer(dbuf);
	return e;
}
