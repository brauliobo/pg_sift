#ifndef SIFT_COL_F1_PORTABLE_H
#define SIFT_COL_F1_PORTABLE_H
extern void (*const sift_vtbl_f1_host[])(void);
extern void (*const sift_vtbl_f1_host_pg[])(void);
extern void (*const sift_vtbl_f1_host_pg_testing[])(void);
extern void (*const sift_vtbl_table_gquant[])(void);
extern void (*const sift_vtbl_table_host[])(void);
#include "core/host.h"
#include "core/sift.h"
#include "col/col.h"
#include "col/hll.h"
#define SIFT_SCAN_KINDS		2
extern void (*sift_cenc_scan_hook) (int leaf, int kind, const SiftCcScanSum *chosen, const SiftCcScanSum *kept);
#define DICT_LOOKUP		2
#define DICT_BLOCKS		3
#define DICT_BLOCK		64			/* strings in a block of the blocks forms: the unit of compression and of a read in place; 32 compress a dictionary of 20,000 titles 13% worse than the compact form, 64 as well */
#define DICT_BLOCK_RAW_MAX	(DICT_BLOCK * (SIFT_COL_DICT_MAX_ENTRY + 1))	/* the most bytes of a block before compression: a length and the string of each */
#define DICT_BLOCK_HEAD		4			/* u8 algorithm (0: raw, else SIFT_CC_ALG_*), u8 0, u16 raw bytes */
#define sift_cdict_serialize ((void (*)(SiftCDict *d, const SiftCcPolicy *pol, uint32 form, StringInfo out)) sift_vtbl_table_host[0])
#define sift_rs_cdict_parse ((SiftCDict *(*)(MemoryContext mcxt, const void *data, Size len, Size *used, SiftErrBuf *err)) sift_vtbl_table_host[12])
static inline SiftCDict *
sift_cdict_parse(MemoryContext mcxt, const void *data, Size len, Size *used)
{
	SiftErrBuf	eb = {0};
	SiftCDict  *d = sift_rs_cdict_parse(mcxt, data, len, used, &eb);
	if (d == NULL && eb.status == SIFT_STATUS_ERR_UNSUPPORTED)
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("%s", eb.msg), errhint("%s", eb.hint)));
	return d;
}
typedef struct SiftCVals
{
	uint32		n;				/* values: rows, or the elements of all rows for a child leaf */
	uint32		cap;
	int64	   *key;
	uint64	   *nulls;			/* NULL until the first NULL; bit set = NULL; capacity cap bits */
	uint64	   *ovf;			/* NULL until the first overflow value; bit set = overflow (also set in nulls) */
	uint8	   *otag;			/* NULL until the first slot with a tag: its SIFT_COLTAG_* (an overflow value's type, a kind, 0 elsewhere), cap bytes */
	uint32	   *eoff;			/* GROUP leaves: element offset of each row, nrows + 1 entries */
	uint32	   *voff;			/* n + 1 entries once a value was added */
	char	   *vb;
	Size		vcap;
	uint64		str_bytes;		/* STR leaves: total non-null string bytes in this batch */
	bool		str_long;		/* STR leaves: some value exceeds SIFT_COL_DICT_MAX_ENTRY (encoded inline) */
	bool		noted;			/* the leaf went past the unit's byte budget and the NOTICE was raised for this batch */
} SiftCVals;
typedef struct SiftColImage SiftColImage;
typedef struct SiftColBatch
{
	MemoryContext mcxt;
	const SiftColSchema *schema;
	uint32		sb;
	uint32		nrows;
	uint32		rowcap;
	SiftKey    *keys;			/* ascending, all in superblock sb (a keyed batch: any blocks, sb is the sequence number of the unit) */
	bool		keyed;			/* a key-cut unit: the rows are those of a range of the declared order key, whatever their pages */
	bool		unsorted;		/* the rows are in any order (the window of the cut of a key-cut merge, col/f1/order/order.c): not a unit to encode */
	bool		hasver;			/* xmin and cmin are set for every row (0 = frozen); false: every row is frozen and the arrays mean nothing */
	uint32	   *xmin;			/* [rowcap]: the transaction that inserted the row of a sift_table group (docs/COL-TAM.md section 7) */
	uint32	   *cmin;
	SiftCVals  *col;			/* [ncols] */
	SiftCDict **dict;			/* [ncols]: batch dictionary of each STR leaf, NULL for the others */
	SiftColImage *image;		/* the batch of a write buffer kept by a backend: what a scan made of it, NULL until one does */
	uint64	   *dead;			/* a kept batch of the write buffer: bit r set = the record of row r was flagged dead since the batch was made (the row is not read, sift_cbatch_dead) */
	uint32		deadrows;		/* the rows dead covers, a multiple of 64; the rows after it are not dead */
	uint32		ndead;
} SiftColBatch;
#define sift_cbatch_create ((SiftColBatch *(*)(MemoryContext mcxt, const SiftColSchema *schema)) sift_vtbl_f1_host[1])
#define sift_cbatch_reset ((void (*)(SiftColBatch *b, uint32 sb)) sift_vtbl_f1_host[3])
typedef struct SiftColRowRef
{
	const SiftColBatch *b;
	uint32		row;
} SiftColRowRef;
#define sift_rs_cfound_put ((SiftStatus (*)(SiftColBatch *view, int leaf, const SiftColValue *v, SiftErrBuf *err)) sift_vtbl_f1_host[37])
#define sift_rs_cbatch_add_ver ((SiftStatus (*)(SiftColBatch *b, const SiftColRow *row, uint32 xmin, uint32 cmin, SiftErrBuf *err)) sift_vtbl_f1_host[27])
#define sift_rs_cbatch_add_scoped_rows ((SiftStatus (*)(SiftColBatch *dst, const SiftColRowRef *ref, Size stride, uint32 n, int scope_leaf, int64 scope_key, const bool *kept, SiftErrBuf *err)) sift_vtbl_f1_host[26])
#define sift_rs_cbatch_merge ((SiftStatus (*)(SiftColBatch *dst, SiftColBatch *const *src, int nsrc, SiftErrBuf *err)) sift_vtbl_f1_host[28])
#define sift_cbatch_mark_dead ((void (*)(SiftColBatch *b, const SiftKey *keys, int n)) sift_vtbl_f1_host[2])
#define sift_cbatch_row ((void (*)(const SiftColBatch *b, uint32 r, SiftColRow *row)) sift_vtbl_f1_host[4])
#define sift_cbatch_row_free ((void (*)(SiftColRow *row)) sift_vtbl_f1_host[5])
#define sift_cbatch_value ((void (*)(const SiftColBatch *b, int col, uint32 slot, SiftColValue *v)) sift_vtbl_f1_host[7])
#define SIFT_COLZ_NOSUM		0x1		/* the integer sum overflowed int64 */
#define SIFT_COLZ_NAN		0x2		/* a float chunk holds a NaN */
#define SIFT_COLZ_CONST		0x4		/* every non-NULL value equal */
#define SIFT_COLZ_OVERFLOW	0x8		/* some value overflowed: the zone does not describe it */
#define SIFT_COLZ_INLINE	0x10	/* STR leaf stored inline (SIFT_COLENC_ISTR): min and max are the prefix keys of the smallest and largest value, set is all ones */
#define SIFT_COLZ_JNULL		0x20	/* some NULL slot is a JSON null: a cast of it raises before PostgreSQL 18. Set only where the chunk has kinds, informational: the zone's other fields do not depend on it */
typedef struct SiftCZone
{
	int64		min;
	int64		max;
	int64		sum_i;
	double		sum_f;
	uint32		nnull;
	uint32		nvals;
	uint32		flags;
	uint32		pad;
	uint64		set[4];			/* STR leaves: bit (code & 255) set for every code present */
} SiftCZone;
#define SIFT_COLC_TAGS		0x4		/* minor 4, only with OVF: after the overflow bitmap one nibble (SIFT_COLTAG_*) per set overflow bit, in slot order, padded to 8 bytes */
#define SIFT_COLC_KINDS		0x8		/* minor 4: after the tags a word whose low byte has bit t set for each tag t that has a bitmap, then those bitmaps (n bits, padded to 8 bytes) in tag order: the slots that do not overflow with a type their leaf does not say (JSON null in a NULL slot, the number or boolean in an astext leaf) */
#define SIFT_COLENC_CONST	0
#define SIFT_COLENC_PACK	2
#define SIFT_COLENC_CC		4		/* the payload is one blob of the chunk codec: bits and base are 0 */
#define SIFT_COLENC_STRS	5		/* VAR leaves: the payload is the codec's list of n strings (the NULL slots are empty strings); bits and base are 0 */
#define SIFT_COLENC_ISTR	6		/* STR leaves, inline: the same payload as STRS, the unit has no dictionary codes for this leaf */
typedef struct SiftCChunk
{
	uint8		enc;
	uint8		bits;
	uint8		flags;
	uint32		n;
	int64		base;
	const uint64 *nulls;		/* NULL without SIFT_COLC_NULLS */
	const uint64 *ovf;			/* NULL without SIFT_COLC_OVF */
	const uint8 *tags;			/* NULL without SIFT_COLC_TAGS: the nibbles, low nibble first */
	uint8		kmask;			/* SIFT_COLC_KINDS: bit t set when kind[t] is there */
	const uint64 *kind[8];		/* [SIFT_COLTAG_*] the slots of that kind, NULL when none */
	const uint8 *payload;
	uint32		paylen;
} SiftCChunk;
#define sift_cchunk_ovf_tag ((uint8 (*)(const SiftCChunk *c, uint32 slot)) sift_vtbl_f1_host[8])
#define sift_cchunk_tags ((bool (*)(const SiftCChunk *c, uint8 *dst)) sift_vtbl_f1_host[11])
#define sift_cchunk_tag_bits ((void (*)(const SiftCChunk *c, uint8 tag, uint64 *bits)) sift_vtbl_f1_host[10])
#define sift_cchunk_parse ((bool (*)(const uint8 *p, uint32 len, SiftCChunk *c)) sift_vtbl_f1_host[9])
static inline void
sift_f1_enc_raise(SiftStatus st, const SiftErrBuf *eb)
{
	if (st == SIFT_STATUS_OK)
		return;
	if (st == SIFT_STATUS_ERR_UNSUPPORTED || st == SIFT_STATUS_ERR_LIMIT || st == SIFT_STATUS_ERR_OOM)
	{
		int			code = st == SIFT_STATUS_ERR_UNSUPPORTED ? ERRCODE_FEATURE_NOT_SUPPORTED :
						   st == SIFT_STATUS_ERR_LIMIT ? ERRCODE_PROGRAM_LIMIT_EXCEEDED : ERRCODE_OUT_OF_MEMORY;
		const char *fb = st == SIFT_STATUS_ERR_UNSUPPORTED ? "unsupported column encoding" :
						 st == SIFT_STATUS_ERR_LIMIT ? "column limit exceeded" : "out of memory";
		ereport(ERROR, (errcode(code),
						errmsg("%s", eb->msg[0] ? eb->msg : fb),
						(st != SIFT_STATUS_ERR_OOM && eb->hint[0]) ? errhint("%s", eb->hint) : 0));
	}
	SIFT_DAMAGE_DATA(NULL, errmsg("%s", eb->msg[0] ? eb->msg : "invalid column data"));
}
#define sift_rs_cchunk_decode ((SiftStatus (*)(const SiftCChunk *c, int64 *dst, SiftErrBuf *err)) sift_vtbl_f1_host[29])
#define sift_rs_cchunk_decode_codes ((SiftStatus (*)(const SiftCChunk *c, uint32 ndict, uint32 *dst, SiftErrBuf *err)) sift_vtbl_f1_host[30])
#define sift_rs_cchunk_strs ((SiftStatus (*)(const SiftCChunk *c, MemoryContext mcxt, uint32 **off, char **bytes, SiftErrBuf *err)) sift_vtbl_f1_host[33])
#define sift_rs_cchunk_decode_sel ((SiftStatus (*)(const SiftCChunk *c, const uint32 *idx, uint32 m, int64 *dst, SiftErrBuf *err)) sift_vtbl_f1_host[31])
#define sift_rs_cchunk_istr_codes ((SiftStatus (*)(const SiftCChunk *c, MemoryContext mcxt, const uint32 *idx, uint32 m, SiftCDict **dict, SiftCChunk *out, bool *hit_out, SiftErrBuf *err)) sift_vtbl_f1_host[32])
static inline void
sift_cchunk_decode(const SiftCChunk *c, int64 *dst)
{
	SiftErrBuf	eb = {0};
	sift_f1_enc_raise(sift_rs_cchunk_decode(c, dst, &eb), &eb);
}
static inline void
sift_cchunk_decode_codes(const SiftCChunk *c, uint32 ndict, uint32 *dst)
{
	SiftErrBuf	eb = {0};
	sift_f1_enc_raise(sift_rs_cchunk_decode_codes(c, ndict, dst, &eb), &eb);
}
#define sift_rs_ccodes_below ((SiftStatus (*)(const uint32 *codes, uint32 n, uint32 limit, SiftErrBuf *err)) sift_vtbl_f1_host[36])
static inline void
sift_cbatch_add_ver(SiftColBatch *b, const SiftColRow *row, uint32 xmin, uint32 cmin)
{
	SiftErrBuf	eb = {0};
	sift_f1_enc_raise(sift_rs_cbatch_add_ver(b, row, xmin, cmin, &eb), &eb);
}
static inline void
sift_cbatch_add(SiftColBatch *b, const SiftColRow *row)
{
	sift_cbatch_add_ver(b, row, 0, 0);
}
static inline void
sift_cbatch_add_scoped_rows(SiftColBatch *dst, const SiftColRowRef *ref, Size stride, uint32 n, int scope_leaf, int64 scope_key, const bool *kept)
{
	SiftErrBuf	eb = {0};
	sift_f1_enc_raise(sift_rs_cbatch_add_scoped_rows(dst, ref, stride, n, scope_leaf, scope_key, kept, &eb), &eb);
}
static inline void
sift_cbatch_add_from(SiftColBatch *dst, const SiftColBatch *src, uint32 r)
{
	SiftColRowRef ref = {src, r};
	sift_cbatch_add_scoped_rows(dst, &ref, sizeof(ref), 1, -1, 0, NULL);
}
static inline void
sift_cchunk_strs(const SiftCChunk *c, MemoryContext mcxt, uint32 **off, char **bytes)
{
	SiftErrBuf	eb = {0};
	sift_f1_enc_raise(sift_rs_cchunk_strs(c, mcxt, off, bytes, &eb), &eb);
}
static inline void
sift_cchunk_decode_sel(const SiftCChunk *c, const uint32 *idx, uint32 m, int64 *dst)
{
	SiftErrBuf	eb = {0};
	sift_f1_enc_raise(sift_rs_cchunk_decode_sel(c, idx, m, dst, &eb), &eb);
}
#define sift_rs_cchunk_strs_length ((SiftStatus (*)(const SiftCChunk *c, uint32 lo, uint32 hi, uint64 *bits, SiftErrBuf *err)) sift_vtbl_f1_host[34])
#define sift_ctest_zone ((bool (*)(const SiftCTest *t, const SiftCZone *z)) sift_vtbl_f1_host[15])
#define sift_rs_ctest_run ((SiftStatus (*)(const SiftCTest *t, const SiftCChunk *c, uint64 *bits, SiftErrBuf *err)) sift_vtbl_f1_host[38])
static inline void
sift_ctest_run(const SiftCTest *t, const SiftCChunk *c, uint64 *bits)
{
	SiftErrBuf	eb = {0};
	sift_f1_enc_raise(sift_rs_ctest_run(t, c, bits, &eb), &eb);
}
#define sift_rs_cunit_encode ((SiftStatus (*)(const SiftColBatch *b, uint32 *const *dictmap, const bool *inl, const SiftCcPolicy *pol, bool tags, bool tabfirst, const bool *absent, StringInfo out, Size *start, SiftCZone *zones, SiftErrBuf *err)) sift_vtbl_f1_host[41])
static inline void
sift_cunit_encode(const SiftColBatch *b, uint32 *const *dictmap, const bool *inl, const SiftCcPolicy *pol, bool tags, bool tabfirst, const bool *absent, StringInfo out,
				  Size *start, SiftCZone *zones)
{
	SiftErrBuf	eb = {0};
	sift_f1_enc_raise(sift_rs_cunit_encode(b, dictmap, inl, pol, tags, tabfirst, absent, out, start, zones, &eb), &eb);
	enlargeStringInfo(out, SIFT_COL_PAD);
	memset(out->data + out->len, 0, SIFT_COL_PAD);
}
#define sift_cbatch_str_inline ((bool (*)(const SiftColBatch *b, int col, SiftCDict *seg, Size maxbytes)) sift_vtbl_f1_host[6])
typedef struct SiftCUnitView
{
	const uint8 *rec;
	uint32		len;
	const SiftColSchema *schema;
	uint32		nrows;
	uint32		npages;
	uint64		pagemask[SIFT_PAGEMASK_WORDS];
	uint8		page[SIFT_SB_PAGES];	/* page within the superblock of the p-th page of the unit: the set bits of pagemask, in order */
	bool		keyed;			/* explicit TIDs: blocks[p] is the heap block of the p-th page, koff[r] the offset of row r (pagemask, page, maxoff, sparse unused) */
	const BlockNumber *blocks;	/* [npages] ascending; NULL until sift_cunit_keyed_load (a scan that needs no TID never decodes the directory) */
	uint16	   *koff;			/* [nrows]: the offsets of the rows of the pages whose kdone is set (keyed_page_offsets) */
	bool	   *kdone;			/* [npages] */
	const uint8 *koff_bits;		/* the packed offsets of all rows, and the bytes from there to the end of the record */
	uint64		koff_left;
	const uint8 *kdir;			/* the packed directory (keyed) */
	uint32		kwidths;		/* bit widths of the block distances, the rows of a page and the offsets */
	uint32		kblk0;			/* the first block */
	uint32		kblk1;			/* the last block */
	uint32		kbody_at;		/* with the table first (column format minor 34) the arrays of the directory follow the chunk table, at kbody_at to kbody_end; 0: they follow the head */
	uint32		kbody_end;
	bool		kbody_here;		/* the bytes of the record up to kbody_end are present, else sift_cunit_keyed_load reads them by fill */
	void		(*fill)(void *seg, uint32 u, uint32 off, uint32 len);	/* reads the bytes [off, off + len) of the record of unit u of seg into place (a unit read by its head) */
	void	   *fill_seg;
	uint32		fill_u;
	const uint32 *rowstart;		/* npages + 1 (unaligned access is avoided by the parser copying when needed) */
	const uint16 *maxoff;
	const uint8 *sparse;
	const uint32 *chunk_off;
	const uint32 *chunk_len;
} SiftCUnitView;
_Static_assert(SIFT_SB_PAGES <= 256, "SiftCUnitView.page holds page numbers in a byte");
#define sift_cunit_parse ((bool (*)(const uint8 *rec, uint32 len, const SiftColSchema *schema, SiftCUnitView *v)) sift_vtbl_f1_host[17])
#define sift_cunit_head_need ((uint32 (*)(const uint8 *rec, uint32 avail, uint32 len, int ncols)) sift_vtbl_f1_host[16])
static inline void
sift_cunit_keyed_corrupt(void)
{
	SIFT_DAMAGE_DATA(NULL, errmsg("invalid column unit: the TID directory of a key-cut unit does not decode"));
}
static inline void
sift_cunit_keyed_ensure_body(const SiftCUnitView *cv)
{
	SiftCUnitView *v = (SiftCUnitView *) cv;
	if (v->keyed && v->kbody_at != 0 && !v->kbody_here)
	{
		SIFT_INVARIANT(v->fill != NULL, "sift_col: the directory of a key-cut unit is not read");
		v->fill(v->fill_seg, v->fill_u, v->kbody_at, v->kbody_end - v->kbody_at);
		v->kbody_here = true;
	}
}
#define sift_rs_cunit_keyed_load ((SiftStatus (*)(const SiftCUnitView *v, SiftErrBuf *err)) sift_vtbl_f1_host[42])
static inline void
sift_cunit_keyed_load(const SiftCUnitView *v)
{
	SiftErrBuf	eb = {0};
	if (!v->keyed || v->blocks != NULL)
		return;
	sift_cunit_keyed_ensure_body(v);
	sift_f1_enc_raise(sift_rs_cunit_keyed_load(v, &eb), &eb);
}
typedef struct SiftCKeyedWalk
{
	const uint8 *dp;			/* the packed block distances, the rows a page holds less one, and the offsets of the rows */
	const uint8 *cp;
	const uint8 *op;
	uint64		dleft;			/* the bytes from each to the end of the record */
	uint64		cleft;
	uint64		oleft;
	uint32		bwd;
	uint32		bwc;
	uint32		bwo;
	uint64		dbit;			/* where the next page's distance and row count are, in bits from dp and cp */
	uint64		cbit;
	uint32		q;				/* the next page */
	uint32		np;
	uint32		nrows;
	uint32		row;			/* the first row of the next page */
	BlockNumber blk;
	BlockNumber last;
} SiftCKeyedWalk;
#define sift_rs_cunit_keyed_walk_begin ((SiftStatus (*)(const SiftCUnitView *v, SiftCKeyedWalk *w, SiftErrBuf *err)) sift_vtbl_f1_host[44])
#define sift_rs_cunit_keyed_walk_batch ((SiftStatus (*)(SiftCKeyedWalk *w, BlockNumber *blk, uint32 *row, uint32 *cnt, uint32 *n_out, SiftErrBuf *err)) sift_vtbl_f1_host[43])
#define sift_rs_cunit_keyed_walk_end ((SiftStatus (*)(const SiftCKeyedWalk *w, SiftErrBuf *err)) sift_vtbl_f1_host[45])
static inline void
sift_cunit_keyed_walk_end(const SiftCKeyedWalk *w)
{
	SiftErrBuf	eb = {0};
	sift_f1_enc_raise(sift_rs_cunit_keyed_walk_end(w, &eb), &eb);
}
static inline uint32
sift_ckeyed_get(const uint8 *p, uint64 avail, uint64 bitpos, uint32 bits)
{
	uint64		w = 0;
	if ((bitpos >> 3) + 8 <= avail)
		memcpy(&w, p + (bitpos >> 3), sizeof(w));
	else
		for (uint64 b = bitpos >> 3, k = 0; b < avail; b++, k++)
			w |= (uint64) p[b] << (8 * k);
	return (uint32) ((w >> (bitpos & 7)) & ((UINT64CONST(1) << bits) - 1));
}
#define SIFT_CKEYED_BATCH	64
static inline void
sift_cunit_keyed_walk_offs(const SiftCKeyedWalk *w, uint32 row, uint32 n, uint16 *offs)
{
	uint32		prev = 0;
	for (uint32 k = 0; k < n; k++)
	{
		uint32		o = sift_ckeyed_get(w->op, w->oleft, (uint64) (row + k) * w->bwo, w->bwo);
		if (o >= MaxHeapTuplesPerPage || (k > 0 && o <= prev))
			sift_cunit_keyed_corrupt();
		offs[k] = (uint16) (o + 1);
		prev = o;
	}
}
#define SIFT_COL_UNIT_HEAD		2048
#define sift_cunit_parse_head ((bool (*)(const uint8 *rec, uint32 avail, uint32 len, const SiftColSchema *schema, SiftCUnitView *v)) sift_vtbl_f1_host[18])
#define sift_rs_cunit_chunk ((SiftStatus (*)(const SiftCUnitView *v, int col, SiftCChunk *c, bool *present_out, SiftErrBuf *err)) sift_vtbl_f1_host[39])
static inline bool
sift_cunit_chunk(const SiftCUnitView *v, int col, SiftCChunk *c)
{
	SiftErrBuf	eb = {0};
	bool		present = false;
	sift_f1_enc_raise(sift_rs_cunit_chunk(v, col, c, &present, &eb), &eb);
	return present;
}
#define sift_rs_cunit_keys ((SiftStatus (*)(const SiftCUnitView *v, uint32 sb, SiftKey *keys, SiftErrBuf *err)) sift_vtbl_f1_host[46])
static inline void
sift_cunit_keys(const SiftCUnitView *v, uint32 sb, SiftKey *keys)
{
	SiftErrBuf	eb = {0};
	sift_cunit_keyed_ensure_body(v);
	sift_f1_enc_raise(sift_rs_cunit_keys(v, sb, keys, &eb), &eb);
}
typedef struct SiftAddrIdx SiftAddrIdx;
#define sift_addr_idx_make ((SiftAddrIdx *(*)(const SiftKey *keys, uint32 n)) sift_vtbl_f1_host[0])
#define sift_rs_cunit_page_block ((SiftStatus (*)(const SiftCUnitView *v, uint32 sb, uint32 p, BlockNumber *blk_out, SiftErrBuf *err)) sift_vtbl_f1_host[47])
#define sift_rs_cunit_page_offmask ((SiftStatus (*)(const SiftCUnitView *v, uint32 p, uint64 *offmask, SiftErrBuf *err)) sift_vtbl_f1_host[48])
#define sift_rs_cunit_row_page ((SiftStatus (*)(const SiftCUnitView *v, uint32 row, uint32 *page_out, SiftErrBuf *err)) sift_vtbl_f1_host[49])
#define sift_rs_cchunk_zone ((SiftStatus (*)(const SiftCChunk *c, SiftColStore store, SiftCZone *z, SiftErrBuf *err)) sift_vtbl_f1_host[35])
static inline BlockNumber
sift_cunit_page_block(const SiftCUnitView *v, uint32 sb, uint32 p)
{
	SiftErrBuf	eb = {0};
	BlockNumber blk = 0;
	sift_cunit_keyed_ensure_body(v);
	sift_f1_enc_raise(sift_rs_cunit_page_block(v, sb, p, &blk, &eb), &eb);
	return blk;
}
static inline void
sift_cunit_page_offmask(const SiftCUnitView *v, uint32 p, uint64 *offmask)
{
	SiftErrBuf	eb = {0};
	sift_cunit_keyed_ensure_body(v);
	sift_f1_enc_raise(sift_rs_cunit_page_offmask(v, p, offmask, &eb), &eb);
}
static inline uint32
sift_cunit_row_page(const SiftCUnitView *v, uint32 row)
{
	SiftErrBuf	eb = {0};
	uint32		pg = 0;
	sift_cunit_keyed_ensure_body(v);
	sift_f1_enc_raise(sift_rs_cunit_row_page(v, row, &pg, &eb), &eb);
	return pg;
}
#define sift_rs_cunit_decode ((SiftStatus (*)(const SiftCUnitView *v, uint32 sb, SiftCDict *const *dicts, const uint64 *live, const uint32 *rows, uint32 m, const bool *want, SiftColBatch *dst, SiftErrBuf *err)) sift_vtbl_f1_host[40])
static inline void
sift_cunit_decode(const SiftCUnitView *v, uint32 sb, SiftCDict *const *dicts, const uint64 *live, const bool *want, SiftColBatch *dst)
{
	SiftErrBuf	eb = {0};
	sift_cunit_keyed_ensure_body(v);
	sift_f1_enc_raise(sift_rs_cunit_decode(v, sb, dicts, live, NULL, 0, want, dst, &eb), &eb);
}
static inline void
sift_cchunk_zone(const SiftCChunk *c, SiftColStore store, SiftCZone *z)
{
	SiftErrBuf	eb = {0};
	sift_f1_enc_raise(sift_rs_cchunk_zone(c, store, z, &eb), &eb);
}
typedef __int128 SiftCI128 __attribute__((aligned(8)));
#define SIFT_PAGG_MAX_DIMS		16			/* dimensions of the top level's cube */
#define SIFT_PAGG_MAX_RDIMS		6			/* dimensions of one rollup */
#define SIFT_PAGG_MAX_ROLLUPS	8			/* rollups of an option: one per list */
#define SIFT_PAGG_ROLLUP_TUPLES	4096		/* the most tuples of a rollup in a unit (explicit rollup(...)); the default takes at most a 32nd of the unit's elements, at least 64 */
#define SIFT_PAGG_MAX_MEAS		8
#define SIFT_KTAB_MEAS			2			/* measures a key table keeps besides the rows (col/f1/ffi.h) */
#define SIFT_PAGG_DEF_GROUPS	256			/* default: a dim with more groups in a unit has no histogram in that unit */
#define SIFT_PAGG_CAL_GROUPS	1024		/* the cells of a calendar dim in a unit: 2.8 years of days, 85 of months */
#define SIFT_PAGG_CUBE_GROUPS	4096		/* explicit cube(...): the same bound */
typedef struct SiftCPaggDim
{
	int16		leaf;
	uint8		nmeas;
	bool		cal;					/* leaf is a date or timestamp leaf and the dim groups it by calendar cells: each unit stores the finest grain (SIFT_CAL_*) that fits, the key of a cell being its first day */
	uint8		grain;					/* cal: 0, the writer chooses the grain; else exactly this grain (a stored dim, which the verify recomputes) */
	bool		no_minmax;				/* the spec asks for min and max, this dim holds none: a table's calendar cells, which the byte budget of the calendar dims fits only without them */
	int16		meas[SIFT_PAGG_MAX_MEAS];
} SiftCPaggDim;
typedef struct SiftCPaggRollup
{
	int16		list;					/* the GROUP leaf; -1: the rows of the unit (column format minor 8), dims and measures are top-level leaves */
	uint8		ndims;
	int16		dim[SIFT_PAGG_MAX_RDIMS];
	uint8		nmeas;
	int16		meas[SIFT_PAGG_MAX_MEAS];
} SiftCPaggRollup;
typedef struct SiftCPaggSpec
{
	bool		lean;					/* an overlay: written without point directories, whose arrays span the rows of the whole index and cost more than its rows */
	bool		unordered;				/* a small overlay (maint_set_unordered) of an index whose arrays are the choice of the build (gorderauto): written without them either */
	bool		off;					/* no cube (the exact leaf sums are still written: they cost 40 bytes per integer leaf and unit) */
	bool		fixed;					/* cube(...): exactly these dims and measures, no byte budget */
	bool		rfixed;					/* rollup(...): exactly these dims (all or none per unit), no byte budget */
	char	   *skipped;				/* the leaves a rollup option names that no rollup holds, with why ("a" (not a low-cardinality leaf), ...): the build says them; NULL when none */
	bool		measlen;				/* the rollups are written with the length of each measure (column format minor 36) */
	bool		cal_all;				/* every date and timestamp leaf was asked for (calendar_columns = 'all', or its default): the ones past the dimension cap have no calendar dim (sift_cpagg_cal_missing) */
	bool		table;					/* the default of a sift_table (table/seg.c): no exception cubes, which its source does not read, and runs only where they fit the share of the unit that key lists take */
	bool		key_table;				/* the segments keep a key table of each leaf of set (option key_table, column format minor 22; col/f1/ffi.h) */
	bool		minmax;					/* every group of the cube also holds the minimum and maximum of each integer measure (column format minor 7) */
	bool		set[SIFT_COL_MAX_COLS];	/* the leaves that keep their keys in every unit (option key_columns, column format minors 10 and 15; col/f1/ffi.h) */
	uint8		ktn[SIFT_COL_MAX_COLS];		/* the key leaves that get a key table and their measures: how many, which (sift_ktab_spec, for the planner; the writer chooses the same) */
	int16		ktm[SIFT_COL_MAX_COLS][SIFT_KTAB_MEAS];
	bool		keyauto;				/* key_columns is the choice of the build ('auto: a, b'): a leaf keeps only a key list or a bitmap, within the share of the unit, never a filter */
	uint16		super;					/* units per superunit summary (column format minor 12); 0: none */
	uint32		cal_groups;				/* the most cells of a calendar dim (0: SIFT_PAGG_CAL_GROUPS) */
	bool		dsets[SIFT_COL_MAX_COLS];	/* the 32-bit integer dims whose id sets by calendar month the key groups of a scope index keep (col/f1/preagg/dsets.c) */
	bool		lookup[SIFT_COL_MAX_COLS];	/* the leaves whose dictionary of many strings is written to be searched in place (option dict_lookup, column format minor 14); the others have the compact form */
	bool		dict_hash;				/* a sift_col index: a dictionary of many strings written in blocks also keeps the hash of its strings (option dict_lookup other than off, column format minor 25) */
	uint8		lookup_pct;				/* a sift_table: the orders of the dictionaries together take at most this percent of the segment's chunks (the leaves of lookup); 0: no cap */
	bool		pres[SIFT_COL_MAX_COLS];	/* the leaves of set that can keep every distinct key of a unit as a bitmap or a list (column format minor 15; col/f1/ffi.h) */
	bool		run[SIFT_COL_MAX_COLS];	/* the leaves that get a sorted run in every unit (option order_columns, column format minor 13; col/f1/portable.h) */
	bool		hll[SIFT_COL_MAX_COLS];	/* the leaves that keep a HyperLogLog sketch of their values in every unit (option hll_columns, column format minor 20; col/hll.h) */
	bool		gorder[SIFT_COL_MAX_COLS];	/* the leaves that get a global order block in the segment (column format minor 21; col/f1/gorder/gorder.h) */
	uint32		gorder_coll[SIFT_COL_MAX_COLS];	/* ... of a text leaf: the collation its strings are ranked by (the column's) */
	uint8		glayout[SIFT_COL_MAX_COLS];	/* the layout of the global order of each leaf (option order_layout, SIFT_CGORD_OL_*; col/f1/gorder/gorder.h) */
	bool		gorderauto;				/* order_array_columns is the choice of the build ('auto: a, b'): the leaves of it get their sorted run too */
	int			gorder_group;	/* ... sorted by the leaf (this - 1) first (option order_array_group): the rows with no value of it are not in the block; 0: none */
	bool		gorder_group_auto;	/* order_array_group is the choice of the build ('auto: g'): every block of a date, timestamp or integer array is grouped and keeps its plain order beside it */
	bool		gorder_only[SIFT_COL_MAX_COLS];	/* ... and these arrays keep only the ends of the plain order beside the second order ('auto: g, a, b': a time column the units are cut by or that follows the heap order, whose range the zones of the units answer but not an ORDER BY .. LIMIT across the cut) */
	bool		gorder_listed;		/* ... 'auto: g, a, b; c, d': only the arrays named (a, b: beside the ends of their plain order; c, d: beside the whole of it) are grouped, the others keep the plain order alone; without the ';' every array is grouped */
	bool		gorder_with[SIFT_COL_MAX_COLS];
	bool		absent[SIFT_COL_MAX_COLS];	/* the leaves a family of segments keeps no values of (the scope segments of a scope with cols(..), col/scope/ffi.h): no chunk, summary, directory or order in any unit; their zones say all NULL */
	bool		count[SIFT_COL_MAX_COLS];	/* the text leaves whose dictionary of many strings also stores the rows of each string (option count_columns, column format minor 24; col/f1/seg_write/seg_write.c) */
	bool		point_tid[SIFT_COL_MAX_COLS];	/* ... and, of these or others, those whose directory lists heap addresses (option point_tid_columns, column format minor 16) */
	int			ndims;
	SiftCPaggDim dim[SIFT_PAGG_MAX_DIMS];	/* top level only */
	int			nrollups;
	SiftCPaggRollup rollup[SIFT_PAGG_MAX_ROLLUPS];
	uint32		max_groups;
	uint32		permille;				/* default: of the unit's bytes; 0 = no budget */
	uint32		minmax_groups;			/* a dim with more groups than this holds no minimum and maximum, whatever minmax says (0: every dim does): the table of the members of a key group costs ten bytes less a group and measure */
	uint8		dim_rows;				/* a dim has a histogram in a unit only when each of its groups stands for this many rows or more on average; 0: any number of groups up to the cap */
} SiftCPaggSpec;
#define SIFT_SUPER_MAX_FAN		256
#define SIFT_SUPER_DEFAULT_FAN	16			/* the default of the reloption superunit: +1.0% of the index, a whole-table aggregate 4 to 7 times faster, and the groups stay small enough for a range to cut few of them */
typedef struct SiftCSuperLeaf
{
	int64		min;					/* key domain, of the units that hold a value; 0 when none does */
	int64		max;
	uint32		nnull;
	uint32		nvals;
	uint64		sum_lo;
	uint64		sum_hi;
	uint64		sumsq_lo;				/* 0 with SIFT_CAGG_SUMSQ_OVF */
	uint64		sumsq_hi;
	uint32		flags;					/* SIFT_CAGG_SUMSQ_OVF | SIFT_SUPER_LEAF_OK; 0: the leaf has no summary in this group */
	uint32		zflags;					/* SIFT_COLZ_CONST: one value in all the group */
} SiftCSuperLeaf;
StaticAssertDecl(sizeof(SiftCSuperLeaf) == 64, "a superunit leaf record is 64 bytes");
typedef struct SiftCHistDim SiftCHistDim;
#include "core/cpu.h"
#define SIFT_GQ_MB		32			/* entries of a mini-block */
#define sift_gq_encode ((uint32 (*)(const int64 *key, uint32 m, uint32 q, StringInfo out)) sift_vtbl_table_gquant[1])
typedef bool (*SiftGqDecode) (const uint8 *b, uint32 len, uint32 m, int64 first, int64 *kmin, uint32 *sh);
#define sift_gq_decode_for ((SiftGqDecode (*)(SiftSimdLevel level)) sift_vtbl_table_gquant[0])
#define sift_gq_kmax ((int64 (*)(int64 kmin, uint32 sh)) sift_vtbl_table_gquant[2])
#define SIFT_ESET_ROWS		16384		/* the entries a set holds in memory before it writes a run (256 kB) */
#define sift_cver_encode ((void (*)(const uint32 *v, uint32 n, StringInfo out)) sift_vtbl_f1_host[20])
#define sift_cver_decode ((bool (*)(const uint8 *p, Size len, uint32 n, uint32 *out)) sift_vtbl_f1_host[19])
typedef struct SiftCRun
{
	uint8		kind;
	uint8		width;			/* bytes of an entry: 1, 2 or 4 (ORD only) */
	uint32		n;				/* rows of the unit */
	uint32		nvals;			/* rows with a value: the first entries, then nnull NULL rows ascending, then the rows that overflowed ascending */
	uint32		nnull;
	uint8		heads;			/* H: the unit also stores its first and last H keys of the run with the heap addresses of their rows (0: none) */
} SiftCRun;
#include "core/f1/page.h"
#ifndef SIFT_COL_GORDER_H
#define SIFT_COL_GORDER_H
#include "core/limits.h"
#include "core/sift.h"
#define SIFT_CGORD_STR_MAX	256		/* bytes of the buffer for a string of a text block (SIFT_COL_DICT_MAX_ENTRY + 1) */
#define SIFT_GORD_PIN_MAX	16		/* the values of a group a scan reads at once: the elements of an IN list, or the equalities of a conjunction (a scan with more reads the plain order or the units) */
#define SIFT_CGORD_MEM_ROWS	16384		/* rows of the write buffers a scan sorts for the order of a text key under a locale, at least (sift_col_gorder_open) */
#define SIFT_CGORD_MEM_MAX	2097152		/* rows the scan sorts in memory for an order, those of the write buffers and of the segments without an order block, past which it reads units: the memory of their order (about 64 bytes a row), not the time of it */
#define SIFT_CGORD_FREE_MAX	65536		/* ... of which those of the segments without an order block, for a key of numbers or times: a backend makes their order once and keeps it while the segments are the same (160 to 320 instructions a row for the first scan, nothing for the next), and the cheapest read of the units a top-N falls back to is 6.9 M instructions of 1 and of 5 million rows (a top-N by key; an OFFSET, a range and an IN list cost 14 to 48 M), so more rows than this lose to the units in every class; a text key costs about 10 times as much a row (strings of a dictionary compared by the collation) */
#define SIFT_CGORD_MEM_CAP(locale_text, rows)	((locale_text) ? Max(SIFT_CGORD_MEM_ROWS, 8 * (uint64) (rows)) : (uint64) sift_limit(gord_mem_rows, SIFT_CGORD_MEM_MAX))
#define SIFT_CGORD_FREE_CAP(text)	((uint64) sift_limit(gord_free_rows, SIFT_CGORD_FREE_MAX) >> ((text) ? 4 : 0))
typedef struct SiftCGOrdBuf SiftCGOrdBuf;
typedef struct SiftCGOrdWant SiftCGOrdWant;
typedef struct SiftCGOrdCuts SiftCGOrdCuts;
typedef int (*SiftCStrCmp) (const char *a, uint32 la, const char *b, uint32 lb, uint32 collid);
extern SiftCStrCmp sift_cgord_strcmp;
#define sift_cgord_str_order ((int (*)(const char *a, uint32 la, const char *b, uint32 lb, uint32 collid)) sift_vtbl_table_host[3])
#ifdef SIFT_TESTING
extern int64 sift_col_gorder_decoded;	/* the entries of order array chunks decoded (sift._test_gorder_decoded) */
extern int64 sift_col_gorder_answered;	/* the ORDER BY .. LIMIT scans the order array answered (sift._test_gorder_answered) */
extern bool sift_test_col_gorder_noskip;	/* sift.test_col_gorder_noskip: an OFFSET walks the entries it throws away (sift_gord_skip takes none) */
#endif
#endif
#include "core/f1/page.h"
typedef struct SiftColSBRef
{
	uint32		id;
	uint32		nrows;
	uint64		off;			/* of the unit record in the UNITS section, 8-byte aligned */
	uint64		rank_base;		/* liveness rank of the unit's first row */
	uint32		len;
	uint32		pad;
} SiftColSBRef;
typedef void (*SiftColFirstUnitFn) (void *arg, const SiftColBatch *b);
typedef struct SiftColFill
{
	void		(*batch) (struct SiftColFill *f, SiftColBatch *view);			/* fills the found flags of the rows of the view */
	SiftConnStamp (*stamp) (const struct SiftColFill *f, int i);			/* the stamp connection i was filled under (lineage 0: none) */
	int			(*scope_journals) (const struct SiftColFill *f, int scope);	/* the stamps of a scope (1, or 3 for one of two paths); NULL: a fill of connections only, no scopes */
	SiftConnStamp (*scope_stamp) (const struct SiftColFill *f, int scope, int journal);	/* the stamp of journal j of the scope */
	void		(*end) (struct SiftColFill *f);									/* the owner is done with it (sift_conn_fill_end) */
} SiftColFill;
#define SIFT_COL_CUT_MAX 4	/* the leaves of a key_cut (or a scope's cut) at most */
struct SiftColSegment;
typedef struct SiftColDvUnit
{
	uint32		ndead;
	const uint64 *bits;
} SiftColDvUnit;
typedef struct SiftColDv
{
	const SiftColDvUnit *(*unit) (struct SiftColDv *dv, const struct SiftColSegment *seg, uint32 u);	/* NULL: no record of the snapshot ends a row of the unit */
} SiftColDv;
typedef struct SiftColSegment
{
	SiftColDv  *dv;				/* the records of the scan that opened the segment, NULL for the others */
	Relation	index;
	SiftSegEntry entry;
	SiftSegHeaderData *hdr;		/* copy of the header page */
	SiftStreamReader sr;
	MemoryContext mcxt;
	const SiftColSchema *schema;
	uint32		nsb;			/* units */
	const SiftColSBRef *sbdir;
	void	   *priv;			/* zone arrays, dictionaries, liveness: loaded on demand */
	int			nconn;			/* connections of the schema (col/f1/conn/conn.h) and the stamp of each (lineage 0: the segment holds no value of the parent for it) */
	SiftConnStamp conn[SIFT_CONN_MAX_CONNECTIONS];
	int			nscope;			/* scopes of the schema (col/scope/ffi.h) and the stamps of each, one for each journal of the scope (lineage 0: none): the snapshot of the relations the segment's entries were expanded under */
	SiftConnStamp scope[SIFT_SCOPE_MAX][SIFT_SCOPE_JOURNALS];
	int			scope_journals[SIFT_SCOPE_MAX];	/* the stamps the segment holds for each scope: 1, or one for each journal of a scope of two paths */
	int			ncut;			/* the leaves the units of a segment cut by a key (SIFT_SEG_BYKEY) are in the order of, most significant first; 0: none recorded (a segment written before SIFT_SEG_CUTREC, or not cut by a key) */
	int			cut[SIFT_COL_CUT_MAX];
} SiftColSegment;
#define sift_cseg_open ((SiftColSegment *(*)(Relation index, const SiftSegEntry *entry, MemoryContext mcxt)) sift_vtbl_f1_host_pg[28])
#define sift_cseg_close ((void (*)(SiftColSegment *seg)) sift_vtbl_f1_host_pg[25])		/* releases buffers only */
#define sift_cseg_dir_units ((uint64 (*)(const SiftDirSnapshot *dir)) sift_vtbl_f1_host_pg[26])
extern SiftDirSnapshot *sift_col_dir_read(Relation index, bool scope);
extern SiftDirSnapshot *sift_col_dir_read_segs(Relation index, bool scope);
extern void sift_col_dir_read_families(Relation index, SiftDirSnapshot **entity, SiftDirSnapshot **scope);
#define sift_cseg_units_len ((uint64 (*)(const SiftColSegment *seg)) sift_vtbl_f1_host_pg[29])
extern void sift_cseg_zone(SiftColSegment *seg, int col, uint32 u, SiftCZone *z);
#define sift_cseg_mirror_for ((const void *(*)(const SiftColSegment *seg, uint32 nextents, uint32 *len)) sift_vtbl_f1_host_pg[27])
typedef struct SiftCSbSpan SiftCSbSpan;
#define sift_cseg_verify_super ((void (*)(SiftColSegment *seg)) sift_vtbl_f1_host_pg[31])
#ifdef SIFT_TESTING
extern uint64 sift_test_seg_flip_at;
extern uint8 sift_test_seg_flip_mask;
#endif
extern void sift_cseg_probe_init(void);
extern bool sift_cseg_dirty(SiftColSegment *seg, uint32 u);
extern uint32 sift_cseg_live_dead(SiftColSegment *seg, uint32 u, uint64 *live);
extern bool sift_cseg_net_has(SiftColSegment *seg, uint32 u, uint32 ndead);
extern bool sift_cseg_net_due(SiftColSegment *seg);
extern StringInfo sift_cseg_net_build(SiftColSegment *seg);
extern uint64 sift_col_net_write(SiftWriteTarget *wt, SiftColSegment *seg, const SiftSegEntry *entry, StringInfo net, int *nextents);
typedef bool (*SiftColFreezeFn) (void *arg, uint32 xmin, uint32 cmin);
extern void sift_cseg_decode_unit_leaves(SiftColSegment *seg, uint32 u, const bool *want, SiftColBatch *dst);
typedef bool (*SiftCsegDead) (const ItemPointerData *tid, void *arg);
typedef void (*SiftCsegFoundFn) (uint32 u, const uint32 *rows, const SiftKey *at, uint32 nrows, void *arg);
#define sift_cseg_verify ((uint64 (*)(SiftColSegment *seg)) sift_vtbl_f1_host_pg[30])
extern void sift_cdict_retire(Relation index, const SiftDirSnapshot *snap);
#ifdef SIFT_TESTING
typedef struct SiftTestDamage SiftTestDamage;
#define sift_test_cube_damage ((void (*)(const SiftColSchema *sc, const SiftCPaggSpec *spec, const uint8 *blob, uint32 len, const uint8 *eblob, uint32 elen, MemoryContext cx, SiftTestDamage *r)) sift_vtbl_f1_host_pg_testing[4])
#endif
static inline bool
sift_cseg_keyed(const SiftSegEntry *e)
{
	return (e->flags & SIFT_SEG_KEYED) != 0 || e->format == SIFT_COL_FORMAT_KEYED;
}
#ifdef SIFT_TESTING
extern int64 sift_test_cut_probes;	/* sift._test_col_cut_probes(): the segments whose units sift_colk_streams has checked in this backend */
extern bool sift_test_col_loose_inputs;	/* sift.test_col_loose_inputs: sift_colk_streams takes no keyed input as a stream */
extern bool sift_test_col_merge_eager;	/* sift.test_col_merge_eager: a merge of streams reads the first unit of every input before its first row, as before the inputs waited for their key range */
#endif
static inline uint32
sift_cseg_unit_sb(const SiftColSegment *seg, uint32 u)
{
	Assert(!sift_cseg_keyed(&seg->entry));
	return seg->sbdir[u].id;
}
#define ULL(x)			((unsigned long long) (x))
typedef struct LstLeaf
{
	double		nvals;
	double		nnull;
	double		sum;
	double		span;
	double		nzone;
	double		novf;
	int64		min;
	int64		max;
	uint64		sample_off;		/* from the start of the block, 0: no sample (a leaf that is not an integer scalar) */
	uint32		flags;
	uint32		pad;
} LstLeaf;
typedef struct LstHeader
{
	uint32		magic;
	uint32		ncols;
	uint32		nsb;
	uint32		nsample;		/* units sampled (sift_lst_nsample) */
	uint64		len;			/* the block: this header, ncols LstLeaf, the samples */
} LstHeader;
StaticAssertDecl(sizeof(LstLeaf) == 80 && sizeof(LstHeader) == 24, "the leaf statistics block is a file format");
typedef struct VersHeader
{
	uint32		magic;
	uint32		version;
	uint32		nsb;
	uint32		flags;
	uint32		min_xid;		/* of the unfrozen rows, in the order of the server's xids */
	uint32		max_xid;
	uint64		blob_bytes;
} VersHeader;
typedef struct VersUnit
{
	uint32		xmin_lo;
	uint32		xmin_hi;
	uint32		cmin_hi;
	uint32		flags;
	uint64		off;			/* of the vectors, from the end of the unit directory */
	uint32		xlen;			/* bytes of the xmin vector; the cmin vector follows */
	uint32		clen;
} VersUnit;
StaticAssertDecl(sizeof(VersHeader) == 32 && sizeof(VersUnit) == 32, "the version section is made of 32 byte records");
#define corrupt(seg, ...) SIFT_SEG_CORRUPT((seg)->index, (seg)->entry.gen, __VA_ARGS__)
typedef struct PaggHeader PaggHeader;
typedef struct SetsHeader
{
	uint32		magic;
	uint32		version;		/* 1 */
	uint32		nleaves;
	uint32		nsb;
} SetsHeader;
typedef struct SetsLeaf
{
	uint32		leaf;			/* ascending */
	uint32		flags;			/* SETS_EXACT, SETS_BLOOM: the kinds of blob some unit has (a hint: a test no filter can answer reads no blob of a leaf with only filters) */
	uint64		dir_off;		/* the leaf's directory, from the start of the pre-aggregates, 8-aligned */
	uint64		bytes;			/* the blobs after it */
} SetsLeaf;
StaticAssertDecl(sizeof(SetsHeader) == 16 && sizeof(SetsLeaf) == 24, "the small-set section is made of 16 and 24 byte records");
typedef struct SuperHeader
{
	uint32		magic;
	uint32		fan;
	uint32		nsu;					/* groups: ceil(nsb / fan) */
	uint32		nleaf;					/* INT leaves of the schema */
	uint64		cubedir_off;			/* 0: no group has a cube */
	uint64		cube_bytes;
} SuperHeader;
StaticAssertDecl(sizeof(SuperHeader) == 32, "the superunit header is 32 bytes");
typedef SetsLeaf RunsLeaf;
typedef struct ZoneArrays ZoneArrays;
typedef struct SiftCBisect SiftCBisect;
typedef struct SiftCBisectSlots SiftCBisectSlots;
typedef struct LookKept LookKept;
typedef struct DictLook
{
	SiftCDictLook look;
	SiftColSegment *seg;
	int			col;
	uint32		n;
	uint32		fixed;			/* the length of every string, 0: off[] says */
	uint32		nbytes;
	uint64		offs_at;		/* stream offsets: plain (form 0): u32 off[n + 1], the strings */
	uint64		bytes_at;
	uint64		boff_at;		/* the block forms (2, 3): u32 boff[blocks + 1], the blocks of DICT_BLOCK strings, and for form 2 u32 code[n] in byte order */
	uint64		blk_at;
	uint64		blk_len;
	uint64		perm_at;
	uint32		perm_bits;
	uint64		cum_at;			/* form 4: the row counts by block after code[n] (col/f1/enc/enc.h); 0: none */
	uint64		hash_at;		/* DICT_HASHED: the hash after all of the above; 0: none */
	uint64		sig_at;			/* the trigram signatures of the blocks, 2^sig_lg bits each (col/f1/enc/enc.h); 0: none */
	uint32		sig_lg;
	uint32		blkno;			/* the block in blkraw (UINT32_MAX: none) */
	bool		searchable;		/* form 2: find and match read the stream */
	bool		blocked;		/* forms 2 and 3: the strings are in blocks */
	uint32		reads;			/* strings read in place for sift_cseg_dict_lazy */
	uint32		loads;			/* blocks decompressed for the strings of sift_cseg_dict_view_lazy */
	SiftCDict	stub;			/* n and look only: what a test is given instead of the parsed dictionary */
	SiftCBisect *bc;			/* what the backend kept of the searches of the dictionary (NULL: none yet, or too few strings) */
	SiftCBisectSlots *slots;	/* the positions its searches looked at (NULL: no search yet) */
	bool		bc_tried;
	LookKept   *kept;			/* the last LOOK_KEEP compressed blocks read for a string by code, oldest replaced first (NULL: none yet) */
	SiftRing	kept_ring;
	uint32	   *boffw;			/* the block offsets around the last block read, boffw_n of them from block boffw_b0: blocks read in turn take them from one read (NULL: none yet) */
	uint32		boffw_b0;
	uint32		boffw_n;
	uint32		boffw_last1;	/* the last block read, plus 1 */
	uint16		blkoff[DICT_BLOCK + 1];	/* where its strings start in blkraw */
	uint8		blkraw[DICT_BLOCK_RAW_MAX];
	uint8		blkz[DICT_BLOCK_RAW_MAX + DICT_BLOCK_HEAD];
	char		buf[SIFT_COL_DICT_MAX_ENTRY];	/* the string a bisection looks at */
} DictLook;
typedef struct PointLeaf PointLeaf;
typedef struct GOrdLeaf GOrdLeaf;
typedef struct SegPts SegPts;
typedef struct SegGOrdHead SegGOrdHead;
extern SegPts *sift_cseg_pts_find(SiftColSegment *seg);
extern void sift_cseg_pts_keep(SiftColSegment *seg, MemoryContext cx, SegPts *p);
extern SegGOrdHead *sift_cseg_gordh_find(SiftColSegment *seg, int col);
extern void sift_cseg_gordh_keep(SiftColSegment *seg, int col, MemoryContext cx, SegGOrdHead *h);
extern void sift_cseg_gordh_grew(SiftColSegment *seg, int col, Size bytes);
extern bool (*sift_gprobe_ok) (SiftColSegment *seg, GOrdLeaf *g, int col);
extern void *(*sift_gprobe_open) (SiftColSegment *seg, GOrdLeaf *g, int col);
extern void (*sift_gprobe_close) (void *probe);
extern bool (*sift_gprobe_key) (void *probe, uint64 addr, int64 *key);
typedef struct SegPriv
{
	SiftLive	live;
	Buffer		live_pin;		/* the LIVE page the last dirty bit came from, pinned between reads (never locked) and released by sift_cseg_close */
	SiftCDict **dict;
	MemoryContext *stream_cx;	/* [ncols] the context of a dictionary parsed for a maintenance read (sift_cseg_dict_stream), NULL: dict[col] is the cache's or none */
	DictLook  **look;			/* [ncols] read on first use; a NULL entry with look_checked: the dictionary is not of that form */
	bool	   *look_checked;
	ZoneArrays **zones;
	uint8	   *unitbuf;
	Size		unitcap;
	bool		unit_kept;		/* unitbuf goes back to the backend's spare buffers when the segment's context ends (seg.c, unit_room) */
	PaggHeader *pagg;			/* the sidecar's header, read on first use */
	Size		pagg_end;		/* offset of the sidecar in the ZONES section */
	struct SegNet *net;		/* the net pre-aggregates of the dirty units (col/f1/seg/net.c), NULL: the segment has none */
	bool		net_read;
	const uint8 *mirror;		/* the mirror of the header page (MirrorHeader first, in the copy of the header), NULL: the segment has none */
	bool		mirror_sound;	/* its checksum was checked, when a read first took from it (or by the backend, for the same header: SegHead.mirror_sound) */
	struct SegHead *head;		/* the segment's head, which keeps that check for the backend */
	const uint8 *lst;			/* the leaf statistics block (LstHeader first), NULL: the segment has none */
	bool		lst_read;
	uint64	   *cubedir;		/* nsb + 1 */
	uint8	   *cubebuf;
	Size		cubecap;
	const SuperHeader *super;	/* the superunit block's header, read on first use; NULL with super_checked: there is none */
	bool		super_checked;
	uint32	   *sgfirst;		/* the key groups of a scope segment (SUPER_KMAGIC): the first unit of each and its units, nsu of each; NULL for a fan of units */
	uint32	   *sgn;
	uint64	   *sgx;			/* the bytes of the merged cube in the blob of each key group */
	uint64	   *supdir;			/* nsu + 1 */
	uint8	   *supbuf;
	Size		supcap;
	uint64		setsat;			/* the offset in the superunit block of the id sets of the key groups (nsu + 1 offsets, the sets) and their bytes */
	uint64		setsbytes;
	uint64	   *setsdir;
	uint8	   *setsbuf;
	Size		setscap;
	uint32		setsk;			/* the group whose sets are in setsblob (PG_UINT32_MAX: none) */
	uint8	   *setsblob;
	uint32		setslen;
	SiftCSuperLeaf **sleaf;		/* [ncols] the records of the INT leaf over the groups, read on first use */
	uint64	   *ecubedir;		/* the same for the element blobs */
	uint8	   *ecubebuf;
	Size		ecubecap;
	uint64	   *xcubedir;		/* the same for the exception cubes and element blobs (version 6) */
	uint8	   *xcubebuf;
	Size		xcubecap;
	uint64	   *xecubedir;
	uint8	   *xecubebuf;
	Size		xecubecap;
	const uint64 **lagg;		/* [ncols] sums of the INT leaves, read on first use: slo, shi, qlo, qhi, then flags */
	SetsLeaf   *sets;			/* [ncols] the small-set record of each leaf (dir_off 0: none), read on first use */
	uint64    **setdir;			/* [ncols] its directory, once read */
	uint8	   *setbuf;
	Size		setcap;
	struct SetsOpen **setopen;	/* [ncols] the opened summaries of the units of a leaf whose blobs are small, once found or made */
	SetsLeaf   *hlls;			/* [ncols] the sketch record of each leaf (dir_off 0: none), read on first use */
	uint64    **hlldir;			/* [ncols] its directory, once read */
	uint8	   *hllbuf;
	Size		hllcap;
	struct SiftCHistDim **ktdim;	/* [ncols] the key table of each leaf (NULL: none), once read */
	RunsLeaf   *runs;			/* [ncols] the sorted-run record of each leaf (dir_off 0: none), read on first use */
	uint64    **rundir;			/* [ncols] its directory, once read */
	Size		vers_at;		/* offset of the version section in the DOCMAP section; vers_len 0: there is none */
	Size		vers_len;
	VersUnit   *vu;				/* its directory of units, read on first use */
	uint64		vblob_at;		/* stream offset of the vectors */
	uint64		vblob_len;
	uint32		vmin;
	uint32		vmax;
	bool		pt_checked;		/* the point directories at the end of the DICT section were looked for */
	uint64		dict_end;		/* where the dictionaries end in the DICT section (before the point directories, if any) */
	uint64		point_bytes;	/* the tables of the point directories and the bytes of the global orders that follow the dictionaries */
	uint64		gorder_bytes;
	PointLeaf  *pt;				/* [ncols] (nslots 0: none) */
	SiftCSbSpan *spans;			/* the superblocks the units have rows of, once asked (sift_cseg_sb_spans) */
	uint32		nspans;
	GOrdLeaf   *go;				/* [ncols] (bytes 0: none) */
} SegPriv;
extern void sift_cseg_unit_room(SiftColSegment *seg, SegPriv *pv, uint32 len);
#define PRIV(seg)	((SegPriv *) (seg)->priv)
#define SEG_HDRLEN(h)	(offsetof(SiftSegHeaderData, extents) + (h)->nextents * sizeof(SiftExtent))
typedef struct MirrorHeader
{
	uint32		magic;
	uint32		nranges;
	uint64		len;			/* the block, in bytes */
	uint64		sum;			/* of the bytes after this header */
} MirrorHeader;
typedef struct MirrorRange
{
	uint64		off;			/* in the stream */
	uint32		len;
	uint32		at;				/* of the copy, from the start of the block */
} MirrorRange;
StaticAssertDecl(sizeof(MirrorHeader) == 24 && sizeof(MirrorRange) == 16, "the mirror is part of the header page, a file format");
typedef struct SegHead
{
	SiftSegHeaderData *hdr;
	Size		hdrlen;
	SiftColSchema *schema;
	SiftColSBRef *sbdir;		/* [hdr->dictroot_n] */
	int			nconn;
	SiftConnStamp conn[SIFT_CONN_MAX_CONNECTIONS];	/* the stamps after the schema of a segment with connection flags, then those of its scopes */
	int			nscope;
	SiftConnStamp scope[SIFT_SCOPE_MAX][SIFT_SCOPE_JOURNALS];
	int			scope_journals[SIFT_SCOPE_MAX];	/* the stamps each scope has in the segment (1: the stamp of its relation; 3: one for each journal of two paths) */
	int			ncut;			/* the record of the leaves the units are cut by (SEG_CUT_MAGIC), 0: none */
	int			cut[SIFT_COL_CUT_MAX];
	bool		mirror_sound;	/* the checksum of the mirror of the header it was made under was checked: the backend does not again for each statement */
} SegHead;
extern const SegHead *sift_cseg_head_find(Relation index, const SiftSegEntry *entry, const SiftSegHeaderData *h, MemoryContext mcxt);
extern void sift_cseg_head_keep(Relation index, const SiftSegEntry *entry, MemoryContext cx, SegHead *hd, MemoryContext mcxt);
extern ZoneArrays *sift_cseg_zones_find(SiftColSegment *seg, int col);
extern void sift_cseg_zones_keep(SiftColSegment *seg, int col, MemoryContext cx, ZoneArrays *z);
extern void *sift_cseg_sets_find(SiftColSegment *seg, int col);
extern void sift_cseg_sets_keep(SiftColSegment *seg, int col, MemoryContext cx, void *sets);
typedef SiftCDict *(*SiftCDictLoad) (SiftColSegment *seg, int col, MemoryContext mcxt);
extern SiftCDict *sift_cseg_dict_cached(SiftColSegment *seg, int col, SiftCDictLoad load);
extern SiftCDict *sift_cseg_dict_peek(SiftColSegment *seg, int col);
extern uint32 sift_cseg_dict_asked(SiftColSegment *seg, int col);
extern bool sift_cseg_dict_nokeep(SiftColSegment *seg, int col);
extern Size sift_cdict_cache_budget(void);
extern Size sift_cdict_parsed_bytes(Size nbytes, uint32 n);
extern void sift_cseg_dict_heavy(SiftColSegment *seg, int col, uint64 spent);
extern uint64 sift_cseg_dict_spent(SiftColSegment *seg, int col, uint64 add);
extern SiftCBisect *sift_cseg_bisect(SiftColSegment *seg, int col);
extern SiftCBisectSlots *sift_cseg_bisect_slots(SiftColSegment *seg, int col, uint32 n);
extern SiftCBisect *sift_cseg_bisect_find(SiftColSegment *seg, int col);
#ifdef SIFT_TESTING
extern int64 sift_col_gorder_decoded;
#endif
#endif /* SIFT_COL_F1_PORTABLE_H */
