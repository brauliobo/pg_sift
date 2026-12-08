#define SIFT_TESTING 1

#include "postgres.h"
#include "storage/buffile.h"

/* Mock BufFile that enforces PostgreSQL's 1 GiB MAX_PHYSICAL_FILESIZE limit on fileno=0 BufFileSeek */
typedef struct MockBufFile
{
	uint64		pos;
	uint64		base;
	char		data[256];
	bool		used_seek_block;
} MockBufFile;

static int
mock_buffile_seek(BufFile *f, int fileno, off_t off, int whence)
{
	MockBufFile *m = (MockBufFile *) f;

	if (whence == SEEK_SET)
	{
		if (fileno == 0 && (uint64) off >= (UINT64CONST(1) << 30))
			return -1;
		m->pos = (uint64) fileno * (UINT64CONST(1) << 30) + (uint64) off;
		return 0;
	}
	if (whence == SEEK_CUR)
	{
		m->pos += (uint64) off;
		return 0;
	}
	return -1;
}

static int pg_attribute_unused()
mock_buffile_seek_block(BufFile *f, int64 blknum)
{
	MockBufFile *m = (MockBufFile *) f;

	m->used_seek_block = true;
	m->pos = (uint64) blknum * BLCKSZ;
	return 0;
}

static void
mock_buffile_write(BufFile *f, const void *ptr, size_t size)
{
	MockBufFile *m = (MockBufFile *) f;

	if (m->pos >= m->base && m->pos - m->base + size <= sizeof(m->data))
		memcpy(m->data + (m->pos - m->base), ptr, size);
	m->pos += size;
}

static void
mock_buffile_read_exact(BufFile *f, void *ptr, size_t size)
{
	MockBufFile *m = (MockBufFile *) f;

	if (m->pos >= m->base && m->pos - m->base + size <= sizeof(m->data))
		memcpy(ptr, m->data + (m->pos - m->base), size);
	else
		memset(ptr, 0, size);
	m->pos += size;
}

#define BufFileSeek			mock_buffile_seek
#define BufFileSeekBlock	mock_buffile_seek_block
#define BufFileWrite		mock_buffile_write
#define BufFileReadExact	mock_buffile_read_exact
#include "col/f2/scope/pack.c"
#undef BufFileSeek
#undef BufFileSeekBlock
#undef BufFileWrite
#undef BufFileReadExact

#include "col/f2/cube/int.h"
#include "core/par/pool.h"
#include "port/pg_crc32c.h"
#include "test/common/check.h"
#include "test/common/pgshim.h"

#include <stdatomic.h>
#include <time.h>

volatile sig_atomic_t QueryCancelPending = false;
volatile sig_atomic_t ProcDiePending = false;
volatile sig_atomic_t InterruptPending = false;
int			temp_file_limit = -1;
sigjmp_buf *PG_exception_stack = NULL;
ErrorContextCallback *error_context_stack = NULL;

static SiftSecDirEntry mock_sec;
static const char *mock_sec_data;

const SiftSecDirEntry *
sift_part_section(const SiftPart *part, uint16 tag)
{
	return tag == SEC_SCOPE_HDR ? &mock_sec : NULL;
}

void
sift_part_read_section_bytes(Relation rel, const SiftPart *part, const SiftSecDirEntry *sec,
							 uint64 off, uint64 len, void *out)
{
	memcpy(out, mock_sec_data + off, len);
}

uint64
sift_f2_rel_hash(Relation rel)
{
	return 0;
}

const char *
sift_scope_hot_sub_get(const ScopeHotSubKey *key, uint32 *len)
{
	return NULL;
}

bool
sift_scope_hot_sub_copy(const ScopeHotSubKey *key, uint32 off, uint32 len, uint32 expect_total, char *dst)
{
	return false;
}

bool
sift_scope_hot_sub_put(const ScopeHotSubKey *key, uint32 relhash, const char *bytes, uint32 len)
{
	return false;
}

uint32
sift_crc32c(const void *data, Size len)
{
	pg_crc32c	crc;

	INIT_CRC32C(crc);
	COMP_CRC32C(crc, data, len);
	FIN_CRC32C(crc);
	return crc;
}

/* Toggleable POSIX-thread pool mock with trapshim worker enforcement (no palloc/ereport on helpers) */
int			max_parallel_maintenance_workers = 0;
static bool g_par_pool_enabled = false;
static bool g_par_pool_busy = false;
static Size g_mock_maint_budget = (Size) (64 << 20);
static atomic_uint_fast64_t g_par_pool_dispatches;

typedef struct MockPoolArg
{
	SiftParJobFn fn;
	void	   *ctx;
	int			worker;
} MockPoolArg;

static pthread_t g_mock_tids[16];
static MockPoolArg g_mock_args[16];
static int	g_mock_nhelpers = 0;

static void *
mock_pool_worker(void *p)
{
	MockPoolArg *a = p;

	sift_test_in_worker = true;
	sift_colz_thread_init();
	a->fn(a->worker, a->ctx);
	sift_colz_thread_fini();
	return NULL;
}

bool
sift_par_pool_usable(void)
{
	return g_par_pool_enabled;
}

bool
sift_par_pool_busy(void)
{
	return g_par_pool_busy;
}

void
sift_par_pool_start(int nthreads, SiftParJobFn fn, SiftParStopFn stop, void *ctx)
{
	int			helpers = Min(nthreads - 1, 16);

	(void) stop;
	SIFT_CHECK(g_par_pool_enabled && !g_par_pool_busy && nthreads >= 2);
	g_par_pool_busy = true;
	g_mock_nhelpers = helpers;
	atomic_fetch_add_explicit(&g_par_pool_dispatches, 1, memory_order_relaxed);
	for (int i = 0; i < helpers; i++)
	{
		g_mock_args[i] = (MockPoolArg) {.fn = fn, .ctx = ctx, .worker = i + 1};
		SIFT_CHECK(pthread_create(&g_mock_tids[i], NULL, mock_pool_worker, &g_mock_args[i]) == 0);
	}
}

void
sift_par_pool_wait(void)
{
	for (int i = 0; i < g_mock_nhelpers; i++)
		SIFT_CHECK(pthread_join(g_mock_tids[i], NULL) == 0);
	g_mock_nhelpers = 0;
	g_par_pool_busy = false;
}

void
sift_par_pool_drain(void)
{
	sift_par_pool_wait();
}

Size
sift_mem_budget_bytes(SiftBudgetClass cls, int nparticipants, int noperators)
{
	(void) cls;
	return g_mock_maint_budget / Max(nparticipants * noperators, 1);
}

typedef struct HighOffArg
{
	MockBufFile *mf;
	uint64		off;
	const char *in;
	char	   *out;
	uint64		len;
} HighOffArg;

static void
run_high_off_rw(void *arg)
{
	HighOffArg *a = arg;

	sift_f2_scope_file_seek((BufFile *) a->mf, a->off);
	mock_buffile_write((BufFile *) a->mf, a->in, a->len);
	sift_f2_scope_file_read((BufFile *) a->mf, a->off, a->len, a->out);
}

static void
check_buffile_past_1gb(void)
{
	const uint64 big_off = (UINT64CONST(1536) << 20) + 123;
	const char	msg[] = "past-1gb-buffile-seek-block";
	char		got[sizeof(msg)] = {0};
	MockBufFile mf = {.base = big_off};
	HighOffArg	arg = {.mf = &mf, .off = big_off, .in = msg, .out = got, .len = sizeof(msg)};
	bool		ok = pgshim_try(run_high_off_rw, &arg);

	SIFT_CHECKF(ok, "H1: buffile seek past 1 GiB failed: %s", pgshim_errmsg);
	SIFT_CHECKF(mf.used_seek_block, "H1: did not use BufFileSeekBlock for >1 GiB offset");
	SIFT_CHECKF(ok && memcmp(got, msg, sizeof(msg)) == 0, "H1: read back mismatch past 1 GiB");
}

static void
check_dict_roundtrip(uint32 nentries, const char *label)
{
	SiftScopeDict d;
	SiftEmit	em = {0};
	SiftKeyRec	rec = {0};
	StringInfoData raw,
				packed;
	ScopeChunkTreeHdr hdr;
	RelationData dummy_rel = {0};
	SiftPart	dummy_part = {0};
	SiftScopeMeta m = {0};

	sift_sdict_init(&d, CurrentMemoryContext);
	for (uint32 i = 0; i < nentries; i++)
	{
		char		buf[64];
		int			n = snprintf(buf, sizeof(buf), "dict_entry_payload_%06u_padding_for_subchunk_test", i);

		(void) sift_sdict_intern(&d, buf, (uint32) n);
	}
	initStringInfo(&raw);
	em.hdr.nkeys = 1;
	em.hdr.time_leaf = -1;
	em.dict_src = &d;
	sift_emit_object(&raw, NULL, &em, &rec, 1);
	sift_f2_scope_pack(&raw, &packed);
	SIFT_CHECK(packed.len >= (int) sizeof(hdr));
	memcpy(&hdr, packed.data, sizeof(hdr));
	SIFT_CHECKF(hdr.hot_hdr_raw_len < 4096,
				"H7 (%s): SEC_SCOPE_DICT is still inside hot_hdr (hot_hdr_raw_len=%u, expected < 4096)",
				label, hdr.hot_hdr_raw_len);
	mock_sec = (SiftSecDirEntry) {.tag = SEC_SCOPE_HDR, .len = (uint64) packed.len};
	mock_sec_data = packed.data;
	SIFT_CHECKF(sift_scope_ctree_open(&dummy_rel, &dummy_part, &m, 0),
				"H7 (%s): sift_scope_ctree_open failed", label);
	for (uint32 idx = 0; idx < nentries; idx += Max(nentries / 17, 1))
	{
		char		want[64];
		int			wlen = snprintf(want, sizeof(want), "dict_entry_payload_%06u_padding_for_subchunk_test", idx);
		char	   *owned = NULL;
		uint32		got_len = 0;
		const char *got = sift_scope_dict_get(&m, idx, &got_len, &owned);

		SIFT_CHECKF(got != NULL && got_len == (uint32) wlen && memcmp(got, want, wlen) == 0,
					"H7 (%s): dict entry %u mismatch", label, idx);
		if (owned != NULL)
			pfree(owned);
	}
	sift_scope_meta_close(&m);
	pfree(raw.data);
	pfree(packed.data);
}

static void
check_dict_outside_hot_hdr(void)
{
	/* Small dict (<= 1 MiB, full-unpack path) */
	check_dict_roundtrip(2000, "small-dict");
	/* Large dict (> 1 MiB, lazy 64 KiB sub-chunk cache path) */
	check_dict_roundtrip(26000, "subchunk-dict");
}

/* A one-byte chunk inside the last record of a UINT32_MAX-record span clips to first = UINT32_MAX, end = first - 1 */
static void
check_last_record_clip(void)
{
	const ScopePlaneSpan span = {.off = 0, .nrec = UINT32_MAX, .width = 3};
	char		from = 'x',
				to = 'y';

	SIFT_CHECK(!sift_scope_chunk_planes(&to, &from, (uint64) UINT32_MAX * 3 - 2, 1, &span, 1, true));
	SIFT_CHECK(to == 'y');
}

static void
check_chunk_planes_and_pack(void)
{
	SiftEmit	em = {0};
	SiftKeyRec	rec = {0};
	StringInfoData raw,
				packed;
	ScopeChunkTreeHdr hdr;
	char		src[256],
				tmp[256],
				dst[256];
	ScopePlaneSpan span = {.off = 16, .nrec = 12, .width = 16};

	SIFT_CHECK(SCOPE_PACK_LEVEL == 19);
	for (uint32 i = 0; i < sizeof(src); i++)
		src[i] = (char) (i * 17 + 3);
	SIFT_CHECK(sift_scope_chunk_planes(tmp, src, 0, sizeof(src), &span, 1, true));
	SIFT_CHECK(sift_scope_chunk_planes(dst, tmp, 0, sizeof(src), &span, 1, false));
	SIFT_CHECK(memcmp(src, dst, sizeof(src)) == 0);
	check_last_record_clip();

	initStringInfo(&raw);
	em.hdr.nkeys = 1;
	em.hdr.time_leaf = -1;
	sift_emit_object(&raw, NULL, &em, &rec, 1);
	sift_f2_scope_pack(&raw, &packed);
	SIFT_CHECK(packed.len >= (int) sizeof(hdr));
	memcpy(&hdr, packed.data, sizeof(hdr));
	SIFT_CHECK(hdr.magic == SIFT_SCOPE_CTREE_MAGIC && hdr.version == SIFT_SCOPE_CTREE_VER && hdr.nchunks == 1);
	pfree(raw.data);
	pfree(packed.data);
}

/* A plane span with no width (a division by zero when a chunk is transposed) or with records past the object is refused, in a header and alone */
static void
check_spans_refused(char *data, const ScopeChunkTreeHdr *hdr)
{
	const uint32 nspans = (uint32) ((hdr->chunks_off - sizeof(*hdr)) / sizeof(ScopePlaneSpan));
	ScopePlaneSpan keep;
	RelationData rel = {0};
	SiftPart	part = {0};

	SIFT_CHECKF(nspans > 0, "the packed summary has no plane span to damage");
	if (nspans == 0)
		return;
	memcpy(&keep, data + sizeof(*hdr), sizeof(keep));
	SIFT_CHECK(sift_scope_spans_valid(&keep, 1, hdr->raw_total_len));
	{
		const ScopePlaneSpan bad[] = {{keep.off, keep.nrec, 0}, {keep.off, (uint32) (hdr->raw_total_len / keep.width + 1), keep.width}, {UINT32_MAX, UINT32_MAX, UINT32_MAX}};

		for (int i = 0; i < lengthof(bad); i++)
		{
			SiftScopeMeta m = {0};

			SIFT_CHECKF(!sift_scope_spans_valid(&bad[i], 1, hdr->raw_total_len), "span %d is valid", i);
			memcpy(data + sizeof(*hdr), &bad[i], sizeof(bad[i]));
			SIFT_CHECKF(!sift_scope_ctree_open(&rel, &part, &m, 0), "a summary whose header span %d is damaged is opened", i);
		}
	}
	memcpy(data + sizeof(*hdr), &keep, sizeof(keep));
}

static void
check_compact_and_l1_delta(void)
{
	const uint32 nkeys = 64,
				nmem_per_key = 32;
	SiftEmit	em = {0};
	SiftKeyRec *recs = palloc0(nkeys * sizeof(*recs));
	SiftKeyNodeRec *nrecs = palloc0(nkeys * sizeof(*nrecs));
	StringInfoData raw,
				packed;
	ScopeChunkTreeHdr hdr;
	ScopeKeyRangeChunk ch;
	RelationData dummy_rel = {0};
	SiftPart	dummy_part = {0};
	SiftScopeMeta m = {0},
				ref = {0};
	const uint64 inline_cap = SIFT_PAGE_PAYLOAD - sizeof(SiftPartHeaderData) - sizeof(SiftSecDirEntry);

	for (uint32 k = 0; k < nkeys; k++)
	{
		StringInfoData blk;
		int64		members[32];
		SiftScopeCubeAcc all;
		SiftScopeMonthTable months;
		SiftScopeL1Node *d = &nrecs[k].node;

		sift_scube_init(&all, (SiftScopeShape) {.nmeas = 1, .minmax = true});
		sift_smonth_init(&months);
		all.row_count = 256;
		for (uint32 j = 0; j < nmem_per_key; j++)
			members[j] = (int64) (k + 1 + j * nkeys);
		initStringInfo(&blk);
		d->flags = SIFT_L1_ALL_PURE;
		d->nrefs = 0;
		d->row_count = 256;
		d->member_lo = members[0];
		d->member_hi = members[nmem_per_key - 1];
		d->member_count = nmem_per_key;
		d->ref_off = 0;
		d->ref_len = 0;
		d->bloom_off = (uint32) blk.len;
		appendBinaryStringInfo(&blk, (const char *) members, (int) (nmem_per_key * sizeof(int64)));
		d->bloom_len = nmem_per_key * (uint32) sizeof(int64);
		d->all_cube_off = (uint32) blk.len;
		sift_scube_write(&blk, &all);
		d->all_cube_len = (uint32) blk.len - d->all_cube_off;
		nrecs[k].block = blk.data;
		nrecs[k].block_len = (uint32) blk.len;
		recs[k].root.scope_key = (int64) (k + 1);
		recs[k].root.row_count = 256;
		recs[k].nodes = &nrecs[k];
		recs[k].nnodes = 1;
		{
			StringInfoData l2b;

			initStringInfo(&l2b);
			sift_l2_block(&l2b, &recs[k].root, &all, &months);
			recs[k].l2block = l2b.data;
			recs[k].l2block_len = (uint32) l2b.len;
		}
		sift_scube_free(&all);
		sift_smonth_free(&months);
	}
	initStringInfo(&raw);
	em.hdr.nkeys = nkeys;
	em.hdr.time_leaf = -1;
	sift_emit_object(&raw, NULL, &em, recs, nkeys);
	SIFT_CHECK(sift_scope_meta_open(&ref, raw.data, (uint64) raw.len));

	sift_f2_scope_pack(&raw, &packed);
	SIFT_CHECKF((uint64) packed.len <= inline_cap,
				"compact scope with 64x32 exact int64 members must fit 1 inline header page: got %d > %llu",
				packed.len, (unsigned long long) inline_cap);
	memcpy(&hdr, packed.data, sizeof(hdr));
	SIFT_CHECK(hdr.magic == SIFT_SCOPE_CTREE_MAGIC && hdr.version == SIFT_SCOPE_CTREE_VER && hdr.nchunks == 1);
	memcpy(&ch, packed.data + hdr.chunks_off, sizeof(ch));
	SIFT_CHECK(ch.cold_raw_len > 0 && ch.cold_len == 0 && ch.hot_len > 0);

	mock_sec = (SiftSecDirEntry) {.tag = SEC_SCOPE_HDR, .len = (uint64) packed.len};
	mock_sec_data = packed.data;
	check_spans_refused(packed.data, &hdr);
	SIFT_CHECK(sift_scope_ctree_open(&dummy_rel, &dummy_part, &m, 0));
	for (uint32 k = 0; k < nkeys; k++)
	{
		SiftScopeL2Root rbuf;
		SiftScopeL1Node nbuf;
		const SiftScopeL2Root *r = sift_scope_l2_find(&m, (int64) (k + 1), &rbuf);
		const SiftScopeL1Node *nd;

		SIFT_CHECK(r != NULL && r->l1_count == 1);
		nd = sift_scope_node_at(&m, r->l1_first, &nbuf);
		SIFT_CHECK(nd->bloom_len == nmem_per_key * sizeof(int64) && !(nd->flags & SIFT_L1_HAS_BLOOM));
		SIFT_CHECK(sift_scope_node_has_member(&m, nd, (int64) (k + 1)));
		SIFT_CHECK(sift_scope_node_has_member(&m, nd, (int64) (k + 1 + 17 * nkeys)));
		SIFT_CHECK(!sift_scope_node_has_member(&m, nd, (int64) (k + 2)));
	}
	sift_scope_meta_close(&m);
	sift_scope_meta_close(&ref);
	for (uint32 k = 0; k < nkeys; k++)
	{
		pfree((void *) nrecs[k].block);
		pfree((void *) recs[k].l2block);
	}
	pfree(nrecs);
	pfree(recs);
	pfree(raw.data);
	pfree(packed.data);
}

static double
now_ms(void)
{
	struct timespec ts;

	clock_gettime(CLOCK_MONOTONIC, &ts);
	return (double) ts.tv_sec * 1000.0 + (double) ts.tv_nsec / 1e6;
}

static void
pack_with_old(const StringInfoData *raw, ScopeChunkReader *old_ctree, const bool *chunk_dirty, StringInfo out)
{
	SiftScopeSection sraw = {.p = raw->data, .len = (uint64) raw->len};
	SiftScopeWrite wr = {.append = flat_append, .arg = out, .write_at = flat_write_at};

	initStringInfo(out);
	sift_scope_ctree_pack(&sraw, &wr, old_ctree, chunk_dirty);
}

static void
build_multi_chunk_obj(uint32 nkeys, uint32 nmonths, uint32 ndict,
					  uint32 mut_key_stride, uint32 mut_dict_from, uint32 mut_dict_to,
					  StringInfo raw_out)
{
	const uint32 nmem_per_key = 32;
	SiftEmit	em = {0};
	SiftScopeDict dict;
	MemoryContext dict_cx = NULL;
	SiftKeyRec *recs = palloc0(nkeys * sizeof(*recs));
	SiftKeyNodeRec *nrecs = palloc0(nkeys * sizeof(*nrecs));
	SiftScopeShape shape = {.nmeas = 1, .minmax = true};

	if (ndict > 0)
	{
		dict_cx = AllocSetContextCreateInternal(CurrentMemoryContext, "test_dict", ALLOCSET_DEFAULT_SIZES);
		sift_sdict_init(&dict, dict_cx);
		for (uint32 i = 0; i < ndict; i++)
		{
			char		buf[80];
			bool		mut = (i >= mut_dict_from && i < mut_dict_to);
			int			n = snprintf(buf, sizeof(buf), "%s_dict_entry_%06u_padding_for_parallel_pack",
									 mut ? "mutated" : "initial", i);

			(void) sift_sdict_intern(&dict, buf, (uint32) n);
		}
		em.dict_src = &dict;
	}
	for (uint32 k = 0; k < nkeys; k++)
	{
		StringInfoData blk,
					l2b;
		int64		members[32];
		SiftScopeCubeAcc all;
		SiftScopeMonthTable months;
		SiftScopeL1Node *d = &nrecs[k].node;
		bool		mut_k = (mut_key_stride > 0 && (k % mut_key_stride) == 0);
		int64		bump = mut_k ? 77777 : 0;

		sift_scube_init(&all, shape);
		sift_smonth_init(&months);
		all.row_count = (uint64) nmonths * 16 + (mut_k ? 7 : 0);
		all.leaf[0].sum = (SiftCI128) ((int64) (k + 1) * 1000 + bump);
		all.leaf[0].nnull = all.row_count;
		all.leaf[0].min = 1;
		all.leaf[0].max = 100 + bump;
		for (uint32 mo = 0; mo < nmonths; mo++)
		{
			SiftScopeCubeAcc mc;
			int32		mid = (2024 - 2000) * 12 + (int32) mo;

			sift_scube_init(&mc, shape);
			mc.row_count = 16;
			mc.leaf[0].sum = (SiftCI128) ((int64) (k + 1) * 10 + (int64) mo * 3 + bump);
			mc.leaf[0].nnull = 16;
			mc.leaf[0].min = 1;
			mc.leaf[0].max = 50 + (int64) mo;
			sift_smonth_merge_cube(&months, shape, mid, &mc, NULL);
			sift_scube_free(&mc);
		}
		for (uint32 j = 0; j < nmem_per_key; j++)
			members[j] = (int64) (k + 1 + j * nkeys);
		initStringInfo(&blk);
		d->flags = SIFT_L1_ALL_PURE;
		d->nrefs = 0;
		d->row_count = all.row_count;
		d->member_lo = members[0];
		d->member_hi = members[nmem_per_key - 1];
		d->member_count = nmem_per_key;
		d->bloom_off = (uint32) blk.len;
		appendBinaryStringInfo(&blk, (const char *) members, (int) (nmem_per_key * sizeof(int64)));
		d->bloom_len = nmem_per_key * (uint32) sizeof(int64);
		d->all_cube_off = (uint32) blk.len;
		sift_scube_write(&blk, &all);
		d->all_cube_len = (uint32) blk.len - d->all_cube_off;
		nrecs[k].block = blk.data;
		nrecs[k].block_len = (uint32) blk.len;

		recs[k].root.scope_key = (int64) (k + 1);
		recs[k].root.row_count = all.row_count;
		recs[k].nodes = &nrecs[k];
		recs[k].nnodes = 1;
		initStringInfo(&l2b);
		sift_l2_block(&l2b, &recs[k].root, &all, &months);
		recs[k].l2block = l2b.data;
		recs[k].l2block_len = (uint32) l2b.len;
		sift_scube_free(&all);
		sift_smonth_free(&months);
	}
	initStringInfo(raw_out);
	em.hdr.nkeys = nkeys;
	em.hdr.time_leaf = -1;
	em.hdr.flags = 0;
	sift_emit_object(raw_out, NULL, &em, recs, nkeys);
	for (uint32 k = 0; k < nkeys; k++)
	{
		pfree((void *) nrecs[k].block);
		pfree((void *) recs[k].l2block);
	}
	pfree(nrecs);
	pfree(recs);
	if (dict_cx != NULL)
		MemoryContextDelete(dict_cx);
}

static void
check_par_small_chunks_byte_parity(void)
{
	StringInfoData raw,
				p_ser,
				p_par4,
				p_tight;
	ScopeChunkTreeHdr hdr;
	ScopeKeyRangeChunk *chs;
	RelationData dummy_rel = {0};
	SiftPart	dummy_part = {0};
	SiftScopeMeta m = {0},
				ref = {0};
	uint32		small_hot = 0,
				small_cold = 0;
	double		t0,
				ser_ms,
				par_ms;

	/* 256 keys x 24 months: > 1 MiB body -> 128 chunks, every hot and cold chunk <= 64 KiB */
	build_multi_chunk_obj(256, 24, 0, 0, 0, 0, &raw);
	SIFT_CHECK(sift_scope_meta_open(&ref, raw.data, (uint64) raw.len));

	/* 1. Serial baseline (1 thread) */
	g_par_pool_enabled = false;
	max_parallel_maintenance_workers = 0;
	g_mock_maint_budget = (Size) (64 << 20);
	atomic_store(&g_par_pool_dispatches, 0);
	t0 = now_ms();
	pack_with_old(&raw, NULL, NULL, &p_ser);
	ser_ms = now_ms() - t0;
	SIFT_CHECK(atomic_load(&g_par_pool_dispatches) == 0);

	memcpy(&hdr, p_ser.data, sizeof(hdr));
	SIFT_CHECKF(hdr.nchunks >= 32, "expected multi-chunk layout, got nchunks=%u", hdr.nchunks);
	chs = palloc(hdr.nchunks * sizeof(*chs));
	memcpy(chs, p_ser.data + hdr.chunks_off, hdr.nchunks * sizeof(*chs));
	for (uint16 c = 0; c < hdr.nchunks; c++)
	{
		if (chs[c].hot_raw_len > 0 && chs[c].hot_raw_len <= SIFT_SCOPE_CHUNK_BYTES)
			small_hot++;
		if (chs[c].cold_raw_len > 0 && chs[c].cold_raw_len <= SIFT_SCOPE_CHUNK_BYTES)
			small_cold++;
	}
	SIFT_CHECKF(small_hot >= 32 && small_cold >= 32,
				"expected >= 32 small hot and cold chunks, got hot=%u cold=%u", small_hot, small_cold);
	pfree(chs);

	/* 2. Parallel 4 threads (single window) */
	g_par_pool_enabled = true;
	max_parallel_maintenance_workers = 3;
	g_mock_maint_budget = (Size) (64 << 20);
	atomic_store(&g_par_pool_dispatches, 0);
	t0 = now_ms();
	pack_with_old(&raw, NULL, NULL, &p_par4);
	par_ms = now_ms() - t0;
	SIFT_CHECKF(atomic_load(&g_par_pool_dispatches) >= 2,
				"expected >= 2 parallel dispatches (hot + cold), got %llu",
				(unsigned long long) atomic_load(&g_par_pool_dispatches));
	SIFT_CHECKF(p_ser.len == p_par4.len && memcmp(p_ser.data, p_par4.data, (size_t) p_ser.len) == 0,
				"small-chunk parallel pack mismatch: ser=%d par4=%d", p_ser.len, p_par4.len);
	SIFT_CHECK(sift_test_trap_count() == 0);

	/* 3. Parallel 4 threads with tight 1 MiB budget (forces multiple windows per stream) */
	g_mock_maint_budget = (Size) (1 << 20);
	atomic_store(&g_par_pool_dispatches, 0);
	pack_with_old(&raw, NULL, NULL, &p_tight);
	SIFT_CHECKF(atomic_load(&g_par_pool_dispatches) >= 4,
				"expected multi-window parallel dispatches under 1 MiB budget, got %llu",
				(unsigned long long) atomic_load(&g_par_pool_dispatches));
	SIFT_CHECKF(p_ser.len == p_tight.len && memcmp(p_ser.data, p_tight.data, (size_t) p_ser.len) == 0,
				"small-chunk tight-window parallel pack mismatch: ser=%d tight=%d", p_ser.len, p_tight.len);

	/* 4. Open parallel-packed tree and verify decoded parity */
	mock_sec = (SiftSecDirEntry) {.tag = SEC_SCOPE_HDR, .len = (uint64) p_par4.len};
	mock_sec_data = p_par4.data;
	SIFT_CHECK(sift_scope_ctree_open(&dummy_rel, &dummy_part, &m, 0));
	for (uint32 k = 0; k < 256; k += 13)
	{
		SiftScopeL2Root rp,
					rf;
		SiftScopeCubeAcc cp,
					cf;
		SiftScopeL1Node nb;
		const SiftScopeL2Root *r1 = sift_scope_l2_find(&m, (int64) (k + 1), &rp);
		const SiftScopeL2Root *r2 = sift_scope_l2_find(&ref, (int64) (k + 1), &rf);
		const SiftScopeL1Node *nd;

		SIFT_CHECK(r1 != NULL && r2 != NULL && r1->row_count == r2->row_count);
		SIFT_CHECK(sift_scope_key_cube(&m, r1, SIFT_SCOPE_NO_MONTH, &cp));
		SIFT_CHECK(sift_scope_key_cube(&ref, r2, SIFT_SCOPE_NO_MONTH, &cf));
		SIFT_CHECK(cp.row_count == cf.row_count && cp.leaf[0].sum == cf.leaf[0].sum);
		sift_scube_free(&cp);
		sift_scube_free(&cf);
		nd = sift_scope_node_at(&m, r1->l1_first, &nb);
		SIFT_CHECK(sift_scope_node_has_member(&m, nd, (int64) (k + 1)));
		SIFT_CHECK(sift_scope_node_has_member(&m, nd, (int64) (k + 1 + 31 * 256)));
	}
	fprintf(stderr, "par_small_chunks: raw=%d packed=%d nchunks=%u small_hot=%u small_cold=%u serial=%.2fms par4=%.2fms (%.2fx)\n",
			raw.len, p_par4.len, hdr.nchunks, small_hot, small_cold, ser_ms, par_ms,
			par_ms > 0.0 ? ser_ms / par_ms : 0.0);

	sift_scope_meta_close(&m);
	sift_scope_meta_close(&ref);
	pfree(p_tight.data);
	pfree(p_par4.data);
	pfree(p_ser.data);
	pfree(raw.data);
	g_par_pool_enabled = false;
	max_parallel_maintenance_workers = 0;
	g_mock_maint_budget = (Size) (64 << 20);
}

static void
check_par_reuse_subs_byte_parity(void)
{
	const uint32 nkeys = 256,
				nmonths = 24,
				ndict = 26000;
	StringInfoData raw1,
				raw2,
				p1,
				p2_ser,
				p2_par4,
				p2_tight;
	RelationData dummy_rel = {0};
	SiftPart	dummy_part = {0};
	SiftScopeMeta m1 = {0},
				m2 = {0},
				ref2 = {0};
	ScopeChunkReader *old_ctree;
	bool	   *chunk_dirty;
	double		t0,
				ser_ms,
				par_ms;

	/* v1: 256 keys + 26,000-entry dict (> 1.4 MiB -> > 22 64 KiB sub-chunks) */
	build_multi_chunk_obj(nkeys, nmonths, ndict, 0, 0, 0, &raw1);
	g_par_pool_enabled = false;
	max_parallel_maintenance_workers = 0;
	g_mock_maint_budget = (Size) (64 << 20);
	pack_with_old(&raw1, NULL, NULL, &p1);

	mock_sec = (SiftSecDirEntry) {.tag = SEC_SCOPE_HDR, .len = (uint64) p1.len};
	mock_sec_data = p1.data;
	SIFT_CHECK(sift_scope_ctree_open(&dummy_rel, &dummy_part, &m1, 0));
	old_ctree = (ScopeChunkReader *) m1.chunk_reader;
	SIFT_CHECK(old_ctree != NULL && old_ctree->hdr.nchunks >= 32);

	/* v2: mutate scattered keys (every 17th) and middle dict sub-chunks [8000..18000) */
	build_multi_chunk_obj(nkeys, nmonths, ndict, 17, 8000, 18000, &raw2);
	SIFT_CHECK(sift_scope_meta_open(&ref2, raw2.data, (uint64) raw2.len));

	chunk_dirty = palloc0(sizeof(bool) * old_ctree->hdr.nchunks);
	for (uint16 c = 0; c < old_ctree->hdr.nchunks; c++)
		for (uint32 k = 0; k < nkeys; k += 17)
			if (old_ctree->chunks[c].key_count > 0 &&
				(int64) (k + 1) >= old_ctree->chunks[c].key_lo &&
				(int64) (k + 1) <= old_ctree->chunks[c].key_hi)
				chunk_dirty[c] = true;

	/* 1. Serial incremental pack (small chunks + pack_or_reuse_subs) */
	g_par_pool_enabled = false;
	max_parallel_maintenance_workers = 0;
	atomic_store(&g_par_pool_dispatches, 0);
	t0 = now_ms();
	pack_with_old(&raw2, old_ctree, chunk_dirty, &p2_ser);
	ser_ms = now_ms() - t0;
	SIFT_CHECK(atomic_load(&g_par_pool_dispatches) == 0);

	/* 2. Parallel 4 threads incremental pack */
	g_par_pool_enabled = true;
	max_parallel_maintenance_workers = 3;
	g_mock_maint_budget = (Size) (64 << 20);
	atomic_store(&g_par_pool_dispatches, 0);
	t0 = now_ms();
	pack_with_old(&raw2, old_ctree, chunk_dirty, &p2_par4);
	par_ms = now_ms() - t0;
	SIFT_CHECKF(atomic_load(&g_par_pool_dispatches) >= 3,
				"expected >= 3 parallel dispatches (hot + cold + dict reuse), got %llu",
				(unsigned long long) atomic_load(&g_par_pool_dispatches));
	SIFT_CHECKF(p2_ser.len == p2_par4.len && memcmp(p2_ser.data, p2_par4.data, (size_t) p2_ser.len) == 0,
				"incremental reuse parallel pack mismatch: ser=%d par4=%d", p2_ser.len, p2_par4.len);
	SIFT_CHECK(sift_test_trap_count() == 0);

	/* 3. Parallel 4 threads under tight 1 MiB budget (multi-window pack_or_reuse_subs) */
	g_mock_maint_budget = (Size) (1 << 20);
	atomic_store(&g_par_pool_dispatches, 0);
	pack_with_old(&raw2, old_ctree, chunk_dirty, &p2_tight);
	SIFT_CHECKF(atomic_load(&g_par_pool_dispatches) >= 6,
				"expected >= 6 multi-window dispatches under 1 MiB budget, got %llu",
				(unsigned long long) atomic_load(&g_par_pool_dispatches));
	SIFT_CHECKF(p2_ser.len == p2_tight.len && memcmp(p2_ser.data, p2_tight.data, (size_t) p2_ser.len) == 0,
				"incremental reuse tight-window parallel pack mismatch: ser=%d tight=%d", p2_ser.len, p2_tight.len);

	/* 4. Open parallel-packed v2 and verify keys + reused & mutated dict entries */
	sift_scope_meta_close(&m1);
	mock_sec = (SiftSecDirEntry) {.tag = SEC_SCOPE_HDR, .len = (uint64) p2_par4.len};
	mock_sec_data = p2_par4.data;
	SIFT_CHECK(sift_scope_ctree_open(&dummy_rel, &dummy_part, &m2, 0));
	for (uint32 idx = 0; idx < ndict; idx += 733)
	{
		char	   *o1 = NULL,
				   *o2 = NULL;
		uint32		l1 = 0,
					l2 = 0;
		const char *s1 = sift_scope_dict_get(&m2, idx, &l1, &o1);
		const char *s2 = sift_scope_dict_get(&ref2, idx, &l2, &o2);

		SIFT_CHECKF(s1 != NULL && s2 != NULL && l1 == l2 && memcmp(s1, s2, l1) == 0,
					"reuse dict entry %u mismatch", idx);
		if (o1 != NULL)
			pfree(o1);
		if (o2 != NULL)
			pfree(o2);
	}
	for (uint32 k = 0; k < nkeys; k += 17)
	{
		SiftScopeL2Root rp,
					rf;
		SiftScopeCubeAcc cp,
					cf;
		const SiftScopeL2Root *r1 = sift_scope_l2_find(&m2, (int64) (k + 1), &rp);
		const SiftScopeL2Root *r2 = sift_scope_l2_find(&ref2, (int64) (k + 1), &rf);

		SIFT_CHECK(r1 != NULL && r2 != NULL && r1->row_count == r2->row_count);
		SIFT_CHECK(sift_scope_key_cube(&m2, r1, SIFT_SCOPE_NO_MONTH, &cp));
		SIFT_CHECK(sift_scope_key_cube(&ref2, r2, SIFT_SCOPE_NO_MONTH, &cf));
		SIFT_CHECK(cp.row_count == cf.row_count && cp.leaf[0].sum == cf.leaf[0].sum);
		sift_scube_free(&cp);
		sift_scube_free(&cf);
	}
	fprintf(stderr, "par_reuse_subs: raw=%d packed=%d serial=%.2fms par4=%.2fms (%.2fx)\n",
			raw2.len, p2_par4.len, ser_ms, par_ms, par_ms > 0.0 ? ser_ms / par_ms : 0.0);

	sift_scope_meta_close(&m2);
	sift_scope_meta_close(&ref2);
	pfree(chunk_dirty);
	pfree(p2_tight.data);
	pfree(p2_par4.data);
	pfree(p2_ser.data);
	pfree(p1.data);
	pfree(raw2.data);
	pfree(raw1.data);
	g_par_pool_enabled = false;
	max_parallel_maintenance_workers = 0;
	g_mock_maint_budget = (Size) (64 << 20);
}

static void
check_par_small_l1_delta_parity(void)
{
	StringInfoData raw,
				out_ser,
				out_par;
	SiftScopeSection sraw;
	SiftScopeWrite wr_ser,
				wr_par;
	ScopePlaneSpan spans[SIFT_SCOPE_SECTIONS_CAP];
	ScopeStreamChunkPlan p_ser[4],
				p_par[4];
	ScopeKeyRangeChunk ch_ser[4] = {0},
				ch_par[4] = {0};
	SiftScopeTrailer tr;
	SiftScopeSecEntry dir[SIFT_SCOPE_SECTIONS_CAP];
	uint64		cold_end = 0;
	int			nspans;
	ScopeSubChunk sub0;

	/* Small 64-key exact-member object whose entire cold stream (SEC_SCOPE_L1) fits in <= 64 KiB -> l1_delta=true */
	build_multi_chunk_obj(64, 1, 0, 0, 0, 0, &raw);
	sraw = (SiftScopeSection) {.p = raw.data, .len = (uint64) raw.len};
	nspans = sift_scope_plane_spans(&sraw, spans);
	SIFT_CHECK(nspans > 0);
	memcpy(&tr, raw.data + raw.len - sizeof(tr), sizeof(tr));
	memcpy(dir, raw.data + tr.dir_off, tr.nsec * sizeof(*dir));
	for (uint32 i = 0; i < tr.nsec; i++)
		if (dir[i].tag == SEC_SCOPE_L2)
		{
			cold_end = dir[i].off;
			break;
		}
	SIFT_CHECK(cold_end > 0 && cold_end <= SIFT_SCOPE_CHUNK_BYTES);

	/* 4 small chunks: chunk 0 covers full cold_end (triggers l1_delta + planes), chunks 1..3 are small slices */
	p_ser[0] = (ScopeStreamChunkPlan) {.off = 0, .rlen = (uint32) cold_end};
	p_ser[1] = (ScopeStreamChunkPlan) {.off = cold_end, .rlen = (uint32) Min((uint64) 4096, (uint64) raw.len - cold_end)};
	p_ser[2] = (ScopeStreamChunkPlan) {.off = 0, .rlen = (uint32) cold_end};
	p_ser[3] = (ScopeStreamChunkPlan) {.off = cold_end, .rlen = (uint32) Min((uint64) 2048, (uint64) raw.len - cold_end)};
	memcpy(p_par, p_ser, sizeof(p_ser));

	initStringInfo(&out_ser);
	wr_ser = (SiftScopeWrite) {.append = flat_append, .arg = &out_ser, .write_at = flat_write_at};
	g_par_pool_enabled = false;
	max_parallel_maintenance_workers = 0;
	sift_scope_pack_small_run(&sraw, &wr_ser, p_ser, 4, cold_end, spans, (uint32) nspans,
							  SIFT_SCOPE_PACK_LEVEL, true, NULL, ch_ser);

	initStringInfo(&out_par);
	wr_par = (SiftScopeWrite) {.append = flat_append, .arg = &out_par, .write_at = flat_write_at};
	g_par_pool_enabled = true;
	max_parallel_maintenance_workers = 3;
	atomic_store(&g_par_pool_dispatches, 0);
	sift_scope_pack_small_run(&sraw, &wr_par, p_par, 4, cold_end, spans, (uint32) nspans,
							  SIFT_SCOPE_PACK_LEVEL, true, NULL, ch_par);

	SIFT_CHECK(atomic_load(&g_par_pool_dispatches) == 1);
	SIFT_CHECK(sift_test_trap_count() == 0);
	SIFT_CHECK(out_ser.len == out_par.len && memcmp(out_ser.data, out_par.data, (size_t) out_ser.len) == 0);
	SIFT_CHECK(memcmp(ch_ser, ch_par, sizeof(ch_ser)) == 0);
	memcpy(&sub0, out_par.data + ch_par[0].hot_off + sizeof(uint32), sizeof(sub0));
	SIFT_CHECKF((sub0.len & SIFT_SCOPE_SUB_L1_DELTA) != 0 && (sub0.len & SIFT_SCOPE_SUB_PLANES) != 0,
				"expected both L1_DELTA and PLANES flags on chunk 0, got flags=0x%x",
				sub0.len & SIFT_SCOPE_SUB_FLAGS);

	pfree(out_par.data);
	pfree(out_ser.data);
	pfree(raw.data);
	g_par_pool_enabled = false;
	max_parallel_maintenance_workers = 0;
}

static void
check_hdr_bit_flips_refused(void)
{
	SiftEmit	em = {0};
	SiftKeyRec	rec = {0};
	StringInfoData raw,
				packed;
	RelationData dummy_rel = {0};
	SiftPart	dummy_part = {0};
	const size_t fields[] = {offsetof(ScopeChunkTreeHdr, raw_total_len), offsetof(ScopeChunkTreeHdr, hot_hdr_raw_len)};
	const size_t widths[] = {sizeof(uint64), sizeof(uint32)};

	initStringInfo(&raw);
	em.hdr.nkeys = 1;
	em.hdr.time_leaf = -1;
	sift_emit_object(&raw, NULL, &em, &rec, 1);
	sift_f2_scope_pack(&raw, &packed);
	mock_sec = (SiftSecDirEntry) {.tag = SEC_SCOPE_HDR, .len = (uint64) packed.len};
	mock_sec_data = packed.data;
	for (int f = 0; f < 2; f++)
		for (size_t bit = 0; bit < widths[f] * 8; bit++)
		{
			SiftScopeMeta m = {0};

			packed.data[fields[f] + bit / 8] ^= (char) (1 << (bit % 8));
			SIFT_CHECKF(!sift_scope_ctree_open(&dummy_rel, &dummy_part, &m, 0), "header field %d bit %zu flipped is opened", f, bit);
			packed.data[fields[f] + bit / 8] ^= (char) (1 << (bit % 8));
		}
	pfree(raw.data);
	pfree(packed.data);
}

int
main(void)
{
	check_chunk_planes_and_pack();
	check_hdr_bit_flips_refused();
	check_buffile_past_1gb();
	check_dict_outside_hot_hdr();
	check_compact_and_l1_delta();
	check_par_small_chunks_byte_parity();
	check_par_reuse_subs_byte_parity();
	check_par_small_l1_delta_parity();
	sift_colz_thread_fini();
	return sift_check_summary();
}
