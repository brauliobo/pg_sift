#include "postgres.h"

#include "col/f2/preagg/am.h"
#include "col/f2/preagg/build_index_cd.h"
#include "col/f2/preagg/cd_stamp.h"
#include "col/f2/preagg/index_range.h"

static void
write_range(Relation index, const SiftPartDesc *part, const SiftPreaggIndexSpec *spec,
			SiftPreaggRange range, const void *data, SiftSecInput partials, SiftDerivedBuild *build)
{
	const bool	by_granule = spec->granularity == SIFT_PREAGG_GRANULE;
	const bool	gran_links = build->ledger.header.link_mode == SIFT_DERIVED_GRANULE_LINKS;
	const bool	batch_dv = by_granule || (gran_links && (partials.data != NULL || part->ngranules == 1));
	SiftDerivedRecord record = {.link = {.src_gen = part->part_gen,
		.flags = range.flags | (batch_dv && data != NULL ? SIFT_DERIVED_BATCH_DV : 0)},.granule = range.first};

	if (data != NULL)
	{
		SiftSecInput sections[2] = {{.tag = SEC_PREAGG,.data = data,.len = range.len}};
		SiftPartIn in = {.part_id = SIFT_DERIVED_PART_ID,.level = part->level,.ncols = spec->plan.ncols,
			.nrows = range.rows,.ngranules = range.ngranules,.granule_rows = range.granule_rows,
			.inline_extent_cap = -1,.sections = sections,.nsections = 1};

		if (partials.data != NULL)
		{
			sections[1] = partials;
			in.nsections = 2;
		}
		sift_preagg_write_payload(index, &in, &record, build);
	}
	sift_derived_append(build, &record);
}

void
sift_preagg_write_ranges(Relation index, const SiftDerivedSourcePart *source, const SiftPreaggIndexSpec *spec,
						 const SiftPreaggRange *ranges, int n, SiftPreaggRangeRead read, const void *arg, SiftDerivedBuild *build)
{
	const SiftPartDesc *part = &source->part;
	const bool by_granule = spec->granularity == SIFT_PREAGG_GRANULE;
	const bool gran_links = build->ledger.header.link_mode == SIFT_DERIVED_GRANULE_LINKS;
	SiftPreaggRange whole = {.ngranules = (by_granule || gran_links) ? part->ngranules : 1,
		.granule_rows = ranges[0].granule_rows,.rows = part->nrows};
	SiftSecInput partials = {0};
	bool complete = true;
	bool part_partials;
	const void *data = NULL;

	for (int i = 0; i < n; i++) { whole.flags |= ranges[i].flags; complete &= ranges[i].len != 0; }
	part_partials = !by_granule && (whole.flags & SIFT_DERIVED_PART_PARTIALS) != 0;
	if (complete && (by_granule || !(whole.flags & SIFT_DERIVED_HAS_WHERE_EXC)))
	{
		data = sift_preagg_merge_ranges(index, spec, ranges, n, read, arg, &whole.len);
		if (part_partials && data != NULL)
		{
			partials = (SiftSecInput) {.tag = SEC_PREAGG_ROLLUP,.data = data,.len = whole.len};
			data = sift_preagg_rollup_partials(index, spec, NULL, part->ngranules, part->nrows,
											   whole.granule_rows, part->level, partials, &whole.len);
			if (data == NULL)
			{
				partials = (SiftSecInput) {0};
				whole.flags &= ~SIFT_DERIVED_PART_PARTIALS;
			}
		}
	}
	if (data != NULL || !by_granule) write_range(index, part, spec, whole, data, partials, build);
	else for (int i = 0; i < n; i++) if (ranges[i].len != 0) write_range(index, part, spec, ranges[i], read(arg, i), (SiftSecInput) {0}, build);
}
