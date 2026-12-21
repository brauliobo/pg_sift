/*
 * test/unit/agg/par/dist.c - mid-batch 32 MiB flush of o->recs and uint16 slot IDs in agg/par/dist.c.
 */
#include "postgres.h"

#include "agg/par/dist.c"
#include "core/cpu.h"
#include "test/common/check.h"
#include "test/common/pgshim.h"

SiftCpu		sift_cpu = {0};
static uint64 emitted_recs;
static uint32 last_slot;

void
sift_agg_group_scan_sink(SiftAggGroup *g, SiftAggDistPut put, void *arg)
{
}

uint64
group_group_hash(const AggSet *set, const void *key, uint32 klen, uint64 nulls)
{
	return sift_aggk_hash_bytes(key, klen) ^ nulls;
}

static void
count_put(void *arg, const uint8 *rec, uint32 len)
{
	const SiftAggDistRec *h = (const SiftAggDistRec *) rec;
	const uint32 want_plen = sizeof(uint64) + 600000;
	uint32		ext_plen = 0;

	SIFT_CHECK(len >= value_head(h->flags, want_plen) + want_plen);
	SIFT_CHECK(h->plen == PLEN_BIG);
	memcpy(&ext_plen, rec + sizeof(*h), sizeof(ext_plen));
	SIFT_CHECK(ext_plen == want_plen);
	emitted_recs++;
	last_slot = h->slot;
}

static void
feed_wide_batch(void *arg)
{
	SiftAggParDistOut *o = arg;
	const uint32 plen = sizeof(uint64) + 600000;
	const uint32 blen = sizeof(uint32) + plen + sizeof(int64);
	uint8	   *buf = malloc(blen);

	memset(buf, 'a', blen);
	memcpy(buf, &plen, sizeof(plen));
	memset(buf + sizeof(plen), 0, sizeof(uint64));
	for (uint32 i = 0; i < 2048; i++)
	{
		int64		val = (int64) i;

		memcpy(buf + blen - sizeof(val), &val, sizeof(val));
		row_sink(o, 0, 500, buf, blen);
		SIFT_CHECKF(o->recs.cap <= (64u << 20), "o->recs.cap=%u exceeded 64 MiB at row %u", o->recs.cap, i);
	}
	free(buf);
}

static void
test_mid_batch_flush_wide_keys(void)
{
	AggSet		set = {.nk = 1,.wide = true};
	SiftAggGroup g = {.cx = CurrentMemoryContext,.nsets = 1,.set = &set,.ndist = 501};
	SiftAggParDistOut *o;

	emitted_recs = 0;
	last_slot = 0;
	o = sift_agg_par_dist_out_new(&g, 32u << 20, count_put, NULL);
	SIFT_CHECKF(pgshim_try(feed_wide_batch, o), "mid-batch 2048x600KB failed: %s", pgshim_errmsg);
	sift_agg_par_dist_export(o, count_put, NULL);
	SIFT_CHECKF(emitted_recs == 2048, "emitted_recs=%llu, want 2048", (unsigned long long) emitted_recs);
	SIFT_CHECKF(last_slot == 500, "last_slot=%u, want 500", last_slot);
	pgshim_reset();
}

int
main(void)
{
	pgshim_keep();
	test_mid_batch_flush_wide_keys();
	return sift_check_summary();
}
