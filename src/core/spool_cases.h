#ifndef SIFT_SPOOL_CASES_H
#define SIFT_SPOOL_CASES_H

#include "core/spool.h"

static inline bool
spool_roundtrip(uint64 total)
{
	SiftSpool  *sp = sift_spool_begin();
	uint8		buf[777];
	bool		same;

	for (uint64 at = 0, n; at < total; at += n)
	{
		n = Min(total - at, 1 + at % sizeof(buf));
		for (uint64 i = 0; i < n; i++)
			buf[i] = (at + i) * 31 + 7;
		sift_spool_write(sp, buf, n);
	}
	same = sift_spool_len(sp) == total;
	sift_spool_rewind(sp);
	for (uint64 at = 0, n; at < total; at += n)
	{
		n = Min(total - at, 513);
		sift_spool_read(sp, buf, n);
		for (uint64 i = 0; i < n; i++)
			same &= buf[i] == (uint8) ((at + i) * 31 + 7);
	}
	sift_spool_close(sp);
	return same;
}

#endif
