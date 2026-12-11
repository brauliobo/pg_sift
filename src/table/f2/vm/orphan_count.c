/*
 * table/f2/vm/orphan_count.c - per-relation counts of the TIDs that aborted writers left in the indexes of a sift_table.
 *
 * A shared hash keyed by (database, relation) holds, for the sift_tables written or vacuumed since the server started, the orphans noted since the last VACUUM that
 * swept them, and whether a VACUUM swept them in this server's life. The counts live in memory only: the orphans of a transaction that rolled back before a restart,
 * a crash, or on the primary of a promoted standby are counted nowhere. So a table is swept by the first VACUUM after the start (an entry it does not find is a table
 * never swept since), and later only when an orphan was noted. A writer makes the entry at its first row of a table (a lookup under a shared lock when it is there
 * already), so the note at abort or exit takes no new memory; an abort that finds no entry needs no note, since the next VACUUM sweeps the table anyway.
 *
 * A shard keeps at most ORPHAN_SHARD_CAP entries: a new one drops another, whose table is then swept once more. Entries of dropped tables or databases are never
 * removed but dropped that way, and a full area costs sweeps, never a write. Each entry carries the number of its making, so a VACUUM records the sweep it did only
 * on the entry it read before (not on one made after a drop that lost the orphans noted during the sweep).
 *
 * PREPARE writes the rows of the transaction to the table, so a ROLLBACK PREPARED leaves dead rows that VACUUM removes with their index entries, not orphans. The rows
 * a prepared transaction wrote to a table it then drops go with the drop, while a rollback keeps the table: the drop notes an orphan.
 */
#include "postgres.h"

#include "miscadmin.h"
#include "utils/rel.h"

#include "core/hash.h"
#include "core/shm/dhash.h"
#include "core/shm/dsmreg.h"
#include "table/f2/tbl.h"
#include "table/f2/vm/vm.h"

#define ORPHAN_DSM_NAME		"sift_vm_orphans"
#define ORPHAN_TRANCHE		"SiftVmOrphans"
#ifndef ORPHAN_SHARD_CAP
#define ORPHAN_SHARD_CAP	1024	/* 64 shards: 65 536 tables, about 6 MB */
#endif

typedef struct OrphanKey
{
	Oid			db;
	Oid			rel;
} OrphanKey;

typedef struct OrphanCount
{
	pg_atomic_uint32 orphans;
	pg_atomic_uint32 swept;		/* a VACUUM swept the table since the server started */
	uint64		made;			/* set once, under the exclusive lock of the shard */
} OrphanCount;

typedef struct OrphanShm
{
	int			tranche;
	pg_atomic_uint64 made;
	SiftShmDHashCtrl counts;
} OrphanShm;

static OrphanShm *orphan_ctrl;
static SiftShmDHashLocal orphan_loc;

static inline OrphanKey
orphan_key(Oid rel)
{
	return (OrphanKey) {.db = MyDatabaseId,.rel = rel};
}

static inline uint64
orphan_hash(const OrphanKey *k)
{
	return sift_fmix64(((uint64) k->db << 32) | k->rel);
}

static void
orphan_shm_init(SIFT_DSM_INIT_ARGS)
{
	OrphanShm  *s = (OrphanShm *) ptr;

	memset(s, 0, sizeof(*s));
	s->tranche = sift_tranche_new(ORPHAN_TRANCHE);
	pg_atomic_init_u64(&s->made, 0);
	sift_shm_dhash_ctrl_init(&s->counts, s->tranche, sizeof(OrphanKey), sizeof(OrphanCount));
}

static bool
orphan_attach(void)
{
	if (orphan_ctrl == NULL)
	{
		/* MEM[MEM-SHM-28]: DSM/DSA per-relation vm orphan counts sift_vm_orphans */
		orphan_ctrl = sift_dsm_try(ORPHAN_DSM_NAME, sizeof(OrphanShm), orphan_shm_init);
		if (orphan_ctrl == NULL)
			return false;
		sift_tranche_register(orphan_ctrl->tranche, ORPHAN_TRANCHE);
	}
	return sift_shm_dhash_attach(&orphan_loc, &orphan_ctrl->counts, true, "sift cache vm orphans");
}

static void
orphan_make(void *val, bool created, void *arg pg_attribute_unused())
{
	OrphanCount *c = val;

	if (!created)
		return;
	pg_atomic_init_u32(&c->orphans, 0);
	pg_atomic_init_u32(&c->swept, 0);
	c->made = pg_atomic_add_fetch_u64(&orphan_ctrl->made, 1);
}

static void
orphan_nop(void *val pg_attribute_unused(), void *arg pg_attribute_unused())
{
}

static void
orphan_add(void *val, void *arg pg_attribute_unused())
{
	pg_atomic_fetch_add_u32(&((OrphanCount *) val)->orphans, 1);
}

/* The entry of the relation, made when missing; false when the area has no room, which the next VACUUM answers with a sweep */
static bool
orphan_ensure(const OrphanKey *k)
{
	return orphan_attach() && (sift_shm_dhash_visit(&orphan_loc, k, orphan_hash(k), orphan_nop, NULL) ||
							   sift_shm_dhash_insert_capped(&orphan_loc, k, orphan_hash(k), ORPHAN_SHARD_CAP, orphan_make, NULL));
}

void
sift_tbl_vm_orphan_ensure(Oid relid)
{
	OrphanKey	k = orphan_key(relid);

	(void) orphan_ensure(&k);
}

void
sift_tbl_vm_orphan_note(Oid relid)
{
	OrphanKey	k = orphan_key(relid);

	if (orphan_ensure(&k))
		(void) sift_shm_dhash_visit(&orphan_loc, &k, orphan_hash(&k), orphan_add, NULL);
}

void
sift_tbl_vm_orphan_note_ensured(Oid relid)
{
	OrphanKey	k = orphan_key(relid);

	if (orphan_loc.area != NULL)
		(void) sift_shm_dhash_visit(&orphan_loc, &k, orphan_hash(&k), orphan_add, NULL);
}

void
sift_tbl_vm_orphan_dropping(Oid relid)
{
	if (sift_tbl_tid_written(relid))
		sift_tbl_vm_orphan_note(relid);
}

static void
orphan_read(void *val, void *arg)
{
	OrphanCount *c = val;
	SiftVmOrphanSeen *seen = arg;

	seen->orphans = pg_atomic_read_u32(&c->orphans);
	seen->swept = pg_atomic_read_u32(&c->swept) != 0;
	seen->made = c->made;
}

SiftVmOrphanSeen
sift_tbl_vm_orphan_read(Relation rel)
{
	OrphanKey	k = orphan_key(RelationGetRelid(rel));
	SiftVmOrphanSeen seen = {0};

	if (orphan_ensure(&k))
		(void) sift_shm_dhash_visit(&orphan_loc, &k, orphan_hash(&k), orphan_read, &seen);
	return seen;
}

typedef struct OrphanClear
{
	SiftVmOrphanSeen seen;
	bool		cleared;
} OrphanClear;

static void
orphan_clear_seen(void *val, void *arg)
{
	OrphanCount *c = val;
	OrphanClear *clear = arg;

	if (c->made != clear->seen.made)
		return;
	pg_atomic_write_u32(&c->swept, 1);
	clear->cleared = pg_atomic_compare_exchange_u32(&c->orphans, &clear->seen.orphans, 0);
}

bool
sift_tbl_vm_orphan_clear(Relation rel, SiftVmOrphanSeen seen)
{
	OrphanKey	k = orphan_key(RelationGetRelid(rel));
	OrphanClear clear = {.seen = seen};

	if (seen.made != 0 && orphan_attach())
		(void) sift_shm_dhash_visit(&orphan_loc, &k, orphan_hash(&k), orphan_clear_seen, &clear);
	return clear.cleared;
}
