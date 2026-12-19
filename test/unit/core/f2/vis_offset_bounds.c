/*
 * test/unit/core/f2/vis_offset_bounds.c - the rows of a granule that the visibility map does not clear are asked of the heap by page (core/f2/vis.c): a TID whose offset is 0 or past
 * the offsets a page mask holds is damage, raised before the mask is written (P0-5), and every array of the filter is freed when it returns (P1-8).
 */
#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "test/common/check.h"
#include "test/common/pgshim.h"
#include "test/common/pgtry.h"

#include "core/f2/vis.c"

static int	pages_asked;

void
sift_vis_blocks_allvisible(SiftVis *v, const BlockNumber *blks, uint32 n, uint64 *bits)
{
	memset(bits, 0, ((n + 63) / 64 + 1) * sizeof(uint64));
}

int
sift_vis_filter_page(SiftVis *v, BlockNumber blk, uint64 *offmask)
{
	pages_asked++;
	return 0;
}

void
sift_vis_stream_begin(SiftVis *v, SiftVisNext next, void *arg, bool whole)
{
}

void
sift_vis_stream_end(SiftVis *v)
{
}

const char *
sift_index_ident(Relation index)
{
	return "idx";
}

typedef struct FilterCase
{
	uint64		tids[3];
	bool		ok;
} FilterCase;

static RelationData rel = {.rd_rel = &(FormData_pg_class) {.relname = {"idx"}}};

static void
run_filter(void *arg)
{
	const FilterCase *c = arg;
	SiftVis		v = {.index = &rel};
	SiftVisF2Guard g = {.moved = true};
	uint64		sel = 0x7;

	filter_rows(&v, &g, c->tids, 3, &sel);
}

int
main(void)
{
	static const FilterCase cases[] = {
		{{(7 << 16) | 1, (7 << 16) | 2, (9 << 16) | 512}, true},
		{{(7 << 16) | 1, (7 << 16) | 0, (9 << 16) | 3}, false},
		{{(7 << 16) | 1, (9 << 16) | 513, (9 << 16) | 3}, false},
		{{(7 << 16) | 1, (9 << 16) | 0xFFFF, (9 << 16) | 3}, false},
	};

	pgshim_error_hook = pgtry_throw;
	for (int i = 0; i < lengthof(cases); i++)
	{
		size_t		before = pgshim_live_bytes();

		pages_asked = 0;
		SIFT_CHECKF(pgshim_try(run_filter, (void *) &cases[i]) == cases[i].ok, "case %d: offsets in 1..%d pass, others raise", i, SIFT_OFFMASK_WORDS * 64);
		SIFT_CHECKF(!cases[i].ok || pages_asked == 2, "case %d: both pages asked of the heap (%d)", i, pages_asked);
		SIFT_CHECKF(!cases[i].ok || pgshim_live_bytes() == before, "case %d: the filter keeps %zu bytes", i, pgshim_live_bytes() - before);
		pgshim_reset();
	}
	pgshim_error_hook = NULL;
	return sift_check_summary();
}

/* Explicit unreached in-tree test doubles (not autostubbed) */
Buffer sift_blk_read(Relation rel, BlockNumber blk, int lockmode) { pgshim_unreached("sift_blk_read"); }
void sift_mf_blk_add(void) { pgshim_unreached("sift_mf_blk_add"); }
void sift_mf_find_key_at(void) { pgshim_unreached("sift_mf_find_key_at"); }
void sift_mf_partlist_anchor(void) { pgshim_unreached("sift_mf_partlist_anchor"); }
void sift_mf_read_delta_chain(void) { pgshim_unreached("sift_mf_read_delta_chain"); }
void sift_mf_read_page(void) { pgshim_unreached("sift_mf_read_page"); }
void sift_page_expect(Relation rel, Page page, BlockNumber blk, SiftPageType type, uint64 gen, uint32 part_id) { pgshim_unreached("sift_page_expect"); }
bool sift_struct_read_active(void) { pgshim_unreached("sift_struct_read_active"); }
void sift_struct_read_begin(Relation rel, SiftStructRead *read) { pgshim_unreached("sift_struct_read_begin"); }
void sift_struct_read_end(SiftStructRead *read) { pgshim_unreached("sift_struct_read_end"); }
void sift_struct_read_lock(Relation rel, SiftStructRead *read) { pgshim_unreached("sift_struct_read_lock"); }
void sift_walk_grow(void) { pgshim_unreached("sift_walk_grow"); }
