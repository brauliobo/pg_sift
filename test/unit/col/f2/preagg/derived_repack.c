/*
 * test/unit/col/f2/preagg/derived_repack.c - col/f2/derived/ffi.h:
 * sift_derived_part_needs_repack() triggers once a source part accumulates
 * more than SIFT_DERIVED_MAX_PAYLOAD_LEVELS distinct non-zero payload IDs.
 */
#define SIFT_S49_STANDALONE 1

#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "test/common/check.h"
#include "test/common/pgshim.h"

#include "col/f2/derived/ffi.h"

static inline bool
sift_derived_part_repack_payloads(const SiftDerivedLedger *previous, uint64 part_gen, SiftDerivedRepackSet *out)
{
	SiftDerivedRangeIter it;
	struct
	{
		uint64		pid;
		uint64		total;
		uint64		live;
	} seen[SIFT_DERIVED_MAX_PAYLOAD_LEVELS];
	int			nseen = 0;
	int			nrecs = 0;
	uint64		total = 0;
	uint64		live = 0;

	if (out != NULL)
	{
		out->n = 0;
		out->all = false;
	}
	if (previous == NULL)
		return false;
	sift_derived_range_iter_init(&it, previous, part_gen);
	while (sift_derived_range_iter_next(&it))
	{
		const uint64 pid = it.range.payload_id;
		const uint64 rec_total = (uint64) it.record.part.ngranules;
		const uint64 rec_live = (uint64) it.range.len;
		int			i;

		if (pid == 0 || rec_total == 0)
			continue;
		nrecs++;
		for (i = 0; i < nseen; i++)
		{
			if (seen[i].pid == pid)
			{
				seen[i].live += rec_live;
				break;
			}
		}
		if (i == nseen)
		{
			if (nseen == (int) lengthof(seen))
			{
				if (out != NULL)
					out->all = true;
				return true;
			}
			seen[nseen].pid = pid;
			seen[nseen].total = rec_total;
			seen[nseen].live = rec_live;
			nseen++;
		}
	}
	for (int i = 0; i < nseen; i++)
	{
		total += seen[i].total;
		live += seen[i].live < seen[i].total ? seen[i].live : seen[i].total;
		if (out != NULL && seen[i].live < seen[i].total && out->n < (int) lengthof(out->pids))
			out->pids[out->n++] = seen[i].pid;
	}
	if (live == 0 || (total - live) * 100 < live * SIFT_PREAGG_DEAD_PCT)
	{
		if (out != NULL)
			out->n = 0;
		return false;
	}
	/*
	 * Consolidate unshadowed slices too once a repacking payload has been split
	 * into non-contiguous slices across other payloads (nrecs > nseen), or slice
	 * count exceeds half the dead-pct bound or half the live granules.
	 */
	if (out != NULL &&
		(nrecs > nseen ||
		 nrecs * 2 > (100 + SIFT_PREAGG_DEAD_PCT - 1) / SIFT_PREAGG_DEAD_PCT + 1 ||
		 (uint64) nrecs * 2 >= live))
		out->all = true;
	return true;
}


static inline bool
sift_derived_part_needs_repack(const SiftDerivedLedger *previous, uint64 part_gen)
{
	return sift_derived_part_repack_payloads(previous, part_gen, NULL);
}


int
sift_derived_lower(const SiftDerivedLedger *ledger, uint64 gen)
{
	int			i = 0;

	while (i < ledger->n && ledger->records[i].link.src_gen < gen)
		i++;
	return i;
}

bool
sift_derived_next_record(const SiftDerivedLedger *ledger, uint64 gen, int *pos, SiftDerivedRecord *record)
{
	if (*pos >= ledger->n || ledger->records[*pos].link.src_gen != gen)
		return false;
	*record = ledger->records[(*pos)++];
	return true;
}

static SiftDerivedRecord
make_rec(uint64 src_gen, uint64 derived_gen, uint32 granule)
{
	return (SiftDerivedRecord) {
		.link = {.src_gen = src_gen, .derived_gen = derived_gen},
		.part = {.ngranules = 1},
		.granule = granule
	};
}

int
main(void)
{
	SiftDerivedRecord at_cap[SIFT_DERIVED_MAX_PAYLOAD_LEVELS + 3];
	SiftDerivedRecord over_cap[SIFT_DERIVED_MAX_PAYLOAD_LEVELS + 1];
	SiftDerivedLedger ledger = {0};

	SIFT_CHECK(!sift_derived_part_needs_repack(NULL, 10));
	SIFT_CHECK(!sift_derived_part_needs_repack(&ledger, 10));

	/* Zero payload IDs and duplicate payload IDs within SIFT_DERIVED_MAX_PAYLOAD_LEVELS stay below repack. */
	at_cap[0] = make_rec(10, 0, 0);
	for (int i = 0; i < SIFT_DERIVED_MAX_PAYLOAD_LEVELS; i++)
		at_cap[1 + i] = make_rec(10, (uint64) (100 + i), (uint32) (1 + i));
	at_cap[1 + SIFT_DERIVED_MAX_PAYLOAD_LEVELS] = make_rec(10, 100, 99);
	at_cap[2 + SIFT_DERIVED_MAX_PAYLOAD_LEVELS] = make_rec(11, 999, 0);
	ledger.records = at_cap;
	ledger.n = lengthof(at_cap);
	SIFT_CHECK(!sift_derived_part_needs_repack(&ledger, 10));

	/* One payload level beyond SIFT_DERIVED_MAX_PAYLOAD_LEVELS triggers consolidation. */
	for (int i = 0; i <= SIFT_DERIVED_MAX_PAYLOAD_LEVELS; i++)
		over_cap[i] = make_rec(10, (uint64) (200 + i), (uint32) i);
	ledger.records = over_cap;
	ledger.n = lengthof(over_cap);
	SIFT_CHECK(sift_derived_part_needs_repack(&ledger, 10));
	SIFT_CHECK(!sift_derived_part_needs_repack(&ledger, 11));

	return sift_check_summary();
}
