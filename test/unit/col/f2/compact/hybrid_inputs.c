/*
 * test/unit/col/f2/compact/hybrid_inputs.c - the sections a hybrid compaction reads of each input part (col/f2/compact/hybrid.c init_inputs) are checked against the granules of the part
 * before a granule is passed through: a zone, tid index or tid offset section too short for them, variant exceptions that are not whole entries and a time stride index whose header, offsets
 * or length do not hold the granules raise the corruption of the segment, not a read past the section (run under ASan).
 */
#include "postgres.h"

#include "test/common/check.h"
#include "test/common/pgshim.h"

#include "col/f2/compact/hybrid.h"

extern bool sift_hybrid_init_inputs(SiftHybridCtx *hx, const SiftPartDesc *const *at, SiftPart *const *parts_in, const SiftCompactDead *deads);

enum
{
	NG = 4,
	NC = 2
};

static SiftPart part = {.hdr = {.ncols = NC,.ngranules = NG,.part_gen = 7}};
static RelationData rel = {.rd_rel = &(FormData_pg_class) {.relname = {"idx"}}};
static char inline_arena[65536];
static uint64 inline_pos;
static uint64 sec_off[UINT16_MAX + 1];
static uint64 sec_len[UINT16_MAX + 1];
static char *sec_data[UINT16_MAX + 1];
static SiftSecDirEntry sec_entries[UINT16_MAX + 1];

const char *
sift_index_ident(Relation index)
{
	return "idx";
}

bool
sift_f2_key_spec(const SiftCellKind *kinds, const uint8 *hints, const uint8 *flags, int n, SiftKeySpec *spec)
{
	return true;
}

uint32
sift_f2_part_key_sig(Relation r, const SiftPart *p)
{
	return 1;
}

uint32
sift_f2_spec_key_sig(const SiftPartSpec *spec)
{
	return 1;
}

const SiftSecDirEntry *
sift_part_section(const SiftPart *p, uint16 tag)
{
	if (sec_data[tag] == NULL)
		return NULL;
	sec_entries[tag] = (SiftSecDirEntry) {
		.tag = tag,
		.flags = SIFT_SEC_FLAG_INLINE,
		.off = sec_off[tag],
		.len = sec_len[tag]
	};
	return &sec_entries[tag];
}

SiftGranuleDesc *
sift_part_granule_dir(Relation r, const SiftPart *p)
{
	return palloc0(NG * sizeof(SiftGranuleDesc));
}

SiftPreaggPart *
sift_preagg_part_open(Relation r, const SiftPart *p)
{
	return NULL;
}

void
sift_hybrid_lookup_open(SiftHybridCtx *hx, SiftHybridIn *in)
{
}

const SiftRangeZone *
sift_range_zone_read(Relation r, const SiftPart *p, int *n)
{
	*n = 0;
	return NULL;
}

void *
sift_part_read_section(Relation r, const SiftPart *p, uint16 tag, uint64 *len)
{
	if (sec_data[tag] == NULL)
		return NULL;
	*len = sec_len[tag];
	return memcpy(palloc(Max(sec_len[tag], 1)), sec_data[tag], sec_len[tag]);
}

static void
put(uint16 tag, uint64 len)
{
	uint64		n = Max(len, 1);

	memset(inline_arena + inline_pos, 0, n);
	sec_off[tag] = inline_pos;
	sec_data[tag] = inline_arena + inline_pos;
	sec_len[tag] = len;
	inline_pos += MAXALIGN(n);
}

/* A sound part: every granule indexed, two time strides a granule */
static void
sound(void)
{
	const uint64 data = MAXALIGN(sizeof(SiftTStrideHeader) + (NG + 1) * sizeof(uint32));
	SiftTStrideHeader *h;
	uint32	   *off;

	memset(sec_data, 0, sizeof(sec_data));
	inline_pos = 0;
	part.inline_payload = inline_arena;
	part.inline_len = sizeof(inline_arena);
	put(SEC_ZONES, (uint64) NC * NG * sizeof(SiftZone));
	put(SEC_TID_INDEX, NG * sizeof(SiftTidIndexEntry));
	put(SEC_TID_OFFSETS, NG * sizeof(uint32));
	put(SEC_VARIANT_EXC, 2 * sizeof(SiftVariantExcSummary));
	put(SEC_GRANULE_TSTRIDE, data + 2 * NG * sizeof(SiftTimeStride));
	h = (SiftTStrideHeader *) sec_data[SEC_GRANULE_TSTRIDE];
	*h = (SiftTStrideHeader) {.ngranules = NG,.total_strides = 2 * NG};
	off = (uint32 *) (h + 1);
	for (int g = 0; g <= NG; g++)
		off[g] = 2 * g;
}

static uint32 *
tstride_off(void)
{
	return (uint32 *) (sec_data[SEC_GRANULE_TSTRIDE] + sizeof(SiftTStrideHeader));
}

static void
init(void *arg)
{
	static SiftCellKind kinds[NC] = {SIFT_CELL_INT, SIFT_CELL_INT};
	static uint16 sort_cols[1] = {0};
	SiftPartSpec spec = {.ncols = NC,.kinds = kinds,.nsort = 1,.sort_cols = sort_cols};
	SiftPartDesc d = {0};
	const SiftPartDesc *at[1] = {&d};
	SiftPart   *parts[1] = {&part};
	SiftCompactDead dead = {0};
	SiftHybridCtx hx = {.rel = &rel,.spec = &spec,.ngens = 1};

	(void) sift_hybrid_init_inputs(&hx, at, parts, &dead);
}

static void
damaged(const char *what, void (*damage) (void))
{
	sound();
	damage();
	SIFT_CHECKF(!pgshim_try(init, NULL) && pgshim_sqlstate == ERRCODE_INDEX_CORRUPTED, "%s is not refused as corrupted: %s", what, pgshim_errmsg);
	pgshim_reset();
}

static void
short_zones(void)
{
	sec_len[SEC_ZONES] -= sizeof(SiftZone);
}

static void
short_tix(void)
{
	sec_len[SEC_TID_INDEX] -= sizeof(SiftTidIndexEntry);
}

static void
short_tid_end(void)
{
	sec_len[SEC_TID_OFFSETS] -= sizeof(uint32);
}

static void
torn_excs(void)
{
	sec_len[SEC_VARIANT_EXC] -= 1;
}

static void
tstride_no_header(void)
{
	sec_len[SEC_GRANULE_TSTRIDE] = sizeof(SiftTStrideHeader) - 1;
}

static void
tstride_other_granules(void)
{
	((SiftTStrideHeader *) sec_data[SEC_GRANULE_TSTRIDE])->ngranules = NG + 1;
}

static void
tstride_short(void)
{
	sec_len[SEC_GRANULE_TSTRIDE] -= sizeof(SiftTimeStride);
}

static void
tstride_descends(void)
{
	tstride_off()[2] = 1;
}

static void
tstride_past_total(void)
{
	tstride_off()[3] = 2 * NG + 5;
}

static void
tstride_huge_total(void)
{
	((SiftTStrideHeader *) sec_data[SEC_GRANULE_TSTRIDE])->total_strides = UINT32_MAX;
	tstride_off()[NG] = UINT32_MAX;
}

int
main(void)
{
	pgshim_keep();
	sound();
	SIFT_CHECKF(pgshim_try(init, NULL), "a sound part is refused: %s", pgshim_errmsg);
	pgshim_reset();
	damaged("a zone section short of a granule", short_zones);
	damaged("a tid index short of a granule", short_tix);
	damaged("tid offsets short of a granule", short_tid_end);
	damaged("variant exceptions that are not whole", torn_excs);
	damaged("a time stride index shorter than its header", tstride_no_header);
	damaged("a time stride index of other granules", tstride_other_granules);
	damaged("a time stride index short of its strides", tstride_short);
	damaged("time stride offsets that descend", tstride_descends);
	damaged("a time stride offset past the total", tstride_past_total);
	damaged("a time stride total past the section", tstride_huge_total);
	return sift_check_summary();
}

/* Explicit unreached in-tree test doubles (not autostubbed) */
Buffer sift_blk_pin(Relation rel, BlockNumber blk) { pgshim_unreached("sift_blk_pin"); }
Buffer sift_blk_read(Relation rel, BlockNumber blk, int lockmode) { pgshim_unreached("sift_blk_read"); }
void sift_derived_kind(void) { pgshim_unreached("sift_derived_kind"); }
void sift_extlist_read(void) { pgshim_unreached("sift_extlist_read"); }
MemoryContext sift_mem_allocset_create(MemoryContext parent, const char *name) { pgshim_unreached("sift_mem_allocset_create"); }
char * sift_pack_read(Relation rel, const SiftPackedSlot *slot, const char *bytes, uint32 *len) { pgshim_unreached("sift_pack_read"); }
void sift_page_expect(Relation rel, Page page, BlockNumber blk, SiftPageType type, uint64 gen, uint32 part_id) { pgshim_unreached("sift_page_expect"); }
bool sift_page_sum_ok(const Page page) { pgshim_unreached("sift_page_sum_ok"); }
SiftPart * sift_part_open(Relation rel, BlockNumber header_blk, uint64 part_gen, uint32 part_id) { pgshim_unreached("sift_part_open"); }
void sift_standby_recycled_attach(void) { pgshim_unreached("sift_standby_recycled_attach"); }
const SiftMetaCommon * sift_store_open_meta(Relation rel, Page page, SiftAmKind am, Size min_size, bool for_write) { pgshim_unreached("sift_store_open_meta"); }
void sift_struct_epoch_enter(void) { pgshim_unreached("sift_struct_epoch_enter"); }
void sift_struct_epoch_leave(void) { pgshim_unreached("sift_struct_epoch_leave"); }
void sift_wide_open(void) { pgshim_unreached("sift_wide_open"); }
void sift_xlog_catch_release(SiftXlog *x, uint32 holdoff, Buffer extra) { pgshim_unreached("sift_xlog_catch_release"); }
