/*
 * test/unit/col/f2/hybrid_join.c - unit regressions for Batch 17B:
 *   - C2:  sift_hybrid_build_dict_plan() must copy distinct dict string bytes into hcx
 *          so freeing epoch-0 SiftRowBuf before emitting epoch >= 1 never UAFs.
 *   - C14: sift_f2_marks_join() preserves caller ext_flags bits and sift_part_write_joined()
 *          initializes ext_flags = 0 so SIFT_PART_EXT_TID_HASH survives part join.
 *   - H6b: emit_subpart() builds SEC_VERS in SiftPartBuf (no StringInfoData 1 GB cap).
 *   - T3-9: pass-through dict-code remap runs lazily one granule at a time in hyb_fill_cb()
 *          instead of materializing every remapped granule in og->rec.
 *   - T3-10: emit_subpart() uses sorted cursors for excs/rz and classify_granules() rewrites a
 *          boundary-sharing chain whole from its last dirty granule, and an underfilled chain.
 */
#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort


#include "test/common/check.h"
#include "test/common/pgshim.h"

#include "col/f2/aux_budget.h"
#include "col/f2/compact/corr_row.h"
#include "col/f2/compact/hybrid.h"
#include "col/f2/compact/transform_log.h"
#include "col/f2/marks.h"
#include "col/granule/granule.h"
#include "col/granule/int.h"
#include "col/granule/part/int.h"
#include "core/limits.h"

int64_t		sift_limit_eff[SIFT_LIM_COUNT];

extern SiftPartDesc sift_hybrid_emit_subpart(const SiftHybridCtx *hx, const SiftHybridOutGran *grans, uint32 ng, int64 epoch_id, SiftCompactResult *res);
extern uint32 sift_hybrid_classify_granules(SiftHybridCtx *hx, SiftHybClassItem **items_out, uint32 *total_out);
extern SiftHybridOutGran *sift_hybrid_interleave_side(SiftHybridCtx *hx, const SiftHybClassItem *items, uint32 total, SiftRowBuf *rb, int64 epoch_id, bool cross_granule, SiftCompactResult *res, uint32 *ng_out);

void
sift_maint_objects(uint64 bytes)
{
}

/* ---- Mock storage/part harness ---- */
typedef struct MockPart
{
	SiftPart	part;
	SiftPartDict *str_dict;
	SiftGranuleDesc *dir;
	char	  **recs;
	uint64	  **tids;
	SiftZone   *zones;
	SiftTidIndexEntry *tix;
	uint32	   *tid_end;
	void	   *key_marks;
	uint64		key_marks_len;
	void	   *col_stats;
	uint64		col_stats_len;
	bool		has_tid_hash;
	SiftSecDirEntry sec_tid_hash;
	SiftSecDirEntry sec_buf[12];
	int			nsec_buf;
	char	   *inline_buf;
	uint32		inline_len;
} MockPart;

static MockPart *g_mocks[8];
static int	g_nmocks = 0;

static char *g_captured_granules = NULL;
static uint64 g_captured_granules_len = 0;
static SiftGranuleDesc *g_captured_dir = NULL;
static uint32 g_captured_ng = 0;
static char *g_captured_vers = NULL;
static uint64 g_captured_vers_len = 0;
static SiftVariantExcSummary *g_captured_excs = NULL;
static uint32 g_captured_nexcs = 0;
static SiftRangeZone *g_captured_rz = NULL;
static uint32 g_captured_nrz = 0;
static uint64 g_next_gen = 100;

static MockPart *
find_mock(const SiftPart *p)
{
	for (int i = 0; i < g_nmocks; i++)
		if (&g_mocks[i]->part == p)
			return g_mocks[i];
	return NULL;
}

static void
reset_captures(void)
{
	if (g_captured_granules != NULL)
		pfree(g_captured_granules);
	if (g_captured_dir != NULL)
		pfree(g_captured_dir);
	if (g_captured_vers != NULL)
		pfree(g_captured_vers);
	if (g_captured_excs != NULL)
		pfree(g_captured_excs);
	if (g_captured_rz != NULL)
		pfree(g_captured_rz);
	g_captured_granules = NULL;
	g_captured_granules_len = 0;
	g_captured_dir = NULL;
	g_captured_ng = 0;
	g_captured_vers = NULL;
	g_captured_vers_len = 0;
	g_captured_excs = NULL;
	g_captured_nexcs = 0;
	g_captured_rz = NULL;
	g_captured_nrz = 0;
}


const char *
sift_index_ident(Relation index)
{
	return "hybrid_join_unit_idx";
}

void *
palloc_aligned(Size size, Size alignto, int flags)
{
	return MemoryContextAllocAligned(CurrentMemoryContext, size, alignto, flags);
}

void
sift_part_add_section(SiftSecInput *secs, int *n, uint16 tag, uint16 flags, const void *data, uint64 len, bool inl)
{
	secs[(*n)++] = (SiftSecInput) {.tag = tag,.flags = flags,.data = data,.len = len,.inline_in_header = inl};
}

uint64
sift_manifest_new_gen(Relation rel, uint32 count)
{
	uint64		g = g_next_gen;

	g_next_gen += count;
	return g;
}

const SiftSecDirEntry *
sift_part_section(const SiftPart *part, uint16 tag)
{
	MockPart   *m = find_mock(part);

	if (m != NULL)
	{
		for (int i = 0; i < m->nsec_buf; i++)
			if (m->sec_buf[i].tag == tag)
				return &m->sec_buf[i];
		if (tag == SEC_TID_HASH && m->has_tid_hash)
			return &m->sec_tid_hash;
	}
	return NULL;
}

static void *
dup_sec(const void *src, uint64 sz, uint64 *len)
{
	void	   *p = src != NULL ? memcpy(palloc(Max(sz, 1)), src, sz) : palloc0(Max(sz, 1));

	if (len != NULL)
		*len = sz;
	return p;
}

void *
sift_part_read_section(Relation rel, const SiftPart *part, uint16 tag, uint64 *len)
{
	MockPart   *m = find_mock(part);
	static const uint16 dummy_schema[4] = {2, 1, 0, 0};

	if (len != NULL)
		*len = 0;
	if (m == NULL)
		return NULL;
	if (tag == SEC_SCHEMA)
		return dup_sec(dummy_schema, sizeof(dummy_schema), len);
	if (tag == SEC_ZONES && m->zones != NULL)
		return dup_sec(m->zones, (uint64) m->part.hdr.ncols * m->part.hdr.ngranules * sizeof(SiftZone), len);
	if (tag == SEC_TID_INDEX && m->tix != NULL)
		return dup_sec(m->tix, (uint64) m->part.hdr.ngranules * sizeof(SiftTidIndexEntry), len);
	if (tag == SEC_TID_OFFSETS && m->tid_end != NULL)
		return dup_sec(m->tid_end, (uint64) m->part.hdr.ngranules * sizeof(uint32), len);
	if (tag == SEC_TID_HASH && m->has_tid_hash)
		return dup_sec(NULL, m->sec_tid_hash.len, len);
	if (tag == SEC_KEY_MARKS && m->key_marks != NULL)
		return dup_sec(m->key_marks, m->key_marks_len, len);
	if (tag == SEC_COL_STATS && m->col_stats != NULL)
		return dup_sec(m->col_stats, m->col_stats_len, len);
	return NULL;
}

SiftStatus
__wrap_sift_r3_part_write(Relation rel, const SiftPartIn *in, SiftPartDesc *out, SiftErrBuf *err)
{
	(void) err;
	*out = sift_part_write(rel, in);
	return SIFT_STATUS_OK;
}

SiftGranuleDesc *
sift_part_granule_dir(Relation rel, const SiftPart *part)
{
	MockPart   *m = find_mock(part);
	uint64		sz = (uint64) Max(m->part.hdr.ngranules, 1) * sizeof(SiftGranuleDesc);
	SiftGranuleDesc *d = palloc(sz);

	memcpy(d, m->dir, sz);
	return d;
}

void
sift_part_read_granule_into(Relation rel, const SiftPart *part, uint32 g, const bool *want, const SiftGranuleDesc *d, char *rec)
{
	MockPart   *m = find_mock(part);

	memcpy(rec, m->recs[g], d->data_len);
}

char *
sift_part_read_granule_cols(Relation rel, const SiftPart *part, uint32 g, const bool *want, SiftGranuleDesc *desc)
{
	MockPart   *m = find_mock(part);
	char	   *rec = palloc(m->dir[g].data_len);

	memcpy(rec, m->recs[g], m->dir[g].data_len);
	*desc = m->dir[g];
	return rec;
}

char *
sift_part_read_granule(Relation rel, const SiftPart *part, uint32 g, SiftGranuleDesc *desc)
{
	return sift_part_read_granule_cols(rel, part, g, NULL, desc);
}

uint64 *
sift_part_read_tids(Relation rel, const SiftPart *part, const SiftGranuleDesc *dir, uint32 g)
{
	MockPart   *m = find_mock(part);
	uint32		nr = m->dir[g].nrows;
	uint64	   *out = palloc(Max(nr, 1) * sizeof(uint64));

	memcpy(out, m->tids[g], nr * sizeof(uint64));
	return out;
}

const SiftPartDict *
sift_part_dict_load(Relation rel, const SiftPart *part, int col, SiftDictKind kind)
{
	MockPart   *m = find_mock(part);

	if (m != NULL && kind == SIFT_DICT_KIND_STR && m->str_dict != NULL && m->str_dict->col == col)
		return m->str_dict;
	return NULL;
}

const SiftPartDicts *
sift_part_codec_dicts(Relation rel, const SiftPart *part)
{
	return NULL;
}

void
sift_range_zone_join(SiftPartBuf *out, Relation rel, const SiftPart *part, uint32 goff)
{
}

bool
sift_skip_join(Relation rel, SiftPart *const *src, int n, const SiftAuxBudget *aux, SiftPartBuf *out)
{
	return false;
}

SiftPartBuf
sift_hybrid_build_dicts_section(const SiftHybridCtx *hx)
{
	SiftPartBuf b = {0};

	return b;
}

char *
sift_hybrid_tid_hash_single_pass(const SiftHybridCtx *hx, const SiftHybridOutGran *grans,
								 const SiftGranuleDesc *dir, uint32 ng, uint64 nrows, uint64 *len)
{
	*len = 0;
	return NULL;
}

void *
sift_hybrid_splice_preagg(const SiftHybridCtx *hx, const SiftHybridOutGran *grans, uint32 ng, SiftGranuleDesc *dir, uint64 *len)
{
	*len = 0;
	return NULL;
}

void *
sift_hybrid_splice_marks(const SiftHybridCtx *hx, const SiftHybridOutGran *grans, uint32 ng, uint64 *len)
{
	*len = 0;
	return NULL;
}

void *
sift_hybrid_splice_col_stats(const SiftHybridCtx *hx, const SiftHybridOutGran *grans, uint32 ng, uint64 *len)
{
	*len = 0;
	return NULL;
}

bool
sift_hybrid_splice_skip_index(const SiftHybridCtx *hx, const SiftHybridOutGran *grans, uint32 ng,
							  const struct SiftAuxBudget *aux, SiftPartBuf *out)
{
	return false;
}

bool
sift_hybrid_rebuild_point_dir(const SiftHybridCtx *hx, const SiftHybridOutGran *grans, uint32 ng,
							  uint64 nrows, uint64 part_bytes, SiftPartBuf *out)
{
	return false;
}

void *
sift_compact_lineage_build_hybrid(const SiftHybridCtx *hx, const SiftHybridOutGran *grans,
								  uint32 ng, uint64 nrows, bool concat, const SiftCompactResult *res,
								  uint64 *len_out)
{
	*len_out = 0;
	return NULL;
}

SiftPartDesc
sift_part_write(Relation rel, const SiftPartIn *in)
{
	SiftPartDesc d = {0};

	reset_captures();
	d.part_gen = in->part_gen;
	d.level = in->level;
	d.flags = (uint16) in->flags;
	d.nrows = in->nrows;
	d.ngranules = in->ngranules;
	d.nbytes = 0;
	for (int i = 0; i < in->nsections; i++)
	{
		const SiftSecInput *s = &in->sections[i];

		d.nbytes += s->len;
		if (s->tag == SEC_GRANULE_DIR && s->len > 0)
		{
			g_captured_ng = (uint32) (s->len / sizeof(SiftGranuleDesc));
			g_captured_dir = palloc(s->len);
			memcpy(g_captured_dir, s->data, s->len);
		}
		else if (s->tag == SEC_GRANULES && s->len > 0)
		{
			g_captured_granules_len = s->len;
			g_captured_granules = palloc0(s->len);
			if (s->fill != NULL)
			{
				uint64		off = 0;

				while (off < s->len)
				{
					uint64		step = Min((uint64) 4096, s->len - off);

					s->fill(s->fill_arg, off, step, g_captured_granules + off);
					off += step;
				}
			}
			else if (s->data != NULL)
				memcpy(g_captured_granules, s->data, s->len);
		}
		else if (s->tag == SEC_VERS && s->len > 0)
		{
			g_captured_vers_len = s->len;
			g_captured_vers = palloc(s->len);
			memcpy(g_captured_vers, s->data, s->len);
		}
		else if (s->tag == SEC_VARIANT_EXC && s->len > 0)
		{
			g_captured_nexcs = (uint32) (s->len / sizeof(SiftVariantExcSummary));
			g_captured_excs = palloc(s->len);
			memcpy(g_captured_excs, s->data, s->len);
		}
		else if (s->tag == SEC_RANGE_ZONES && s->len > 0)
		{
			g_captured_nrz = (uint32) (s->len / sizeof(SiftRangeZone));
			g_captured_rz = palloc(s->len);
			memcpy(g_captured_rz, s->data, s->len);
		}
	}
	return d;
}

/* ---- Helpers to construct real SiftPartDict and encoded granules ---- */
static SiftPartDict *
make_str_dict(int col, const char *const *strs, uint32 n)
{
	SiftPartDict *d = palloc0(sizeof(SiftPartDict));
	uint64		total = 0;

	d->col = (uint16) col;
	d->kind = SIFT_DICT_KIND_STR;
	d->n = n;
	d->off = palloc((n + 1) * sizeof(uint32));
	for (uint32 i = 0; i < n; i++)
		total += strlen(strs[i]);
	d->bytes = palloc(Max(total, 1));
	total = 0;
	for (uint32 i = 0; i < n; i++)
	{
		uint32		l = (uint32) strlen(strs[i]);

		d->off[i] = (uint32) total;
		memcpy(d->bytes + total, strs[i], l);
		total += l;
	}
	d->off[n] = (uint32) total;
	return d;
}

static SiftRowBuf *
make_mock_str_rb(const char *const *strs, int n, char ***bufs_out)
{
	SiftRowBuf *rb = palloc0(sizeof(SiftRowBuf));
	char	  **bufs = palloc(n * sizeof(char *));

	rb->ncols = 1;
	rb->n = n;
	rb->s = palloc(sizeof(const char **));
	rb->slen = palloc(sizeof(uint32 *));
	rb->isnull = palloc(sizeof(bool *));
	rb->s[0] = palloc(n * sizeof(const char *));
	rb->slen[0] = palloc(n * sizeof(uint32));
	rb->isnull[0] = palloc0(n * sizeof(bool));
	for (int i = 0; i < n; i++)
	{
		size_t		l = strlen(strs[i]);

		bufs[i] = palloc(l + 1);
		memcpy(bufs[i], strs[i], l + 1);
		rb->s[0][i] = bufs[i];
		rb->slen[0][i] = (uint32) l;
	}
	*bufs_out = bufs;
	return rb;
}

/* ---- C2: multi-epoch dict plan must not dangle into freed epoch-0 rb ---- */
static void
test_c2_dict_plan_owns_strings(void)
{
	SiftCellKind kinds[1] = {SIFT_CELL_STR};
	SiftPartSpec spec = {.ncols = 1,.kinds = kinds};
	const char *in_strs[2] = {"alpha", "zeta"};
	const char *ep0_strs[2] = {"beta_ep0_unique", "delta_ep0_unique"};
	const char *ep1_strs[1] = {"gamma_ep1_unique"};
	const char *expected[5] = {"alpha", "beta_ep0_unique", "delta_ep0_unique", "gamma_ep1_unique", "zeta"};
	MockPart	m0 = {0};
	SiftHybridIn hin = {0};
	SiftHybridCtx hx = {.spec = &spec,.in = &hin,.ngens = 1};
	SiftHybEpochs he;
	bool		part_has_pass[1] = {true};
	char	  **ep0_bufs = NULL,
			  **ep1_bufs = NULL;
	SiftRowBuf *rb0,
			   *rb1;
	int			e0,
				e1;

	g_nmocks = 0;
	m0.part.hdr.ncols = 1;
	m0.part.hdr.ngranules = 1;
	m0.str_dict = make_str_dict(0, in_strs, 2);
	g_mocks[g_nmocks++] = &m0;
	hin.part = &m0.part;
	hin.d.nrows = 1000;
	hx.dp.dominant = 0;
	hx.dp.nparts = 1;
	hx.dp.ncols = 1;

	sift_hyb_epochs_init(&he);
	e0 = sift_hyb_epochs_ensure(&he, 100);
	e1 = sift_hyb_epochs_ensure(&he, 101);
	rb0 = make_mock_str_rb(ep0_strs, 2, &ep0_bufs);
	rb1 = make_mock_str_rb(ep1_strs, 1, &ep1_bufs);
	he.items[e0].rb = rb0;
	he.items[e0].has_rew = true;
	he.items[e1].rb = rb1;
	he.items[e1].has_rew = true;

	SIFT_CHECK(sift_hybrid_build_dict_plan(&hx, &he, true, part_has_pass));
	SIFT_CHECK(hx.dp.dicts[0] != NULL && hx.dp.dicts[0]->n == 5);

	/* Simulate epoch-0 sift_rowbuf_free() before epoch-1 emits SEC_DICTS */
	for (int i = 0; i < 2; i++)
	{
		memset(ep0_bufs[i], 0xDD, strlen(ep0_strs[i]));
		pfree(ep0_bufs[i]);
	}
	pfree(ep0_bufs);
	pfree(rb0->s[0]);
	pfree(rb0->slen[0]);
	pfree(rb0->isnull[0]);
	pfree(rb0->s);
	pfree(rb0->slen);
	pfree(rb0->isnull);
	pfree(rb0);
	he.items[e0].rb = NULL;

	/* Verify epoch-1 reading hx.dp.dicts[0] sees exact uncorrupted strings (and zero ASan UAF) */
	for (uint32 i = 0; i < 5; i++)
	{
		size_t		elen = strlen(expected[i]);

		SIFT_CHECKF(hx.dp.dicts[0]->len[i] == elen &&
					memcmp(hx.dp.dicts[0]->p[i], expected[i], elen) == 0,
					"C2 dict entry %u corrupted after epoch-0 rb free", i);
	}
	for (int i = 0; i < 1; i++)
		pfree(ep1_bufs[i]);
	pfree(ep1_bufs);
}

/* ---- C14: sift_f2_marks_join + sift_part_write_joined preserve SIFT_PART_EXT_TID_HASH ---- */
static void
mock_add_inline_sec(MockPart *m, uint16 tag, const void *data, uint64 len)
{
	uint32		off = m->inline_len;
	SiftSecDirEntry ent;
	int			pos = m->nsec_buf;

	m->inline_buf = m->inline_buf != NULL ? repalloc(m->inline_buf, off + Max(len, 1)) : palloc(Max(len, 1));
	if (len > 0)
		memcpy(m->inline_buf + off, data, len);
	m->inline_len = off + (uint32) len;
	m->part.inline_payload = m->inline_buf;
	m->part.inline_len = m->inline_len;
	m->part.hdr.stream_bytes = m->inline_len;
	m->part.hdr.flags |= SIFT_PART_FLAG_INLINE_STREAM;
	ent = (SiftSecDirEntry) {
		.tag = tag,
		.flags = SIFT_SEC_FLAG_INLINE | SIFT_SEC_FLAG_NO_CRC,
		.off = off,
		.len = len
	};
	while (pos > 0 && m->sec_buf[pos - 1].tag > tag)
	{
		m->sec_buf[pos] = m->sec_buf[pos - 1];
		pos--;
	}
	m->sec_buf[pos] = ent;
	m->nsec_buf++;
	m->part.secdir = m->sec_buf;
	m->part.hdr.nsec = (uint16) m->nsec_buf;
}

static void
test_c14_join_preserves_tid_hash_ext_flag(void)
{
	MockPart   *m[2];
	SiftPart   *src[2];
	SiftPartDesc sdesc[2];
	SiftSecInput secs[8];
	int			nsec = 0;
	uint8		ext_flags = SIFT_PART_EXT_TID_HASH;
	SiftKeySpec ks = {.ncols = 1,.key_bytes = SIFT_KEY_BYTES_MAX,.cols = {{.kind = SIFT_KK_INT8}}};
	SiftPartDesc joined;
	uint64		granules = 0,
				writer_bytes = 0;

	memset(sdesc, 0, sizeof(sdesc));

	g_nmocks = 0;
	for (int p = 0; p < 2; p++)
	{
		SiftKeyMarksBuilder *kb = sift_key_marks_begin(&ks, true);
		SiftColStatsBuilder *sb = sift_col_stats_begin(1);
		SiftKeyVal	lo = {.i = p * 100},
					hi = {.i = p * 100 + 3};

		m[p] = palloc0(sizeof(MockPart));
		src[p] = &m[p]->part;
		m[p]->part.hdr.ncols = 1;
		m[p]->part.hdr.ngranules = 1;
		m[p]->part.hdr.granule_rows = 64;
		m[p]->part.hdr.nrows = 4;
		m[p]->part.hdr.min_xid = sift_xid_to_fxid(FrozenTransactionId);
		m[p]->part.hdr.max_xid = sift_xid_to_fxid(FrozenTransactionId);
		m[p]->dir = palloc0(sizeof(SiftGranuleDesc));
		m[p]->recs = palloc(sizeof(char *));
		m[p]->tids = palloc(sizeof(uint64 *));
		m[p]->tids[0] = palloc(4 * sizeof(uint64));
		for (int r = 0; r < 4; r++)
			m[p]->tids[0][r] = (uint64) p * 100 + r + 1;
		m[p]->zones = palloc0(sizeof(SiftZone));
		m[p]->tix = palloc0(sizeof(SiftTidIndexEntry));
		m[p]->tid_end = palloc0(sizeof(uint32));
		{
			SiftPartBuf gbuf = {0};
			int64		kvals[4] = {p * 10, p * 10 + 1, p * 10 + 2, p * 10 + 3};
			SiftColIn	gcol = {.kind = SIFT_CELL_INT,.i = kvals};
			SiftGranuleIn gi = {.nrows = 4,.ncols = 1,.tid = m[p]->tids[0],.cols = &gcol,.tier = SIFT_TIER_COLD_L2,
				.all_frozen = true,.min_xid = sift_xid_to_fxid(FrozenTransactionId),
				.max_xid = sift_xid_to_fxid(FrozenTransactionId)};

			m[p]->dir[0] = sift_granule_encode_buf(&gbuf, &gi);
			m[p]->recs[0] = gbuf.data;
			m[p]->tid_end[0] = sift_granule_tid_end(m[p]->recs[0]);
		}
		m[p]->has_tid_hash = true;
		m[p]->sec_tid_hash.tag = SEC_TID_HASH;
		m[p]->sec_tid_hash.len = 24;
		sift_key_marks_add(kb, &lo, &hi);
		m[p]->key_marks = sift_key_marks_finish(kb, &m[p]->key_marks_len);
		sift_col_stats_granule(sb, 0, 4, 0, 16, SIFT_CENC_INT_FOR, 0);
		m[p]->col_stats = sift_col_stats_finish(sb, 1, &m[p]->col_stats_len);
		{
			static const uint16 dummy_schema[4] = {1, 1, 0, 0};
			static const uint8 dummy_th[24] = {0};

			mock_add_inline_sec(m[p], SEC_SCHEMA, dummy_schema, sizeof(dummy_schema));
			mock_add_inline_sec(m[p], SEC_GRANULE_DIR, m[p]->dir, sizeof(SiftGranuleDesc));
			mock_add_inline_sec(m[p], SEC_GRANULES, m[p]->recs[0], m[p]->dir[0].data_len);
			mock_add_inline_sec(m[p], SEC_ZONES, m[p]->zones, sizeof(SiftZone));
			mock_add_inline_sec(m[p], SEC_TID_INDEX, m[p]->tix, sizeof(SiftTidIndexEntry));
			mock_add_inline_sec(m[p], SEC_TID_OFFSETS, m[p]->tid_end, sizeof(uint32));
			mock_add_inline_sec(m[p], SEC_TID_HASH, dummy_th, sizeof(dummy_th));
			mock_add_inline_sec(m[p], SEC_KEY_MARKS, m[p]->key_marks, m[p]->key_marks_len);
			mock_add_inline_sec(m[p], SEC_COL_STATS, m[p]->col_stats, m[p]->col_stats_len);
		}
		g_mocks[g_nmocks++] = m[p];
	}

	/* Direct sift_f2_marks_join check: caller bits must NOT be cleared */
	sift_f2_marks_join(NULL, src, 2, secs, &nsec, &ext_flags);
	SIFT_CHECKF((ext_flags & SIFT_PART_EXT_TID_HASH) != 0,
				"C14: sift_f2_marks_join wiped caller SIFT_PART_EXT_TID_HASH (ext_flags=0x%x)", ext_flags);
	SIFT_CHECK((ext_flags & SIFT_PART_EXT_KEY_MARKS) != 0);
	SIFT_CHECK((ext_flags & SIFT_PART_EXT_COL_STATS) != 0);

	/* Full sift_part_write_joined check */
	joined = sift_part_write_joined(NULL, 1, 42, 2, src, sdesc, 2, false, NULL, NULL, &granules, &writer_bytes);
	SIFT_CHECKF((joined.ext_flags & SIFT_PART_EXT_TID_HASH) != 0,
				"C14: sift_part_write_joined lost SIFT_PART_EXT_TID_HASH (ext_flags=0x%x)", joined.ext_flags);
	SIFT_CHECK((joined.ext_flags & SIFT_PART_EXT_KEY_MARKS) != 0);
	SIFT_CHECK((joined.ext_flags & SIFT_PART_EXT_COL_STATS) != 0);
	SIFT_CHECK(granules == 2);
}

/* ---- T3-9 + H6b + T3-10(cursors): lazy remap, SEC_VERS SiftPartBuf, sorted excs/rz ---- */
static void
test_t3_9_h6b_t3_10_lazy_remap_vers_cursors(void)
{
	enum
	{
		NG = 16,
		NROWS = 32
	};
	SiftCellKind kinds[2] = {SIFT_CELL_INT, SIFT_CELL_STR};
	uint16		sort_cols[1] = {0};
	SiftPartSpec spec = {.ncols = 2,.kinds = kinds,.nsort = 1,.sort_cols = sort_cols};
	const char *old_strs[2] = {"cat_b", "cat_d"};
	const char *new_strs[4] = {"cat_a", "cat_b", "cat_c", "cat_d"};
	SiftDictEnc old_enc = {.n = 2,.p = old_strs,.len = (uint32[]) {5, 5}};
	const SiftDictEnc *enc_arr[2] = {NULL, &old_enc};
	MockPart	m0 = {0};
	SiftHybridIn hin = {0};
	SiftHybridCtx hx = {.spec = &spec,.in = &hin,.ngens = 1};
	SiftHybridOutGran *grans;
	uint32		ng_out = 0;
	SiftHybClassItem items[NG];
	SiftCompactResult res = {0};
	SiftPartDesc out_d;
	uint32		code_map[2] = {1, 3};
	uint32	   *code_maps[2] = {NULL, code_map};
	uint32		map_n[2] = {0, lengthof(code_map)};
	bool		map_id[2] = {true, false};
	bool		col_remap[2] = {false, true};
	SiftDictEnc new_enc = {.n = 4,.p = new_strs,.len = (uint32[]) {5, 5, 5, 5}};
	SiftDictEnc *new_dicts[2] = {NULL, &new_enc};
	const void *fsst_raw[2] = {NULL, NULL};
	uint32		fsst_len[2] = {0, 0};
	bool		is_zstd[2] = {false, false};
	SiftVariantExcSummary src_excs[NG];
	SiftRangeZone src_rz[NG];
	int			n_src_excs = 0,
				n_src_rz = 0;

	g_nmocks = 0;
	m0.part.hdr.ncols = 2;
	m0.part.hdr.ngranules = NG;
	m0.part.hdr.granule_rows = NROWS;
	m0.part.hdr.nrows = NG * NROWS;
	m0.str_dict = make_str_dict(1, old_strs, 2);
	m0.dir = palloc0(NG * sizeof(SiftGranuleDesc));
	m0.recs = palloc(NG * sizeof(char *));
	m0.tids = palloc(NG * sizeof(uint64 *));
	m0.zones = palloc0((Size) 2 * NG * sizeof(SiftZone));
	m0.tix = palloc0(NG * sizeof(SiftTidIndexEntry));
	m0.tid_end = palloc0(NG * sizeof(uint32));

	for (uint32 g = 0; g < NG; g++)
	{
		uint64		tids[NROWS];
		int64		kvals[NROWS];
		uint32		dcodes[NROWS];
		SiftColIn	cols[2] = {{0}, {0}};
		SiftPartBuf gbuf = {0};
		SiftGranuleIn gi = {.nrows = NROWS,.ncols = 2,.tid = tids,.cols = cols,.tier = SIFT_TIER_COLD_L2,
			.dicts = enc_arr,.all_frozen = true,.min_xid = sift_xid_to_fxid(FrozenTransactionId),
			.max_xid = sift_xid_to_fxid(FrozenTransactionId)};

		for (int r = 0; r < NROWS; r++)
		{
			tids[r] = (uint64) g * NROWS + r + 1;
			kvals[r] = (int64) g * NROWS + r;
			dcodes[r] = (uint32) ((g + r) & 1);
		}
		cols[0].kind = SIFT_CELL_INT;
		cols[0].i = kvals;
		cols[1].kind = SIFT_CELL_STR;
		cols[1].dcode = dcodes;
		cols[1].pdict = &old_enc;
		m0.dir[g] = sift_granule_encode_buf(&gbuf, &gi);
		m0.recs[g] = gbuf.data;
		m0.tids[g] = memcpy(palloc(NROWS * sizeof(uint64)), tids, sizeof(tids));
		m0.tid_end[g] = sift_granule_tid_end(m0.recs[g]);

		items[g] = (SiftHybClassItem) {.p = 0,.g = g,.rewrite = false,.epoch_ok = true,.epoch_id = 0};
		if (g % 2 == 0)
		{
			src_excs[n_src_excs++] = (SiftVariantExcSummary) {.granule = g,.col = 1,.n_entries = (uint16) (g + 1)};
			src_rz[n_src_rz++] = (SiftRangeZone) {.granule = g,.col = 0,.nvalues = g + 10};
		}
	}
	g_mocks[g_nmocks++] = &m0;

	hx.km_spec = (SiftKeySpec) {.ncols = 1,.key_bytes = SIFT_KEY_BYTES_MAX,.cols = {{.kind = SIFT_KK_INT8}}};
	hin.part = &m0.part;
	hin.dir = m0.dir;
	hin.ngranules = NG;
	hin.zones = m0.zones;
	hin.tix = m0.tix;
	hin.tid_end = m0.tid_end;
	hin.excs = src_excs;
	hin.nexcs = n_src_excs;
	hin.rz = src_rz;
	hin.nrz = n_src_rz;
	hx.dp.dicts = new_dicts;
	hx.dp.code_map = code_maps;
	hx.dp.map_n = map_n;
	hx.dp.map_identity = map_id;
	hx.dp.col_remap_needed = col_remap;
	hx.dp.fsst_raw = fsst_raw;
	hx.dp.fsst_rawlen = fsst_len;
	hx.dp.is_zstd = is_zstd;
	hx.dp.dominant = 0;
	hx.dp.nparts = 1;
	hx.dp.ncols = 2;

	/* Interleave pass-through granules: T3-9 requires og->rec == NULL (no full-part materialization) */
	grans = sift_hybrid_interleave_side(&hx, items, NG, NULL, 0, false, &res, &ng_out);
	SIFT_CHECK(ng_out == NG);
	for (uint32 g = 0; g < NG; g++)
	{
		SIFT_CHECK(grans[g].is_pass && grans[g].remapped);
		SIFT_CHECKF(grans[g].rec == NULL,
					"T3-9: pass-through granule %u eagerly materialized in og->rec", g);
	}

	/* Attach one unfrozen multi-xact granule at the end to verify H6b SEC_VERS emission via SiftPartBuf */
	{
		SiftHybridOutGran *all = palloc((NG + 1) * sizeof(SiftHybridOutGran));
		SiftRowVer	vers_in[NROWS];

		memcpy(all, grans, NG * sizeof(SiftHybridOutGran));
		all[NG] = grans[0];
		all[NG].is_pass = false;
		all[NG].remapped = false;
		all[NG].rec = m0.recs[0];
		all[NG].gd = m0.dir[0];
		all[NG].gd.flags &= ~(SIFT_GDESC_ALL_FROZEN | SIFT_GDESC_SINGLE_XACT);
		all[NG].zones = palloc0(2 * sizeof(SiftZone));
		for (int r = 0; r < NROWS; r++)
			vers_in[r] = (SiftRowVer) {.xmin = (TransactionId) (500 + r),.cmin = (CommandId) (r % 3)};
		all[NG].vers = vers_in;

		out_d = sift_hybrid_emit_subpart(&hx, all, NG + 1, 0, &res);
		SIFT_CHECK(out_d.ngranules == NG + 1);
		SIFT_CHECK(g_captured_ng == NG + 1);
		SIFT_CHECKF(res.dict_cols_remapped == NG && res.dict_codes_remapped == (uint64) NG * NROWS,
					"T3-9: expected %u remapped cols / %u codes, got %llu / %llu",
					NG, NG * NROWS, (unsigned long long) res.dict_cols_remapped,
					(unsigned long long) res.dict_codes_remapped);

		/* Verify every lazily-remapped granule decodes with exact remapped codes {1, 3} */
		for (uint32 g = 0; g < NG; g++)
		{
			const SiftGranuleDesc *gd = &g_captured_dir[g];
			const char *rec = g_captured_granules + gd->data_off;
			SiftGranuleView v = sift_granule_open(NULL, rec, gd->data_len, gd);
			SiftChunk	ch = {0};
			int64		got[NROWS];

			sift_chunk_open(&v, 2, &ch);
			SIFT_CHECK(ch.nnonnull == NROWS);
			sift_cc_blob_ints(ch.body, ch.body_len, ch.nnonnull, 0, ch.nnonnull, got);
			for (int r = 0; r < NROWS; r++)
			{
				uint32		want = code_map[(g + r) & 1];

				SIFT_CHECKF(got[r] == want, "T3-9: granule %u row %d got code %lld, want %u",
							g, r, (long long) got[r], want);
			}
			sift_chunk_close(&ch);
		}

		/* Verify H6b SEC_VERS bytes match exact SiftRowVer entries */
		SIFT_CHECK(g_captured_vers_len == (uint64) NROWS * sizeof(SiftRowVer));
		SIFT_CHECK(memcmp(g_captured_vers, vers_in, sizeof(vers_in)) == 0);

		/* Verify T3-10 sorted excs & rz cursors copied every even granule summary */
		SIFT_CHECK(g_captured_nexcs == NG / 2 && g_captured_nrz == NG / 2);
		for (uint32 i = 0; i < NG / 2; i++)
		{
			SIFT_CHECK(g_captured_excs[i].granule == i * 2 && g_captured_excs[i].n_entries == i * 2 + 1);
			SIFT_CHECK(g_captured_rz[i].granule == i * 2 && g_captured_rz[i].nvalues == i * 2 + 10);
		}
		pfree(all);
	}
	pfree(grans);
	reset_captures();
}

/* ---- T3-10: classify_granules spreads a dirty granule over the chain its keys overlap ---- */
static void
test_t3_10_classify_chains(void)
{
	enum
	{
		N = 400
	};
	SiftCellKind kinds[1] = {SIFT_CELL_INT};
	uint16		sort_cols[1] = {0};
	SiftPartSpec spec = {.ncols = 1,.kinds = kinds,.nsort = 1,.sort_cols = sort_cols};
	SiftKeySpec ks = {.ncols = 1,.key_bytes = SIFT_KEY_BYTES_MAX,.cols = {{.kind = SIFT_KK_INT8}}};
	MockPart	m0 = {0};
	SiftHybridIn hin = {0};
	SiftHybridCtx hx = {.spec = &spec,.in = &hin,.ngens = 1,.km_spec = ks};
	SiftKeyMarksBuilder *kb;
	uint64		km_len = 0;
	SiftHybClassItem *items = NULL;
	uint32		total = 0,
				n_pass;

	g_nmocks = 0;
	m0.part.hdr.ncols = 1;
	m0.part.hdr.ngranules = N;
	m0.part.hdr.granule_rows = 1000;
	m0.dir = palloc0(N * sizeof(SiftGranuleDesc));
	m0.zones = palloc0(N * sizeof(SiftZone));
	m0.tix = palloc0(N * sizeof(SiftTidIndexEntry));
	m0.tid_end = palloc0(N * sizeof(uint32));
	g_mocks[g_nmocks++] = &m0;

	/* Case A: boundary-sharing chain [g, g+1] with ONLY the last granule N-1 dirty */
	kb = sift_key_marks_begin(&ks, true);
	for (uint32 g = 0; g < N; g++)
	{
		SiftKeyVal	lo = {.i = g},
					hi = {.i = g + 1};

		m0.dir[g].nrows = 1000;
		m0.dir[g].flags = g == N - 1 ? 0 : SIFT_GDESC_ALL_FROZEN;
		sift_key_marks_add(kb, &lo, &hi);
	}
	hin.part = &m0.part;
	hin.dir = m0.dir;
	hin.ngranules = N;
	hin.zones = m0.zones;
	hin.tix = m0.tix;
	hin.tid_end = m0.tid_end;
	hin.km_blob = sift_key_marks_finish(kb, &km_len);
	hin.km_len = km_len;
	hin.km_ok = sift_key_marks_open(hin.km_blob, km_len, &ks, N, &hin.km) == NULL && hin.km.has_hi;
	SIFT_CHECK(hin.km_ok);

	n_pass = sift_hybrid_classify_granules(&hx, &items, &total);
	SIFT_CHECK(total == N && n_pass == 0);
	pfree(items);
	pfree(hin.km_blob);

	/* Case B: underfilled chain (nrows < min_rows) with strictly disjoint keys [2g, 2g+1], last dirty */
	kb = sift_key_marks_begin(&ks, true);
	for (uint32 g = 0; g < N; g++)
	{
		SiftKeyVal	lo = {.i = (int64) g * 2},
					hi = {.i = (int64) g * 2 + 1};

		m0.dir[g].nrows = g == 0 ? 1000 : 10;	/* granule 0 full (stays pass-through), 1..N-2 underfilled */
		m0.dir[g].flags = g == N - 1 ? 0 : SIFT_GDESC_ALL_FROZEN;
		sift_key_marks_add(kb, &lo, &hi);
	}
	hin.km_blob = sift_key_marks_finish(kb, &km_len);
	hin.km_len = km_len;
	hin.km_ok = sift_key_marks_open(hin.km_blob, km_len, &ks, N, &hin.km) == NULL && hin.km.has_hi;
	SIFT_CHECK(hin.km_ok);

	n_pass = sift_hybrid_classify_granules(&hx, &items, &total);
	SIFT_CHECK(total == N && n_pass == 1);
	pfree(items);
	pfree(hin.km_blob);
}

int
main(void)
{
	test_c2_dict_plan_owns_strings();
	test_c14_join_preserves_tid_hash_ext_flag();
	test_t3_9_h6b_t3_10_lazy_remap_vers_cursors();
	test_t3_10_classify_chains();
	return sift_check_summary();
}

/* Explicit unreached in-tree test doubles (not autostubbed) */
void * sift_compact_granule_state_build_hybrid(const struct SiftHybridCtx *hx, uint64 *len_out) { pgshim_unreached("sift_compact_granule_state_build_hybrid"); }
void sift_corr_row_attach_draft(SiftTransformDraft *d, const SiftCorrRowBuf *buf) { pgshim_unreached("sift_corr_row_attach_draft"); }
uint16 sift_exc_classify_col(const SiftColIn *c, int nv, uint32 *n_entries) { pgshim_unreached("sift_exc_classify_col"); }
void sift_f2_kll_add_granule(SiftF2KllBuild *b, const SiftGranuleView *v, const SiftCellKind *kinds, const uint8 *scales) { pgshim_unreached("sift_f2_kll_add_granule"); }
void sift_f2_kll_add_section(SiftF2KllBuild *b, SiftSecInput *secs, int *nsec) { pgshim_unreached("sift_f2_kll_add_section"); }
SiftF2KllBuild * sift_f2_kll_begin(MemoryContext cxt, const SiftF2KllCols *cols, uint64 part_gen) { pgshim_unreached("sift_f2_kll_begin"); }
void sift_f2_kll_free(SiftF2KllBuild *b) { pgshim_unreached("sift_f2_kll_free"); }
void sift_f2_num64_datum(void) { pgshim_unreached("sift_f2_num64_datum"); }
void sift_hybrid_lookup_encode(const SiftHybridCtx *hx, const SiftColIn *cols, SiftHybridOutGran *og) { pgshim_unreached("sift_hybrid_lookup_encode"); }
void * sift_hybrid_lookup_splice(const SiftHybridCtx *hx, const SiftHybridOutGran *grans, uint32 ng, uint64 *len) { pgshim_unreached("sift_hybrid_lookup_splice"); }
MemoryContext sift_mem_allocset_create(MemoryContext parent, const char *name) { pgshim_unreached("sift_mem_allocset_create"); }
uint16 sift_meta_resolve_minor(Relation rel) { pgshim_unreached("sift_meta_resolve_minor"); }
bool sift_mstats_col_ndv(const SiftMStats *ms, int c, SiftMStatsNdv *out) { pgshim_unreached("sift_mstats_col_ndv"); }
void * sift_mstats_merge(const void *const *blobs, const uint64 *lens, int n, uint64 *len) { pgshim_unreached("sift_mstats_merge"); }
uint64 sift_mstats_ndv_estimate(const SiftMStatsNdv *s) { pgshim_unreached("sift_mstats_ndv_estimate"); }
void sift_mstats_ndv_merge(SiftMStatsNdv *dst, const SiftMStatsNdv *src) { pgshim_unreached("sift_mstats_ndv_merge"); }
const char * sift_mstats_open(const void *blob, uint64 len, uint16 ncols, uint32 ngranules, SiftMStats *ms) { pgshim_unreached("sift_mstats_open"); }
void sift_part_add_tstride_section(SiftSecInput *secs, int *nsec, uint32 ng, uint32 *tstride_off, const SiftPartBuf *tstride) { pgshim_unreached("sift_part_add_tstride_section"); }
const SiftPartDicts * sift_part_dicts(Relation rel, const SiftPart *part) { pgshim_unreached("sift_part_dicts"); }
void sift_part_read_bytes(Relation rel, const SiftPart *part, uint64 off, uint64 len, void *dst) { pgshim_unreached("sift_part_read_bytes"); }
void sift_part_read_section_bytes(Relation rel, const SiftPart *part, const SiftSecDirEntry *sec, uint64 off, uint64 len, void *dst) { pgshim_unreached("sift_part_read_section_bytes"); }
bool sift_preagg_same_cube(const SiftPreaggCubeDesc *a, const SiftPreaggCubeDesc *b) { pgshim_unreached("sift_preagg_same_cube"); }
bool sift_preagg_v2_add_granule(SiftPreaggBuild *b, uint32 g, const SiftColIn *cols, int nrows, const SiftDictEnc *const *dicts, uint64 granule_bytes) { pgshim_unreached("sift_preagg_v2_add_granule"); }
SiftPreaggBuild * sift_preagg_v2_begin(const SiftPreaggPlan *plan, uint32 ngranules, SiftPreaggBudget *budget) { pgshim_unreached("sift_preagg_v2_begin"); }
void * sift_preagg_v2_finish(SiftPreaggBuild *b, uint64 *len) { pgshim_unreached("sift_preagg_v2_finish"); }
void * sift_preagg_v2_join(Relation rel, struct SiftPart *const *src, int n, SiftGranuleDesc *dir, const SiftPreaggDecl *decl, uint64 *len) { pgshim_unreached("sift_preagg_v2_join"); }
void sift_range_zone_build(SiftPartBuf *out, uint32 g, int nrows, const struct SiftColIn *cols, int ncols, const Oid *types) { pgshim_unreached("sift_range_zone_build"); }
int sift_rows_granule_len(const SiftRows *rows, int from) { pgshim_unreached("sift_rows_granule_len"); }
char * sift_str_arena_copy(SiftStrArena *a, const char *s, uint32 len) { pgshim_unreached("sift_str_arena_copy"); }
void sift_str_arena_init(SiftStrArena *a, MemoryContext cx) { pgshim_unreached("sift_str_arena_init"); }
void sift_transform_draft_capture_hybrid(SiftTransformDraft *d, const struct SiftHybridCtx *hx, const struct SiftHybridOutGran *grans, uint32 ng, uint64 nrows, bool concat, const SiftCompactResult *res, const SiftPartDesc *out_desc) { pgshim_unreached("sift_transform_draft_capture_hybrid"); }
void * sift_transform_encode_inline(SiftTransformDraft *d, uint32 ngranules, uint64 *len_out) { pgshim_unreached("sift_transform_encode_inline"); }
SiftHorizonStatus sift_xid_horizon_status(SiftXidHorizonCache *c, TransactionId xid) { pgshim_unreached("sift_xid_horizon_status"); }
const SiftCatalog * sift_catalog(void) { pgshim_unreached("sift_catalog"); }
Oid sift_derived_base_oid(Oid relid) { pgshim_unreached("sift_derived_base_oid"); }
bool sift_derived_has_preagg(Oid relid) { pgshim_unreached("sift_derived_has_preagg"); }
bool sift_derived_list_add(SiftDerivedListBuild *b, uint32 g, const SiftColIn *cols, int nrows, const SiftDictEnc *const *dicts, uint64 bytes, const bool *selected) { pgshim_unreached("sift_derived_list_add"); }
SiftDerivedListBuild * sift_derived_list_begin(Relation index, int ncols, const struct SiftPreaggDecl *decl, SiftDerivedListBuildView *view, const uint8 *int_card, const SiftRows *rows) { pgshim_unreached("sift_derived_list_begin"); }
void * sift_derived_list_finish(SiftDerivedListBuild *b, uint32 ng, const SiftDictEnc *const *images, uint64 *len) { pgshim_unreached("sift_derived_list_finish"); }
void sift_derived_list_use_cubes(SiftDerivedListBuild *b, const SiftPreaggPart *pp) { pgshim_unreached("sift_derived_list_use_cubes"); }
void * sift_f2_store_open(void) { pgshim_unreached("sift_f2_store_open"); }
int sift_preagg_index_granularity(void) { pgshim_unreached("sift_preagg_index_granularity"); }
int sift_r3_cache_read_staged_try(void) { pgshim_unreached("sift_r3_cache_read_staged_try"); }
int sift_r3_pf_read_try(void) { pgshim_unreached("sift_r3_pf_read_try"); }
void sift_shm_host_lwlock_acq(void) { pgshim_unreached("sift_shm_host_lwlock_acq"); }
void sift_shm_host_lwlock_rel(void) { pgshim_unreached("sift_shm_host_lwlock_rel"); }
void sift_shm_host_spin_lock(void) { pgshim_unreached("sift_shm_host_spin_lock"); }
void sift_shm_host_spin_unlock(void) { pgshim_unreached("sift_shm_host_spin_unlock"); }
void sift_tier_phase_visit(void) { pgshim_unreached("sift_tier_phase_visit"); }
void * sift_try_index_open_nowait(void) { pgshim_unreached("sift_try_index_open_nowait"); }
