/*
 * core/f1/tomb/hdr.c - the header page of the tombstone log (core/f1/tomb/tomb.h): the record of its completeness, the record of its key journal, and the format of its segment.
 */
#include "postgres.h"
#include "miscadmin.h"
#include "core/bounds.h"

#include "access/generic_xlog.h"
#include "access/relation.h"
#include "access/transam.h"
#include "access/xlog.h"
#include "storage/bufmgr.h"
#include "storage/lmgr.h"
#include "utils/rel.h"

#include "core/catname.h"
#include "core/f1/tomb/int.h"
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

uint16
sift_store_meta_minor(Relation index)
{
	Buffer		buf;
	const SiftMetaPageData *meta;
	uint16		minor = 0;

	if (RelationGetNumberOfBlocks(index) == 0)
		return 0;
	buf = sift_lane_read_locked(index, SIFT_METAPAGE_BLKNO, BUFFER_LOCK_SHARE);
	meta = (const SiftMetaPageData *) SiftPageGetData(BufferGetPage(buf));
	if (meta->magic == SIFT_MAGIC && meta->format_major == SIFT_FORMAT_MAJOR)
		minor = meta->format_minor;
	UnlockReleaseBuffer(buf);
	return minor;
}

typedef struct MinorUpgradeArg
{
	uint16		target;
	bool		changed;
} MinorUpgradeArg;

static bool
stamp_minor(SiftMetaPageData *meta, void *arg)
{
	MinorUpgradeArg *a = arg;

	if (meta->format_minor >= a->target)
		return false;
	meta->format_minor = a->target;
	a->changed = true;
	return true;
}

bool
sift_store_meta_upgrade_minor(Relation index, uint16 target_minor)
{
	MinorUpgradeArg a = {.target = target_minor,.changed = false};

	if (RelationGetNumberOfBlocks(index) == 0)
		return false;
	sift_meta_update(index, stamp_minor, &a);
	return a.changed;
}

#ifdef SIFT_TESTING
#include "core/sql/sql.h"

static uint64 pages_read;
static uint64 records_read;
static uint64 pages_skipped;

PG_FUNCTION_INFO_V1(sift_test_journal_work);
Datum
sift_test_journal_work(PG_FUNCTION_ARGS)
{
	Datum values[] = {Int64GetDatum(pages_read), Int64GetDatum(records_read), Int64GetDatum(pages_skipped)};
	bool nulls[lengthof(values)] = {0};

	pages_read = records_read = pages_skipped = 0;
	return sift_result_row(fcinfo, values, nulls);
}

PG_FUNCTION_INFO_V1(sift_test_pjdir_info);
Datum
sift_test_pjdir_info(PG_FUNCTION_ARGS)
{
	Oid			relid = sift_rel_must_exist(PG_GETARG_OID(0));
	Relation	rel = relation_open(relid, AccessShareLock);
	SiftDirSnapshot *dir = sift_dir_read(rel);
	const SiftSegEntry *e = sift_tomb_find_seg(dir);
	uint16		minor = sift_store_meta_minor(rel);
	uint32		magic = 0;
	uint16		ver = 0;
	uint16		nrecs = 0;
	bool		crc_ok = false;

	if (e != NULL)
	{
		Buffer		hb = sift_lane_read_locked(rel, e->header_blk, BUFFER_LOCK_SHARE);
		BlockNumber dir_head = SiftLaneHdr(BufferGetPage(hb))->lanes[SIFT_TOMB_DIR_LANE].head;

		UnlockReleaseBuffer(hb);
		if (BlockNumberIsValid(dir_head))
		{
			Buffer		db = sift_lane_read_locked(rel, dir_head, BUFFER_LOCK_SHARE);
			Page		p = BufferGetPage(db);
			const SiftPairJrnlDirPage *dp = SIFT_PJDIR_PAGE(p);

			magic = dp->magic;
			ver = dp->version;
			nrecs = dp->head.nrecs;
			crc_ok = sift_pjdir_is_v2(p) ? sift_pjdir_crc_ok(p) : true;
			UnlockReleaseBuffer(db);
		}
	}
	relation_close(rel, AccessShareLock);
	{
		Datum		values[] = {
			Int32GetDatum(minor),
			Int32GetDatum((int32) magic),
			Int32GetDatum(ver),
			Int32GetDatum(nrecs),
			BoolGetDatum(crc_ok)
		};
		bool		nulls[lengthof(values)] = {0};

		return sift_result_row(fcinfo, values, nulls);
	}
}

PG_FUNCTION_INFO_V1(sift_test_pjdir_corrupt_crc);
Datum
sift_test_pjdir_corrupt_crc(PG_FUNCTION_ARGS)
{
	Oid			relid = sift_rel_must_exist(PG_GETARG_OID(0));
	Relation	rel = relation_open(relid, AccessExclusiveLock);
	SiftDirSnapshot *dir = sift_dir_read(rel);
	const SiftSegEntry *e = sift_tomb_find_seg(dir);
	bool		flipped = false;

	if (e != NULL)
	{
		Buffer		hb = sift_lane_read_locked(rel, e->header_blk, BUFFER_LOCK_SHARE);
		BlockNumber dir_head = SiftLaneHdr(BufferGetPage(hb))->lanes[SIFT_TOMB_DIR_LANE].head;

		UnlockReleaseBuffer(hb);
		if (BlockNumberIsValid(dir_head))
		{
			Buffer		db = sift_lane_read_locked(rel, dir_head, BUFFER_LOCK_EXCLUSIVE);
			Page		p = BufferGetPage(db);

			if (sift_pjdir_is_v2(p))
			{
				SiftXlog	state = sift_xlog_start(rel);
				Page		dp = sift_xlog_register(&state, db, 0);

				SIFT_PJDIR_V2_PAGE(dp)->crc32c ^= UINT32_C(1);
				sift_xlog_finish(&state);
				flipped = true;
			}
			UnlockReleaseBuffer(db);
		}
	}
	relation_close(rel, AccessExclusiveLock);
	PG_RETURN_BOOL(flipped);
}
#endif

typedef struct JournalPageSlot
{
	uint64		gen;
	PairJournalPageSummaryV1 sum;
} JournalPageSlot;

typedef struct SiftJournalPages
{
	uint64		gen;
	uint64		synced_published;
	BlockNumber dir_blk;
	uint16		dir_pos;
	JournalPageSlot page[512];
} SiftJournalPages;

struct SiftJournalWalk
{
	Relation	rel;
	SiftJournalPages *pages;
	uint64		gen;
	uint64		remaining;
	uint64		tag_bits[SIFT_PJ_TAG_WORDS];
	bool		has_tags;
	TransactionId xmin;
	BlockNumber block;
	BlockNumber dir_blk;
	uint16		dir_pos;
	uint32		ordinal;
	uint32		pos;
	SiftTombPageRead read;
};

static SiftJournalPages *
journal_pages(SiftTombLog *log)
{
	sift_phase_visit(sift_resource_id(col_journal_prune, journal_pages_visits, count));
	if (!log->journal_pages)
	{
		log->journal_pages = MemoryContextAllocZero(log->cxt, sizeof(SiftJournalPages));
		log->journal_pages->dir_blk = InvalidBlockNumber;
	}
	return log->journal_pages;
}

static void
journal_dir_validate(Relation rel, Buffer buf, uint64 gen, BlockNumber blk)
{
	Page		p = BufferGetPage(buf);
	const SiftPairJrnlDirPage *dp = SIFT_PJDIR_PAGE(p);
	bool		v2;
	uint32		init_sz;
	uint32		cap;

	sift_store_check_page(rel, buf, SIFT_PT_WBUFDATA, gen);
	if (SiftPageGetUsed(p) < SIFT_PJDIR_INIT || !(dp->head.flags & SIFT_WBUFPAGE_PJDIR))
		corrupt(rel, "Pair journal directory page %u is damaged.", blk);
	if (dp->magic == SIFT_PJDIR_V2_MAGIC && dp->version == SIFT_PJDIR_V2_VERSION)
		v2 = true;
	else if (dp->magic == SIFT_PJDIR_MAGIC && dp->version == SIFT_PJDIR_VERSION)
		v2 = false;
	else
		corrupt(rel, "Pair journal directory page %u is damaged.", blk);
	init_sz = sift_pjdir_init_bytes(v2);
	cap = sift_pjdir_cap(v2);
	if (SiftPageGetUsed(p) < init_sz || dp->head.nrecs > cap ||
		SiftPageGetUsed(p) < init_sz + dp->head.nrecs * sizeof(PairJournalPageSummaryV1))
		corrupt(rel, "Pair journal directory page %u is damaged.", blk);
	if (v2 && !sift_pjdir_crc_ok(p))
		corrupt(rel, "Pair journal directory page %u has a bad checksum.", blk);
}

static void
journal_pages_store(SiftJournalPages *pages, uint64 gen, const PairJournalPageSummaryV1 *sum)
{
	JournalPageSlot *slot = &pages->page[sum->block % lengthof(pages->page)];

	slot->gen = gen;
	slot->sum = *sum;
}

static void
journal_dir_sync(Relation rel, const SiftTombLog *log, SiftJournalPages *pages)
{
	BlockNumber blk;
	uint32		visited = 0;

	sift_phase_visit(sift_resource_id(col_journal_dir, journal_dir_sync_visits, count));

	if (pages->gen != log->gen)
	{
		pages->gen = log->gen;
		pages->dir_blk = log->dir_head;
		pages->dir_pos = 0;
		pages->synced_published = 0;
	}
	else if (!BlockNumberIsValid(pages->dir_blk) && BlockNumberIsValid(log->dir_head))
	{
		pages->dir_blk = log->dir_head;
		pages->dir_pos = 0;
	}
	if (!BlockNumberIsValid(pages->dir_blk) ||
		(pages->dir_blk == log->dir_tail && pages->synced_published == log->published))
		return;
	blk = pages->dir_blk;
	while (BlockNumberIsValid(blk))
	{
		Buffer		buf = sift_lane_read_locked(rel, blk, BUFFER_LOCK_SHARE);
		const SiftPairJrnlDirPage *dp;
		const PairJournalPageSummaryV1 *ents;
		uint16		nrecs;
		BlockNumber next;

		CHECK_FOR_INTERRUPTS();
		if (++visited > 4096 && visited > RelationGetNumberOfBlocks(rel))
		{
			UnlockReleaseBuffer(buf);
			corrupt(rel, "The pair journal directory chain forms a loop.");
		}
		journal_dir_validate(rel, buf, log->gen, blk);
		dp = SIFT_PJDIR_PAGE(BufferGetPage(buf));
		ents = sift_pjdir_ents(BufferGetPage(buf));
		nrecs = dp->head.nrecs;
		next = dp->head.next;
		for (uint16 i = pages->dir_pos; i < nrecs; i++)
			journal_pages_store(pages, log->gen, &ents[i]);
		UnlockReleaseBuffer(buf);
		if (BlockNumberIsValid(next))
		{
			blk = next;
			pages->dir_blk = next;
			pages->dir_pos = 0;
		}
		else
		{
			pages->dir_blk = blk;
			pages->dir_pos = nrecs;
			break;
		}
	}
	pages->synced_published = log->published;
}

SiftJournalWalk *
sift_journal_begin(Relation rel, SiftTombLog *log, TransactionId xmin, const uint64 *tag_bits, MemoryContext cx)
{
	sift_phase_visit(sift_resource_id(col_journal_prune, journal_begin_visits, count));
	SiftJournalWalk *w = MemoryContextAllocZero(cx, sizeof(*w));

	w->pages = journal_pages(log);
	journal_dir_sync(rel, log, w->pages);
	w->gen = log->gen;
	w->rel = rel;
	w->remaining = log->published;
	w->block = log->head;
	w->dir_blk = log->dir_head;
	w->xmin = xmin;
	if (tag_bits != NULL)
	{
		w->has_tags = true;
		memcpy(w->tag_bits, tag_bits, sizeof(w->tag_bits));
	}
	return w;
}

static PairJournalPageSummaryV1
journal_summary(BlockNumber block, BlockNumber next, const SiftTomb *entries, uint32 n)
{
	sift_phase_visit(sift_resource_id(col_journal_prune, journal_summary_visits, count));
	PairJournalPageSummaryV1 s = {.block = block,.next = next,.nent = (uint16) n};

	for (uint32 i = 0; i < n; i++)
	{
		const SiftTomb *entry = &entries[i];
		uint16		tag = SIFT_TOMB_TAG(entry->flags);

		if (!SIFT_TOMB_IS_JOURNAL(entry->kind))
			continue;
		s.jcount++;
		if (TransactionIdIsNormal(entry->xid))
		{
			if (!TransactionIdIsNormal(s.min_xid))
				s.min_xid = s.max_xid = entry->xid;
			else
			{
				if (TransactionIdPrecedes(entry->xid, s.min_xid))
					s.min_xid = entry->xid;
				if (TransactionIdFollows(entry->xid, s.max_xid))
					s.max_xid = entry->xid;
				if ((uint32) (s.max_xid - s.min_xid) >= (1U << 30))
					s.flags |= SIFT_PJ_SUM_WIDE_XID;
			}
		}
		else
			s.flags |= SIFT_PJ_SUM_WIDE_XID;
		if (tag == 0)
		{
			s.flags |= SIFT_PJ_SUM_UNTAGGED;
			s.tag_bits[0] = s.tag_bits[1] = s.tag_bits[2] = s.tag_bits[3] = PG_UINT64_MAX;
		}
		else if (!(s.flags & SIFT_PJ_SUM_UNTAGGED))
			sift_journal_tag_set(s.tag_bits, tag);
	}
	return s;
}

PairJournalPageSummaryV1
tomb_journal_make_summary(BlockNumber block, BlockNumber next, const SiftTomb *entries, uint32 n)
{
	return journal_summary(block, next, entries, n);
}

void
tomb_journal_dir_init_page(Page page, bool v2)
{
	SiftPairJrnlDirPage *dp;

	sift_lane_init_page(page, sift_pjdir_init_bytes(v2));
	dp = SIFT_PJDIR_PAGE(page);
	dp->head.flags = SIFT_WBUFPAGE_PJDIR;
	dp->magic = v2 ? SIFT_PJDIR_V2_MAGIC : SIFT_PJDIR_MAGIC;
	dp->version = v2 ? SIFT_PJDIR_V2_VERSION : SIFT_PJDIR_VERSION;
	dp->reserved = 0;
	if (v2)
		sift_pjdir_seal(page);
}

void
tomb_journal_dir_append(Relation rel, SiftTombLog *log, uint64 gen, BlockNumber header_blk, const PairJournalPageSummaryV1 *sum)
{
	Buffer		hb;
	Page		hp;
	BlockNumber dir_tail;

	sift_phase_visit(sift_resource_id(col_journal_dir, tomb_journal_dir_append_visits, count));
	hb = sift_lane_read_locked(rel, header_blk, BUFFER_LOCK_EXCLUSIVE);
	hp = BufferGetPage(hb);

	sift_store_check_page(rel, hb, SIFT_PT_WBUFHEADER, gen);
	if (SiftPageGetUsed(hp) < MAXALIGN(sizeof(SiftWbufHeaderData)) + sizeof(SiftTombHdr) ||
		SIFT_TOMB_HDR(hp)->keys.lineage == 0)
	{
		UnlockReleaseBuffer(hb);
		return;
	}
	dir_tail = SiftLaneHdr(hp)->lanes[SIFT_TOMB_DIR_LANE].tail;
	if (BlockNumberIsValid(dir_tail))
	{
		Buffer		dbuf = sift_lane_read_locked(rel, dir_tail, BUFFER_LOCK_EXCLUSIVE);
		bool		v2;

		journal_dir_validate(rel, dbuf, gen, dir_tail);
		v2 = sift_pjdir_is_v2(BufferGetPage(dbuf));
		if (SiftLaneHead(BufferGetPage(dbuf))->nrecs < sift_pjdir_cap(v2))
		{
			SiftXlog	state;
			Page		dp;
			uint16		n;

			UnlockReleaseBuffer(hb);
			state = sift_xlog_start(rel);
			dp = sift_xlog_register(&state, dbuf, 0);
			n = SiftLaneHead(dp)->nrecs;
			sift_pjdir_ents(dp)[n] = *sum;
			SiftLaneHead(dp)->nrecs = n + 1;
			SiftPageSetUsed(dp, sift_pjdir_init_bytes(v2) + (n + 1) * sizeof(PairJournalPageSummaryV1));
			sift_pjdir_seal(dp);
			sift_xlog_finish(&state);
			UnlockReleaseBuffer(dbuf);
			if (log != NULL)
				journal_pages_store(journal_pages(log), gen, sum);
			return;
		}
		UnlockReleaseBuffer(dbuf);
	}
	UnlockReleaseBuffer(hb);
	{
		bool		use_v2;
		Buffer		ndb;
		Buffer		obuf = InvalidBuffer;
		SiftXlog	state;
		Page		np,
					op = NULL;
		SiftWbufHeaderData *hd;

		if (sift_format_version >= SIFT_F2_FMT_2_4)
			(void) sift_store_meta_upgrade_minor(rel, SIFT_FORMAT_MINOR_PJDIR_CRC);
		use_v2 = sift_store_meta_minor(rel) >= SIFT_FORMAT_MINOR_PJDIR_CRC;
		ndb = sift_alloc_page(rel, SIFT_PT_WBUFDATA, gen);
		hb = sift_lane_read_locked(rel, header_blk, BUFFER_LOCK_EXCLUSIVE);
		sift_store_check_page(rel, hb, SIFT_PT_WBUFHEADER, gen);
		dir_tail = SiftLaneHdr(BufferGetPage(hb))->lanes[SIFT_TOMB_DIR_LANE].tail;
		if (BlockNumberIsValid(dir_tail))
		{
			obuf = sift_lane_read_locked(rel, dir_tail, BUFFER_LOCK_EXCLUSIVE);
			journal_dir_validate(rel, obuf, gen, dir_tail);
		}
		state = sift_xlog_start(rel);
		np = sift_xlog_register(&state, ndb, 0);
		hp = sift_xlog_register(&state, hb, 0);
		if (BufferIsValid(obuf))
			op = sift_xlog_register(&state, obuf, 0);
		tomb_journal_dir_init_page(np, use_v2);
		sift_pjdir_ents(np)[0] = *sum;
		SiftLaneHead(np)->nrecs = 1;
		SiftPageSetUsed(np, sift_pjdir_init_bytes(use_v2) + sizeof(PairJournalPageSummaryV1));
		sift_pjdir_seal(np);
		if (op != NULL)
			SiftLaneHead(op)->next = BufferGetBlockNumber(ndb);
		hd = SiftLaneHdr(hp);
		if (!BlockNumberIsValid(hd->lanes[SIFT_TOMB_DIR_LANE].head))
			hd->lanes[SIFT_TOMB_DIR_LANE].head = BufferGetBlockNumber(ndb);
		hd->lanes[SIFT_TOMB_DIR_LANE].tail = BufferGetBlockNumber(ndb);
		hd->lanes[SIFT_TOMB_DIR_LANE].npages++;
		sift_xlog_finish(&state);
		if (BufferIsValid(obuf))
			UnlockReleaseBuffer(obuf);
		UnlockReleaseBuffer(hb);
		UnlockReleaseBuffer(ndb);
		if (log != NULL)
			journal_pages_store(journal_pages(log), gen, sum);
	}
}

static bool
journal_dir_step(SiftJournalWalk *w, PairJournalPageSummaryV1 *out)
{
	Buffer		buf;
	const SiftPairJrnlDirPage *dp;
	const PairJournalPageSummaryV1 *ents;
	uint16		nrecs;
	BlockNumber next;

	if (!BlockNumberIsValid(w->dir_blk))
		return false;
	buf = sift_lane_read_locked(w->rel, w->dir_blk, BUFFER_LOCK_SHARE);
	journal_dir_validate(w->rel, buf, w->gen, w->dir_blk);
	dp = SIFT_PJDIR_PAGE(BufferGetPage(buf));
	ents = SIFT_PJDIR_ENTS(BufferGetPage(buf));
	nrecs = dp->head.nrecs;
	next = dp->head.next;
	if (w->dir_pos >= nrecs)
	{
		UnlockReleaseBuffer(buf);
		w->dir_blk = next;
		w->dir_pos = 0;
		return false;
	}
	*out = ents[w->dir_pos++];
	journal_pages_store(w->pages, w->gen, out);
	if (w->dir_pos >= nrecs)
	{
		w->dir_blk = next;
		w->dir_pos = 0;
	}
	UnlockReleaseBuffer(buf);
	return out->block == w->block;
}

static bool
journal_skip(const SiftJournalWalk *w, const PairJournalPageSummaryV1 *s)
{
	if (s->jcount == 0)
		return true;
	if (w->has_tags && !(s->flags & SIFT_PJ_SUM_UNTAGGED) &&
		!sift_journal_tag_overlaps(w->tag_bits, s->tag_bits))
		return true;
	/* Both endpoints must lie in the same preceding arc of the XID ring. */
	return !(s->flags & SIFT_PJ_SUM_WIDE_XID) &&
		TransactionIdIsNormal(w->xmin) &&
		TransactionIdIsNormal(s->min_xid) && TransactionIdIsNormal(s->max_xid) &&
		(uint32) (s->max_xid - s->min_xid) < (1U << 30) &&
		TransactionIdPrecedes(s->min_xid, w->xmin) && TransactionIdPrecedes(s->max_xid, w->xmin);
}

const SiftTomb *
sift_journal_next(SiftJournalWalk *w)
{
	sift_phase_visit(sift_resource_id(col_journal_prune, journal_next_visits, count));
	while (w->pos == w->read.nent)
	{
		JournalPageSlot *slot;
		PairJournalPageSummaryV1 sum;
		bool		have_sum;

		if (!w->remaining)
			return NULL;
		CHECK_FOR_INTERRUPTS();
		if (!BlockNumberIsValid(w->block) || (++w->ordinal > 4096 && w->ordinal > RelationGetNumberOfBlocks(w->rel)))
			corrupt(w->rel, "The journal chain does not match its header.");
		slot = &w->pages->page[w->block % lengthof(w->pages->page)];
		have_sum = slot->gen == w->gen && slot->sum.block == w->block;
		if (have_sum)
			sum = slot->sum;
		else if (BlockNumberIsValid(w->dir_blk))
			have_sum = journal_dir_step(w, &sum);
		/* A successor seals the page. A tail can still grow under the same generation. */
		if (have_sum && sum.nent > 0 && BlockNumberIsValid(sum.next) &&
			sum.nent <= w->remaining && journal_skip(w, &sum))
		{
			w->remaining -= sum.nent;
			w->block = sum.next;
#ifdef SIFT_TESTING
			pages_skipped++;
#endif
			continue;
		}
		tomb_read_page(w->rel, w->gen, w->block, 0, false, w->remaining, &w->read);
		sum = journal_summary(w->block, w->read.next, w->read.entries, w->read.nent);
		journal_pages_store(w->pages, w->gen, &sum);
		w->read.nent = Min(w->remaining, w->read.nent);
		w->remaining -= w->read.nent;
		w->block = w->read.next;
		w->pos = 0;
#ifdef SIFT_TESTING
		pages_read++;
		records_read += w->read.nent;
#endif
	}
	return &w->read.entries[w->pos++];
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
