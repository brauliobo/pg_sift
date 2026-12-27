/*
 * col/f2/defaults.h - SEC_SCHEMA_DEFAULTS (0x0305): the defaults a sift_table part was written under, so that ALTER TABLE ADD COLUMN ... DEFAULT <const> and DROP COLUMN rewrite no part.
 *
 * A part that has attributes with a fast default (attmissingval) or dropped attributes at write time carries the section and SIFT_SCHEMA_EXT_DEFAULTS in its SEC_SCHEMA, with the stamp of the
 * section. The catalog stays what a reader asks first; the section is the stamped copy that a reader without the relcache, a compaction that checks the catalog before it rewrites old parts under
 * the current schema, and sift.check read. Portable: core/host.h and the C library only.
 *
 * Layout (little endian, every part 8-byte aligned): header (32 B), entries (16 B each, ascending attnum), dropped attnums (int16, ascending, padded), the values (padded).
 */
#ifndef SIFT_F2_DEFAULTS_H
#define SIFT_F2_DEFAULTS_H

#include "core/host.h"

#define SIFT_DEFAULTS_MAX_ATTNUM	1664
#define SIFT_DEFAULTS_MAX_VALUE		(16U << 20)
#define SIFT_DEFAULTS_MAX_BYTES		(64U << 20)

typedef struct SiftDefaultsHdr
{
	uint32		magic;
	uint16		version;
	uint16		flags;			/* 0 */
	uint32		stamp;			/* CRC32C of everything after the header: what SEC_SCHEMA names with SIFT_SCHEMA_EXT_DEFAULTS */
	uint32		nentries;
	uint32		ndropped;
	uint32		values_len;
	uint64		reserved;		/* 0 */
} SiftDefaultsHdr;

typedef struct SiftDefaultsEnt
{
	int16		attnum;
	uint8		kind;			/* SiftDefaultKind */
	uint8		flags;			/* SIFT_DEFAULT_FLAG_NULL: the column was added with no default (len 0) */
	uint32		off;			/* in the values, ascending and contiguous */
	uint32		len;			/* INT and F8: 8; STR: the image of the datum as a cell holds it */
	uint32		reserved;
} SiftDefaultsEnt;

StaticAssertDecl(sizeof(SiftDefaultsHdr) == 32, "SiftDefaultsHdr must be 32 bytes");
StaticAssertDecl(sizeof(SiftDefaultsEnt) == 16, "SiftDefaultsEnt must be 16 bytes");

typedef struct SiftDefaultVal
{
	int16		attnum;
	uint8		kind;
	bool		isnull;
	int64		i;
	double		f;
	const uint8 *s;				/* STR: a copy the set of defaults owns */
	uint32		slen;
} SiftDefaultVal;

typedef struct SiftSchemaDefaults
{
	int			n;
	int			cap;
	SiftDefaultVal *e;			/* ascending attnum */
	int			ndropped;
	int			dropcap;
	int16	   *dropped;		/* ascending */
	uint64		values_bytes;
	uint32		stamp;			/* set by sift_defaults_encode and sift_defaults_decode */
} SiftSchemaDefaults;

extern uint32 sift_crc32c(const void *data, Size len);

#endif							/* SIFT_F2_DEFAULTS_H */
