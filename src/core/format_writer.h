#ifndef SIFT_FORMAT_WRITER_H
#define SIFT_FORMAT_WRITER_H

#include <stdarg.h>
#include <stdio.h>

typedef struct SiftFormatWriter
{
	char	   *buf;
	size_t		len;
	size_t		n;
} SiftFormatWriter;

static inline void sift_fmt_put(SiftFormatWriter *o, const char *fmt, ...) __attribute__((format(printf, 2, 3)));

static inline void
sift_fmt_put(SiftFormatWriter *o, const char *fmt, ...)
{
	va_list		ap;
	int			w;

	if (o->n + 1 >= o->len)
		return;
	va_start(ap, fmt);
	w = vsnprintf(o->buf + o->n, o->len - o->n, fmt, ap);
	va_end(ap);
	o->n = w < 0 ? o->n : (size_t) w >= o->len - o->n ? o->len - 1 : o->n + (size_t) w;
}

static inline SiftFormatWriter
sift_fmt_start(char *buf, size_t len)
{
	if (len > 0)
		buf[0] = '\0';
	return (SiftFormatWriter) {buf, len, 0};
}

#endif
