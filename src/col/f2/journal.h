/*
 * col/f2/journal.h - the key journal of a parent index of format major 2 (SIFT_PT_KEYJRNL = 46): the keys whose entry a transaction ended or whose table received a row, which tells a value
 * derived from the parent (the dimension map of a join) whether the parent still is what it was derived from (the rule of col/f1/conn/conn.h, whose verdicts and stamps this keeps).
 *
 * The metapage names a header page (jrnl_blk) that holds the lineage of the journal (the id of the file's journal: a rebuilt index has another), the first transaction id the records are
 * complete from (trim), the identities of the triggers that hear the table (witness) and the blocks of SIFT_KJ_SLOTS record pages. A record names a key (a CHG record: a version of the row of the
 * key was ended by the transaction) or counts rows no key names (an ADD record: the transaction inserted that many into the table, or ended versions of a row whose key is NULL). A transaction appends its records starting at the page its id hashes to and
 * spills across the other SIFT_KJ_SLOTS pages when a page fills (up to SIFT_KJ_SLOTS * SIFT_KJ_CAP records), in one logged record of generic WAL per page, when it is about to commit and before
 * it reads the journal; a transaction that aborts leaves records that no reader counts and that are compacted in place before any live slot is evicted. Only when all SIFT_KJ_SLOTS pages are full
 * of live records is the oldest slot emptied and its trim raised so a stamp older than that falls back to the join.
 */
#ifndef SIFT_COL_F2_JOURNAL_H
#define SIFT_COL_F2_JOURNAL_H

#include "postgres.h"

#include "access/htup.h"
#include "utils/rel.h"

#include "col/am/conn_route.h"
#include "core/page.h"

#define SIFT_KJ_MAGIC		0x4B4A524EU		/* "KJRN" */
#define SIFT_KJ_VERSION_LEGACY	1
#define SIFT_KJ_VERSION_V2	2
#define SIFT_KJ_VERSION		SIFT_KJ_VERSION_LEGACY
#define SIFT_KJ_VER_MASK	0x3FFFU
#define SIFT_KJ_SLOTS		16
#define SIFT_KJ_AGE_MAX		(1U << 30)		/* a record of a transaction this many ids behind is dropped: ids compare modulo 2^32 */
#define SIFT_KJ_HDR_EMPTY	UINT32_C(1)		/* no record has been appended for this lineage yet: all slots are logically empty */
#define SIFT_KJ_HDR_KEY_SHIFT	16
#define SIFT_KJ_HDR_KEY_MASK	UINT32_C(0xFFFF)

static inline AttrNumber
sift_kj_hdr_key_att(uint32 flags)
{
	return (AttrNumber) ((flags >> SIFT_KJ_HDR_KEY_SHIFT) & SIFT_KJ_HDR_KEY_MASK);
}

static inline uint32
sift_kj_hdr_key_flags(AttrNumber att)
{
	return att > 0 ? ((uint32) (uint16) att << SIFT_KJ_HDR_KEY_SHIFT) : 0;
}

#define SIFT_KJ_OP_INSERT			1
#define SIFT_KJ_OP_UPDATE			2
#define SIFT_KJ_OP_DELETE			3

#define SIFT_KJ_DOM_ENTITY			1
#define SIFT_KJ_DOM_MAPPING			2
#define SIFT_KJ_DOM_UNKEYED			3

#define SIFT_KJ_FL_BEFORE			UINT16_C(1)
#define SIFT_KJ_FL_AFTER			UINT16_C(2)
#define SIFT_KJ_FL_COMPLETE			UINT16_C(4)
#define SIFT_KJ_FL_PREDICATE_CHANGED UINT16_C(8)

#define SIFT_KJ_SPEC_ENC_TAG			UINT64CONST(1)

static inline uint64
sift_kj_make_spec(AttrNumber lk_attr, AttrNumber key0, AttrNumber key1)
{
	return (SIFT_KJ_SPEC_ENC_TAG << 48) |
		((uint64) (uint16) lk_attr << 32) |
		((uint64) (uint16) key0 << 16) |
		(uint64) (uint16) key1;
}

#define SIFT_KJ_KIND_MASK	0xFFU
#define SIFT_KJ_SPEC_SHIFT	8
#define SIFT_KJ_SPEC_MASK	0xFFFFFFU
#define SIFT_KJ_MULTI_SPEC	0xFFFFFFU
#define SIFT_KJ_MAP_SPECS_MAX 8

#define SIFT_KJ_CHG			1				/* a version of the row of the key was ended */
#define SIFT_KJ_ADD			2				/* key is the number of rows inserted (unknown key) */
#define SIFT_KJ_INS			3				/* a row with integer key was inserted */
#define SIFT_KJ_MAP			4				/* key is a 64-bit composite mapping key hash */
#define SIFT_KJ_MAP_COV		5				/* xid captured composite mapping keys for spec_sig */

static inline uint32
sift_kj_base_kind(uint32 kind)
{
	return kind & SIFT_KJ_KIND_MASK;
}

static inline uint32
sift_kj_spec_sig(uint32 kind)
{
	return (kind >> SIFT_KJ_SPEC_SHIFT) & SIFT_KJ_SPEC_MASK;
}

static inline uint32
sift_kj_make_kind(uint32 base, uint32 spec_sig)
{
	return (base & SIFT_KJ_KIND_MASK) | ((spec_sig & SIFT_KJ_SPEC_MASK) << SIFT_KJ_SPEC_SHIFT);
}

typedef struct SiftJournalMapSpec
{
	AttrNumber	lk_attr;
	AttrNumber	key[2];
	uint32		sig;
	uint64		spec64;
} SiftJournalMapSpec;

typedef struct SiftJournalDirty
{
	bool		ok;
	bool		unchanged;
	bool		has_unkeyed_add;
	bool		map_exact;
	SiftConnKeys keys;
	SiftConnKeys map_hashes;
} SiftJournalDirty;

typedef struct SiftKeyJrnlHeader
{
	uint32		magic;
	uint16		version;
	uint16		nslots;
	uint32		crc32c;
	uint32		flags;
	TransactionId trim;			/* the records of the transactions from this id on are complete */
	uint32		witness[2];		/* the identities of the triggers (core/track_hear.h) the journal was made under */
	TransactionId baseline_xid;
	uint64		lineage;
	BlockNumber slot_blk[SIFT_KJ_SLOTS];
} SiftKeyJrnlHeader;

typedef struct SiftKeyJrnlRec
{
	int64		key;
	TransactionId xid;
	uint32		kind;
} SiftKeyJrnlRec;

typedef struct SiftKeyJrnlEdit
{
	TransactionId xid;
	uint16		flags;
	uint8		operation;
	uint8		domain;
	uint64		spec;
	int64		before_key;
	int64		after_key;
} SiftKeyJrnlEdit;

typedef struct SiftKeyJrnlPage
{
	uint32		magic;
	uint16		version;
	uint16		nrec;
	uint32		crc32c;
	TransactionId trim;			/* the records of the transactions before it were dropped from this page */
	uint64		lineage;
	SiftKeyJrnlRec rec[FLEXIBLE_ARRAY_MEMBER];
} SiftKeyJrnlPage;

typedef struct SiftKeyJrnlSummary
{
	TransactionId min_xid;
	TransactionId max_xid;
	uint64		attrs;
} SiftKeyJrnlSummary;

#define SIFT_KJ_SUMMARY		0x4000
#define SIFT_KJ_CLEAN		0x8000
#define SIFT_KJ_LEGACY_CAP	((SIFT_PAGE_PAYLOAD - offsetof(SiftKeyJrnlPage, rec)) / sizeof(SiftKeyJrnlRec))
#define SIFT_KJ_CAP			(SIFT_KJ_LEGACY_CAP - 1)
#define SIFT_KJ_V2_CAP		((SIFT_PAGE_PAYLOAD - offsetof(SiftKeyJrnlPage, rec) - sizeof(SiftKeyJrnlSummary)) / sizeof(SiftKeyJrnlEdit))

StaticAssertDecl(sizeof(SiftKeyJrnlSummary) == sizeof(SiftKeyJrnlRec), "one journal record reserves the slot summary");
StaticAssertDecl(sizeof(SiftKeyJrnlEdit) == 32, "a KJRN v2 LookupEdit record is 32 bytes");

static inline uint64
sift_journal_attr(AttrNumber att)
{
	return att > 0 && att <= 64 ? UINT64_C(1) << (att - 1) : UINT64_MAX;
}

extern bool sift_f2_journal_unaffected(Relation heap, Relation index, const SiftConnStamp *stamp, Snapshot snap, uint64 attrs);

StaticAssertDecl(offsetof(SiftKeyJrnlPage, crc32c) == 8, "the checksum of a page sits where sift_page_seal puts it");
StaticAssertDecl(offsetof(SiftKeyJrnlHeader, crc32c) == 8, "the checksum of a page sits where sift_page_seal puts it");
StaticAssertDecl(sizeof(SiftKeyJrnlRec) == 16, "a journal record is 16 bytes");

extern const SiftColJournalOps sift_f2_journal_ops;

/* Is the journal of the index kept (the lineage is read once for each relcache entry) */
extern bool sift_f2_journal_on(Relation index);

/*
 * The journal of the index, made when the identities of the triggers it was made under are not the ones now (a new lineage, the records start at the next transaction id): the caller holds the
 * writers of the table out (ShareLock on it). The index must track a key column that is an int2, int4 or int8.
 */
extern void sift_f2_journal_create(Relation index, SiftKeyJrnlHeader *h);
extern void sift_f2_journal_init_page(Page page, const SiftKeyJrnlHeader *h, bool header);
extern uint64 sift_f2_journal_make(Relation heap, Relation index, bool drained, AttrNumber referenced_key);
/* Whether the index has the journal its table's triggers feed: a connection to it needs no lock of the table */
extern bool sift_f2_journal_ready(Relation heap, Relation index);
/* ... made for a connection when it is not ready: the caller locked the table in ShareLock before the index (col/f2/connect.c) */
extern void sift_f2_journal_enable(Relation heap, Relation index, AttrNumber referenced_key);
extern AttrNumber sift_f2_journal_bound_att(Relation index);
extern AttrNumber sift_f2_journal_consumer_key(Oid journal_oid, Relation heap);

/* The writes of the transaction: old is a version of a row of the table that a statement ended, att the column of the table that is the key of the index (sift_f2_journal_key); a row was inserted. Held until sift_f2_journal_flush */
extern Oid sift_f2_journal_key(Relation heap, Relation index, AttrNumber *key);
extern void sift_f2_journal_hold_edit(Oid index, uint32 kind, uint8 op, uint8 domain, uint16 edit_flags,
									  uint64 spec, int64 before_key, int64 after_key, uint64 tid, uint64 attrs);
extern void sift_f2_journal_ended(Oid index, AttrNumber att, Relation heap, HeapTuple old, HeapTuple replacement);
extern void sift_f2_journal_added(Relation index, Relation heap, const Datum *values, const bool *isnull, ItemPointer heap_tid);
/* Writes what the transaction holds (at its commit and before it reads a journal) */
extern void sift_f2_journal_flush(void);
extern SiftConnWhy sift_f2_journal_take(Relation heap, Relation index, Snapshot snap, bool latest, SiftConnStamp *stamp);
extern uint32 sift_f2_journal_capture_maps(Relation heap, Oid index, HeapTuple old, HeapTuple replacement, uint64 attrs,
										   uint64 *spec64_out, bool *complete_out);
extern uint64 sift_f2_journal_changed_attrs(TupleDesc desc, HeapTuple old, HeapTuple replacement);
typedef void (*SiftJrnlEditFn) (void *arg, const SiftKeyJrnlEdit *edit);
extern SiftConnWhy sift_f2_journal_walk_edits(Relation heap, Relation index, const SiftConnStamp *stamp, Snapshot snap, SiftJrnlEditFn fn, void *arg);
extern SiftConnWhy sift_f2_journal_dirty(Relation heap, Relation index, const SiftConnStamp *stamp, Snapshot snap, uint64 attrs,
										 uint32 spec_sig, uint64 spec64, SiftJournalDirty *out);

/* VACUUM and maintenance: drops the records of aborted transactions and those older than SIFT_KJ_AGE_MAX, raising the trim first */
extern bool sift_f2_journal_trim(Relation index);
/* The records are complete from trim on: a concurrent build raises it once the writers all see the copy ready, those before may have ended versions it did not hear */
extern void sift_f2_journal_raise_trim(Relation index, TransactionId trim);

/* sift.check: the header and every record page are what they should be */
extern void sift_f2_journal_check(Relation index);

#endif							/* SIFT_COL_F2_JOURNAL_H */
