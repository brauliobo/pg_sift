#include "postgres.h"

#include "col/f2/part/format.h"
#include "col/f2/preagg/index_range.h"

typedef struct RangeInputs
{
	Relation index;
	const SiftPreaggRange *ranges;
	SiftPreaggRangeRead read;
	const void *arg;
	int ncols;
} RangeInputs;

static SiftPreaggMergePart
read_range(const void *arg, int at)
{
	const RangeInputs *inputs = arg;
	const SiftPreaggRange *range = &inputs->ranges[at];
	SiftPart *part = palloc0_object(SiftPart);

	part->hdr.ncols = inputs->ncols;
	part->hdr.ngranules = range->ngranules;
	part->hdr.nsec = 1;
	part->secdir = palloc_object(SiftSecDirEntry);
	*part->secdir = (SiftSecDirEntry) {.tag = SEC_PREAGG,.flags = SIFT_SEC_FLAG_INLINE,.len = range->len};
	part->inline_payload = unconstify(void *, inputs->read(inputs->arg, at));
	part->inline_len = range->len;
	return (SiftPreaggMergePart) {.rel = inputs->index,.part = sift_preagg_part_open(inputs->index, part)};
}

void *
sift_preagg_merge_ranges(Relation index, const SiftPreaggIndexSpec *spec, const SiftPreaggRange *ranges,
						 int n, SiftPreaggRangeRead read, const void *arg, uint64 *len)
{
	const bool by_granule = spec->granularity == SIFT_PREAGG_GRANULE ||
		(n > 0 && (ranges[0].flags & SIFT_DERIVED_PART_PARTIALS) != 0);
	const RangeInputs inputs = {index, ranges, read, arg, spec->plan.ncols};
	uint64 ng = by_granule ? 0 : 1;
	uint32 flags = 0;

	for (int i = 0; i < n; i++)
	{
		Assert(ranges[i].len > 0);
		flags |= ranges[i].format_flags;
		if (by_granule)
			ng += ranges[i].ngranules;
	}
	return sift_preagg_merge_inputs(read_range, &inputs, n, ng, flags,
									by_granule ? SIFT_PREAGG_GRANULE : spec->granularity, NULL, len);
}
