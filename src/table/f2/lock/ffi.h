#ifndef SIFT_TABLE_F2_LOCK_FFI_H
#define SIFT_TABLE_F2_LOCK_FFI_H

#include "postgres.h"
#include "access/multixact.h"
#include "access/tableam.h"
#include "access/transam.h"
#include "access/xact.h"
#include "port/pg_bitutils.h"
#include "storage/lwlock.h"
#include "storage/relfilelocator.h"
#include "storage/lock.h"
#include "utils/rel.h"
#include "common/hashfn.h"
#include "utils/dsa.h"
#include "storage/lmgr.h"
#include "core/pg.h"

#define SIFT_ROWLOCK_PARTITIONS		256
#define SIFT_ROWLOCK_INLINE_MAX		8
#define SIFT_ROWLOCK_BUCKETS		64	/* entries a stripe holds in the table; the ones past them are chunks of the area (f2_lock_ovf.h) */

#define SIFT_ROWLOCK_PREPARE_HELD	(UINT16_C(1) << 5)	/* a holder or the updater is a prepared transaction: reclaimed when it ends */
#define SIFT_ROWLOCK_STAGED_INSERT	(UINT16_C(1) << 6)	/* the row is in the stage of its inserter (updater_fxid), not in a part yet (table/f2/spec.h) */

typedef struct SiftRowLockKey
{
	RelFileLocator locator;
	uint32		pad;			/* zero: the key is compared and hashed as bytes */
	uint64		tid;			/* (virtual block << 16) | offset */
} SiftRowLockKey;

typedef struct SiftRowLockHolder
{
	TransactionId xid;			/* the (sub)transaction that took the lock */
	SubTransactionId subxid;
} SiftRowLockHolder;

typedef struct pg_attribute_aligned(PG_CACHE_LINE_SIZE) SiftRowLockEntry
{
	SiftRowLockKey key;			/* 0..23 */
	uint16		flags;			/* 24: SIFT_ROWLOCK_* */
	uint16		nholders;		/* 26 */
	uint32		spec_token;		/* 28 */
	uint64		updated_tid;	/* 32: the successor, or the moved-partitions address */
	FullTransactionId updater_fxid;	/* 40 */
	CommandId	updater_cid;	/* 48 */
	uint32		holder_modes;	/* 52: 2 bits of LockTupleMode for each of the holders */
	MultiXactId overflow_mxid;	/* 56: the holders past SIFT_ROWLOCK_INLINE_MAX */
	uint32		delta_ver;		/* 60: column deltas the row had while the entry lived */
	SiftRowLockHolder holders[SIFT_ROWLOCK_INLINE_MAX];	/* 64..127 */
} SiftRowLockEntry;

StaticAssertDecl(sizeof(SiftRowLockEntry) == 128, "SiftRowLockEntry must occupy 128 bytes");
StaticAssertDecl(offsetof(SiftRowLockEntry, delta_ver) == 60, "delta_ver sits at byte 60 of the entry");

/* No transaction holds the row: an entry a holder still has is kept, whatever its committed update */

/* The xmax the locks of a held row leave: its first holder, or the MultiXactId of the holders past the room of the entry */

typedef struct SiftRowLockStripe
{
	SiftRowLockEntry entries[SIFT_ROWLOCK_BUCKETS];
} SiftRowLockStripe;

#define SIFT_F2_ROW_2PC_LOCK_BLKNO	0xFFFFF810U		/* between the F2 locks and the compaction locks of core/pg.h */

StaticAssertDecl(SIFT_F2_ROW_2PC_LOCK_BLKNO > 0xFFFFF803U && SIFT_F2_ROW_2PC_LOCK_BLKNO < 0xFFFFFC00U, "the 2PC row lock block is between the F2 locks and the compaction locks");

typedef struct SiftMxMembers
{
	MultiXactId mx;				/* InvalidMultiXactId: nothing read */
	MultiXactMember *members;
	bool	   *running;		/* each member ran when the members were read */
	int			n;
} SiftMxMembers;

/* The MultiXactId of the members of s with the member of xid gone, or kept in keep_mode (-1: none): s->mx itself where xid holds nothing above keep_mode. Makes the multixact: not under a stripe lock */
extern MultiXactId sift_mx_lowered(const SiftMxMembers *s, TransactionId xid, int keep_mode);

#define SIFT_ROWLOCK_CHUNK_ENTRIES	63

typedef struct pg_attribute_aligned(PG_CACHE_LINE_SIZE) SiftRowLockChunk
{
	dsa_pointer next;			/* the chunk below; every chunk but the head is full */
	uint32		n;
	uint8		tags[SIFT_ROWLOCK_CHUNK_ENTRIES + 1];	/* sift_rowlock_tag of the key of each entry, in the line of the header: a find reads one line of a chunk that does not hold the key */
	SiftRowLockEntry entries[SIFT_ROWLOCK_CHUNK_ENTRIES];
} SiftRowLockChunk;

StaticAssertDecl(sizeof(SiftRowLockChunk) <= 8192, "a chunk is one allocation of the largest size class of the area");
StaticAssertDecl(offsetof(SiftRowLockChunk, entries) == PG_CACHE_LINE_SIZE, "the tags of a chunk share the line of its header");

typedef struct pg_attribute_aligned(PG_CACHE_LINE_SIZE) SiftRowLockStripeHdr
{
	LWLock		lock;
	pg_atomic_uint32 total_n;	/* the entries of the stripe, in the table and in the chunks: written under the lock, read without it for the stripe that has none */
	uint16		table_n;		/* the entries in use of the table of the stripe */
	dsa_pointer overflow;		/* the head chunk of the stripe, or InvalidDsaPointer */
	uint8		tags[SIFT_ROWLOCK_BUCKETS];	/* sift_rowlock_tag of the key of each entry of the table */
} SiftRowLockStripeHdr;

StaticAssertDecl(sizeof(SiftRowLockStripeHdr) == PG_CACHE_LINE_SIZE, "the header of a stripe is one cache line");

typedef struct SiftRowLockTable
{
	SiftRowLockStripe stripes[SIFT_ROWLOCK_PARTITIONS];
	SiftRowLockStripeHdr hdr[SIFT_ROWLOCK_PARTITIONS];
	LWLock		area_lock pg_attribute_aligned(PG_CACHE_LINE_SIZE);
	pg_atomic_uint32 area_handle pg_attribute_aligned(PG_CACHE_LINE_SIZE);	/* the DSM handle, written under area_lock with a barrier, read with one; the area is made once and lives as long as the server */
	LWLock		grow_lock[SIFT_ROWLOCK_PARTITIONS];	/* the holders past the room of an entry of the stripe grow its MultiXactId one at a time (f2_lock_mxid.h) */
	pg_atomic_uint64 kept[SIFT_ROWLOCK_PARTITIONS];	/* the oldest updater of a committed update a stripe with chunks keeps (a FullTransactionId, 0: none), written under the stripe lock */
	pg_atomic_uint32 chunks_out;	/* the chunks the area gave and was not given back */
} SiftRowLockTable;

#define SIFT_LOCK_REL_KEY_BLKNO		0xFFFFD000U		/* the key block of the whole relation (the row block is SIFT_LOCK_REL_BULK_BLKNO) */
#define SIFT_LOCK_PART_KEY_BASE		0xFFFFD001U		/* the key block of one partition, the row block of which is SIFT_LOCK_PART_ESC_BLKNO */

StaticAssertDecl(SIFT_LOCK_PART_KEY_BASE + SIFT_LOCK_PART_ESC_SLOTS <= SIFT_LOCK_REL_BULK_BLKNO, "the key blocks end before the row blocks of the escalation");
StaticAssertDecl(SIFT_LOCK_REL_KEY_BLKNO >= 0xFFFF0000U, "the key blocks are above the blocks of a relation");

#define SIFT_ROWLOCK_REL_ROW_CAP	32768	/* rows of one relation, over all its partitions, before the heaviest partition is held, fewer where sift.backend_cache_kb is small */
#define SIFT_ROWLOCK_PART_TO_REL_AT	16		/* partitions of one relation held before the relation is */

#define SIFT_FAST_SHARDS 16
#define SIFT_ESC_STRIPES			16
#define SIFT_ESC_BUCKETS			256

typedef struct pg_attribute_aligned(64) SiftPartEscEntry
{
	RelFileLocator locator;		/* 12 */
	uint32		pad0;
	uint64		part_id;		/* SIFT_ESC_PART_ALL: the relation */
	TransactionId top_xid;
	TransactionId sub_eff_xid;	/* the (sub)transaction that took the lock */
	SubTransactionId subxid;
	uint8		mode;			/* LockTupleMode */
	uint8		flags;
	uint16		pad1;
	uint8		reserved[24];
} SiftPartEscEntry;

StaticAssertDecl(sizeof(SiftPartEscEntry) == 64, "SiftPartEscEntry must occupy one cache line");

/* The lock of a stripe of the directory, the entries in use and the coarse locks held or asked for of the keys that hash to it, in one cache line */
typedef struct pg_attribute_aligned(PG_CACHE_LINE_SIZE) SiftEscStripeHdr
{
	LWLock		lock;
	pg_atomic_uint32 coarse_active;
	uint32		n;
} SiftEscStripeHdr;

StaticAssertDecl(sizeof(SiftEscStripeHdr) == PG_CACHE_LINE_SIZE, "the header of a stripe of the directory is one cache line");

/* The one named segment of the table: both tiers and their locks, and after it the fast intentions and the dynamically sized coarse directory stripes */
typedef struct pg_attribute_aligned(PG_CACHE_LINE_SIZE) SiftFastCounts
{
	pg_atomic_uint32 active[SIFT_ESC_STRIPES];
} SiftFastCounts;

typedef struct pg_attribute_aligned(PG_CACHE_LINE_SIZE) SiftRowLockShmLayout
{
	SiftRowLockTable rows;
	SiftEscStripeHdr esc[SIFT_ESC_STRIPES];
	SiftFastCounts fast[SIFT_FAST_SHARDS];
	pg_atomic_uint32 prepared_epoch;	/* the PREPAREs of transactions that held row locks: a backend that found no prepared one asks again when it moved */
	uint32		esc_buckets;
	pg_atomic_uint64 dir_overflows;		/* DIR_PUBLISH stripe-full fallback count */
} SiftRowLockShmLayout;

StaticAssertDecl(sizeof(SiftRowLockShmLayout) % PG_CACHE_LINE_SIZE == 0, "SiftRowLockShmLayout must end on a cache line");

extern void sift_esc_init(void);
#ifdef SIFT_TESTING
extern int	sift_test_esc_buckets;
#endif

extern void sift_rowlock_spill_reset(void);

#endif	/* SIFT_TABLE_F2_LOCK_FFI_H */
