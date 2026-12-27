/*
 * test/unit/core/f1/tomb_dv_bounds.c - the tombstone log refuses what would write past its masks and buffers: a deletion record whose descriptor names no row, no span, or more
 * bytes than a record holds (the count of a list once wrapped in 32 bits to a record of no data) takes no slot (P0-6), and a tombstone of the heap offset 0 or past the
 * offsets of a heap page is damage before its bit is set (P0-5).
 */
#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf

#include "test/common/check.h"
#include "test/common/pgshim.h"
#include "test/common/pgtry.h"

#include "core/f1/tomb/tomb.h"
#include "core/damage.h"

/* The run of entries for key in the sorted array a: its first element and length */

/* Sets the bit of the heap offset of key in the page mask; an offset no heap page holds is damage */
static inline void
tomb_mask_offset(Relation rel, uint64 *mask, uint64 key)
{
	uint32		off = key & 0xFFFF;

	if (off == 0 || off > SIFT_MAX_OFFSET)
		SIFT_DAMAGE_DATA(rel, errmsg("relation \"%s\" has a corrupted tombstone log", RelationGetRelationName(rel)),
						 errdetail("The log names the heap offset %u of block %u.", off, (BlockNumber) (key >> 16)));
	mask[(off - 1) / 64] |= UINT64CONST(1) << ((off - 1) % 64);
}

#define SLOT_PAYLOAD(e) ((uint8 *) (e) + offsetof(SiftTomb, xid))

typedef struct DescCase
{
	bool		bitmap;
	uint32		count;
	uint32		span;
	uint32		want;			/* the slots of the record, 0: refused */
} DescCase;

static uint32
slots_of(const DescCase *c)
{
	SiftTomb	e[SIFT_TOMB_CAP] = {0};
	SiftDvDesc	desc = {.part = 1,.row_lo = 0,.count = c->count,.span = c->span};

	e[0].kind = SIFT_TOMB_DVEC;
	e[0].flags = c->bitmap ? SIFT_DV_BITMAP : 0;
	e[1].kind = SIFT_TOMB_DVEC_BODY;
	memcpy(SLOT_PAYLOAD(&e[1]), &desc, sizeof(desc));
	return sift_dv_slots_of(e, SIFT_TOMB_CAP);
}

static void
test_descriptor_bounds(void)
{
	static const DescCase cases[] = {
		{false, 8, 100, 2 + 1},
		{true, 8, 8 * SIFT_DV_SLOT_BYTES, 2 + 1},
		{false, 0, 100, 0},
		{true, 5, 0, 0},
		{false, 0x80000000u, 100, 0},
		{false, UINT32_MAX, 100, 0},
		{true, 5, UINT32_MAX, 0},
		{false, SIFT_DV_DATA_MAX / 2 + 1, 100, 0},
		{true, 5, SIFT_DV_DATA_MAX * 8 + 1, 0},
	};

	for (int i = 0; i < lengthof(cases); i++)
		SIFT_CHECKF(slots_of(&cases[i]) == cases[i].want, "descriptor case %d: %u slots, want %u", i, slots_of(&cases[i]), cases[i].want);
}

static void
mask_offset(void *arg)
{
	uint64		mask[SIFT_OFFMASK_WORDS + 1] = {0};
	RelationData rel = {.rd_rel = &(FormData_pg_class) {.relname = {"idx"}}};

	tomb_mask_offset(&rel, mask, *(uint64 *) arg);
	SIFT_CHECK(mask[SIFT_OFFMASK_WORDS] == 0);
}

static void
test_offset_bounds(void)
{
	static const struct
	{
		uint32		off;
		bool		ok;
	}			cases[] = {{1, true}, {SIFT_MAX_OFFSET, true}, {0, false}, {SIFT_MAX_OFFSET + 1, false}, {0xFFFF, false}};

	pgshim_error_hook = pgtry_throw;
	for (int i = 0; i < lengthof(cases); i++)
	{
		uint64		key = ((uint64) 7 << 16) | cases[i].off;

		SIFT_CHECKF(pgshim_try(mask_offset, &key) == cases[i].ok, "offset %u", cases[i].off);
	}
	pgshim_error_hook = NULL;
}

int
main(void)
{
	test_descriptor_bounds();
	test_offset_bounds();
	return sift_check_summary();
}
