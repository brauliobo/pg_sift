/*
 * col/f2/tier/s3.c - the s3:// and r2:// backend: PUT, HEAD, Range GET, DELETE and a listing of an S3 compatible store (AWS, R2, MinIO), each request signed with Signature Version 4
 * (f2_tier_sigv4.c) and sent by the libcurl that f2_tier_curl.c opens. The credentials are read from the environment of the server when the backend opens (AWS_ACCESS_KEY_ID,
 * AWS_SECRET_ACCESS_KEY, AWS_SESSION_TOKEN, or the same names with _FILE for a file that holds the value) and live only in this backend's memory: no catalog, page, GUC or message has them.
 */
#include "core/host.h"

#include <time.h>

#include "miscadmin.h"
#include "utils/memutils.h"
#include "core/sift.h"

#include "col/f2/tier/int.h"
#include "core/errctx.h"
#include "core/limits.h"

typedef struct S3Be
{
	SiftTierBackend base;
	MemoryContext cx;
	SiftCurl   *curl;
	const char *(*getenv_fn) (const char *name);
	bool		path_style;
	char		scheme[8];
	char		host[256];		/* with the port when it is not the default one: what the Host header says */
	char		bucket[64];
	char		prefix[480];
	char		region[64];
	char		access[128];
	char		secret[128];
	char		token[2048];
} S3Be;

static const char *
env_value(const SiftTierOpen *o, const char *name)
{
	const char *v = o->getenv_fn ? o->getenv_fn(name) : getenv(name);

	return v != NULL && v[0] != '\0' ? v : NULL;
}

/* fgets filled out without the end of the line: the value goes on past what out holds */
static bool
line_cut(FILE *f, const char *out)
{
	int			c;

	if (out[strcspn(out, "\r\n")] != '\0')
		return false;
	c = fgetc(f);
	return c != EOF && c != '\n' && c != '\r';
}

/* NAME, else the first line of the file named by NAME_FILE; false when neither is set, and then err is untouched; an unreadable or oversize value fails err */
static bool
credential(const SiftTierOpen *o, const char *name, char *out, size_t cap, SiftTierErr *err)
{
	char		file_name[64];
	const char *v = env_value(o, name),
			   *path;
	FILE	   *f;

	out[0] = '\0';
	if (v != NULL)
	{
		if (strlen(v) >= cap)
			return sift_tier_fail(err, SIFT_TIER_E_NO_CRED, "%s is longer than %zu bytes", name, cap - 1), false;
		snprintf(out, cap, "%s", v);
		return true;
	}
	snprintf(file_name, sizeof(file_name), "%s_FILE", name);
	path = env_value(o, file_name);
	if (path == NULL)
		return false;
	f = fopen(path, "r");
	if (f == NULL || fgets(out, cap, f) == NULL)
		sift_tier_fail(err, SIFT_TIER_E_NO_CRED, "the file named by %s cannot be read", file_name);
	else if (line_cut(f, out))
		sift_tier_fail(err, SIFT_TIER_E_NO_CRED, "the first line of the file named by %s is longer than %zu bytes", file_name, cap - 1);
	if (f != NULL)
		fclose(f);
	out[strcspn(out, "\r\n")] = '\0';
	return err->code == SIFT_TIER_E_NO_CRED ? false : out[0] != '\0';
}

/* http(s)://host[:port] and nothing else: no user, no path, no query */
static bool
parse_endpoint(const char *ep, char *scheme, size_t scap, char *host, size_t hcap)
{
	const char *p = strstr(ep, "://");
	size_t		sl;

	if (p == NULL)
		return false;
	sl = p - ep;
	if (!((sl == 4 && strncmp(ep, "http", 4) == 0) || (sl == 5 && strncmp(ep, "https", 5) == 0)) || sl >= scap)
		return false;
	p += 3;
	if (*p == '\0' || strlen(p) >= hcap || strpbrk(p, "/@?#% ") != NULL)
		return false;
	memcpy(scheme, ep, sl);
	scheme[sl] = '\0';
	snprintf(host, hcap, "%s", p);
	return true;
}

static bool
load_credentials(S3Be *b, const SiftTierOpen *o, SiftTierErr *err)
{
	err->code = SIFT_TIER_OK;
	if (credential(o, "AWS_ACCESS_KEY_ID", b->access, sizeof(b->access), err) && credential(o, "AWS_SECRET_ACCESS_KEY", b->secret, sizeof(b->secret), err))
		return credential(o, "AWS_SESSION_TOKEN", b->token, sizeof(b->token), err) || err->code == SIFT_TIER_OK;
	if (err->code == SIFT_TIER_OK)
		sift_tier_fail(err, SIFT_TIER_E_NO_CRED, "AWS_ACCESS_KEY_ID and AWS_SECRET_ACCESS_KEY (or their _FILE variants) are not set in the environment of the server");
	return false;
}

static void
amz_now(char *out)
{
	time_t		t = time(NULL);
	struct tm	tm;

	gmtime_r(&t, &tm);
	strftime(out, 17, "%Y%m%dT%H%M%SZ", &tm);
}

/* One signed request for key (NULL: the bucket itself, outside the prefix of the location) with the canonical query; the headers and the signature are built here and nowhere else */
static SiftTierStatus
s3_prepare(S3Be *b, const char *method, const char *key, const char *query, uint64 range_off, uint64 range_len, const char *payload_hash, SiftCurlReq *r, SiftTierErr *err)
{
	char		raw[1100],
				uri[1400],
				date[17],
				range[64];
	SiftSigHdr	hdrs[5];
	const char **lines;
	int			nh = 0,
				nl = 0;
	SiftSigV4In in;
	SiftSigV4Out sig;
	int			n = 0;

	n += snprintf(raw + n, sizeof(raw) - n, "%s%s", b->path_style ? "/" : "", b->path_style ? b->bucket : "");
	if (key != NULL)
		n += snprintf(raw + n, sizeof(raw) - n, "%s%s/%s", b->prefix[0] ? "/" : "", b->prefix, key);
	if (n >= (int) sizeof(raw) || sift_sigv4_uri_encode(n == 0 ? "/" : raw, true, uri, sizeof(uri)) < 0)
		return sift_tier_fail(err, SIFT_TIER_E_ARG, "the object name is too long");
	amz_now(date);
	hdrs[nh++] = (SiftSigHdr) {"host", b->host};
	hdrs[nh++] = (SiftSigHdr) {"x-amz-content-sha256", payload_hash};
	hdrs[nh++] = (SiftSigHdr) {"x-amz-date", date};
	if (b->token[0] != '\0')
		hdrs[nh++] = (SiftSigHdr) {"x-amz-security-token", b->token};
	if (range_len > 0)
	{
		snprintf(range, sizeof(range), "bytes=%llu-%llu", (unsigned long long) range_off, (unsigned long long) (range_off + range_len - 1));
		hdrs[nh++] = (SiftSigHdr) {"range", range};
	}
	in = (SiftSigV4In) {.method = method,.canon_uri = uri,.canon_query = query,.hdrs = hdrs,.nhdrs = nh,.payload_hash = payload_hash,.amz_date = date,
		.region = b->region,.service = "s3",.access_key = b->access,.secret_key = b->secret};
	if (!sift_sigv4_sign(&in, &sig, err))
		return err->code;
	lines = palloc(sizeof(*lines) * nh);
	lines[nl++] = psprintf("Authorization: %s", sig.authorization);
	for (int i = 1; i < nh; i++)
		lines[nl++] = psprintf("%s: %s", hdrs[i].name, hdrs[i].value);
	r->method = method;
	r->url = psprintf("%s://%s%s%s%s", b->scheme, b->host, uri, query[0] ? "?" : "", query);
	r->headers = lines;
	r->nheaders = nl;
	sift_sigv4_out_free(&sig);
	return SIFT_TIER_OK;
}

static void
s3_request_free(SiftCurlReq *r)
{
	for (int i = 0; i < r->nheaders; i++)
		pfree((void *) r->headers[i]);
	pfree((void *) r->headers);
	pfree((void *) r->url);
}

static SiftTierStatus
s3_send(S3Be *b, const char *method, const char *key, const char *query, uint64 off, uint64 len, const char *hash, SiftCurlReq *r, SiftTierErr *err)
{
	SiftTierStatus st = s3_prepare(b, method, key, query, off, len, hash, r, err);

	if (st == SIFT_TIER_OK)
	{
		st = sift_curl_perform(b->curl, r, err);
		s3_request_free(r);
	}
	return st;
}

/* The credentials of the environment of the server or of the files it names, read again: true when they are not the ones the backend signs with (a rotated token) */
static bool
reload_credentials(S3Be *b)
{
	SiftTierOpen o = {.getenv_fn = b->getenv_fn};
	S3Be		fresh = *b;
	SiftTierErr err = {0};
	bool		changed = load_credentials(&fresh, &o, &err) && (strcmp(fresh.access, b->access) != 0 || strcmp(fresh.secret, b->secret) != 0 || strcmp(fresh.token, b->token) != 0);

	if (changed)
	{
		memcpy(b->access, fresh.access, sizeof(b->access));
		memcpy(b->secret, fresh.secret, sizeof(b->secret));
		memcpy(b->token, fresh.token, sizeof(b->token));
	}
	memset(fresh.secret, 0, sizeof(fresh.secret));
	memset(fresh.token, 0, sizeof(fresh.token));
	return changed;
}

/* A store that refuses the credentials is asked again once with the ones the server has now */
static SiftTierStatus
s3_request(S3Be *b, const char *method, const char *key, const char *query, uint64 range_off, uint64 range_len, const char *payload_hash, SiftCurlReq *r, SiftTierErr *err)
{
	SiftTierStatus st = s3_send(b, method, key, query, range_off, range_len, payload_hash, r, err);

	if (st == SIFT_TIER_OK && (r->status == 400 || r->status == 403) && reload_credentials(b))
		st = s3_send(b, method, key, query, range_off, range_len, payload_hash, r, err);
	return st;
}

static SiftTierStatus
http_fail(const SiftCurlReq *r, SiftTierErr *err, const char *what, const char *key)
{
	return sift_tier_fail(err, r->status == 404 ? SIFT_TIER_E_NOT_FOUND : SIFT_TIER_E_IO, "%s of object %s: the store answered HTTP %ld", what, key, r->status);
}

static SiftTierStatus
s3_put(SiftTierBackend *be, const char *key, const SiftTierSrc *src, const char *sha256_hex, SiftTierObjInfo *info, SiftTierErr *err)
{
	SiftCurlReq r = {.upload = src};
	SiftTierStatus st;

	if (!sift_tier_key_ok(key) || strlen(sha256_hex) != 64)
		return sift_tier_fail(err, SIFT_TIER_E_ARG, "%s is not an object name or its digest is not SHA-256", key);
	if (src->len > (uint64) sift_limit(tier_single_put_max, SIFT_TIER_SINGLE_PUT_MAX))
		return sift_tier_fail(err, SIFT_TIER_E_TOO_LARGE, "the object is larger than one PUT");
	st = s3_request((S3Be *) be, "PUT", key, "", 0, 0, sha256_hex, &r, err);
	if (st != SIFT_TIER_OK)
		return st;
	if (r.status / 100 != 2)
		return http_fail(&r, err, "the PUT", key);
	info->len = src->len;
	snprintf(info->etag, sizeof(info->etag), "%s", r.etag);
	return SIFT_TIER_OK;
}

#define EMPTY_SHA256	"e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"

static SiftTierStatus
s3_head(SiftTierBackend *be, const char *key, SiftTierObjInfo *info, SiftTierErr *err)
{
	SiftCurlReq r = {0};
	SiftTierStatus st = sift_tier_key_ok(key) ? s3_request((S3Be *) be, "HEAD", key, "", 0, 0, EMPTY_SHA256, &r, err) : sift_tier_fail(err, SIFT_TIER_E_ARG, "%s is not an object name", key);

	if (st != SIFT_TIER_OK)
		return st;
	if (r.status / 100 != 2 || r.content_length == UINT64_MAX)
		return http_fail(&r, err, "the HEAD", key);
	info->len = r.content_length;
	snprintf(info->etag, sizeof(info->etag), "%s", r.etag);
	return SIFT_TIER_OK;
}

static bool
s3_retryable_status(long status)
{
	return status == 408 || status == 429 || status == 500 || status == 502 || status == 503 || status == 504;
}

static SiftTierStatus
s3_validate_range_response(const SiftCurlReq *r, const char *key, uint64 off, uint64 len, SiftTierErr *err)
{
	if (r->status == 416)
		return sift_tier_fail(err, SIFT_TIER_E_CORRUPT, "object %s ends before byte %llu", key, (unsigned long long) off);
	if (r->status != 206)
		return http_fail(r, err, "the GET", key);
	if (r->bad_content_range || !r->has_content_range)
		return sift_tier_fail(err, SIFT_TIER_E_CORRUPT, "the GET of object %s: missing or invalid Content-Range header", key);
	if (r->cr_start != off || r->cr_end != off + len - 1)
		return sift_tier_fail(err, SIFT_TIER_E_CORRUPT, "the GET of object %s: Content-Range bytes %llu-%llu does not match requested %llu-%llu",
							  key, (unsigned long long) r->cr_start, (unsigned long long) r->cr_end,
							  (unsigned long long) off, (unsigned long long) (off + len - 1));
	if (r->content_length != UINT64_MAX && r->content_length != len)
		return sift_tier_fail(err, SIFT_TIER_E_CORRUPT, "the GET of object %s: Content-Length %llu does not match requested %llu",
							  key, (unsigned long long) r->content_length, (unsigned long long) len);
	if (r->received != len)
		return sift_tier_fail(err, SIFT_TIER_E_CORRUPT, "object %s ends before byte %llu", key, (unsigned long long) (off + r->received));
	return SIFT_TIER_OK;
}

static SiftTierStatus
s3_get(SiftTierBackend *be, const char *key, uint64 off, uint64 len, void *dst, SiftTierErr *err)
{
	SiftCurlReq r = {.dst = dst,.dst_cap = len};
	SiftTierStatus st;

	if (len == 0)
		return SIFT_TIER_OK;
	st = sift_tier_key_ok(key) ? s3_request((S3Be *) be, "GET", key, "", off, len, EMPTY_SHA256, &r, err) : sift_tier_fail(err, SIFT_TIER_E_ARG, "%s is not an object name", key);
	if (st != SIFT_TIER_OK)
		return st;
	return s3_validate_range_response(&r, key, off, len, err);
}

static SiftTierStatus
s3_get_batch(SiftTierBackend *be, const SiftTierRangeGet *gets, int n, SiftTierErr *err)
{
	S3Be	   *b = (S3Be *) be;
	SiftCurlReq requests[SIFT_TIER_FETCH_BATCH] = {0};
	SiftTierStatus st = SIFT_TIER_OK;
	int			prepared = 0;

	if (n < 0 || n > SIFT_TIER_FETCH_BATCH)
		return sift_tier_fail(err, SIFT_TIER_E_ARG, "%d ranges in one batch, at most %d", n, SIFT_TIER_FETCH_BATCH);
	for (int i = 0; i < n; i++)
	{
		if (!sift_tier_key_ok(gets[i].key))
			return sift_tier_fail(err, SIFT_TIER_E_ARG, "%s is not an object name", gets[i].key);
		if (gets[i].len == 0)
			return sift_tier_fail(err, SIFT_TIER_E_ARG, "an empty range of %s", gets[i].key);
	}
	for (; st == SIFT_TIER_OK && prepared < n; prepared++)
	{
		const SiftTierRangeGet *g = &gets[prepared];
		SiftCurlReq *r = &requests[prepared];

		r->dst = g->dst;
		r->dst_cap = g->len;
		st = s3_prepare(b, "GET", g->key, "", g->off, g->len, EMPTY_SHA256, r, err);
	}
	if (st == SIFT_TIER_OK)
		st = sift_curl_perform_batch(b->curl, requests, n, err);
	for (int i = 0; i < prepared; i++)
		if (requests[i].headers != NULL)
			s3_request_free(&requests[i]);
	if (st != SIFT_TIER_OK)
		return st;
	for (int i = 0; i < n; i++)
	{
		const SiftTierRangeGet *g = &gets[i];
		SiftTierStatus vst = s3_validate_range_response(&requests[i], g->key, g->off, g->len, err);

		if (vst != SIFT_TIER_OK)
		{
			if (requests[i].status == 0 || s3_retryable_status(requests[i].status) ||
				requests[i].status == 400 || requests[i].status == 403)
			{
				st = s3_get(be, g->key, g->off, g->len, g->dst, err);
				if (st != SIFT_TIER_OK)
					return st;
			}
			else
				return vst;
		}
	}
	return SIFT_TIER_OK;
}

struct SiftTierAsyncReq
{
	SiftCurlReq curl_req;
	SiftCurlXfer *xfer;
	void	   *user_ud;
	char		key[160];
	uint64		off;
	uint64		len;
	void	   *dst;
};

static SiftTierStatus
s3_async_submit(SiftTierBackend *be, void *owner, const SiftTierRangeGet *get, void *ud, SiftTierAsyncReq **out, SiftTierErr *err)
{
	S3Be	   *b = (S3Be *) be;
	MemoryContext old;
	SiftTierAsyncReq *req;
	SiftTierStatus st;
	int			inflight = 0;

	*out = NULL;
	if (!sift_tier_key_ok(get->key))
		return sift_tier_fail(err, SIFT_TIER_E_ARG, "%s is not an object name", get->key);
	if (get->len == 0)
		return sift_tier_fail(err, SIFT_TIER_E_ARG, "an empty range of %s", get->key);
	old = MemoryContextSwitchTo(b->cx);
	req = palloc0(sizeof(*req));
	req->user_ud = ud;
	snprintf(req->key, sizeof(req->key), "%s", get->key);
	req->off = get->off;
	req->len = get->len;
	req->dst = get->dst;
	req->curl_req.dst = get->dst;
	req->curl_req.dst_cap = get->len;
	st = s3_prepare(b, "GET", get->key, "", get->off, get->len, EMPTY_SHA256, &req->curl_req, err);
	if (st == SIFT_TIER_OK)
		st = sift_curl_multi_submit(b->curl, owner, &req->curl_req, req, &req->xfer, err);
	if (st == SIFT_TIER_OK)
		(void) sift_curl_multi_step(b->curl, owner, 0, &inflight, err);
	MemoryContextSwitchTo(old);
	if (st != SIFT_TIER_OK)
	{
		if (req->curl_req.headers != NULL)
			s3_request_free(&req->curl_req);
		pfree(req);
		return st;
	}
	*out = req;
	return SIFT_TIER_OK;
}

static SiftTierStatus
s3_async_step(SiftTierBackend *be, void *owner, int wait_ms, int *inflight, SiftTierErr *err)
{
	S3Be	   *b = (S3Be *) be;

	return sift_curl_multi_step(b->curl, owner, wait_ms, inflight, err);
}

static bool
s3_async_pop(SiftTierBackend *be, void *owner, SiftTierAsyncDone *done)
{
	S3Be	   *b = (S3Be *) be;
	SiftCurlReq *curl_req = NULL;
	void	   *ud = NULL;
	SiftTierStatus st = SIFT_TIER_OK;
	SiftTierErr err = {0};
	SiftTierAsyncReq *req;

	if (!sift_curl_multi_pop(b->curl, owner, &curl_req, &ud, &st, &err))
		return false;
	req = (SiftTierAsyncReq *) ud;
	s3_request_free(&req->curl_req);
	if (st == SIFT_TIER_OK)
	{
		st = s3_validate_range_response(&req->curl_req, req->key, req->off, req->len, &err);
		if (st != SIFT_TIER_OK && (s3_retryable_status(req->curl_req.status) ||
								   ((req->curl_req.status == 400 || req->curl_req.status == 403) && reload_credentials(b))))
		{
			err = (SiftTierErr) {0};
			st = s3_get(be, req->key, req->off, req->len, req->dst, &err);
		}
	}
	else if (!InterruptPending)
	{
		err = (SiftTierErr) {0};
		st = s3_get(be, req->key, req->off, req->len, req->dst, &err);
	}
	done->ud = req->user_ud;
	done->status = st;
	done->err = err;
	pfree(req);
	return true;
}

static void
s3_async_cancel(SiftTierBackend *be, SiftTierAsyncReq *req)
{
	S3Be	   *b = (S3Be *) be;

	if (req == NULL)
		return;
	sift_curl_multi_cancel(b->curl, req->xfer);
	s3_request_free(&req->curl_req);
	pfree(req);
}

static SiftTierStatus
s3_del(SiftTierBackend *be, const char *key, SiftTierErr *err)
{
	SiftCurlReq r = {0};
	SiftTierStatus st = sift_tier_key_ok(key) ? s3_request((S3Be *) be, "DELETE", key, "", 0, 0, EMPTY_SHA256, &r, err) : sift_tier_fail(err, SIFT_TIER_E_ARG, "%s is not an object name", key);

	if (st != SIFT_TIER_OK)
		return st;
	return r.status / 100 == 2 || r.status == 404 ? SIFT_TIER_OK : http_fail(&r, err, "the DELETE", key);
}

/* The text with the five entities of XML read back */
static void
xml_unescape(char *s)
{
	static const struct
	{
		const char *entity;
		char		ch;
	}			entities[] = {{"&amp;", '&'}, {"&lt;", '<'}, {"&gt;", '>'}, {"&quot;", '"'}, {"&apos;", '\''}};
	char	   *w = s;

	while (*s)
	{
		size_t		i = 0;

		while (*s == '&' && i < lengthof(entities) && strncmp(s, entities[i].entity, strlen(entities[i].entity)) != 0)
			i++;
		if (*s == '&' && i < lengthof(entities))
		{
			*w++ = entities[i].ch;
			s += strlen(entities[i].entity);
		}
		else
			*w++ = *s++;
	}
	*w = '\0';
}

/* A copy of the text between <tag> and </tag> after *at, which moves past it; NULL when there is none */
static char *
xml_next(const char **at, const char *tag)
{
	char		open[32],
				close[32];
	const char *s,
			   *e;
	char	   *text;

	snprintf(open, sizeof(open), "<%s>", tag);
	snprintf(close, sizeof(close), "</%s>", tag);
	s = strstr(*at, open);
	if (s == NULL)
		return NULL;
	s += strlen(open);
	e = strstr(s, close);
	if (e == NULL)
		return NULL;
	text = pnstrdup(s, e - s);
	xml_unescape(text);
	*at = e + strlen(close);
	return text;
}

/* The query value of text, percent encoded; NULL (and err) when the encoding is refused */
static char *
query_value(const char *text, SiftTierErr *err)
{
	size_t		cap = strlen(text) * 3 + 1;
	char	   *out = palloc(cap);

	if (sift_sigv4_uri_encode(text, false, out, cap) < 0)
	{
		pfree(out);
		sift_tier_fail(err, SIFT_TIER_E_ARG, "the name of an object or a continuation token of a listing cannot be encoded");
		return NULL;
	}
	return out;
}

#define S3_MAX_PARTS 10000
#define S3_PART_MIN (UINT64CONST(16) << 20)

static void
read_buffer(void *arg, uint64 off, uint64 n, void *dst)
{
	memcpy(dst, (const char *) arg + off, n);
}

static void
payload_hash(const void *data, uint64 len, char hex[SIFT_SHA256_HEX])
{
	SiftSha256 ctx;
	uint8		sha[SIFT_SHA256_LEN];

	sift_sha256_init(&ctx);
	sift_sha256_update(&ctx, data, len);
	sift_sha256_final(&ctx, sha);
	sift_hex(sha, sizeof(sha), hex);
}

static SiftTierStatus
multipart_complete(S3Be *b, const char *key, const char *query, StringInfo parts, SiftTierObjInfo *info, SiftTierErr *err)
{
	char	   *body = NULL;
	char		hex[SIFT_SHA256_HEX];
	SiftTierSrc src;
	SiftCurlReq r = {.upload = &src, .grow = &body};
	SiftTierStatus st;
	const char *at;
	char	   *etag = NULL;

	appendStringInfoString(parts, "</CompleteMultipartUpload>");
	src = (SiftTierSrc) {parts->len, read_buffer, parts->data};
	payload_hash(src.arg, src.len, hex);
	st = s3_request(b, "POST", key, query, 0, 0, hex, &r, err);
	at = body;
	if (st == SIFT_TIER_OK)
	{
		if (r.status / 100 != 2 || at == NULL || (etag = xml_next(&at, "ETag")) == NULL)
			st = http_fail(&r, err, "completion of the multipart upload", key);
		else
		{
			const char *value = *etag == '"' ? etag + 1 : etag;

			snprintf(info->etag, sizeof(info->etag), "%.*s", (int) strcspn(value, "\""), value);
		}
	}
	if (etag != NULL)
		pfree(etag);
	if (body != NULL)
		pfree(body);
	return st;
}

/* The parts of the object, each PUT under the upload's query, and the completion that names them */
static SiftTierStatus
put_parts(S3Be *b, const char *key, const SiftTierSrc *src, const char *query, uint64 part_size, uint32 *crc, uint8 sha[SIFT_SHA256_LEN], SiftTierObjInfo *info, SiftTierErr *err)
{
	SiftTierStatus st = SIFT_TIER_OK;
	StringInfoData parts;
	SiftSha256	digest;
	char	   *buf = palloc(part_size);

	initStringInfo(&parts);
	appendStringInfoString(&parts, "<CompleteMultipartUpload>");
	sift_sha256_init(&digest);
	*crc = 0;
	for (uint64 off = 0, part = 1; off < src->len && st == SIFT_TIER_OK; off += part_size, part++)
	{
		SiftTierSrc piece = {Min(part_size, src->len - off), read_buffer, buf};
		SiftCurlReq put = {.upload = &piece};
		char		hex[SIFT_SHA256_HEX];
		char	   *part_query = psprintf("partNumber=%u&%s", (unsigned) part, query);

		CHECK_FOR_INTERRUPTS();
		src->read(src->arg, off, piece.len, buf);
		*crc = sift_tier_crc32c_extend(*crc, buf, piece.len);
		sift_sha256_update(&digest, buf, piece.len);
		payload_hash(buf, piece.len, hex);
		st = s3_request(b, "PUT", key, part_query, 0, 0, hex, &put, err);
		pfree(part_query);
		if (st == SIFT_TIER_OK && (put.status / 100 != 2 || put.etag[0] == '\0' ||
								 strspn(put.etag, "0123456789abcdefABCDEF-") != strlen(put.etag)))
			st = http_fail(&put, err, "the multipart PUT", key);
		if (st == SIFT_TIER_OK)
			appendStringInfo(&parts, "<Part><PartNumber>%u</PartNumber><ETag>\"%s\"</ETag></Part>", (unsigned) part, put.etag);
	}
	sift_sha256_final(&digest, sha);
	if (st == SIFT_TIER_OK)
		st = multipart_complete(b, key, query, &parts, info, err);
	pfree(buf);
	pfree(parts.data);
	return st;
}

/* The upload is aborted, so the store keeps none of its parts; what the abort says is not the error of the upload */
static void
multipart_abort(S3Be *b, const char *key, const char *query)
{
	SiftCurlReq abort = {.cleanup = true};
	SiftTierErr ignored = {0};

	s3_request(b, "DELETE", key, query, 0, 0, EMPTY_SHA256, &abort, &ignored);
}

/* The abort of an upload that an error unwinds: an error the abort raises itself gives way to the one unwinding, which the caller raises again */
static void
multipart_abort_unwinding(S3Be *b, const char *key, const char *query)
{
	SIFT_PG_TRY_QUIET();
	{
		HOLD_INTERRUPTS();
		multipart_abort(b, key, query);
		RESUME_INTERRUPTS();
	}
	SIFT_PG_CATCH_QUIET();
	{
		FlushErrorState();
	}
	SIFT_PG_END_TRY_QUIET();
}

static SiftTierStatus
s3_multipart(SiftTierBackend *be, const char *key, const SiftTierSrc *src, uint32 *crc,
			 uint8 sha[SIFT_SHA256_LEN], SiftTierObjInfo *info, SiftTierErr *err)
{
	S3Be	   *b = (S3Be *) be;
	char	   *body = NULL;
	const char *at;
	char	   *id = NULL,
			   *query,
			   *encoded;
	SiftTierSrc empty = {0};
	SiftCurlReq init = {.upload = &empty, .grow = &body};
	volatile SiftTierStatus st = s3_request(b, "POST", key, "uploads=", 0, 0, EMPTY_SHA256, &init, err);
	const uint64 part_size = Max((uint64) sift_limit(s3_part_min, S3_PART_MIN), (src->len + S3_MAX_PARTS - 1) / S3_MAX_PARTS);
	MemoryContext cx = CurrentMemoryContext;

	at = body;
	if (st == SIFT_TIER_OK && (init.status / 100 != 2 || at == NULL || (id = xml_next(&at, "UploadId")) == NULL))
		st = http_fail(&init, err, "initialization of the multipart upload", key);
	if (body != NULL)
		pfree(body);
	if (st != SIFT_TIER_OK)
		return st;
	encoded = query_value(id, err);
	pfree(id);
	if (encoded == NULL)
		return err->code;
	query = psprintf("uploadId=%s", encoded);
	PG_TRY();
	{
		st = put_parts(b, key, src, query, part_size, crc, sha, info, err);
	}
	PG_CATCH();
	{
		ErrorData  *raised;

		MemoryContextSwitchTo(cx);
		raised = CopyErrorData();
		FlushErrorState();
		multipart_abort_unwinding(b, key, query);
		sift_error_rethrow(raised);
	}
	PG_END_TRY();
	if (st == SIFT_TIER_OK)
		info->len = src->len;
	else
		multipart_abort(b, key, query);
	pfree(query);
	pfree(encoded);
	return st;
}

static SiftTierStatus
s3_list(SiftTierBackend *be, const char *prefix, SiftTierListing *page, SiftTierErr *err)
{
	S3Be	   *b = (S3Be *) be;
	char		full[640];
	char	   *enc, *token, *query, *body = NULL, *key;
	SiftCurlReq r = {.grow = &body};
	SiftTierStatus st;
	size_t		strip = b->prefix[0] ? strlen(b->prefix) + 1 : 0;
	const char *at;

	page->n = 0;
	snprintf(full, sizeof(full), "%s%s%s", b->prefix, b->prefix[0] ? "/" : "", prefix);
	enc = query_value(full, err);
	if (!enc)
		return err->code;
	token = page->cursor ? query_value(page->cursor, err) : NULL;
	if (page->cursor && !token)
	{
		pfree(enc);
		return err->code;
	}
	query = psprintf("%s%s%slist-type=2&max-keys=%d&prefix=%s", token ? "continuation-token=" : "",
					 token ? token : "", token ? "&" : "", (int) lengthof(page->keys), enc);
	if (token)
		pfree(token);
	pfree(enc);
	sift_tier_list_close(be, page);
	st = s3_request(b, "GET", NULL, query, 0, 0, EMPTY_SHA256, &r, err);
	pfree(query);
	if (st == SIFT_TIER_OK && r.status != 200)
		st = http_fail(&r, err, "the listing", prefix);
	at = body != NULL ? body : "";
	if (st == SIFT_TIER_OK && strstr(at, "<IsTruncated>true</IsTruncated>") != NULL)
	{
		const char *from = at;
		char	   *next = xml_next(&from, "NextContinuationToken");

		page->cursor = next;
		if (!next || !*next)
			st = sift_tier_fail(err, SIFT_TIER_E_IO, "the listing of %s is cut short and names no continuation token", prefix);
	}
	while (st == SIFT_TIER_OK && (key = xml_next(&at, "Key")) != NULL)
	{
		if (strlen(key) > strip && !strncmp(key + strip, prefix, strlen(prefix)) && sift_tier_key_ok(key + strip))
		{
			if (page->n == lengthof(page->keys))
				st = sift_tier_fail(err, SIFT_TIER_E_IO, "the listing of %s exceeds its page size", prefix);
			else
				strcpy(page->keys[page->n++], key + strip);
		}
		pfree(key);
	}
	if (body)
		pfree(body);
	return st;
}

static void
s3_close(SiftTierBackend *be)
{
	S3Be	   *b = (S3Be *) be;

	sift_curl_close(b->curl);
	memset(b->secret, 0, sizeof(b->secret));
	memset(b->token, 0, sizeof(b->token));
	pfree(b);
}

static const SiftTierBackendOps s3_ops = {
	s3_put, s3_head, s3_get, s3_del, s3_list, s3_close, s3_multipart, s3_get_batch,
	s3_async_submit, s3_async_step, s3_async_pop, s3_async_cancel
};

static bool
set_addressing(S3Be *b, const SiftTierOpen *o, bool r2, SiftTierErr *err)
{
	const char *region = env_value(o, "AWS_REGION") ? env_value(o, "AWS_REGION") : env_value(o, "AWS_DEFAULT_REGION");

	if (o->endpoint != NULL && o->endpoint[0] != '\0')
	{
		if (!parse_endpoint(o->endpoint, b->scheme, sizeof(b->scheme), b->host, sizeof(b->host)))
		{
			sift_tier_fail(err, SIFT_TIER_E_URI, "the endpoint must be http://host[:port] or https://host[:port], with no user, path or query");
			return false;
		}
		b->path_style = true;
	}
	else if (r2)
	{
		sift_tier_fail(err, SIFT_TIER_E_URI, "an r2:// location needs the endpoint of the account (https://<account>.r2.cloudflarestorage.com)");
		return false;
	}
	else if (region == NULL)
	{
		sift_tier_fail(err, SIFT_TIER_E_URI, "an s3:// location needs AWS_REGION in the environment of the server, or an endpoint");
		return false;
	}
	else
	{
		snprintf(b->scheme, sizeof(b->scheme), "https");
		b->path_style = strchr(b->bucket, '.') != NULL;
		if (b->path_style)
			snprintf(b->host, sizeof(b->host), "s3.%s.amazonaws.com", region);
		else
			snprintf(b->host, sizeof(b->host), "%s.s3.%s.amazonaws.com", b->bucket, region);
	}
	snprintf(b->region, sizeof(b->region), "%s", r2 ? "auto" : region ? region : "us-east-1");
	return true;
}

SiftTierBackend *
sift_tier_s3_open(const SiftTierOpen *o, bool r2, const char *bucket, const char *prefix, SiftTierErr *err)
{
	S3Be	   *b = palloc0(sizeof(S3Be));

	snprintf(b->bucket, sizeof(b->bucket), "%s", bucket);
	snprintf(b->prefix, sizeof(b->prefix), "%s", prefix);
	if (sift_curl_open(o->curl_soname, &b->curl, err) != SIFT_TIER_OK)
		goto fail;
	if (!set_addressing(b, o, r2, err) || !load_credentials(b, o, err))
	{
		sift_curl_close(b->curl);
		goto fail;
	}
	b->cx = CurrentMemoryContext;
	b->getenv_fn = o->getenv_fn;
	b->base.ops = &s3_ops;
	return &b->base;

fail:
	memset(b, 0, sizeof(*b));
	pfree(b);
	return NULL;
}
