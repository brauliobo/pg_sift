/*
 * col/granule/wire_safety.c - the readers of the wire of a part on bytes a torn write or a crafted file made: the FSST filter of col/granule/filter.c on coded lengths the
 * range of the length codec does not bound, constant and boolean chunks shorter than their values, selections of rows that wrap 32 bits, the sections a join of parts copies
 * and the dictionaries of a part that declare more strings than they hold. Each is corrupt data, raised before a byte past it is read (every body is an allocation of exactly
 * its length: AddressSanitizer sees a read past it) and before an allocation its declared counts ask for; the arithmetic of dates, padding and alignment stays in range for
 * UndefinedBehaviorSanitizer, and a promoted chunk is written on a pool thread without a palloc.
 */
#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "col/granule/filter.c"
#include "col/granule/part/join.c"
#include "col/granule/part/read.c"
#include "col/f2/tid/hash.c"
#include "core/civil.h"
#include "core/span.h"
#include "test/common/pgshim.h"
#include "test/common/check.h"

#define GATHER_RUN	16				/* the shortest run of rows col/codec/get.c reads as one range */

static FormData_pg_class rel_form = {.relkind = RELKIND_INDEX};
static RelationData fake_rel = {.rd_rel = &rel_form};

const char *
sift_index_ident(Relation index)
{
	return "wire_safety_idx";
}

/* The one section the stand-ins of the part reader hold: tag, bytes and length */
static uint16 sec_tag;
static const void *sec_data;
static uint64 sec_len;

const SiftSecDirEntry *
sift_part_section(const SiftPart *part, uint16 tag)
{
	static SiftSecDirEntry se;

	if (tag != sec_tag)
		return NULL;
	se = (SiftSecDirEntry) {.tag = tag,.len = sec_len};
	return &se;
}

void *
sift_part_read_section(Relation rel, const SiftPart *part, uint16 tag, uint64 *len)
{
	void	   *out;

	if (tag != sec_tag)
		return NULL;
	out = palloc(Max(sec_len, 1));
	memcpy(out, sec_data, sec_len);
	*len = sec_len;
	return out;
}

void
sift_part_read_section_bytes(Relation rel, const SiftPart *part, const SiftSecDirEntry *sec, uint64 off, uint64 len, void *dst)
{
	if (!sift_range_within(off, len, sec->len))
		SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "A read past section 0x%04x.", sec->tag);
	memcpy(dst, (const char *) sec_data + off, len);
}

static void
hold_section(uint16 tag, const void *data, uint64 len)
{
	sec_tag = tag;
	sec_data = data;
	sec_len = len;
}

/* Whether fn(arg) raised corrupt data: of a chunk, or of a segment of the index */
static bool
corrupt(void (*fn) (void *), void *arg)
{
	return !pgshim_try(fn, arg) && (pgshim_sqlstate == ERRCODE_DATA_CORRUPTED || pgshim_sqlstate == ERRCODE_INDEX_CORRUPTED);
}

/* ---- P0-1: coded lengths the [min, max] of the length codec says nothing of ---- */

static void
test_fsst_spoofed_lens_minmax(void)
{
	uint8	   *coded = malloc(1);
	int64		clen[2] = {0, 5};
	uint32		off[3] = {0, 0, 0};
	SiftFsstChunk f = {.coded = coded,.coded_bytes = 0,.clen = clen,.off = off};
	const uint64 probe[1] = {3},
				first[1] = {1};
	const uint8 enc[3] = {'a', 'b', 'c'};
	uint64		dense[1] = {0};

	SIFT_CHECKF(!fsst_rows(&f, enc, 3, 3, 2, probe, dense, NULL, 0) && dense[0] == 0, "a string shorter or longer than the needle matched it: %llx",
				(unsigned long long) dense[0]);
	SIFT_CHECKF(!fsst_rows(&f, enc, 3, PG_INT64_MAX, 1, first, dense, (const uint8 *) "x", 1) && dense[0] == 0, "a prefix matched a string shorter than its code");
	free(coded);
}

/* ---- P0-2: constant and boolean chunks shorter than their values ---- */

typedef struct Dense
{
	SiftChunk	c;
	SiftCfiltPred cp;
	uint64		dense[DENSE_WORDS];
} Dense;

static void
dense_of(void *arg)
{
	Dense	   *d = arg;

	(void) numeric_dense(&d->cp, &d->c, NULL, d->c.nnonnull, d->dense);
}

static void
test_numeric_dense_truncated_const_and_bool(void)
{
	Dense		d = {0};
	char	   *body = malloc(7);

	d.c = (SiftChunk) {.enc = SIFT_CENC_INT_CONST,.body = body,.body_len = 7,.nrows = 1,.nnonnull = 1};
	SIFT_CHECKF(corrupt(dense_of, &d), "a constant of 7 bytes: %s", pgshim_errmsg);
	d.c = (SiftChunk) {.enc = SIFT_CENC_BOOL_BITS,.body = body,.body_len = 7,.nrows = 64,.nnonnull = 64};
	SIFT_CHECKF(corrupt(dense_of, &d), "64 booleans in 7 bytes: %s", pgshim_errmsg);
	free(body);
}

/* ---- P0-3: a selection whose run of rows wraps 32 bits ---- */

typedef struct Sel
{
	const SiftCc *cc;
	const uint32 *idx;
	uint32		m;
	int64	   *out;
} Sel;

static void
decode_sel(void *arg)
{
	Sel		   *s = arg;

	sift_cc_decode_sel(s->cc, s->idx, s->m, s->out);
}

static void
test_cc_decode_sel_u32_wrap(void)
{
	enum
	{
		NROWS = 4000,
		M = 2 + GATHER_RUN
	};
	int64	   *keys = palloc(NROWS * sizeof(int64));
	int64		out[M + SIFT_COL_PAD / 8];
	uint32		idx[M] = {5, UINT32_MAX};
	StringInfoData blob;
	SiftCcPolicy pol;
	SiftCc	   *cc;
	Sel			s = {.idx = idx,.m = M,.out = out};

	for (int i = 0; i < NROWS; i++)
		keys[i] = (int64) ((uint64) i * 2654435761u % 100003);
	for (int i = 2; i < M; i++)
		idx[i] = (uint32) (i - 2);
	sift_cc_policy_default(&pol);
	initStringInfo(&blob);
	sift_cc_encode(&blob, SIFT_CC_INT, keys, NROWS, NULL, &pol, NULL);
	s.cc = cc = sift_cc_open(CurrentMemoryContext, (const uint8 *) blob.data, blob.len, true);
	SIFT_CHECKF(corrupt(decode_sel, &s), "rows %u, 0..%d are read as one run: %s", UINT32_MAX, GATHER_RUN - 1, pgshim_errmsg);
	idx[1] = NROWS;
	SIFT_CHECKF(corrupt(decode_sel, &s), "a run that starts past the chunk: %s", pgshim_errmsg);
	sift_cc_close(cc);
	pfree(blob.data);
	pfree(keys);
}

/* ---- P0-4: selections of values a chunk does not hold ---- */

typedef struct ChunkSel
{
	SiftChunk	c;
	uint32		idx[1];
	int			k0,
				k1;
} ChunkSel;

static void
f8_sel(void *arg)
{
	ChunkSel   *s = arg;
	double		out[1];

	sift_chunk_f8_sel(&s->c, s->idx, 1, out);
}

static void
ints_sel(void *arg)
{
	ChunkSel   *s = arg;
	int64		out[1];

	sift_chunk_ints_sel(&s->c, s->idx, 1, out);
}

static void
ints_range(void *arg)
{
	ChunkSel   *s = arg;
	int64		out[4];

	sift_chunk_ints(&s->c, s->k0, s->k1, out);
}

static void
test_chunk_sel_oob_and_u32max(void)
{
	char	   *body = calloc(1, 4 * sizeof(double));
	ChunkSel	s = {.c = {.enc = SIFT_CENC_FLOAT_RAW,.body = body,.body_len = 4 * sizeof(double),.nrows = 4,.nnonnull = 4}};

	s.idx[0] = 4;
	SIFT_CHECKF(corrupt(f8_sel, &s), "value 4 of 4: %s", pgshim_errmsg);
	s.idx[0] = UINT32_MAX;
	SIFT_CHECKF(corrupt(f8_sel, &s), "value %u of 4: %s", UINT32_MAX, pgshim_errmsg);
	s.c.enc = SIFT_CENC_ALL_NULL;
	s.k0 = -1;
	s.k1 = 0;
	SIFT_CHECKF(corrupt(ints_range, &s), "values [-1, 0): %s", pgshim_errmsg);
	s.k0 = 3;
	s.k1 = 1;
	SIFT_CHECKF(corrupt(ints_range, &s), "values [3, 1): %s", pgshim_errmsg);
	s.idx[0] = INT32_MAX;
	SIFT_CHECKF(corrupt(ints_sel, &s), "value %d of 4 selected: %s", INT32_MAX, pgshim_errmsg);
	free(body);
}

/* ---- P0-8, P0-9: the sections of a part a join copies, its address hash directory and its dictionaries ---- */

typedef struct PartCase
{
	SiftPart	part;
	uint16		tag;
	uint64		need;
	SiftDictsEntry e;
} PartCase;

static void
join_one(void *arg)
{
	PartCase   *k = arg;

	(void) join_section(&fake_rel, &k->part, k->tag, k->need);
}

static void
join_strides(void *arg)
{
	PartCase   *k = arg;

	(void) join_tstride(&fake_rel, &k->part);
}

static void
hash_header(void *arg)
{
	PartCase   *k = arg;

	(void) sift_tid_hash_read_header(&fake_rel, &k->part, sift_part_section(&k->part, SEC_TID_HASH), 1);
}

static void
str_dict(void *arg)
{
	PartCase   *k = arg;
	SiftPartDict d = {0};

	read_str_dict(&fake_rel, &k->part, CurrentMemoryContext, &k->e, &d);
}

static void
test_tid_hash_and_part_join_truncated_sections(void)
{
	PartCase	k = {.part = {.hdr = {.ngranules = 4,.ncols = 2}}};
	uint32		tix[3] = {0};
	SiftTStrideHeader th = {.ngranules = 4,.total_strides = 0};
	uint64		strides[4] = {0};
	uint32		blob[2] = {8, 1};

	hold_section(SEC_TID_INDEX, tix, sizeof(tix));
	k.tag = SEC_TID_INDEX;
	k.need = 4 * sizeof(SiftTidIndexEntry);
	SIFT_CHECKF(corrupt(join_one, &k), "a tid index of %zu bytes for 4 granules: %s", sizeof(tix), pgshim_errmsg);
	k.tag = SEC_ZONES;
	SIFT_CHECKF(corrupt(join_one, &k), "a part without zones: %s", pgshim_errmsg);
	hold_section(SEC_GRANULE_TSTRIDE, &th, sizeof(th) - 1);
	SIFT_CHECKF(corrupt(join_strides, &k), "a stride index shorter than its header: %s", pgshim_errmsg);
	th.total_strides = 1;
	memcpy(strides, &th, sizeof(th));
	hold_section(SEC_GRANULE_TSTRIDE, strides, sizeof(strides));
	SIFT_CHECKF(corrupt(join_strides, &k), "a stride index that is not the size of its granules: %s", pgshim_errmsg);
	hold_section(SEC_TID_OFFSETS, tix, sizeof(tix));
	SIFT_CHECKF(corrupt(hash_header, &k), "a part with no address hash directory: %s", pgshim_errmsg);
	hold_section(SEC_DICTS, blob, sizeof(blob));
	k.e = (SiftDictsEntry) {.nchunks = SIFT_DICT_PACK_NC(SIFT_DICT_KIND_STR, 1),.n = PG_UINT32_MAX,.len = sizeof(blob)};
	SIFT_CHECKF(corrupt(str_dict, &k), "a dictionary of %u strings in %zu bytes: %s", PG_UINT32_MAX, sizeof(blob), pgshim_errmsg);
}

/* ---- P1-2, P1-4, P1-5: dates at the ends of their range, aligned reads, and a promoted chunk written on a pool thread ---- */

typedef struct Promo
{
	SiftArena  *arena;
	SiftColIn	col;
	bool		ok;
	SiftErr		err;
} Promo;

static bool
put_promo_scoped(Promo *p)
{
	StringInfoData s;
	SiftChunkRef ref = {0};
	SiftChunkOpts opt = {0};

	SIFT_ARENA_TRY(p->arena, &p->err);
	sift_sb_init(&s);
	p->ok = sift_chunk_put_promo(&s, &p->col, 128, 128, &ref, &opt) && (ref.enc & SIFT_CENC_STR_PROMO);
	SIFT_ARENA_END;
}

static void
put_promo_worker(void *arg, int worker)
{
	Promo	   *p = arg;

	SIFT_CHECKF(put_promo_scoped(p), "a promoted chunk on a pool thread: %s", p->err.msg);
}

static void
test_ubsan_wire_boundaries(void)
{
	static const SiftColPromo pm = {.kind = SIFT_PROMO_INT64,.orig_tag = SIFT_COLTAG_UNKNOWN};
	static char text[128][8];
	static const char *strs[128];
	static uint32 lens[128];
	uint64		words[3] = {0};
	int64		floored;
	const void *read;
	Promo		p = {.arena = sift_arena_create(CurrentMemoryContext, 1 << 20)};

	for (int64 z = PG_INT32_MIN; z <= PG_INT32_MAX; z += 104729)
	{
		int64		y;
		int			m,
					d;

		sift_civil_from_days(z, &y, &m, &d);
		SIFT_CHECKF(sift_days_from_civil(y, m, d) == z, "day %lld is %lld-%d-%d and back", (long long) z, (long long) y, m, d);
	}
	SIFT_CHECKF(pg_mul_s64_overflow(sift_floor_div(PG_INT64_MIN + 1, 86400000000), 86400000000, &floored), "the floored day of the least timestamp is past 64 bits");
	SIFT_CHECKF(sift_align8(0) == 0 && sift_align8(1) == 8 && sift_align8(UINT64_MAX - 7) == UINT64_MAX - 7, "8-byte padding");
	SIFT_CHECKF(!sift_span_try_aligned_array(sift_span_make(words, sizeof(words)), 1, 2, sizeof(uint32), sizeof(uint32), &read), "an array of words read at an odd byte");
	SIFT_CHECKF(sift_span_try_aligned_array(sift_span_make(words, sizeof(words)), 4, 2, sizeof(uint32), sizeof(uint32), &read), "an array of words read at a word");
	for (int i = 0; i < 128; i++)
	{
		lens[i] = (uint32) snprintf(text[i], sizeof(text[i]), "%d", i * 37);
		strs[i] = text[i];
	}
	p.col = (SiftColIn) {.kind = SIFT_CELL_STR,.s = strs,.slen = lens,.astext = true,.promo = &pm};
	unit_run_workers(1, put_promo_worker, &p);
	SIFT_CHECKF(p.ok, "the integers are held as integers");
}

int
main(void)
{
	test_fsst_spoofed_lens_minmax();
	test_numeric_dense_truncated_const_and_bool();
	test_cc_decode_sel_u32_wrap();
	test_chunk_sel_oob_and_u32max();
	test_tid_hash_and_part_join_truncated_sections();
	test_ubsan_wire_boundaries();
	return sift_check_summary();
}
