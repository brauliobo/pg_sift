#!/usr/bin/env python3
"""A text corpus and queries over it, the same bytes in each run: for comparisons of two builds and for timings.

    corpus.py docs COUNT      id TAB text, one document on a line, as LOAD DATA reads it
    corpus.py queries COUNT   one SiftQL query on a line, of every kind the language has

Words follow Zipf's law, as those of a natural text do. The lengths of the documents are log-normal: most have tens of words, some have
thousands. One document in twelve is Greek, Cyrillic, Chinese or Japanese, or mixes them with Latin words.
"""
import random
import sys
from bisect import bisect
from itertools import accumulate

SEED = 20240229
WORDS = 40000
SYLLABLES = "ba be bi bo bu ca ce co cu da de di do du fa fe fi fo ga ge go gu ha he hi ho ja jo ka ke ki la le li lo lu ma me mi mo mu na ne ni no nu pa pe pi po ra re ri ro ru sa se si so su ta te ti to tu va ve vi vo wa we wi xa ya yo za zo".split()
ENDINGS = ["", "", "", "s", "n", "r", "ing", "ed", "tion", "ly", "é", "ño", "ß", "-x", "'s", "42"]
OTHERS = {
    "greek": "αβγδεζηθικλμνξοπρστυφχψω",
    "cyrillic": "абвгдежзиклмнопрстуфхцчшщыэюя",
    "han": "的一是不了人我在有他这中大来上国个到说们为子和你地出道也时年得就那要下以生会自着去之过家学对可她里后小么心多天而能好都然没日于起还发成事",
    "kana": "あいうえおかきくけこさしすせそたちつてとなにぬねのはひふへほまみむめもやゆよらりるれろわをんアイウエオカキクケコサシスセソ",
}


def vocabulary(dice):
    words, seen = [], set()
    while len(words) < WORDS:
        size = 1 + min(int(dice.expovariate(0.9)), 4) + (len(words) > 200)
        word = "".join(dice.choice(SYLLABLES) for _ in range(size)) + dice.choice(ENDINGS)
        if word not in seen:
            seen.add(word)
            words.append(word.capitalize() if dice.random() < 0.05 else word)
    return words, list(accumulate(1 / (rank + 2.7) for rank in range(WORDS)))


def documents(count):
    dice = random.Random(SEED)
    words, weights = vocabulary(random.Random(SEED + 1))
    pick = lambda n: dice.choices(words, cum_weights=weights, k=n)
    for number in range(1, count + 1):
        size = max(1, min(int(dice.lognormvariate(3.6, 1.1)), 6000))
        text = pick(size)
        if number % 12 == 0:
            letters = OTHERS[dice.choice(sorted(OTHERS))]
            foreign = ["".join(dice.choices(letters, k=dice.randint(1, 7))) for _ in range(max(1, size // 2))]
            text = foreign + text[: size // dice.choice([1, 3, size])]
            dice.shuffle(text)
        for at in range(dice.randint(5, 14), len(text), 12):
            text[at] += dice.choice([".", ",", ";", "?", ")", " -", ":"])
        yield number, " ".join(text)


def queries(count):
    dice = random.Random(SEED + 2)
    words, weights = vocabulary(random.Random(SEED + 1))
    texts = [text.split() for _, text in documents(400)]
    plain = [word.strip("'-").lower() for word in words if word.isascii() and word.isalnum()]
    word = lambda: plain[min(bisect(weights, dice.random() * weights[-1] ** dice.choice([0.6, 1.0])), len(plain) - 1)]

    def phrase(size):
        while True:
            text = dice.choice(texts)
            at = dice.randrange(max(1, len(text) - size))
            found = [w for w in text[at : at + size] if w.isalnum()]
            if len(found) == size:
                return '"' + " ".join(found) + '"'

    kinds = [
        word,
        lambda: f"{word()} AND {word()}",
        lambda: f"{word()} OR {word()} OR {word()}",
        lambda: f"{word()} AND NOT {word()}",
        lambda: phrase(2),
        lambda: phrase(3),
        lambda: f"{word()[:3]}*",
        lambda: f"{word()[:2]}?{word()[:2]}*",
        lambda: f"{word()}~1",
        lambda: f"{word()}^3 OR {word()}",
        lambda: f"({word()} OR {word()}) AND ({word()} OR {phrase(2)})",
        lambda: f"{{{word()} {word()} {word()}}}",
        lambda: f"/{word()[:3]}[a-m]+/",
        lambda: "".join(dice.choices(OTHERS["han"], k=2)),
    ]
    for number in range(count):
        yield kinds[number % len(kinds)]()


def main():
    if len(sys.argv) != 3 or sys.argv[1] not in ("docs", "queries"):
        sys.exit(__doc__)
    out, count = sys.stdout, int(sys.argv[2])
    if sys.argv[1] == "docs":
        for number, text in documents(count):
            out.write(f"{number}\t{text}\n")
    else:
        out.writelines(query + "\n" for query in queries(count))


main()
