"""Turns cases.txt into the test mod's cases.lua (run by hand).

Each case becomes {"<expression>", "<flag>", function() return <expression> end}.
"""
import pathlib

HERE = pathlib.Path(__file__).resolve().parent
OUT = HERE / "mod" / "flux_luaprobe" / "luaprobe" / "cases.lua"


def quote(text: str) -> str:
    level = "="
    while "]" + level + "]" in text:
        level += "="
    return f"[{level}[{text}]{level}]"


def build() -> str:
    lines = ["-- Generated from tests/lua/cases.txt by build.py.", "probeCases = {}"]
    section, seen = None, {}
    for number, raw in enumerate((HERE / "cases.txt").read_text(encoding="utf-8").splitlines(), 1):
        line = raw.strip()
        if not line or line.startswith("# "):
            continue
        if line.startswith("[") and line.endswith("]") and line[1:-1].isalnum():
            if section:
                lines.append("}")
            section, seen = line[1:-1], {}
            lines.append(f"probeCases.{section} = {{")
            continue
        flag, code = "", line
        if line[:2] in ("~ ", "! "):
            flag, code = line[0], line[2:].strip()
        # The same expression may run twice (before and after a change).
        seen[code] = seen.get(code, 0) + 1
        name = code if seen[code] == 1 else f"{code}  #{seen[code]}"
        body = code if flag == "!" else f"return {code}"
        lines.append(f"  {{ {quote(name)}, {quote(flag)}, function() {body} end }}, -- {number}")
    lines.append("}")
    return "\n".join(lines) + "\n"


if __name__ == "__main__":
    OUT.write_text(build(), encoding="utf-8", newline="\n")
    print(f"{OUT.name}: {sum(1 for _ in OUT.open(encoding='utf-8'))} lines")
