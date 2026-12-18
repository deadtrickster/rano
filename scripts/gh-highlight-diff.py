#!/usr/bin/env python3
"""Compare rano's syntax colouring with GitHub's, over a corpus of source files.

GitHub's Markdown API (`gh api markdown`, mode gfm) renders a fenced block with GitHub's
own highlighter and returns spans carrying its classes (`pl-c`, `pl-k`, `pl-c1`, ...).
rano's per-character captures come from `examples/highlight_classes.rs`. Both sides are
reduced to the same coarse categories and compared character by character.

What it is for: finding tokens one highlighter colours and the other leaves plain -
a missing capture in a grammar's query, which is how the C++ gaps were found. The two
colour the same token differently by design in places (GitHub paints `int` and `void`
as keywords, rano as types), so `differs` is counted but not treated as a failure.

    scripts/gh-highlight-diff.py <file>:<lang> [<file>:<lang> ...]
    scripts/gh-highlight-diff.py --self-test

`GH_DIFF_CLASSES` names a prebuilt `highlight_classes` binary; without it the script
builds and runs the example through cargo, from the repository root.
"""

import os
import subprocess
import sys
from collections import Counter
from html.parser import HTMLParser


def gh_html(code: str, lang: str) -> str:
    """GitHub's rendering of `code` as one fenced block in `lang`."""
    fence = "c++" if lang == "cpp" else lang
    text = f"```{fence}\n{code}\n```\n"
    out = subprocess.run(
        ["gh", "api", "markdown", "-f", f"text={text}", "-f", "mode=gfm",
         "-f", "context=deadtrickster/rano"],
        capture_output=True, text=True,
    )
    if out.returncode != 0:
        raise RuntimeError(out.stderr.strip()[:300])
    return out.stdout


class Spans(HTMLParser):
    """The text inside `<pre>`, each character paired with its innermost class."""

    def __init__(self):
        super().__init__(convert_charrefs=True)
        self.stack = []
        self.pre = 0
        self.chars = []

    def handle_starttag(self, tag, attrs):
        if tag == "pre":
            self.pre += 1
        elif tag == "span" and self.pre:
            self.stack.append(dict(attrs).get("class", ""))

    def handle_endtag(self, tag):
        if tag == "pre":
            self.pre -= 1
        elif tag == "span" and self.stack:
            self.stack.pop()

    def handle_data(self, data):
        if not self.pre:
            return
        cls = next((c for c in reversed(self.stack) if c), None)
        for ch in data:
            self.chars.append((ch, cls))


def gh_cat(cls):
    """GitHub's class as one of the coarse categories, or None for plain text.

    Per GitHub's Pygments map: `pl-c`/`pl-cm`/`pl-cs`/`pl-cp` comment; `pl-c1`
    constant (numbers are `pl-c1`); keyword is the explicit `pl-k`, `pl-kd`,
    `pl-kn`, `pl-kr`, `pl-kc`, `pl-kt`, `pl-kv`, `pl-ke` list, because `pl-kos`
    is Pygments' punctuation class, not a keyword; string is `pl-s*`, except
    `pl-smi` (a name) which is checked first as variable; function is `pl-en*`;
    variable is `pl-v*` and `pl-smi`; markup/meta is `pl-m*`, which stays
    `other` except `pl-mh` (markup.heading) as keyword.
    """
    if not cls:
        return None
    c = cls.split()[0]
    if c in ("pl-c", "pl-cm", "pl-cs", "pl-cp"):
        return "comment"
    if c == "pl-c1":
        return "constant"
    if c in ("pl-k", "pl-kd", "pl-kn", "pl-kr", "pl-kc", "pl-kt", "pl-kv",
             "pl-ke"):
        return "keyword"
    if c == "pl-smi":
        # A name, not a string: check it before the `pl-s` prefix.
        return "variable"
    if c.startswith("pl-s"):
        return "string"
    if c.startswith("pl-en"):
        return "function"
    if c.startswith("pl-v"):
        return "variable"
    if c == "pl-mh":
        # A markdown heading: rano paints headings' markers `@keyword`.
        return "keyword"
    return "other"


SELF_TEST = {
    "pl-c": "comment",
    "pl-c1": "constant",
    "pl-k": "keyword",
    "pl-kd": "keyword",
    "pl-kos": "other",
    "pl-s": "string",
    "pl-s1": "string",
    "pl-smi": "variable",
    "pl-en": "function",
    "pl-v": "variable",
    "pl-mh": "keyword",
    "pl-mi": "other",
    "pl-mdr": "other",
    "pl-nonexistent": "other",
}


def self_test():
    bad = [(cls, want, gh_cat(cls)) for cls, want in SELF_TEST.items()
           if gh_cat(cls) != want]
    for cls, want, got in bad:
        print(f"FAIL {cls}: want {want}, got {got}")
    if bad:
        return 1
    print(f"self-test ok: {len(SELF_TEST)} classes")
    return 0


# rano's capture names as the same categories (src/highlight.rs's table, one level out).
RANO = {
    "comment": "comment",
    "string": "string",
    "escape": "string",
    "number": "number",
    "constant": "constant",
    "property": "number",
    "type": "type",
    "constructor": "type",
    "label": "type",
    "keyword": "keyword",
    "include": "keyword",
    "preproc": "keyword",
    "variable.builtin": "keyword",
    "function": "function",
}


def rano_cat(name):
    if name is None:
        return None
    return RANO.get(name, RANO.get(name.split(".")[0], "other"))


def rano_rows(exe, lang, path):
    """rano's classes, one dict {col: name} per row."""
    cmd = [exe, lang, path] if exe else [
        "cargo", "run", "--quiet", "--example", "highlight_classes", "--", lang, path,
    ]
    out = subprocess.run(cmd, capture_output=True, text=True)
    if out.returncode != 0:
        raise RuntimeError(out.stderr.strip()[:300])
    rows = []
    for line in out.stdout.split("\n"):
        row = {}
        for part in line.split(","):
            if ":" in part:
                col, name = part.split(":", 1)
                row[int(col)] = name
        rows.append(row)
    return rows


def compare(exe, path, lang, scratch):
    src = "\n".join(open(path, encoding="utf-8", errors="replace").read().split("\n")[:80]) + "\n"
    tmp = os.path.join(scratch, "gh-diff-src." + lang)
    open(tmp, "w", encoding="utf-8").write(src)

    parsed = Spans()
    parsed.feed(gh_html(src, lang))
    gh_rows = [[]]
    for ch, cls in parsed.chars:
        if ch == "\n":
            gh_rows.append([])
        else:
            gh_rows[-1].append(gh_cat(cls))

    rows = rano_rows(exe, lang, tmp)
    lines = src.split("\n")
    both = miss = extra = differs = 0
    missed = Counter()
    for r, line in enumerate(lines):
        idx = rows[r] if r < len(rows) else {}
        g_row = gh_rows[r] if r < len(gh_rows) else []
        col = 0
        while col < len(line):
            # A space is not a colour: whitespace is left out of every count.
            if line[col] in " \t":
                col += 1
                continue
            g = g_row[col] if col < len(g_row) else None
            rn = rano_cat(idx.get(col))
            if g and rn:
                both += 1
                if g != rn and g != "variable" and rn not in ("type", "variable"):
                    differs += 1
            elif g and not rn:
                end = col
                while end < len(line):
                    if line[end] in " \t":
                        break
                    g2 = g_row[end] if end < len(g_row) else None
                    if not (g2 and not rano_cat(idx.get(end))):
                        break
                    end += 1
                missed[(line[col:end], g)] += 1
                miss += end - col
                col = end
                continue
            elif rn and not g:
                extra += 1
            col += 1
    return dict(chars=len(src), both=both, miss=miss, extra=extra,
                differs=differs, missed=missed)


def main():
    if len(sys.argv) >= 2 and sys.argv[1] == "--self-test":
        sys.exit(self_test())
    if len(sys.argv) < 2:
        sys.exit(__doc__)
    exe = os.environ.get("GH_DIFF_CLASSES")
    scratch = os.environ.get("TMPDIR", "/tmp")
    for pair in sys.argv[1:]:
        path, lang = pair.rsplit(":", 1)
        try:
            res = compare(exe, path, lang, scratch)
        except Exception as e:  # noqa: BLE001 - one bad file must not stop the corpus
            print(f"{path} [{lang}]: ERROR {e}")
            continue
        print(f"{path} [{lang}] chars={res['chars']} both={res['both']} "
              f"miss={res['miss']} extra={res['extra']} differs={res['differs']}")
        for (word, cls), n in res["missed"].most_common(8):
            print(f"    missed {n:3}x {cls:10} {word!r}")


if __name__ == "__main__":
    main()
