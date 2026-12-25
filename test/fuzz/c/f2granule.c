/*
 * f2granule.c - fuzz target for the decoders of Format 2 that read stored bytes without a buffer (docs/SAFETY.md, test/fuzz/README.md).
 * One input = one mode byte + a 4-byte argument + the bytes of one stored object:
 *
 *   0  granule record        sift_granule_open, then every column of the fixture part through the backend path (chunk length, tags, dense values)
 *                            and through the worker path (the _a entrypoints on an arena); arg picks the fixture granule whose part dictionaries it reads
 *   1  deletion vector       sift_dvd_deserialize, with the header made to name the part and the stream checksummed, so that the granules are read
 *   2  column delta record   sift_col_delta_rec_check and every column, or sift_col_delta_batch_check for a batch record, whose rows, once accepted, are read back and each is in its tid bloom
 *   3  scope cube sections   sift_scube_read (arg 0) or sift_tstride_read of granule arg (arg > 0) of SEC_GRANULE_TSTRIDE
 *   4  part image            the header, the sections, SEC_PREAGG v2 and SEC_SKIP_INDEX of a part (f2sec.c)
 *   5  scope object          sift_scope_meta_open and the walk of its keys, nodes and part map (f2sec.c)
 *   6  scope day blocks      the day cubes of a node, of the excluded rows and of a month (f2sec.c)
 *   7  entity-month section  SEC_SCOPE_ENTITY_MONTH merged (f2sec.c)
 *   8  granule filters       the granule of mode 0 filtered, decoded into vectors and its tids read at every SIMD level the CPU runs, the levels agreeing
 *
 * The contract: an object either is refused (a reason, false, or a corruption error) or is memory safe to decode; never anything else (shim.h).
 *
 *   FZ_GEN=DIR target     writes the seed corpus (the fixture granules of test/unit/col/granule, written vectors, records and sections) and exits
 */
#include "postgres.h"

#include <stdlib.h>
#include <sys/stat.h>
#include <unistd.h>

#include "col/f2/cube/meta.h"
#include "col/f2/tier/tier.h"
#include "col/f2/del/delvec.h"
#include "col/f2/del/delvec_delta.h"
#include "col/f2/rowbuf/rowbuf.h"
#include "agg/vec.h"
#include "col/granule/a.h"
#include "col/granule/filter.h"
#include "col/granule/tstride.h"
#include "core/f2/chain_io.h"
#include "core/par/arena.h"
#include "core/f2/col_delta/batch_enc.h"
#include "core/f2/col_delta/col_delta.h"
#include "f2sec.h"
#include "shim.h"
#include "test/common/pgshim.h"
#include "../unit/col/granule/fixture.h"

#define NMODES		9
#define MODE_PART	4
#define MODE_LEVELS	8
#define GRANULES	FX_CFGS
#define CAP_VALUES	(2 * SIFT_GRANULE_ROWS)
#define MAX_DV_GRANULES 4096
#define ARENA_BYTES	((size_t) 4 << 20)
#define PART_GEN	7
#define DV_GEN		11

static GranuleFixture *fx;
static SiftArena *arena;

/* The storage reads the decoders link and never make: the target takes its bytes from the input */
SiftStatus
sift_f2d_tier_host_read_try(Relation rel, SiftTierRemote *remote, uint64 off, uint64 len, void *dst, SiftErrBuf *err)
{
	pgshim_unreached("sift_f2d_tier_host_read_try");
}

void
sift_f2_chain_read(Relation rel, BlockNumber head, const SiftChainReadSpec *s)
{
	pgshim_unreached("sift_f2_chain_read");
}

typedef struct Buf
{
	int64		i[CAP_VALUES];
	double		f[CAP_VALUES];
	bool		nl[CAP_VALUES];
	uint8		tag[CAP_VALUES];
	SiftStrCell s[CAP_VALUES];
} Buf;

static Buf *buf;

static bool
dv_committed(void *ctx, TransactionId xmax)
{
	return xmax % 3 != 0;
}

static FullTransactionId
dv_fxid(void *ctx, TransactionId xmax)
{
	return FullTransactionIdFromU64((uint64) xmax);
}

static const SiftDvOps dv_ops = {.committed = dv_committed,.fxid = dv_fxid};

static void
setup(void)
{
	static bool done;

	if (done)
		return;
	done = true;
	fz_init();
	granule_fixture_init();
	fx = granule_fixture_build(GRANULES, 17);
	arena = sift_arena_create(CurrentMemoryContext, ARENA_BYTES);
	buf = palloc(sizeof(Buf));
	pgshim_keep();
}

static void
dense_pg(const SiftGranuleView *v, int c, const FxColSpec *spec)
{
	if (spec->kind == SIFT_CELL_INT)
		sift_granule_ints(v, c, buf->i, buf->nl);
	else if (spec->kind == SIFT_CELL_F8)
		sift_granule_f8(v, c, buf->f, buf->nl);
	else
		sift_granule_strs(v, c, buf->s);
}

static bool
dense_a(const SiftGranuleView *v, int c, const FxColSpec *spec, SiftErr *err)
{
	if (spec->kind == SIFT_CELL_INT)
		return sift_granule_ints_a(arena, err, v, c, buf->i, buf->nl);
	if (spec->kind == SIFT_CELL_F8)
		return sift_granule_f8_a(arena, err, v, c, buf->f, buf->nl);
	return sift_granule_strs_a(arena, err, v, c, buf->s);
}

/* the worker path never raises: its failure is data, and it never says more than the arena holds */
static void
column_a(const SiftGranuleView *v, int c, const FxColSpec *spec)
{
	SiftArenaMark base = sift_arena_mark(arena);
	SiftErr		err;
	int			n = 0;

	if (sift_granule_chunk_len_a(arena, &err, v, c, &n) && n >= 0 && n <= CAP_VALUES)
	{
		if (spec->group_of == 0)
			(void) sift_granule_tags_a(arena, &err, v, c, buf->tag);
		sift_arena_rewind(arena, base);
		(void) dense_a(v, c, spec, &err);
	}
	if (arena->used > arena->cap)
		fz_bad("granule column %d: the arena holds %zu bytes of %zu", c, (size_t) arena->used, (size_t) arena->cap);
	sift_arena_rewind(arena, base);
}

/* The record of the input with the part dictionaries of fixture granule pick */
static SiftGranuleView
granule_view(const Job *j, uint32 pick)
{
	const FxGranule *tmpl = &fx->g[pick % fx->ngranules];
	SiftGranuleView v = sift_granule_open(granule_fixture_rel(), (const char *) j->p, j->len, NULL);

	v.dicts = tmpl->view.dicts;
	v.dict_rel = tmpl->view.dict_rel;
	v.dict_part = tmpl->view.dict_part;
	v.load_dict = tmpl->view.load_dict;
	return v;
}

static void
granule_run(void *a)
{
	Job		   *j = a;
	SiftGranuleView v = granule_view(j, j->arg);

	for (int c = 0; c < fx->ncols; c++)
		column_a(&v, c, &fx->cols[c]);
	for (int c = 0; c < fx->ncols; c++)
	{
		int			n = sift_granule_chunk_len(&v, c);

		if (n < 0 || n > CAP_VALUES)
			continue;
		if (fx->cols[c].group_of == 0)
			sift_granule_tags(&v, c, buf->tag);
		dense_pg(&v, c, &fx->cols[c]);
	}
}

/* the header names the part and the generation the reader asks for, and the checksum is the stream's: what a reader trusts once a page is read */
static void
dv_fix(uint8 *p, uint32 len)
{
	SiftDvHeaderData *h = (SiftDvHeaderData *) p;
	bool		tail = (h->flags & SIFT_DV_FLAG_DELTA_TAIL) != 0;

	h->stream_len = len;
	h->part_gen = PART_GEN;
	h->dv_gen = DV_GEN;
	if (tail && h->pad >= sizeof(SiftDvHeaderData) && h->pad <= len && (h->pad & 3) == 0)
		h->crc32c = sift_dvd_base_crc((const char *) p, h->pad);
	else if (!tail)
		h->crc32c = sift_crc32c(p + 12, len - 12);
}

static void
dv_run(void *a)
{
	Job		   *j = a;
	const SiftDvHeaderData *h = (const SiftDvHeaderData *) j->p;
	uint16	   *rows;
	const char *why = NULL;
	SiftDv	   *dv;

	if (j->len < sizeof(SiftDvHeaderData) || h->ngranules > MAX_DV_GRANULES)
		return;
	if (j->arg & 1)
		dv_fix(j->p, j->len);
	rows = palloc(Max(h->ngranules, 1) * sizeof(uint16));
	for (uint32 g = 0; g < h->ngranules; g++)
		rows[g] = (uint16) (g % 5 == 4 ? 1 + (j->arg >> 8) % SIFT_GRANULE_ROWS : SIFT_GRANULE_ROWS);
	dv = sift_dvd_deserialize((const char *) j->p, j->len, PART_GEN, DV_GEN, rows, &dv_ops, &why);
	if ((dv == NULL) == (why == NULL))
		fz_bad("sift_dvd_deserialize gave %s with %s", dv ? "a vector" : "no vector", why ? why : "no reason");
}

/* The rows of an accepted batch are rows of the format, each named in the tid bloom the check collected */
static void
batch_rows(const uint8 *rec, uint32 len, const SiftColDeltaBatch *summary)
{
	SiftColDeltaRecs *it = palloc(sizeof(SiftColDeltaRecs));
	SiftColDeltaEntryHdr h;
	const uint8 *row;
	uint32		n = 0;

	sift_col_delta_recs_init(it, rec, rec + len);
	while (sift_col_delta_recs_next(it, &row, &h))
	{
		uint64		tid = sift_col_delta_hdr_tid(&h);

		if (h.tid_off == 0 || (summary->tid_bloom & sift_cd_tid_bit(tid)) == 0)
			fz_bad("row %u of an accepted batch has the tid (%u,%u), which is not one of the batch", n, h.tid_blk, h.tid_off);
		n++;
	}
	if (n != sift_col_delta_rec_rows(rec))
		fz_bad("an accepted batch of %u rows reads back as %u", sift_col_delta_rec_rows(rec), n);
}

static void
delta_run(void *a)
{
	Job		   *j = a;
	const SiftColDeltaEntryHdr *h = (const SiftColDeltaEntryHdr *) j->p;
	SiftColDeltaBatch summary = {0};

	if (j->len < sizeof(SiftColDeltaEntryHdr))
		return;
	if (h->flags & SIFT_CDENT_FLAG_BATCH)
	{
		if (sift_col_delta_batch_check(j->p, j->len, &summary) == NULL)
			batch_rows(j->p, h->rec_bytes, &summary);
		return;
	}
	if (sift_col_delta_rec_check(j->p, j->len) == NULL)
	{
		const uint8 *p = j->p + sizeof(*h),
				   *end = j->p + h->rec_bytes;
		SiftColDeltaPatch col;

		for (int k = 0; k < h->ncols; k++)
			if ((p = sift_col_delta_decode_col(p, end, &col)) == NULL)
				fz_bad("column %d of a checked record does not decode", k);
	}
}

static void
scope_run(void *a)
{
	Job		   *j = a;

	if (j->arg == 0)
	{
		SiftScopeCubeAcc *acc = palloc0(sizeof(SiftScopeCubeAcc));

		if (sift_scube_read((const char *) j->p, j->len, acc))
			sift_scube_free(acc);
	}
	else
	{
		SiftTimeStride out[SIFT_GRANULE_ROWS / SIFT_TSTRIDE_ROWS];
		uint32		n = 0;

		if (sift_tstride_read((const char *) j->p, j->len, j->arg - 1, out, &n) && n > lengthof(out))
			fz_bad("sift_tstride_read gave %u strides for one granule", n);
	}
}

/*
 * Mode 8: the filters (col/granule/filter.c, filter_a.c and cfilt/), the vectors (vec.c) and the addresses (tid.c) of a granule at every SIMD level the CPU runs. arg: the fixture granule
 * (bits 0-7), the column (8-15), the operator (16-23) and the constant (24-31) of the predicate; a level answers what the scalar level answers, or raises where it raises.
 */
typedef struct LevelOut
{
	bool		ok;
	bool		ok_a;
	SiftCfiltResult res;
	SiftCfiltResult res_a;
	uint64		mask[SIFT_CFILT_WORDS];
	uint64		mask_a[SIFT_CFILT_WORDS];
	uint64		tids[SIFT_GRANULE_ROWS];
	int64		vec[SIFT_VEC_LEN + SIFT_VEC_PAD / sizeof(int64)];
	uint64		valid[SIFT_VEC_WORDS];
} LevelOut;

typedef struct LevelJob
{
	Job		   *j;
	SiftGranuleView v;
	int			col;
	bool		compiled;
	SiftColPred pred;
	SiftColValue vals[3];
	SiftCfiltPred cp;
	uint16		nrows;
	LevelOut   *out;
} LevelJob;

static const SiftColOp level_ops[] = {SIFT_COLOP_EQ, SIFT_COLOP_NE, SIFT_COLOP_LT, SIFT_COLOP_LE, SIFT_COLOP_GT, SIFT_COLOP_GE, SIFT_COLOP_IN, SIFT_COLOP_NOTIN,
	SIFT_COLOP_ISNULL, SIFT_COLOP_NOTNULL, SIFT_COLOP_PREFIX, SIFT_COLOP_CONTAINS, SIFT_COLOP_NOTCONTAINS, SIFT_COLOP_SUFFIX};

static void
level_pred(LevelJob *lj)
{
	const FxColSpec *spec = &fx->cols[lj->col];
	SiftColOp	op = level_ops[(lj->j->arg >> 16) % lengthof(level_ops)];
	int8		k = (int8) (lj->j->arg >> 24);
	bool		str = spec->kind == SIFT_CELL_STR;

	if (!str && op >= SIFT_COLOP_PREFIX)
		op = SIFT_COLOP_EQ;
	for (int i = 0; i < 3; i++)
	{
		if (str)
		{
			lj->vals[i].v.s = (const char *) lj->j->p + Min(lj->j->len, (uint32) (uint8) k + i);
			lj->vals[i].len = Min(3, lj->j->len - Min(lj->j->len, (uint32) (uint8) k + i));
		}
		else if (spec->kind == SIFT_CELL_F8)
			lj->vals[i].v.f = k + i;
		else
			lj->vals[i].v.i = k * 3 + i;
	}
	lj->pred = (SiftColPred) {.col = lj->col,.op = op,.nvals = op == SIFT_COLOP_IN || op == SIFT_COLOP_NOTIN ? 3 : op >= SIFT_COLOP_ISNULL && op <= SIFT_COLOP_NOTNULL ? 0 : 1,.vals = lj->vals};
	if (str && op >= SIFT_COLOP_CONTAINS && lj->vals[0].len == 0)
		lj->pred.op = SIFT_COLOP_NOTNULL;
	lj->compiled = sift_cfilt_compile(&lj->cp, &fx->defs[lj->col], &lj->pred);
}

static void
level_open(void *a)
{
	LevelJob   *lj = a;

	lj->v = granule_view(lj->j, lj->j->arg & 0xFF);
	lj->col = (lj->j->arg >> 8) % fx->ncols;
	lj->nrows = lj->v.hdr->nrows;
	level_pred(lj);
}

static void
level_once(void *a)
{
	LevelJob   *lj = a;
	LevelOut   *o = lj->out;
	SiftArenaMark base = sift_arena_mark(arena);
	SiftErr		err;
	SiftVec		vec = {.data = o->vec,.valid = o->valid,.type = SVEC_I64};

	if (lj->compiled)
	{
		o->res = sift_granule_filter_compressed_live(&lj->v, &lj->cp, NULL, o->mask);
		o->ok_a = sift_granule_filter_compressed_live_a(arena, &err, NULL, &lj->v, &lj->cp, NULL, o->mask_a, &o->res_a);
		sift_arena_rewind(arena, base);
	}
	if (lj->nrows <= SIFT_GRANULE_ROWS)
		sift_granule_tids(&lj->v, o->tids);
	if (fx->cols[lj->col].kind == SIFT_CELL_INT && fx->cols[lj->col].group_of == 0)
		sift_granule_decode_vec(&lj->v, lj->col, 0, Min(lj->nrows, SIFT_VEC_LEN), &vec, NULL);
}

static bool
masks_differ(SiftCfiltResult res, const uint64 *x, const uint64 *y, uint16 nrows)
{
	if (res != SIFT_CFILT_BITS)
		return false;
	for (int r = 0; r < nrows; r++)
		if (((x[r >> 6] ^ y[r >> 6]) >> (r & 63)) & 1)
			return true;
	return false;
}

static void
levels_agree(const LevelJob *lj, const LevelOut *x, const LevelOut *y, int l)
{
	uint16		nvec = Min(lj->nrows, SIFT_VEC_LEN);

	if (x->ok != y->ok)
		fz_bad("level %d %s where the scalar level %s", l, y->ok ? "decodes" : "raises", x->ok ? "decodes" : "raises");
	if (!x->ok || !lj->compiled)
		return;
	if (x->res != y->res || masks_differ(x->res, x->mask, y->mask, lj->nrows))
		fz_bad("level %d filters column %d (op %d) to %d where the scalar level filters to %d", l, lj->col, lj->pred.op, y->res, x->res);
	if (x->ok_a && y->ok_a && (x->res_a != y->res_a || masks_differ(x->res_a, x->mask_a, y->mask_a, lj->nrows)))
		fz_bad("level %d filters column %d on a worker to %d where the scalar level filters to %d", l, lj->col, y->res_a, x->res_a);
	if (lj->nrows <= SIFT_GRANULE_ROWS && memcmp(x->tids, y->tids, lj->nrows * sizeof(uint64)) != 0)
		fz_bad("level %d reads other addresses than the scalar level", l);
	if (fx->cols[lj->col].kind == SIFT_CELL_INT && fx->cols[lj->col].group_of == 0 &&
		(memcmp(x->valid, y->valid, sizeof(x->valid)) != 0 || memcmp(x->vec, y->vec, nvec * sizeof(int64)) != 0))
		fz_bad("level %d decodes column %d into another vector than the scalar level", l, lj->col);
}

static void
levels_run(void *a)
{
	static LevelOut out[3];
	LevelJob	lj = {.j = a};
	SiftSimdLevel lv[3];
	int			n = fz_levels(lv);

	if (!fz_try(level_open, &lj))
		return;
	for (int l = 0; l < n; l++)
	{
		memset(&out[l], 0, sizeof(out[l]));
		lj.out = &out[l];
		fz_use_level(lv[l]);
		out[l].ok = fz_try(level_once, &lj);
	}
	fz_use_level(lv[n - 1]);
	for (int l = 1; l < n; l++)
		levels_agree(&lj, &out[0], &out[l], l);
}

static void (*const runs[NMODES]) (void *) = {granule_run, dv_run, delta_run, scope_run, part_run, scope_obj_run, dayblock_run, ent_month_run, levels_run};

int
LLVMFuzzerTestOneInput(const uint8_t *data, size_t size)
{
	int			mode;
	Job			j;

	setup();
	if (size < 6)
		return 0;
	mode = getenv("FZ_MODE") && *getenv("FZ_MODE") ? atoi(getenv("FZ_MODE")) % NMODES : data[0] % NMODES;
	memcpy(&j.arg, data + 1, 4);
	j.len = size - 5;
	j.p = fz_copy(data + 5, j.len, 0, 8);
	if (mode == MODE_LEVELS)
		levels_run(&j);
	else
		(void) fz_try(runs[mode], &j);
	free(j.p);
	pgshim_reset();
	return 0;
}

void
fz_emit(const char *dir, const char *name, int mode, uint32 arg, const void *p, size_t len)
{
	char		path[512];
	FILE	   *f;

	snprintf(path, sizeof(path), "%s/%s", dir, name);
	if (!(f = fopen(path, "wb")))
		abort();
	fputc(mode, f);
	fwrite(&arg, 4, 1, f);
	fwrite(p, 1, len, f);
	fclose(f);
}

static void
gen_granules(const char *dir, int mode)
{
	for (int g = 0; g < fx->ngranules; g++)
	{
		char		name[32];

		snprintf(name, sizeof(name), "granule-%d-%d", mode, g);
		fz_emit(dir, name, mode, mode == 0 ? (uint32) g : (uint32) g | (uint32) (g * 5 % fx->ncols) << 8 | (uint32) g << 16 | (uint32) (g * 37) << 24, fx->g[g].rec, fx->g[g].len);
	}
}

static void
gen_dv(const char *dir)
{
	uint16		rows[64];
	SiftDvXmaxEntry xmax[64];

	for (int r = 0; r < 64; r++)
	{
		rows[r] = (uint16) (r * 7);
		xmax[r] = (SiftDvXmaxEntry) {.xmax = (TransactionId) (100 + r % (r < 32 ? 3 : 40)),.cmax = (CommandId) (r % 2)};
	}
	for (int k = 0; k < 3; k++)
	{
		SiftDvBuilder *b = sift_dvb_new(&dv_ops, 12, PART_GEN, DV_GEN);
		char		name[16];
		uint32		len;
		char	   *bytes;

		for (uint32 g = 0; g < 12; g += 1 + k)
		{
			SiftDvGran	gr = {.granule_id = g,.granule_rows = SIFT_GRANULE_ROWS,.ndead = 1 + (int) (g * 5 + k) % 64,.rows = rows,.xmax = xmax};

			sift_dvb_gran(b, &gr);
		}
		bytes = sift_dvb_finish(b, &len);
		snprintf(name, sizeof(name), "dv-%d", k);
		fz_emit(dir, name, 1, (uint32) k << 8 | 1, bytes, len);
	}
}

/* A run of rows of one granule, each a record of its own, written as the batch they make (SIFT_CDENT_FLAG_BATCH) */
static void
gen_batch(const char *dir, SiftColDeltaCol *cols, const char *name, uint32 tid_step)
{
	SiftColDeltaRun *run = palloc(sizeof(SiftColDeltaRun));
	uint8		rec[1024];
	uint8	   *out = palloc(SIFT_COL_DELTA_RUN_OUT_BYTES);
	uint32		n = 0;

	sift_col_delta_run_init(run);
	for (int r = 0; r < 6; r++)
	{
		SiftColDeltaTarget t = {.part_gen = PART_GEN,.granule_id = 3,.row_ordinal = 40 + r,.tid = (UINT64CONST(9) << 16) + 1 + r * tid_step};

		if (cols[0].kind == SIFT_CELL_INT)
			cols[0].cell.i += r * 5;
		(void) sift_col_delta_encode(rec, sizeof(rec), &t, 1000, 1, 0, cols, 2);
		n += sift_col_delta_run_feed(run, rec, out + n);
	}
	n += sift_col_delta_run_feed(run, NULL, out + n);
	if (!(((SiftColDeltaEntryHdr *) out)->flags & SIFT_CDENT_FLAG_BATCH))
		abort();
	fz_emit(dir, name, 2, 0, out, n);
}

static void
gen_delta(const char *dir)
{
	uint8		rec[1024];
	SiftColDeltaTarget t = {.part_gen = PART_GEN,.granule_id = 3,.row_ordinal = 41,.tid = (UINT64CONST(9) << 16) | 4};
	SiftColDeltaCol cols[4] = {
		{.attnum = 1,.kind = SIFT_CELL_INT,.cell = {.i = -77}},
		{.attnum = 2,.kind = SIFT_CELL_F8,.cell = {.f = 2.5}},
		{.attnum = 3,.kind = SIFT_CELL_STR,.cell = {.s = "column delta",.slen = 12}},
		{.attnum = 4,.kind = SIFT_CELL_INT,.cell = {.isnull = true},.key_absent = true},
	};

	for (int n = 1; n <= 4; n++)
	{
		uint32		len = sift_col_delta_encode(rec, sizeof(rec), &t, 1000 + n, (CommandId) n, 0, cols, n);
		char		name[16];

		snprintf(name, sizeof(name), "delta-%d", n);
		fz_emit(dir, name, 2, 0, rec, len);
	}
	gen_batch(dir, cols, "batch", 1);
	gen_batch(dir, cols + 1, "batch-str", 3);
}

static void
gen_scope(const char *dir)
{
	SiftScopeCubeAcc *acc = palloc0(sizeof(SiftScopeCubeAcc));
	SiftTimeStride s[3] = {{1, 5}, {6, 9}, {-4, 2}};
	const SiftTimeStride *strides[2] = {s, s + 2};
	const uint32 nstrides[2] = {2, 1};
	StringInfoData out;

	acc->row_count = 12;
	acc->time_min = -3;
	acc->time_max = 1 << 20;
	acc->has_time = true;
	initStringInfo(&out);
	sift_scube_write(&out, acc);
	fz_emit(dir, "scube", 3, 0, out.data, out.len);
	initStringInfo(&out);
	sift_tstride_write(&out, 2, nstrides, strides);
	fz_emit(dir, "tstride-0", 3, 1, out.data, out.len);
	fz_emit(dir, "tstride-1", 3, 2, out.data, out.len);
}

int
LLVMFuzzerInitialize(int *argc, char ***argv)
{
	const char *dir = getenv("FZ_GEN");

	setup();
	if (dir)
	{
		mkdir(dir, 0755);
		gen_granules(dir, 0);
		gen_dv(dir);
		gen_delta(dir);
		gen_scope(dir);
		f2sec_gen(dir, MODE_PART);
		gen_granules(dir, MODE_LEVELS);
		_exit(0);
	}
	return 0;
}
