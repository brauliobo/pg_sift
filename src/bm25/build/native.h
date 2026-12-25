#ifndef SIFT_BM25_BUILD_NATIVE_H
#define SIFT_BM25_BUILD_NATIVE_H

#include "bm25/build/int.h"

typedef struct BuildDatumPage
{
	int off;
	uint8 data[2048];
} BuildDatumPage;

typedef struct BuildDatum
{
	const uint8 *flat;
	BuildText spool;
	BuildDatumPage pages[4];
	unsigned next;
} BuildDatum;

extern void sift_build_datum_read(BuildDatum *src, int off, void *dst, int len);
extern void sift_build_jsonb(BuildText *out, BuildDatum *src, struct varlena *datum);
extern void sift_build_tsvector(BuildText *out, BuildDatum *src);

#endif
