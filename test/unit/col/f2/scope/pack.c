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
#include "port/pg_crc32c.h"
#include "test/common/check.h"
#include "test/common/pgshim.h"

volatile sig_atomic_t QueryCancelPending = false;
volatile sig_atomic_t ProcDiePending = false;
int			temp_file_limit = -1;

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

ScopeHotEntry *
sift_scope_hot_acquire(const RelFileLocator *locator, int ord, uint64 meta_gen, uint16 nchunks, uint32 hot_hdr_crc)
{
	return NULL;
}

void
sift_scope_hot_unpin(void *entry)
{
}

void
sift_scope_hot_set_relhash(ScopeHotEntry *e, uint32 relhash)
{
}

const char *
sift_scope_hot_get_hdr(ScopeHotEntry *e, uint32 *len)
{
	return NULL;
}

void
sift_scope_hot_put_hdr(ScopeHotEntry *e, const char *bytes, uint32 len)
{
}

const char *
sift_scope_hot_get_chunk(ScopeHotEntry *e, uint16 c, uint32 *len)
{
	return NULL;
}

void
sift_scope_hot_put_chunk(ScopeHotEntry *e, uint16 c, const char *bytes, uint32 len)
{
}

const char *
sift_scope_hot_sub_get(const ScopeHotSubKey *key, uint32 *len)
{
	return NULL;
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

/* The cold stream is packed on the backend's thread alone here: no pool, an eighth of 64 MB of maintenance memory */
int			max_parallel_maintenance_workers = 2;

bool
sift_par_pool_usable(void)
{
	return false;
}

Size
sift_mem_budget_bytes(SiftBudgetClass cls, int nparticipants, int noperators)
{
	return (Size) (64 << 20) / Max(nparticipants * noperators, 1);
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

	buffile_write_at((BufFile *) a->mf, a->off, a->in, a->len);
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

int
main(void)
{
	check_chunk_planes_and_pack();
	check_buffile_past_1gb();
	check_dict_outside_hot_hdr();
	return sift_check_summary();
}
