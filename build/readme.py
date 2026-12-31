"""Turns README.md into the plain text that goes into the ZIPs. Usage: readme.py <title>"""
import re, sys, textwrap

def plain(s):
    s = re.sub(r"\[([^]]+)\]\((https?://[^)]+)\)", r"\1 (\2)", s)
    return s.replace("**", "").replace("`", "")

def wrap(s, first="", rest=""):
    return textwrap.fill(plain(s), 78, initial_indent=first, subsequent_indent=rest,
                         break_long_words=False, break_on_hyphens=False)

out, table, code = [], [], False
def flush():
    rows = [[plain(c.strip()) for c in r.strip("|").split("|")] for r in table[2:]]
    width = max((len(r[0]) for r in rows), default=0) + 4
    for a, b in rows:
        out.append(wrap(b, "  " + a.ljust(width), " " * (width + 2)))
    table.clear()

for line in open("README.md", encoding="utf-8").read().splitlines():
    if table and not line.startswith("|"):
        flush()
    if line.startswith("```"):
        code = not code
    elif code:
        out.append("  " + line)
    elif line.startswith("|"):
        table.append(line)
    elif line == "## Build":
        break
    elif line.startswith("# "):
        out.append(sys.argv[1])
    elif line.startswith("## "):
        out.append(line[3:].upper())
    elif m := re.match(r"(\d\.|-) ", line):
        out.append(wrap(line[m.end():], m[0], " " * m.end()))
    else:
        out.append(wrap(line) if line else "")
print(re.sub(r"\n{3,}", "\n\n", "\n".join(out)).strip())
