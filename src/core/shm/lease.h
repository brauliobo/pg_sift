/*
 * core/shm/lease.h - what a writer of a relation takes from Block 0 in advance, so that the commit of a part asks Block 0 for nothing but its own manifest record.
 *
 * A slot of a table in dynamic shared memory belongs to one relation file. It leases the generations of parts in chunks of SIFT_LEASE_GEN_CHUNK and the virtual blocks of a sift_table in chunks of
 * SIFT_LEASE_VBLOCK_CHUNK: the backends take their numbers from a chunk with one compare-and-swap, and the one that finds the chunk used up asks Block 0 for the next, once, under the lock of the slot.
 * The numbers a slot hands out grow with time, as the ones Block 0 handed out one by one did, so the parts of a partition stay in the order of their generations. A slot that is given to
 * another relation, or a server that restarts, loses what is left of its chunks: a number is never used twice and never promised twice.
 *
 * The slot also holds up to SIFT_LEASE_PAGES pages of the metadata slabs that a writer took in one record of the allocator root (Block 1, no Block 0) and has not used yet. They are allocated
 * and named by nothing: whoever looks for the pages that nothing names (the orphan sweep, the check of the blocks) first gives them back (sift_lease_page_drain). The record names the window they
 * were taken from (core/f2/fsm/fsm.h, pool_lo and pool_mask), so that the pages a restart or a crash takes from the pool are not taken for a leak by the check of the blocks and are freed by the sweep.
 *
 * Where the table cannot be had (no room in the shared memory) every call asks the owner of the numbers, one request at a time.
 */
#ifndef SIFT_SHM_LEASE_H
#define SIFT_SHM_LEASE_H

#include "postgres.h"

#include "storage/block.h"

#define SIFT_LEASE_SLOTS			4096
#define SIFT_LEASE_PAGES			32

typedef enum SiftLeaseKind
{
	SIFT_LEASE_GEN,
	SIFT_LEASE_VBLOCK
} SiftLeaseKind;

/* Reserves `want` numbers in the owner (Block 0, logged) and returns the first; *got of them (at most want) are reserved, and an ERROR where there are none */
typedef uint64 (*SiftLeaseGrow) (void *arg, uint64 want, uint64 *got);

/*
 * A run of numbers of the kind for the relation file: the first of them. It holds n, or fewer (*got, at least min) when the chunk has no more and the next one is not worth waiting for; what is
 * left of a chunk that holds less than min is given up. grow reserves a chunk in the owner when the slot has none that holds min, or where there is no slot.
 */
extern uint64 sift_lease_take(SiftLeaseKind kind, const RelFileLocator *loc, uint64 n, uint64 min, SiftLeaseGrow grow, void *arg, uint64 *got);
/* n numbers of the kind from the chunk the slot of the file holds, all of them or none (false): the owner is never asked for a chunk */
extern bool sift_lease_take_try(SiftLeaseKind kind, const RelFileLocator *loc, uint64 n, uint64 *first);

/* n pages of the pool of the file, all of them or none (false): one compare-and-swap, no lock */
extern bool sift_lease_page_take(const RelFileLocator *loc, BlockNumber *blks, int n);

/* Where a writer locks Block 0 exclusively (counted by the testing library: sift._test_lease_block0_x) */
typedef enum SiftBlock0Site
{
	SIFT_B0_COUNTER,
	SIFT_B0_FSM,
	SIFT_B0_VBLOCK,
	SIFT_B0_PUBLISH,
	SIFT_B0_SITES
} SiftBlock0Site;

#ifdef SIFT_TESTING
extern uint64 sift_lease_block0_x_locks[SIFT_B0_SITES];
#define SIFT_NOTE_BLOCK0_X(site)	(sift_lease_block0_x_locks[site]++)
#else
#define SIFT_NOTE_BLOCK0_X(site)	((void) 0)
#endif

#endif							/* SIFT_SHM_LEASE_H */
