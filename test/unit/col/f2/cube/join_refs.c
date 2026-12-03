/*
 * test/unit/col/f2/cube/join_refs.c - the rewrite of the refs of a level-1 node (col/f2/cube/join.c, sift_join_node_refs) over a block whose refs grow: the
 * offsets of the node and of its month cells become relative to the block, a node of a legacy object whose offsets are absolute near 4 GiB too, and name the
 * same bytes as before.
 */
#define SIFT_S49_STANDALONE 1

#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "test/common/check.h"
#include "test/common/pgshim.h"

#include "col/f2/cube/int.h"
#include "core/memtrack.h"

volatile sig_atomic_t InterruptPending = false;
int			temp_file_limit = -1;

MemoryContext
sift_mem_allocset_create(MemoryContext parent, const char *name)
{
	return AllocSetContextCreateInternal(parent, name, ALLOCSET_DEFAULT_SIZES);
}

Size
sift_mem_budget_bytes(SiftBudgetClass cls, int nparticipants, int noperators)
{
	return (Size) (64 << 20) / Max(nparticipants * noperators, 1);
}

#define NREFS		8
#define NMONTHS		2
#define BODY_BLOOM	8
#define BODY_CUBE	16
#define BODY_MCUBE	12
#define BODY_DAY	10
#define BODY_EXCL	6
#define FAR_STRIDE	100000000U

typedef struct Layout
{
	uint32		bloom,
				cube,
				mcube[NMONTHS],
				dir,
				day,
				excl,
				len;
} Layout;

static SiftScopeGranRef
far_ref(void *arg, SiftScopeGranRef ref)
{
	(void) arg;
	return (SiftScopeGranRef) {ref.global_granule_idx * FAR_STRIDE, ref.slice_id};
}

/* A block of NREFS near refs then the body: bloom, cube, month cubes, day, excl, month directory; each body byte is its body offset */
static void
make_block(StringInfo blk, Layout *rel)
{
	SiftScopeGranRef refs[NREFS];
	uint32		at;

	for (uint32 i = 0; i < NREFS; i++)
		refs[i] = (SiftScopeGranRef) {i, SIFT_SCOPE_PURE_GRANULE};
	initStringInfo(blk);
	sift_put_refs(blk, refs, NREFS);
	at = (uint32) blk->len;
	rel->bloom = at;
	rel->cube = rel->bloom + BODY_BLOOM;
	rel->mcube[0] = rel->cube + BODY_CUBE;
	rel->mcube[1] = rel->mcube[0] + BODY_MCUBE;
	rel->day = rel->mcube[1] + BODY_MCUBE;
	rel->excl = rel->day + BODY_DAY;
	rel->dir = rel->excl + BODY_EXCL;
	for (uint32 b = at; b < rel->dir; b++)
		appendStringInfoChar(blk, (char) (b - at));
	appendBinaryStringInfo(blk, (const char *) &(SiftScopeMonthCell[NMONTHS]) {{0}}, NMONTHS * sizeof(SiftScopeMonthCell));
	rel->len = (uint32) blk->len;
}

/* The node over blk with its offsets at base (0 for a relative node) and its month cells at cbase */
static SiftKeyNodeRec
make_node(StringInfo blk, const Layout *rel, uint32 flags, uint32 base, uint32 cbase)
{
	SiftKeyNodeRec nr = {0};

	for (uint32 i = 0; i < NMONTHS; i++)
	{
		SiftScopeMonthCell c = {(int32) (300 + i), cbase + rel->mcube[i], BODY_MCUBE};

		memcpy(blk->data + rel->dir + i * sizeof(c), &c, sizeof(c));
	}
	nr.node = (SiftScopeL1Node) {
		.nrefs = NREFS,.nmonths = NMONTHS,.flags = flags,.ref_off = (flags & SIFT_L1_REL_OFF) ? 0 : base,.ref_len = rel->bloom,
		.bloom_off = base + rel->bloom,.bloom_len = BODY_BLOOM,.all_cube_off = base + rel->cube,.all_cube_len = BODY_CUBE,
		.month_dir_off = base + rel->dir,.day_off = base + rel->day,.day_len = BODY_DAY,.excl_off = base + rel->excl,.excl_len = BODY_EXCL
	};
	nr.block = blk->data;
	nr.block_len = (uint32) blk->len;
	return nr;
}

static void
check_body(const SiftKeyNodeRec *nr, uint32 off, uint32 body_at, uint32 len, const char *what)
{
	for (uint32 b = 0; b < len; b++)
		SIFT_CHECKF((uint8) nr->block[off + b] == (uint8) (body_at + b), "%s byte %u", what, b);
}

static void
run(const char *label, uint32 flags, uint32 base, bool cell_abs)
{
	StringInfoData blk;
	Layout		rel;
	SiftKeyNodeRec nr;
	uint32		body0;
	int64		shift;

	make_block(&blk, &rel);
	body0 = rel.bloom;
	nr = make_node(&blk, &rel, flags, base, cell_abs ? base : 0);
	sift_join_node_refs(&nr, far_ref, NULL);
	shift = (int64) nr.block_len - (int64) rel.len;
	SIFT_CHECKF(shift > 0, "%s: the refs grew (%lld)", label, (long long) shift);
	SIFT_CHECKF((nr.node.flags & (SIFT_L1_REL_OFF | SIFT_L1_CELL_REL)) == (SIFT_L1_REL_OFF | SIFT_L1_CELL_REL), "%s: relative flags", label);
	SIFT_CHECKF(nr.node.ref_len == rel.bloom + shift, "%s: ref_len", label);
	SIFT_CHECKF(nr.node.bloom_off == rel.bloom + shift && nr.node.all_cube_off == rel.cube + shift, "%s: bloom and cube", label);
	SIFT_CHECKF(nr.node.day_off == rel.day + shift && nr.node.excl_off == rel.excl + shift, "%s: day and excl", label);
	SIFT_CHECKF(nr.node.month_dir_off == rel.dir + shift, "%s: month directory", label);
	check_body(&nr, nr.node.bloom_off, rel.bloom - body0, BODY_BLOOM, label);
	check_body(&nr, nr.node.all_cube_off, rel.cube - body0, BODY_CUBE, label);
	check_body(&nr, nr.node.day_off, rel.day - body0, BODY_DAY, label);
	check_body(&nr, nr.node.excl_off, rel.excl - body0, BODY_EXCL, label);
	for (uint32 i = 0; i < NMONTHS; i++)
	{
		SiftScopeMonthCell c;

		memcpy(&c, nr.block + nr.node.month_dir_off + i * sizeof(c), sizeof(c));
		SIFT_CHECKF(c.month_id == (int32) (300 + i) && c.cube_off == rel.mcube[i] + shift, "%s: month cell %u", label, i);
		check_body(&nr, c.cube_off, rel.mcube[i] - body0, BODY_MCUBE, label);
	}
	pfree((void *) nr.block);
	pfree(blk.data);
}

int
main(void)
{
	const uint32 near_4g = UINT32_MAX - 100;

	run("relative", SIFT_L1_REL_OFF | SIFT_L1_CELL_REL, 0, false);
	run("absolute, relative cells", SIFT_L1_CELL_REL, 4096, false);
	run("legacy absolute", 0, 4096, true);
	run("legacy absolute near 4 GiB", 0, near_4g, true);
	run("absolute near 4 GiB, relative cells", SIFT_L1_CELL_REL, near_4g, false);
	return sift_check_summary();
}
