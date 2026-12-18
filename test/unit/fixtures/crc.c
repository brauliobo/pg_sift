/*
 * test/unit/fixtures/crc.c - opt-in CRC32C implementation for unit tests that
 * do not link core/f2/meta.c.
 */
#include "postgres.h"
#include "port/pg_crc32c.h"
#include "core/f2/meta.h"

uint32
sift_crc32c(const void *data, Size len)
{
	pg_crc32c	crc;

	INIT_CRC32C(crc);
	COMP_CRC32C(crc, data, len);
	FIN_CRC32C(crc);
	return crc;
}
