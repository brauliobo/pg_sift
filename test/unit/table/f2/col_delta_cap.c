/*
 * test/unit/table/f2/col_delta_cap.c - boundary test for col_delta chain_pages uint16 wraparound (core/f2/col_delta/col_delta.c): appending at PG_UINT16_MAX must trip SIFT_INVARIANT
 * instead of silently wrapping a->npages and page chain_pages to 0.
 */
#define SIFT_S49_STANDALONE 1

#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "test/common/bench.h"
#include "test/common/pgshim.h"

bool		sift_test_col_delta = true;

#include "core/f2/col_delta/col_delta.h"
#include "table/f2/ffi.h"

static inline bool
sift_col_delta_anchor_has_chain(const SiftColDeltaAnchor *a)
{
	return a->delta_head_blkno != InvalidBlockNumber;
}


static inline bool
sift_col_delta_anchor_sane(const SiftColDeltaAnchor *a)
{
	return a->magic == SIFT_COL_DELTA_ANCHOR_MAGIC && a->version == SIFT_COL_DELTA_ANCHOR_VER && a->pad == 0 &&
		(a->flags & ~SIFT_CDLA_KNOWN) == 0 &&
		(sift_col_delta_anchor_has_chain(a) ? a->npages >= 1 : a->npages == 0);
}

static inline const SiftColDeltaDirHdr *
sift_cddir_page_hdr(const char *page)
{
	return (const SiftColDeltaDirHdr *) SiftPageGetData(page);
}

static inline uint32
sift_cddir_prefix(const SiftColDeltaDirHdr *h)
{
	return (h->flags & SIFT_CDDIR_CHAIN_MASK) != 0 ? h->chain_mask : PG_UINT32_MAX;
}

static inline void
sift_cddir_set_prefix(Page page, uint32 prefix)
{
	SiftColDeltaDirHdr *h = (SiftColDeltaDirHdr *) SiftPageGetData(page);

	h->flags |= SIFT_CDDIR_CHAIN_MASK;
	h->chain_mask = prefix;
}


void
sift_page_init_part(Page page, SiftPageType type, uint64 gen, uint32 part_id)
{
	PageHeader	p = (PageHeader) page;

	memset(page, 0, BLCKSZ);
	p->pd_lower = SizeOfPageHeaderData;
	p->pd_upper = (uint16) (BLCKSZ - MAXALIGN(sizeof(SiftPageOpaqueData)));
	p->pd_special = p->pd_upper;
	PageSetPageSizeAndVersion(page, BLCKSZ, PG_PAGE_LAYOUT_VERSION);
	SiftPageGetOpaque(page)->type = type;
	SiftPageGetOpaque(page)->part_id = part_id;
	SiftPageGetOpaque(page)->gen = gen;
}

void
sift_page_seal(Page page)
{
}

bool
sift_page_sum_ok(const Page page)
{
	return true;
}

void
sift_shm_manifest_test_tail_fault(const RelFileLocator *loc pg_attribute_unused())
{
}

static BlockNumber
stub_dir_data_head(void *ctx, BlockNumber dir_head)
{
	return dir_head;
}

static bool
stub_append_head(void *ctx, BlockNumber head, BlockNumber dir_head, SiftColDeltaBatch *b, FullTransactionId next)
{
	return false;
}

static BlockNumber
stub_dir_promote(void *ctx, BlockNumber data_head, int npages)
{
	return data_head;
}

static BlockNumber
stub_dir_add(void *ctx, BlockNumber dir_head, const BlockNumber *blks, const SiftColDeltaBatch *parts, int n)
{
	return dir_head;
}

static uint64
stub_reserve_gens(void *ctx, uint32 n)
{
	return 100;
}

static uint16 last_depth = UINT16_MAX;

static BlockNumber
stub_new_page(void *ctx, const SiftColDeltaBatch *b, BlockNumber prev, uint16 depth, uint64 gen)
{
	last_depth = depth;
	return 999;
}

static void
stub_commit_anchor(void *ctx, const SiftColDeltaAnchor *a)
{
}

typedef struct AppendArg
{
	SiftColDeltaWriter *w;
	SiftColDeltaAnchor *a;
	SiftColDeltaBatch *b;
	FullTransactionId next;
} AppendArg;

static void
do_append(void *arg)
{
	AppendArg  *x = arg;

	sift_col_delta_chain_append(x->w, x->a, x->b, x->next, PG_UINT32_MAX);
}

typedef struct MockCddirPages
{
	PGAlignedBlock older;
	PGAlignedBlock newer;
} MockCddirPages;

static const char *
mock_read_dir(void *ctx, BlockNumber blk, char *buf)
{
	const MockCddirPages *m = ctx;

	if (blk == 10)
		memcpy(buf, m->older.data, BLCKSZ);
	else if (blk == 20)
		memcpy(buf, m->newer.data, BLCKSZ);
	else
		return "bad block";
	return NULL;
}

typedef struct AppendBatchArg
{
	Page page;
	const SiftColDeltaDirEntry *ents;
	int n;
	uint32 expect_prev;
	FullTransactionId xid;
} AppendBatchArg;

static void
do_append_batch(void *arg)
{
	AppendBatchArg *a = arg;

	sift_cddir_page_append_batch(a->page, a->ents, a->n, a->expect_prev, a->xid, a->xid);
}

static void
test_cddir_prefix_and_append_bounds(void)
{
	MockCddirPages m;
	FullTransactionId x1 = FullTransactionIdFromEpochAndXid(0, 50);
	FullTransactionId x2 = FullTransactionIdFromEpochAndXid(0, 60);
	SiftColDeltaDirEntry *ents = palloc0(SIFT_CDDIR_MAX_ENTRIES * sizeof(SiftColDeltaDirEntry));
	SiftColDeltaDirEntry extra[2] = {
		{.blkno = 500, .granule_lo = 0, .granule_hi = 1, .nrecs = 1},
		{.blkno = 501, .granule_lo = 1, .granule_hi = 2, .nrecs = 1},
	};
	SiftColDeltaAnchor anchor = {
		.magic = SIFT_COL_DELTA_ANCHOR_MAGIC,
		.version = SIFT_COL_DELTA_ANCHOR_VER,
		.delta_head_blkno = 20,
		.npages = (uint16) (SIFT_CDDIR_MAX_ENTRIES + 1),
		.flags = SIFT_CDLA_INDEXED_DIR,
		.min_xid = x1,
		.max_xid = x2,
	};
	SiftColDeltaPageReader reader = {.ctx = &m, .read_dir = mock_read_dir};
	SiftColDeltaDirEntry *out_ents = NULL;
	BlockNumber *dir_blks = NULL;
	int ndir = 0;
	int lo = 0, hi = 0;
	AppendBatchArg bad;

	for (uint32 i = 0; i < SIFT_CDDIR_MAX_ENTRIES; i++)
		ents[i] = (SiftColDeltaDirEntry) {.blkno = 100 + i, .granule_lo = 0, .granule_hi = 1, .nrecs = 1};

	/* Fill older page (10) to full capacity and verify append overflow/seq mismatch trip SIFT_INVARIANT */
	sift_cddir_page_init(m.older.data, 1, 1, InvalidBlockNumber, 0);
	ents[0].attnum_bloom = sift_cd_att_bit(65);
	sift_cddir_page_append_batch(m.older.data, ents, SIFT_CDDIR_MAX_ENTRIES, 0, x1, x1);
	pfree(ents);
	SIFT_CHECK(sift_cddir_page_check(m.older.data) == NULL);

	bad = (AppendBatchArg) {.page = m.older.data, .ents = extra, .n = 1, .expect_prev = SIFT_CDDIR_MAX_ENTRIES, .xid = x2};
	SIFT_CHECKF(!pgshim_try_invariant(do_append_batch, &bad, "h->total_delta_pages == expect_prev_total"), "appending past SIFT_CDDIR_MAX_ENTRIES must trip SIFT_INVARIANT");
	bad.expect_prev = 0;
	SIFT_CHECKF(!pgshim_try_invariant(do_append_batch, &bad, "h->total_delta_pages == expect_prev_total"), "mismatched expect_prev_total must trip SIFT_INVARIANT");
	SIFT_CHECK(sift_col_delta_anchor_sane(&anchor));

	/* Newer head page (20) starts with 1 entry (captured npages = MAX + 1), then grows in place to +2 entries */
	sift_cddir_page_init(m.newer.data, 2, 1, 10, SIFT_CDDIR_MAX_ENTRIES);
	sift_cddir_set_prefix(m.newer.data, sift_cddir_prefix(sift_cddir_page_hdr(m.older.data)));
	extra[0].attnum_bloom = sift_cd_att_bit(34);
	extra[1].attnum_bloom = sift_cd_att_bit(127);
	sift_cddir_page_append_batch(m.newer.data, &extra[0], 1, SIFT_CDDIR_MAX_ENTRIES, x2, x2);
	sift_cddir_page_append_batch(m.newer.data, &extra[1], 1, SIFT_CDDIR_MAX_ENTRIES + 1, x2, x2);
	SIFT_CHECK(sift_cddir_page_check(m.newer.data) == NULL);
	SIFT_CHECK(sift_cddir_prefix(sift_cddir_page_hdr(m.newer.data)) == (UINT32_C(1) << 31 | 6));
	sift_cddir_page_widen_last(m.newer.data, &(SiftColDeltaBatch) {.attnum_bloom = sift_cd_att_bit(76)});
	SIFT_CHECK(sift_cddir_prefix(sift_cddir_page_hdr(m.newer.data)) == (UINT32_C(1) << 31 | 6 | 4096));

	/* Newest page allows in-place growth past captured npages, while older page and short newest page fail */
	SIFT_CHECK(sift_cddir_page_span(m.newer.data, SIFT_CDDIR_MAX_ENTRIES + 1, true, &lo, &hi) == NULL);
	SIFT_CHECK(lo == SIFT_CDDIR_MAX_ENTRIES && hi == SIFT_CDDIR_MAX_ENTRIES + 1);
	SIFT_CHECK(sift_cddir_page_span(m.newer.data, SIFT_CDDIR_MAX_ENTRIES + 3, true, &lo, &hi) != NULL);
	SIFT_CHECK(sift_cddir_page_span(m.newer.data, SIFT_CDDIR_MAX_ENTRIES + 1, false, &lo, &hi) == NULL);
	SIFT_CHECK(lo == SIFT_CDDIR_MAX_ENTRIES && hi == SIFT_CDDIR_MAX_ENTRIES + 2);
	{
		SiftColDeltaAnchor bad_anchor = anchor;

		bad_anchor.npages = (uint16) (SIFT_CDDIR_MAX_ENTRIES + 3);
		SIFT_CHECK(sift_cddir_chain_entries(&bad_anchor, &reader, &out_ents, &dir_blks, &ndir) != NULL);
	}

	/* Prefix read returns only the captured anchor.npages prefix despite newer in-place append */
	SIFT_CHECK(sift_cddir_chain_entries(&anchor, &reader, &out_ents, &dir_blks, &ndir) == NULL);
	SIFT_CHECK(ndir == 2 && dir_blks[0] == 20 && dir_blks[1] == 10);
	SIFT_CHECK(out_ents[0].blkno == 100 && out_ents[SIFT_CDDIR_MAX_ENTRIES - 1].blkno == 100 + SIFT_CDDIR_MAX_ENTRIES - 1);
	SIFT_CHECK(out_ents[SIFT_CDDIR_MAX_ENTRIES].blkno == 500);
	pfree(out_ents);
	pfree(dir_blks);
}

int
main(void)
{
	SiftColDeltaWriter w = {
		.append_head = stub_append_head,
		.dir_data_head = stub_dir_data_head,
		.dir_promote = stub_dir_promote,
		.dir_add = stub_dir_add,
		.reserve_gens = stub_reserve_gens,
		.new_page = stub_new_page,
		.commit_anchor = stub_commit_anchor,
	};
	SiftColDeltaAnchor a = {
		.magic = SIFT_COL_DELTA_MAGIC,
		.version = SIFT_COL_DELTA_ANCHOR_VER,
		.npages = PG_UINT16_MAX,
		.delta_head_blkno = 500,
		.flags = SIFT_CDLA_INDEXED_DIR,
	};
	SiftColDeltaBatch b = {0};
	uint8		rec[SIFT_COL_DELTA_MAX_REC_BYTES];
	SiftColDeltaCol col = {.attnum = 2,.kind = SIFT_CELL_INT,.cell = {.i = 42}};
	SiftColDeltaTarget t = {.part_gen = 1,.granule_id = 0,.row_ordinal = 0,.tid = ((uint64) 1 << 16) | 1};
	FullTransactionId next = FullTransactionIdFromEpochAndXid(0, 100);
	uint32		n = sift_col_delta_encode(rec, sizeof(rec), &t, 10, 0, 0, &col, 1);
	AppendArg	arg = {.w = &w,.a = &a,.b = &b,.next = next};
	bool		ok;

	SIFT_CHECK(n > 0);
	sift_col_delta_batch_add(&b, next, rec);
	ok = pgshim_try_invariant(do_append, &arg, "a->npages + npages");
	SIFT_CHECKF(!ok, "appending past PG_UINT16_MAX must trip SIFT_INVARIANT instead of wrapping");
	SIFT_CHECKF(a.npages == PG_UINT16_MAX, "anchor npages must not wrap to %u", a.npages);
	SIFT_CHECKF(last_depth != 0, "new_page depth must not wrap to 0");
	sift_col_delta_batch_free(&b);
	test_cddir_prefix_and_append_bounds();
	return sift_check_summary();
}

/* Explicit unreached in-tree test doubles (not autostubbed) */
Buffer sift_blk_new(Relation rel, BlockNumber blk) { pgshim_unreached("sift_blk_new"); }
Buffer sift_blk_read(Relation rel, BlockNumber blk, int lockmode) { pgshim_unreached("sift_blk_read"); }
SiftColDeltaPageReader sift_col_delta_disk_reader(SiftColDeltaDiskReader *d) { pgshim_unreached("sift_col_delta_disk_reader"); }
void sift_col_delta_xlog_append(Relation rel, Buffer buf, Buffer dbuf, const SiftColDeltaBatch *b) { pgshim_unreached("sift_col_delta_xlog_append"); }
uint32 sift_crc32c(const void *data, Size len) { pgshim_unreached("sift_crc32c"); }
BlockNumber sift_fsm_alloc_meta_page(Relation rel) { pgshim_unreached("sift_fsm_alloc_meta_page"); }
const char * sift_index_ident(Relation index) { pgshim_unreached("sift_index_ident"); }
uint64 sift_manifest_new_gen(Relation rel, uint32 n) { pgshim_unreached("sift_manifest_new_gen"); }
void sift_newlog_end(SiftNewPageLog *l) { pgshim_unreached("sift_newlog_end"); }
void sift_page_expect(Relation rel, Page page, BlockNumber blk, SiftPageType type, uint64 gen, uint32 part_id) { pgshim_unreached("sift_page_expect"); }
pg_atomic_uint64 * sift_part_append_counter(const RelFileLocator *locator, uint32 part_id) { pgshim_unreached("sift_part_append_counter"); }
pg_atomic_uint64 * sift_part_cd_append_counter(const RelFileLocator *locator, uint32 part_id) { pgshim_unreached("sift_part_cd_append_counter"); }
void sift_xlog_done(SiftXlog *x) { pgshim_unreached("sift_xlog_done"); }
