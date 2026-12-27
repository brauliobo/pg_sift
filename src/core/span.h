#ifndef SIFT_SPAN_H
#define SIFT_SPAN_H
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <string.h>
#if defined(__GNUC__) || defined(__clang__)
#define SIFT_SPAN_NORETURN	__attribute__((noreturn))
#define SIFT_SPAN_UNLIKELY(x)	__builtin_expect(!!(x), 0)
#else
#define SIFT_SPAN_NORETURN	_Noreturn
#define SIFT_SPAN_UNLIKELY(x)	(x)
#endif
typedef struct SiftSpan
{
	const uint8_t *ptr;
	size_t		len;
} SiftSpan;
#ifdef SIFT_SPAN_ABORT
#include <stdio.h>
#include <stdlib.h>
static inline void SIFT_SPAN_NORETURN
sift_span_fail(const char *what, size_t need, size_t have)
{
	fprintf(stderr, "sift_span: %s needs %zu bytes, %zu left\n", what, need, have);
	abort();
}
#else
extern void sift_span_fail(const char *what, size_t need, size_t have) SIFT_SPAN_NORETURN;
#endif
static const uint8_t sift_span_nil_[1];
static inline SiftSpan
sift_span_make(const void *p, size_t n)
{
	SiftSpan	s = {p ? (const uint8_t *) p : sift_span_nil_, p ? n : 0};
	return s;
}
static inline size_t
sift_span_remaining(SiftSpan s)
{
	return s.len;
}
static inline bool
sift_span_empty(SiftSpan s)
{
	return s.len == 0;
}
static inline bool
sift_span_is_aligned(SiftSpan s, size_t align)
{
	return ((uintptr_t) s.ptr & (align - 1)) == 0;
}
static inline bool
sift_span_try_sub(SiftSpan s, size_t off, size_t n, SiftSpan *out)
{
	if (SIFT_SPAN_UNLIKELY(off > s.len || n > s.len - off))
		return false;
	out->ptr = s.ptr + off;
	out->len = n;
	return true;
}
static inline bool
sift_span_try_array(SiftSpan s, size_t off, size_t count, size_t stride, SiftSpan *out)
{
	if (SIFT_SPAN_UNLIKELY(stride != 0 && count > SIZE_MAX / stride))
		return false;
	return sift_span_try_sub(s, off, count * stride, out);
}
static inline bool
sift_span_try_skip(SiftSpan *s, size_t n)
{
	if (SIFT_SPAN_UNLIKELY(n > s->len))
		return false;
	s->ptr += n;
	s->len -= n;
	return true;
}
static inline bool
sift_span_try_take(SiftSpan *s, size_t n, SiftSpan *out)
{
	if (SIFT_SPAN_UNLIKELY(n > s->len))
		return false;
	out->ptr = s->ptr;
	out->len = n;
	s->ptr += n;
	s->len -= n;
	return true;
}
static inline bool
sift_span_try_u8_at(SiftSpan s, size_t off, uint8_t *v)
{
	if (SIFT_SPAN_UNLIKELY(off >= s.len))
		return false;
	*v = s.ptr[off];
	return true;
}
static inline bool
sift_span_try_u16le_at(SiftSpan s, size_t off, uint16_t *v)
{
	if (SIFT_SPAN_UNLIKELY(off > s.len || s.len - off < 2))
		return false;
	*v = (uint16_t) (s.ptr[off] | (uint16_t) s.ptr[off + 1] << 8);
	return true;
}
static inline uint32_t
sift_span_ld32le_(const uint8_t *p)
{
	return (uint32_t) p[0] | (uint32_t) p[1] << 8 | (uint32_t) p[2] << 16 | (uint32_t) p[3] << 24;
}
static inline bool
sift_span_try_u32le_at(SiftSpan s, size_t off, uint32_t *v)
{
	if (SIFT_SPAN_UNLIKELY(off > s.len || s.len - off < 4))
		return false;
	*v = sift_span_ld32le_(s.ptr + off);
	return true;
}
static inline bool
sift_span_try_u64le_at(SiftSpan s, size_t off, uint64_t *v)
{
	if (SIFT_SPAN_UNLIKELY(off > s.len || s.len - off < 8))
		return false;
	*v = (uint64_t) sift_span_ld32le_(s.ptr + off) | (uint64_t) sift_span_ld32le_(s.ptr + off + 4) << 32;
	return true;
}
static inline bool
sift_span_try_read_u8(SiftSpan *s, uint8_t *v)
{
	return sift_span_try_u8_at(*s, 0, v) && sift_span_try_skip(s, 1);
}
static inline bool
sift_span_try_read_u16le(SiftSpan *s, uint16_t *v)
{
	return sift_span_try_u16le_at(*s, 0, v) && sift_span_try_skip(s, 2);
}
static inline bool
sift_span_try_read_u32le(SiftSpan *s, uint32_t *v)
{
	return sift_span_try_u32le_at(*s, 0, v) && sift_span_try_skip(s, 4);
}
static inline bool
sift_span_try_read_u64le(SiftSpan *s, uint64_t *v)
{
	return sift_span_try_u64le_at(*s, 0, v) && sift_span_try_skip(s, 8);
}
static inline bool
sift_span_try_read_varint(SiftSpan *s, uint64_t *v)
{
	uint64_t	x = 0;
	for (size_t i = 0; i < s->len && i < 10; i++)
	{
		uint8_t		b = s->ptr[i];
		if (SIFT_SPAN_UNLIKELY(i == 9 && b > 1))
			return false;
		x |= (uint64_t) (b & 0x7f) << (7 * i);
		if (!(b & 0x80))
		{
			*v = x;
			s->ptr += i + 1;
			s->len -= i + 1;
			return true;
		}
	}
	return false;
}
static inline bool
sift_span_try_read_varint32(SiftSpan *s, uint32_t *v)
{
	SiftSpan	t = *s;
	uint64_t	x;
	if (!sift_span_try_read_varint(&t, &x) || x > UINT32_MAX)
		return false;
	*v = (uint32_t) x;
	*s = t;
	return true;
}
static inline bool
sift_span_try_read_bytes(SiftSpan *s, void *dst, size_t n)
{
	if (SIFT_SPAN_UNLIKELY(n > s->len))
		return false;
	if (n)
		memcpy(dst, s->ptr, n);
	s->ptr += n;
	s->len -= n;
	return true;
}
#define SIFT_SPAN_CHECKED(what, need, have, expr) \
	do { if (SIFT_SPAN_UNLIKELY(!(expr))) sift_span_fail((what), (need), (have)); } while (0)
static inline SiftSpan
sift_span_sub(SiftSpan s, size_t off, size_t n)
{
	SiftSpan	r;
	SIFT_SPAN_CHECKED("sub", n, off > s.len ? 0 : s.len - off, sift_span_try_sub(s, off, n, &r));
	return r;
}
static inline SiftSpan
sift_span_array(SiftSpan s, size_t off, size_t count, size_t stride)
{
	SiftSpan	r;
	SIFT_SPAN_CHECKED("array", count, off > s.len ? 0 : s.len - off, sift_span_try_array(s, off, count, stride, &r));
	return r;
}
static inline void
sift_span_skip(SiftSpan *s, size_t n)
{
	SIFT_SPAN_CHECKED("skip", n, s->len, sift_span_try_skip(s, n));
}
static inline SiftSpan
sift_span_take(SiftSpan *s, size_t n)
{
	SiftSpan	r;
	SIFT_SPAN_CHECKED("take", n, s->len, sift_span_try_take(s, n, &r));
	return r;
}
static inline void
sift_span_read_bytes(SiftSpan *s, void *dst, size_t n)
{
	SIFT_SPAN_CHECKED("read_bytes", n, s->len, sift_span_try_read_bytes(s, dst, n));
}
#define SIFT_SPAN_DEFINE_READS(name, type, size) \
static inline type \
sift_span_##name##_at(SiftSpan s, size_t off) \
{ \
	type		v; \
	SIFT_SPAN_CHECKED(#name, (size), off > s.len ? 0 : s.len - off, sift_span_try_##name##_at(s, off, &v)); \
	return v; \
} \
static inline type \
sift_span_read_##name(SiftSpan *s) \
{ \
	type		v; \
	SIFT_SPAN_CHECKED(#name, (size), s->len, sift_span_try_read_##name(s, &v)); \
	return v; \
}
SIFT_SPAN_DEFINE_READS(u8, uint8_t, 1)
SIFT_SPAN_DEFINE_READS(u16le, uint16_t, 2)
SIFT_SPAN_DEFINE_READS(u32le, uint32_t, 4)
SIFT_SPAN_DEFINE_READS(u64le, uint64_t, 8)
static inline uint64_t
sift_span_read_varint(SiftSpan *s)
{
	uint64_t	v;
	SIFT_SPAN_CHECKED("varint", 1, s->len, sift_span_try_read_varint(s, &v));
	return v;
}
static inline uint32_t
sift_span_read_varint32(SiftSpan *s)
{
	uint32_t	v;
	SIFT_SPAN_CHECKED("varint32", 1, s->len, sift_span_try_read_varint32(s, &v));
	return v;
}
#endif							/* SIFT_SPAN_H */
