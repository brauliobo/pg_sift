#!/usr/bin/env python3
"""part-pages.py RELATION NAME: keeps the pages of the parts of a Format 2 relation file in NAME.pages, and what their ZSTD frames decompress to in NAME.frames. Needs Python 3.14."""
import struct
import sys
from compression.zstd import ZstdDecompressor, ZstdError

BLOCK, DATA, SPECIAL = 8192, 24, 8176
PART_HEADER, DATA_PAGE, EXTENT_LIST, PACKED = 34, 4, 35, 43
FRAME = b"\x28\xb5\x2f\xfd"


def crc32c(data):
    crc = 0xFFFFFFFF
    for byte in data:
        crc ^= byte
        for _ in range(8):
            crc = crc >> 1 ^ 0x82F63B78 * (crc & 1)
    return crc ^ 0xFFFFFFFF


def frames(run):
    at = run.find(FRAME)
    while at >= 0:
        reader = ZstdDecompressor()
        try:
            raw = reader.decompress(run[at:])
        except ZstdError:
            raw = b""
        if reader.eof:
            stored = run[at:len(run) - len(reader.unused_data)]
            yield stored, raw
            at += len(stored) - 1
        at = run.find(FRAME, at + 1)


def main(relation, name):
    with open(relation, "rb") as f:
        image = f.read()
    pages = [(block, image[block * BLOCK:][:BLOCK]) for block in range(len(image) // BLOCK)]
    kinds = {block: struct.unpack_from("<H", page, SPECIAL)[0] for block, page in pages}
    with open(f"{name}.pages", "wb") as f:
        for block, page in pages:
            if kinds[block] in (PART_HEADER, DATA_PAGE, EXTENT_LIST, PACKED):
                f.write(struct.pack("<I", block) + page)
    stream = b"".join(page[DATA:SPECIAL] for block, page in pages if kinds[block] == DATA_PAGE)
    headers = [page[DATA:SPECIAL] for block, page in pages if kinds[block] == PART_HEADER]
    with open(f"{name}.frames", "wb") as f:
        for run in [stream, *headers]:
            for stored, raw in frames(run):
                f.write(struct.pack("<III", crc32c(stored), len(stored), len(raw)) + raw)


if __name__ == "__main__":
    main(*sys.argv[1:])
