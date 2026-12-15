#!/usr/bin/env python3
# A path style S3 store in memory for the tests of the s3:// backend: PUT, GET with Range, HEAD, DELETE and ListObjectsV2 with pages. It checks the access key of the Authorization header
# against the one the test sets and answers 403 ExpiredToken to any other. The test steers it with GET /__ctl/<command>/<argument>:
#   fail/<status>/<n>      the next n object requests answer <status>
#   range200/<0|1>         a GET with a Range that starts past byte 0 answers 200 and the bytes from byte 0
#   bad_range/<0|1>        a Range GET answers 206 with a shifted Content-Range header
#   key/<id>               the access key that is valid now ("" accepts any)
#   page/<n>               keys per page of a listing
#   token/<n>              the length of the continuation token of a listing
#   put/<key>              stores a small object at <key> (a path below the bucket)
#   flip/<off>/<key>       flips one byte at <off> in the stored object at <key>
#   keys                   the keys that are stored, one per line
#   count/<method>         how many requests of the method came
#   trace                  GET traces: "<path> <off> <len> <status>" one per line
#   concurrency            "<active> <max_inflight>"
#   barrier/<n>            completion barrier for n concurrent object GETs (0 clears)
#   delay/<ms>             delay in ms before sending GET body (outside global lock)
#   reset_stats            resets counts, GET traces, and concurrency counters
import hashlib
import re
import sys
import threading
import time
import urllib.parse
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

lock = threading.Lock()
objects = {}
uploads = {}
state = {
    "fail": [],
    "range200": False,
    "bad_range": False,
    "key": "",
    "page": 1000,
    "token": 0,
    "count": {},
    "next_upload": 0,
    "get_trace": [],
    "active": 0,
    "max_inflight": 0,
    "barrier": None,
    "delay_ms": 0,
}


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *args):
        pass

    def reply(self, code, body=b"", headers=None, length=None):
        self.send_response(code)
        for k, v in (headers or {}).items():
            self.send_header(k, v)
        self.send_header("Content-Length", str(len(body) if length is None else length))
        self.end_headers()
        if self.command != "HEAD":
            self.wfile.write(body)

    def control(self, path):
        parts = path[len("/__ctl/"):].split("/")
        cmd, args = parts[0], parts[1:]
        resp = b"ok"
        with lock:
            if cmd == "fail":
                state["fail"] += [int(args[0])] * int(args[1])
            elif cmd == "range200":
                state["range200"] = args[0] == "1"
            elif cmd == "bad_range":
                state["bad_range"] = args[0] == "1"
            elif cmd == "key":
                state["key"] = args[0] if args else ""
            elif cmd == "page":
                state["page"] = int(args[0])
            elif cmd == "token":
                state["token"] = int(args[0])
            elif cmd == "put":
                objects["/" + "/".join(args)] = b"orphan"
            elif cmd == "flip":
                off = int(args[0])
                k = "/" + "/".join(args[1:])
                if k in objects and 0 <= off < len(objects[k]):
                    b = bytearray(objects[k])
                    b[off] ^= 0xFF
                    objects[k] = bytes(b)
                else:
                    resp = b"missing"
            elif cmd == "keys":
                resp = "".join(k + "\n" for k in sorted(objects)).encode()
            elif cmd == "count":
                resp = str(state["count"].get(args[0], 0)).encode()
            elif cmd == "trace":
                resp = "".join("%s %d %d %d\n" % t for t in state["get_trace"]).encode()
            elif cmd == "concurrency":
                resp = ("%d %d" % (state["active"], state["max_inflight"])).encode()
            elif cmd == "barrier":
                n = int(args[0])
                if state["barrier"] is not None:
                    state["barrier"].abort()
                state["barrier"] = threading.Barrier(n) if n > 1 else None
            elif cmd == "delay":
                state["delay_ms"] = int(args[0])
            elif cmd == "reset_stats":
                state["count"] = {}
                state["get_trace"] = []
                state["max_inflight"] = state["active"]
        self.reply(200, resp)

    def build_listing(self, query):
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
        return (200, (xml + "</ListBucketResult>").encode(), {"Content-Type": "application/xml"}, None)

    def build_multipart_complete(self, path, query, body):
        uid = query["uploadId"][0]
        up = uploads.get(uid)
        if up is None or up["path"] != path:
            return (404, b"<Error><Code>NoSuchUpload</Code></Error>", None, None)
        if self.headers.get("x-amz-content-sha256") != hashlib.sha256(body).hexdigest():
            return (400, b"<Error><Code>XAmzContentSHA256Mismatch</Code></Error>", None, None)
        parts = re.findall(r"<Part><PartNumber>(\d+)</PartNumber><ETag>\"?([^\"<]+)\"?</ETag></Part>", body.decode())
        if not parts:
            return (400, b"<Error><Code>MalformedXML</Code></Error>", None, None)
        chunks = []
        for num_s, etag in parts:
            got = up["parts"].get(int(num_s))
            if got is None or got[1] != etag:
                return (400, b"<Error><Code>InvalidPart</Code></Error>", None, None)
            chunks.append(got[0])
        data = b"".join(chunks)
        del uploads[uid]
        objects[path] = data
        etag = hashlib.md5(data).hexdigest()
        return (200, ("<CompleteMultipartUploadResult><ETag>\"%s\"</ETag></CompleteMultipartUploadResult>" % etag).encode(),
                {"Content-Type": "application/xml"}, None)

    def handle_any(self):
        path = self.path.split("?")[0]
        if path.startswith("/__ctl/"):
            return self.control(path)
        query = urllib.parse.parse_qs(urllib.parse.urlparse(self.path).query, keep_blank_values=True)
        length = int(self.headers.get("Content-Length") or 0)
        body = self.rfile.read(length) if length else b""
        barrier = None
        delay_ms = 0
        resp = None
        with lock:
            state["active"] += 1
            if state["active"] > state["max_inflight"]:
                state["max_inflight"] = state["active"]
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
                        resp = self.build_multipart_complete(path, query, body)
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
                    resp = self.build_listing(query)
                else:
                    data = objects.get(path)
                    if data is None:
                        resp = (404, b"<Error><Code>NoSuchKey</Code></Error>", None, None)
                    elif self.command == "HEAD":
                        resp = (200, b"", {"ETag": '"%s"' % hashlib.md5(data).hexdigest()}, len(data))
                    else:
                        barrier = state["barrier"]
                        delay_ms = state["delay_ms"]
                        rng = re.match(r"bytes=(\d+)-(\d+)", self.headers.get("Range", ""))
                        if rng is None:
                            state["get_trace"].append((path, 0, len(data), 200))
                            resp = (200, data, None, None)
                        else:
                            lo, hi = int(rng.group(1)), int(rng.group(2))
                            if lo >= len(data):
                                state["get_trace"].append((path, lo, 0, 416))
                                resp = (416, b"", None, None)
                            elif state["range200"] and lo > 0:
                                chunk = data[:hi - lo + 1]
                                state["get_trace"].append((path, lo, len(chunk), 200))
                                resp = (200, chunk, None, None)
                            else:
                                end = min(hi, len(data) - 1)
                                chunk = data[lo:end + 1]
                                if state["bad_range"]:
                                    cr = "bytes %d-%d/%d" % (lo + 1, end + 1, len(data))
                                else:
                                    cr = "bytes %d-%d/%d" % (lo, end, len(data))
                                state["get_trace"].append((path, lo, len(chunk), 206))
                                resp = (206, chunk, {"Content-Range": cr}, None)
        # Perform blocking barrier/delay/socket I/O completely outside the global lock
        try:
            if barrier is not None:
                try:
                    barrier.wait(timeout=10)
                except threading.BrokenBarrierError:
                    pass
            if delay_ms > 0:
                time.sleep(delay_ms / 1000.0)
            self.reply(*resp)
        finally:
            with lock:
                state["active"] -= 1

    do_GET = do_POST = do_PUT = do_HEAD = do_DELETE = handle_any


ThreadingHTTPServer(("127.0.0.1", int(sys.argv[1])), Handler).serve_forever()
