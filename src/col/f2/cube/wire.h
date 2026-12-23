/*
 * col/f2/cube/wire.h - the byte forms of the scope summary: varints, zigzag, a bounded reader. Private to col/f2/cube/. Portable.
 */
#ifndef SIFT_COL_SCOPE_WIRE_H
#define SIFT_COL_SCOPE_WIRE_H

#include "core/host.h"

#include "core/par/sbuf.h"
#include "core/store/meas_mask.h"
#include "core/varint.h"

typedef unsigned __int128 SiftU128;

/* A reader over a byte range; a read past the end sets bad and returns zeros, the caller checks bad once */
typedef struct WireCur
{
	const char *p;
	const char *end;
	bool		bad;
} WireCur;

static inline void
wire_cur(WireCur *c, const char *p, uint64 len)
{
	c->p = p;
	c->end = p + len;
	c->bad = false;
}

static inline uint64
wire_zig(int64 v)
{
	return sift_zigzag(v);
}

static inline int64
wire_unzig(uint64 v)
{
	return sift_unzigzag(v);
}

static inline SiftU128
wire_zig128(__int128 v)
{
	return ((SiftU128) v << 1) ^ (SiftU128) (v >> 127);
}

static inline __int128
wire_unzig128(SiftU128 v)
{
	return (__int128) (v >> 1) ^ -(__int128) (v & 1);
}

static inline void
wire_put_u8(StringInfo out, uint8 v)
{
	appendStringInfoChar(out, (char) v);
}

static inline void
wire_put_var(StringInfo out, uint64 v)
{
	sift_sb_put_varint(out, v);
}

static inline void
wire_put_var128(StringInfo out, SiftU128 v)
{
	while (v >= 0x80)
	{
		appendStringInfoChar(out, (char) (v | 0x80));
		v >>= 7;
	}
	appendStringInfoChar(out, (char) v);
}

static inline uint8
wire_get_u8(WireCur *c)
{
	if (c->p >= c->end)
	{
		c->bad = true;
		return 0;
	}
	return (uint8) *c->p++;
}

static inline uint64
wire_get_var(WireCur *c)
{
	uint64		v = 0;

	for (int shift = 0; shift < 70; shift += 7)
	{
		uint8		b = wire_get_u8(c);

		if (shift < 64)
			v |= (uint64) (b & 0x7F) << shift;
		if (!(b & 0x80))
			return v;
		if (c->bad)
			return 0;
	}
	c->bad = true;
	return 0;
}

static inline SiftU128
wire_get_var128(WireCur *c)
{
	SiftU128	v = 0;

	for (int shift = 0; shift < 133; shift += 7)
	{
		uint8		b = wire_get_u8(c);

		if (shift < 128)
			v |= (SiftU128) (b & 0x7F) << shift;
		if (!(b & 0x80))
			return v;
		if (c->bad)
			return 0;
	}
	c->bad = true;
	return 0;
}

static inline void
wire_get_bytes(WireCur *c, void *dst, Size n)
{
	if (n == 0)
		return;
	if ((Size) (c->end - c->p) < n)
	{
		c->bad = true;
		memset(dst, 0, n);
		return;
	}
	memcpy(dst, c->p, n);
	c->p += n;
}

static inline uint32
wire_mm_len(SiftMeasMask m, uint32 nmeas)
{
	uint32		len = sift_varint_len(m.w[0]);

	if (nmeas > 64U)
		len += sift_varint_len(m.w[1]);
	return len;
}

static inline void
wire_put_mm(StringInfo out, SiftMeasMask m, uint32 nmeas)
{
	wire_put_var(out, m.w[0]);
	if (nmeas > 64U)
		wire_put_var(out, m.w[1]);
}

static inline SiftMeasMask
wire_get_mm(WireCur *c, uint32 nmeas)
{
	SiftMeasMask m = SIFT_MM_ZERO;

	m.w[0] = wire_get_var(c);
	if (nmeas > 64U)
		m.w[1] = wire_get_var(c);
	return m;
}

#endif							/* SIFT_COL_SCOPE_WIRE_H */
