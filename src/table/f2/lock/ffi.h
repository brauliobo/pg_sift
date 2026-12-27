#ifndef SIFT_TABLE_F2_LOCK_FFI_H
#define SIFT_TABLE_F2_LOCK_FFI_H

#include "postgres.h"
#include "access/tableam.h"
#include "storage/lock.h"
#include "access/multixact.h"
#include "utils/rel.h"
#include "table/f2/lock/rowlock.h"
#include "access/transam.h"
#include "common/hashfn.h"
#include "utils/dsa.h"

#define SIFT_F2_ROW_2PC_LOCK_BLKNO	0xFFFFF810U		/* between the F2 locks and the compaction locks of core/part_lock.h */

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

#endif
