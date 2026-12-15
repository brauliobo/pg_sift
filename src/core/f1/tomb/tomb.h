/*
 * core/f1/tomb/tomb.h - the tombstone log of a relation: an append-only segment of 32-byte entries (the key of a row version, the transaction and command
 * that ended it) with the sorted copy a backend keeps, the lookups a reader makes and the rewrite VACUUM does.
 *
 * A sift_table keeps the log of its deleted, updated and locked row versions (docs/COL-TAM.md section 2.4); a heap sift_col index with track_changes
 * keeps the log of the entries that stopped being live. Both read it through the same cache and the same visibility rule.
 */
#ifndef SIFT_CORE_TOMB_H
#define SIFT_CORE_TOMB_H

#include "core/host.h"
#include "port/pg_crc32c.h"

#include "utils/snapshot.h"

#include "core/f1/lane.h"
#include "core/ring.h"
#include "core/sortruns.h"
#include "core/f1/store/store.h"

#define SIFT_TOMB_MAGIC			0x544F4D42	/* "TOMB" */

#define SIFT_TOMB_LOCK_BLKNO	4	/* LockPage target: appenders share, the tombstone rewrite of VACUUM excludes them. Not SIFT_WORKER_LOCK_BLKNO: a worker holds that one for a whole pass, and every delete would wait for it */
StaticAssertDecl(SIFT_TOMB_LOCK_BLKNO != SIFT_WORKER_LOCK_BLKNO && SIFT_TOMB_LOCK_BLKNO != SIFT_ACTIVE_LOCK_BLKNO &&
				 SIFT_TOMB_LOCK_BLKNO != SIFT_MAINT_LOCK_BLKNO && SIFT_TOMB_LOCK_BLKNO != SIFT_DIRECTORY_BLKNO,
				 "the lock targets of a relation are distinct");

/*
 * What an index log says of its own completeness (a heap sift_col index with track_changes; zero for a table, whose log is complete by construction): flags, the
 * transaction from which the log is complete, and the identity (the xmin of the catalog row) of the two statement triggers that feed it.
 */
#define SIFT_TOMB_COMPLETE		0x0001
/*
 * Set by a library that has the fix of the command-id bugs of 4.0.0 to 4.1.1 (a row version ended by a statement whose command id moved got no tombstone): the log of an index written
 * by an earlier one has COMPLETE alone, is checked against the heap and given the flag (sift_col_track_rebaseline), and no read takes it for complete before. An earlier library
 * compares the flags with COMPLETE alone, so it takes a log with both for incomplete and checks the heap, which is right.
 */
#define SIFT_TOMB_FIXED			0x0002
#define SIFT_TOMB_CURRENT		(SIFT_TOMB_COMPLETE | SIFT_TOMB_FIXED)

typedef struct SiftTombChan
{
	uint32		flags;
	TransactionId base_xid;
	uint32		witness[2];
} SiftTombChan;

/*
 * The key journal of a connected parent index (col/f1/conn/conn.h): lineage is the id of the journal (zero: the index keeps none), trim the first transaction horizon the journal
 * vouches for (InvalidTransactionId: all of them, from the lock under which it was made). Records of kind SIFT_TOMB_KEYCHG are the journal; a header written before it
 * (4.2.1 and earlier) does not cover these bytes and says nothing: no journal.
 */
typedef struct SiftTombKeys
{
	uint64		lineage;
	TransactionId trim;
	uint32		flags;
} SiftTombKeys;

/* Tombstone segment header page: SiftWbufHeaderData then this; data pages: SiftTombPage then SiftTomb[] */
typedef struct SiftTombHdr
{
	uint32		magic;
	uint32		pad;
	uint64		nentries;		/* appended so far: the version of the log */
	SiftTombChan chan;
	SiftTombKeys keys;
} SiftTombHdr;

/* The bytes of the header page a log of 4.2.1 and earlier wrote: the header up to the key journal */
#define SIFT_TOMB_HDR_NOKEYS	offsetof(SiftTombHdr, keys)

typedef struct SiftTombPage
{
	BlockNumber next;
	uint16		nent;
	uint16		flags;
} SiftTombPage;

#define SIFT_TOMB_HDR(page) \
	((SiftTombHdr *) (SiftPageGetData(page) + MAXALIGN(sizeof(SiftWbufHeaderData))))
#define SIFT_TOMB_PAGE(page)	((SiftTombPage *) SiftPageGetData(page))
#define SIFT_TOMB_PAGE_INIT		MAXALIGN(sizeof(SiftTombPage))
#define SIFT_TOMB_ENTS(page)	((SiftTomb *) (SiftPageGetData(page) + SIFT_TOMB_PAGE_INIT))

typedef enum SiftTombKind
{
	SIFT_TOMB_DELETE = 1,		/* the version (an index: the entry) is not live from the entry's transaction on */
	SIFT_TOMB_UPDATE,			/* succ is the new version */
	SIFT_TOMB_LOCK,				/* row lock: never deletes */
	SIFT_TOMB_KEYCHG,			/* key journal (col/f1/conn/conn.h): the entry of key `succ` was ended by xid; key is SIFT_TOMB_KEYS_KEY, not a heap address */
	SIFT_TOMB_KEYADD,			/* key journal of a scope relation (col/scope/scope.h): an entry of key `succ` was inserted by xid */
	SIFT_TOMB_DVEC,				/* head of a deletion record (core/f1/tomb/dv.h): rows of one unit that xid ended; key is SIFT_DV_KEY, not a heap address */
	SIFT_TOMB_DVEC_BODY			/* a slot of a deletion record after its head: 16 bytes of the record in place of xid, cid and succ */
} SiftTombKind;

#define SIFT_TOMB_IS_JOURNAL(kind)	((kind) == SIFT_TOMB_KEYCHG || (kind) == SIFT_TOMB_KEYADD)

/* The key of every KEYCHG record: above the largest heap address (block * 65536 + offset), so the range lookups of the tombstones never reach it and the records sort together at the end */
#define SIFT_TOMB_KEYS_KEY		(UINT64CONST(1) << 48)

/* UPDATE entries: the new version is a member of the chain of this one, no index has an entry for it */
#define SIFT_TOMB_HOT		0x0001
/* KEYCHG entries: the update that ended the entry wrote a new version with the same key, so the key is held by a row either way (col/f1/conn/conn.h) */
#define SIFT_TOMB_KEPT		0x0002
/* KEYCHG entries: the key stayed and any replacement entry is accounted for by its own KEPT record */
#define SIFT_TOMB_KEY_WITNESS	0x0001
/*
 * Journal records of a scope relation (col/scope/scope.h) carry the tag of the scope key of their pair in the bits above KEPT (0: none, the record is of every key), so that a read of some keys leaves out the
 * records of the pairs of the others: the column the tags are of is named by the header of the log (SIFT_TOMB_KEYS_TAGATT), and a reader of another column takes every record.
 */
#define SIFT_TOMB_TAG_SHIFT		2
#define SIFT_TOMB_TAG_MAX		0x3FFF
#define SIFT_TOMB_TAG(flags)	(((flags) >> SIFT_TOMB_TAG_SHIFT) & SIFT_TOMB_TAG_MAX)
/* the attribute number of the column the tags of the journal are of, in the flags of its header (0: no tags) */
#define SIFT_TOMB_KEYS_TAGATT_SHIFT	16
#define SIFT_TOMB_KEYS_TAGATT(flags)	((flags) >> SIFT_TOMB_KEYS_TAGATT_SHIFT)

typedef struct SiftTomb
{
	uint64		key;			/* SiftKey of the row version */
	TransactionId xid;
	CommandId	cid;
	uint64		succ;			/* UPDATE: key of the new version */
	uint16		kind;
	uint16		flags;
	uint32		seq;			/* position in the log (not stored: set when loaded) */
} SiftTomb;

#define SIFT_TOMB_CAP	((SIFT_PAGE_PAYLOAD - SIFT_TOMB_PAGE_INIT) / sizeof(SiftTomb))

StaticAssertDecl(sizeof(SiftTomb) == 32, "tombstone entries are 32 bytes");
StaticAssertDecl(offsetof(SiftTomb, key) == 0, "SiftTomb.key at offset 0");
StaticAssertDecl(offsetof(SiftTomb, xid) == 8, "SiftTomb.xid at offset 8");
StaticAssertDecl(offsetof(SiftTomb, succ) == 16, "SiftTomb.succ at offset 16");
StaticAssertDecl(offsetof(SiftTomb, kind) == 24, "SiftTomb.kind at offset 24");

/*
 * What a backend keeps in memory of the log of a relation is held to sift.backend_cache_kb (a cache of core/cachebudget.h): each entry costs it 64 bytes (the entry, the
 * sort and merge scratch of a first look, and the hash entry of a chain member). The entries past it are kept in sorted runs on temp files (core/sortruns.h): a log of any
 * length is read, a statement of any number of rows appends to it, and the memory of a backend follows the setting, not the log. VACUUM reads and rewrites the log through
 * the same runs, in chunks of maintenance_work_mem. The worker is asked for at SIFT_TOMB_PRESSURE_ENTRIES entries, whatever the settings. The log of a column index is kept the same way.
 */
#define SIFT_TOMB_ENTRY_BYTES	64
#define SIFT_TOMB_PRESSURE_ENTRIES	(UINT64CONST(8388608) * 1024 / SIFT_TOMB_ENTRY_BYTES / 4)
#define SIFT_TOMB_SYNC_ENTRIES	(UINT64CONST(8388608) * 1024 / SIFT_TOMB_ENTRY_BYTES)

/* What a backend keeps of a relation's log; dir is the directory copy the owner of the relation keeps (the log reads and refreshes it) */
typedef struct SiftTombLog
{
	MemoryContext cxt;
	SiftDirSnapshot **dir;		/* the owner's slot: the snapshot it holds now */
	bool		spill;			/* the entries past sift.backend_cache_kb go to sorted runs on temp files */
	uint64		append_gen;
	BlockNumber append_tail;
	/* tombstones, sorted by (key, seq) */
	uint64		gen;
	BlockNumber hdr;
	BlockNumber head;
	BlockNumber dir_head;
	BlockNumber dir_tail;
	uint64		published;
	struct SiftJournalPages *journal_pages;
	uint64		synced;
	uint64		written;		/* entries appended by this transaction */
	BlockNumber last;
	uint32		lastcnt;
	SiftTombChan chan;			/* the completeness record of the header at the last sync */
	SiftTombKeys keys;			/* the key journal record of the header at the last sync */
	bool		keys_cover;		/* the header covers it (a log written by 4.2.1 does not: sift_tomb_rewrite writes a header that does) */
	uint32		seqbase;		/* the entries of the logs read before the current one, which only follows them (tomb_follow) */
	bool		followed;
	SiftTomb   *ents;			/* sorted by (key, seq): the bulk of the log */
	uint32		nents;
	uint32		capents;
	SiftTomb   *recent;			/* sorted likewise: entries synced since the last merge into ents (small, cheap to insert into) */
	uint32		nrecent;
	uint32		caprecent;
	uint64		dvecs;			/* the deletion records (core/f1/tomb/dv.h) read so far, and the oldest transaction among them: a read of the records asks the commit log of that one first */
	TransactionId dv_oldest;
	uint64		foldable;		/* the marks a fold could clear when they were last counted (col/f1/maint/fold.c): a floor until the log is read again, since entries are added and only become clearable */
	uint64		foldable_dv;	/* ... and the rows of the deletion records it could */
	bool		fold_due;		/* what the reads paid came to half of a fold of the entries counted: it stays so for the log, whose entries only become clearable */
	struct HTAB *hotm;			/* the keys that are the succ of a HOT entry: chain members (NULL until the log has one) */
	SiftTomb   *run;			/* scratch: the entries of one key found in both arrays */
	uint32		caprun;
	SiftSortRunSet	spilled;		/* the entries before ents, oldest run first: the same order of (key, seq) as ents */
	SiftSortRunSet	hotspilled;		/* the chain members (hotm) before the ones hotm holds: HotLink, sorted by succ */
	SiftTomb   *found;			/* scratch: the entries of a key or a range read from the runs, with those of the arrays */
	uint32		nfound;
	uint32		capfound;
	MemoryContextCallback cleanup;	/* closes the temp files of the runs when the context of the log is deleted */
} SiftTombLog;

#define SIFT_TOMB_DIR_LANE		1
#define SIFT_PJDIR_MAGIC		0x504A4431U	/* "PJD1" */
#define SIFT_PJDIR_VERSION		1
#define SIFT_PJDIR_V2_MAGIC		0x504A4432U	/* "PJD2" */
#define SIFT_PJDIR_V2_VERSION	2
#define SIFT_PJ_TAG_WORDS		4
#define SIFT_PJ_SUM_UNTAGGED	0x0001U
#define SIFT_PJ_SUM_WIDE_XID	0x0002U

typedef struct PairJournalPageSummaryV1
{
	BlockNumber block;
	BlockNumber next;
	TransactionId min_xid;
	TransactionId max_xid;
	uint16		nent;
	uint16		jcount;
	uint32		flags;
	uint64		tag_bits[SIFT_PJ_TAG_WORDS];
} PairJournalPageSummaryV1;

typedef struct SiftPairJrnlDirPage
{
	SiftLanePageHead head;
	uint32		magic;
	uint16		version;
	uint16		reserved;
} SiftPairJrnlDirPage;

typedef struct SiftPairJrnlDirPageV2
{
	SiftPairJrnlDirPage v1;
	uint32		crc32c;			/* CRC32C over the nrecs PairJournalPageSummaryV1 entries */
	uint32		reserved2;
} SiftPairJrnlDirPageV2;

#define SIFT_PJDIR_INIT			MAXALIGN(sizeof(SiftPairJrnlDirPage))
#define SIFT_PJDIR_PAGE(page)	((SiftPairJrnlDirPage *) SiftPageGetData(page))
#define SIFT_PJDIR_ENTS(page)	((PairJournalPageSummaryV1 *) (SiftPageGetData(page) + SIFT_PJDIR_INIT))
#define SIFT_PJDIR_CAP			((SIFT_PAGE_PAYLOAD - SIFT_PJDIR_INIT) / sizeof(PairJournalPageSummaryV1))

#define SIFT_PJDIR_V2_INIT		MAXALIGN(sizeof(SiftPairJrnlDirPageV2))
#define SIFT_PJDIR_V2_PAGE(page) ((SiftPairJrnlDirPageV2 *) SiftPageGetData(page))
#define SIFT_PJDIR_V2_ENTS(page) ((PairJournalPageSummaryV1 *) (SiftPageGetData(page) + SIFT_PJDIR_V2_INIT))
#define SIFT_PJDIR_V2_CAP		((SIFT_PAGE_PAYLOAD - SIFT_PJDIR_V2_INIT) / sizeof(PairJournalPageSummaryV1))

StaticAssertDecl(sizeof(PairJournalPageSummaryV1) == 56, "PairJournalPageSummaryV1 is 56 bytes");
StaticAssertDecl(offsetof(PairJournalPageSummaryV1, min_xid) == 8, "PairJournalPageSummaryV1.min_xid at offset 8");
StaticAssertDecl(offsetof(PairJournalPageSummaryV1, tag_bits) == 24, "PairJournalPageSummaryV1.tag_bits at offset 24");
StaticAssertDecl(sizeof(SiftPairJrnlDirPage) == 16, "SiftPairJrnlDirPage is 16 bytes");
StaticAssertDecl(sizeof(SiftPairJrnlDirPageV2) == 24, "SiftPairJrnlDirPageV2 is 24 bytes");

static inline bool
sift_pjdir_is_v2(const Page page)
{
	const SiftPairJrnlDirPage *dp = SIFT_PJDIR_PAGE(page);

	return dp->magic == SIFT_PJDIR_V2_MAGIC && dp->version == SIFT_PJDIR_V2_VERSION;
}

static inline uint32
sift_pjdir_init_bytes(bool v2)
{
	return v2 ? SIFT_PJDIR_V2_INIT : SIFT_PJDIR_INIT;
}

static inline uint32
sift_pjdir_cap(bool v2)
{
	return v2 ? SIFT_PJDIR_V2_CAP : SIFT_PJDIR_CAP;
}

static inline PairJournalPageSummaryV1 *
sift_pjdir_ents(Page page)
{
	return sift_pjdir_is_v2(page) ? SIFT_PJDIR_V2_ENTS(page) : SIFT_PJDIR_ENTS(page);
}

static inline uint32
sift_pjdir_crc_compute(const PairJournalPageSummaryV1 *ents, uint16 nrecs)
{
	pg_crc32c	crc;

	INIT_CRC32C(crc);
	if (nrecs > 0)
		COMP_CRC32C(crc, ents, (Size) nrecs * sizeof(PairJournalPageSummaryV1));
	FIN_CRC32C(crc);
	return crc;
}

static inline void
sift_pjdir_seal(Page page)
{
	if (sift_pjdir_is_v2(page))
	{
		SiftPairJrnlDirPageV2 *dp2 = SIFT_PJDIR_V2_PAGE(page);

		dp2->crc32c = sift_pjdir_crc_compute(SIFT_PJDIR_V2_ENTS(page), dp2->v1.head.nrecs);
		dp2->reserved2 = 0;
	}
}

static inline bool
sift_pjdir_crc_ok(const Page page)
{
	const SiftPairJrnlDirPageV2 *dp2 = SIFT_PJDIR_V2_PAGE(page);

	return dp2->reserved2 == 0 &&
		dp2->crc32c == sift_pjdir_crc_compute(SIFT_PJDIR_V2_ENTS(page), dp2->v1.head.nrecs);
}

StaticAssertDecl(offsetof(SiftPairJrnlDirPage, magic) == 8, "SiftPairJrnlDirPage.magic at offset 8");
StaticAssertDecl(offsetof(SiftPairJrnlDirPage, version) == 12, "SiftPairJrnlDirPage.version at offset 12");

typedef struct SiftJournalWalk SiftJournalWalk;

extern SiftJournalWalk *sift_journal_begin(Relation rel, SiftTombLog *log, TransactionId xmin, const uint64 *tag_bits, MemoryContext cx);
extern const SiftTomb *sift_journal_next(SiftJournalWalk *walk);

static inline void
sift_journal_tag_set(uint64 bits[SIFT_PJ_TAG_WORDS], uint16 tag)
{
	uint32		b = tag & 255U;

	bits[b >> 6] |= UINT64CONST(1) << (b & 63U);
}

static inline bool
sift_journal_tag_overlaps(const uint64 a[SIFT_PJ_TAG_WORDS], const uint64 b[SIFT_PJ_TAG_WORDS])
{
	return ((a[0] & b[0]) | (a[1] & b[1]) | (a[2] & b[2]) | (a[3] & b[3])) != 0;
}

/* The log of a relation that has none yet: cxt holds what it caches, dir is the owner's directory copy */
extern void sift_tomb_init(SiftTombLog *t, MemoryContext cxt, SiftDirSnapshot **dir);
/* Is the directory entry the tombstone segment */
extern bool sift_tomb_is_seg(const SiftSegEntry *e);
/* The directory entry of the log segment in a directory copy (NULL when the relation has none) */
extern const SiftSegEntry *sift_tomb_find_seg(const SiftDirSnapshot *dir);
/* A new empty log segment of the kind and segment format the relation keeps it as (a table: WBUF_OPEN, an index: SIFT_SEG_TOMB): its directory entry, to be added by the caller's directory change */
extern SiftSegEntry sift_tomb_new_segment(Relation rel, SiftSegKind kind, uint8 format);
/* Forgets what was read (the cache of the log follows the log of the directory now) */
extern void sift_tomb_forget(SiftTombLog *t);
/* The end of a transaction: a log longer than a backend keeps in memory (its older entries in runs on temp files) is read again from its first entry, so that no temporary file outlives the transaction that read it */
extern void sift_tomb_xact_end(SiftTombLog *t);
extern void sift_tomb_sync(Relation rel, SiftTombLog *t);
/* ... the generation, completeness and key journal records of the header only: no entry is read, so the memory of the log stays what it was (for what asks what the log vouches for, not what it holds) */
extern void sift_tomb_sync_header(Relation rel, SiftTombLog *t);
extern void sift_tomb_sync_at(Relation rel, SiftTombLog *t, const SiftDirSnapshot *dir);
/* ... for what consumes the log (VACUUM, its worker): bound by no limit */
extern void sift_tomb_sync_all(Relation rel, SiftTombLog *t);
/* A log of that many entries is more than a backend keeps / a quarter of it, when a worker is asked for to drop the cleared ones */
extern bool sift_tomb_over(uint64 entries);
extern bool sift_tomb_pressure(uint64 entries);
/* The entries appended to the log so far, from its header page alone: no page of the log is read and no entry sorted */
extern uint64 sift_tomb_entries(Relation rel, const SiftDirSnapshot *dir);
/* Writes the completeness record of the header */
extern void sift_tomb_set_chan(Relation rel, SiftTombLog *t, const SiftTombChan *c);
/* Writes the key journal record of the header (the log must be rewritten first when keys_cover is false) */
extern void sift_tomb_set_keys(Relation rel, SiftTombLog *t, const SiftTombKeys *k);
/* Raises the segment format of the log in the directory (an older release refuses a format it does not know) */
extern void sift_tomb_set_format(Relation rel, uint8 format);
/* The header page's journal record and the entries appended so far, read alone (no entry is read): false when the header does not cover it */
extern bool sift_tomb_peek_keys(Relation rel, const SiftDirSnapshot *dir, SiftTombKeys *k, uint64 *nentries);
typedef struct SiftTombAppend
{
	Buffer		head;
	Buffer		tail;
	int			count;
} SiftTombAppend;

extern SiftTombAppend sift_tomb_prepare_update(Relation rel, SiftTombLog *t, const SiftTomb *ent);
extern void sift_tomb_edit(const SiftTombAppend *append, const SiftTomb *ents, SiftPageEdit *ed);
extern void sift_tomb_release_update(Relation rel, const SiftTombAppend *append);
extern void sift_tomb_append(Relation rel, SiftTombLog *t, uint64 key, TransactionId xid, CommandId cid, SiftTombKind kind, uint16 flags, uint64 succ);
/* The same for n entries: written by the page, in one pass over the segment */
extern void sift_tomb_append_many(Relation rel, SiftTombLog *t, const SiftTomb *ents, int n);
/*
 * Rewrites the tombstone segment without the entries keep() refuses, under the lock that keeps appenders out, and switches the
 * new segment in (the old pages are released with a safexid). Returns the entries kept.
 */
typedef bool (*SiftTombKeep) (SiftTomb *e, void *arg);	/* may rewrite the entry it keeps */
extern uint64 sift_tomb_rewrite(Relation rel, SiftTombLog *t, SiftTombKeep keep, void *arg);
/*
 * ... for a log that may hold deletion records (core/f1/tomb/dv.h): keep_dv decides a whole record, given its slots (n of them, the head first, which it may rewrite), and a record is kept or
 * dropped whole; keep decides every other entry. A log read by a library that does not know the records has none, and keep_dv NULL keeps them.
 */
typedef bool (*SiftTombKeepDv) (SiftTomb *slots, uint32 n, void *arg);
extern uint64 sift_tomb_rewrite_dv(Relation rel, SiftTombLog *t, SiftTombKeep keep, SiftTombKeepDv keep_dv, void *arg);

/*
 * Every entry of the log, in (key, seq) order, the ones past the memory of the log read back from its runs: begin merges what the log keeps in memory into one array,
 * next gives the entry (the one of the array in place, a copy of one of a run), NULL at the end. The log is not changed between begin and end.
 */
typedef struct SiftTombWalk
{
	SiftTombLog *t;
	SiftSortRunCur *cur;
	uint32		i;
	SiftTomb	copy;
	uint32	   *heap;			/* the runs that have an entry left, the one with the least (key, run) first */
	uint32		nheap;
} SiftTombWalk;
extern void sift_tomb_walk_begin(SiftTombWalk *w, SiftTombLog *t);
extern SiftTomb *sift_tomb_walk_next(SiftTombWalk *w);
extern void sift_tomb_walk_end(SiftTombWalk *w);
/* The next entry, or the next deletion record whole: a record's slots are copied to buf (SIFT_TOMB_CAP of them) and *n says how many, else *n is 1 and the entry is the walk's */
extern SiftTomb *sift_tomb_walk_next_rec(SiftTombWalk *w, SiftTomb *buf, uint32 *n);
/*
 * Every entry of the log in no order, as arrays: the main and the recent array of the log, then the blocks of each run. Each call gives the next array and its length, NULL at the end,
 * so that a pass that needs no order (a count, a first match) is a loop over arrays: no call for each entry. A run is read through one block in cxt. The log is not changed between
 * begin and end.
 */
typedef struct SiftTombEach
{
	const SiftTombLog *t;
	uint32		arrays;			/* of the main and the recent array, those given */
	uint32		run;
	SiftSortRunCur cur;
} SiftTombEach;
extern void sift_tomb_each_begin(SiftTombEach *e, const SiftTombLog *t, MemoryContext cxt);
extern const SiftTomb *sift_tomb_each_next(SiftTombEach *e, uint32 *n);
extern void sift_tomb_each_end(SiftTombEach *e);
/* Does the log hold no entry, in memory or in a run */
extern bool sift_tomb_empty(const SiftTombLog *t);
/* Does the log have a member of a HOT chain, in memory or in a run */
extern bool sift_tomb_has_hot(const SiftTombLog *t);

/*
 * The entries of one key, one at a time, in no order across the sources (each run oldest first, then the arrays): nothing is copied, so the memory of the walk is one block
 * of a run in cxt whatever the number of entries. The entry is valid until the next call; the log is not changed between begin and end.
 */
typedef struct SiftTombKeyWalk
{
	const SiftTombLog *t;
	uint64		key;
	uint32		stage;			/* a run each below spilled.nruns, then the main array, then the recent one */
	SiftSortRunCur cur;
	const SiftTomb *arr;
	uint32		n;
} SiftTombKeyWalk;
extern void sift_tomb_key_begin(SiftTombKeyWalk *w, const SiftTombLog *t, uint64 key, MemoryContext cxt);
extern const SiftTomb *sift_tomb_key_next(SiftTombKeyWalk *w);
extern void sift_tomb_key_end(SiftTombKeyWalk *w);

/* The entries of key (sorted by log position), n of them; NULL when none: a copy of all of them, for a key that holds few (a heap address) */
extern const SiftTomb *sift_tomb_find(const SiftTombLog *t, uint64 key, int *n);
/* Is there a tombstone entry for a key between lo and hi? */
extern bool sift_tomb_any(const SiftTombLog *t, uint64 lo, uint64 hi);
/* Is the version a member of a chain (the next of a HOT update: no index has an entry for it); *pred: the version the update was of */
extern bool sift_tomb_hot_pred(const SiftTombLog *t, uint64 key, uint64 *pred);
#define sift_tomb_hot_member(t, key)	sift_tomb_hot_pred((t), (key), NULL)

/* The n tags as the indexes of the table name their rows, the root of the HOT chain a row is a version of (in out): tag itself without a log of chains */
static inline const uint64 *
sift_tomb_hot_roots(const SiftTombLog *t, const uint64 *tag, int n, uint64 *out)
{
	if (t == NULL)
		return tag;
	for (int r = 0; r < n; r++)
		for (out[r] = tag[r]; sift_tomb_hot_pred(t, out[r], &out[r]);)
			;
	return out;
}
/*
 * The offsets of the rows of block a HOT update entry names, as bits (SIFT_OFFMASK_WORDS words). pos: two indexes (the main and the recent array of the log)
 * of a walk over ascending blocks, zeroed at its start; NULL looks each block up alone
 */
extern void sift_tomb_hot_offsets(Relation rel, const SiftTombLog *t, BlockNumber block, uint32 *pos, uint64 *mask);
/* Does the tombstone e (not a LOCK) delete its row for the snapshot? Dirty snapshots also learn of an in-progress deleter */
extern bool sift_tomb_deletes(Snapshot snapshot, const SiftTomb *e);

/*
 * What became of a transaction, as far as the commit log still says. The log is truncated up to the oldest xid every table is frozen up to, and an index (unlike a heap)
 * may hold an xid past that: a tombstone, the transaction that made the log complete. UNKNOWN is such an xid, one the server could not have given out yet (a
 * wrapped one), and an invalid one: the commit log is not asked, and the caller reads the heap or does without the answer. Frozen and bootstrap xids are COMMITTED.
 */
typedef enum SiftXidState
{
	SIFT_XID_UNKNOWN,
	SIFT_XID_COMMITTED,
	SIFT_XID_OPEN,
	SIFT_XID_ABORTED
} SiftXidState;
extern SiftXidState sift_xid_state(TransactionId xid);

/* Does the tombstone e (not a LOCK) delete its row for an MVCC snapshot: UNKNOWN when its transaction is beyond the commit log (nothing is claimed) */
typedef enum SiftTombVerdict
{
	SIFT_TOMB_KEEPS,
	SIFT_TOMB_DELETES,
	SIFT_TOMB_UNKNOWN
} SiftTombVerdict;
extern SiftTombVerdict sift_tomb_verdict(Snapshot snapshot, const SiftTomb *e);

/* The verdicts of a few transactions for one MVCC snapshot, which a walk over many pages reuses: the tombstones of a page come from few transactions, and the clog is read for each otherwise */
#define SIFT_TOMB_MEMO 4
typedef struct SiftTombMemo
{
	TransactionId xid[SIFT_TOMB_MEMO];
	uint8		verdict[SIFT_TOMB_MEMO];		/* SiftTombVerdict */
	SiftRing	ring;
} SiftTombMemo;
/*
 * Do tombstones delete rows of the blocks [first, first + nblocks) for the snapshot (an MVCC one): sets the bit (block - first) of mask (nblocks / 64 rounded up words, zeroed
 * by the caller) for each such block, and for each block with a tombstone of a transaction beyond the commit log; mask NULL stops at the first. MEMO (NULL: none) belongs to one snapshot. A row of such a block is to be checked in the heap, any other is not deleted for the snapshot
 */
extern bool sift_tomb_deleted_blocks(const SiftTombLog *t, Snapshot snapshot, BlockNumber first, uint32 nblocks, uint64 *mask, SiftTombMemo *memo);
/* Sets the bit of the offset of each row of block that a tombstone deletes for the snapshot (an MVCC one): the page's tombstones are read once, where a lookup bisects the log for each row. false, mask unusable, when the page has more than budget entries or a tombstone of a transaction beyond the commit log */
extern bool sift_tomb_deleted_in(const SiftTombLog *t, Snapshot snapshot, BlockNumber first, uint32 nblocks, const uint64 *pages, SiftTombMemo *memo);
extern bool sift_tomb_deleted_offsets(Relation rel, const SiftTombLog *t, Snapshot snapshot, BlockNumber block, uint32 budget, uint64 *mask, SiftTombMemo *memo);

#ifdef SIFT_TESTING
/* Test only: transactions older than this (not 0) are taken for older than the commit log keeps */
extern PGDLLIMPORT int sift_test_clog_horizon;
/* Test only: the lookups of a block alone in the log (pos NULL) by this backend: a walk over the pages of a search makes none */
extern PGDLLIMPORT uint64 sift_tomb_hot_probes;
#endif

#endif							/* SIFT_CORE_TOMB_H */
