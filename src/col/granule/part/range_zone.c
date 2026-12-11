#include "postgres.h"

#include "catalog/pg_class_d.h"
#include "catalog/pg_type_d.h"
#include "utils/rel.h"

#include "col/am.h"
#include "col/f2/part/format.h"
#include "col/granule/granule.h"
#include "col/granule/part/range_zone.h"

Oid *
sift_range_zone_types(Relation rel, const SiftRows *rows)
{
	TupleDesc	desc = RelationGetDescr(rel);
	const int	ncols = rows->ncol_ids;
	Oid		   *types;
	bool		any = false;

	if (rel->rd_rel->relkind == RELKIND_INDEX || rows->col_ids == NULL)
		return NULL;
	types = palloc0_array(Oid, ncols);
	for (int c = 0; c < ncols; c++)
	{
		const SiftPartColIdentity *id = &rows->col_ids[c];
		Oid			type;

		if (id->attnum == 0 || id->path_hash16 != 0)
			continue;
		type = TupleDescAttr(desc, id->attnum - 1)->atttypid;
		if (type != DATERANGEOID && type != TSRANGEOID && type != TSTZRANGEOID)
			continue;
		types[c] = type;
		any = true;
	}
	if (any)
		return types;
	pfree(types);
	return NULL;
}

static bool
zone_of_range(SiftRangeZone *z, const SiftColIn *col, int nrows)
{
	z->min[0] = z->min[1] = PG_INT64_MAX;
	z->max[0] = z->max[1] = PG_INT64_MIN;
	for (int r = 0; r < nrows; r++)
	{
		uint64		image[4];
		int64		bound[2];
		const char *value;
		uint32		len;

		if (col->isnull != NULL && col->isnull[r])
		{
			if (col->tag != NULL && col->tag[r] != 0)
				return false;
			continue;
		}
		if (col->pdict != NULL)
		{
			const uint32 code = col->dcode[r];

			value = col->pdict->p[code];
			len = col->pdict->len[code];
		}
		else
		{
			value = col->s[r];
			len = col->slen[r];
		}
		SIFT_INVARIANT(len <= sizeof(image), "a date or timestamp range fits in 32 bytes");
		memcpy(image, value, len);
		if (!sift_col_range_span(PointerGetDatum(image), &bound[0], &bound[1]))
			return false;
		z->nvalues++;
		for (int b = 0; b < 2; b++)
		{
			z->min[b] = Min(z->min[b], bound[b]);
			z->max[b] = Max(z->max[b], bound[b]);
		}
	}
	return true;
}

void
sift_range_zone_build(SiftPartBuf *out, uint32 g, int nrows, const SiftColIn *cols, int ncols, const Oid *types)
{
	for (int c = 0; c < ncols; c++)
		if (OidIsValid(types[c]))
		{
			SiftRangeZone z = {.granule = g,.col = c,.type = types[c]};

			if (zone_of_range(&z, &cols[c], nrows))
				sift_part_buf_append(out, &z, sizeof(z));
		}
}

const SiftRangeZone *
sift_range_zone_read(Relation rel, const SiftPart *part, int *n)
{
	uint64		len;
	const SiftRangeZone *z = sift_part_read_section(rel, part, SEC_RANGE_ZONES, &len);

	*n = z != NULL && len % sizeof(*z) == 0 ? len / sizeof(*z) : 0;
	return z;
}

void
sift_range_zone_join(SiftPartBuf *out, Relation rel, const SiftPart *part, uint32 goff)
{
	int			n;
	const SiftRangeZone *src = sift_range_zone_read(rel, part, &n);

	for (int i = 0; i < n; i++)
	{
		SiftRangeZone z = src[i];

		z.granule += goff;
		sift_part_buf_append(out, &z, sizeof(z));
	}
}
