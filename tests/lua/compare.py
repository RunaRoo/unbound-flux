"""Compare the Lua probe of a Vanilla and a Flux server.

usage: python -B compare.py vanilla.log flux.log [--all] [--kind K] [--grep TEXT] [--limit N] [--summary]

Lines are matched by script
kind and case. Reported: functions only one side has, an answer against an
error, other values. A different error text alone is only counted.
"""
import argparse, collections, pathlib, re, sys

ap = argparse.ArgumentParser()
ap.add_argument("logs", nargs=2)
ap.add_argument("--kind")
ap.add_argument("--grep")
ap.add_argument("--limit", type=int, default=60)
ap.add_argument("--width", type=int, default=220)
ap.add_argument("--summary", action="store_true")
ap.add_argument("--all", action="store_true", help="also cases listed in expected.txt")
a = ap.parse_args()
here = pathlib.Path(__file__).resolve().parent


def load(path):
    out, seen = collections.OrderedDict(), collections.Counter()
    for line in open(path, encoding="utf8", errors="replace"):
        at = line.find("LUAPROBE|")
        if at < 0:
            continue
        kind, rest = line[at + 9:].rstrip("\r\n").split("|", 1)
        m = re.match(r"(.*)\|(ok|err|shape)\|(.*)$", rest) or re.match(r"(.*?)\|(ok|err|shape)\|(.*)$", rest)
        if not m:
            continue
        # The first split that names a status is the right one.
        m = re.match(r"(.*?)\|(ok|err|shape)\|(.*)$", rest)
        key = (kind, m[1])
        seen[key] += 1
        # A script made again (an item builder, a respawn) repeats its cases.
        if seen[key] == 1:
            out[key] = (m[2], m[3])
    return out


files = a.logs
vanilla, flux = load(files[0]), load(files[1])
expected = []
for line in (here / "expected.txt").read_text(encoding="utf8").splitlines() if (here / "expected.txt").exists() else []:
    if line.strip() and not line.startswith("#"):
        kind, pattern = line.split("|", 1)
        expected.append((re.compile(kind.strip() or ".*"), re.compile(pattern.split("  #")[0].strip())))


def is_expected(key):
    return any(k.fullmatch(key[0]) and p.search(key[1]) for k, p in expected)


def numbers(text):
    return re.sub(r"(-?[\d.]+(?:e[+-]?\d+)?)f", r"\1", text)


NUMBER = re.compile(r"-?\d+(?:\.\d+)?(?:e[+-]?\d+)?")


def display(text):
    """Lua objects print as userdata in Vanilla, as tables in Flux."""
    return re.sub(r"\{\w+=<function>(?:,\w+=<function>)*\}", "<userdata>", text)


def rounded_same(v, f):
    """Equal but for the last printed digit of some numbers."""
    if NUMBER.split(v) != NUMBER.split(f):
        return False
    return all(abs(float(x) - float(y)) <= 2e-4 * max(abs(float(x)), abs(float(y))) and ("." in x) == ("." in y) or x == y
               for x, y in zip(NUMBER.findall(v), NUMBER.findall(f)))


groups, hidden, texts, same = collections.OrderedDict(), 0, 0, 0
kinds = {k for k, _ in vanilla} & {k for k, _ in flux}
for name in "only Vanilla has|only Flux has|Flux fails|Vanilla fails|int or float|value".split("|"):
    groups[name] = []
for key in list(vanilla) + [k for k in flux if k not in vanilla]:
    if key[0] not in kinds or a.kind and key[0] != a.kind or a.grep and a.grep not in key[1]:
        continue
    v, f = vanilla.get(key), flux.get(key)
    if v == f or v and f and v[0] == f[0] == "ok" and rounded_same(display(v[1]), display(f[1])):
        same += 1
        continue
    if v and f and v[0] == f[0] == "err":
        texts += 1
        continue
    if not a.all and is_expected(key):
        hidden += 1
        continue
    if f is None:
        group = "only Vanilla has"
    elif v is None:
        group = "only Flux has"
    elif f[0] == "err":
        group = "Flux fails"
    elif v[0] == "err":
        group = "Vanilla fails"
    elif numbers(v[1]) == numbers(f[1]):
        group = "int or float"
    else:
        group = "value"
    groups[group].append((key, v, f))


def focus(v, f):
    """The part of two long answers around the first difference."""
    if max(len(v), len(f)) <= a.width:
        return v, f
    i = next((i for i, (x, y) in enumerate(zip(v, f)) if x != y), min(len(v), len(f)))
    i = max(0, i - 60)
    return tuple(("..." if i else "") + t[i:i + a.width] for t in (v, f))


sys.stdout.reconfigure(encoding="utf8", errors="replace")
print(f"Vanilla {files[0]}\nFlux    {files[1]}")
missing = {k for k, _ in vanilla} ^ {k for k, _ in flux}
if missing:
    print("ONLY ON ONE SIDE (not compared):", ", ".join(sorted(missing)))
for group, rows in groups.items():
    print(f"\n== {group}: {len(rows)}")
    if a.summary:
        count = collections.Counter(re.match(r"(?:global )?([\w.:]*)", k[1])[1] or "(expression)" for k, _, _ in rows)
        print("   " + ", ".join(f"{n} {c}" for n, c in count.most_common(80)))
        continue
    for (kind, case), v, f in rows[:a.limit]:
        print(f"[{kind}] {case[:a.width]}")
        if v and f:
            x, y = focus(v[1], f[1])
            print(f"    V {v[0]} {x}\n    F {f[0]} {y}")
    if len(rows) > a.limit:
        print(f"   ... {len(rows) - a.limit} more")
total = sum(map(len, groups.values()))
print(f"\nsame {same}, only the error text differs {texts}, expected {hidden}, DIFFERENT {total}")
sys.exit(1 if total or missing else 0)
