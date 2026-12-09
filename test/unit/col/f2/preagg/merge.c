#include "postgres.h"

#include <float.h>

#include "col/f2/part/format.h"
#include "col/f2/preagg/measure.h"
#include "col/f2/preagg/merge.h"
#include "core/limits.h"
#include "core/memtrack.h"
#include "test/common/check.h"
#include "test/common/pgshim.h"

static uint32 section_reads;

int64_t sift_limit_eff[SIFT_LIM_COUNT];

MemoryContext
GetMemoryChunkContext(void *pointer)
{
	return CurrentMemoryContext;
}

MemoryContext
sift_mem_allocset_create(MemoryContext parent, const char *name)
{
	return parent;
}

typedef struct FixturePart
{
	SiftPart part;
	SiftSecDirEntry section;
	const char *bytes;
} FixturePart;

const SiftSecDirEntry *
sift_part_section(const SiftPart *part, uint16 tag)
{
	const FixturePart *src = (const FixturePart *) part;

	SIFT_CHECK(tag == SEC_PREAGG);
	return &src->section;
}

void
sift_part_read_section_bytes(Relation rel, const SiftPart *part, const SiftSecDirEntry *sec, uint64 off, uint64 len, void *dst)
{
	const FixturePart *src = (const FixturePart *) part;

	SIFT_CHECK(sec == &src->section && off + len <= sec->len);
	section_reads++;
	memcpy(dst, src->bytes + off, len);
}

static void
make_part(FixturePart *part, bool reverse)
{
	SiftPreaggPlan plan = {.ncols = 4,.ncubes = 1};
	SiftDictEnc dict = {.n = 2};
	const SiftDictEnc *dicts[] = {&dict, NULL, NULL, NULL};
	const uint32 dim[] = {reverse, reverse, !reverse, reverse};
	const int64 integers[] = {4, -3, 7, 2};
	const int64 distinct[] = {1, 1, 2, 3};
	const double values[] = {1.0e16, 1.0, 100.0, -1.0e16};
	SiftColIn cols[] = {
		{.kind = SIFT_CELL_STR,.dcode = dim},
		{.kind = SIFT_CELL_INT,.i = integers},
		{.kind = SIFT_CELL_F8,.f = values},
		{.kind = SIFT_CELL_INT,.i = distinct}
	};
	SiftPreaggBuild *b;
	uint64 len;

	plan.cube[0] = (SiftPreaggCubeDesc) {
		.ndims = 1,.nmeasures = 2,.ndistinct = 1,.max_groups_per_gran = 2,
		.dim_kind = {SIFT_PDIM_DICT32},.meas_kind = {SIFT_PMEAS_INT64, SIFT_PMEAS_F8},
		.meas_leaf = {1, 2},.dist_leaf = {3},.bin_meas = 2,.bin_cut = {0.5, 2.0}
	};
	b = sift_preagg_v2_begin(&plan, 1, NULL);
	SIFT_CHECK(sift_preagg_v2_add_granule(b, 0, cols, 4, dicts, 16384));
	part->bytes = sift_preagg_v2_finish(b, &len);
	part->section.len = len;
	part->part.hdr.ngranules = 1;
	part->part.hdr.ncols = 4;
}

static uint32
remap(const void *arg, uint16 leaf, uint32 code)
{
	SIFT_CHECK(leaf == 0 && code < 2);
	return 1 - code;
}

static const SiftPreaggGroupHdr *
find_group(const SiftPreaggCubeDesc *cd, const SiftPreaggGran *gran, int64 key)
{
	for (uint32 i = 0; i < gran->ncells; i++)
	{
		const SiftPreaggGroupHdr *g = sift_pag_group(cd, gran->cells, i);

		if (g->keys[0] == key)
			return g;
	}
	pgshim_unreached("find_group");
}

static void
check_gran(const SiftPreaggPart *pp, uint32 g, uint32 copies)
{
	const SiftPreaggCubeDesc *cd = &pp->cube[0];
	SiftPreaggGran gran;
	const SiftPreaggGroupHdr *group;
	const SiftPreaggMeasure *i, *f;
	const SiftPreaggBins *bins;
	const SiftPreaggDistRef *ref;
	uint8 *bytes;
	int64 decoded[2];

	sift_preagg_gran_read(NULL, pp, 0, g, &gran);
	SIFT_CHECK(gran.ncells == 2);
	group = find_group(cd, &gran, 0);
	i = sift_pag_measure(cd, group, 0);
	f = sift_pag_measure(cd, group, 1);
	bins = sift_pag_bins(cd, group);
	SIFT_CHECK(group->row_count == copies * 3);
	SIFT_CHECK(i->u.i.sum_lo == copies * 3 && i->u.i.min_i == -3 && i->u.i.max_i == 4);
	SIFT_CHECK(f->u.f.sum_hi + f->u.f.sum_lo == copies && f->count_nonnull == copies * 3);
	SIFT_CHECK(bins->n[0] == copies && bins->n[2] == copies && bins->n[4] == copies);
	ref = sift_pag_bin_dist(cd, group, 0, 2);
	bytes = sift_preagg_gran_dist_read(NULL, &gran, ref);
	SIFT_CHECK(sift_preagg_dist_decode(ref, bytes, decoded, lengthof(decoded)) == 1 && decoded[0] == 1);
	SIFT_CHECK((bytes[sizeof(int64)] & 3) == copies);
	SIFT_CHECK(find_group(cd, &gran, 1)->row_count == copies);
}

static void
check_fact_rollup(void)
{
	const uint32 offsets[] = {0, 2, 5};
	const int64 lengths[] = {2, 3},
				keys[] = {0, 0, 0, 1, 1};
	const double scores[] = {3, 5, 8, 10, 12};
	SiftColIn cols[] = {
		{.kind = SIFT_CELL_INT,.hint = SIFT_CHINT_LIST,.eoff = offsets,.i = lengths},
		{.kind = SIFT_CELL_INT,.group1 = 1,.i = keys},
		{.kind = SIFT_CELL_F8,.group1 = 1,.f = scores}
	};
	SiftPreaggPlan plan = {.ncols = 3,.ncubes = 1};
	FixturePart src = {.part.hdr = {.ncols = 3,.ngranules = 1}},
				dst = {.part.hdr = {.ncols = 3,.ngranules = 1}};
	SiftPreaggBuild *build;
	SiftPreaggPart *pp;
	SiftPreaggMergePart parts[2];
	SiftPreaggGran gran;
	const SiftPreaggGroupHdr *g;
	const SiftPreaggMeasure *m;
	const SiftPreaggBins *bins;
	uint64 len;

	plan.cube[0] = (SiftPreaggCubeDesc) {
		.ndims = 1,.dim_leaf = {1},.dim_kind = {SIFT_PDIM_INT64},
		.nmeasures = 1,.meas_leaf = {2},.meas_kind = {SIFT_PMEAS_F8},
		.flags = SIFT_PCUBE_ELEMENTS | SIFT_PCUBE_LIST | SIFT_PCUBE_PER_FACT,
		.max_groups_per_gran = 2,.bin_meas = 1,.bin_cut = {5, 10}
	};
	build = sift_preagg_v2_begin(&plan, 1, NULL);
	SIFT_CHECK(sift_preagg_v2_add_granule(build, 0, cols, 2, NULL, 4096));
	src.bytes = sift_preagg_v2_finish(build, &len);
	src.section.len = len;
	parts[0] = (SiftPreaggMergePart) {.part = sift_preagg_part_open(NULL, &src.part)};
	parts[1] = parts[0];
	dst.bytes = sift_preagg_merge_parts(parts, 2, SIFT_PREAGG_GLOBAL, NULL, &len);
	SIFT_CHECK(dst.bytes != NULL);
	dst.section.len = len;
	pp = sift_preagg_part_open(NULL, &dst.part);
	sift_preagg_gran_read(NULL, pp, 0, 0, &gran);
	g = find_group(&pp->cube[0], &gran, 0);
	SIFT_CHECK(g->row_count == 6 && *sift_pag_fact_count(&pp->cube[0], g) == 4);
	m = sift_pag_fact_meas(&pp->cube[0], g, 0);
	SIFT_CHECK(m->count_nonnull == 4 && m->u.f.sum_hi + m->u.f.sum_lo == 24);
	bins = sift_pag_fact_bins(&pp->cube[0], g);
	SIFT_CHECK(bins->n[0] == 2 && bins->n[2] == 2);
}

static void
check_overflow(void)
{
	SiftPreaggMeasure finite = {.flags = SIFT_PM_IS_FLOAT};
	SiftPreaggMeasure overflow = {.flags = SIFT_PM_IS_FLOAT};

	sift_preagg_add_f8(&finite, 15);
	sift_preagg_add_f8(&overflow, DBL_MAX);
	sift_preagg_add_f8(&overflow, DBL_MAX);
	SIFT_CHECK(sift_preagg_measure_merge(&finite, &overflow));
	SIFT_CHECK(finite.count_nonnull == 3 && (finite.flags & SIFT_PM_SUM_OVERFLOW) != 0);
	SIFT_CHECK(!isfinite(finite.u.f.sum_hi) || !isfinite(finite.u.f.sum_lo));
	SIFT_CHECK(finite.u.f.min_f == 15 && finite.u.f.max_f == DBL_MAX);
}

int
main(void)
{
	FixturePart src[2] = {0};
	SiftDictEnc dict = {.n = 2};
	const SiftDictEnc *dicts[] = {&dict, NULL, NULL, NULL};
	SiftPreaggMergePart input[2] = {0};
	const SiftPreaggGranularity modes[] = {SIFT_PREAGG_PART, SIFT_PREAGG_GRANULE, SIFT_PREAGG_GLOBAL};

	pgshim_keep();
	check_overflow();
	check_fact_rollup();
	for (int i = 0; i < 2; i++)
	{
		make_part(&src[i], i == 1);
		input[i].part = sift_preagg_part_open(NULL, &src[i].part);
	}
	input[1].remap = remap;
	for (int i = 0; i < lengthof(modes); i++)
	{
		const uint32 ng = modes[i] == SIFT_PREAGG_GRANULE ? 2 : 1;
		FixturePart dst = {.part.hdr = {.ncols = 4,.ngranules = ng}};
		uint64 len;

		section_reads = 0;
		dst.bytes = sift_preagg_merge_parts(input, 2, modes[i], dicts, &len);
		SIFT_CHECK(dst.bytes != NULL && len > 0);
		SIFT_CHECK(section_reads > 0);
		dst.section.len = len;
		for (uint32 g = 0; g < ng; g++)
			check_gran(sift_preagg_part_open(NULL, &dst.part), g, 2 / ng);
	}
	pgshim_reset();
	return sift_check_summary();
}
