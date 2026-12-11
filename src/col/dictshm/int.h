/*
 * col/dictshm/int.h - the layout of the sharded shared table of parsed dictionaries
 *
 * Uses up to DSHM_RING_SHARDS (16) independent lock-striped ring shards and an O(1)
 * intrusive doubly-linked ring list (no global ring_lock, no O(N) memmove, no 128 KB floor).
 */
#ifndef SIFT_COL_DICTSHM_INT_H
#define SIFT_COL_DICTSHM_INT_H

#include "port/atomics.h"
#include "storage/lwlock.h"

#include "col/dictshm/dictshm.h"
#include "core/ring.h"
#include "core/shm/arena.h"

#define DSHM_MIN_BUCKETS	128
#define DSHM_MAX_BUCKETS	4096
#define DSHM_WAYS			8
#define DSHM_FLIGHT			8
#define DSHM_RING_SHARDS	16
/* places tried for a record before the write is given up: the ring is held by readers */
#define DSHM_TRIES			16
#define DSHM_MAGIC			0x44534834
/* the names carry the layout: the control table (the directory) and the ring of records */
#define DSHM_NAME			"sift_col_dict_5"
#define DSHM_RING_NAME		"sift_col_dict_ring_6"
/* All parsed dictionaries are eligible for sharing (no 128 KB floor) */
#define DSHM_MIN_BYTES		0
#define DSHM_ALIGN			64
/* the reads and misses are counted by the process number of the reader: a counter is on the line of no other reader */
#define DSHM_COUNTS			32
/* a record read this many writes ago is read again as new: the oldest of a full bucket goes, so a read writes the tick of its entry once in a while */
#define DSHM_TICK_LAG		64
#define DSHM_TRANCHE		"SiftDictShm"

typedef enum
{
	E_FREE,
	E_LIVE,
	E_STALE,					/* replaced by a newer record of its key, still read by the backends that pin it */
	E_INFLIGHT					/* ring range reserved and linked in monotonic (gen, off) order; payload copy in progress */
} EntState;

typedef struct DshmEnt
{
	/* MEM[MEM-SHM-14]: DSM shared dict dir entry (88 B; DictKey has no padding) */
	pg_atomic_uint64 orows;
	DictKey		key;
	Size		off,
				len;
	pg_atomic_uint64 tick;		/* oldest of a bucket goes when it is full */
	pg_atomic_uint32 asks;		/* times it was read, by all backends: a dictionary asked often is worth its hash table and sorted order (dict.c) */
	pg_atomic_uint32 pins;		/* backends reading the record in place: its bytes are not overwritten while there are any */
	uint32		hdr_flags;		/* the flags of the header of its record, as the writer that looks for a record with the arrays it has to make reads them */
	pg_atomic_uint32 state;		/* EntState: read without the lock of its bucket by the readers that unpin and the writers that look for room */
}			DshmEnt;
StaticAssertDecl(sizeof(DshmEnt) == 88, "DshmEnt is 88 bytes");

static inline EntState
ent_state(DshmEnt *e)
{
	return (EntState) pg_atomic_read_u32(&e->state);
}

static inline void
ent_mark(DshmEnt *e, EntState st)
{
	pg_atomic_write_u32(&e->state, st);
}

typedef struct DshmFlight
{
	Size		off,
				len;			/* a record being copied in: len 0 when the place is free */
	DictKey		key;
	uint32		flags;
}			DshmFlight;

typedef struct pg_attribute_aligned(PG_CACHE_LINE_SIZE) DshmCount
{
	pg_atomic_uint64 hits,
				misses;
} DshmCount;

typedef struct pg_attribute_aligned(PG_CACHE_LINE_SIZE) DshmBucket
{
	LWLockPadded lock;
	uint32		ghost[DSHM_WAYS];
	SiftRing	next;
} DshmBucket;

typedef struct pg_attribute_aligned(PG_CACHE_LINE_SIZE) DshmRingShard
{
	LWLockPadded lock;
	Size		base;			/* start offset inside ring[] */
	Size		size;			/* capacity in bytes of this shard's ring slice: its pages are charged as the head reaches them (DshmRingHdr) */
	Size		head;			/* next write offset within [base, base + size) */
	uint64		wrap_gen;		/* incremented on wrap to base; orders the intrusive ring list */
	int32		list_head;		/* oldest entry in shard ring (-1: empty) */
	int32		list_tail;		/* newest entry in shard ring (-1: empty) */
	DshmFlight	flight[DSHM_FLIGHT];
} DshmRingShard;

/* The first DSHM_RING_AT bytes of the ring segment; the records follow */
typedef struct DshmRingHdr
{
	SiftShmArena arena;
	Size		cap[DSHM_RING_SHARDS];	/* the bytes from the base of a shard that its pool holds: the records lie below base + cap (under the lock of the shard) */
} DshmRingHdr;

#define DSHM_RING_AT		SIFT_SHM_ARENA_STEP

typedef struct DshmRingLink
{
	int32		prev;			/* -1 if head or unlinked */
	int32		next;			/* -1 if tail or unlinked */
	uint64		gen;			/* shard wrap_gen when allocated */
	bool		linked;
} DshmRingLink;

typedef struct Dshm
{
	int			tranche;
	int			nbuckets;
	int			nshards;		/* 1..DSHM_RING_SHARDS (power of two dividing nbuckets) */
	Size		size;
	bool		ring_ready;
	pg_atomic_uint64 tick;
	DshmRingShard shard[DSHM_RING_SHARDS];
	DshmCount	count[DSHM_COUNTS] pg_attribute_aligned(PG_CACHE_LINE_SIZE);
	DshmEnt		dir[FLEXIBLE_ARRAY_MEMBER];
} Dshm;

static inline int
dshm_entries(const Dshm *s)
{
	return s->nbuckets * DSHM_WAYS;
}

static inline DshmBucket *
dshm_buckets(Dshm *s)
{
	return (DshmBucket *) TYPEALIGN(PG_CACHE_LINE_SIZE, (uintptr_t) (s->dir + dshm_entries(s)));
}

static inline DshmRingLink *
dshm_links(Dshm *s)
{
	return (DshmRingLink *) TYPEALIGN(8, (uintptr_t) (dshm_buckets(s) + s->nbuckets));
}

static inline int
dshm_shard_of_bucket(const Dshm *s, int bidx)
{
	return bidx & (s->nshards - 1);
}

static inline int
dshm_shard_of_slot(const Dshm *s, int slot)
{
	return dshm_shard_of_bucket(s, slot / DSHM_WAYS);
}

/*
 * A record, the arrays 8-aligned after the header: off[n + 1], the strings, the hash slots when the flag says so (nslots, as cdict_ready makes them), the
 * codes in byte order (n). Readers use them where they lie.
 */
typedef struct DshmHdr
{
	uint32		magic;
	uint32		n;
	uint32		nbytes;
	uint32		flags;
	uint32		nslots;
	DictKey		key;
}			DshmHdr;

#define F_BLOCKED	1
#define F_SORTED	2
#define F_SLOTS		4
#define F_ORDER		8

typedef struct Layout
{
	Size		bytes_at,
				slots_at,
				order_at,
				total;
}			Layout;

static inline bool
dshm_range_overlaps(Size a_off, Size a_len, Size b_off, Size b_len)
{
	return a_off < b_off + b_len && b_off < a_off + a_len;
}

extern Dshm *dshm_get(void);
extern bool ring_get(Dshm *s);
extern Layout layout(uint32 n, uint32 nbytes, uint32 flags, uint32 nslots);
extern void ord_drop(Dshm *s, int slot);
extern Size *ring_cap(int sh_idx);
extern SiftShmArena *ring_arena(void);
extern char *ring_at(Size off);
extern LWLock *bucket_lock_of(Dshm *s, int slot);
extern void ord_add(Dshm *s, DshmRingShard *sh, int slot, uint64 gen);
extern void ring_grow(Dshm *s, int sh_idx, Size len);
extern Size ring_cut(Dshm *s, int sh_idx, Size keep);
extern void ring_fit(Dshm *s, int sh_idx);
extern bool ring_take(Dshm *s, int sh_idx, Size len, Size *off, int *flight, int *evicted);
extern DshmEnt *bucket(Dshm *s, const DictKey *k);
extern void ent_set(DshmEnt *e, const DictKey *k, Size off, Size len, uint32 hdr_flags, uint32 asks, uint64 orows, uint64 tick);

#endif
