def temporary_output(words, i):
    if words[i:i + 2] != ["&", "mut"]:
        return False
    i += 2
    if words[i:i + 2] == ["opt_ptr", "("]:
        return True
    while i + 2 < len(words) and words[i + 1] == ".":
        i += 2
        if words[i] == "cast":
            while i < len(words) and words[i] not in ("(", ")", ";", ",", "}"):
                i += 1
            return words[i:i + 2] == ["(", ")"] and words[i + 2:i + 3] != ["."]
    return False


def pointer_casts(src):
    words = src.words
    for i, word in enumerate(words):
        if word in ("p2u", "u2p", "pg_ptr", "ptr_u") or (
            word == "as" and words[i+1:i+4] == ["usize", "as", "u64"]
        ):
            yield src.lines[i]
