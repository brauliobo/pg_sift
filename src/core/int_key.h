#ifndef SIFT_INT_KEY_H
#define SIFT_INT_KEY_H

#include "postgres.h"
#include "catalog/pg_type_d.h"

static inline bool
sift_oid_is_int(Oid type)
{
	return type == INT2OID || type == INT4OID || type == INT8OID;
}

static inline int64
sift_int_key(Oid type, Datum value)
{
	switch (type)
	{
		case BOOLOID:
			return DatumGetBool(value);
		case INT2OID:
			return DatumGetInt16(value);
		case INT4OID:
		case DATEOID:
			return DatumGetInt32(value);
		default:
			return DatumGetInt64(value);
	}
}

static inline Datum
sift_int_key_datum(Oid type, int64 value)
{
	switch (type)
	{
		case BOOLOID:
			return BoolGetDatum(value != 0);
		case INT2OID:
			return Int16GetDatum((int16) value);
		case INT4OID:
		case DATEOID:
			return Int32GetDatum((int32) value);
		default:
			return Int64GetDatum(value);
	}
}

#endif
