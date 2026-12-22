/*
 * col/f2/cube/opt_stream_v2.c - Format 2.5 OptStream v2 separated directory
 *   (SEC_SCOPE_OPT_DIR, 0x0424): stores SiftScopeOptDirHdr + restart_off[] +
 *   frame_len[] outside the ZSTD-compressed dset/lazy-group payload streams.
 *
 * Portable (core/host.h only).
 */
/* check-memory: allow-allocs frame decode buffers follow one cube's dset (<= SIFT_SCOPE_DSET_CAP) or dim/rollup groups (<= SIFT_SCOPE_DIM_GROUPS) */
#include "core/host.h"

#include "col/f2/cube/emit_stream.h"
#include "col/f2/cube/opt_stream.h"

static void
close_writer_v2(SiftOptStreamWriter *w)
{
	if (!w->active)
		return;
	sift_scpool_close(&w->payload);
	sift_scpool_close(&w->restarts);
	sift_scpool_close(&w->lengths);
	w->active = false;
}

static void
emit_payload_only(SiftOptStreamWriter *w, SiftScopeWrite *out,
				  SiftScopeSecEntry *dir, uint32 *nsec, uint16 tag)
{
	uint64		s;

	if ((!w->active && w->base_nframes == 0) || w->nframes == 0)
	{
		close_writer_v2(w);
		return;
	}
	s = sift_emit_begin_section(out, dir, nsec, tag);
	if (w->base_pay_len > 0)
		sift_scope_stream_range(out, &w->base_sec, 0, w->base_pay_len);
	if (w->active)
		sift_scpool_stream_and_close(out, &w->payload);
	sift_emit_end_section(out, dir, nsec, s);
}

static void
stream_dir_entry(SiftOptStreamWriter *w, SiftScopeWrite *out)
{
	if (w->nframes == 0)
		return;
	if (w->base_nrestarts > 0)
		sift_scope_stream_range(out, &w->base_dir_sec, w->base_restarts_off,
								(uint64) w->base_nrestarts * sizeof(uint64));
	if (w->active)
		sift_scpool_stream_and_close(out, &w->restarts);
	if (w->base_nframes > 0)
		sift_scope_stream_range(out, &w->base_dir_sec, w->base_lengths_off,
								(uint64) w->base_nframes * sizeof(uint32));
	if (w->active)
		sift_scpool_stream_and_close(out, &w->lengths);
	w->active = false;
}

static void
plan_dir_entry(const SiftOptStreamWriter *w, uint64 *off, SiftScopeOptStreamFooter *ft)
{
	if (w->nframes == 0)
	{
		memset(ft, 0, sizeof(*ft));
		return;
	}
	*off = MAXALIGN(*off);
	ft->magic = w->magic;
	ft->version = SIFT_OPT_STREAM_VER_V2;
	ft->flags = 0;
	ft->nframes = w->nframes;
	ft->nrestarts = w->nrestarts;
	ft->restarts_off = *off;
	*off += (uint64) w->nrestarts * sizeof(uint64);
	ft->lengths_off = *off;
	*off += (uint64) w->nframes * sizeof(uint32);
}

void
sift_opt_writers_emit_v2(SiftOptWriters *w, SiftScopeWrite *out,
						 SiftScopeSecEntry *dir, uint32 *nsec)
{
	SiftScopeOptDirHdr dh = {0};
	uint64		s;
	uint64		off = sizeof(dh);
	bool		have_dset = w->dset.nframes > 0;
	bool		have_group = w->group.nframes > 0;

	emit_payload_only(&w->dset, out, dir, nsec, SEC_SCOPE_DSET_STREAMS);
	emit_payload_only(&w->group, out, dir, nsec, SEC_SCOPE_LAZY_GROUPS);
	if (!have_dset && !have_group)
		return;
	s = sift_emit_begin_section(out, dir, nsec, SEC_SCOPE_OPT_DIR);
	dh.magic = SIFT_OPT_DIR_MAGIC;
	dh.version = SIFT_OPT_STREAM_VER_V2;
	plan_dir_entry(&w->dset, &off, &dh.dset);
	plan_dir_entry(&w->group, &off, &dh.group);
	sift_scope_write(out, &dh, sizeof(dh));
	stream_dir_entry(&w->dset, out);
	if (have_dset && have_group)
		sift_scope_write_pad(out);
	stream_dir_entry(&w->group, out);
	sift_emit_end_section(out, dir, nsec, s);
}

bool
sift_opt_dir_read_footer(const SiftScopeSection *opt_dir, uint32 expect_magic, SiftScopeOptStreamFooter *ft)
{
	SiftScopeOptDirHdr dh;
	const SiftScopeOptStreamFooter *src;
	uint64		rbytes,
				lbytes;

	if (opt_dir == NULL || opt_dir->len < sizeof(dh))
		return false;
	sift_scope_bytes_read(opt_dir, 0, sizeof(dh), &dh);
	if (dh.magic != SIFT_OPT_DIR_MAGIC || dh.version != SIFT_OPT_STREAM_VER_V2 || dh.flags != 0)
		return false;
	src = expect_magic == SIFT_OPT_STREAM_MAGIC_DSET ? &dh.dset : &dh.group;
	if (src->magic != expect_magic || src->version != SIFT_OPT_STREAM_VER_V2 || src->flags != 0 || src->nframes == 0)
		return false;
	if (src->nrestarts != (src->nframes + SIFT_OPT_STREAM_RESTART - 1U) / SIFT_OPT_STREAM_RESTART)
		return false;
	rbytes = (uint64) src->nrestarts * sizeof(uint64);
	lbytes = (uint64) src->nframes * sizeof(uint32);
	if (src->restarts_off < sizeof(dh) || src->restarts_off > opt_dir->len ||
		rbytes > opt_dir->len - src->restarts_off ||
		src->lengths_off != src->restarts_off + rbytes ||
		lbytes > opt_dir->len - src->lengths_off)
		return false;
	*ft = *src;
	return true;
}

static bool
opt_stream_verify_block(const SiftScopeSection *dir_sec, const SiftScopeOptStreamFooter *ft,
						uint32 b, uint64 pay_end, uint64 *off_io)
{
	uint64		off = *off_io;
	uint64		roff = 0;
	uint32		lens[SIFT_OPT_STREAM_RESTART];
	const uint32 cnt = Min(SIFT_OPT_STREAM_RESTART, ft->nframes - b * SIFT_OPT_STREAM_RESTART);

	sift_scope_bytes_read(dir_sec, ft->restarts_off + (uint64) b * sizeof(uint64), sizeof(roff), &roff);
	if (roff != off)
		return false;
	sift_scope_bytes_read(dir_sec, ft->lengths_off + (uint64) b * SIFT_OPT_STREAM_RESTART * sizeof(uint32),
						  (uint64) cnt * sizeof(uint32), lens);
	for (uint32 i = 0; i < cnt; i++)
	{
		if (off > pay_end || lens[i] > pay_end - off)
			return false;
		off += lens[i];
	}
	*off_io = off;
	return true;
}

bool
sift_opt_stream_verify_ranges(const SiftScopeSection *dir_sec, const SiftScopeOptStreamFooter *ft,
							  uint64 pay_end, uint64 *off_out)
{
	uint64		off = 0;

	for (uint32 b = 0; b < ft->nrestarts; b++)
	{
		if (!opt_stream_verify_block(dir_sec, ft, b, pay_end, &off))
			return false;
	}
	*off_out = off;
	return true;
}

bool
sift_opt_stream_verify_v2(const SiftScopeSection *pay_sec, const SiftScopeSection *opt_dir, uint32 expect_magic)
{
	SiftScopeOptStreamFooter ft;
	uint64		off = 0;

	if (pay_sec->len == 0)
		return true;
	if (!sift_opt_dir_read_footer(opt_dir, expect_magic, &ft))
		return false;
	if (!sift_opt_stream_verify_ranges(opt_dir, &ft, pay_sec->len, &off))
		return false;
	return off == pay_sec->len;
}
