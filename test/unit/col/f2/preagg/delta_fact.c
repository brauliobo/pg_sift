/*
 * test/unit/col/f2/preagg/delta_fact.c - the per-fact float mean of col/f2/preagg/delta.c: the subtraction of a row whose elements sum past the range of a double
 * takes their running mean off the fact measure.
 */
#include "postgres.h"

#include <math.h>

#include "col/f2/preagg/delta.h"
#include "col/f2/preagg/v2.h"
#include "test/common/check.h"
#include "test/common/pgshim.h"

#define NELEM 3

static uint32 eoff[2] = {0, NELEM};
static int64 dim_v[NELEM] = {7, 7, 7};
static double elem_v[NELEM] = {1.5e308, 1.5e308, 1.5e308};

MemoryContext
sift_mem_allocset_create(MemoryContext parent, const char *name)
{
	return parent;
}

bool
sift_granule_array_layout(const SiftGranuleView *v, int col, SiftArrayLayout *out)
{
	memset(out, 0, sizeof(*out));
	out->offsets = eoff;
	return true;
}

int
sift_granule_chunk_len(const SiftGranuleView *v, int col)
{
	return NELEM;
}

void
sift_granule_point_ints(const SiftGranuleView *v, int col, const uint16 *rows, uint16 nrows, int64 *out, bool *isnull)
{
	for (uint16 i = 0; i < nrows; i++)
		out[i] = dim_v[rows[i]];
	memset(isnull, 0, nrows);
}

void
sift_granule_point_f8(const SiftGranuleView *v, int col, const uint16 *rows, uint16 nrows, double *out, bool *isnull)
{
	for (uint16 i = 0; i < nrows; i++)
		out[i] = elem_v[rows[i]];
	memset(isnull, 0, nrows);
}

const SiftPartDict *
sift_granule_part_dict(const SiftGranuleView *v, int col, SiftDictKind kind)
{
	return NULL;
}

static void
test_subtract_overflowing_fact(void)
{
	SiftPreaggPlan plan = {.ncubes = 1,.ncols = 3,.exempt = 1};
	int64		len_v[1] = {NELEM};
	SiftColIn	cols[3] = {{.kind = SIFT_CELL_INT,.i = len_v,.hint = SIFT_CHINT_LIST,.eoff = eoff},
						   {.kind = SIFT_CELL_INT,.i = dim_v,.group1 = 1},
						   {.kind = SIFT_CELL_F8,.f = elem_v,.group1 = 1}};
	SiftPreaggReads reads = {.meas = 1,.per_fact = true};
	char		hdr_buf[sizeof(SiftGranuleHeader) + 4 * sizeof(SiftChunkRef)] = {0};
	SiftGranuleHeader *gh = (SiftGranuleHeader *) hdr_buf;
	SiftGranuleView view = {.hdr = gh};
	const uint16 row = 0;
	SiftPreaggBuild *pa;
	const SiftPreaggSecHdr *hdr;
	const SiftPreaggCubeDesc *cd;
	SiftPreaggGran gran;
	uint64		sec_len = 0;
	char	   *sec;

	plan.cube[0] = (SiftPreaggCubeDesc) {.ndims = 1,.nmeasures = 1,.flags = SIFT_PCUBE_ELEMENTS | SIFT_PCUBE_LIST | SIFT_PCUBE_PER_FACT,.max_groups_per_gran = 64};
	plan.cube[0].dim_leaf[0] = 1;
	plan.cube[0].dim_kind[0] = SIFT_PDIM_INT64;
	plan.cube[0].meas_leaf[0] = 2;
	plan.cube[0].meas_kind[0] = SIFT_PMEAS_F8;
	pa = sift_preagg_v2_begin(&plan, 1, NULL);
	SIFT_CHECK(sift_preagg_v2_add_granule(pa, 0, cols, 1, NULL, 4096));
	sec = sift_preagg_v2_finish_ng(pa, 1, &sec_len);
	const uint32 *pf;

	hdr = (const SiftPreaggSecHdr *) sec;
	cd = (const SiftPreaggCubeDesc *) (sec + hdr->cubes_off);
	pf = (const uint32 *) (sec + cd->gran_dir_off);
	gran = (SiftPreaggGran) {0};
	SIFT_CHECK(sift_preagg_gran_unpack(cd, sec + cd->cells_off + pf[0], pf[1] - pf[0], &gran.cells, &gran.ncells) && gran.ncells == 1);
	gh->nchunks = 4;
	gh->chunks[2].flags = SIFT_CHUNK_ELEMS;
	gh->chunks[3].flags = SIFT_CHUNK_ELEMS;
	SIFT_CHECK(*sift_pag_fact_count(cd, sift_pag_group(cd, gran.cells, 0)) == 1);
	SIFT_CHECKF(sift_preagg_v2_subtract(cd, &gran, &view, &row, 1, &reads), "the row of [1.5e308 x3] subtracts from its fact");
	SIFT_CHECKF(*sift_pag_fact_count(cd, sift_pag_group(cd, gran.cells, 0)) == 0, "the fact of the row is gone");
	pfree(sec);
}

int
main(void)
{
	pgshim_keep();
	test_subtract_overflowing_fact();
	return sift_check_summary();
}

/* Explicit unreached in-tree test doubles (not autostubbed) */
const SiftColDeltaPatch * sift_col_delta_find_row(const SiftColDeltaGranMap *gm, int16 attnum, uint16 row) { pgshim_unreached("sift_col_delta_find_row"); }
void sift_granule_f8(const SiftGranuleView *v, int col, double *out, bool *isnull) { pgshim_unreached("sift_granule_f8"); }
void sift_granule_ints(const SiftGranuleView *v, int col, int64 *out, bool *isnull) { pgshim_unreached("sift_granule_ints"); }
void sift_granule_point_strs(const SiftGranuleView *v, int col, const uint16 *rows, uint16 nrows, SiftStrCell *out) { pgshim_unreached("sift_granule_point_strs"); }
void sift_granule_strs(const SiftGranuleView *v, int col, SiftStrCell *out) { pgshim_unreached("sift_granule_strs"); }
void sift_preagg_dist_iter_init(void) { pgshim_unreached("sift_preagg_dist_iter_init"); }
void sift_preagg_dist_iter_next(void) { pgshim_unreached("sift_preagg_dist_iter_next"); }
uint8 * sift_preagg_gran_dist_read(Relation rel, const SiftPreaggGran *gran, const SiftPreaggDistRef *ref) { pgshim_unreached("sift_preagg_gran_dist_read"); }
