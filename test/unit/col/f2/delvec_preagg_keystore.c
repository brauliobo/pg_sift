#include "postgres.h"

#include <math.h>
#include <time.h>

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "access/generic_xlog.h"
#include "port/pg_crc32c.h"
#include "storage/proc.h"

#include "col/f1/enc/enc.h"
#include "col/f2/del/delvec.h"
#include "col/f2/del/delvec_delta.h"
#include "col/f2/preagg/delta.h"
#include "col/f2/preagg/v2.h"
#include "col/keystore/int.h"
#include "col/keystore/keystore.h"
#include "core/f2/fsm/fsm.h"
#include "core/f2/meta.h"
#include "core/limits.h"
#include "core/maint/sched.h"
#include "core/xlog.h"
#include "test/common/check.h"
#include "test/common/pgshim.h"

int64_t		sift_limit_eff[SIFT_LIM_COUNT];
bool		sift_test_intern_gate = false;
int			sift_test_member_hash_bits = 0;

static PGPROC fake_proc;
PGPROC	   *MyProc = &fake_proc;

char	   *BufferBlocks;
Block	   *LocalBufferBlockPointers;

static FormData_pg_class fake_class = {.relkind = RELKIND_INDEX};
static RelationData fake_rel = {.rd_rel = &fake_class};

/* ---- Shared stubs for delvec, preagg, keystore ---- */

uint32
sift_crc32c(const void *data, Size len)
{
	pg_crc32c	crc;

	INIT_CRC32C(crc);
	COMP_CRC32C(crc, data, len);
	FIN_CRC32C(crc);
	return crc;
}

MemoryContext
sift_mem_allocset_create(MemoryContext parent, const char *name)
{
	return parent;
}

const char *
sift_index_ident(Relation index)
{
	return "b17c_test_idx";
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

void
sift_maint_written(uint64 bytes)
{
}

/* ---- Mock paged block store for C13 multi-extent delvec ---- */

#define DV_STORE_PAGES	1600U
#define DV_BASE_BLK		10U

static char *dv_pages;
static BlockNumber dv_next_blk = DV_BASE_BLK;
static int	dv_alloc_stream_calls = 0;

static void
dv_store_reset(void)
{
	if (dv_pages == NULL)
		dv_pages = calloc(DV_STORE_PAGES, BLCKSZ);
	else
		memset(dv_pages, 0, (size_t) DV_STORE_PAGES * BLCKSZ);
	BufferBlocks = dv_pages;
	dv_next_blk = DV_BASE_BLK;
	dv_alloc_stream_calls = 0;
}

Buffer
sift_blk_read(Relation rel, BlockNumber blk, int lockmode)
{
	SIFT_CHECKF(blk >= DV_BASE_BLK && blk - DV_BASE_BLK < DV_STORE_PAGES,
				"sift_blk_read out of range blk=%u", blk);
	return (Buffer) (blk - DV_BASE_BLK + 1);
}

Buffer
sift_blk_new(Relation rel, BlockNumber blk)
{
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
}

SiftExtent
sift_fsm_alloc(Relation rel, uint32 nblocks)
{
	SiftExtent	e;

	if (nblocks > SIFT_FSM_MAX_EXTENT)
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
						errmsg("sift: extent of %u blocks exceeds maximum %u", nblocks, SIFT_FSM_MAX_EXTENT)));
	SIFT_CHECK(dv_next_blk - DV_BASE_BLK + nblocks <= DV_STORE_PAGES);
	e = (SiftExtent) {dv_next_blk, nblocks};
	dv_next_blk += nblocks + 2;	/* leave gap so contiguous bugs fail */
	return e;
}

BlockNumber
sift_fsm_alloc_meta_page(Relation rel)
{
	BlockNumber b = dv_next_blk;

	SIFT_CHECK(dv_next_blk - DV_BASE_BLK + 1 <= DV_STORE_PAGES);
	dv_next_blk += 3;			/* gap between dir page and data extents */
	return b;
}

int
sift_fsm_alloc_stream(Relation rel, uint64 nblocks, SiftExtent *out, int max)
{
	int			n = 0;

	dv_alloc_stream_calls++;
	while (nblocks > 0)
	{
		uint32		take = (uint32) Min(nblocks, (uint64) 512);

		SIFT_CHECK(n < max);
		SIFT_CHECK(dv_next_blk - DV_BASE_BLK + take <= DV_STORE_PAGES);
		out[n++] = (SiftExtent) {dv_next_blk, take};
		dv_next_blk += take + 5;	/* non-contiguous extents! */
		nblocks -= take;
	}
	return n;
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

/* ---- Mock granule view for T3-18a delta subtraction ---- */

typedef struct MockGranuleData
{
	uint32	   *offsets;
	int64	   *dim_vals;
	int64	   *meas_vals;
	int			nelems;
} MockGranuleData;

static MockGranuleData mock_gran;

bool
sift_granule_array_layout(const SiftGranuleView *v, int col, SiftArrayLayout *out)
{
	memset(out, 0, sizeof(*out));
	out->offsets = mock_gran.offsets;
	return true;
}

int
sift_granule_chunk_len(const SiftGranuleView *v, int col)
{
	return mock_gran.nelems;
}

void
sift_granule_point_ints(const SiftGranuleView *v, int col, const uint16 *rows, uint16 nrows, int64 *out, bool *isnull)
{
	const int64 *src = col == 1 ? mock_gran.dim_vals : mock_gran.meas_vals;

	for (uint16 i = 0; i < nrows; i++)
	{
		out[i] = src[rows[i]];
		isnull[i] = false;
	}
}

void
sift_granule_ints(const SiftGranuleView *v, int col, int64 *out, bool *isnull)
{
	const int64 *src = col == 1 ? mock_gran.dim_vals : mock_gran.meas_vals;

	memcpy(out, src, (size_t) mock_gran.nelems * sizeof(int64));
	memset(isnull, 0, (size_t) mock_gran.nelems);
}

const SiftPartDict *
sift_granule_part_dict(const SiftGranuleView *v, int col, SiftDictKind kind)
{
	return NULL;
}

/* ---- Mock keystore harness for H9 ---- */

#define KS_MAX_SEGS 64

static SiftSegEntry ks_segs[KS_MAX_SEGS];
static int	ks_nsegs = 0;
static uint64 ks_next_gen = 100;
static uint64 ks_max_written_bytes = 0;
static int	ks_merge_updates = 0;
static int	ks_append_updates = 0;
static bool ks_reject_over_1g_merge = false;
static KeyStoreView ks_view;
static ViewPin ks_pin;
static uint64 ks_last_sw_len = 0;
static SiftExtent ks_sw_ext = {10, 1};

bool
SearchSysCacheExists(int cacheId, Datum key1, Datum key2, Datum key3, Datum key4)
{
	return true;
}

Oid
sift_rel_must_exist(Oid relid)
{
	return relid;
}

Relation
table_open(Oid relationId, LOCKMODE lockmode)
{
	return &fake_rel;
}

void
table_close(Relation relation, LOCKMODE lockmode)
{
}

bool
sift_keystore_is_store(Oid relid)
{
	return true;
}

KeyStoreView *
kview_open(Oid store, uint64 epoch, ViewPin **pin)
{
	*pin = &ks_pin;
	return &ks_view;
}

void
kview_release(ViewPin *pin)
{
}

void
kview_reset(KeyStoreView *v)
{
	v->npiece = 0;
	v->total = 0;
	v->indexed = 0;
	v->loaded = true;
}

void
kview_add(KeyStoreView *v, uint64 lo, uint64 dbase, SiftCDict *d)
{
	if (v->npiece == v->cap)
	{
		v->cap = v->cap == 0 ? 16 : v->cap * 2;
		v->piece = v->piece ? repalloc(v->piece, v->cap * sizeof(ViewPiece)) : palloc(v->cap * sizeof(ViewPiece));
	}
	v->piece[v->npiece++] = (ViewPiece) {.lo = lo, .dbase = dbase, .d = d};
	if (dbase + d->n > v->total)
		v->total = dbase + d->n;
}

SiftDirSnapshot *
sift_dir_read(Relation rel)
{
	SiftDirSnapshot *snap = palloc0(sizeof(SiftDirSnapshot) + ks_nsegs * sizeof(SiftSegEntry));

	snap->nsegs = ks_nsegs;
	if (ks_nsegs > 0)
		memcpy(snap->segs, ks_segs, ks_nsegs * sizeof(SiftSegEntry));
	return snap;
}

void
sift_dir_free(SiftDirSnapshot *snap)
{
	if (snap->chain != NULL)
		pfree(snap->chain);
	pfree(snap);
}

void
sift_dir_update(Relation rel, const SiftDirChange *chg)
{
	SiftMetaPageData meta = {0};
	SiftDirectoryData *dir = palloc0(sizeof(SiftDirectoryData) + (ks_nsegs + 2) * sizeof(SiftSegEntry));
	int			old_n = ks_nsegs;

	dir->nsegs = ks_nsegs;
	if (ks_nsegs > 0)
		memcpy(dir->segs, ks_segs, ks_nsegs * sizeof(SiftSegEntry));
	chg->fn(&meta, dir, NULL, chg->arg);
	if (dir->nsegs < old_n)
	{
		ks_merge_updates++;
		if (ks_reject_over_1g_merge)
			SIFT_CHECKF(false, "H9: merge_runs attempted to merge runs whose combined size exceeds 1 GiB");
	}
	else
		ks_append_updates++;
	SIFT_CHECK(dir->nsegs <= KS_MAX_SEGS);
	ks_nsegs = dir->nsegs;
	memcpy(ks_segs, dir->segs, ks_nsegs * sizeof(SiftSegEntry));
	pfree(dir);
}

void
sift_cdict_serialize(SiftCDict *d, const SiftCcPolicy *pol, uint32 form, StringInfo out)
{
	uint64		est = d->nbytes + (uint64) d->n * 8 + 16;

	/* Record serialized payload bytes and enforce real StringInfo 1 GiB ceiling */
	SIFT_CHECKF((uint64) out->len + est <= MaxAllocSize,
				"H9: write_run serialized payload %llu exceeds 1 GiB StringInfo ceiling",
				(unsigned long long) ((uint64) out->len + est));
	if (est > 4096)
		est = 4096;
	enlargeStringInfo(out, (int) est);
	memset(out->data + out->len, 0, (size_t) est);
	out->len += (int) est;
}

SiftWriteTarget *
sift_wt_begin(Relation rel, SiftWriteMode mode)
{
	return (SiftWriteTarget *) 1;
}

void
sift_wt_expect(SiftWriteTarget *wt, uint64 bytes)
{
}

uint64
sift_store_new_gen(Relation rel)
{
	return ks_next_gen++;
}

SiftStreamWriter *
sift_sw_begin(SiftWriteTarget *wt, uint64 gen)
{
	ks_last_sw_len = 0;
	return (SiftStreamWriter *) 1;
}

void
sift_sw_write(SiftStreamWriter *sw, const void *data, Size len)
{
	ks_last_sw_len += len;
	if (ks_last_sw_len > ks_max_written_bytes)
		ks_max_written_bytes = ks_last_sw_len;
}

SiftExtent *
sift_sw_finish(SiftStreamWriter *sw, int *nextents)
{
	*nextents = 1;
	return &ks_sw_ext;
}

BlockNumber
sift_wt_write_seghdr(SiftWriteTarget *wt, const SiftSegHeaderData *h, const SiftExtent *ext, uint32 n, const void *extra, uint32 extralen)
{
	return 20;
}

void
sift_wt_finish(SiftWriteTarget *wt)
{
}

TransactionId
GetCurrentTransactionId(void)
{
	return 500;
}

/* The session that interns the same key while this one waits for the extension lock */
static const char *ks_racer_key;

static void
ks_add_run(uint64 gen, uint64 lo, uint64 bytes, const char *key)
{
	SiftCDict  *d = sift_cdict_create(CurrentMemoryContext);

	(void) sift_cdict_intern(d, key, (uint32) strlen(key));
	kview_add(&ks_view, lo, lo, d);
	ks_segs[ks_nsegs++] = (SiftSegEntry) {.gen = gen, .kind = SIFT_SEG_VALRUN, .format = SIFT_COL_FORMAT_VSTORE,
										  .ndocs = 1, .sum_dl = lo, .bytes = bytes, .header_blk = DV_BASE_BLK};
}

void
sift_extension_lock(Relation rel)
{
	if (ks_racer_key)
		ks_add_run(ks_next_gen++, ks_view.total, 1024, ks_racer_key);
	ks_racer_key = NULL;
}

void
sift_extension_unlock(Relation rel)
{
}

bool
ConditionalLockPage(Relation relation, BlockNumber blkno, LOCKMODE lockmode)
{
	return true;
}

void
UnlockPage(Relation relation, BlockNumber blkno, LOCKMODE lockmode)
{
}

Buffer
ReadBuffer(Relation reln, BlockNumber blockNum)
{
	/* Return a zeroed dummy header page with nextents=0 */
	return sift_blk_read(reln, DV_BASE_BLK, BUFFER_LOCK_SHARE);
}

void
LockBuffer(Buffer buffer, int mode)
{
}

void
sift_cache_adopt_in(MemoryContext cx, MemoryContext parent)
{
}

const char *
sift_cdict_str(const SiftCDict *d, uint32 code, uint32 *len)
{
	*len = d->off[code + 1] - d->off[code];
	return d->bytes + d->off[code];
}

void
sift_store_check_page(Relation rel, Buffer buf, SiftPageType type, uint64 gen)
{
}

/* ---- C9: preagg shared-plan distinct escalation & put_dist guard ---- */

static void
test_c9_preagg_dist_escalation(void)
{
	const int	nrows = 128;
	int64		dim_i[128];
	uint32		codes1[128];
	uint32		codes2[128];
	SiftDictEnc dict1 = {.n = 100, .row_codes = codes1, .nrows = nrows};
	SiftDictEnc dict2 = {.n = 600000, .row_codes = codes2, .nrows = nrows};	/* (600000+7)/8 = 75000 > UINT16_MAX */
	const SiftDictEnc *dicts1[2] = {NULL, &dict1};
	const SiftDictEnc *dicts2[2] = {NULL, &dict2};
	SiftColIn	cols1[2] = {
		{.kind = SIFT_CELL_INT, .i = dim_i, .hint = SIFT_CHINT_AUTO},
		{.kind = SIFT_CELL_STR, .dcode = codes1, .hint = SIFT_CHINT_AUTO},
	};
	SiftColIn	cols2[2] = {
		{.kind = SIFT_CELL_INT, .i = dim_i, .hint = SIFT_CHINT_AUTO},
		{.kind = SIFT_CELL_STR, .dcode = codes2, .hint = SIFT_CHINT_AUTO},
	};
	SiftPreaggShare share = {
		.planned = true,
		.plan = {.ncols = 2,.ncubes = 1,.cube = {{.ndistinct = 1,.dist_leaf = {1},.max_groups_per_gran = 1}}}
	};
	SiftRows	rows1 = {.ncols = 2, .nrows = nrows, .cols = cols1, .preagg = true, .preagg_share = &share};
	SiftRows	rows2 = {.ncols = 2, .nrows = nrows, .cols = cols2, .preagg = true, .preagg_share = &share};
	int			gstart[2] = {0, nrows};
	SiftPreaggPlan plan1 = {0},
				plan2 = {0};

	for (int r = 0; r < nrows; r++)
	{
		dim_i[r] = r % 2;
		codes1[r] = (uint32) (r % 100);
		codes2[r] = (uint32) (r * 4000);	/* 128 distinct codes > SIFT_PAG_DIST_LIST_MAX (64) */
	}

	SIFT_CHECK(sift_preagg_v2_plan(&rows1, dicts1, gstart, 1, &plan1));
	{
		bool		has_leaf1 = false;

		for (int d = 0; d < plan1.cube[0].ndistinct; d++)
			has_leaf1 |= plan1.cube[0].dist_leaf[d] == 1;
		SIFT_CHECKF(plan1.ncubes >= 1 && has_leaf1,
					"C9 setup: part 1 should track low-card string leaf 1 as distinct");
	}

	/* Part 2 shares the plan, but leaf 1 escalated past SIFT_PAG_DIST_BM_BITS (32768) */
	(void) sift_preagg_v2_plan(&rows2, dicts2, gstart, 1, &plan2);
	for (int k = 0; k < plan2.ncubes; k++)
		for (int d = 0; d < plan2.cube[k].ndistinct; d++)
			SIFT_CHECKF(plan2.cube[k].dist_leaf[d] != 1,
						"C9: plan_holds accepted shared plan with dict->n=%u > SIFT_PAG_DIST_BM_BITS (%u)",
						dict2.n, SIFT_PAG_DIST_BM_BITS);

	/* Also verify put_dist / dist_add never truncates SiftPreaggDistRef.len when forced a high-card dict */
	{
		SiftPreaggPlan forced = {.ncubes = 1, .ncols = 2};
		SiftPreaggBuild *b;
		uint64		seclen = 0;
		char	   *sec;
		const SiftPreaggSecHdr *hdr;
		const SiftPreaggCubeDesc *cd;
		const SiftPreaggGroupHdr *grp;
		const SiftPreaggDistRef *ref;

		forced.cube[0] = (SiftPreaggCubeDesc) {
			.ndims = 0,
			.nmeasures = 0,
			.ndistinct = 1,
			.dist_leaf = {1},
			.max_groups_per_gran = 1,
		};
		b = sift_preagg_v2_begin(&forced, 1, NULL);
		SIFT_CHECK(sift_preagg_v2_add_granule(b, 0, cols2, nrows, dicts2, 1024 * 1024));
		sec = sift_preagg_v2_finish(b, &seclen);
		hdr = (const SiftPreaggSecHdr *) sec;
		cd = (const SiftPreaggCubeDesc *) (sec + hdr->cubes_off);
		grp = sift_pag_group(cd, sec + cd->cells_off, 0);
		ref = sift_pag_dist(cd, grp, 0);
		SIFT_CHECKF(ref->mode == SIFT_PDIST_OVERFLOW && ref->len == 0,
					"C9: put_dist did not overflow on dict->n=%u (got mode=%u len=%u)",
					dict2.n, ref->mode, ref->len);
		SIFT_CHECKF((grp->flags & SIFT_PGRP_DIST_OVERFLOW) != 0,
					"C9: group header missing SIFT_PGRP_DIST_OVERFLOW flag");
		pfree(sec);
	}
	pgshim_reset();
}

/* ---- C13: multi-extent deletion vector past SIFT_FSM_MAX_EXTENT ---- */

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

static const SiftDvOps test_dv_ops = {.committed = ops_committed, .fxid = ops_fxid};

static void
test_packed_delvec_row_bound(void)
{
	SiftGranuleDesc dir[] = {{.nrows = 128}, {.nrows = 64}};
	uint16		row = 63;
	SiftDvXmaxEntry xmax = {0};
	SiftDvGran	gran = {.granule_id = 1, .granule_rows = 64, .ndead = 1, .rows = &row, .xmax = &xmax};
	SiftDv		dv = {.part_gen = 77, .dv_gen = 88, .ngranules = 2, .ndirty = 1, .gran = &gran};
	uint64		len; const char *why = NULL;
	char	   *bytes = sift_dvd_serialize_packed(&dv, dir, &test_dv_ops, &len);
	SiftDvHeaderData *h = (SiftDvHeaderData *) bytes;
	const SiftDvGranuleEntry *e = (const SiftDvGranuleEntry *) (h + 1);
	SIFT_CHECK(sift_dvd_deserialize_packed(bytes, len, 192, 128, dir, &test_dv_ops, &why) != NULL);
	SIFT_CHECK(sift_dvd_deserialize_packed(bytes, h->stream_len, 192, 128, dir, &test_dv_ops, &why) != NULL);
	memcpy(bytes + e->payload_off, &(uint16) {64}, sizeof(row));
	h->crc32c = sift_crc32c(bytes + 12, h->stream_len - 12);
	SIFT_CHECK(sift_dvd_deserialize_packed(bytes, len, 192, 128, dir, &test_dv_ops, &why) == NULL);
	SIFT_CHECK(sift_dvd_deserialize_packed(bytes, h->stream_len, 192, 128, NULL, &test_dv_ops, &why) == NULL);
	pgshim_reset();
}

static void
run_c13_multi_extent(void *arg)
{
	const uint32 ng = 135;		/* 135 granules * ~66 KiB = ~8.9 MiB > SIFT_FSM_MAX_EXTENT (1024 pages) */
	uint16		grows[135];
	uint16		rows[SIFT_GRANULE_ROWS - 1];
	SiftDvXmaxEntry xmax[SIFT_GRANULE_ROWS - 1];
	SiftDvGran	g = {.granule_rows = SIFT_GRANULE_ROWS, .ndead = SIFT_GRANULE_ROWS - 1, .rows = rows, .xmax = xmax};
	SiftDvBuilder *b = sift_dvb_new(&test_dv_ops, ng, 77, 88);
	uint32		len = 0;
	char	   *bytes;
	SiftDvStream stream;
	SiftPartDesc desc = {.part_gen = 77};
	SiftPartDesc *descp = &desc;
	SiftDv	   *got;
	uint32		npages;

	for (int r = 0; r < SIFT_GRANULE_ROWS - 1; r++)
	{
		rows[r] = (uint16) r;
		xmax[r] = (SiftDvXmaxEntry) {.xmax = (TransactionId) (200 + r), .cmax = (CommandId) (r & 7)};
	}
	for (uint32 gid = 0; gid < ng; gid++)
	{
		grows[gid] = SIFT_GRANULE_ROWS;
		g.granule_id = gid;
		sift_dvb_gran(b, &g);
	}
	bytes = sift_dvb_finish(b, &len);
	npages = (uint32) SIFT_PAYLOAD_PAGES((uint64) len);
	SIFT_CHECKF(npages > SIFT_FSM_MAX_EXTENT, "C13 setup: expected npages=%u > SIFT_FSM_MAX_EXTENT=%u",
				npages, SIFT_FSM_MAX_EXTENT);

	stream = (SiftDvStream) {.bytes = bytes, .len = len, .dv_gen = 88};
	sift_dv_write_streams(&fake_rel, 1, &stream, &descp, 1, NULL);
	SIFT_CHECKF(dv_alloc_stream_calls == 1, "C13: expected sift_fsm_alloc_stream call, got %d", dv_alloc_stream_calls);
	SIFT_CHECKF(desc.dv_nblocks > SIFT_FSM_MAX_EXTENT, "C13: expected multi-extent dv_nblocks > %u, got %u",
				SIFT_FSM_MAX_EXTENT, desc.dv_nblocks);

	got = sift_dv_read(&fake_rel, &desc, 1, grows);
	SIFT_CHECKF(got != NULL && got->ndirty == (int) ng, "C13: roundtrip ndirty=%d != %u",
				got ? got->ndirty : -1, ng);
	SIFT_CHECKF(sift_dv_ndead(got) == (uint64) ng * (SIFT_GRANULE_ROWS - 1), "C13: roundtrip ndead mismatch");
	SIFT_CHECK(got->gran[0].rows[0] == 0 && got->gran[ng - 1].rows[SIFT_GRANULE_ROWS - 2] == SIFT_GRANULE_ROWS - 2);
	SIFT_CHECK(got->gran[ng - 1].xmax[100].xmax == 300);

	/* Verify sift_dv_extents enumerates dir page + all stream extents */
	{
		SiftExtent *exts = NULL;
		int			ne = sift_dv_extents(&fake_rel, &desc, &exts);
		uint32		sum = 0;

		SIFT_CHECKF(ne >= 3, "C13: expected >= 3 extents (dir + >=2 data), got %d", ne);
		SIFT_CHECK(exts != NULL && exts[0].start == desc.dv_blk && exts[0].nblocks == 1);
		for (int i = 0; i < ne; i++)
			sum += exts[i].nblocks;
		SIFT_CHECKF(sum == desc.dv_nblocks, "C13: extent sum %u != dv_nblocks %u", sum, desc.dv_nblocks);
		pfree(exts);
	}

	/* Verify delta append cleanly refuses multi-extent vector (forces CoW rewrite) */
	{
		bool		unaborted = false;
		SiftDvImage *img = sift_dv_image_read(&fake_rel, &desc, grows, &unaborted);
		SiftDvMark	mk = {.granule = 0, .row = SIFT_GRANULE_ROWS - 1, .xmax = 999, .cmax = 0};

		SIFT_CHECK(!sift_dv_append_delta(&fake_rel, &desc, img, &mk, 1));
	}
	pfree(bytes);
}

static void
test_c13_delvec_multi_extent(void)
{
	dv_store_reset();
	SIFT_CHECKF(pgshim_try(run_c13_multi_extent, NULL),
				"C13: multi-extent delvec write/read failed: %s", pgshim_errmsg);
	pgshim_reset();
}

/* ---- H9: keystore bounded runs (< 1 GiB) ---- */

static void
test_h9_keystore_bounded_run(void)
{
	SiftKeyStore *ks;
	SiftCDict  *batch;
	uint32		map[4];
	SiftCcPolicy pol = {.mode = SIFT_CCM_NONE};

	dv_store_reset();
	memset(&ks_view, 0, sizeof(ks_view));
	ks_view.cx = CurrentMemoryContext;
	ks_view.loaded = true;
	ks_nsegs = 0;
	ks_merge_updates = 0;
	ks_append_updates = 0;
	ks_max_written_bytes = 0;

	/* Seed 13 existing runs > VRUN_MERGE_ABOVE (12), each 300 MiB so any 4-run merge is 1.2 GiB > 1 GiB */
	for (int i = 0; i < 13; i++)
		ks_add_run((uint64) i + 1, (uint64) i, UINT64CONST(300) << 20, psprintf("seed_key_%02d", i));

	ks = sift_keystore_open(1, AccessShareLock);
	batch = sift_cdict_create(CurrentMemoryContext);
	(void) sift_cdict_intern(batch, "fresh_key_0", 11);

	/* On unpatched code, merge_runs blindly merges 4 x 300 MiB = 1.2 GiB runs */
	ks_reject_over_1g_merge = true;
	SIFT_CHECK(sift_keystore_intern(ks, batch, &pol, map) == 1);
	SIFT_CHECK(map[0] == 13);
	SIFT_CHECKF(ks_merge_updates == 0, "H9: oversized runs must not be merged past run ceiling");
	ks_reject_over_1g_merge = false;

	/* Now add 4 small runs beside the large ones: merge_runs should merge ONLY the small window */
	for (int i = 0; i < 4; i++)
		ks_add_run((uint64) (50 + i), (uint64) (14 + i), 1024, psprintf("small_key_%02d", i));
	batch = sift_cdict_create(CurrentMemoryContext);
	(void) sift_cdict_intern(batch, "fresh_key_1", 11);
	SIFT_CHECK(sift_keystore_intern(ks, batch, &pol, map) == 1);
	SIFT_CHECKF(ks_merge_updates == 1, "H9: small adjacent runs should still merge (got %d)", ks_merge_updates);

	sift_keystore_close(ks);
	pgshim_reset();
}

static void
ks_refresh(void *ks)
{
	sift_keystore_refresh(ks);
}

/* A key another session interned while this one waited for the extension lock is mapped to its code, and no empty run is written */
static void
test_keystore_intern_race(void)
{
	SiftKeyStore *ks;
	SiftCDict  *batch;
	uint32		map[1];
	SiftCcPolicy pol = {.mode = SIFT_CCM_NONE};
	int			appends;

	memset(&ks_view, 0, sizeof(ks_view));
	ks_view.cx = CurrentMemoryContext;
	ks_view.loaded = true;
	ks_nsegs = 0;
	for (int i = 0; i < 13; i++)
		ks_add_run((uint64) i + 1, (uint64) i, 1024, psprintf("seed_key_%02d", i));
	ks = sift_keystore_open(1, AccessShareLock);
	batch = sift_cdict_create(CurrentMemoryContext);
	(void) sift_cdict_intern(batch, "raced_key", 9);
	ks_racer_key = "raced_key";
	appends = ks_append_updates;
	SIFT_CHECK(sift_keystore_intern(ks, batch, &pol, map) == 0);
	SIFT_CHECK(map[0] == 13);
	SIFT_CHECKF(ks_append_updates == appends, "the race appended %d runs", ks_append_updates - appends);
	for (int i = 0; i < ks_nsegs; i++)
		SIFT_CHECKF(ks_segs[i].ndocs > 0, "run %d is empty", i);
	ks_segs[ks_nsegs++] = (SiftSegEntry) {.gen = 97, .kind = SIFT_SEG_VALRUN, .sum_dl = 14, .ndocs = 0, .bytes = 16};
	sift_keystore_refresh(ks);
	ks_segs[ks_nsegs++] = (SiftSegEntry) {.gen = 98, .kind = SIFT_SEG_VALRUN, .sum_dl = 14, .ndocs = 2, .bytes = 16};
	ks_segs[ks_nsegs++] = (SiftSegEntry) {.gen = 99, .kind = SIFT_SEG_VALRUN, .sum_dl = 15, .ndocs = 1, .bytes = 16};
	SIFT_CHECK(!pgshim_try(ks_refresh, ks));
	SIFT_CHECKF(strstr(pgshim_errmsg, "not contiguous") != NULL, "%s", pgshim_errmsg);
	sift_keystore_close(ks);
	pgshim_reset();
}

/* ---- T3-18a: O(1) lookup in row_fact_for and sub_fact_for ---- */

static double
now_sec(void)
{
	struct timespec ts;

	clock_gettime(CLOCK_MONOTONIC, &ts);
	return (double) ts.tv_sec + (double) ts.tv_nsec * 1e-9;
}

static double
bench_fact_build_and_sub(int nrows, int ngroups, bool verify_exact)
{
	const int	nelems = nrows * ngroups;
	uint32	   *eoff = palloc((nrows + 1) * sizeof(uint32));
	int64	   *dim_vals = palloc((size_t) nelems * sizeof(int64));
	int64	   *meas_vals = palloc((size_t) nelems * sizeof(int64));
	SiftColIn	cols[3] = {
		{.kind = SIFT_CELL_INT, .hint = SIFT_CHINT_LIST, .eoff = eoff},
		{.kind = SIFT_CELL_INT, .hint = SIFT_CHINT_AUTO, .group1 = 1, .i = dim_vals},
		{.kind = SIFT_CELL_INT, .hint = SIFT_CHINT_AUTO, .group1 = 1, .i = meas_vals},
	};
	const SiftDictEnc *dicts[3] = {NULL, NULL, NULL};
	SiftPreaggPlan plan = {.ncubes = 1, .ncols = 3, .exempt = 1};
	SiftPreaggCubeDesc *cd = &plan.cube[0];
	SiftPreaggBuild *b;
	uint64		seclen = 0;
	char	   *sec;
	double		t0,
				t1;

	*cd = (SiftPreaggCubeDesc) {
		.ndims = 1,
		.nmeasures = 1,
		.flags = SIFT_PCUBE_ELEMENTS | SIFT_PCUBE_LIST | SIFT_PCUBE_PER_FACT,
		.dim_leaf = {1},
		.dim_kind = {SIFT_PDIM_INT64},
		.meas_leaf = {2},
		.meas_kind = {SIFT_PMEAS_INT64},
		.max_groups_per_gran = 4096,
		.bin_meas = 1,
		.bin_cut = {2.0, 5.0},
	};
	for (int r = 0; r <= nrows; r++)
		eoff[r] = (uint32) (r * ngroups);
	for (int r = 0; r < nrows; r++)
		for (int g = 0; g < ngroups; g++)
		{
			dim_vals[r * ngroups + g] = g;
			meas_vals[r * ngroups + g] = (r + g) % 7;
		}

	t0 = now_sec();
	b = sift_preagg_v2_begin(&plan, 1, NULL);
	SIFT_CHECK(sift_preagg_v2_add_granule(b, 0, cols, nrows, dicts, UINT64CONST(64) << 20));
	sec = sift_preagg_v2_finish(b, &seclen);

	/* Now run sift_preagg_v2_subtract on all nrows rows */
	{
		const SiftPreaggSecHdr *hdr = (const SiftPreaggSecHdr *) sec;
		const SiftPreaggCubeDesc *scd = (const SiftPreaggCubeDesc *) (sec + hdr->cubes_off);
		const uint32 csize = sift_pag_cell_size(scd);
		SiftPreaggGran gran = {.ncells = (uint32) ngroups, .cells = palloc((size_t) ngroups * csize)};
		char		hdr_buf[sizeof(SiftGranuleHeader) + 4 * sizeof(SiftChunkRef)] = {0};
		SiftGranuleHeader *gh = (SiftGranuleHeader *) hdr_buf;
		SiftGranuleView view = {.hdr = gh};
		uint16	   *del_rows = palloc((size_t) nrows * sizeof(uint16));
		SiftPreaggReads reads = {.meas = 1, .minmax = 0, .float_sum = 1, .dist = 0, .per_fact = true};

		memcpy(gran.cells, sec + scd->cells_off, (size_t) ngroups * csize);
		gh->nchunks = 4;
		gh->chunks[2].flags = SIFT_CHUNK_ELEMS | (0 << SIFT_CHUNK_GROUP_SHIFT);
		gh->chunks[3].flags = SIFT_CHUNK_ELEMS | (0 << SIFT_CHUNK_GROUP_SHIFT);
		mock_gran = (MockGranuleData) {.offsets = eoff, .dim_vals = dim_vals, .meas_vals = meas_vals, .nelems = nelems};

		if (verify_exact)
		{
			const SiftPreaggGroupHdr *g0 = sift_pag_group(scd, gran.cells, 0);

			SIFT_CHECK(*sift_pag_fact_count(scd, g0) == (uint64) nrows);
			SIFT_CHECK(sift_pag_fact_meas(scd, g0, 0)->count_nonnull == (uint64) nrows);
		}
		for (int r = 0; r < nrows; r++)
			del_rows[r] = (uint16) r;
		SIFT_CHECK(sift_preagg_v2_subtract(scd, &gran, &view, del_rows, (uint16) nrows, &reads));
		if (verify_exact)
		{
			for (int g = 0; g < ngroups; g++)
			{
				const SiftPreaggGroupHdr *cg = sift_pag_group(scd, gran.cells, (uint32) g);

				SIFT_CHECK(cg->row_count == 0);
				SIFT_CHECK(*sift_pag_fact_count(scd, cg) == 0);
				SIFT_CHECK(sift_pag_fact_meas(scd, cg, 0)->count_nonnull == 0);
			}
		}
		pfree(del_rows);
		pfree(gran.cells);
	}
	t1 = now_sec();
	pfree(sec);
	pfree(eoff);
	pfree(dim_vals);
	pfree(meas_vals);
	return t1 - t0;
}

static void
test_t3_18a_fact_slot_o1(void)
{
	double		t_small,
				t_large,
				ratio;

	/* Warmup + exactness check */
	(void) bench_fact_build_and_sub(4, 32, true);
	pgshim_reset();

	/* Same total element count (32768): 256 rows x 128 groups vs 8 rows x 4096 groups.
	 * O(E*G) does 32x more probe work at G=4096; O(1) does ~1x. */
	t_small = bench_fact_build_and_sub(256, 128, false);
	pgshim_reset();
	t_large = bench_fact_build_and_sub(8, 4096, true);
	pgshim_reset();

	ratio = t_large / (t_small > 1e-6 ? t_small : 1e-6);
	SIFT_CHECKF(ratio < 6.0,
				"T3-18a: row_fact_for/sub_fact_for scaled super-linearly (G=128: %.4fs, G=4096: %.4fs, ratio=%.2fx)",
				t_small, t_large, ratio);
}

int
main(void)
{
	test_c9_preagg_dist_escalation();
	test_c13_delvec_multi_extent();
	test_packed_delvec_row_bound();
	test_h9_keystore_bounded_run();
	test_keystore_intern_race();
	test_t3_18a_fact_slot_o1();
	free(dv_pages);
	return sift_check_summary();
}
