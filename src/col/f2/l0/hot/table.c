/*
 * col/f2/l0/hot/table.c - the shared table of the hot directories and the entries this backend holds (col/f2/l0/hot/int.h).
 */
#include "col/f2/l0/hot/int.h"

#define HELD_MAX		8

static SiftL0Table *table;

/* The entries this backend holds (nested: a writer that holds one flushes the directory, which holds it again): an exit that no PG_FINALLY sees (FATAL) gives them back, or no other partition gets them */
static SiftL0ShardShm *held[HELD_MAX];
static int	nheld;

static void
release_held(int code, Datum arg)
{
	while (nheld > 0)
		sift_l0_hot_unpin(held[--nheld]);
}

static SiftL0ShardShm *
hold(SiftL0ShardShm *e)
{
	if (e != NULL)
	{
		SIFT_INVARIANT(nheld < HELD_MAX, "sift: a backend holds at most %d entries of the hot partitions", HELD_MAX);
		held[nheld++] = e;
	}
	return e;
}

void
hot_unhold(SiftL0ShardShm *e)
{
	int			i = nheld - 1;

	while (held[i] != e)
		i--;
	held[i] = held[--nheld];
	sift_l0_hot_unpin(e);
}

SiftL0ShardShm *
hot_find_held(SiftL0Table *t, Relation rel, uint64 part_id)
{
	return hold(t != NULL ? sift_l0_hot_find(&t->hot, &rel->rd_locator, part_id) : NULL);
}

SiftL0ShardShm *
hot_claim_held(SiftL0Table *t, Relation rel, uint64 part_id)
{
	return hold(sift_l0_hot_claim(&t->hot, &rel->rd_locator, part_id));
}

static SiftL0Table *
table_base(void *raw)
{
	return (SiftL0Table *) TYPEALIGN(PG_CACHE_LINE_SIZE, raw);
}

static void
table_init(SIFT_DSM_INIT_ARGS)
{
	SiftL0Table *t = table_base(ptr);

	memset(t, 0, sizeof(*t));
	sift_l0_gc_init(&t->gc);
	sift_l0_hot_init(&t->hot, sift_tranche_new(TRANCHE_NAME));
}

/* NULL where the system has no memory for the table: no partition is hot then, and writers keep to the lock of the partition */
SiftL0Table *
hot_table_try(void)
{
	if (table == NULL)
	{
		void	   *raw = sift_dsm_try(TABLE_NAME, sizeof(SiftL0Table) + PG_CACHE_LINE_SIZE, table_init);

		if (raw == NULL)
			return NULL;
		sift_shm_register_before_exit(release_held, 0);
		table = table_base(raw);
		sift_tranche_register(table->hot.claim_lock.tranche, TRANCHE_NAME);
	}
	return table;
}
