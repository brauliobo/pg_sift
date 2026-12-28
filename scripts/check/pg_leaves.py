"""Expand PostgreSQL leaf signatures for the C/Rust ABI comparison."""

import re


def c_leaves(source):
    source = re.sub(r'\bSIFT_PG_LEAF\(\s*(\w+)\s*,\s*(\([^;{}]*?\))\s*\)\s*\{',
                    r'SiftStatus\n\1\2\n{', source)
    return re.sub(r'\bSIFT_PG_END\b', '', source)


def rust_leaves(source):
    if 'pg_request!' in source:
        def request(match):
            args = []
            for field in filter(str.strip, match[2].split(',')):
                mode, name, ty = field.split(maxsplit=2)
                args.append(name + (' *mut ' if mode == 'out' else ' ') + ty)
            return 'sift_pg_base::pg_status! {\nfn ' + match[1] + '(' + ', '.join(args) + ');\n}'
        source = re.sub(r'pg_request!\(\s*\w+,\s*(\w+)([^;()]*)\);', request, source)
    if 'pg_extern!' in source:
        source = re.sub(r'sift_pg_base::pg_extern!\s*\{([^{}]*)\}', r'unsafe extern "C" {\1}', source)
    if 'pg_status!' in source:
        def status(block):
            def signature(match):
                args = match[2].rstrip().removesuffix(',')
                return match[1] + '(' + (args + ', ' if args else '') + 'err: *mut SiftErrBuf) -> SiftStatus;'
            return 'unsafe extern "C" {' + re.sub(r'(fn\s+\w+)\(([^;]*)\);', signature, block[1]) + '}'
        source = re.sub(r'sift_pg_base::pg_status!\s*\{([^{}]*)\}', status, source)
    return source
