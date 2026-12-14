/*
 * col/f2/uniq/bloom.c - Streaming builder for SEC_UNIQUE_FILTER (0x0217) blocked Bloom sections.
 *
 * Computes the exact same 64-bit key fingerprint (fp64) as sift_uniq_key_begin/add and populates
 * a cache-line blocked Bloom filter written alongside immutable parts of UNIQUE sift_col indexes.
 */
#include "postgres.h"

#include "catalog/pg_type_d.h"
#include "utils/lsyscache.h"
#include "utils/memutils.h"
#include "utils/typcache.h"

#include "col/am.h"
#include "col/f2/uniq/bloom.h"
#include "col/f2/uniq/unique.h"
#include "core/memtrack.h"

#define UNIQ_FILTER_SCRATCH_RESET 256

struct SiftUniqFilterBuild
{
	MemoryContext cx;
	MemoryContext scratch;
	int			nkey_cols;
	bool		nulls_not_distinct;
	bool		aborted;
	uint32		nblocks;
	uint32		nkeys;
	uint32		max_keys;
	uint8	   *buf;			/* SiftUniqFilterHdr + nblocks * 64 B */
	uint64	   *words;			/* points into buf + sizeof(SiftUniqFilterHdr) */
	int			leaf[INDEX_MAX_KEYS];
	int			lanes[INDEX_MAX_KEYS];
	const SiftColDef *def[INDEX_MAX_KEYS];
	Oid			typid[INDEX_MAX_KEYS];
	int16		typlen[INDEX_MAX_KEYS];
	bool		typbyval[INDEX_MAX_KEYS];
	Oid			collation[INDEX_MAX_KEYS];
	FmgrInfo	hash64[INDEX_MAX_KEYS];
};

static int
find_key_leaf(const SiftColSchema *schema, int attno)
{
	for (int c = 0; c < schema->ncols; c++)
	{
		const SiftColDef *d = &schema->cols[c];

		if (d->attno == attno && d->path[0] == '\0' && d->lane == 0 &&
			d->kind == SIFT_COLK_SCALAR && (d->flags & (SIFT_COLD_LOSSY | SIFT_COLD_DERIVED)) == 0)
			return c;
	}
	return -1;
}

SiftUniqFilterBuild *
sift_uniq_filter_begin(Relation rel, uint64 est_rows, MemoryContext cx)
{
	const SiftColRel *col_rel;
	const SiftColSchema *schema;
	TupleDesc	desc;
	int			nkeys;
	SiftUniqFilterBuild *b;
	uint32		nblocks;
	Size		total_bytes;
	bool		need_scratch = false;

	if (rel == NULL || rel->rd_index == NULL || !rel->rd_index->indisunique ||
		rel->rd_rel->relkind != RELKIND_INDEX || est_rows == 0 || est_rows > SIFT_UNIQ_FILTER_MAX_ROWS ||
		sift_part_write_version(rel, 0) < SIFT_PARTHDR_VERSION_2_3)
		return NULL;

	nkeys = IndexRelationGetNumberOfKeyAttributes(rel);
	if (nkeys <= 0 || nkeys > INDEX_MAX_KEYS)
		return NULL;

	col_rel = sift_col_rel(rel);
	if (col_rel == NULL || col_rel->schema == NULL)
		return NULL;
	schema = col_rel->schema;
	desc = RelationGetDescr(rel);

	b = MemoryContextAllocZero(cx, sizeof(*b));
	b->cx = cx;
	b->nkey_cols = nkeys;
	b->nulls_not_distinct = rel->rd_index->indnullsnotdistinct;

	for (int k = 0; k < nkeys; k++)
	{
		Form_pg_attribute att = TupleDescAttr(desc, k);
		Oid			base = getBaseType(att->atttypid);
		Oid			coll = rel->rd_indcollation[k];
		int			c = find_key_leaf(schema, k + 1);
		TypeCacheEntry *tc;

		if (c < 0 || !sift_f2_unique_key_exact(att->atttypid, coll))
		{
			pfree(b);
			return NULL;
		}
		int			nlanes = schema->cols[c].lanes > 1 ? schema->cols[c].lanes : 1;

		if (nlanes > 2 || c + nlanes > schema->ncols)
		{
			pfree(b);
			return NULL;
		}
		tc = lookup_type_cache(base, TYPECACHE_HASH_EXTENDED_PROC_FINFO);
		if (tc == NULL || !OidIsValid(tc->hash_extended_proc_finfo.fn_oid))
		{
			pfree(b);
			return NULL;
		}
		b->leaf[k] = c;
		b->lanes[k] = nlanes;
		b->def[k] = &schema->cols[c];
		b->typid[k] = att->atttypid;
		b->typlen[k] = att->attlen;
		b->typbyval[k] = att->attbyval;
		b->collation[k] = coll;
		fmgr_info_copy(&b->hash64[k], &tc->hash_extended_proc_finfo, cx);
		if (!att->attbyval || base == NUMERICOID)
			need_scratch = true;
	}

	nblocks = sift_uniq_bloom_nblocks((uint32) est_rows, SIFT_UNIQ_BLOOM_BPK);
	total_bytes = sizeof(SiftUniqFilterHdr) + sift_uniq_bloom_bytes(nblocks);
	b->nblocks = nblocks;
	b->max_keys = (uint32) Min((uint64) SIFT_UNIQ_FILTER_MAX_ROWS,
							   (uint64) nblocks * SIFT_UNIQ_BLOOM_BLOCK_BITS / SIFT_UNIQ_BLOOM_BPK + 64);
	b->buf = MemoryContextAllocZero(cx, total_bytes);
	b->words = (uint64 *) (b->buf + sizeof(SiftUniqFilterHdr));
	if (need_scratch)
		b->scratch = sift_mem_allocset_create(cx, "sift uniq filter scratch");
	return b;
}

static bool
extract_cell(const SiftColIn *col, uint32 r, bool allow_num_exc, SiftColValue *out, bool *isnull_out)
{
	uint8		tag = col->tag != NULL ? col->tag[r] : 0;

	memset(out, 0, sizeof(*out));
	if (tag != 0)
	{
		if (allow_num_exc && col->xpay != NULL && col->xplen != NULL && col->xplen[r] > 0)
		{
			out->isnull = true;
			out->xp = col->xpay[r];
			out->xplen = col->xplen[r];
			*isnull_out = false;
			return true;
		}
		return false;
	}
	if (col->kind == SIFT_CELL_INT)
	{
		bool		null = col->isnull != NULL && col->isnull[r];

		*isnull_out = null;
		if (!null)
			out->v.i = col->i[r];
		return true;
	}
	if (col->kind == SIFT_CELL_STR)
	{
		if (col->dcode != NULL && col->pdict != NULL)
		{
			uint32		code = col->dcode[r];

			if (code == 0)
			{
				*isnull_out = true;
				return true;
			}
			if (code > col->pdict->n)
				return false;
			*isnull_out = false;
			out->v.s = col->pdict->p[code - 1];
			out->len = col->pdict->len[code - 1];
			return true;
		}
		if (col->isnull != NULL && col->isnull[r])
		{
			*isnull_out = true;
			return true;
		}
		*isnull_out = false;
		out->v.s = col->s[r];
		out->len = col->slen[r];
		return true;
	}
	return false;
}

static bool
row_key_fp64(SiftUniqFilterBuild *b, const SiftColIn *cols, int ncols, uint32 r, uint64 *fp_out, bool *skip_out)
{
	uint64		fp64 = SIFT_FIB64;
	bool		has_null = false;

	for (int k = 0; k < b->nkey_cols; k++)
	{
		int			c = b->leaf[k];
		SiftColValue v[2];
		bool		isnull = false;
		uint64		h64 = 0;

		if (c + b->lanes[k] > ncols)
			return false;
		if (!extract_cell(&cols[c], r, b->def[k]->type == SIFT_COLT_NUMERIC, &v[0], &isnull))
			return false;
		if (!isnull && b->lanes[k] == 2)
		{
			bool		lane1_null = false;

			if (!extract_cell(&cols[c + 1], r, false, &v[1], &lane1_null))
				return false;
			if (lane1_null && !v[0].isnull)
				return false;
		}
		if (isnull)
			has_null = true;
		else
		{
			MemoryContext dcx = b->scratch != NULL ? b->scratch : CurrentMemoryContext;
			Datum		d = sift_col_values_datum(b->def[k], b->typid[k], b->typlen[k], b->typbyval[k], v, dcx);

			h64 = DatumGetUInt64(FunctionCall2Coll(&b->hash64[k], b->collation[k], d, Int64GetDatum(0)));
		}
		fp64 = sift_fmix64(fp64 ^ (h64 + SIFT_FIB64 + (fp64 << 6) + (fp64 >> 2)));
	}
	*skip_out = has_null && !b->nulls_not_distinct;
	*fp_out = fp64;
	return true;
}

void
sift_uniq_filter_add_cols(SiftUniqFilterBuild *b, const SiftColIn *cols, int ncols, uint32 nrows)
{
	if (b == NULL || b->aborted || nrows == 0)
		return;
	if (cols == NULL)
	{
		b->aborted = true;
		return;
	}
	for (uint32 r = 0; r < nrows; r++)
	{
		uint64		fp64 = 0;
		bool		skip = false;

		if (!row_key_fp64(b, cols, ncols, r, &fp64, &skip))
		{
			b->aborted = true;
			return;
		}
		if (!skip)
		{
			if (b->nkeys >= b->max_keys)
			{
				b->aborted = true;
				return;
			}
			sift_uniq_bloom_put(b->words, b->nblocks, sift_uniq_bloom_tag(fp64));
			b->nkeys++;
		}
		if (b->scratch != NULL && ((r + 1) % UNIQ_FILTER_SCRATCH_RESET) == 0)
			MemoryContextReset(b->scratch);
	}
	if (b->scratch != NULL)
		MemoryContextReset(b->scratch);
}

void *
sift_uniq_filter_finish(SiftUniqFilterBuild *b, uint64 *len_out)
{
	SiftUniqFilterHdr hdr;

	if (len_out != NULL)
		*len_out = 0;
	if (b == NULL)
		return NULL;
	if (b->scratch != NULL)
	{
		MemoryContextDelete(b->scratch);
		b->scratch = NULL;
	}
	if (b->aborted)
		return NULL;
	hdr = (SiftUniqFilterHdr) {
		.magic = SIFT_UNIQ_FILTER_MAGIC,
		.version = SIFT_UNIQ_FILTER_VERSION,
		.nprobes = SIFT_UNIQ_BLOOM_PROBES,
		.flags = 0,
		.nblocks = b->nblocks,
		.nkeys = b->nkeys
	};
	memcpy(b->buf, &hdr, sizeof(hdr));
	if (len_out != NULL)
		*len_out = sizeof(SiftUniqFilterHdr) + (uint64) sift_uniq_bloom_bytes(b->nblocks);
	return b->buf;
}
