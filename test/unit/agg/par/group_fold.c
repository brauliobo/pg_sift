/*
 * agg/par/group_fold.c - the record of a set of no keys of a parallel aggregate: a record over 1 GB fails naming it before its buffer grows, the load of a participant counts
 * the record and tail buffers, and an export gives them back.
 */
#include "postgres.h"

#include "catalog/pg_type_d.h"
#include "utils/memutils.h"

#include "agg/par/group_fold.c"
#include "test/common/check.h"
#include "test/common/pgshim.h"

static SiftAggSpec spec;
static SiftAggCall agg[2];
static ParEnv env;
static SiftAggGroup group;
static AggSet set;
static AggAcc plain[2];
static ParLocal local;
static uint64 put_bytes;
static uint32 put_count;

void
sift_mem_release_os(Size bytes)
{
	(void) bytes;
}

bool
sift_agg_group_may_overflow(const SiftAggGroup *g)
{
	return g->may_overflow;
}

static void
put(void *arg, const uint8 *rec, uint32 len)
{
	put_bytes += len;
	put_count++;
}

/* the winner of the text MIN: len bytes in the arena */
static void
set_winner(int idx, uint32 len)
{
	SiftTextSlot *slot = (SiftTextSlot *) &plain[idx];

	if (group.tx.cx == NULL)
		group.tx = (SiftTextArena) {.cx = CurrentMemoryContext};
	*slot = (SiftTextSlot) {.n = 1,.v0 = (uintptr_t) sift_tarena_resize(&group.tx, NULL, 0, len),.v1 = len};
}

/* a participant whose one aggregate is a text MIN, its winner of len bytes in the arena */
static void
local_with_winner(uint32 len)
{
	MemoryContext cx = AllocSetContextCreate(CurrentMemoryContext, "sift agg parallel state", ALLOCSET_SMALL_SIZES);

	agg[0] = (SiftAggCall) {.kind = SAGG_MIN,.arg = {.typid = TEXTOID}};
	spec.naggs = 1;
	spec.agg = agg;
	env = (ParEnv) {.spec = &spec,.has_tail = true};
	group = (SiftAggGroup) {.spec = &spec,.cx = cx,.nsets = 1,.set = &set};
	set = (AggSet) {.owner = &group,.plain = plain};
	group.tx = (SiftTextArena) {.cx = cx};
	set_winner(0, len);
	local = (ParLocal) {.env = &env,.g = &group,.cx = cx};
	sift_hbytes_init(&local.tail, cx);
	put_bytes = 0;
	put_count = 0;
}

static void
local_with_two_winners(uint32 len0, uint32 len1)
{
	MemoryContext cx = AllocSetContextCreate(CurrentMemoryContext, "sift agg parallel state", ALLOCSET_SMALL_SIZES);

	agg[0] = (SiftAggCall) {.kind = SAGG_MIN,.arg = {.typid = TEXTOID}};
	agg[1] = (SiftAggCall) {.kind = SAGG_MAX,.arg = {.typid = TEXTOID}};
	spec.naggs = 2;
	spec.agg = agg;
	env = (ParEnv) {.spec = &spec,.has_tail = true};
	group = (SiftAggGroup) {.spec = &spec,.cx = cx,.nsets = 1,.set = &set};
	set = (AggSet) {.owner = &group,.plain = plain};
	group.tx = (SiftTextArena) {.cx = cx};
	set_winner(0, len0);
	set_winner(1, len1);
	local = (ParLocal) {.env = &env,.g = &group,.cx = cx};
	sift_hbytes_init(&local.tail, cx);
	put_bytes = 0;
	put_count = 0;
}

static void
export_set(void *arg)
{
	export_plain(&local, 0, put, NULL);
}

static void
test_record_over_1gb_fails_before_it_grows(void)
{
	local_with_winner((uint32) MaxAllocSize - 16);
	SIFT_CHECK(!pgshim_try(export_set, NULL));
	SIFT_CHECKF(pgshim_sqlstate == ERRCODE_PROGRAM_LIMIT_EXCEEDED && strstr(pgshim_errmsg, "over 1 GB") != NULL, "%s", pgshim_errmsg);
	SIFT_CHECKF(local.rec_cap == 0, "the record buffer did not grow: %zu", local.rec_cap);
	pgshim_reset();
}

static void
test_export_gives_back_its_buffers(void)
{
	const uint32 wide = 8 << 20;
	SiftAggRecSink sink = {.put = put};
	uint64		before;

	local_with_winner(wide);
	before = par_local_load(&local);
	record_room(&local, wide);
	sift_hbytes_room(&local.tail, wide);
	SIFT_CHECKF(par_local_load(&local) >= before + 2 * (uint64) wide, "the load counts the record and the tail: %llu after %llu", (unsigned long long) par_local_load(&local),
				(unsigned long long) before);
	par_local_export(&local, &sink);
	SIFT_CHECKF(put_bytes > wide, "the record went: %llu", (unsigned long long) put_bytes);
	SIFT_CHECKF(local.rec_cap == 0 && local.rec == NULL, "the record buffer is given back: %zu", local.rec_cap);
	SIFT_CHECKF(local.tail.cap < wide, "the tail is given back: %zu", local.tail.cap);
	SIFT_CHECKF(par_local_load(&local) < wide, "the load after the export: %llu", (unsigned long long) par_local_load(&local));
	pgshim_reset();
}

static void
test_multi_text_winners_stream_over_1gb(void)
{
	const uint32 half = 600U << 20;
	SiftAggRecSink sink = {.put = put};

	local_with_two_winners(half, half);
	par_local_export(&local, &sink);
	SIFT_CHECKF(put_count == 2, "two >64 MiB winners stream as 2 records: %u", put_count);
	SIFT_CHECKF(put_bytes > (uint64) half * 2, "both winners streamed: %llu", (unsigned long long) put_bytes);
	pgshim_reset();
}

static void
test_presize_not_clamped_at_16384(void)
{
	spec = (SiftAggSpec) {.nkeys = 1,.naggs = 1,.agg = agg};
	agg[0] = (SiftAggCall) {.kind = SAGG_COUNT_STAR};
	env = (ParEnv) {.spec = &spec,.lean = false};
	set = (AggSet) {.owner = &group,.nk = 1};
	group = (SiftAggGroup) {.spec = &spec,.cx = CurrentMemoryContext,.nsets = 1,.set = &set,.budget = 64u << 20,.stride = sizeof(AggAcc)};
	sift_ht_init(&set.ht, SIFT_HT_MIN_SLOTS);
	local = (ParLocal) {.env = &env,.g = &group,.cx = CurrentMemoryContext};
	par_local_presize(&local, 65536);
	SIFT_CHECKF(set.ht.capacity >= 65536, "par_local_presize capacity=%u, expected >= 65536", set.ht.capacity);
	sift_ht_destroy(&set.ht);
	pgshim_reset();
}

int
main(void)
{
	pgshim_keep();
	test_export_gives_back_its_buffers();
	test_record_over_1gb_fails_before_it_grows();
	test_multi_text_winners_stream_over_1gb();
	test_presize_not_clamped_at_16384();
	return sift_check_summary();
}
