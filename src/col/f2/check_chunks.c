/*
 * col/f2/check_chunks.c - every chunk of a granule decoded whole for sift.check() (col/f2/check_int.h): the values as their encoding keeps them (integers, doubles, strings of every
 * kind, a part's dictionaries and tables of symbols), the lengths of arrays against their blocks and total, the rows of a key against their count, the exceptions against SEC_VARIANT_EXC,
 * the nulls, bounds and key flags against SEC_ZONES, and the wide values of a sift_table against their checksums.
 * check-memory: allow-allocs the values of one chunk, at most the elements of one granule
 */
#include "core/host.h"

#include <math.h>

#include "col/f2/check_int.h"
#include "col/granule/filter.h"
#include "col/granule/int.h"
#include "core/page_io.h"
#include "core/popcount.h"

#define CHUNK_CORRUPT(cc, g, c, ...) \
	SIFT_CORRUPT((cc)->rel, "Part %llu: column %d of granule %u: %s.", (unsigned long long) (cc)->part_gen, (c), (g), psprintf(__VA_ARGS__))

typedef enum ValClass
{
	VAL_NONE,
	VAL_INT,
	VAL_F8,
	VAL_STR
} ValClass;

/* The values a chunk decodes to: integers, doubles or strings (the others NULL) */
typedef struct Values
{
	int64	   *i;
	double	   *f;
} Values;

static ValClass
val_class(uint16 enc)
{
	switch (enc)
	{
		case SIFT_CENC_INT_FOR:
		case SIFT_CENC_INT_DELTA:
		case SIFT_CENC_INT_CONST:
		case SIFT_CENC_RLE:
		case SIFT_CENC_NUM64:
		case SIFT_CENC_BOOL_BITS:
		case SIFT_CENC_LIST_LEN:
		case SIFT_CENC_KEY_PRESENT:
		case SIFT_CENC_ALL_NULL:
			return VAL_INT;
		case SIFT_CENC_FLOAT_RAW:
		case SIFT_CENC_ALP:
		case SIFT_CENC_ALP_RD:
		case SIFT_CENC_FLOAT_BSS:
			return VAL_F8;
		case SIFT_CENC_STR_INLINE:
		case SIFT_CENC_STR_BLOCK:
		case SIFT_CENC_STR_FSST:
		case SIFT_CENC_DICT_CODE:
		case SIFT_CENC_STR_VIEW:
		case SIFT_CENC_UUID16:
		case SIFT_CENC_NUM128:
		case SIFT_CENC_INTERVAL16:
		case SIFT_CENC_FIXED16:
		case SIFT_CENC_STR_PROMO:
			return VAL_STR;
		default:
			return VAL_NONE;
	}
}

/* The coded lengths of a chunk of symbols add up to its coded bytes, its checkpoints are where they say, and its strings to the bytes its header records */
static void
check_fsst(const SiftChunkCheck *cc, uint32 g, int c, const SiftChunk *ck, const uint32 *len)
{
	SiftFsstChunk f;
	uint64		raw = 0;

	if (!sift_fsst_chunk_open(ck, &f))
		CHUNK_CORRUPT(cc, g, c, "the symbol table of its strings is damaged");
	sift_fsst_chunk_offsets(&f, ck->nnonnull);
	for (int k = SIFT_FSST_CHECKPOINT_ROWS; f.checkpoint != NULL && k < ck->nnonnull; k += SIFT_FSST_CHECKPOINT_ROWS)
		if (f.checkpoint[k / SIFT_FSST_CHECKPOINT_ROWS] != f.off[k])
			CHUNK_CORRUPT(cc, g, c, "the checkpoint of string %d is not where the coded lengths put it", k);
	for (int k = 0; k < ck->nnonnull; k++)
		raw += len[k];
	if (raw != f.raw_bytes)
		CHUNK_CORRUPT(cc, g, c, "its strings decode to %llu bytes and it records %u", (unsigned long long) raw, f.raw_bytes);
	sift_fsst_chunk_close(&f);
}

static Values
decode_values(const SiftChunkCheck *cc, uint32 g, int c, const SiftChunk *ck)
{
	const int	nn = ck->nnonnull;
	Values		out = {0};

	switch (val_class(ck->enc))
	{
		case VAL_INT:
			out.i = palloc((nn + SIFT_COL_PAD / 8) * sizeof(int64));
			sift_chunk_ints(ck, 0, nn, out.i);
			break;
		case VAL_F8:
			out.f = palloc((nn + SIFT_COL_PAD / 8) * sizeof(double));
			sift_chunk_f8(ck, 0, nn, out.f);
			break;
		case VAL_STR:
			{
				const char **p = palloc(Max(nn, 1) * sizeof(char *));
				uint32	   *len = palloc(Max(nn, 1) * sizeof(uint32));

				sift_chunk_strs(ck, 0, nn, p, len);
				if (ck->enc == SIFT_CENC_STR_FSST)
					check_fsst(cc, g, c, ck, len);
			}
			break;
		case VAL_NONE:
			CHUNK_CORRUPT(cc, g, c, "its encoding %u is none a column is kept in", ck->enc);
	}
	return out;
}

/* The lengths of the arrays add up to the elements of each block of 64 rows and to the total the chunk records */
static void
check_list_len(const SiftChunkCheck *cc, const SiftGranuleView *v, uint32 g, int c, const SiftChunk *ck)
{
	const uint64 nb = (uint64) (ck->nrows + 63) / 64 + 1;
	SiftArrayLayout l;
	uint32		hdr[2];

	if (ck->body_len < 8 + nb * sizeof(uint32))
		CHUNK_CORRUPT(cc, g, c, "its lengths of arrays are shorter than their blocks");
	memcpy(hdr, ck->body, sizeof(hdr));
	(void) sift_granule_array_layout(v, c, &l);
	if (hdr[0] != (uint32) ck->nrows || hdr[1] != l.n_elems || l.n_elems > SIFT_GRANULE_ROWS || memcmp(ck->body + 8, l.block_elem_off, nb * sizeof(uint32)) != 0)
		CHUNK_CORRUPT(cc, g, c, "the lengths of its arrays do not add up to the blocks and the total it records");
}

/* The rows of a key it lists say as many have the key as its header does */
static void
check_key_rows(const SiftChunkCheck *cc, uint32 g, int c, const SiftChunk *ck)
{
	const SiftKeyPresentHdr *h = ck->keyp;
	uint32		n = 0;

	if (h == NULL)
		return;
	if (h->mode == SIFT_KP_BITMAP)
	{
		const uint8 *bits = (const uint8 *) (h + 1);

		for (int b = 0; b < (ck->nrows + 7) / 8; b++)
			n += sift_pc64(bits[b]);
		if ((ck->nrows & 7) != 0 && (bits[ck->nrows / 8] >> (ck->nrows & 7)) != 0)
			CHUNK_CORRUPT(cc, g, c, "its rows of a key name a row past its %d", ck->nrows);
	}
	else
		n = h->mode == SIFT_KP_ARRAY16 ? h->count : (uint32) ck->nrows - h->count;
	if (n != h->npresent)
		CHUNK_CORRUPT(cc, g, c, "its rows of a key are %u and its header counts %u", n, h->npresent);
}

/* The exceptions SEC_VARIANT_EXC lists for the column of the granule, 0: none */
static uint32
listed_exceptions(const SiftChunkCheck *cc, uint32 g, int c)
{
	for (uint32 i = cc->exc_at; i < cc->nexc && cc->exc[i].granule == g; i++)
		if (cc->exc[i].col == c)
			return cc->exc[i].n_entries;
	return 0;
}

static void
check_exceptions(const SiftChunkCheck *cc, uint32 g, int c, const SiftChunk *ck)
{
	uint32		listed = listed_exceptions(cc, g, c),
				held = ck->exc != NULL ? ck->exc->n_entries : 0;

	if (listed != held || (held == 0) != ((ck->ref->flags & (SIFT_CHUNK_HAS_OVERFLOW | SIFT_CHUNK_HAS_KINDS)) == 0))
		CHUNK_CORRUPT(cc, g, c, "it holds %u exceptions and the part lists %u", held, listed);
}

static void
check_int_zone(const SiftChunkCheck *cc, uint32 g, int c, const SiftZone *z, const int64 *v, int nn)
{
	int64		lo = PG_INT64_MAX,
				hi = PG_INT64_MIN;

	for (int k = 0; k < nn; k++)
	{
		lo = Min(lo, v[k]);
		hi = Max(hi, v[k]);
	}
	if (nn > 0 ? (z->flags & SIFT_ZONE_NONE) || z->min != lo || z->max != hi : !(z->flags & SIFT_ZONE_NONE))
		CHUNK_CORRUPT(cc, g, c, "its zone is not the range of its values");
}

static void
check_f8_zone(const SiftChunkCheck *cc, uint32 g, int c, const SiftZone *z, const double *v, int nn)
{
	double		lo = 0,
				hi = 0;
	bool		any = false,
				nan = false,
				exact = true;

	for (int k = 0; k < nn; k++)
	{
		nan |= isnan(v[k]);
		exact &= sift_f8_exact_int(v[k]);
		if (isnan(v[k]))
			continue;
		lo = any ? Min(lo, v[k]) : v[k];
		hi = any ? Max(hi, v[k]) : v[k];
		any = true;
	}
	if ((nn > 0) != ((z->flags & SIFT_ZONE_FLOAT) != 0) || any == ((z->flags & SIFT_ZONE_NONE) != 0) || nan != ((z->flags & SIFT_ZONE_HAS_NAN) != 0) ||
		(any && (z->fmin != lo || z->fmax != hi)) || ((z->flags & SIFT_ZONE_ALL_INT_EXACT) && !exact))
		CHUNK_CORRUPT(cc, g, c, "its zone is not the range of its doubles");
}

/* The zone of the column: its nulls, its key flags, and the range of an integer or a double column */
static void
check_zone(const SiftChunkCheck *cc, uint32 g, int c, const SiftChunk *ck, const Values *v)
{
	const SiftZone *z = &cc->zones[(Size) c * cc->ngranules + g];
	const uint16 enc = ck->ref->enc;

	if (z->nnull != (uint32) (ck->nrows - ck->nnonnull))
		CHUNK_CORRUPT(cc, g, c, "its zone counts %u nulls and it holds %d", z->nnull, ck->nrows - ck->nnonnull);
	if (((z->flags & SIFT_ZONE_KEY_ALL_ABSENT) != 0) != ((enc & SIFT_ENC_KEY_ALL_ABSENT) != 0) ||
		((z->flags & SIFT_ZONE_KEY_ALL_PRESENT) != 0) != ((enc & SIFT_ENC_KEY_ALL_PRESENT) != 0))
		CHUNK_CORRUPT(cc, g, c, "its zone says another presence of its key than it does");
	if (z->flags & SIFT_ZONE_PROMO)
		return;
	if (cc->kinds[c] == SIFT_CELL_INT && v->i != NULL && ck->enc != SIFT_CENC_KEY_PRESENT)
		check_int_zone(cc, g, c, z, v->i, ck->nnonnull);
	else if (cc->kinds[c] == SIFT_CELL_F8 && (v->f != NULL || ck->enc == SIFT_CENC_ALL_NULL))
		check_f8_zone(cc, g, c, z, v->f, ck->nnonnull);
}

/* The wide values of a column of a sift_table read back from their extents: their checksum, their length, their compression */
static void
check_wide(const SiftChunkCheck *cc, const SiftGranuleView *v, int c, int nvals)
{
	uint8	   *tag = palloc(Max(nvals, 1));
	SiftExcReader er = {0};

	sift_granule_tags(v, c, tag);
	for (int r = 0; r < nvals; r++)
		if (tag[r] == SIFT_COLTAG_WIDE_BLOB)
		{
			uint32		len;
			const char *ref = sift_granule_exc_payload_in(v, c, r, &er, &len);

			CHECK_FOR_INTERRUPTS();
			pfree(DatumGetPointer(cc->read_wide(cc->rel, ref, len, InvalidOid, -1, CurrentMemoryContext)));
		}
	sift_exc_reader_close(&er);
}

static void
check_column(SiftChunkCheck *cc, const SiftGranuleView *v, uint32 g, int c)
{
	SiftChunk	ck;
	Values		vals;

	sift_chunk_open(v, c + 1, &ck);
	vals = decode_values(cc, g, c, &ck);
	if (ck.enc == SIFT_CENC_LIST_LEN)
		check_list_len(cc, v, g, c, &ck);
	check_key_rows(cc, g, c, &ck);
	check_exceptions(cc, g, c, &ck);
	if (cc->zones != NULL)
		check_zone(cc, g, c, &ck, &vals);
	if (cc->read_wide != NULL && ck.exc != NULL && !(ck.ref->flags & SIFT_CHUNK_ELEMS))
		check_wide(cc, v, c, ck.nrows);
	sift_chunk_close(&ck);
}

/* The value of row of a column of the key as the marks encode it */
static SiftKeyVal
key_val(const SiftGranuleView *v, int col, SiftCellKind kind, uint16 row)
{
	SiftKeyVal	kv = {0};
	const char *p;

	switch (kind)
	{
		case SIFT_CELL_INT:
			sift_granule_point_ints(v, col, &row, 1, &kv.i, &kv.isnull);
			break;
		case SIFT_CELL_F8:
			sift_granule_point_f8(v, col, &row, 1, &kv.f, &kv.isnull);
			break;
		default:
			kv.isnull = !sift_granule_point_str(v, col, row, &p, &kv.len);
			kv.p = (const uint8 *) p;
	}
	return kv;
}

/* The mark of a row of the granule: the encoding of its key, cut to the stride of the marks */
static void
row_mark(const SiftChunkCheck *cc, const SiftGranuleView *v, uint16 row, uint8 *out)
{
	SiftKeyVal	kv[SIFT_KEY_COLS_MAX];
	bool		cut = false;

	for (int k = 0; k < cc->km_spec.ncols; k++)
	{
		kv[k] = key_val(v, cc->sort_cols[k], cc->kinds[cc->sort_cols[k]], row);
		if (!sift_key_val_encodable(&cc->km_spec.cols[k], &kv[k]))
			SIFT_CORRUPT(cc->rel, "Part %llu: row %u of a granule holds a value of key column %d its kind cannot have.", (unsigned long long) cc->part_gen, row, k);
	}
	(void) sift_key_enc_tuple(&cc->km_spec, kv, cc->km_spec.ncols, out, &cut);
}

static void
check_marks(const SiftChunkCheck *cc, const SiftGranuleView *v, uint32 g)
{
	uint8		lo[SIFT_KEY_BYTES_MAX],
				hi[SIFT_KEY_BYTES_MAX];

	if (!cc->has_marks || v->hdr->nrows == 0)
		return;
	row_mark(cc, v, 0, lo);
	row_mark(cc, v, v->hdr->nrows - 1, hi);
	if (memcmp(lo, sift_key_marks_lo(&cc->marks, g), cc->marks.key_bytes) != 0 ||
		(cc->marks.has_hi && memcmp(hi, sift_key_marks_hi(&cc->marks, g), cc->marks.key_bytes) != 0))
		SIFT_CORRUPT(cc->rel, "Part %llu: the key marks of granule %u are not the keys of its first and its last row.", (unsigned long long) cc->part_gen, g);
}

void
sift_f2_check_chunks(SiftChunkCheck *cc, const SiftGranuleView *v, uint32 g)
{
	if (cc->tid_ends != NULL && cc->tid_ends[g] != sift_granule_tid_end(v->rec))
		SIFT_CORRUPT(cc->rel, "Part %llu: the addresses of granule %u end at byte %u and SEC_TID_OFFSETS says %u.", (unsigned long long) cc->part_gen, g,
					 sift_granule_tid_end(v->rec), cc->tid_ends[g]);
	check_marks(cc, v, g);
	while (cc->exc_at < cc->nexc && cc->exc[cc->exc_at].granule < g)
		cc->exc_at++;
	for (int c = 0; c + 1 < v->hdr->nchunks; c++)
	{
		MemoryContext old = MemoryContextSwitchTo(cc->col_cx);

		check_column(cc, v, g, c);
		MemoryContextSwitchTo(old);
		MemoryContextReset(cc->col_cx);
	}
}
