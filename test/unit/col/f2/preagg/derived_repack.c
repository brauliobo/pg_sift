/*
 * test/unit/col/f2/preagg/derived_repack.c - col/f2/derived/derived.h:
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

#include "col/f2/derived/derived.h"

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
