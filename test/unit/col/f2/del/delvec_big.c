/*
 * test/unit/col/f2/del/delvec_big.c - deletion vector ceilings: builder past 512 MiB repalloc doubling and 1 GiB finish/read_stream, and delta appends past 65,536 granules (reads both wire versions).
 */
#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "access/generic_xlog.h"
#include "port/pg_crc32c.h"

#include "col/f2/del/delvec.h"
#include "col/f2/del/delvec_delta.h"
#include "col/f2/meta.h"
#include "core/f2/fsm/fsm.h"
#include "core/f2/meta.h"
#include "core/maint/sched.h"
#include "core/meta_peek.h"
#include "core/xlog.h"
#include "test/common/check.h"
#include "test/common/pgshim.h"
#include "test/common/pgtry.h"

#define BUF_PAGES		16
#define STREAM_BASE_BLK	100U
#define HUGE_BLK_BASE	100000U

char	   *BufferBlocks;
Block	   *LocalBufferBlockPointers;
static char buf_storage[BUF_PAGES * BLCKSZ];
static const char *huge_stream_ptr;
static uint32 huge_stream_len;
static uint64 huge_dv_gen;
static FormData_pg_class rel_form = {.relkind = RELKIND_INDEX};
static RelationData fake_rel = {.rd_rel = &rel_form};
static Buffer registered[MAX_GENERIC_XLOG_PAGES];
static int	nregistered;
static uint64 written;
static BlockNumber mock_next_blk = STREAM_BASE_BLK;
static bool mock_seq_alloc = false;
static bool mock_alloc_stream_fail = false;
static BlockNumber mock_blk_new_fail = InvalidBlockNumber;
static bool mock_release_fail = false;
static int	mock_release_calls = 0;
static int	mock_released_next = 0;
static SiftExtent mock_released_exts[16];
static int	mock_orphan_notes = 0;

uint32
sift_crc32c(const void *data, Size len)
{
	pg_crc32c	crc;

	INIT_CRC32C(crc);
	COMP_CRC32C(crc, data, len);
	FIN_CRC32C(crc);
	return crc;
}

uint16
sift_meta_resolve_minor(Relation rel)
{
	return SIFT_F2_FMT_2_3;
}

void
sift_col_meta_upgrade_minor(Relation rel, uint16 target_minor, uint64 add_compat_flags)
{
	SIFT_CHECK(target_minor == SIFT_F2_FMT_2_3);
	SIFT_CHECK(add_compat_flags == SIFT_F23_DV_V2);
}

void
sift_page_init_part(Page page, SiftPageType type, uint64 gen, uint32 part_id)
{
	PageHeaderData *ph = (PageHeaderData *) page;
	SiftPageOpaque o;

	memset(page, 0, BLCKSZ);
	ph->pd_lower = SIFT_PAGE_DATA_OFFSET;
	ph->pd_upper = BLCKSZ - MAXALIGN(sizeof(SiftPageOpaqueData));
	ph->pd_special = ph->pd_upper;
	o = SiftPageGetOpaque(page);
	o->type = type;
	o->gen = gen;
	o->part_id = part_id;
}

void
sift_page_expect(Relation rel, Page page, BlockNumber blk, SiftPageType type, uint64 gen, uint32 part_id)
{
	const SiftPageOpaqueData *o = SiftPageGetOpaque(page);

	if (!sift_page_layout_ok(page) || o->type != type || (gen != 0 && o->gen != gen) ||
		(part_id != SIFT_PART_ID_ANY && o->part_id != part_id))
		ereport(ERROR, (errcode(ERRCODE_DATA_CORRUPTED), errmsg("unexpected page %u", blk)));
}

Buffer
sift_blk_read(Relation rel, BlockNumber blk, int lockmode)
{
	if (blk >= HUGE_BLK_BASE)
	{
		uint32		p = blk - HUGE_BLK_BASE;
		uint64		from = SIFT_PAYLOAD_BYTES(p);
		uint32		used = from < huge_stream_len ? (uint32) Min((uint64) huge_stream_len - from, (uint64) SIFT_PAGE_PAYLOAD) : 0;
		Page		pg = BufferBlocks;

		sift_page_init_part(pg, SIFT_PT_DELVEC, huge_dv_gen, 1);
		if (used > 0)
			memcpy(SiftPageGetData(pg), huge_stream_ptr + from, used);
		SiftPageSetUsed(pg, used);
		return 1;
	}
	SIFT_CHECKF(blk >= STREAM_BASE_BLK && blk - STREAM_BASE_BLK < BUF_PAGES, "unexpected blk %u", blk);
	return (Buffer) (blk - STREAM_BASE_BLK + 1);
}

Buffer
sift_blk_new(Relation rel, BlockNumber blk)
{
	if (blk == mock_blk_new_fail)
		ereport(ERROR, (errmsg("mock blk_new failure at %u", blk)));
	return sift_blk_read(rel, blk, 0);
}

void
UnlockReleaseBuffer(Buffer buf)
{
}

GenericXLogState *
GenericXLogStart(Relation relation)
{
	return (GenericXLogState *) 1;
}

Page
GenericXLogRegisterBuffer(GenericXLogState *state, Buffer buffer, int flags)
{
	SIFT_CHECK(nregistered < MAX_GENERIC_XLOG_PAGES);
	registered[nregistered++] = buffer;
	return BufferGetPage(buffer);
}

XLogRecPtr
GenericXLogFinish(GenericXLogState *state)
{
	return 1;
}

void
GenericXLogAbort(GenericXLogState *state)
{
}

void
sift_xlog_done(SiftXlog *x)
{
	x->n = 0;
	x->state = NULL;
}

void
sift_maint_written(uint64 bytes)
{
	written += bytes;
}

void
sift_xlog_catch_release(SiftXlog *x, uint32 holdoff, Buffer extra pg_attribute_unused())
{
	InterruptHoldoffCount = holdoff;
	x->n = 0;
	x->state = NULL;
}

const char *
sift_index_ident(Relation index)
{
	return "items_idx";
}

SiftExtent
sift_fsm_alloc(Relation rel, uint32 nblocks)
{
	BlockNumber start = mock_seq_alloc ? mock_next_blk : STREAM_BASE_BLK;

	if (mock_seq_alloc)
		mock_next_blk += nblocks;
	return (SiftExtent) {start, nblocks};
}

BlockNumber
sift_fsm_alloc_meta_page(Relation rel)
{
	return mock_seq_alloc ? mock_next_blk++ : STREAM_BASE_BLK;
}

int
sift_fsm_alloc_stream(Relation rel, uint64 nblocks, SiftExtent *out, int max)
{
	if (mock_alloc_stream_fail)
		ereport(ERROR, (errmsg("mock alloc_stream failure")));
	SIFT_CHECK(max >= 1 && nblocks <= SIFT_FSM_MAX_EXTENT);
	out[0] = sift_fsm_alloc(rel, (uint32) nblocks);
	return 1;
}

void
sift_fsm_release(Relation rel pg_attribute_unused(), const SiftExtent *ext, int n, FullTransactionId safexid pg_attribute_unused())
{
	if (mock_release_fail)
		ereport(ERROR, (errmsg("mock release failure")));
	mock_release_calls++;
	for (int i = 0; i < n && mock_released_next < lengthof(mock_released_exts); i++)
		mock_released_exts[mock_released_next++] = ext[i];
}

void
sift_fsm_note_orphans(const RelFileLocator *loc pg_attribute_unused())
{
	mock_orphan_notes++;
}

void
sift_fsm_release_unpublished_quiet(Relation rel pg_attribute_unused(), SiftExtent *ext, int *n)
{
	if (n == NULL || *n <= 0)
		return;
	if (mock_release_fail)
	{
		sift_fsm_note_orphans(&rel->rd_locator);
		return;
	}
	mock_release_calls++;
	for (int i = 0; i < *n && mock_released_next < lengthof(mock_released_exts); i++)
		mock_released_exts[mock_released_next++] = ext[i];
	*n = 0;
}

FullTransactionId
ReadNextFullTransactionId(void)
{
	return FullTransactionIdFromU64(1000);
}

void
sift_xid_horizon_init(SiftXidHorizonCache *c, FullTransactionId horizon)
{
	memset(c, 0, sizeof(*c));
	c->next = FullTransactionIdFromU64(1000);
}

SiftHorizonStatus
sift_xid_horizon_status(SiftXidHorizonCache *c, TransactionId xid)
{
	return SIFT_H_COMMITTED_NEW;
}

void
sift_xid_cache_init(SiftXidCache *c, Snapshot snap)
{
	memset(c, 0, sizeof(*c));
}

bool
sift_vis_deleted_cached(SiftXidCache *c, TransactionId xmax, CommandId cmax)
{
	return true;
}

void
CheckForSerializableConflictOut(Relation relation, TransactionId xid, Snapshot snapshot)
{
}

static bool
ops_committed(void *ctx, TransactionId xmax)
{
	return true;
}

static FullTransactionId
ops_fxid(void *ctx, TransactionId xmax)
{
	return FullTransactionIdFromU64((uint64) xmax);
}

static const SiftDvOps test_ops = {.committed = ops_committed, .fxid = ops_fxid};

typedef struct HugeArg
{
	uint32		len;
} HugeArg;

/*
 * Drive sift_dvb_* past 512 MiB payload doubling boundary (1 GiB realloc) and past 1 GiB
 * serialized stream (MaxAllocSize), then roundtrip through read_stream + check_stream.
 */
static void
run_dvb_huge(void *arg)
{
	HugeArg    *a = arg;
	const uint32 npay_gran = 8200;	/* ~545 MiB payload -> crosses 512 MiB doubling */
	const uint32 nall_dead = 22000000U;	/* +528 MiB of SiftDvGranuleEntry -> total > 1 GiB */
	const uint32 ng = npay_gran + nall_dead;
	uint16		rows[SIFT_GRANULE_ROWS - 1];
	SiftDvXmaxEntry xmax[SIFT_GRANULE_ROWS - 1];
	SiftDvGran	g = {.granule_rows = SIFT_GRANULE_ROWS, .ndead = SIFT_GRANULE_ROWS - 1, .rows = rows, .xmax = xmax};
	SiftDvBuilder *b = sift_dvb_new(&test_ops, ng, 7, 11);
	uint32		len = 0,
				read_len = 0,
				base_len = 0;
	char	   *bytes;
	SiftPartDesc desc = {.part_gen = 7, .dv_gen = 11, .dv_blk = HUGE_BLK_BASE};
	SiftDvWalk	w;
	const char *why;

	for (int r = 0; r < SIFT_GRANULE_ROWS - 1; r++)
	{
		rows[r] = (uint16) r;
		xmax[r] = (SiftDvXmaxEntry) {.xmax = (TransactionId) (100 + r), .cmax = 0};
	}
	for (uint32 gid = 0; gid < npay_gran; gid++)
	{
		g.granule_id = gid;
		sift_dvb_gran(b, &g);
	}
	/* All-dead granules have 0 payload bytes and add 24-byte entries so total crosses 1 GiB */
	for (uint32 gid = npay_gran; gid < ng; gid++)
	{
		SiftDvGran	full = {.granule_id = gid, .granule_rows = 1, .ndead = 1, .rows = rows, .xmax = xmax};

		sift_dvb_gran(b, &full);
	}
	bytes = sift_dvb_finish(b, &len);
	SIFT_CHECKF(len > MaxAllocSize, "serialized delvec len=%u must exceed 1 GiB MaxAllocSize", len);
	why = sift_dvd_check_stream(bytes, len, 7, 11, &base_len);
	SIFT_CHECKF(why == NULL && base_len == len, "sift_dvd_check_stream: %s", why ? why : "");

	huge_stream_ptr = bytes;
	huge_stream_len = len;
	huge_dv_gen = 11;
	desc.dv_nblocks = (uint32) SIFT_PAYLOAD_PAGES((uint64) len);
	w = (SiftDvWalk) {.rel = &fake_rel, .desc = &desc};
	sift_dv_walk_begin(&w, &fake_rel, &desc, NULL);
	read_len = w.len;
	SIFT_CHECKF(read_len == len, "walk read_len=%u != len=%u", read_len, len);
	sift_dv_walk_end(&w);
	pfree(bytes);
	a->len = len;
}

static void
test_dvb_past_512m_and_1g(void)
{
	HugeArg		a = {0};

	SIFT_CHECKF(pgshim_try(run_dvb_huge, &a), "sift_dvb_* past 512 MiB / 1 GiB failed: %s", pgshim_errmsg);
	pgshim_reset();
}

/*
 * Delta append + read roundtrip with granule >= 65536 (mixed with granule < 65536 and
 * v1 SIFT_DV_DELTA_MAGIC compatibility).
 */
static void
run_delta_gran65536(void *arg)
{
	const uint32 ng = 70000;
	uint16	   *grows = palloc(ng * sizeof(uint16));
	SiftDv	   *base = palloc0(sizeof(SiftDv));
	SiftDvGran	bg = {.granule_id = 10, .granule_rows = 64, .ndead = 1};
	uint16		brow = 1;
	SiftDvXmaxEntry bxmax = {.xmax = 50, .cmax = 0};
	SiftPartDesc desc = {.part_gen = 21, .dv_gen = 31};
	SiftDvImage *img;
	bool		unaborted = false;
	SiftDvMark	marks[3] = {
		{.granule = 10, .row = 5, .xmax = 101, .cmax = 1},
		{.granule = 65536, .row = 12, .xmax = 101, .cmax = 1},
		{.granule = 69999, .row = 33, .xmax = InvalidTransactionId, .cmax = 0},
	};
	SiftDv	   *got;
	const SiftDvGran *g;

	for (uint32 i = 0; i < ng; i++)
		grows[i] = 64;
	bg.rows = &brow;
	bg.xmax = &bxmax;
	base->part_gen = 21;
	base->dv_gen = 31;
	base->ngranules = ng;
	base->ndirty = 1;
	base->gran = &bg;
	sift_dv_write(&fake_rel, base, 1, &desc);
	desc.dv_nblocks = 4;		/* slack pages for delta tail */

	img = sift_dv_image_read(&fake_rel, &desc, grows, &unaborted);
	/* DV v2 with > 64,384 granules has a multi-page coverage bitmap and falls back to CoW rewrite */
	SIFT_CHECK(sift_dv_prepare_delta(&fake_rel, &desc, img, marks, lengthof(marks), CurrentMemoryContext) == NULL);

	/* Strip DV v2 coverage bitmap into a v1 base stream so 32-bit delta append past granule 65536 runs */
	{
		const SiftDvHeaderData *v2h = sift_dv_image_header(img);
		const char *v2bytes = (const char *) v2h;
		const uint32 v2_ent_off = sift_dv_entries_off(v2bytes);
		const uint32 drop = v2_ent_off - (uint32) sizeof(SiftDvHeaderData);
		const uint32 base_stream_len = v2h->stream_len - drop;
		Page		p0 = buf_storage + (Size) (desc.dv_blk - STREAM_BASE_BLK) * BLCKSZ;
		char	   *dst = SiftPageGetData(p0);
		SiftDvHeaderData *v1h = (SiftDvHeaderData *) dst;
		SiftDvGranuleEntry *ent = (SiftDvGranuleEntry *) (v1h + 1);

		*v1h = *v2h;
		v1h->version = SIFT_DV_VERSION;
		v1h->flags &= ~SIFT_DV_FLAG_HAS_COV;
		v1h->stream_len = base_stream_len;
		memcpy(dst + sizeof(SiftDvHeaderData), v2bytes + v2_ent_off, base_stream_len - sizeof(SiftDvHeaderData));
		for (uint32 i = 0; i < v1h->ndirty_granules; i++)
		{
			if (ent[i].payload_off != 0)
				ent[i].payload_off -= drop;
			if (ent[i].xmax_off != 0)
				ent[i].xmax_off -= drop;
		}
		v1h->crc32c = sift_crc32c(dst + 12, base_stream_len - 12);
		SiftPageSetUsed(p0, base_stream_len);
		img = sift_dv_image_read(&fake_rel, &desc, grows, &unaborted);
	}
	nregistered = 0;
	SiftDvAppend *append = sift_dv_prepare_delta(&fake_rel, &desc, img, marks, lengthof(marks), CurrentMemoryContext);
	SIFT_CHECK(append != NULL);
	sift_dv_write_delta(&fake_rel, &desc, append);
	pfree(append);
	SIFT_CHECKF(registered[nregistered - 1] == (Buffer) (desc.dv_blk - STREAM_BASE_BLK + 1),
				"the header page must be the last page of the append record so replay never shows it before its tail");

	got = sift_dv_read(&fake_rel, &desc, 1, grows);
	SIFT_CHECKF(got != NULL && got->ndirty == 3, "got %d dirty granules, want 3", got ? got->ndirty : -1);
	g = sift_dv_granule(got, 10);
	SIFT_CHECKF(g != NULL && g->ndead == 2 && g->rows[0] == 1 && g->rows[1] == 5, "granule 10 mismatch");
	g = sift_dv_granule(got, 65536);
	SIFT_CHECKF(g != NULL && g->ndead == 1 && g->rows[0] == 12 && g->xmax[0].xmax == 101, "granule 65536 mismatch");
	g = sift_dv_granule(got, 69999);
	SIFT_CHECKF(g != NULL && g->ndead == 1 && g->rows[0] == 33 && !TransactionIdIsValid(g->xmax[0].xmax), "granule 69999 mismatch");

	/* Verify v1 SIFT_DV_DELTA_MAGIC tail compatibility directly */
	{
		SiftDvDeltaChunkHdr h = {.magic = SIFT_DV_DELTA_MAGIC, .granule_id = 42, .nmarks = 1, .xmax = 77, .cmax = 0};
		char		tail[SIFT_DV_CHUNK_BYTES(1)] = {0};
		uint16		r = 9;
		SiftDv	   *v1dv = palloc0(sizeof(SiftDv));
		const char *why;

		v1dv->gran = palloc0(sizeof(SiftDvGran));
		memcpy(tail, &h, sizeof(h));
		memcpy(tail + sizeof(h), &r, sizeof(r));
		why = sift_dvd_read_tail(v1dv, tail, 0, sizeof(tail), grows, ng, &test_ops);
		SIFT_CHECKF(why == NULL && v1dv->ndirty == 1 && v1dv->gran[0].granule_id == 42 && v1dv->gran[0].rows[0] == 9,
					"v1 SIFT_DV_DELTA_MAGIC read failed: %s", why ? why : "");
	}
}

static void
test_delta_gran65536(void)
{
	SIFT_CHECKF(pgshim_try(run_delta_gran65536, NULL), "delta granule >= 65536 failed: %s", pgshim_errmsg);
	pgshim_reset();
}

/* An append over three pages: replay applies the pages in the order of the record, so the header page with the new length comes after the tail */
static void
run_delta_spans_pages(void *arg)
{
	const uint32 ng = 8;
	const int	n = 5 * 2048;
	uint16	   *grows = palloc(ng * sizeof(uint16));
	SiftDv	   *base = palloc0(sizeof(SiftDv));
	SiftDvGran	bg = {.granule_id = 0,.granule_rows = 4096,.ndead = 1};
	uint16		brow = 4095;
	SiftDvXmaxEntry bxmax = {.xmax = 50,.cmax = 0};
	SiftPartDesc desc = {.part_gen = 22,.dv_gen = 32};
	SiftDvMark *marks = palloc(n * sizeof(SiftDvMark));
	bool		unaborted = false;
	SiftDvImage *img;
	SiftDv	   *got;

	for (uint32 i = 0; i < ng; i++)
		grows[i] = 4096;
	for (int i = 0; i < n; i++)
		marks[i] = (SiftDvMark) {.granule = 1 + i / 2048,.row = (uint16) (i % 2048),.xmax = 102,.cmax = 1};
	bg.rows = &brow;
	bg.xmax = &bxmax;
	*base = (SiftDv) {.part_gen = 22,.dv_gen = 32,.ngranules = ng,.ndirty = 1,.gran = &bg};
	const uint64 before = written;

	sift_dv_write(&fake_rel, base, 1, &desc);
	SIFT_CHECK(written - before == (uint64) desc.dv_nblocks * BLCKSZ);
	desc.dv_nblocks = 4;
	for (uint32 p = 1; p < desc.dv_nblocks; p++)
		sift_page_init_part(BufferGetPage((Buffer) (desc.dv_blk - STREAM_BASE_BLK + 1 + p)), SIFT_PT_DELVEC, desc.dv_gen, 1);
	img = sift_dv_image_read(&fake_rel, &desc, grows, &unaborted);
	nregistered = 0;
	SiftDvAppend *append = sift_dv_prepare_delta(&fake_rel, &desc, img, marks, n, CurrentMemoryContext);
	SIFT_CHECK(append != NULL);
	sift_dv_write_delta(&fake_rel, &desc, append);
	pfree(append);
	SIFT_CHECKF(nregistered == 3, "%d pages in the append record, want 3", nregistered);
	SIFT_CHECKF(registered[nregistered - 1] == (Buffer) (desc.dv_blk - STREAM_BASE_BLK + 1), "the header page is not last in the record");
	got = sift_dv_read(&fake_rel, &desc, 1, grows);
	SIFT_CHECKF(got != NULL && got->ndirty == 6, "got %d dirty granules, want 6", got ? got->ndirty : -1);
	for (uint32 g = 1; got != NULL && g <= 5; g++)
		SIFT_CHECKF(sift_dv_granule(got, g) != NULL && sift_dv_granule(got, g)->ndead == 2048, "granule %u lost marks", g);
}

static void
test_delta_spans_pages(void)
{
	SIFT_CHECKF(pgshim_try(run_delta_spans_pages, NULL), "delta over three pages failed: %s", pgshim_errmsg);
	pgshim_reset();
}

/*
 * A vector of more blocks than an extent of the free space map holds lists its other extents in its first page: a settle hands every one of them back, after the extents already
 * gathered (R2-B4-03)
 */
static void
run_multi_extent(void *arg)
{
	struct
	{
		SiftDvHeaderData h;
		SiftExtent	ext[3];
	}			page = {.h = {.nextents = 3},.ext = {{5000, SIFT_FSM_MAX_EXTENT}, {7000, SIFT_FSM_MAX_EXTENT}, {9000, 2}}};
	SiftPartDesc desc = {.part_gen = 7,.dv_gen = 13,.dv_blk = HUGE_BLK_BASE,.dv_nblocks = 2 * SIFT_FSM_MAX_EXTENT + 3};
	SiftExtent *v = palloc(sizeof(SiftExtent));
	int			n = 1;

	v[0] = (SiftExtent) {42, 1};
	huge_stream_ptr = (const char *) &page;
	huge_stream_len = sizeof(page);
	huge_dv_gen = 13;
	sift_dv_extents_push(&fake_rel, &desc, &v, &n);
	SIFT_CHECKF(n == 5, "%d extents gathered, want the one before and the 4 of the vector", n);
	SIFT_CHECKF(v[0].start == 42 && v[1].start == HUGE_BLK_BASE && v[1].nblocks == 1, "the first page of the vector is not handed back first");
	for (int i = 0; i < 3; i++)
		SIFT_CHECKF(n == 5 && v[2 + i].start == page.ext[i].start && v[2 + i].nblocks == page.ext[i].nblocks, "extent %d of the vector is not handed back", i);
	pfree(v);
}

static void
test_multi_extent(void)
{
	SIFT_CHECKF(pgshim_try(run_multi_extent, NULL), "the extents of a vector of many failed: %s", pgshim_errmsg);
	pgshim_reset();
}

typedef struct PartialFailArg
{
	SiftDvStream streams[2];
	SiftPartDesc d[2];
	SiftPartDesc *dp[2];
	SiftUncommittedGuard *guard;
} PartialFailArg;

static void
run_partial_write_streams(void *arg)
{
	PartialFailArg *a = arg;

	sift_dv_write_streams(&fake_rel, 1, a->streams, a->dp, 2, a->guard);
}

/* Partial failure mid-batch in sift_dv_write_streams tracks/releases already-allocated extents or notes orphans */
static void
test_dv_write_streams_partial_failure(void)
{
	SiftDvHeaderData h0 = {.magic = SIFT_DV_MAGIC, .version = SIFT_DV_VERSION, .stream_len = 1};
	SiftDvHeaderData h1_big = {.magic = SIFT_DV_MAGIC, .version = SIFT_DV_VERSION, .stream_len = (uint32) ((SIFT_FSM_MAX_EXTENT + 1) * SIFT_PAGE_PAYLOAD)};
	SiftDvHeaderData h1_small = {.magic = SIFT_DV_MAGIC, .version = SIFT_DV_VERSION, .stream_len = 1};
	SiftUncommittedGuard guard;
	PartialFailArg a = {0};

	pgshim_error_hook = pgtry_throw;

	/* 1. Caller guard tracks stream 0 extent + stream 1 dir_blk before sift_fsm_alloc_stream fails */
	mock_seq_alloc = true;
	mock_next_blk = STREAM_BASE_BLK;
	mock_alloc_stream_fail = true;
	mock_blk_new_fail = InvalidBlockNumber;
	mock_release_fail = false;
	mock_release_calls = 0;
	mock_released_next = 0;
	mock_orphan_notes = 0;
	InterruptHoldoffCount = 0;
	nregistered = 0;

	sift_uncommitted_guard_init(&guard, &fake_rel);
	a.streams[0] = (SiftDvStream) {.bytes = (char *) &h0, .len = sizeof(h0), .dv_gen = 10};
	a.streams[1] = (SiftDvStream) {.bytes = (char *) &h1_big, .len = h1_big.stream_len, .dv_gen = 11};
	a.dp[0] = &a.d[0];
	a.dp[1] = &a.d[1];
	a.guard = &guard;

	SIFT_CHECK(!pgshim_try(run_partial_write_streams, &a));
	SIFT_CHECKF(guard.next == 2, "expected 2 tracked extents (stream0 + stream1 dir_blk), got %d", guard.next);
	SIFT_CHECK(guard.ext[0].start == STREAM_BASE_BLK && guard.ext[0].nblocks == 1);
	SIFT_CHECK(guard.ext[1].start == STREAM_BASE_BLK + 1 && guard.ext[1].nblocks == 1);
	sift_uncommitted_guard_finish(&guard, false);
	SIFT_CHECKF(mock_release_calls == 1 && mock_released_next == 2,
				"expected quiet release of both extents (calls=%d exts=%d)", mock_release_calls, mock_released_next);
	SIFT_CHECK(InterruptHoldoffCount == 0);

	/* 2. guard == NULL uses internal guard: write_queued failure releases stream 0 + stream 1 extents */
	mock_alloc_stream_fail = false;
	mock_next_blk = STREAM_BASE_BLK;
	mock_blk_new_fail = STREAM_BASE_BLK + 1;
	mock_release_calls = 0;
	mock_released_next = 0;
	mock_orphan_notes = 0;
	nregistered = 0;
	a.streams[1] = (SiftDvStream) {.bytes = (char *) &h1_small, .len = sizeof(h1_small), .dv_gen = 12};
	a.guard = NULL;

	SIFT_CHECK(!pgshim_try(run_partial_write_streams, &a));
	SIFT_CHECKF(mock_release_calls == 1 && mock_released_next == 2,
				"guard==NULL must release both extents on mid-batch write error (calls=%d exts=%d)", mock_release_calls, mock_released_next);
	SIFT_CHECK(mock_released_exts[0].start == STREAM_BASE_BLK && mock_released_exts[1].start == STREAM_BASE_BLK + 1);
	SIFT_CHECK(InterruptHoldoffCount == 0);

	/* 3. When quiet release itself fails during guard==NULL unwind, sift_fsm_note_orphans is called */
	mock_next_blk = STREAM_BASE_BLK;
	mock_release_fail = true;
	mock_orphan_notes = 0;
	nregistered = 0;
	SIFT_CHECK(!pgshim_try(run_partial_write_streams, &a));
	SIFT_CHECKF(mock_orphan_notes == 1, "expected orphan note when quiet release fails (%d)", mock_orphan_notes);
	SIFT_CHECK(InterruptHoldoffCount == 0);

	mock_seq_alloc = false;
	mock_blk_new_fail = InvalidBlockNumber;
	mock_release_fail = false;
	pgshim_error_hook = NULL;
	pgshim_reset();
}

int
main(void)
{
	BufferBlocks = buf_storage;
	test_multi_extent();
	test_delta_gran65536();
	test_delta_spans_pages();
	test_dvb_past_512m_and_1g();
	test_dv_write_streams_partial_failure();
	return sift_check_summary();
}
