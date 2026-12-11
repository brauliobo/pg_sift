#!/usr/bin/env python3
import os
import stat
import sys


def tree_bytes(path, seen):
    try:
        info = os.lstat(path)
        allocated = info.st_blocks * 512
        if stat.S_ISDIR(info.st_mode):
            with os.scandir(path) as entries:
                return allocated + sum(tree_bytes(entry.path, seen) for entry in entries)
        if info.st_nlink > 1:
            key = (info.st_dev, info.st_ino)
            if key in seen:
                return 0
            seen.add(key)
        return allocated
    except FileNotFoundError:
        return 0  # lanes create and remove files during sampling


if __name__ == '__main__':
    print(tree_bytes(sys.argv[1], set()) // (1024 * 1024))
