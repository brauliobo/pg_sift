/*
 * test/unit/col/f2/build_stage_perf.c - Phase 1+2 build speed & stage temp regressions:
 *   - zero per-row palloc/pfree churn in sift_f2_stage_cursor_emit() (stage_cursor.c)
 *   - single-pass Zstd-1 & narrow-int child/group encoding round-trip (stage_slice.c, stage_cursor.c)
 *   - Phase 1 low-card string summary exact dict_freq, late rare key preservation, and early high-card overflow (p1_summary.c)
 */
#define SIFT_S49_STANDALONE 1

#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "col/compress.h"
#include "col/f2/build/p1_summary.h"
#include "col/f2/build/stage_int.h"
#include "col/f2/rowbuf/rowbuf.h"
#include "test/common/check.h"
#include "test/common/pgshim.h"
#include "test/common/trapshim.h"

volatile sig_atomic_t InterruptPending = false;
SiftF2StageStats *sift_f2_stage_stats_cur = NULL;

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
	return non_null >= 64 ? SIFT_P1_GLOBAL_DICT_CAP : 0;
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

MemoryContext
GetMemoryChunkContext(void *pointer)
{
	return CurrentMemoryContext;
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

void
sift_fsst_train(SiftFsst *t, const char *const *s, const uint32 *len, uint32 n, uint32 *permille)
{
	memset(t, 0, sizeof(*t));
}

uint32
sift_fsst_encode(const SiftFsst *t, const char *s, uint32 len, uint8 *out)
{
	return len;
}

void
sift_fsst_put_table(StringInfo out, const SiftFsst *t)
{
	appendStringInfoChar(out, 0);
}

typedef struct EmitCheckState
{
	int			rows_seen;
	int			mismatches;
	int64		sum_k0;
	int64		sum_child_i;
	int64		sum_child_slen;
} EmitCheckState;

static EmitCheckState emit_chk;

void
sift_rowbuf_add(SiftRowBuf *rb, uint64 tid, uint32 xmin, uint32 cmin, SubTransactionId subxid,
				const uint8 *key, const SiftCell *cells, const SiftCell *const *elem)
{
	int			r = emit_chk.rows_seen;
	int			want_cnt = (r % 4) + 1;

	rb->n++;
	emit_chk.rows_seen++;
	if (cells[0].isnull || cells[0].i != (int64) (r / 4))
		emit_chk.mismatches++;
	emit_chk.sum_k0 += cells[0].i;
	if (cells[1].isnull || cells[1].i != (int64) want_cnt)
		emit_chk.mismatches++;
	if (elem == NULL || elem[2] == NULL || elem[3] == NULL)
	{
		emit_chk.mismatches++;
		return;
	}
	for (int j = 0; j < want_cnt; j++)
	{
		int64		want_ci = 1000 + ((r + j) % 50);

		if (elem[2][j].isnull || elem[2][j].i != want_ci)
			emit_chk.mismatches++;
		emit_chk.sum_child_i += elem[2][j].i;
		if (elem[3][j].isnull || elem[3][j].slen == 0)
			emit_chk.mismatches++;
		emit_chk.sum_child_slen += (int64) elem[3][j].slen;
	}
}

static SiftRowBuf *
make_stage_rowbuf(int nrows, const int16 *parent, const SiftCellKind *kinds, int ncols)
{
	SiftRowBuf *rb = palloc0(sizeof(SiftRowBuf));
	uint32		total_elem = 0;
	static const char *codes[4] = {"k0", "k10", "k200", "k3000"};

	for (int r = 0; r < nrows; r++)
		total_elem += (uint32) ((r % 4) + 1);

	rb->n = nrows;
	rb->max = nrows;
	rb->ncols = ncols;
	rb->kinds = (SiftCellKind *) kinds;
	rb->parent = (int16 *) parent;
	rb->tid = palloc0((Size) nrows * sizeof(uint64));
	rb->xmin = palloc0((Size) nrows * sizeof(uint32));
	rb->cmin = palloc0((Size) nrows * sizeof(uint32));
	rb->keys = palloc0((Size) nrows * SIFT_BOUND_BYTES);
	rb->i = palloc0((Size) ncols * sizeof(int64 *));
	rb->f = palloc0((Size) ncols * sizeof(double *));
	rb->s = palloc0((Size) ncols * sizeof(char **));
	rb->slen = palloc0((Size) ncols * sizeof(uint32 *));
	rb->isnull = palloc0((Size) ncols * sizeof(bool *));
	rb->tag = palloc0((Size) ncols * sizeof(uint8 *));
	rb->xpay = palloc0((Size) ncols * sizeof(char **));
	rb->xplen = palloc0((Size) ncols * sizeof(uint32 *));
	rb->estart = palloc0((Size) ncols * sizeof(uint32 *));
	rb->ngroups = 1;
	rb->groups = palloc0(sizeof(int16));
	rb->groups[0] = 1;
	rb->child_off = palloc0(2 * sizeof(int16));
	rb->child_off[0] = 0;
	rb->child_off[1] = 2;
	rb->children = palloc0(2 * sizeof(int16));
	rb->children[0] = 2;
	rb->children[1] = 3;

	for (int c = 0; c < ncols; c++)
	{
		uint32		nv = parent[c] >= 0 ? total_elem : (uint32) nrows;

		rb->isnull[c] = palloc0((Size) nv * sizeof(bool));
		rb->tag[c] = palloc0((Size) nv * sizeof(uint8));
		if (kinds[c] == SIFT_CELL_INT)
			rb->i[c] = palloc0((Size) nv * sizeof(int64));
		else if (kinds[c] == SIFT_CELL_F8)
			rb->f[c] = palloc0((Size) nv * sizeof(double));
		else
		{
			rb->s[c] = palloc0((Size) nv * sizeof(char *));
			rb->slen[c] = palloc0((Size) nv * sizeof(uint32));
		}
	}
	rb->estart[1] = palloc0((Size) (nrows + 1) * sizeof(uint32));

	{
		uint32		e = 0;

		for (int r = 0; r < nrows; r++)
		{
			uint32		cnt = (uint32) ((r % 4) + 1);

			rb->tid[r] = (uint64) (r + 1);
			rb->xmin[r] = FrozenTransactionId;
			rb->cmin[r] = 0;
			rb->i[0][r] = (int64) (r / 4);
			rb->i[1][r] = (int64) cnt;
			rb->estart[1][r] = e;
			for (uint32 j = 0; j < cnt; j++)
			{
				const char *cs = codes[(r + (int) j) & 3];

				rb->i[2][e] = 1000 + ((r + (int) j) % 50);
				rb->s[3][e] = (char *) cs;
				rb->slen[3][e] = (uint32) strlen(cs);
				e++;
			}
		}
		rb->estart[1][nrows] = e;
	}
	return rb;
}

static void
test_stage_slice_and_cursor_zero_alloc_emit(void)
{
	enum
	{
		NCOLS = 4,
		NROWS = 512
	};
	static const SiftCellKind kinds[NCOLS] = {SIFT_CELL_INT, SIFT_CELL_INT, SIFT_CELL_INT, SIFT_CELL_STR};
	static const int16 parent[NCOLS] = {-1, -1, 1, 1};
	static uint16 sort_cols[1] = {0};
	SiftPartSpec spec = {
		.ncols = NCOLS,.kinds = (SiftCellKind *) kinds,.parent = (int16 *) parent,
		.nsort = 1,.sort_cols = sort_cols
	};
	SiftRowBuf *rb = make_stage_rowbuf(NROWS, parent, kinds, NCOLS);
	int		   *perm = palloc((Size) NROWS * sizeof(int));
	StringInfoData slice_buf;
	StageSliceHdr shdr;
	StageChunkHdr chdr;
	SiftF2StageSlice slice = {.nrows = NROWS,.in_spill = false};
	bool		is_grp[NCOLS] = {false, true, false, false};
	StageSliceCursor *cur;
	SiftRowBuf	dst_rb = {0};
	uint64		traps_before;
	uint64		traps_after;
	int			n_emitted = 0;

	for (int r = 0; r < NROWS; r++)
		perm[r] = r;

	initStringInfo(&slice_buf);
	sift_f2_stage_append_slice_perm(rb, perm, 0, NROWS, NULL, 0, &slice_buf);
	SIFT_CHECK(slice_buf.len > (int) (sizeof(StageSliceHdr) + sizeof(StageChunkHdr)));

	memcpy(&shdr, slice_buf.data, sizeof(shdr));
	SIFT_CHECK(shdr.magic == STAGE_SLICE_MAGIC && shdr.nrows == NROWS && shdr.nchunks >= 1);
	memcpy(&chdr, slice_buf.data + sizeof(shdr), sizeof(chdr));
	SIFT_CHECKF(chdr.alg == SIFT_CC_ALG_LZ4, "expected LZ4 stage chunk, got alg=%u", chdr.alg);
	SIFT_CHECKF(chdr.raw_len < (uint32) (NROWS * 24),
				"expected narrow-int child/group encoding to keep raw_len compact, got %u bytes for %d rows",
				chdr.raw_len, NROWS);

	slice.comp_len = (uint32) slice_buf.len;
	slice.raw_len = (uint32) slice_buf.len;
	cur = sift_f2_stage_cursor_open(CurrentMemoryContext, &slice, &spec, is_grp, 4096, slice_buf.data, NULL, false, NULL);
	SIFT_CHECK(cur != NULL && !cur->done);

	/* Emit row 0..3 to warm cursor emit buffers up to max elem count (4) */
	memset(&emit_chk, 0, sizeof(emit_chk));
	for (int r = 0; r < 4; r++)
	{
		sift_f2_stage_cursor_emit(cur, &dst_rb, NULL, NULL);
		n_emitted++;
		SIFT_CHECK(sift_f2_stage_cursor_advance(cur));
	}

	/* Steady-state rows 4..511 must perform ZERO palloc/pfree calls inside sift_f2_stage_cursor_emit */
	sift_test_trap_soft = true;
	sift_test_in_worker = true;
	traps_before = sift_test_trap_count();
	while (!cur->done)
	{
		sift_f2_stage_cursor_emit(cur, &dst_rb, NULL, NULL);
		n_emitted++;
		sift_test_in_worker = false;
		(void) sift_f2_stage_cursor_advance(cur);
		sift_test_in_worker = true;
	}
	traps_after = sift_test_trap_count();
	sift_test_in_worker = false;
	sift_test_trap_soft = false;

	SIFT_CHECKF(n_emitted == NROWS, "expected %d emitted rows, got %d", NROWS, n_emitted);
	SIFT_CHECKF(emit_chk.mismatches == 0, "emit value mismatches: %d", emit_chk.mismatches);
	SIFT_CHECKF(traps_after == traps_before,
				"expected 0 per-row palloc/pfree in sift_f2_stage_cursor_emit, saw %llu",
				(unsigned long long) (traps_after - traps_before));

	sift_f2_stage_cursor_close(cur);
	pfree(slice_buf.data);
	pfree(perm);
}

static void
test_p1_summary_lowcard_and_late_rare_key(void)
{
	enum
	{
		NCOLS = 2,
		BATCH = 4096,
		NBATCH = 25				/* 102,400 rows (> 64K) */
	};
	static const char *vals[8] = {"alpha", "beta", "gamma", "delta", "eps", "zeta", "eta", "theta"};
	SiftCellKind kinds[NCOLS] = {SIFT_CELL_STR, SIFT_CELL_STR};
	int16		parent[NCOLS] = {-1, -1};
	SiftF2Rel	rel = {0};
	SiftP1WorkerSummary *sum;
	SiftRowBuf *rb;
	SiftP1WorkerSummary *locals[1];
	SiftBuildSharedCodecs *sc;
	char		hi_buf[10000][20];
	uint64		want_freq[8] = {0};

	rel.ncols = NCOLS;
	rel.kinds = kinds;
	rel.parent = parent;
	rel.spec.ncols = NCOLS;

	/* Large budget (256 MB) so an uncapped dictionary would NOT overflow 10,000 keys,
	 * while capping at SIFT_P1_GLOBAL_DICT_CAP (8192) overflows early */
	sum = sift_p1_summary_begin(&rel, (Size) 256 * 1024 * 1024, 1);
	rb = palloc0(sizeof(SiftRowBuf));
	rb->ncols = NCOLS;
	rb->s = palloc0(NCOLS * sizeof(char **));
	rb->slen = palloc0(NCOLS * sizeof(uint32 *));
	rb->isnull = palloc0(NCOLS * sizeof(bool *));
	rb->tag = palloc0(NCOLS * sizeof(uint8 *));
	for (int c = 0; c < NCOLS; c++)
	{
		rb->s[c] = palloc0(BATCH * sizeof(char *));
		rb->slen[c] = palloc0(BATCH * sizeof(uint32));
		rb->isnull[c] = palloc0(BATCH * sizeof(bool));
		rb->tag[c] = palloc0(BATCH * sizeof(uint8));
	}
	for (int i = 0; i < 10000; i++)
		snprintf(hi_buf[i], sizeof(hi_buf[i]), "hi_%05d", i);

	for (int b = 0; b < NBATCH; b++)
	{
		rb->n = BATCH;
		for (int r = 0; r < BATCH; r++)
		{
			int			gid = b * BATCH + r;
			const char *s0;

			if (gid == NBATCH * BATCH - 1)
				s0 = "late_rare_key";
			else
			{
				int			k = gid & 7;

				s0 = vals[k];
				want_freq[k]++;
			}
			rb->isnull[0][r] = false;
			rb->s[0][r] = (char *) s0;
			rb->slen[0][r] = (uint32) strlen(s0);

			rb->isnull[1][r] = false;
			rb->s[1][r] = hi_buf[gid % 10000];
			rb->slen[1][r] = (uint32) strlen(rb->s[1][r]);
		}
		sift_p1_summary_observe_rowbuf(sum, rb);
	}

	/* High-card col 1 (10,000 distinct) must overflow early at SIFT_P1_GLOBAL_DICT_CAP (8192) */
	SIFT_CHECKF(sum->cols[1].dict_overflow,
				"expected high-card col 1 (10k distinct) to overflow per-worker dict early");

	locals[0] = sum;
	sc = sift_p1_build_shared_codecs(&rel, SIFT_TIER_COLD_L2, locals, NULL, NULL, 1);
	SIFT_CHECK(sc != NULL);
	SIFT_CHECK(!sc->scope_cols[0].dict_overflow);
	SIFT_CHECK(sc->dicts[0] != NULL && sc->scope_cols[0].dict_n == 9);
	/* Late rare key at row 102,399 must be present with exact freq 1 */
	{
		uint32		code = sift_shared_dict_code(sc, 0, "late_rare_key", 13);

		SIFT_CHECK(code < sc->scope_cols[0].dict_n);
		SIFT_CHECKF(sc->scope_cols[0].dict_freq[code] == 1,
					"expected late_rare_key freq=1, got %llu",
					(unsigned long long) sc->scope_cols[0].dict_freq[code]);
	}
	/* All 8 base keys must have exact global frequencies */
	for (int k = 0; k < 8; k++)
	{
		uint32		code = sift_shared_dict_code(sc, 0, vals[k], (uint32) strlen(vals[k]));

		SIFT_CHECKF(sc->scope_cols[0].dict_freq[code] == want_freq[k],
					"key %s freq=%llu != want %llu", vals[k],
					(unsigned long long) sc->scope_cols[0].dict_freq[code],
					(unsigned long long) want_freq[k]);
	}

	sift_shared_codecs_free(sc);
	sift_p1_summary_free(sum);
}

int
main(void)
{
	pgshim_keep();
	test_stage_slice_and_cursor_zero_alloc_emit();
	test_p1_summary_lowcard_and_late_rare_key();
	return sift_check_summary();
}

/* Explicit unreached in-tree test doubles (not autostubbed) */
uint32 sift_dict_code(const SiftDictEnc *d, const char *s, uint32 len) { pgshim_unreached("sift_dict_code"); }
bool sift_preagg_decl_distinct(const SiftPreaggDecl *decl, int leaf) { pgshim_unreached("sift_preagg_decl_distinct"); }
bool sift_preagg_v2_plan(const SiftRows *rows, const SiftDictEnc *const *dicts, const int *gstart, int ng, SiftPreaggPlan *plan) { pgshim_unreached("sift_preagg_v2_plan"); }
bool sift_promo_infer(const SiftColIn *col, int n, const SiftDictEnc *dict, SiftColPromo *out) { pgshim_unreached("sift_promo_infer"); }
void sift_rowbuf_copy_row(SiftRowBuf *dst, const SiftRowBuf *src, int r, uint32 xmin, uint32 cmin, SubTransactionId subxid) { pgshim_unreached("sift_rowbuf_copy_row"); }
void sift_rowbuf_free(SiftRowBuf *rb) { pgshim_unreached("sift_rowbuf_free"); }
SiftRowBuf * sift_rowbuf_new_named(const SiftPartSpec *spec, const char *name) { pgshim_unreached("sift_rowbuf_new_named"); }
SiftRows sift_rowbuf_rows(SiftRowBuf *rb, SiftColIn *cols, const SiftPartSpec *spec) { pgshim_unreached("sift_rowbuf_rows"); }
