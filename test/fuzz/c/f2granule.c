/*
 * f2granule.c - fuzz target for the decoders of Format 2 that read stored bytes without a buffer (docs/SAFETY.md, test/fuzz/README.md).
 * One input = one mode byte + a 4-byte argument + the bytes of one stored object:
 *
 *   0  granule record        sift_granule_open, then every column of the fixture part through the backend path (chunk length, tags, dense values)
 *                            and through the worker path (the _a entrypoints on an arena); arg picks the fixture granule whose part dictionaries it reads
 *   1  deletion vector       sift_dvd_deserialize, with the header made to name the part and the stream checksummed, so that the granules are read
 *   2  column delta record   sift_col_delta_rec_check and every column, or sift_col_delta_batch_check for a batch record
 *   3  scope cube sections   sift_scube_read (arg 0) or sift_tstride_read of granule arg (arg > 0) of SEC_GRANULE_TSTRIDE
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
#include "col/f2/del/delvec.h"
#include "col/f2/del/delvec_delta.h"
#include "col/f2/rowbuf/rowbuf.h"
#include "col/granule/a.h"
#include "col/granule/tstride.h"
#include "core/par/arena.h"
#include "table/f2/col_delta/batch_enc.h"
#include "table/f2/col_delta/col_delta.h"
#include "shim.h"
#include "../unit/col/granule/fixture.h"

#define NMODES		4
#define GRANULES	FX_CFGS
#define CAP_VALUES	(2 * SIFT_GRANULE_ROWS)
#define MAX_DV_GRANULES 4096
#define ARENA_BYTES	((size_t) 4 << 20)
#define PART_GEN	7
#define DV_GEN		11

static GranuleFixture *fx;
static SiftArena *arena;

typedef struct Job
{
	uint8	   *p;
	uint32		len;
	uint32		arg;
} Job;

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

static void
granule_run(void *a)
{
	Job		   *j = a;
	const FxGranule *tmpl = &fx->g[j->arg % fx->ngranules];
	SiftGranuleView v = sift_granule_open(granule_fixture_rel(), (const char *) j->p, j->len, NULL);

	v.dicts = tmpl->view.dicts;
	v.dict_rel = tmpl->view.dict_rel;
	v.dict_part = tmpl->view.dict_part;
	v.load_dict = tmpl->view.load_dict;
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
		(void) sift_col_delta_batch_check(j->p, j->len, &summary);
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

static void (*const runs[NMODES]) (void *) = {granule_run, dv_run, delta_run, scope_run};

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
	(void) fz_try(runs[mode], &j);
	free(j.p);
	pgshim_reset();
	return 0;
}

static void
emit(const char *dir, const char *name, int mode, uint32 arg, const void *p, size_t len)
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
gen_granules(const char *dir)
{
	for (int g = 0; g < fx->ngranules; g++)
	{
		char		name[32];

		snprintf(name, sizeof(name), "granule-%d", g);
		emit(dir, name, 0, (uint32) g, fx->g[g].rec, fx->g[g].len);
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
		emit(dir, name, 1, (uint32) k << 8 | 1, bytes, len);
	}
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
		emit(dir, name, 2, 0, rec, len);
	}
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
	emit(dir, "scube", 3, 0, out.data, out.len);
	initStringInfo(&out);
	sift_tstride_write(&out, 2, nstrides, strides);
	emit(dir, "tstride-0", 3, 1, out.data, out.len);
	emit(dir, "tstride-1", 3, 2, out.data, out.len);
}

int
LLVMFuzzerInitialize(int *argc, char ***argv)
{
	const char *dir = getenv("FZ_GEN");

	setup();
	if (dir)
	{
		mkdir(dir, 0755);
		gen_granules(dir);
		gen_dv(dir);
		gen_delta(dir);
		gen_scope(dir);
		_exit(0);
	}
	return 0;
}
