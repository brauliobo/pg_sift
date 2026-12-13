#include "core/host.h"
#include "core/bounds.h"

#include "col/f2/compact/compact.h"
#include "col/f2/key_sig.h"
#include "col/f2/marks.h"
#include "col/granule/part/int.h"
#include "core/memtrack.h"

typedef struct PartRange
{
	SiftKeyMarks marks;
	bool		loaded;
} PartRange;

struct SiftCompactRanges
{
	Relation	rel;
	uint32		part_id;
	uint32		key_sig;
	SiftKeySpec keys;
	const SiftPartDesc *parts;
	PartRange  *range;
	MemoryContext cx;
};

SiftCompactRanges *
sift_compact_ranges_begin(Relation rel, uint32 part_id, const SiftPartSpec *spec, const SiftPartDesc *parts, int n)
{
	SiftKeySpec keys;
	SiftCompactRanges *ranges;

	if (n < 2 || !sift_f2_part_key_spec(spec, &keys))
		return NULL;
	ranges = palloc(sizeof(*ranges));
	*ranges = (SiftCompactRanges) {.rel = rel,.part_id = part_id,.key_sig = sift_f2_spec_key_sig(spec),
		.keys = keys,.parts = parts,.range = palloc0_array(PartRange, n),
		.cx = sift_mem_allocset_create(CurrentMemoryContext, "sift compact key ranges")};
	return ranges;
}

void
sift_compact_ranges_end(SiftCompactRanges *ranges)
{
	if (ranges == NULL)
		return;
	MemoryContextDelete(ranges->cx);
	pfree(ranges->range);
	pfree(ranges);
}

static const SiftKeyMarks *
part_marks(SiftCompactRanges *ranges, const SiftPartDesc *d)
{
	PartRange  *range = &ranges->range[d - ranges->parts];

	if (!range->loaded)
	{
		MemoryContext old = MemoryContextSwitchTo(ranges->cx);
		MemoryContext part_cx;
		SiftPart   *part = sift_compact_open_input(ranges->rel, d, ranges->part_id, &part_cx);
		uint64		len = 0;
		void	   *blob = sift_f2_part_key_sig(ranges->rel, part) == ranges->key_sig ?
			sift_part_read_section(ranges->rel, part, SEC_KEY_MARKS, &len) : NULL;

		if (blob && (sift_key_marks_open(blob, len, &ranges->keys, part->hdr.ngranules, &range->marks) ||
					 sift_key_marks_check(&range->marks)))
			range->marks = (SiftKeyMarks) {0};
		MemoryContextSwitchTo(old);
		MemoryContextDelete(part_cx);
		range->loaded = true;
	}
	return range->marks.has_hi && range->marks.exact ? &range->marks : NULL;
}

static bool
marks_overlap(SiftCompactRanges *ranges, const SiftPartDesc *a, const SiftPartDesc *b, bool pruning)
{
	sift_phase_visit(sift_resource_id(col_compact_plan, marks_overlap_visits, count));
	const SiftKeyMarks *x, *y;
	uint32		i = 0, j = 0;

	if (ranges == NULL || !(a->ext_flags & b->ext_flags & SIFT_PART_EXT_KEY_MARKS))
		return !pruning;
	x = part_marks(ranges, a);
	y = part_marks(ranges, b);
	if (x == NULL || y == NULL || !x->has_hi || !y->has_hi)
		return !pruning;
	while (i < x->ngranules && j < y->ngranules)
	{
		const uint8 *xhi = sift_key_marks_hi(x, i);
		const uint8 *yhi = sift_key_marks_hi(y, j);

		if (xhi == NULL || yhi == NULL)
			return !pruning;
		if (memcmp(xhi, sift_key_marks_lo(y, j), x->key_bytes) < 0)
			i++;
		else if (memcmp(yhi, sift_key_marks_lo(x, i), x->key_bytes) < 0)
			j++;
		else if (!pruning || (memcmp(xhi, sift_key_marks_lo(y, j), x->key_bytes) > 0 &&
				 memcmp(yhi, sift_key_marks_lo(x, i), x->key_bytes) > 0))
			return true;
		else if (memcmp(xhi, yhi, x->key_bytes) <= 0)
			i++;
		else
			j++;
	}
	return false;
}

bool
sift_compact_granules_overlap(SiftCompactRanges *ranges, const SiftPartDesc *a, const SiftPartDesc *b)
{
	return marks_overlap(ranges, a, b, false);
}

bool
sift_compact_pruning_gain(SiftCompactRanges *ranges, const SiftPartDesc *a, const SiftPartDesc *b)
{
	return marks_overlap(ranges, a, b, true);
}
