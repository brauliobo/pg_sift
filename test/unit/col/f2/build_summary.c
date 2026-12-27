/*
 * test/unit/col/f2/p1_summary.c - Phase 1 summary serialization and multi-worker merge
 * unit regressions (col/f2/build/p1_summary.c, col/f2/build/p1_codecs.c):
 *   - dict_freq exact global sums and lexicographical ordering across local + serialized workers
 *   - bounded integer cardinality (int_min, int_max, int_seen[32], int_ndist, int_overflow)
 *   - JSONB key presence (any_key_present, any_key_absent) and variant exception (has_exc) OR-merge
 *   - dict_overflow propagation across workers
 *   - sift_shared_codecs_serialize / deserialize round-trip
 */
#define SIFT_S49_STANDALONE 1

#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "col/f2/build/stage_int.h"
#include "col/f2/rowbuf/rowbuf.h"
#include "test/common/check.h"
#include "test/common/pgshim.h"

volatile sig_atomic_t InterruptPending = false;

MemoryContext
sift_mem_allocset_create(MemoryContext parent, const char *name)
{
	return AllocSetContextCreateInternal(parent, name, 0, 8192, 8192);
}

void
sift_mem_release_os(Size bytes)
{
}

void
sift_mem_delete_release(MemoryContext cx)
{
	MemoryContextDelete(cx);
}

void
sift_mem_trim_if_free(Size min_free_bytes)
{
}

uint32
sift_part_dict_max(uint64 non_null)
{
	return non_null >= 64 ? 8192 : 0;
}

void
sift_cc_policy_tier(SiftCcPolicy *pol, SiftCompressTier tier, int compress_alg)
{
	memset(pol, 0, sizeof(*pol));
}

void
sift_cc_encode_strs(StringInfo out, const uint32 *off, const char *bytes, uint32 n, const SiftCcPolicy *pol, SiftCcScan *scan)
{
	appendBinaryStringInfo(out, (const char *) &n, sizeof(n));
	if (n > 0 && off[n] > 0)
		appendBinaryStringInfo(out, bytes, (int) off[n]);
}

bool
sift_colz_available(int alg)
{
	return false;
}

Size
MemoryContextMemAllocated(MemoryContext context, bool recurse)
{
	return 0;
}

bool
sift_key_row_present(bool isnull, uint8 tag)
{
	return !isnull || tag != 0;
}

static void
fill_rowbuf_worker(SiftRowBuf *rb, int nrows, const int64 *int_lo, const int64 *int_hi,
				   const char **str_vals, const uint8 *kex_null, const uint8 *kex_tag,
				   const char **ovf_vals, const uint8 *exc_tags)
{
	rb->n = nrows;
	for (int r = 0; r < nrows; r++)
	{
		rb->isnull[0][r] = false;
		rb->i[0][r] = int_lo[r];
		rb->isnull[1][r] = false;
		rb->i[1][r] = int_hi[r];
		rb->isnull[2][r] = (str_vals[r] == NULL);
		rb->s[2][r] = str_vals[r] != NULL ? (char *) str_vals[r] : "";
		rb->slen[2][r] = str_vals[r] != NULL ? (uint32) strlen(str_vals[r]) : 0;
		rb->tag[2][r] = exc_tags != NULL ? exc_tags[r] : 0;
		rb->isnull[3][r] = kex_null[r] != 0;
		rb->i[3][r] = kex_null[r] ? 0 : 1;
		rb->tag[3][r] = kex_tag[r];
		rb->isnull[4][r] = (ovf_vals[r] == NULL);
		rb->s[4][r] = ovf_vals[r] != NULL ? (char *) ovf_vals[r] : "";
		rb->slen[4][r] = ovf_vals[r] != NULL ? (uint32) strlen(ovf_vals[r]) : 0;
		rb->tag[4][r] = 0;
	}
}

static SiftRowBuf *
make_rowbuf(int ncols, int cap)
{
	SiftRowBuf *rb = palloc0(sizeof(SiftRowBuf));

	rb->ncols = ncols;
	rb->i = palloc0((Size) ncols * sizeof(int64 *));
	rb->s = palloc0((Size) ncols * sizeof(char **));
	rb->slen = palloc0((Size) ncols * sizeof(uint32 *));
	rb->isnull = palloc0((Size) ncols * sizeof(bool *));
	rb->tag = palloc0((Size) ncols * sizeof(uint8 *));
	for (int c = 0; c < ncols; c++)
	{
		rb->i[c] = palloc0((Size) cap * sizeof(int64));
		rb->s[c] = palloc0((Size) cap * sizeof(char *));
		rb->slen[c] = palloc0((Size) cap * sizeof(uint32));
		rb->isnull[c] = palloc0((Size) cap * sizeof(bool));
		rb->tag[c] = palloc0((Size) cap * sizeof(uint8));
	}
	return rb;
}

static void
test_p1_summary_merge_and_roundtrip(void)
{
	enum
	{
		NCOLS = 5,
		NW0 = 40,
		NW1 = 50,
		NW2 = 200
	};
	SiftCellKind kinds[NCOLS] = {SIFT_CELL_INT, SIFT_CELL_INT, SIFT_CELL_STR, SIFT_CELL_INT, SIFT_CELL_STR};
	bool		key_leaf[NCOLS] = {false, false, false, true, false};
	int16		parent[NCOLS] = {-1, -1, -1, -1, -1};
	SiftF2Rel	rel = {0};
	SiftP1WorkerSummary *w0, *w1, *w2;
	SiftRowBuf *rb;
	int64		ilo[NW2], ihi[NW2];
	const char *svals[NW2], *ovals[NW2];
	uint8		knull[NW2], ktag[NW2], etags[NW2];
	char		ovf_buf[NW2][32];
	void	   *blob1, *blob2, *sc_blob;
	Size		len1 = 0, len2 = 0, sc_len = 0;
	SiftP1WorkerSummary *locals[3];
	const void *blobs[3];
	Size		blens[3];
	SiftBuildSharedCodecs *sc, *sc2;
	static const int64 sparse_vals[5] = {-500, 10, 42, 1000, 99999};

	rel.ncols = NCOLS;
	rel.kinds = kinds;
	rel.parent = parent;
	rel.key_leaf = key_leaf;
	rel.spec.ncols = NCOLS;
	rel.spec.preagg = false;

	/* Small budget gives dict_max = 128 on col 4 so 200 distinct strings overflow w2 cleanly */
	w0 = sift_p1_summary_begin(&rel, 32 * 1024, 1);
	w1 = sift_p1_summary_begin(&rel, 32 * 1024, 2);
	w2 = sift_p1_summary_begin(&rel, 32 * 1024, 3);
	rb = make_rowbuf(NCOLS, NW2);

	/* Worker 0 (local): 40 rows; col0={-500,10,42}, col1=0..19, col2={"beta"x25,"alpha"x15}, col3 all present, col4={"k0"} */
	for (int r = 0; r < NW0; r++)
	{
		ilo[r] = sparse_vals[r % 3];
		ihi[r] = r % 20;
		svals[r] = r < 25 ? "beta" : "alpha";
		knull[r] = 0;
		ktag[r] = 0;
		etags[r] = 0;
		ovals[r] = "k0";
	}
	fill_rowbuf_worker(rb, NW0, ilo, ihi, svals, knull, ktag, ovals, etags);
	sift_p1_summary_observe_rowbuf(w0, rb);

	/* Worker 1 (serialized): 50 rows; col0={42,1000,99999}, col1=15..39 (total 40 distinct -> overflow),
	 * col2={"gamma"x10,"alpha"x40} with 1 exc tag, col3 all absent (key_absent), col4={"k1"} */
	for (int r = 0; r < NW1; r++)
	{
		ilo[r] = sparse_vals[2 + (r % 3)];
		ihi[r] = 15 + (r % 25);
		svals[r] = r < 10 ? "gamma" : "alpha";
		knull[r] = 1;
		ktag[r] = 0;
		etags[r] = r == 7 ? SIFT_COLTAG_OBJECT : 0;
		ovals[r] = "k1";
	}
	fill_rowbuf_worker(rb, NW1, ilo, ihi, svals, knull, ktag, ovals, etags);
	sift_p1_summary_observe_rowbuf(w1, rb);
	blob1 = sift_p1_summary_serialize(w1, &len1);
	SIFT_CHECK(blob1 != NULL && len1 > 0);

	/* Worker 2 (serialized): 200 rows; col4 overflows dict_max (128), col0={10}, col1=0, col2={"delta"x200} */
	for (int r = 0; r < NW2; r++)
	{
		ilo[r] = 10;
		ihi[r] = 0;
		svals[r] = "delta";
		knull[r] = 0;
		ktag[r] = 0;
		etags[r] = 0;
		snprintf(ovf_buf[r], sizeof(ovf_buf[r]), "uniq_%04d", r);
		ovals[r] = ovf_buf[r];
	}
	fill_rowbuf_worker(rb, NW2, ilo, ihi, svals, knull, ktag, ovals, etags);
	sift_p1_summary_observe_rowbuf(w2, rb);
	SIFT_CHECK(w2->cols[4].dict_overflow);
	blob2 = sift_p1_summary_serialize(w2, &len2);
	SIFT_CHECK(blob2 != NULL && len2 > 0);

	locals[0] = w0;
	locals[1] = NULL;
	locals[2] = NULL;
	blobs[0] = NULL;
	blobs[1] = blob1;
	blobs[2] = blob2;
	blens[0] = 0;
	blens[1] = len1;
	blens[2] = len2;

	sc = sift_p1_build_shared_codecs(&rel, SIFT_TIER_HOT_L0, locals, blobs, blens, 3);
	SIFT_CHECK(sc != NULL);
	SIFT_CHECK(sc->total_rows == NW0 + NW1 + NW2);
	SIFT_CHECK(sc->scope_cols != NULL);

	/* Col 0: sparse 5 distinct values merged across 3 workers without overflow */
	SIFT_CHECK(sc->scope_cols[0].has_int_range);
	SIFT_CHECK(!sc->scope_cols[0].int_overflow);
	SIFT_CHECK(sc->scope_cols[0].int_ndist == 5);
	SIFT_CHECK(sc->scope_cols[0].int_min == -500);
	SIFT_CHECK(sc->scope_cols[0].int_max == 99999);
	SIFT_CHECK(sc->non_null[0] == NW0 + NW1 + NW2);

	/* Col 1: 40 distinct values across workers -> int_overflow = true */
	SIFT_CHECK(sc->scope_cols[1].has_int_range);
	SIFT_CHECK(sc->scope_cols[1].int_overflow);
	SIFT_CHECK(sc->scope_cols[1].int_min == 0);
	SIFT_CHECK(sc->scope_cols[1].int_max == 39);

	/* Col 2: exact lexicographical dict + merged frequencies + has_exc OR'd */
	SIFT_CHECK(!sc->scope_cols[2].dict_overflow);
	SIFT_CHECK(sc->scope_cols[2].has_exc);
	SIFT_CHECK(sc->dicts[2] != NULL);
	SIFT_CHECK(sc->scope_cols[2].dict_n == 4);
	SIFT_CHECK(sc->scope_cols[2].dict_len[0] == 5 && memcmp(sc->scope_cols[2].dict_str[0], "alpha", 5) == 0);
	SIFT_CHECK(sc->scope_cols[2].dict_freq[0] == 55);
	SIFT_CHECK(sc->scope_cols[2].dict_len[1] == 4 && memcmp(sc->scope_cols[2].dict_str[1], "beta", 4) == 0);
	SIFT_CHECK(sc->scope_cols[2].dict_freq[1] == 25);
	SIFT_CHECK(sc->scope_cols[2].dict_len[2] == 5 && memcmp(sc->scope_cols[2].dict_str[2], "delta", 5) == 0);
	SIFT_CHECK(sc->scope_cols[2].dict_freq[2] == 200);
	SIFT_CHECK(sc->scope_cols[2].dict_len[3] == 5 && memcmp(sc->scope_cols[2].dict_str[3], "gamma", 5) == 0);
	SIFT_CHECK(sc->scope_cols[2].dict_freq[3] == 10);

	/* Col 3: key_leaf present in w0/w2, absent in w1 -> both flags true, no exc tags */
	SIFT_CHECK(sc->scope_cols[3].any_key_present);
	SIFT_CHECK(sc->scope_cols[3].any_key_absent);
	SIFT_CHECK(!sc->scope_cols[3].has_exc);

	/* Col 4: overflowed in w2 -> propagated to merged scope_cols & no shared dict */
	SIFT_CHECK(sc->scope_cols[4].dict_overflow);
	SIFT_CHECK(sc->dicts[4] == NULL);
	SIFT_CHECK(sc->scope_cols[4].dict_n == 0);

	/* Shared codecs wire serialize / deserialize round-trip */
	sc_blob = sift_shared_codecs_serialize(sc, &sc_len);
	SIFT_CHECK(sc_blob != NULL && sc_len > 0);
	sc2 = sift_shared_codecs_deserialize(&rel, sc_blob, sc_len);
	SIFT_CHECK(sc2 != NULL);
	SIFT_CHECK(sc2->dicts[2] != NULL && sc2->dicts[2]->n == 4);
	SIFT_CHECK(sc2->dicts[4] == NULL);
	SIFT_CHECK(sift_shared_dict_code(sc2, 2, "gamma", 5) == 3);

	sift_shared_codecs_free(sc2);
	sift_shared_codecs_free(sc);
	sift_p1_summary_free(w0);
	sift_p1_summary_free(w1);
	sift_p1_summary_free(w2);
	pfree(blob1);
	pfree(blob2);
	pfree(sc_blob);
}

int
main(void)
{
	test_p1_summary_merge_and_roundtrip();
	puts("test_p1_summary: ok");
	return 0;
}

/* Explicit unreached in-tree test doubles (not autostubbed) */
Size sift_colz_bound(int alg, Size n) { pgshim_unreached("sift_colz_bound"); }
Size sift_colz_compress(int alg, int level, const void *src, Size n, void *dst, Size cap) { pgshim_unreached("sift_colz_compress"); }
Size sift_colz_compress_zdict(const void *cdict, const void *src, Size slen, void *dst, Size dcap) { pgshim_unreached("sift_colz_compress_zdict"); }
void *sift_colz_zstd_create_cdict(const void *dict, Size dict_len) { pgshim_unreached("sift_colz_zstd_create_cdict"); }
void sift_colz_zstd_free_cdict(void *cdict) { pgshim_unreached("sift_colz_zstd_free_cdict"); }
Size sift_colz_zstd_train_dict(void *dst, Size cap, const void *samples_buf, const Size *sample_sizes, unsigned nsamples) { pgshim_unreached("sift_colz_zstd_train_dict"); }
uint32 sift_dict_code(const SiftDictEnc *d, const char *s, uint32 len) { pgshim_unreached("sift_dict_code"); }
uint32 sift_fsst_encode(const SiftFsst *t, const char *s, uint32 len, uint8 *out) { pgshim_unreached("sift_fsst_encode"); }
uint32 sift_fsst_encode_table(const SiftFsst *t, uint8 *out, uint32 cap) { pgshim_unreached("sift_fsst_encode_table"); }
uint32 sift_fsst_read_table(SiftFsst *t, const uint8 *p, uint32 avail) { pgshim_unreached("sift_fsst_read_table"); }
void sift_fsst_train(SiftFsst *t, const char *const *p, const uint32 *len, uint32 n, uint32 *permille) { pgshim_unreached("sift_fsst_train"); }
bool
sift_preagg_decl_distinct(const SiftPreaggDecl *decl, int leaf)
{
	(void) decl;
	(void) leaf;
	return false;
}
bool sift_preagg_v2_plan(const SiftRows *rows, const SiftDictEnc *const *dicts, const int *gstart, int ng, SiftPreaggPlan *plan) { pgshim_unreached("sift_preagg_v2_plan"); }
bool sift_promo_infer(const SiftColIn *col, int n, const SiftDictEnc *dict, SiftColPromo *out) { pgshim_unreached("sift_promo_infer"); }
void sift_rowbuf_copy_row(SiftRowBuf *dst, const SiftRowBuf *src, int r, uint32 xmin, uint32 cmin, SubTransactionId subxid) { pgshim_unreached("sift_rowbuf_copy_row"); }
void sift_rowbuf_free(SiftRowBuf *rb) { pgshim_unreached("sift_rowbuf_free"); }
SiftRowBuf * sift_rowbuf_new_named(const SiftPartSpec *spec, const char *name) { pgshim_unreached("sift_rowbuf_new_named"); }
SiftRows sift_rowbuf_rows(SiftRowBuf *rb, SiftColIn *cols, const SiftPartSpec *spec) { pgshim_unreached("sift_rowbuf_rows"); }
