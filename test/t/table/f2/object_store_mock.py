#!/usr/bin/env python3
# A path style S3 store in memory for the tests of the s3:// backend: PUT, GET with Range, HEAD, DELETE and ListObjectsV2 with pages. It checks the access key of the Authorization header
# against the one the test sets and answers 403 ExpiredToken to any other. The test steers it with GET /__ctl/<command>/<argument>:
#   fail/<status>/<n>   the next n object requests answer <status>
#   range200/<0|1>      a GET with a Range that starts past byte 0 answers 200 and the bytes from byte 0
#   key/<id>            the access key that is valid now ("" accepts any)
#   page/<n>            keys per page of a listing
#   token/<n>           the length of the continuation token of a listing
#   put/<key>           stores a small object at <key> (a path below the bucket)
#   keys                the keys that are stored, one per line
#   count/<method>      how many requests of the method came
#   trace               "path lo len" lines for every Range GET since trace_reset
#   trace_reset         clear Range GET trace, concurrency counters, barriers and bad_cr
#   max_inflight        high-water mark of concurrent Range GETs
#   inflight            current concurrent Range GETs
#   cancelled           Range GETs disconnected by the client while held or replying
#   barrier/<n>/<ms>    hold Range GETs until n are concurrently in flight (or ms elapses)
#   hold_range/<off>/<ms> hold Range GETs with lo >= off until release, client disconnect, or ms
#   release             release all held Range GETs
#   bad_cr/<mode>       inject Content-Range fault: off, missing, malformed, wrong_start, wrong_end
import hashlib
import os
import re
import select
import socket
import sys
import threading
import time
import urllib.parse
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

lock = threading.Lock()
async_cond = threading.Condition(lock)
objects = {}
uploads = {}
state = {"fail": [], "range200": False, "key": "", "page": 1000, "token": 0, "count": {}, "next_upload": 0}
async_state = {
    "trace": [],
    "inflight": 0,
    "max_inflight": 0,
    "cancelled": 0,
    "barrier_n": 0,
    "barrier_ms": 0,
    "barrier_min_off": 0,
    "barrier_min_len": 0,
    "barrier_arrived": 0,
    "barrier_gen": 0,
    "hold_min_off": None,
    "hold_min_len": 0,
    "hold_ms": 0,
    "hold_gen": 0,
    "bad_cr": "off",
}


def peer_closed(conn):
    try:
        r, _, _ = select.select([conn], [], [], 0)
        if not r:
            return False
        return conn.recv(1, socket.MSG_PEEK) == b""
    except OSError:
        return True


def async_control(cmd, args):
    if cmd == "trace":
        return 200, "".join("%s %d %d\n" % t for t in async_state["trace"]).encode()
    if cmd == "trace_reset":
        async_state["trace"].clear()
        async_state["max_inflight"] = 0
        async_state["cancelled"] = 0
        async_state["barrier_n"] = 0
        async_state["barrier_arrived"] = 0
        async_state["barrier_gen"] += 1
        async_state["hold_min_off"] = None
        async_state["hold_gen"] += 1
        async_state["bad_cr"] = "off"
        async_cond.notify_all()
        return 200, b"ok"
    if cmd == "max_inflight":
        return 200, str(async_state["max_inflight"]).encode()
    if cmd == "inflight":
        return 200, str(async_state["inflight"]).encode()
    if cmd == "cancelled":
        return 200, str(async_state["cancelled"]).encode()
    if cmd == "barrier":
        async_state["barrier_n"] = int(args[0])
        async_state["barrier_ms"] = int(args[1]) if len(args) > 1 else 3000
        async_state["barrier_min_off"] = int(args[2]) if len(args) > 2 else 0
        async_state["barrier_min_len"] = int(args[3]) if len(args) > 3 else 0
        async_state["barrier_arrived"] = 0
        async_state["barrier_gen"] += 1
        async_cond.notify_all()
        return 200, b"ok"
    if cmd == "hold_range":
        async_state["hold_min_off"] = int(args[0])
        async_state["hold_ms"] = int(args[1]) if len(args) > 1 else 5000
        async_state["hold_min_len"] = int(args[2]) if len(args) > 2 else 0
        async_state["hold_gen"] += 1
        async_cond.notify_all()
        return 200, b"ok"
    if cmd == "release":
        async_state["barrier_n"] = 0
        async_state["barrier_gen"] += 1
        async_state["hold_min_off"] = None
        async_state["hold_gen"] += 1
        async_cond.notify_all()
        return 200, b"ok"
    if cmd == "bad_cr":
        async_state["bad_cr"] = args[0] if args else "off"
        return 200, b"ok"
    if cmd == "bad_range":
        async_state["bad_cr"] = "wrong_start" if (args and args[0] != "0") else "off"
        return 200, b"ok"
    if cmd == "concurrency":
        return 200, ("%d %d" % (async_state["inflight"], async_state["max_inflight"])).encode()
    if cmd == "reset_stats":
        state["count"].clear()
        return async_control("trace_reset", [])
    if cmd == "flip" and len(args) >= 2:
        off = int(args[0])
        k = "/" + "/".join(args[1:]).lstrip("/")
        if k not in objects:
            return 404, b"missing"
        b = bytearray(objects[k])
        if 0 <= off < len(b):
            b[off] ^= 0xFF
            objects[k] = bytes(b)
        return 200, b"ok"
    return None


def async_build_range_headers(lo, hi_clamped, total, mode):
    if mode == "missing":
        return {}
    if mode == "malformed":
        return {"Content-Range": "bytes invalid-range"}
    if mode == "wrong_start":
        return {"Content-Range": "bytes %d-%d/%d" % (lo + 1, hi_clamped, total)}
    if mode == "wrong_end":
        return {"Content-Range": "bytes %d-%d/%d" % (lo, hi_clamped + 1, total)}
    return {"Content-Range": "bytes %d-%d/%d" % (lo, hi_clamped, total)}


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *args):
        pass

    def reply(self, code, body=b"", headers=None, length=None):
        try:
            self.send_response(code)
            for k, v in (headers or {}).items():
                self.send_header(k, v)
            self.send_header("Content-Length", str(len(body) if length is None else length))
            self.end_headers()
            if self.command != "HEAD":
                self.wfile.write(body)
        except (BrokenPipeError, ConnectionResetError, OSError):
            with lock:
                async_state["cancelled"] += 1

    def control(self, path):
        parts = path[len("/__ctl/"):].split("/")
        cmd, args = parts[0], parts[1:]
        resp = None
        with lock:
            if cmd == "fail":
                state["fail"] += [int(args[0])] * int(args[1])
            elif cmd == "range200":
                state["range200"] = args[0] == "1"
            elif cmd == "key":
                state["key"] = args[0] if args else ""
            elif cmd == "page":
                state["page"] = int(args[0])
            elif cmd == "token":
                state["token"] = int(args[0])
            elif cmd == "put":
                objects["/" + "/".join(args)] = b"orphan"
            elif cmd == "keys":
                resp = (200, "".join(k + "\n" for k in sorted(objects)).encode())
            elif cmd == "count":
                resp = (200, str(state["count"].get(args[0], 0)).encode())
            else:
                resp = async_control(cmd, args)
        if resp is not None:
            return self.reply(resp[0], resp[1])
        self.reply(200, b"ok")

    def listing_body(self, query):
        prefix = query.get("prefix", [""])[0]
        bucket = self.path.split("?")[0].rstrip("/")
        keys = sorted(k for k in objects if k.startswith(bucket + "/") and k[len(bucket) + 1:].startswith(prefix))
        start = int(query["continuation-token"][0].split("x")[0][1:]) if "continuation-token" in query else 0
        page = keys[start:start + state["page"]]
        more = start + state["page"] < len(keys)
        xml = "<ListBucketResult>" + "".join("<Contents><Key>%s</Key></Contents>" % k[len(bucket) + 1:] for k in page)
        xml += "<IsTruncated>%s</IsTruncated>" % ("true" if more else "false")
        if more:
            token = "T%d" % (start + state["page"])
            xml += "<NextContinuationToken>%s</NextContinuationToken>" % (token + "x" * max(0, state["token"] - len(token)))
        return 200, (xml + "</ListBucketResult>").encode(), {"Content-Type": "application/xml"}

    def multipart_complete_locked(self, path, query, body):
        uid = query["uploadId"][0]
        up = uploads.get(uid)
        if up is None or up["path"] != path:
            return 404, b"<Error><Code>NoSuchUpload</Code></Error>", None
        if self.headers.get("x-amz-content-sha256") != hashlib.sha256(body).hexdigest():
            return 400, b"<Error><Code>XAmzContentSHA256Mismatch</Code></Error>", None
        parts = re.findall(r"<Part><PartNumber>(\d+)</PartNumber><ETag>\"?([^\"<]+)\"?</ETag></Part>", body.decode())
        if not parts:
            return 400, b"<Error><Code>MalformedXML</Code></Error>", None
        chunks = []
        for num_s, etag in parts:
            got = up["parts"].get(int(num_s))
            if got is None or got[1] != etag:
                return 400, b"<Error><Code>InvalidPart</Code></Error>", None
            chunks.append(got[0])
        data = b"".join(chunks)
        del uploads[uid]
        objects[path] = data
        etag = hashlib.md5(data).hexdigest()
        return (200,
                ("<CompleteMultipartUploadResult><ETag>\"%s\"</ETag></CompleteMultipartUploadResult>" % etag).encode(),
                {"Content-Type": "application/xml"})

    def wait_range_gates(self, lo, rlen):
        with lock:
            async_state["inflight"] += 1
            if async_state["inflight"] > async_state["max_inflight"]:
                async_state["max_inflight"] = async_state["inflight"]
            b_n = async_state["barrier_n"]
            b_gen = async_state["barrier_gen"]
            b_ms = async_state["barrier_ms"]
            b_min_off = async_state["barrier_min_off"]
            b_min_len = async_state["barrier_min_len"]
            if b_n > 0 and lo >= b_min_off and rlen >= b_min_len:
                async_state["barrier_arrived"] += 1
                if async_state["barrier_arrived"] >= b_n:
                    async_state["barrier_n"] = 0
                    async_cond.notify_all()
                else:
                    deadline = time.monotonic() + b_ms / 1000.0
                    while async_state["barrier_n"] > 0 and async_state["barrier_gen"] == b_gen and time.monotonic() < deadline:
                        async_cond.wait(timeout=min(0.02, max(0.0, deadline - time.monotonic())))
                        if peer_closed(self.connection):
                            async_state["cancelled"] += 1
                            return False
            h_min = async_state["hold_min_off"]
            h_min_len = async_state["hold_min_len"]
            h_gen = async_state["hold_gen"]
            h_ms = async_state["hold_ms"]
            if h_min is not None and lo >= h_min and rlen >= h_min_len:
                deadline = time.monotonic() + h_ms / 1000.0
                while async_state["hold_min_off"] is not None and async_state["hold_gen"] == h_gen and time.monotonic() < deadline:
                    async_cond.wait(timeout=min(0.02, max(0.0, deadline - time.monotonic())))
                    if peer_closed(self.connection):
                        async_state["cancelled"] += 1
                        return False
        return True

    def handle_any(self):
        path = self.path.split("?")[0]
        if path.startswith("/__ctl/"):
            return self.control(path)
        query = urllib.parse.parse_qs(urllib.parse.urlparse(self.path).query, keep_blank_values=True)
        length = int(self.headers.get("Content-Length") or 0)
        body = self.rfile.read(length) if length else b""
        resp = None
        range_plan = None
        with lock:
            state["count"][self.command] = state["count"].get(self.command, 0) + 1
            if state["fail"]:
                resp = (state["fail"].pop(0), b"<Error><Code>SlowDown</Code></Error>", None, None)
            else:
                key = re.search(r"Credential=([^/]+)/", self.headers.get("Authorization", ""))
                if state["key"] and (key is None or key.group(1) != state["key"]):
                    resp = (403, b"<Error><Code>ExpiredToken</Code></Error>", None, None)
                elif self.command == "POST":
                    if "uploads" in query:
                        state["next_upload"] += 1
                        uid = "u%d" % state["next_upload"]
                        uploads[uid] = {"path": path, "parts": {}}
                        resp = (200, ("<InitiateMultipartUploadResult><UploadId>%s</UploadId></InitiateMultipartUploadResult>" % uid).encode(),
                                {"Content-Type": "application/xml"}, None)
                    elif "uploadId" in query:
                        c, b, h = self.multipart_complete_locked(path, query, body)
                        resp = (c, b, h, None)
                    else:
                        resp = (400, b"<Error><Code>InvalidRequest</Code></Error>", None, None)
                elif self.command == "PUT":
                    if self.headers.get("x-amz-content-sha256") != hashlib.sha256(body).hexdigest():
                        resp = (400, b"<Error><Code>XAmzContentSHA256Mismatch</Code></Error>", None, None)
                    else:
                        etag = hashlib.md5(body).hexdigest()
                        if "uploadId" in query and "partNumber" in query:
                            uid = query["uploadId"][0]
                            up = uploads.get(uid)
                            if up is None or up["path"] != path:
                                resp = (404, b"<Error><Code>NoSuchUpload</Code></Error>", None, None)
                            else:
                                up["parts"][int(query["partNumber"][0])] = (body, etag)
                                resp = (200, b"", {"ETag": '"%s"' % etag}, None)
                        else:
                            objects[path] = body
                            resp = (200, b"", {"ETag": '"%s"' % etag}, None)
                elif self.command == "DELETE":
                    if "uploadId" in query:
                        uploads.pop(query["uploadId"][0], None)
                    else:
                        objects.pop(path, None)
                    resp = (204, b"", None, None)
                elif self.command == "GET" and "list-type" in query:
                    c, b, h = self.listing_body(query)
                    resp = (c, b, h, None)
                else:
                    data = objects.get(path)
                    if data is None:
                        resp = (404, b"<Error><Code>NoSuchKey</Code></Error>", None, None)
                    elif self.command == "HEAD":
                        resp = (200, b"", {"ETag": '"%s"' % hashlib.md5(data).hexdigest()}, len(data))
                    else:
                        rng = re.match(r"bytes=(\d+)-(\d+)", self.headers.get("Range", ""))
                        if rng is None:
                            resp = (200, data, None, None)
                        else:
                            lo, hi = int(rng.group(1)), int(rng.group(2))
                            if lo >= len(data):
                                resp = (416, b"", None, None)
                            elif state["range200"] and lo > 0:
                                resp = (200, data[:hi - lo + 1], None, None)
                            else:
                                hi_c = min(hi, len(data) - 1)
                                async_state["trace"].append((path, lo, hi_c - lo + 1))
                                hdrs = async_build_range_headers(lo, hi_c, len(data), async_state["bad_cr"])
                                range_plan = (lo, data[lo:hi_c + 1], hdrs)
        if resp is not None:
            return self.reply(resp[0], resp[1], resp[2], resp[3])
        lo, chunk, hdrs = range_plan
        try:
            if not self.wait_range_gates(lo, len(chunk)):
                return
            self.reply(206, chunk, hdrs)
        finally:
            with lock:
                async_state["inflight"] -= 1

    do_GET = do_POST = do_PUT = do_HEAD = do_DELETE = handle_any


_srv = ThreadingHTTPServer(("127.0.0.1", int(sys.argv[1])), Handler)
if len(sys.argv) > 2:
    _pf = sys.argv[2]
    _tmp = _pf + ".tmp"
    with open(_tmp, "w") as _f:
        _f.write(f"{_srv.server_address[1]}\n")
    os.replace(_tmp, _pf)
_srv.serve_forever()
