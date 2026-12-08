/*
 * test/unit/core/shm/lease.c - the slots of the lease table of core/shm/lease.c: two backends that claim a slot for one relation file at once end with one slot of it, and the word of the page pool
 * of a slot is never the same after a filling as after the one before, however many fillings the slot has had (a pop that read the word before a drain and a filling must fail its swap). A claim
 * gives up a slot that holds no pages before one that does, a probe window of busy pools still finds a slot, a file that is gone (or the files of a database) give their slots back at once, and a
 * backend that exits while it fills a pool ends the filling. A backend that found a pool empty and wins the filling after another backend filled the pool, or after the slot went to
 * another file, does not fill it. VACUUM reads the cursor of the vblocks before the runs counted with no slot: a run counted in between starts at the cursor it read or later.
 */
#define SIFT_S49_STANDALONE 1

#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "test/common/bench.h"

#include "port/atomics.h"
#include "core/shm/manifest_int.h"

/* What another backend does just before the code under test swaps (or reads) the atomic at a place */
static volatile void *hook_at;
static void (*hook) (void);

static void
hook_fire(volatile void *p)
{
	if (hook != NULL && p == hook_at)
	{
		void		(*fn) (void) = hook;

		hook = NULL;
		fn();
	}
}

static inline bool
hooked_cas_u32(volatile pg_atomic_uint32 *p, uint32 *expected, uint32 newval)
{
	hook_fire(p);
	return pg_atomic_compare_exchange_u32(p, expected, newval);
}

static inline uint64
hooked_read_u64(volatile pg_atomic_uint64 *p)
{
	hook_fire(p);
	return pg_atomic_read_u64(p);
}

#undef pg_atomic_compare_exchange_u32
#undef pg_atomic_read_u64
#define pg_atomic_compare_exchange_u32 hooked_cas_u32
#define pg_atomic_read_u64 hooked_read_u64

#include "core/shm/lease.c"
#include "core/shm/lease_retired.c"

#include "test/unit/core/shm/stub_lwlock.h"

StaticAssertDecl(offsetof(SiftMetaLeaseTable, slot) == PG_CACHE_LINE_SIZE, "the claim lock lies in the line of the tranche: the table keeps its size");

sigjmp_buf *PG_exception_stack;
ErrorContextCallback *error_context_stack;

static int orphan_notes;
static RelFileLocator last_orphan_loc;

void
sift_fsm_note_orphans(const RelFileLocator *loc)
{
	orphan_notes++;
	last_orphan_loc = *loc;
}

void
sift_xact_track_file(const RelFileLocator *loc)
{
}

static bool claim_inside_clock;
static pg_on_exit_callback exit_cb;

void
before_shmem_exit(pg_on_exit_callback function, Datum arg)
{
	SIFT_CHECKF(exit_cb == NULL || exit_cb == function, "one exit callback for the leases");
	exit_cb = function;
}
static TimestampTz clock_now = 1000;
static Table *tid_table;

Table *
sift_shm_registry(void)
{
	return tid_table;
}

static const RelFileLocator test_loc = {.spcOid = 1663,.dbOid = 5,.relNumber = 16384};

/* The other backend claims the slot of the file while this one reads the clock in slot_claim, after it found no slot and before it looks at the window */
TimestampTz
GetCurrentTimestamp(void)
{
	if (claim_inside_clock)
	{
		uint64		seq;

		claim_inside_clock = false;
		SIFT_CHECKF(slot_get(lease_table, &test_loc, &seq) != NULL, "the backend that comes between claims a slot");
	}
	return __atomic_add_fetch(&clock_now, 1, __ATOMIC_RELAXED);
}

void *
sift_dsm_try(const char *name, Size size, SiftDsmInit init)
{
	return stub_segment(size, init);
}

static void
fresh_table(void)
{
	if (lease_table != NULL)
		free(lease_table);
	lease_table = NULL;
	lease_tried = false;
	SIFT_CHECK(lease_registry() != NULL);
}

static int
slots_of(const RelFileLocator *loc)
{
	int			n = 0;

	for (int i = 0; i < SIFT_LEASE_SLOTS; i++)
		n += lease_table->slot[i].live && RelFileLocatorEquals(lease_table->slot[i].locator, *loc);
	return n;
}

static void
test_claim_between(void)
{
	uint64		seq;

	fresh_table();
	claim_inside_clock = true;
	SIFT_CHECK(slot_get(lease_table, &test_loc, &seq) != NULL);
	SIFT_CHECKF(slots_of(&test_loc) == 1, "a claim that another came between leaves %d slots of the file", slots_of(&test_loc));
}

static pg_atomic_uint32 race_go;

static void
race_worker(void *arg pg_attribute_unused(), int w pg_attribute_unused())
{
	uint64		seq;

	pg_atomic_fetch_add_u32(&race_go, 1);
	while (pg_atomic_read_u32(&race_go) < 2)
		;
	(void) slot_get(lease_table, &test_loc, &seq);
}

static void
test_claim_race(void)
{
	int			worst = 0;

	for (int round = 0; round < 2000; round++)
	{
		fresh_table();
		pg_atomic_init_u32(&race_go, 0);
		unit_run_workers(2, race_worker, NULL);
		worst = Max(worst, slots_of(&test_loc));
	}
	SIFT_CHECKF(worst == 1, "two backends that claim at once leave %d slots of the file", worst);
}

static void
test_fills_wrap(void)
{
	uint64		seq,
				last = 0;
	bool		lost = false;
	SiftMetaLeaseSlot *s;
	BlockNumber blk = 77,
				got[SIFT_LEASE_PAGES];
	int			repeats = 0,
				zeros = 0;

	fresh_table();
	SIFT_CHECK((s = slot_get(lease_table, &test_loc, &seq)) != NULL);
	for (int i = 0; i < 65540; i++)
	{
		uint64		w;

		SIFT_CHECK(sift_lease_page_room(&test_loc, &lost));
		SIFT_CHECK(lost == (i == 0));
		SIFT_CHECK(sift_lease_page_fill(&blk, 1) == 1);
		w = pg_atomic_read_u64(&s->pool.word);
		repeats += w == last;
		zeros += POOL_FILLS(w) == 0;
		last = w;
		SIFT_CHECK(sift_lease_page_drain(&test_loc, got) == 1 && got[0] == blk);
	}
	SIFT_CHECKF(repeats == 0, "the word of the pool is the one of the filling before %d times in 65540 fillings", repeats);
	SIFT_CHECKF(zeros == 0, "the fillings read 0 (a pool never filled) %d times", zeros);
}

/* A slot of the window of test_loc taken by another file, live, its tick `tick` and holding a page where pages is true */
static SiftMetaLeaseSlot *
occupy(int probe, uint64 tick, bool pages)
{
	SiftMetaLeaseSlot *s = lease_slot_at_probe(lease_table, &test_loc, probe);
	RelFileLocator other = {.spcOid = 1663,.dbOid = 5,.relNumber = 900000 + probe};

	slot_reset(s, &other, 1, (TimestampTz) tick);
	pg_atomic_write_u64(&s->seq, 2);
	if (pages)
		pg_atomic_write_u64(&s->pool.word, POOL_WORD(SEQ_CLAIM(2), 1, 1));
	return s;
}

static void
test_victim_retires_pages(void)
{
	uint64		seq;
	SiftMetaLeaseSlot *paged;
	RelFileLocator victim;
	BlockNumber pages[SIFT_LEASE_PAGES];

	fresh_table();
	pg_atomic_write_u32(&occupy(0, 1, false)->pool.filling, 1);
	paged = occupy(1, 2, true);
	victim = paged->locator;
	pg_atomic_write_u32(&paged->pool.page[0], 77);
	for (int p = 2; p < SIFT_LEASE_PROBES; p++)
		(void) occupy(p, 3, false);
	SIFT_CHECK(slot_claim(lease_table, &test_loc, &seq) == paged);
	SIFT_CHECK(sift_lease_retired_drain(&victim, pages) == 1 && pages[0] == 77);
	SIFT_CHECK(sift_lease_retired_drain(&victim, pages) == -1);
}

static void
test_busy_window(void)
{
	uint64		seq;

	fresh_table();
	for (int p = 0; p < 8; p++)
		(void) occupy(p, (uint64) clock_now + 1000, true);
	SIFT_CHECKF(slot_claim(lease_table, &test_loc, &seq) != NULL, "a file finds a slot past 8 slots whose pools are busy");
}

static void
test_invalidate(void)
{
	uint64		seq;
	bool		lost;
	BlockNumber blk = 42,
				got;
	SiftMetaLeaseSlot *s;
	RelFileLocator other_db = {.spcOid = 1663,.dbOid = 6,.relNumber = 16384},
				same_db = {.spcOid = 1663,.dbOid = 5,.relNumber = 16390};

	fresh_table();
	SIFT_CHECK((s = slot_get(lease_table, &test_loc, &seq)) != NULL);
	SIFT_CHECK(sift_lease_page_room(&test_loc, &lost) && sift_lease_page_fill(&blk, 1) == 1);
	sift_lease_invalidate(&test_loc);
	SIFT_CHECKF(slot_find(lease_table, &test_loc, &seq) == NULL && !s->live, "a file that is gone has no slot");
	SIFT_CHECKF(!sift_lease_page_pop(&test_loc, &got), "and no page of its pool is handed out");

	SIFT_CHECK(slot_get(lease_table, &test_loc, &seq) != NULL && slot_get(lease_table, &same_db, &seq) != NULL && slot_get(lease_table, &other_db, &seq) != NULL);
	sift_lease_invalidate_db(5);
	SIFT_CHECKF(slots_of(&test_loc) == 0 && slots_of(&same_db) == 0, "the files of a database that is gone have no slot");
	SIFT_CHECKF(slots_of(&other_db) == 1, "the files of another database keep theirs");
}

static void
test_exit_while_filling(void)
{
	uint64		seq;
	bool		lost;
	SiftMetaLeaseSlot *s;

	fresh_table();
	SIFT_CHECK((s = slot_get(lease_table, &test_loc, &seq)) != NULL);
	SIFT_CHECK(sift_lease_page_room(&test_loc, &lost));
	SIFT_CHECKF(exit_cb != NULL, "a backend that fills a pool has an exit callback");
	if (exit_cb != NULL)
		exit_cb(1, (Datum) 0);
	SIFT_CHECKF(pg_atomic_read_u32(&s->pool.filling) == 0, "a backend that exits while it fills the pool ends the filling");
	SIFT_CHECKF(sift_lease_page_room(&test_loc, &lost), "and another backend fills it");
	(void) sift_lease_page_fill(NULL, 0);
}


static SiftMetaLeaseSlot *room_slot;

static void
other_fills(void)
{
	bool		lost;
	BlockNumber blks[4] = {10, 11, 12, 13};

	SIFT_CHECK(sift_lease_page_room(&test_loc, &lost) && sift_lease_page_fill(blks, 4) == 4);
}

static void
slot_goes(void)
{
	sift_lease_invalidate(&test_loc);
}

/* The backend reads the pool empty; before it swaps the filling flag another backend fills the pool (or the slot goes): it gives the filling up */
static void
room_after(void (*between) (void), const char *what)
{
	uint64		seq;
	bool		lost = false,
				room;

	fresh_table();
	SIFT_CHECK((room_slot = slot_get(lease_table, &test_loc, &seq)) != NULL);
	hook_at = &room_slot->pool.filling;
	hook = between;
	room = sift_lease_page_room(&test_loc, &lost);
	SIFT_CHECKF(hook == NULL, "the other backend came between");
	SIFT_CHECKF(!room, "a backend that read the pool empty fills it after %s (%u pages in it)", what, POOL_MASK(pg_atomic_read_u64(&room_slot->pool.word)));
	SIFT_CHECKF(pg_atomic_read_u32(&room_slot->pool.filling) == 0, "the backend that gave the filling up after %s leaves the pool to fill", what);
}

static void
test_room_rechecks(void)
{
	room_after(other_fills, "another filled it");
	room_after(slot_goes, "the slot went");
}

static SiftMetaLeaseSlot *cursor_slot;

/* A backend with no lease slot counts itself and takes a run of vblocks from the cursor */
static void
unleased_run(void)
{
	pg_atomic_fetch_add_u32(unleased_of(tid_table, &test_loc), 1);
	pg_atomic_write_u64(&cursor_slot->vb_cur, 150);
}

static void
test_floor_reads_cursor_first(void)
{
	uint64		seq,
				floor = 0;

	fresh_table();
	tid_table = aligned_alloc(PG_CACHE_LINE_SIZE, TYPEALIGN(PG_CACHE_LINE_SIZE, sizeof(Table)));
	memset(tid_table, 0, sizeof(Table));
	SIFT_CHECK((cursor_slot = slot_get(lease_table, &test_loc, &seq)) != NULL);
	pg_atomic_write_u64(&cursor_slot->vb_end, 1000);
	pg_atomic_write_u64(&cursor_slot->vb_cur, 50);
	hook_at = &cursor_slot->vb_cur;
	hook = unleased_run;
	SIFT_CHECK(sift_shm_tid_lease_floor(&test_loc, 1000, &floor));
	SIFT_CHECKF(hook == NULL, "the backend with no slot came between");
	SIFT_CHECKF(floor <= 50, "the floor is %llu past the run [50, 150) of a backend with no slot", (unsigned long long) floor);
	free(tid_table);
	tid_table = NULL;
}

static void
test_retired_pool_eviction(void)
{
	RelFileLocator loc = {.spcOid = 1663,.dbOid = 5,.relNumber = 10000};
	BlockNumber pages[SIFT_LEASE_PAGES] = {55, 56};
	BlockNumber got[SIFT_LEASE_PAGES];
	RelFileLocator zero_victim = {.spcOid = 1663,.dbOid = 5,.relNumber = 1};
	RelFileLocator full_loc = {.spcOid = 1663,.dbOid = 5,.relNumber = 2};
	RelFileLocator discarded;
	uint32		base_h;

	fresh_table();
	orphan_notes = 0;
	base_h = retired_hash(&loc);

	/* Fill the probe window of `loc`: slot 0 has n == 0, slots 1..31 have n == 1 */
	for (int p = 0; p < SIFT_RETIRED_PROBES; p++)
	{
		SiftRetiredPool *s = retired_slot_at(&lease_table->retired, base_h, p);

		s->locator = (RelFileLocator) {.spcOid = 1663,.dbOid = 5,.relNumber = (Oid) (50000 + p)};
		s->n = p == 0 ? 0 : 1;
		s->stamp = (uint32) (p + 1);
		s->pages[0] = (BlockNumber) (100 + p);
		if (p == 0)
			zero_victim = s->locator;
		pg_atomic_fetch_add_u32(&lease_table->retired.count, 1);
	}
	lease_table->retired.shard[retired_shard_of(base_h)].seq = SIFT_RETIRED_PROBES;

	/* Inserting `loc` with n=2 must evict the n=0 slot, preserving all n>0 slots */
	SIFT_CHECK(sift_retired_pool_put(&lease_table->retired, &loc, pages, 2, &discarded));
	SIFT_CHECK(RelFileLocatorEquals(discarded, zero_victim));
	SIFT_CHECK(sift_retired_pool_take(&lease_table->retired, &zero_victim, got) == -1);

	/* Find a distinct locator with the same shard & starting offset so it shares the full probe window */
	while ((retired_hash(&full_loc) & (SIFT_RETIRED_SLOTS - 1)) != (base_h & (SIFT_RETIRED_SLOTS - 1)))
		full_loc.relNumber++;

	/* Now all SIFT_RETIRED_PROBES slots have n>0; next put discards without OOM */
	SIFT_CHECK(sift_retired_pool_put(&lease_table->retired, &full_loc, pages, 2, &discarded));
	SIFT_CHECK(RelFileLocatorEquals(discarded, full_loc));
	SIFT_CHECK(sift_retired_pool_take(&lease_table->retired, &loc, got) == 2 && got[0] == 55 && got[1] == 56);

	/* Stress > SIFT_RETIRED_SLOTS * 2 evictions through slot_claim: never OOMs, notes orphans when probe windows fill */
	fresh_table();
	orphan_notes = 0;
	for (uint32 i = 1; i <= SIFT_LEASE_SLOTS + 2500; i++)
	{
		RelFileLocator cur = {.spcOid = 1663,.dbOid = 5,.relNumber = 200000 + i};
		uint64		seq;
		SiftMetaLeaseSlot *s = slot_get(lease_table, &cur, &seq);

		SIFT_CHECK(s != NULL);
		pg_atomic_write_u64(&s->pool.word, POOL_WORD(SEQ_CLAIM(seq), 1, 1));
		pg_atomic_write_u32(&s->pool.page[0], i);
	}
	SIFT_CHECKF(orphan_notes > 0, "stressing beyond SIFT_RETIRED_SLOTS notes orphans on fallback discard");
}

int
main(void)
{
	test_victim_retires_pages();
	test_busy_window();
	test_invalidate();
	test_exit_while_filling();
	test_claim_between();
	test_claim_race();
	test_fills_wrap();
	test_floor_reads_cursor_first();
	test_room_rechecks();
	test_retired_pool_eviction();
	return sift_check_summary();
}
