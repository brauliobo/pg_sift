/*
 * test/unit/col/f2/compact/hybrid_dict.c - the codes of a passed granule remapped to the union dictionary (sift_hybrid_remap_pass_granule):
 *   - a chunk coded by its part's dictionary keeps its exceptions, payloads of 1 GiB and more included, byte for byte ahead of its remapped codes; the record laid
 *     (rec_out) and the directory entry planned without it agree on the offsets, the length and the CRC of the header;
 *   - a chunk or record past 4 GiB fails the statement (sift_granule_chunk_off) instead of wrapping the 32-bit offsets of the granule.
 */
#include "postgres.h"

#include <sys/mman.h>

#undef printf
#undef fprintf
#undef snprintf
#undef qsort


#include "test/common/check.h"
#include "test/common/pgshim.h"

#include "col/f2/compact/hybrid.h"
#include "col/granule/int.h"

int64_t		sift_limit_eff[SIFT_LIM_COUNT];

enum
{
	NROWS = 64
};

static const char *g_rec;


void
sift_part_read_granule_into(Relation rel, const SiftPart *part, uint32 g, const bool *want, const SiftGranuleDesc *d, char *rec)
{
	memcpy(rec, g_rec, d->data_len);
}

typedef struct RemapCase
{
	const char *name;
	uint32		xplen;			/* the payload of row 0, a null row whose value the column cannot hold */
} RemapCase;

static const RemapCase remap_cases[] = {
	{"a small payload", 100},
	{"a payload past 1 GiB", (UINT32_C(1) << 30) + 4096},
};

static void
check_remapped(const RemapCase *k, const char *src, const SiftGranuleDesc *sd, const char *rec, const SiftGranuleDesc *gd, const uint32 *code_map)
{
	SiftGranuleView sv = sift_granule_open(NULL, src, sd->data_len, sd);
	SiftGranuleView v = sift_granule_open(NULL, rec, gd->data_len, gd);
	uint32		hdrlen = offsetof(SiftGranuleHeader, chunks) + 3 * sizeof(SiftChunkRef);
	SiftChunk	sch = {0},
				ch = {0};
	int64		got[NROWS];
	uint64		head;

	SIFT_CHECKF(sift_crc32c(rec, hdrlen) == gd->crc32c, "%s: the CRC of the header", k->name);
	for (int c = 0; c < 2; c++)
		SIFT_CHECKF(memcmp(rec + v.hdr->chunks[c].off, src + sv.hdr->chunks[c].off, sv.hdr->chunks[c].len) == 0 &&
					v.hdr->chunks[c].len == sv.hdr->chunks[c].len, "%s: chunk %d passed as stored", k->name, c);
	SIFT_CHECKF(v.hdr->chunks[2].enc == sv.hdr->chunks[2].enc && v.hdr->chunks[2].nnonnull == NROWS - 1 &&
				v.hdr->chunks[2].flags == (sv.hdr->chunks[2].flags & ~SIFT_CHUNK_COMPRESSED), "%s: the reference of the remapped chunk", k->name);
	sift_chunk_open(&sv, 2, &sch);
	sift_chunk_open(&v, 2, &ch);
	head = (uint64) (sch.body - sch.raw);
	SIFT_CHECKF(head > k->xplen && (uint64) (ch.body - ch.raw) == head && memcmp(ch.raw, sch.raw, head) == 0,
				"%s: %llu bytes ahead of the codes, want %llu as stored", k->name, (unsigned long long) (ch.body - ch.raw), (unsigned long long) head);
	SIFT_CHECKF(ch.exc != NULL && ch.exc->payload_bytes >= k->xplen, "%s: the payload is kept", k->name);
	sift_cc_blob_ints(ch.body, ch.body_len, ch.nnonnull, 0, ch.nnonnull, got);
	for (int r = 0; r < ch.nnonnull; r++)
		SIFT_CHECKF(got[r] == code_map[(r + 1) & 1], "%s: row %d code %lld, want %u", k->name, r + 1, (long long) got[r], code_map[(r + 1) & 1]);
	sift_chunk_close(&sch);
	sift_chunk_close(&ch);
}

/* A granule of a key and a string column (mapped outside the 3 GiB the harness pallocs, which the remap's read and record take) coded by its part's dictionary of two strings, remapped to {1, 3} of a union of four */
static void
run_remap(const RemapCase *k)
{
	SiftCellKind kinds[2] = {SIFT_CELL_INT, SIFT_CELL_STR};
	SiftPartSpec spec = {.ncols = 2,.kinds = kinds,.compress_alg = -1};
	const char *old_strs[2] = {"cat_b", "cat_d"};
	SiftDictEnc old_enc = {.n = 2,.p = old_strs,.len = (uint32[]) {5, 5}};
	const SiftDictEnc *enc_arr[2] = {NULL, &old_enc};
	uint32		code_map[2] = {1, 3};
	uint32	   *code_maps[2] = {NULL, code_map};
	uint32		map_n[2] = {0, 2};
	bool		map_id[2] = {true, false};
	SiftPart	part = {0};
	SiftHybridIn hin = {.part = &part};
	SiftHybridCtx hx = {.spec = &spec,.in = &hin,.ngens = 1};
	char	   *pay = mmap(NULL, k->xplen, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS | MAP_NORESERVE, -1, 0);
	uint64		tids[NROWS];
	int64		kvals[NROWS];
	uint32		dcodes[NROWS];
	bool		isnull[NROWS] = {true};
	uint8		tag[NROWS] = {SIFT_COLTAG_OBJECT};
	const char *xpay[NROWS] = {pay};
	uint32		xplen[NROWS] = {k->xplen};
	SiftColIn	cols[2] = {{.kind = SIFT_CELL_INT,.i = kvals},
	{.kind = SIFT_CELL_STR,.dcode = dcodes,.pdict = &old_enc,.isnull = isnull,.tag = tag,.xpay = xpay,.xplen = xplen}};
	SiftGranuleIn gi = {.nrows = NROWS,.ncols = 2,.tid = tids,.cols = cols,.tier = SIFT_TIER_COLD_L2,.compress_alg = -1,.dicts = enc_arr};
	SiftPartBuf buf = {0};
	char	   *src;
	SiftGranuleDesc sd,
				gd = {0},
				pd = {0};
	SiftCompactResult res = {0};
	char	   *rec = NULL;
	uint32		tid_end = 0;

	SIFT_CHECK(pay != MAP_FAILED);
	pay[0] = 'A';
	pay[k->xplen - 1] = 'z';
	for (int r = 0; r < NROWS; r++)
	{
		tids[r] = r + 1;
		kvals[r] = r;
		dcodes[r] = r & 1;
	}
	sd = sift_granule_encode_buf(&buf, &gi);
	munmap(pay, k->xplen);
	src = mmap(NULL, buf.len, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS | MAP_NORESERVE, -1, 0);
	SIFT_CHECK(src != MAP_FAILED);
	memcpy(src, buf.data, buf.len);
	sift_part_buf_free(&buf);
	g_rec = src;
	hin.dir = &sd;
	hx.dp = (SiftHybridDictPlan) {.code_map = code_maps,.map_n = map_n,.map_identity = map_id,.nparts = 1,.ncols = 2};
	SIFT_CHECKF((((const SiftGranuleHeader *) src)->chunks[2].enc & (SIFT_ENC_MASK | SIFT_ENC_PART_DICT)) == (SIFT_CENC_DICT_CODE | SIFT_ENC_PART_DICT),
				"%s: the column is coded by its part's dictionary", k->name);

	SIFT_CHECK(sift_hybrid_remap_pass_granule(&hx, 0, 0, &pd, &tid_end, NULL, NULL));
	SIFT_CHECK(sift_hybrid_remap_pass_granule(&hx, 0, 0, &gd, NULL, &rec, &res));
	SIFT_CHECKF(gd.data_len == pd.data_len && gd.crc32c == pd.crc32c && gd.data_len > k->xplen, "%s: laid %u bytes crc %x, planned %u crc %x",
				k->name, gd.data_len, gd.crc32c, pd.data_len, pd.crc32c);
	SIFT_CHECKF(tid_end == sift_granule_tid_end(rec), "%s: the end of the addresses", k->name);
	SIFT_CHECKF(res.dict_cols_remapped == 1 && res.dict_codes_remapped == NROWS - 1, "%s: %llu codes remapped", k->name,
				(unsigned long long) res.dict_codes_remapped);
	check_remapped(k, src, &sd, rec, &gd, code_map);
	pfree(rec);
	munmap(src, sd.data_len);
}

static void
run_chunk_off(void *arg)
{
	const uint64 *a = arg;

	(void) sift_granule_chunk_off(a[0], a[1]);
}

typedef struct OffCase
{
	uint64		off;
	uint64		len;
	bool		fits;
} OffCase;

static const OffCase off_cases[] = {
	{PG_UINT32_MAX - 8, 8, true},
	{PG_UINT32_MAX, 0, true},
	{PG_UINT32_MAX - 8, 9, false},
	{(uint64) PG_UINT32_MAX + 1, 0, false},
	{64, (uint64) PG_UINT32_MAX, false},
	{64, UINT64_MAX - 32, false},
};

int
main(void)
{
	for (int i = 0; i < lengthof(remap_cases); i++)
		if (unit_wants(remap_cases[i].name))
			run_remap(&remap_cases[i]);
	for (int i = 0; i < lengthof(off_cases); i++)
	{
		uint64		a[2] = {off_cases[i].off, off_cases[i].len};
		bool		ok = pgshim_try(run_chunk_off, a);

		SIFT_CHECKF(ok == off_cases[i].fits && (ok || strstr(pgshim_errmsg, "exceeds 4 GiB") != NULL),
					"chunk of %llu bytes at %llu: fits %d, want %d (%s)", (unsigned long long) a[1], (unsigned long long) a[0], ok,
					off_cases[i].fits, pgshim_errmsg);
	}
	return sift_check_summary();
}

/* Explicit unreached in-tree test doubles (not autostubbed) */
const SiftPartDict * sift_part_dict_load(Relation rel, const SiftPart *part, int col, SiftDictKind kind) { pgshim_unreached("sift_part_dict_load"); }
