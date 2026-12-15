/*
 * bm25/posting/keys.c - the keys of a staged term as deltas in a spool, read back a group at a time or as the LIST codec of them
 * (sift_encode's, a block at a time).
 */
#include "core/host.h"

#include "bm25/posting/int.h"
#include "core/varint.h"

void
sift_keyspool_add(SiftKeySpool *ks, const SiftKey *keys, uint32 n)
{
	uint8		buf[SIFT_LIST_BLOCK * 10];

	for (uint32 i = 0, k; i < n; i += k)
	{
		uint8	   *p = buf;

		k = Min(n - i, SIFT_LIST_BLOCK);
		for (uint32 j = i; j < i + k; ks->last = keys[j++])
		{
			p = sift_put_varint(p, keys[j] - ks->last);
			ks->maxoff = Max(ks->maxoff, SIFT_OFF(keys[j]));
		}
		sift_spool_write(ks->sp, buf, p - buf);
	}
	ks->n += n;
}

static SiftKey
key_read(SiftKeyRead *r)
{
	uint64		delta;
	const uint8 *p;

	if (r->len - r->at < 10 && r->left > 0)
	{
		uint32		k;

		memmove(r->buf, r->buf + r->at, r->len - r->at);
		r->len -= r->at, r->at = 0;
		k = Min(r->left, sizeof(r->buf) - r->len);
		sift_spool_read(r->sp, r->buf + r->len, k);
		r->len += k, r->left -= k;
	}
	p = sift_get_varint_n(r->buf + r->at, r->buf + r->len, &delta);
	SIFT_INVARIANT(p != NULL, "sift: staged keys of a term end mid key");
	r->at = p - r->buf;
	return r->last += delta;
}

/* The head key, reading the one after it */
static SiftKey
key_next(SiftKeyRead *r)
{
	SiftKey		key = r->head;

	if (--r->n > 0)
		r->head = key_read(r);
	return key;
}

void
sift_keyspool_read(SiftKeySpool *ks, SiftKeyRead *r)
{
	*r = (SiftKeyRead) {.sp = ks->sp,.left = sift_spool_len(ks->sp),.n = ks->n};
	sift_spool_rewind(ks->sp);
	if (r->n > 0)
		r->head = key_read(r);
}

uint32
sift_keyspool_group(SiftKeyRead *r, SiftKey *keys)
{
	uint32		k = 0;

	if (r->n == 0)
		return 0;
	do
		keys[k++] = key_next(r);
	while (r->n > 0 && SIFT_GID(r->head) == SIFT_GID(keys[0]));
	return k;
}

uint64
sift_keyspool_list_restarts(SiftKeySpool *ks, SiftStreamWriter *sw, SiftSpool *tf_restarts, SiftSpool *out_restarts)
{
	SiftKeyRead r;
	sift_list_enc e;
	SiftKey		blk[SIFT_LIST_BLOCK];
	uint8		out[24 + 9 * SIFT_LIST_BLOCK];
	uint64		len = sift_list_head(&e, ks->n, ks->maxoff, sw ? out : NULL);
	uint32		b = 0;

	if (sw)
		sift_sw_write(sw, out, len);
	if (tf_restarts)
		sift_spool_rewind(tf_restarts);
	sift_keyspool_read(ks, &r);
	for (uint64 i = 0; i < ks->n; i += SIFT_LIST_BLOCK, b++)
	{
		uint32		k = Min(ks->n - i, SIFT_LIST_BLOCK);
		size_t		size;

		if (out_restarts && b > 0 && b % SIFT_LIST_RESTART_BLOCKS == 0)
		{
			uint32		tf_base[2] = {0, 0};
			SiftListRestart rec;

			if (tf_restarts)
				sift_spool_read(tf_restarts, tf_base, sizeof(tf_base));
			rec = (SiftListRestart) {.codec_off = len,.prev_key = e.prev,.nib_base = tf_base[0],.esc_base = tf_base[1]};
			sift_spool_write(out_restarts, &rec, sizeof(rec));
		}
		for (uint32 j = 0; j < k; j++)
			blk[j] = key_next(&r);
		size = sift_list_block(&e, blk, k, sw ? out : NULL);
		if (sw)
			sift_sw_write(sw, out, size);
		len += size;
	}
	return len;
}

uint64
sift_keyspool_list(SiftKeySpool *ks, SiftStreamWriter *sw)
{
	return sift_keyspool_list_restarts(ks, sw, NULL, NULL);
}
