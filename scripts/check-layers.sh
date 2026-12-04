#!/usr/bin/env bash
# ADR 0037 rule 1: inner layers never name outer ones, and domain and application do no I/O.
# Product code only: `tests.rs` files and inline `#[cfg(test)]` modules are skipped.
# Every `use` tree is expanded to full paths (`use crate::{infra::x, ..}` included, over any
# number of lines), and paths written inline in code are checked too. Comments and string
# literals are ignored. Exit 1 with one line per breach (file:line: path   <- rule).
# `scripts/check-layers.sh --self-test` checks the checker on planted examples. A leading `::`
# (`::std::fs`) and raw strings with any prefix (`r#"`, `br#"`, `cr#"`) are handled.
set -euo pipefail
cd "$(dirname "$0")/.."
exec python3 -I - "$@" <<'PY'
import pathlib, re, sys

LAYERS = ("domain", "application", "adapters", "infra")
# The old module paths `lib.rs` re-exports, by the layer they live in.
ALIASES = {
    "log": "domain", "registry": "domain", "limits": "domain",
    "app": "application", "commands": "application",
    "agent": "adapters", "mcp": "adapters", "openai": "adapters", "ui": "adapters",
    "transcript": "infra", "worktree": "infra", "writer_lock": "infra", "runner": "infra",
}
IO_CRATES = {"tokio", "reqwest", "crossterm", "ratatui", "notify_debouncer_mini", "libc"}
IO_STD = {"fs", "process", "net", "os", "env"}
# The clock is input too: `App::update` and the domain get the time in an event or argument.
# Matched by type name, however it was imported.
# Matched by the call, however its type was imported. A `// shortcut:` comment that mentions the
# clock, up to three lines above, excuses exactly one such call (the known ones in `application`).
# shortcut: a renamed import (`use std::time::Instant as T`) escapes; parse Rust if that happens.
# shortcut: the path matcher reads `x:: /* */ std ::fs` as `std::fs` (a false alarm only).
# shortcut: `generate`, `generate_with_source` and `elapsed` match any method of that name, called
# or passed (`x.m`, `T::m`); fine while no pure code in these layers has one.
CLOCK = re.compile(
    r"(?<![\w$])(?:SystemTime|Instant)\s*>?\s*::\s*now(?!\w)"
    r"|(?<![\w$])Ulid\s*>?\s*::\s*(?:new|with_source)(?!\w)"
    r"|(?:\.|::)\s*(?:generate|generate_with_source|elapsed)(?!\w)"
)
ROOTS = ("crate", "std") + tuple(sorted(IO_CRATES))


RAW = re.compile(r'[bc]?r(#*)"')
CHAR = re.compile(r"'(\\.|\\u\{[0-9a-fA-F]+\}|[^\\'])'")


def blank(text, markers=None):
    """Comments and string/char literals become spaces; newlines stay, so lines still count.
    `markers` collects the lines that are a `// shortcut:` comment and nothing else."""
    out, i, n = [], 0, len(text)
    keep = lambda chunk: "".join("\n" if c == "\n" else " " for c in chunk)
    while i < n:
        c = text[i]
        if text.startswith("//", i):
            j = text.find("\n", i)
            j = n if j < 0 else j
            own_line = text[text.rfind("\n", 0, i) + 1:i].strip() == ""
            if markers is not None and own_line and re.match(r"//\s*shortcut:.*\bclock\b", text[i:j]):
                markers.append(text.count("\n", 0, i) + 1)
            out.append(keep(text[i:j])); i = j
        elif text.startswith("/*", i):
            depth, j = 1, i + 2
            while j < n and depth:
                if text.startswith("/*", j): depth += 1; j += 2
                elif text.startswith("*/", j): depth -= 1; j += 2
                else: j += 1
            out.append(keep(text[i:j])); i = j
        elif (m := RAW.match(text, i)) and (i == 0 or not (text[i - 1].isalnum() or text[i - 1] == "_")):
            end = '"' + m.group(1)
            j = text.find(end, m.end())
            j = n if j < 0 else j + len(end)
            out.append(keep(text[i:j])); i = j
        elif c == '"':
            j = i + 1
            while j < n and text[j] != '"':
                j += 2 if text[j] == "\\" else 1
            out.append(keep(text[i:j + 1])); i = j + 1
        elif c == "'" and (m := CHAR.match(text, i)):
            out.append(keep(text[i:m.end()])); i = m.end()
        else:
            out.append(c); i += 1
    return "".join(out)


def drop_test_modules(text, spans=None):
    """Inline `#[cfg(test)] mod x { .. }` bodies become spaces (lines kept); `spans` collects
    their (first, last) lines."""
    test_mod = r"#\[cfg\(test\)\](?:\s*#\[[^\]]*\])*\s*(?:pub(?:\([^)]*\))?\s+)?mod\s+\w+\s*\{"
    for m in reversed(list(re.finditer(test_mod, text))):
        depth, j = 1, m.end()
        while j < len(text) and depth:
            depth += {"{": 1, "}": -1}.get(text[j], 0); j += 1
        if spans is not None:
            spans.append((text.count("\n", 0, m.start()) + 1, text.count("\n", 0, j) + 1))
        text = text[:m.start()] + "".join("\n" if c == "\n" else " " for c in text[m.start():j]) + text[j:]
    return text


def split_top(s):
    parts, depth, cur = [], 0, ""
    for c in s:
        if c == "{": depth += 1
        elif c == "}": depth -= 1
        if c == "," and depth == 0:
            parts.append(cur); cur = ""
        else:
            cur += c
    return [p for p in (x.strip() for x in parts + [cur]) if p]


def expand(tree):
    """`a::{b, c::{d, self}, e as f}` -> a::b, a::c::d, a::c, a::e."""
    tree = re.sub(r"\s*::\s*", "::", tree.strip()).removeprefix("::")
    tree = re.sub(r"\s+as\s+\w+$", "", tree)
    if "{" not in tree:
        return [tree]
    i = tree.index("{")
    prefix, inner = tree[:i].rstrip(":"), tree[i + 1:tree.rindex("}")]
    paths = []
    for item in split_top(inner):
        for p in expand(item):
            if p == "self": paths.append(prefix)
            elif p == "*": paths.append(prefix)
            else: paths.append(f"{prefix}::{p}" if prefix else p)
    return paths


def resolve(path, here):
    """`self::`/`super::` paths made absolute from module `here` (e.g. crate::adapters::agent)."""
    segs, base = path.split("::"), here.split("::")
    if segs[0] not in ("self", "super"):
        return path
    while segs and segs[0] in ("self", "super"):
        if segs.pop(0) == "super":
            base = base[:-1]
    return "::".join(base + segs)


def paths_in(code, here="crate"):
    """(line, path) for every `use` path and every path written inline."""
    found = []
    line_of = lambda pos: code.count("\n", 0, pos) + 1
    item = r"(?<![\w$])use\s+([^;$]+);"
    for m in re.finditer(item, code):
        try:
            paths = expand(m.group(1))
        except ValueError:
            continue  # not an import after all (a macro body); inline paths are still read
        for p in paths:
            found.append((line_of(m.start()), resolve(p, here)))
    for m in re.finditer(r"(?<!\w)(?<!::)(?:::)?(" + "|".join(ROOTS) + r")((?:\s*::\s*\w+)+)", code):
        found.append((line_of(m.start()), m.group(1) + re.sub(r"\s", "", m.group(2))))
    return found


def target(path):
    """(layer, module) a `crate::` path points into, or None."""
    segs = path.split("::")
    if segs[0] != "crate" or len(segs) < 2:
        return None
    if segs[1] in LAYERS:
        return segs[1], segs[2] if len(segs) > 2 else None
    if segs[1] in ALIASES:
        return ALIASES[segs[1]], segs[1]
    return None


def is_io(path):
    segs = path.split("::")
    return segs[0] in IO_CRATES or (segs[0] == "std" and len(segs) > 1 and segs[1] in IO_STD)


def breaches(layer, module, code, here="crate"):
    out = []
    if layer in ("domain", "application"):
        # By name, however it was imported (`use std::time;` then `time::Instant::now()`).
        for m in CLOCK.finditer(code):
            line = code.count("\n", 0, m.start()) + 1
            col = m.start() - code.rfind("\n", 0, m.start())
            call = re.sub(r"\s", "", m.group(0))
            out.append((line, f"{call} (col {col})", f"{layer} reads no clock"))
    for line, path in paths_in(code, here):
        t = target(path)
        if layer in ("domain", "application") and is_io(path):
            out.append((line, path, f"{layer} does no I/O"))
        elif t and layer == "domain" and t[0] != "domain":
            out.append((line, path, "domain names an outer layer"))
        elif t and layer == "application" and t[0] in ("adapters", "infra"):
            out.append((line, path, "application names adapters or infra"))
        elif t and layer == "adapters" and t[0] == "infra":
            out.append((line, path, "adapters name infra"))
        elif t and layer == "adapters" and t[0] == "adapters" and t[1] and module and t[1] != module:
            out.append((line, path, "adapters name each other"))
    return sorted(set(out))


def unmarked(found, markers, spans, layer="application"):
    """Drops the clock reads a `// shortcut:` comment excuses: one each, up to 3 lines below it,
    the oldest marker first. Markers inside skipped test modules (`spans`) excuse nothing."""
    if layer != "application":
        return found  # the domain gets no waivers
    markers = sorted(m for m in markers if not any(a <= m <= b for a, b in spans))
    out = []
    for b in sorted(found):
        near = [m for m in markers if b[0] - 3 <= m < b[0]] if b[2].endswith("reads no clock") else []
        if near:
            markers.remove(near[0])
        else:
            out.append(b)
    return out


def check_tree():
    failed = False
    for layer in LAYERS:
        for f in sorted((pathlib.Path("src") / layer).rglob("*.rs")):
            rel = f.relative_to(pathlib.Path("src") / layer)
            mods = [p.removesuffix(".rs") for p in rel.parts]
            if "tests" in mods:
                continue  # `tests.rs` and every module under it are test code
            if mods[-1] == "mod":
                mods = mods[:-1]
            module = mods[0] if mods else None
            here = "::".join(["crate", layer] + mods)
            markers, spans = [], []
            code = drop_test_modules(blank(f.read_text(), markers), spans)
            found = unmarked(breaches(layer, module, code, here), markers, spans, layer)
            for line, path, why in found:
                print(f"{f}:{line}: {path}   <- {why}")
                failed = True
    if not failed:
        print("layers: ok")
    return 1 if failed else 0


def self_test():
    cases = [  # (layer, module, code, expected number of breaches)
        ("domain", None, "use std::{fs, path::Path};", 1),
        ("domain", None, "use std::{\n    collections::BTreeMap,\n    process::Command,\n};", 1),
        ("domain", None, "use crate::{domain::transcript, infra::worktree};", 1),
        ("domain", None, "use crate::{domain::transcript::{self, Party}, log};", 0),
        ("domain", None, "use crate::transcript::Party;", 1),
        ("domain", None, "fn f() { let _ = std::fs::read(\"x\"); }", 1),
        ("domain", None, "// crate::infra::worktree is mentioned only here\nfn f() {}", 0),
        ("domain", None, "const S: &str = \"crate::infra::worktree\";", 0),
        ("domain", None, "#[cfg(test)]\nmod tests {\n    use std::fs;\n}", 0),
        ("application", None, "use crate::{app::Event, mcp::AskAnswer};", 1),
        ("application", None, "use ratatui::crossterm::event::KeyCode;", 1),
        ("adapters", "agent", "use crate::{adapters::mcp, domain::ask};", 1),
        ("adapters", "agent", "use crate::adapters::agent::Kind;", 0),
        ("adapters", "ui", "use crate::{\n    domain::turn::Outcome,\n    openai::estimate,\n};", 1),
        ("adapters", "agent", "use crate::infra::runner;", 1),
        ("infra", "runner", "use crate::{adapters::ui, app::App, domain::cli};", 0),
        ("domain", None, "use ::tokio::process::Command;", 1),
        ("domain", None, "fn f() { let _ = ::std::fs::read(\"x\"); }", 1),
        ("domain", None, "const C: &CStr = cr#\"a\"b\"#;\nuse std::fs;", 1),
        ("domain", None, "const B: &[u8] = br#\"a\"b\"#;\nuse std::fs;", 1),
        ("domain", None, "fn f() { crate::domain::cli::Kind::Claude; }", 0),
        ("domain", None, "macro_rules! m { (use $path:path) => { use $path; }; }\nuse std::path::Path;", 0),
        ("domain", None, "#[cfg(test)]\n#[allow(dead_code)]\nmod tests {\n    use std::{fs, path::Path};\n}", 0),
        ("domain", None, "const R: &str = r" + "#" * 45 + "\"a\"b\"" + "#" * 45 + ";\nuse std::fs;", 1),
        ("domain", None, "define!(File:std::fs::File);", 1),
        ("domain", None, "fn f() { a::std::fs::x(); }", 0),
        ("domain", None, "use std::env;", 1),
        ("application", None, "fn f() { let _ = std::env::var(\"X\"); }", 1),
        ("domain", None, "use std::time::{Duration, SystemTime};\nfn f() { SystemTime::now(); }", 1),
        ("application", None, "fn f() { std::time::Instant::now(); }", 1),
        ("domain", None, "use std::time::Duration;", 0),
        ("application", None, "use std::time;\nfn f() { time::Instant::now(); }", 1),
        ("domain", None, "use std::time;\nfn f(d: time::Duration) {}", 0),
        ("domain", None, "// SystemTime is mentioned only here\nfn f() {}", 0),
        ("application", None, "fn f() { let _ = ulid::Ulid::generate(); }", 1),
        ("domain", None, "fn f(s: &str) -> Option<ulid::Ulid> { s.parse().ok() }", 0),
        ("application", None, "fn f() { ulid::Generator::new(); }", 0),
        ("application", None, "fn f(g: &mut ulid::Generator) { g.generate(); }", 1),
        ("application", None, "fn f(r: &mut R) { ulid::Ulid::with_source(r); }", 1),
        ("application", None, "fn f(t: std::time::Instant) { t.elapsed(); }", 1),
        ("application", None, "fn f(t: &Instant) { Instant::elapsed(t); }", 1),
        ("application", None, "fn f(g: &mut G) { ulid::Generator::generate(g); }", 1),
        ("application", None, "fn f(g: &mut G, r: &mut R) { g.generate_with_source(r); }", 1),
        ("application", None, "fn f(o: Option<Ulid>) { o.unwrap_or_else(ulid::Ulid::generate); }", 1),
        ("application", None, "fn f(g: &mut G) { g.generate_with_source::<R>(r); }", 1),
        ("domain", None, "fn f() { std /* x */ ::env::var(\"HOME\"); }", 1),
        ("application", None, "fn f() { <std::time::Instant>::now(); }", 1),
        ("domain", None, "fn f() { <ulid::Ulid>::new(); }", 1),
        ("application", None, "fn f() { (Ulid::new(), Ulid::new()); }", 2),
        ("application", None, "#[rustfmt::skip]\nfn f() { use tokio::{process}; }", 1),
        ("domain", None, "macro_rules! m { (use $p:path) => { use $p; }; }", 0),
    ]
    cases += [
        ("adapters", "agent", "use super::super::{mcp, openai};", 2, "crate::adapters::agent::run"),
        ("adapters", "agent", "use super::Kind;", 0, "crate::adapters::agent::run"),
        ("domain", None, "use super::super::infra::worktree;", 1, "crate::domain::x"),
    ]
    bad = 0
    for case in cases:
        layer, module, code, want = case[:4]
        here = case[4] if len(case) > 4 else "crate"
        got = breaches(layer, module, drop_test_modules(blank(code)), here)
        if len(got) != want:
            bad += 1
            print(f"self-test: {layer}/{module}: {code!r}: want {want}, got {got}")
    marked = [  # (code, expected breaches left after `shortcut:` markers)
        ("// shortcut: clock\nfn f() { Ulid::new(); }", 0),
        ("// shortcut: logging\nfn f() { Ulid::new(); }", 1),
        ("// shortcut: clock\nfn f() { (Ulid::new(), Ulid::new()); }", 1),
        ("// shortcut: clock\n\n\n\nfn f() { Ulid::new(); }", 1),
        ("// shortcut: clock\nuse std::fs;", 1),
    ]
    marked += [
        ("const S: &str = \"\n// shortcut: clock\n\";\nfn f() { Ulid::new(); }", 1),
        ("// shortcut: clock a\n// shortcut: clock b\nfn f() { Ulid::new(); }\n\nfn g() { Ulid::new(); }", 0),
        ("fn f() { Ulid::new(); } // shortcut: clock\nfn g() { Ulid::new(); }", 2),
    ]
    marked += [
        ("#[cfg(test)]\nmod tests {\n    // shortcut: clock\n}\nfn f() { Ulid::new(); }", 1),
    ]
    for code, want in marked:
        markers, spans = [], []
        cleaned = drop_test_modules(blank(code, markers), spans)
        got = unmarked(breaches("application", None, cleaned), markers, spans)
        if len(got) != want:
            bad += 1
            print(f"self-test: marked {code!r}: want {want}, got {got}")
    markers, spans = [], []
    code = "// shortcut: clock\nfn f() { Ulid::new(); }"
    cleaned = drop_test_modules(blank(code, markers), spans)
    if len(unmarked(breaches("domain", None, cleaned), markers, spans, "domain")) != 1:
        bad += 1
        print("self-test: a marked clock read in the domain must still fail")
    print("self-test: ok" if not bad else f"self-test: {bad} failed")
    return 1 if bad else 0


sys.exit(self_test() if sys.argv[1:] == ["--self-test"] else check_tree())
PY
