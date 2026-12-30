#!/usr/bin/env python3
"""Audit bilinux UI visual consistency guardrails.

Checks nine invariants across `app/src/`, `app/assets/icons/`, and `docs/ui/`:
  1. Bundled icon integrity (0 raw `-symbolic` outside icons.rs, no empty icon names, 0 iconless
     `ViewStack::add_titled(`, 4-way 1:1 sync across icons.rs / ALL / XML / SVGs,
     normalized SVG attributes, no duplicate SVG content, no unused icon constants).
  2. CSS provider priority control (`STYLE_PROVIDER_PRIORITY` only in theme.rs
     constants; every `add_provider_for_display` uses PALETTE/APP_STYLE_PRIORITY).
  3. Ordinary-UI color hygiene (0 undocumented `#hex` / `rgb(` / `rgba(` / `hsl(` /
     `hsla(` / `@define-color` in theme.rs, home.rs, rail.rs ordinary CSS).
  4. Semantic border-radius tokens (only `var(--bilinux-radius-*)`,
     `var(--bilinux-shell-radius)`, `var(--bilinux-surface-*)`, `0`, `0px`, `2px`).
  5. CSS class bidirectional consistency (0 orphan `.bilinux-*` rules, 0 dangling
     unregistered `bilinux-*` class usages, every theme.rs `*_css()` documented
     in `docs/ui/`).
  6. `adw::StatusPage` consistency (every production StatusPage applies
     `theme::STATUS_PAGE`).
  7. `MenuButton` single primitive factory (0 raw `.menu_model(...)` /
     `set_menu_model(...)` outside `theme.rs`; must use `theme::menu_button`).
  8. Interaction base class consistency (every production file outside `theme.rs`
     using `theme::INTERACT_DONE` must also reference `theme::INTERACT_BTN`).
  9. PC desktop design principles integrity (`docs/ui/pc-desktop-design.md`
     exists with all 7 principle anchors, is routed in `ui/index.md` and
     `design-system.md`, and is anchored in `AGENTS.md`; D2 anti-regression
     checks forbid `panel_header(`/`FlowBox` in `intro.rs`, left-aligned
     `ViewSwitcher` in `layout_build.rs`, and `focus_main_button(` in
     `player_window.rs`; D3 guards forbid `paused_label` in `controls.rs`/
     `player.rs` and resting `var(--osd-fill)` on `.bilinux-osd-val > button`;
     D4 guards forbid `Align::Center` in `dyn_action_row.rs` `claiming_cell`/
     `Button::builder` and inset or nonzero-spread layers in `CARD_SHADOWS_*`;
     neutral perimeter strokes are forbidden; shared action menus match native feed context-menu metrics and fill each row).

Run from anywhere. Exit codes: 0 (PASS), 1 (FAIL), 2 (CLI usage error).
Last line: RESULT ui-audit PASS|FAIL errors=N warnings=M
"""

from __future__ import annotations

import re
import sys
from dataclasses import dataclass, field
from pathlib import Path

DEFAULT_ROOT = Path(__file__).resolve().parents[2]
DESIGN_SPEC = "docs/ui/design-system.md"
ICONS_SPEC = "docs/ui/icons.md"
TOKENS_SPEC = "docs/ui/design-tokens.md"
PALETTE_SPEC = "docs/ui/palette-mode.md"
PC_DESKTOP_SPEC = "docs/ui/pc-desktop-design.md"
UI_INDEX_SPEC = "docs/ui/index.md"
AGENTS_DOC = "AGENTS.md"
PC_DESKTOP_REQUIRED_ANCHORS: tuple[str, ...] = (
    "大热区",
    "去冗余",
    "信息去重",
    "带单位",
    "对齐与对称",
    "简约与呼吸感",
    "弹出菜单 / popover 列表",
    "全局禁止灰线外描边",
)

# Documented fixed-color exceptions in ordinary-UI CSS files (synced with theme.rs tests).
DOCUMENTED_COLOR_EXCEPTIONS: dict[str, set[str]] = {
    "app/src/theme.rs": {
        "--bilinux-scrim-bar: rgb(0 0 0 / 0.65);",
        "--bilinux-qr-bg: #ffffff;",
        "--bilinux-qr-fg: #000000;",
        ".bilinux-sc-tier-1 { --bilinux-sc-bg: #2A60B2; }",
        ".bilinux-sc-tier-2 { --bilinux-sc-bg: #427D9E; }",
        ".bilinux-sc-tier-3 { --bilinux-sc-bg: #E2B52B; }",
        ".bilinux-sc-tier-4 { --bilinux-sc-bg: #E09443; }",
        ".bilinux-sc-tier-5 { --bilinux-sc-bg: #E54D4D; }",
        ".bilinux-sc-tier-6 { --bilinux-sc-bg: #AB1A32; }",
        "color: #FFFFFF;",
        "--bilinux-sc-avatar-bg: rgb(255 255 255 / 0.22);",
        "text-shadow: 0 1px 1px rgba(0, 0, 0, 0.35);",
        "background-color: rgba(0, 0, 0, 0.4);",
        "color: #fff;",
        "background-color: rgba(0, 0, 0, 0.6);",
        "background-color: #000;",
    },
    "app/src/pages/home.rs": {
        "background-color: rgb(0 0 0 / 0.62); color: white;",
    },
    "app/src/widgets/rail.rs": set(),
}

# Intentional marker CSS classes with no CSS styling rules of their own.
MARKER_CLASSES: set[str] = {
    "bilinux-dm-header",
    "bilinux-in-tabs",
    "bilinux-msg-login-btn",
    "bilinux-osd-status",
    "bilinux-reply-pics",
}

COLOR_TOKEN_RE = re.compile(
    r"#[0-9a-fA-F]{3,8}\b|\b(?:rgb|rgba|hsl|hsla)\s*\(|@define-color\b",
    re.IGNORECASE,
)
BORDER_RADIUS_RE = re.compile(
    r"\bborder(?:-(?:top|bottom)-(?:left|right))?-radius\s*:\s*([^;\}]+)",
    re.IGNORECASE,
)
ALLOWED_RADIUS_TOKEN_RE = re.compile(
    r"^(?:0|0px|2px|var\(--bilinux-(?:radius-[a-z0-9-]+|shell-radius|surface-[a-z0-9-]+)(?:\s*,[^)]+)?\))$",
    re.IGNORECASE,
)
CSS_CLASS_DEF_RE = re.compile(r"\.(bilinux-[a-z0-9-]+)")
CSS_API_CALL_RE = re.compile(
    r"\b(?:add_css_class|remove_css_class|has_css_class|css_classes|set_css_classes)\s*\("
)
PROVIDER_CALL_RE = re.compile(r"\b(?:style_context_)?add_provider_for_display\s*\(")
STATUS_PAGE_RE = re.compile(r"\badw::StatusPage::(?:builder|new)\s*\(")
MENU_MODEL_CALL_RE = re.compile(r"\.\s*menu_model\s*\(")
SET_MENU_MODEL_CALL_RE = re.compile(r"(?:\.|::)\s*set_menu_model\s*\(")
PUB_CONST_STR_RE = re.compile(r'^pub const ([A-Z0-9_]+):\s*&str\s*=\s*"([^"]+)";', re.MULTILINE)
CSS_FN_DECL_RE = re.compile(r"^(?:pub(?:\(crate\))?\s+)?fn\s+([a-z0-9_]+_css)\s*\(", re.MULTILINE)
CONST_CSS_DECL_RE = re.compile(
    r"^[ \t]*(?:pub(?:\(crate\))?\s+)?const\s+(?:[A-Z0-9_]+_)?CSS\s*:\s*&str\s*=", re.MULTILINE
)


@dataclass
class AuditReport:
    errors: list[str] = field(default_factory=list)
    warnings: list[str] = field(default_factory=list)
    infos: list[str] = field(default_factory=list)

    def error(self, where: str, msg: str) -> None:
        self.errors.append(f"ERROR {where}: {msg}")

    def warn(self, where: str, msg: str) -> None:
        self.warnings.append(f"WARN  {where}: {msg}")

    def info(self, where: str, msg: str) -> None:
        self.infos.append(f"INFO  {where}: {msg}")


# ---------------------------------------------------------------------------
# Rust & CSS lexical helpers
# ---------------------------------------------------------------------------


def _is_ident_char(ch: str) -> bool:
    return ch.isalnum() or ch == "_"


def _is_raw_string_r(src: str, i: int) -> bool:
    if i == 0 or not _is_ident_char(src[i - 1]):
        return True
    return src[i - 1] in ("b", "c") and (i == 1 or not _is_ident_char(src[i - 2]))


def _skip_rust_token(src: str, i: int) -> tuple[int, str | None, bool]:
    """If `src[i]` starts a comment or string/char literal, return (end_idx, literal_text_or_None, is_raw).

    Otherwise return (i, None, False).
    """
    n = len(src)
    ch = src[i]

    # Line comment
    if ch == "/" and i + 1 < n and src[i + 1] == "/":
        j = src.find("\n", i + 2)
        return (n if j == -1 else j), None, False

    # Nested block comment
    if ch == "/" and i + 1 < n and src[i + 1] == "*":
        j = i + 2
        depth = 1
        while j < n and depth > 0:
            if j + 1 < n and src[j] == "/" and src[j + 1] == "*":
                depth += 1
                j += 2
            elif j + 1 < n and src[j] == "*" and src[j + 1] == "/":
                depth -= 1
                j += 2
            else:
                j += 1
        return j, None, False

    # Raw string literal: r"...", r#"..."#, br#"..."#, cr#"..."#
    if ch == "r" and i + 1 < n and src[i + 1] in ('"', "#") and _is_raw_string_r(src, i):
        j = i + 1
        hashes = 0
        while j < n and src[j] == "#":
            hashes += 1
            j += 1
        if j < n and src[j] == '"':
            j += 1
            content_start = j
            closing = '"' + ("#" * hashes)
            end = src.find(closing, j)
            if end == -1:
                return n, src[content_start:], True
            return end + len(closing), src[content_start:end], True
        return i, None, False

    # Character literal like '"' or '\'' (avoid lifetime 'a)
    if ch == "'":
        if i + 2 < n and src[i + 1] == "\\":
            j = i + 3
            while j < n and src[j] not in ("'", "\n"):
                j += 1
            if j < n and src[j] == "'":
                return j + 1, None, False
        elif i + 2 < n and src[i + 2] == "'":
            return i + 3, None, False
        return i, None, False

    # Normal double-quoted string literal
    if ch == '"':
        j = i + 1
        content_start = j
        while j < n:
            if src[j] == "\\":
                j += 2
                continue
            if src[j] == '"':
                return j + 1, src[content_start:j], False
            j += 1
        return n, src[content_start:], False

    return i, None, False


_RUST_TOKEN_START_RE = re.compile(r'//|/\*|["\']|r[#"]')
_CFG_TEST_OR_TOKEN_RE = re.compile(r'//|/\*|["\']|r[#"]|#\[cfg\(test\)\]')
_CFG_ITEM_SCAN_RE = re.compile(r'//|/\*|["\']|r[#"]|[;{}]')
_NON_NEWLINE_RE = re.compile(r"[^\n]+")
_DELIM_SCAN_RE_CACHE: dict[tuple[str, str], re.Pattern[str]] = {}


def _delim_scan_re(open_ch: str, close_ch: str) -> re.Pattern[str]:
    key = (open_ch, close_ch)
    pat = _DELIM_SCAN_RE_CACHE.get(key)
    if pat is None:
        pat = re.compile(
            r'//|/\*|["\']|r[#"]|' + re.escape(open_ch) + "|" + re.escape(close_ch)
        )
        _DELIM_SCAN_RE_CACHE[key] = pat
    return pat


def extract_string_literals(src: str) -> list[tuple[int, str, bool]]:
    """Return [(start_line, content, is_raw)] for every Rust string literal in `src`."""
    out: list[tuple[int, str, bool]] = []
    i = 0
    n = len(src)
    line = 1
    search = _RUST_TOKEN_START_RE.search
    while i < n:
        m = search(src, i)
        if m is None:
            break
        pos = m.start()
        line += src.count("\n", i, pos)
        end, lit, is_raw = _skip_rust_token(src, pos)
        if end > pos:
            if lit is not None:
                out.append((line, lit, is_raw))
            line += src.count("\n", pos, end)
            i = end
        else:
            i = pos + 1
    return out


def strip_comments_and_strings(src: str) -> str:
    """Replace Rust comments and string/char literals with spaces, preserving newlines."""
    out: list[str] = []
    i = 0
    n = len(src)
    search = _RUST_TOKEN_START_RE.search
    while i < n:
        m = search(src, i)
        if m is None:
            out.append(src[i:])
            break
        pos = m.start()
        if pos > i:
            out.append(src[i:pos])
        end, _, _ = _skip_rust_token(src, pos)
        if end > pos:
            out.append(_NON_NEWLINE_RE.sub(lambda mm: " " * len(mm.group(0)), src[pos:end]))
            i = end
        else:
            out.append(src[pos])
            i = pos + 1
    return "".join(out)


def strip_cfg_test_items(src: str) -> str:
    """Replace `#[cfg(test)]` items (modules/functions/consts) with blank lines, preserving line count."""
    if "#[cfg(test)]" not in src:
        return src
    out: list[str] = []
    i = 0
    n = len(src)
    search = _CFG_TEST_OR_TOKEN_RE.search
    scan_cfg = _CFG_ITEM_SCAN_RE.search
    while i < n:
        m = search(src, i)
        if m is None:
            out.append(src[i:])
            break
        pos = m.start()
        if pos > i:
            out.append(src[i:pos])
        if src.startswith("#[cfg(test)]", pos):
            start = pos
            j = pos + len("#[cfg(test)]")
            brace_depth = 0
            in_block = False
            while j < n:
                cm = scan_cfg(src, j)
                if cm is None:
                    j = n
                    break
                cpos = cm.start()
                tok_end, _, _ = _skip_rust_token(src, cpos)
                if tok_end > cpos:
                    j = tok_end
                    continue
                ch = src[cpos]
                if ch == ";" and not in_block:
                    j = cpos + 1
                    break
                if ch == "{":
                    brace_depth += 1
                    in_block = True
                elif ch == "}":
                    brace_depth -= 1
                    if in_block and brace_depth == 0:
                        j = cpos + 1
                        break
                j = cpos + 1
            out.append("\n" * src.count("\n", start, j))
            i = j
        else:
            end, _, _ = _skip_rust_token(src, pos)
            if end > pos:
                out.append(src[pos:end])
                i = end
            else:
                out.append(src[pos])
                i = pos + 1
    return "".join(out)


def _find_matching_delimiter(src: str, open_idx: int, open_ch: str, close_ch: str) -> int:
    """Return index of matching `close_ch` for `open_ch` at `open_idx`, or len(src)."""
    n = len(src)
    depth = 0
    i = open_idx
    search = _delim_scan_re(open_ch, close_ch).search
    while i < n:
        m = search(src, i)
        if m is None:
            return n
        pos = m.start()
        end, _, _ = _skip_rust_token(src, pos)
        if end > pos:
            i = end
            continue
        ch = src[pos]
        if ch == open_ch:
            depth += 1
        elif ch == close_ch:
            depth -= 1
            if depth == 0:
                return pos
        i = pos + 1
    return n


def _strip_css_comments(css: str) -> str:
    """Replace CSS `/* ... */` comments with spaces while preserving newlines."""
    def repl(match: re.Match[str]) -> str:
        return "".join("\n" if c == "\n" else " " for c in match.group(0))

    return re.sub(r"/\*.*?\*/", repl, css, flags=re.DOTALL)


def _unescape_normal_rust_string(raw: str) -> str:
    """Resolve `\"` and line-continuation backslashes inside a normal Rust string while keeping lines."""
    # Remove line-continuation `\` right before `\n` (keeping `\n` so line numbers stay aligned)
    text = re.sub(r"\\\n[ \t]*", "\n", raw)
    text = text.replace('\\"', '"').replace("\\\\", "\\")
    return text


def _extract_css_blocks_from_prod(
    prod: str,
    const_map: dict[str, str],
    *,
    skip_fns: set[str] | frozenset[str] | None = None,
) -> list[tuple[str, int, str, int, int]]:
    """Extract CSS string blocks from `const CSS` and `fn *_css(...)` in pre-stripped Rust code."""
    skip = skip_fns or set()
    blocks: list[tuple[str, int, str, int, int]] = []

    # 1. `const CSS: &str = ...;`
    for m in CONST_CSS_DECL_RE.finditer(prod):
        semi = m.end()
        while semi < len(prod):
            tok_end, _, _ = _skip_rust_token(prod, semi)
            if tok_end > semi:
                semi = tok_end
                continue
            if prod[semi] == ";":
                semi += 1
                break
            semi += 1
        segment = prod[m.start() : semi]
        base_line = prod.count("\n", 0, m.start())
        for rel_line, lit, is_raw in extract_string_literals(segment):
            css_text = lit if is_raw else _unescape_normal_rust_string(lit)
            blocks.append(("CSS", base_line + rel_line, css_text, m.start(), semi))

    # 2. `fn *_css(...) { ... }`
    for m in CSS_FN_DECL_RE.finditer(prod):
        fn_name = m.group(1)
        brace = prod.find("{", m.end())
        if brace == -1:
            continue
        end_brace = _find_matching_delimiter(prod, brace, "{", "}")
        span_end = min(end_brace + 1, len(prod))
        if fn_name in skip:
            continue
        body = prod[brace:span_end]
        base_line = prod.count("\n", 0, brace)
        is_format = "format!" in strip_comments_and_strings(body)
        for rel_line, lit, is_raw in extract_string_literals(body):
            css_text = lit if is_raw else _unescape_normal_rust_string(lit)
            if is_format:
                css_text = css_text.replace("{{", "{").replace("}}", "}")
                css_text = re.sub(
                    r"\{([A-Z0-9_]+)\}",
                    lambda km: const_map.get(km.group(1), km.group(0)),
                    css_text,
                )
            blocks.append((fn_name, base_line + rel_line, css_text, m.start(), span_end))

    return blocks


def _extract_css_blocks_from_rust(
    src: str,
    const_map: dict[str, str],
    *,
    skip_fns: set[str] | frozenset[str] | None = None,
) -> list[tuple[str, int, str, int, int]]:
    """Extract CSS string blocks from `const CSS` and `fn *_css(...)` in production Rust code.

    Returns list of (block_name, start_line, expanded_css_text, span_start, span_end).
    """
    return _extract_css_blocks_from_prod(strip_cfg_test_items(src), const_map, skip_fns=skip_fns)


class _AuditCache:
    """Per-run cache of parsed Rust sources and extracted CSS blocks under one repo root."""

    def __init__(self, root: Path) -> None:
        self.root = root
        self._rs_files: list[Path] | None = None
        self._rel_paths: dict[Path, str] = {}
        self._raw: dict[Path, str] = {}
        self._prod: dict[Path, str] = {}
        self._prod_code: dict[Path, str] = {}
        self._theme_consts: dict[str, str] | None = None
        self._css_blocks: dict[tuple[Path, frozenset[str]], list[tuple[str, int, str, int, int]]] = {}

    def rs_files(self) -> list[Path]:
        if self._rs_files is None:
            self._rs_files = _iter_rs_files(self.root / "app" / "src")
        return self._rs_files

    def rel(self, path: Path) -> str:
        rel = self._rel_paths.get(path)
        if rel is None:
            rel = _rel(self.root, path)
            self._rel_paths[path] = rel
        return rel

    def raw(self, path: Path) -> str:
        text = self._raw.get(path)
        if text is None:
            text = path.read_text(encoding="utf-8")
            self._raw[path] = text
        return text

    def prod(self, path: Path) -> str:
        text = self._prod.get(path)
        if text is None:
            text = strip_cfg_test_items(self.raw(path))
            self._prod[path] = text
        return text

    def prod_code(self, path: Path) -> str:
        text = self._prod_code.get(path)
        if text is None:
            text = strip_comments_and_strings(self.prod(path))
            self._prod_code[path] = text
        return text

    def theme_consts(self) -> dict[str, str]:
        if self._theme_consts is None:
            theme_rs = self.root / "app" / "src" / "theme.rs"
            if not theme_rs.is_file():
                self._theme_consts = {}
            else:
                self._theme_consts = {
                    m.group(1): m.group(2)
                    for m in PUB_CONST_STR_RE.finditer(self.prod(theme_rs))
                    if m.group(2).startswith("bilinux-")
                }
        return self._theme_consts

    def css_blocks(
        self,
        path: Path,
        skip_fns: set[str] | frozenset[str] | None = None,
    ) -> list[tuple[str, int, str, int, int]]:
        key = (path, frozenset(skip_fns or ()))
        blocks = self._css_blocks.get(key)
        if blocks is None:
            blocks = _extract_css_blocks_from_prod(
                self.prod(path), self.theme_consts(), skip_fns=key[1]
            )
            self._css_blocks[key] = blocks
        return blocks


def _split_css_tokens(value: str, separator: str | None = None) -> list[str]:
    """Split a CSS value on whitespace or a delimiter outside parentheses."""
    tokens: list[str] = []
    cur: list[str] = []
    depth = 0
    for ch in value:
        if ch == "(":
            depth += 1
            cur.append(ch)
        elif ch == ")":
            depth = max(0, depth - 1)
            cur.append(ch)
        elif depth == 0 and (ch.isspace() if separator is None else ch == separator):
            if cur:
                tokens.append("".join(cur))
                cur = []
        else:
            cur.append(ch)
    if cur:
        tokens.append("".join(cur))
    return tokens


def _rel(root: Path, path: Path) -> str:
    return path.relative_to(root).as_posix()


def _iter_rs_files(src_dir: Path) -> list[Path]:
    if not src_dir.is_dir():
        return []
    return sorted(src_dir.rglob("*.rs"))


# ---------------------------------------------------------------------------
# Check 1: Icons
# ---------------------------------------------------------------------------


ICON_CALL_RE = re.compile(
    r"\b((?:set_|from_|set_from_|set_default_)?icon_name|add_titled_with_icon)\s*\("
)


def check_icon_arguments(text: str, path: str, report: AuditReport) -> None:
    if "icon_name" not in text and "add_titled_with_icon" not in text:
        return
    code = strip_comments_and_strings(text)
    for call in ICON_CALL_RE.finditer(code):
        end = _find_matching_delimiter(text, call.end() - 1, "(", ")")
        arg = text[call.end():end]
        if call[1] == "add_titled_with_icon":
            # The title and optional page name may legitimately be empty.
            arg = arg.rstrip().removesuffix(",").rsplit(",", 1)[-1]
        invalid = any(
            not value.strip() or value == "image-missing"
            for _, value, _ in extract_string_literals(arg)
        )
        if invalid or re.search(
            r"\b(?:unwrap_or_default|String::new)\s*\(\s*\)", strip_comments_and_strings(arg)
        ):
            line = text.count("\n", 0, call.start()) + 1
            report.error(f"{path}:{line}", f"empty icon name in `{call[1]}`; see {ICONS_SPEC}")


def check_icons(root: Path, report: AuditReport, cache: _AuditCache | None = None) -> None:
    cache = cache or _AuditCache(root)
    src_dir = root / "app" / "src"
    icons_rs = src_dir / "icons.rs"
    icons_dir = root / "app" / "assets" / "icons"
    actions_dir = icons_dir / "scalable" / "actions"
    xml_path = icons_dir / "icons.gresource.xml"

    if not icons_rs.is_file():
        report.error(_rel(root, icons_rs), f"missing icons registry; see {ICONS_SPEC}")
        return

    icons_prod = cache.prod(icons_rs)

    # Parse RESOURCE_PREFIX and pub const icon constants.
    prefix_match = re.search(r'pub const RESOURCE_PREFIX:\s*&str\s*=\s*"([^"]+)";', icons_prod)
    resource_prefix = prefix_match.group(1) if prefix_match else None
    if not resource_prefix:
        report.error(_rel(root, icons_rs), "missing `pub const RESOURCE_PREFIX`")

    const_map: dict[str, str] = {}
    seen_values: dict[str, str] = {}
    for m in PUB_CONST_STR_RE.finditer(icons_prod):
        name, val = m.group(1), m.group(2)
        if name == "RESOURCE_PREFIX":
            continue
        const_map[name] = val
        if not (val.startswith("bilinux-") and val.endswith("-symbolic")):
            report.error(
                _rel(root, icons_rs),
                f"icon constant `{name}` = `{val}` must use `bilinux-*-symbolic` naming; see {ICONS_SPEC}",
            )
        if val in seen_values:
            report.error(
                _rel(root, icons_rs),
                f"duplicate icon value `{val}` on `{seen_values[val]}` and `{name}`",
            )
        else:
            seen_values[val] = name

    # Parse `pub const ALL: &[&str] = &[ ... ];`.
    all_match = re.search(r"pub const ALL:\s*&\[&str\]\s*=\s*&\[(.*?)\];", icons_prod, re.DOTALL)
    all_idents: list[str] = []
    if not all_match:
        report.error(_rel(root, icons_rs), "missing `pub const ALL: &[&str]` array")
    else:
        body = strip_comments_and_strings(all_match.group(1))
        for raw_item in body.split(","):
            ident = raw_item.strip()
            if ident:
                all_idents.append(ident)
        seen_all: set[str] = set()
        for ident in all_idents:
            if ident in seen_all:
                report.error(_rel(root, icons_rs), f"duplicate entry `{ident}` in `icons::ALL`")
            seen_all.add(ident)
            if ident not in const_map:
                report.error(_rel(root, icons_rs), f"`icons::ALL` references unknown constant `{ident}`")
        for name in sorted(set(const_map) - seen_all):
            report.error(_rel(root, icons_rs), f"icon constant `{name}` is missing from `icons::ALL`")

    all_values = {const_map[ident] for ident in all_idents if ident in const_map}

    # Check icons.gresource.xml
    from_xml: set[str] = set()
    if not xml_path.is_file():
        report.error(_rel(root, xml_path), f"missing GResource manifest; see {ICONS_SPEC}")
    else:
        xml_text = xml_path.read_text(encoding="utf-8")
        if resource_prefix and f'prefix="{resource_prefix}"' not in xml_text:
            report.error(_rel(root, xml_path), f"missing expected prefix `{resource_prefix}`")
        for line_no, line in enumerate(xml_text.splitlines(), 1):
            trimmed = line.strip()
            if trimmed.startswith("<file>") and trimmed.endswith("</file>"):
                inner = trimmed[len("<file>") : -len("</file>")]
                if not (inner.startswith("scalable/actions/") and inner.endswith(".svg")):
                    report.error(
                        f"{_rel(root, xml_path)}:{line_no}",
                        f"unexpected <file> entry `{inner}`",
                    )
                    continue
                stem = inner[len("scalable/actions/") : -len(".svg")]
                if stem in from_xml:
                    report.error(
                        f"{_rel(root, xml_path)}:{line_no}",
                        f"duplicate <file> entry for `{stem}`",
                    )
                from_xml.add(stem)

    # Check scalable/actions/*.svg
    from_disk: set[str] = set()
    seen_svg_content: dict[str, str] = {}
    if not actions_dir.is_dir():
        report.error(_rel(root, actions_dir), f"missing icon SVG directory; see {ICONS_SPEC}")
    else:
        for path in sorted(actions_dir.iterdir()):
            if path.is_dir() or path.suffix != ".svg":
                report.error(_rel(root, path), "non-svg entry inside `scalable/actions/`")
                continue
            stem = path.stem
            from_disk.add(stem)
            content = path.read_text(encoding="utf-8")
            where = _rel(root, path)
            if 'width="24" height="24"' not in content:
                report.error(where, 'missing normalized `width="24" height="24"`')
            if 'viewBox="0 -960 960 960"' not in content:
                report.error(where, 'missing normalized `viewBox="0 -960 960 960"`')
            if 'fill="#222222"' not in content:
                report.error(where, 'missing monochrome `fill="#222222"`')
            for forbidden in ("<script", "<style", "<image", "https://"):
                if forbidden in content:
                    report.error(where, f"contains forbidden SVG token `{forbidden}`")
            if "http://" in content.replace("http://www.w3.org/2000/svg", ""):
                report.error(where, "contains external `http://` reference")
            norm = content.strip()
            if norm in seen_svg_content:
                report.error(
                    where,
                    f"duplicate SVG glyph content matching `{seen_svg_content[norm]}.svg`",
                )
            else:
                seen_svg_content[norm] = stem

    # 4-way 1:1 sync check
    if actions_dir.is_dir() and all_values != from_disk:
        for missing in sorted(all_values - from_disk):
            report.error(_rel(root, actions_dir), f"`icons::ALL` icon `{missing}` has no `.svg` file")
        for extra in sorted(from_disk - all_values):
            report.error(_rel(root, actions_dir), f"orphan SVG `{extra}.svg` is not in `icons::ALL`")
    if xml_path.is_file() and all_values != from_xml:
        for missing in sorted(all_values - from_xml):
            report.error(_rel(root, xml_path), f"`icons::ALL` icon `{missing}` missing from GResource XML")
        for extra in sorted(from_xml - all_values):
            report.error(_rel(root, xml_path), f"extra GResource XML entry `{extra}` not in `icons::ALL`")

    # Scan app/src/ outside icons.rs: raw `-symbolic`, iconless `add_titled(`, unused constants.
    used_icon_consts: set[str] = set()
    icon_qualified_re = re.compile(r"\bicons::([A-Z0-9_]+)\b")
    icon_use_group_re = re.compile(r"\buse\s+[^;]*\bicons::\{([^}]+)\}")

    for rs_path in cache.rs_files():
        text = cache.raw(rs_path)
        rel_path = cache.rel(rs_path)
        check_icon_arguments(text, rel_path, report)
        if rs_path == icons_rs:
            continue

        # Raw `-symbolic` check on whole file (matches icons.rs unit test).
        if "-symbolic" in text:
            for line_no, lit, _ in extract_string_literals(text):
                if "-symbolic" in lit:
                    report.error(
                        f"{rel_path}:{line_no}",
                        f"raw `-symbolic` string literal `{lit}` outside icons.rs; use `crate::icons::*`",
                    )

        # Iconless `add_titled(` check (matches icons.rs unit test).
        if "add_titled" in text:
            code = strip_comments_and_strings(text)
            for m in re.finditer(r"(?:\.|::)\s*add_titled\s*(?:\(|::<)", code):
                line_no = code.count("\n", 0, m.start()) + 1
                report.error(
                    f"{rel_path}:{line_no}",
                    "iconless `add_titled(` call; use `add_titled_with_icon` with `crate::icons::*`",
                )

        # Production usage of icon constants (must reference `icons::<CONST>` or import from `icons::`).
        if rs_path.name != "tests.rs" and const_map and "icons::" in text:
            prod_code = cache.prod_code(rs_path)
            for m in icon_qualified_re.finditer(prod_code):
                name = m.group(1)
                if name in const_map:
                    used_icon_consts.add(name)
            for m in icon_use_group_re.finditer(prod_code):
                for item in m.group(1).split(","):
                    ident = item.strip().split(" as ", 1)[0].strip()
                    if ident in const_map:
                        used_icon_consts.add(ident)

    for unused in sorted(set(const_map) - used_icon_consts):
        report.error(
            _rel(root, icons_rs),
            f"unused icon constant `{unused}` (`{const_map[unused]}`); remove dead icon assets",
        )


# ---------------------------------------------------------------------------
# Check 2: CSS Provider Priorities
# ---------------------------------------------------------------------------


def check_provider_priorities(
    root: Path, report: AuditReport, cache: _AuditCache | None = None
) -> None:
    cache = cache or _AuditCache(root)
    theme_rs = root / "app" / "src" / "theme.rs"

    for rs_path in cache.rs_files():
        if rs_path.name == "tests.rs":
            continue
        raw = cache.raw(rs_path)
        if "STYLE_PROVIDER_PRIORITY" not in raw and "add_provider_for_display" not in raw:
            continue
        prod = cache.prod(rs_path)
        code = cache.prod_code(rs_path)
        rel_path = cache.rel(rs_path)

        # 1. `STYLE_PROVIDER_PRIORITY` only allowed on PALETTE/APP constants in theme.rs
        for m in re.finditer(r"\bSTYLE_PROVIDER_PRIORITY(?:_[A-Z0-9_]+)?\b", code):
            line_no = code.count("\n", 0, m.start()) + 1
            line_text = prod.splitlines()[line_no - 1].strip()
            allowed = rs_path == theme_rs and bool(
                re.match(
                    r"^pub const (?:PALETTE_STYLE_PRIORITY|APP_STYLE_PRIORITY):\s*u32\s*=",
                    line_text,
                )
            )
            if not allowed:
                report.error(
                    f"{rel_path}:{line_no}",
                    f"`STYLE_PROVIDER_PRIORITY` is only allowed in theme.rs constant definitions; see {PALETTE_SPEC}",
                )

        # 2. Every `add_provider_for_display(...)` must use PALETTE_STYLE_PRIORITY or APP_STYLE_PRIORITY.
        for m in PROVIDER_CALL_RE.finditer(code):
            open_paren = m.end() - 1
            close_paren = _find_matching_delimiter(code, open_paren, "(", ")")
            args = code[open_paren + 1 : close_paren]
            if not re.search(r"\b(?:PALETTE_STYLE_PRIORITY|APP_STYLE_PRIORITY)\b", args):
                line_no = code.count("\n", 0, m.start()) + 1
                report.error(
                    f"{rel_path}:{line_no}",
                    f"`add_provider_for_display` must pass `PALETTE_STYLE_PRIORITY` or `APP_STYLE_PRIORITY`; see {PALETTE_SPEC}",
                )


# ---------------------------------------------------------------------------
# Check 3: Ordinary-UI Hardcoded Colors
# ---------------------------------------------------------------------------


def _iter_css_source_files(
    root: Path, *, include_player: bool, cache: _AuditCache | None = None
) -> list[tuple[Path, str, set[str]]]:
    """Return `(path, rel_path, skip_fns)` for every production Rust file in `app/src/`."""
    cache = cache or _AuditCache(root)
    out: list[tuple[Path, str, set[str]]] = []
    for path in cache.rs_files():
        if path.name == "tests.rs":
            continue
        rel_path = cache.rel(path)
        if not include_player and rel_path == "app/src/pages/player.rs":
            continue
        skip_fns = {"design_palette_css"} if rel_path == "app/src/theme.rs" else set()
        out.append((path, rel_path, skip_fns))
    return out


def check_hardcoded_colors(
    root: Path, report: AuditReport, cache: _AuditCache | None = None
) -> None:
    cache = cache or _AuditCache(root)

    for path, rel_path, skip_fns in _iter_css_source_files(
        root, include_player=False, cache=cache
    ):
        allowed_lines = DOCUMENTED_COLOR_EXCEPTIONS.get(rel_path, set())
        for block_name, start_line, css_text, _, _ in cache.css_blocks(path, skip_fns=skip_fns):
            clean = _strip_css_comments(css_text)
            for offset, line in enumerate(clean.splitlines()):
                trimmed = line.strip()
                if not trimmed or trimmed in allowed_lines:
                    continue
                m = COLOR_TOKEN_RE.search(trimmed)
                if m:
                    report.error(
                        f"{rel_path}:{start_line + offset}",
                        f"undocumented hardcoded color `{m.group(0)}` in `{block_name}`; see {TOKENS_SPEC}",
                    )


# ---------------------------------------------------------------------------
# Check 4: Semantic Border-Radius Tokens
# ---------------------------------------------------------------------------


def check_border_radius(
    root: Path, report: AuditReport, cache: _AuditCache | None = None
) -> None:
    cache = cache or _AuditCache(root)

    for path, rel_path, skip_fns in _iter_css_source_files(
        root, include_player=True, cache=cache
    ):
        for block_name, start_line, css_text, _, _ in cache.css_blocks(path, skip_fns=skip_fns):
            clean = _strip_css_comments(css_text)
            for m in BORDER_RADIUS_RE.finditer(clean):
                val = m.group(1).strip()
                tokens = _split_css_tokens(val)
                if not tokens or not all(ALLOWED_RADIUS_TOKEN_RE.match(tok) for tok in tokens):
                    line_no = start_line + clean.count("\n", 0, m.start())
                    report.error(
                        f"{rel_path}:{line_no}",
                        f"non-token border-radius `{val}` in `{block_name}`; use `var(--bilinux-radius-*)` (see {DESIGN_SPEC})",
                    )


# ---------------------------------------------------------------------------
# Check 5: CSS Class Bidirectional Consistency & Spec Registration
# ---------------------------------------------------------------------------


def _load_theme_class_consts(theme_rs: Path) -> dict[str, str]:
    if not theme_rs.is_file():
        return {}
    prod = strip_cfg_test_items(theme_rs.read_text(encoding="utf-8"))
    return {
        m.group(1): m.group(2)
        for m in PUB_CONST_STR_RE.finditer(prod)
        if m.group(2).startswith("bilinux-")
    }


def check_css_classes(
    root: Path, report: AuditReport, cache: _AuditCache | None = None
) -> None:
    cache = cache or _AuditCache(root)
    src_dir = root / "app" / "src"
    theme_rs = src_dir / "theme.rs"
    const_map = cache.theme_consts()

    # 1. Collect all `.bilinux-*` classes defined in production CSS blocks across app/src/.
    defined: dict[str, str] = {}
    css_spans_by_file: dict[Path, list[tuple[int, int]]] = {}
    for path, rel_path, skip_fns in _iter_css_source_files(
        root, include_player=True, cache=cache
    ):
        spans: list[tuple[int, int]] = []
        for _, _, css_text, span_start, span_end in cache.css_blocks(path, skip_fns=skip_fns):
            spans.append((span_start, span_end))
            clean = _strip_css_comments(css_text)
            for m in CSS_CLASS_DEF_RE.finditer(clean):
                defined.setdefault(m.group(1), rel_path)
        if spans:
            css_spans_by_file[path] = spans

    # 2. Collect production usages across app/src/.
    used_anywhere: set[str] = set()
    dangling_sites: list[tuple[str, int, str]] = []
    const_ident_re = (
        re.compile(r"\b(" + "|".join(re.escape(k) for k in const_map) + r")\b")
        if const_map
        else None
    )

    for rs_path in cache.rs_files():
        if rs_path.name == "tests.rs" or rs_path == src_dir / "icons.rs":
            continue
        prod = cache.prod(rs_path)
        rel_path = cache.rel(rs_path)

        # Mask out CSS blocks (and const defs in theme.rs) so definitions do not self-count as usages.
        masked = prod
        spans = list(css_spans_by_file.get(rs_path, []))
        if rs_path == theme_rs:
            for m in PUB_CONST_STR_RE.finditer(prod):
                if m.group(2).startswith("bilinux-"):
                    spans.append((m.start(), m.end()))
        if spans:
            chars = list(masked)
            for s, e in spans:
                for idx in range(s, min(e, len(chars))):
                    if chars[idx] != "\n":
                        chars[idx] = " "
            masked = "".join(chars)

        # Direct string literals and dynamic format prefixes.
        if "bilinux-" in masked:
            for _, lit, _ in extract_string_literals(masked):
                for m in re.finditer(r"\b(bilinux-[a-z0-9-]+)\b", lit):
                    cls = m.group(1)
                    if not cls.endswith("-symbolic"):
                        used_anywhere.add(cls)
                for m in re.finditer(r"\b(bilinux-[a-z0-9-]+)\{", lit):
                    prefix = m.group(1)
                    for d in defined:
                        if d.startswith(prefix):
                            used_anywhere.add(d)

        # Constant identifier references in code.
        code = cache.prod_code(rs_path) if not spans else strip_comments_and_strings(masked)
        if const_ident_re is not None:
            for m in const_ident_re.finditer(code):
                used_anywhere.add(const_map[m.group(1)])

        # Dangling class check: inspect actual GTK CSS class API calls.
        for m in CSS_API_CALL_RE.finditer(code):
            open_paren = m.end() - 1
            close_paren = _find_matching_delimiter(code, open_paren, "(", ")")
            arg_raw = masked[open_paren + 1 : close_paren]
            arg_code = code[open_paren + 1 : close_paren]
            line_no = code.count("\n", 0, m.start()) + 1
            for _, lit, _ in extract_string_literals(arg_raw):
                if not lit.startswith("bilinux-") or lit.endswith("-symbolic"):
                    continue
                if "{" in lit:
                    prefix = lit.split("{", 1)[0]
                    if not any(d.startswith(prefix) for d in defined):
                        dangling_sites.append((rel_path, line_no, lit))
                elif lit not in defined and lit not in MARKER_CLASSES:
                    dangling_sites.append((rel_path, line_no, lit))
            if const_ident_re is not None:
                for cm in const_ident_re.finditer(arg_code):
                    cls = const_map[cm.group(1)]
                    if cls not in defined and cls not in MARKER_CLASSES:
                        dangling_sites.append((rel_path, line_no, cls))

    for cls in sorted(set(defined) - used_anywhere):
        report.error(
            defined[cls],
            f"orphan CSS class `.{cls}` is never referenced in production code",
        )

    seen_dangling: set[tuple[str, int, str]] = set()
    for rel_path, line_no, cls in sorted(dangling_sites):
        key = (rel_path, line_no, cls)
        if key in seen_dangling:
            continue
        seen_dangling.add(key)
        report.error(
            f"{rel_path}:{line_no}",
            f"dangling CSS class `{cls}` has no CSS rule and is not a registered marker class",
        )

    # 3. Every top-level `*_css()` function in theme.rs must be documented in `docs/ui/`.
    if theme_rs.is_file():
        theme_prod = cache.prod(theme_rs)
        spec_ui_dir = root / "docs" / "ui"
        if not spec_ui_dir.is_dir():
            report.error("docs/ui", "missing UI spec directory for `*_css()` registration check")
        else:
            spec_text = "\n".join(
                p.read_text(encoding="utf-8") for p in sorted(spec_ui_dir.glob("*.md"))
            )
            for m in CSS_FN_DECL_RE.finditer(theme_prod):
                fn_name = m.group(1)
                if not re.search(rf"\b{re.escape(fn_name)}\b", spec_text):
                    line_no = theme_prod.count("\n", 0, m.start()) + 1
                    report.error(
                        f"app/src/theme.rs:{line_no}",
                        f"CSS section `{fn_name}()` is not documented in `docs/ui/`; see {DESIGN_SPEC}",
                    )


# ---------------------------------------------------------------------------
# Check 6: adw::StatusPage Consistency
# ---------------------------------------------------------------------------


def check_status_pages(
    root: Path, report: AuditReport, cache: _AuditCache | None = None
) -> None:
    cache = cache or _AuditCache(root)

    for rs_path in cache.rs_files():
        if rs_path.name == "tests.rs":
            continue
        if "StatusPage" not in cache.raw(rs_path):
            continue
        prod = cache.prod(rs_path)
        code = cache.prod_code(rs_path)
        raw_lines = prod.splitlines()
        code_lines = code.splitlines()
        rel_path = cache.rel(rs_path)

        matches = list(STATUS_PAGE_RE.finditer(code))
        for idx, m in enumerate(matches):
            line_no = code.count("\n", 0, m.start()) + 1
            next_start = matches[idx + 1].start() if idx + 1 < len(matches) else len(code)
            next_line = code.count("\n", 0, next_start) + 1 if idx + 1 < len(matches) else len(raw_lines) + 1

            # Locate the end of this `StatusPage::builder()...build()` or `StatusPage::new(...)` expression,
            # then allow up to 4 following lines for `status.add_css_class(theme::STATUS_PAGE);` without
            # bleeding into a subsequent `StatusPage` construction.
            if "::new" in m.group(0):
                close_idx = _find_matching_delimiter(code, m.end() - 1, "(", ")")
                expr_end = min(close_idx, next_start)
            else:
                build_match = re.search(r"\.\s*build\s*\(\s*\)", code[m.end() : next_start])
                if build_match:
                    expr_end = m.end() + build_match.end()
                else:
                    semi = code.find(";", m.start(), next_start)
                    expr_end = semi if semi != -1 else m.end()

            end_line = code.count("\n", 0, expr_end) + 1
            window_end = min(len(raw_lines), end_line + 4, next_line - 1)
            code_window = "\n".join(code_lines[line_no - 1 : window_end])
            raw_window = "\n".join(raw_lines[line_no - 1 : window_end])
            has_const = bool(re.search(r"\bSTATUS_PAGE\b", code_window))
            has_literal = any(
                lit == "bilinux-status-page" for _, lit, _ in extract_string_literals(raw_window)
            )
            if not (has_const or has_literal):
                report.error(
                    f"{rel_path}:{line_no}",
                    f"`adw::StatusPage` missing `theme::STATUS_PAGE`; see {DESIGN_SPEC}",
                )


# ---------------------------------------------------------------------------
# Check 7: MenuButton Single Primitive Factory
# ---------------------------------------------------------------------------


def check_menu_buttons(
    root: Path, report: AuditReport, cache: _AuditCache | None = None
) -> None:
    cache = cache or _AuditCache(root)
    theme_rs = root / "app" / "src" / "theme.rs"

    for rs_path in cache.rs_files():
        if rs_path.name == "tests.rs" or rs_path == theme_rs:
            continue
        if "menu_model" not in cache.raw(rs_path):
            continue
        code = cache.prod_code(rs_path)
        rel_path = cache.rel(rs_path)

        for m in MENU_MODEL_CALL_RE.finditer(code):
            open_paren = m.end() - 1
            close_paren = _find_matching_delimiter(code, open_paren, "(", ")")
            args = code[open_paren + 1 : close_paren].strip()
            if args:
                line_no = code.count("\n", 0, m.start()) + 1
                report.error(
                    f"{rel_path}:{line_no}",
                    f"raw `.menu_model(...)` outside theme.rs; use `theme::menu_button(&menu)` (see {DESIGN_SPEC})",
                )

        for m in SET_MENU_MODEL_CALL_RE.finditer(code):
            line_no = code.count("\n", 0, m.start()) + 1
            report.error(
                f"{rel_path}:{line_no}",
                f"raw `set_menu_model(...)` outside theme.rs; use `theme::menu_button(&menu)` (see {DESIGN_SPEC})",
            )


# ---------------------------------------------------------------------------
# Check 8: Interaction Base Class Consistency
# ---------------------------------------------------------------------------


def check_interact_base_class(
    root: Path, report: AuditReport, cache: _AuditCache | None = None
) -> None:
    cache = cache or _AuditCache(root)
    theme_rs = root / "app" / "src" / "theme.rs"

    for rs_path in cache.rs_files():
        if rs_path.name == "tests.rs" or rs_path == theme_rs:
            continue
        raw = cache.raw(rs_path)
        if "INTERACT_DONE" not in raw and "bilinux-interact-done" not in raw:
            continue
        prod = cache.prod(rs_path)
        code = cache.prod_code(rs_path)
        rel_path = cache.rel(rs_path)

        done_match = re.search(r"\bINTERACT_DONE\b", code)
        done_lit_line = next(
            (ln for ln, lit, _ in extract_string_literals(prod) if lit == "bilinux-interact-done"),
            None,
        )
        if done_match is None and done_lit_line is None:
            continue

        has_base = bool(re.search(r"\bINTERACT_BTN\b", code)) or any(
            lit == "bilinux-interact-btn" for _, lit, _ in extract_string_literals(prod)
        )
        if not has_base:
            line_no = (
                code.count("\n", 0, done_match.start()) + 1
                if done_match is not None
                else done_lit_line
            )
            report.error(
                f"{rel_path}:{line_no}",
                f"uses `theme::INTERACT_DONE` without base class `theme::INTERACT_BTN`; see {DESIGN_SPEC}",
            )


# ---------------------------------------------------------------------------
# Check 9: PC Desktop Design Principles Integrity
# ---------------------------------------------------------------------------


# Only the rail facing side and fused L-surfaces own structural chrome seams.
# A card or companion selector must never inherit the exception.
CHROME_DIVIDERS = {
    ".bilinux-rail-left": "border-right",
    ".bilinux-rail-right": "border-left",
    ".bilinux-rail-top": "border-bottom",
    ".bilinux-rail-bottom": "border-top",
}
FUSED_L_SURFACES = {".bilinux-page-surface", ".bilinux-player-surface"}

EDGELESS_RE = re.compile(
    r"\.bilinux-(?:rail(?:-left|-right|-top|-bottom)?|shell-\w+|page-(?:toolbar|header|surface)"
    r"|player-(?:surface|tabs(?:-bottom)?)|parts-row(?:-first|-last)?)\b|\.(?:boxed-list|card)\b"
    r"|^button\b|^contents\b|\.bilinux-whisper-bubble-\w+\b"
)
STROKE_RE = re.compile(
    r"\b(border(?:-(?:top|bottom|left|right))?(?:-(?:width|color))?|outline(?:-width)?|box-shadow)\s*:\s*([^;}]+)",
    re.I,
)
HARD_RING_RE = re.compile(r"(?<![\w.-])(?:0(?:px)?\s+){3}1(?:\.0+)?px\b", re.I)


def check_borderless_surfaces(root: Path, report: AuditReport, cache: _AuditCache) -> None:
    # Explicitly cancel native 1px shadow rings, even when our own CSS never
    # sets a border. A search for new strokes alone misses deleted overrides.
    required = {".boxed-list", ".card", "popover > contents"}

    def inspect(path: str, line: int, css: str) -> None:
        clean = _strip_css_comments(css)
        for rule in re.finditer(r"([^{}]+)\{([^{}]*)\}", clean):
            selector, body = rule.groups()
            if path == "app/src/theme.rs":
                props = {m[1]: m[2].strip() for m in STROKE_RE.finditer(body)}
                if props.get("border") in ("0", "none") and "box-shadow" in props:
                    required.difference_update(s.strip() for s in selector.split(","))
            if path == "app/src/theme/widget-style.css":
                # The generator writes one rule per line. Preserve native
                # high-contrast controls and the menu radio indicator.
                start = clean.rfind("\n", 0, rule.start()) + 1
                high_contrast = clean.startswith("@media (prefers-contrast: more)", start)
                if selector.strip() == "popover.menu radio" or (
                    high_contrast and "button" in selector and ".card" not in selector
                ):
                    continue
            # Only the dedicated drag handle may paint the player seam.
            # Never exempt a parent surface or a comma-separated companion.
            subjects = [re.split(r"[\s>+~]+", part.strip())[-1] for part in selector.split(",")]
            edgeless = any(EDGELESS_RE.search(node) for node in subjects)
            if ("--bilinux-line" in body and edgeless
                    and re.search(r"background-size\s*:[^;}]*\b1px\b", body)
                    and any(EDGELESS_RE.search(node) and node != ".bilinux-player-tabs-splitter"
                            for node in subjects)):
                number = line + clean.count("\n", 0, rule.start(2))
                report.error(f"{path}:{number}", f"gray perimeter stroke in background; see {PC_DESKTOP_SPEC}")
            sides = set()
            for decl in STROKE_RE.finditer(body):
                prop, value = decl[1].lower(), decl[2].lower()
                if prop == "box-shadow":
                    # Inspect layers independently, including inset and multiline rings.
                    bad = any(
                        HARD_RING_RE.search(layer)
                        and "--accent-" not in layer
                        and "--bilinux-focus-ring" not in layer
                        for layer in _split_css_tokens(value, ",")
                    )
                else:
                    if "var(--osd-line)" in value and path == "app/src/pages/player.rs":
                        continue
                    if "--accent-" in value or "--bilinux-focus-ring" in value:
                        continue
                    if subjects and all(node in FUSED_L_SURFACES for node in subjects):
                        if (prop == "border-color" and value.strip() == "var(--bilinux-line)") or (
                            prop == "border-top-width" and value.strip() == "1px"
                        ):
                            continue
                    bad = bool(re.search(r"(?<![\w.-])1(?:\.0+)?px\b", value))
                    if prop.endswith("-color") and "--bilinux-line" in value:
                        bad = True
                    side = prop.removesuffix("-width").removesuffix("-color")
                    if bad and side in ("border-top", "border-bottom", "border-left", "border-right"):
                        sides.add(side)
                        structural = (
                            value.strip() == "1px solid var(--bilinux-line)"
                            and all(CHROME_DIVIDERS.get(node) == prop for node in subjects)
                        )
                        bad = len(sides) > 1 or (edgeless and not structural)
                if bad:
                    number = line + clean.count("\n", 0, rule.start(2) + decl.start())
                    report.error(f"{path}:{number}", f"gray perimeter stroke `{decl[0]}`; see {PC_DESKTOP_SPEC}")

    for path, rel, skip in _iter_css_source_files(root, include_player=True, cache=cache):
        for _, start, css, _, _ in cache.css_blocks(path, skip_fns=skip):
            inspect(rel, start, css)
    for path in sorted((root / "app" / "src").rglob("*.css")):
        inspect(cache.rel(path), 1, cache.raw(path))
    for selector in sorted(required):
        report.error("app/src/theme.rs", f"missing native perimeter reset for `{selector}`")


def check_pc_desktop_design(
    root: Path, report: AuditReport, cache: _AuditCache | None = None
) -> None:
    cache = cache or _AuditCache(root)
    spec_path = root / PC_DESKTOP_SPEC
    if not spec_path.is_file():
        report.error(PC_DESKTOP_SPEC, "missing PC desktop design principles spec")
        return

    spec_text = spec_path.read_text(encoding="utf-8")
    for anchor in PC_DESKTOP_REQUIRED_ANCHORS:
        if anchor not in spec_text:
            report.error(
                PC_DESKTOP_SPEC,
                f"missing required PC desktop design principle anchor `{anchor}`",
            )

    for rel_path, needle, label in (
        (UI_INDEX_SPEC, "pc-desktop-design.md", "ui/index.md route"),
        (DESIGN_SPEC, "pc-desktop-design.md", "design-system.md link"),
        (AGENTS_DOC, PC_DESKTOP_SPEC, "AGENTS.md hard-constraint anchor"),
    ):
        target = root / rel_path
        if not target.is_file():
            report.error(rel_path, f"missing file required for {label}")
            continue
        if needle not in target.read_text(encoding="utf-8"):
            report.error(rel_path, f"missing `{needle}` reference ({label})")

    # D2 code anti-regression guards (each skipped if absent in minimal fixtures).
    d2_checks: tuple[tuple[str, re.Pattern[str], str], ...] = (
        (
            "app/src/panels/intro.rs",
            re.compile(r"\bpanel_header\s*\("),
            "IntroPanel must not render a redundant `panel_header(...)`",
        ),
        (
            "app/src/panels/intro.rs",
            re.compile(r"\bFlowBox\b"),
            "IntroPanel must use `WrapBox` for tags instead of equal-column `FlowBox`",
        ),
        (
            "app/src/layout_build.rs",
            re.compile(r"\bswitcher\s*\.\s*set_halign\s*\([^)]*Align::Start\b"),
            "Node::Tabs `ViewSwitcher` must fill width instead of `Align::Start`",
        ),
        (
            "app/src/player_window.rs",
            re.compile(r"\bfocus_main_button\s*\("),
            "PlayerWindow header must not pack `focus_main_button(...)` beside the collapse button",
        ),
    )
    for rel_path, pattern, msg in d2_checks:
        target = root / rel_path
        if not target.is_file():
            continue
        code = cache.prod_code(target)
        m = pattern.search(code)
        if m is not None:
            line_no = code.count("\n", 0, m.start()) + 1
            report.error(f"{rel_path}:{line_no}", f"{msg}; see {PC_DESKTOP_SPEC}")

    # D3 OSD anti-regression guards (each skipped if absent in minimal fixtures).
    paused_label_re = re.compile(r"\bpaused_label\b")
    for rel_path in ("app/src/controls.rs", "app/src/pages/player.rs"):
        target = root / rel_path
        if not target.is_file():
            continue
        code = cache.prod_code(target)
        m = paused_label_re.search(code)
        if m is not None:
            line_no = code.count("\n", 0, m.start()) + 1
            report.error(
                f"{rel_path}:{line_no}",
                f"OSD top bar must not restore `paused_label`; see {PC_DESKTOP_SPEC}",
            )

    player_rs = root / "app" / "src" / "pages" / "player.rs"
    if player_rs.is_file():
        val_sel_re = re.compile(r"\.bilinux-osd-val\s*>\s*button\s*$")
        osd_fill_re = re.compile(r"\bbackground(?:-color)?\s*:\s*var\(--osd-fill\)")
        for _, start_line, css_text, _, _ in cache.css_blocks(player_rs):
            clean = _strip_css_comments(css_text)
            for rule in re.finditer(r"([^{}]+)\{([^{}]*)\}", clean):
                selectors = rule.group(1)
                body = rule.group(2)
                if any(val_sel_re.search(sel.strip()) for sel in selectors.split(",")):
                    if osd_fill_re.search(body):
                        line_no = start_line + clean.count("\n", 0, rule.start())
                        report.error(
                            f"app/src/pages/player.rs:{line_no}",
                            f"`.bilinux-osd-val > button` must stay transparent at rest instead of `var(--osd-fill)`; see {PC_DESKTOP_SPEC}",
                        )

    # D4 anti-regression guards (each skipped if absent in minimal fixtures).
    dyn_action_row_rs = root / "app" / "src" / "widgets" / "dyn_action_row.rs"
    if dyn_action_row_rs.is_file():
        code = cache.prod_code(dyn_action_row_rs)
        m_cell = re.search(r"\bfn\s+claiming_cell\s*\(", code)
        if m_cell is not None:
            brace = code.find("{", m_cell.end())
            if brace != -1:
                end_brace = _find_matching_delimiter(code, brace, "{", "}")
                body = code[brace:end_brace]
                m_center = re.search(r"\bAlign::Center\b", body)
                if m_center is not None:
                    line_no = code.count("\n", 0, brace + m_center.start()) + 1
                    report.error(
                        f"app/src/widgets/dyn_action_row.rs:{line_no}",
                        f"`claiming_cell` must fill its third instead of `Align::Center`; see {PC_DESKTOP_SPEC}",
                    )
        for m_btn in re.finditer(r"\bgtk4::Button::builder\s*\(\s*\)", code):
            semi = code.find(";", m_btn.end())
            chain = code[m_btn.start() : semi if semi != -1 else len(code)]
            m_center = re.search(r"\bAlign::Center\b", chain)
            if m_center is not None:
                line_no = code.count("\n", 0, m_btn.start() + m_center.start()) + 1
                report.error(
                    f"app/src/widgets/dyn_action_row.rs:{line_no}",
                    f"`DynActionRow` button builder must fill its third instead of `Align::Center`; see {PC_DESKTOP_SPEC}",
                )

    theme_rs = root / "app" / "src" / "theme.rs"
    if theme_rs.is_file():
        code = cache.prod_code(theme_rs)
        for const_name in ("CARD_SHADOWS_DARK", "CARD_SHADOWS_LIGHT"):
            m_const = re.search(
                rf"\bpub\s+const\s+{const_name}\s*:\s*CardShadows\s*=\s*CardShadows\s*\{{",
                code,
            )
            if m_const is None:
                continue
            open_brace = code.find("{", m_const.start())
            end_brace = _find_matching_delimiter(code, open_brace, "{", "}")
            block = code[open_brace:end_brace]
            for m_layer in re.finditer(
                r"\blayer\s*\(\s*(true|false)\s*,[^,]+,[^,]+,\s*([^,]+),",
                block,
            ):
                inset_flag = m_layer.group(1)
                spread_raw = m_layer.group(2).strip()
                if inset_flag == "true":
                    line_no = code.count("\n", 0, open_brace + m_layer.start()) + 1
                    report.error(
                        f"app/src/theme.rs:{line_no}",
                        f"`{const_name}` must not include inset highlight layers; see {PC_DESKTOP_SPEC}",
                    )
                try:
                    spread_val = float(spread_raw)
                except ValueError:
                    spread_val = 1.0
                if spread_val != 0.0:
                    line_no = code.count("\n", 0, open_brace + m_layer.start()) + 1
                    report.error(
                        f"app/src/theme.rs:{line_no}",
                        f"`{const_name}` must not include nonzero-spread border layers ({spread_raw}); see {PC_DESKTOP_SPEC}",
                    )

    home_rs = root / "app" / "src" / "pages" / "home.rs"
    if home_rs.is_file():
        feed_card_sel_re = re.compile(r"^\.bilinux-feed-card\s*$")
        padding_re = re.compile(r"\bpadding(?:-(?:top|bottom|left|right))?\s*:")
        for _, start_line, css_text, _, _ in cache.css_blocks(home_rs):
            clean = _strip_css_comments(css_text)
            for rule in re.finditer(r"([^{}]+)\{([^{}]*)\}", clean):
                selectors = rule.group(1)
                body = rule.group(2)
                if any(feed_card_sel_re.match(sel.strip()) for sel in selectors.split(",")):
                    if padding_re.search(body):
                        line_no = start_line + clean.count("\n", 0, rule.start())
                        report.error(
                            f"app/src/pages/home.rs:{line_no}",
                            f"base `.bilinux-feed-card` in home.rs must not set `padding` (would override theme.rs card subclasses); see {PC_DESKTOP_SPEC}",
                        )

    # Dynamics card shadowless flat guard & UP strip borderless guard.
    dyn_card_rs = root / "app" / "src" / "widgets" / "dyn_card.rs"
    if dyn_card_rs.is_file():
        code = cache.prod_code(dyn_card_rs)
        m_shadow = re.search(r"\bsnapshot_card\s*\(", code)
        if m_shadow is not None:
            line_no = code.count("\n", 0, m_shadow.start()) + 1
            report.error(
                f"app/src/widgets/dyn_card.rs:{line_no}",
                f"`DynCard` must use shadowless `snapshot_flat_card` instead of `snapshot_card(`; see {PC_DESKTOP_SPEC}",
            )

    if theme_rs.is_file():
        up_strip_sel_re = re.compile(r"^\.bilinux-up-strip\s*$")
        border_bottom_re = re.compile(r"\bborder-bottom\s*:")
        for _, start_line, css_text, _, _ in cache.css_blocks(
            theme_rs, skip_fns={"design_palette_css"}
        ):
            clean = _strip_css_comments(css_text)
            for rule in re.finditer(r"([^{}]+)\{([^{}]*)\}", clean):
                selectors = rule.group(1)
                body = rule.group(2)
                if any(up_strip_sel_re.match(sel.strip()) for sel in selectors.split(",")):
                    if border_bottom_re.search(body):
                        line_no = start_line + clean.count("\n", 0, rule.start())
                        report.error(
                            f"app/src/theme.rs:{line_no}",
                            f"`.bilinux-up-strip` must not draw a `border-bottom` line; see {PC_DESKTOP_SPEC}",
                        )


# Shared action menus: native context-menu metrics and full-width hit targets.
def check_popup_menus(
    root: Path, report: AuditReport, cache: _AuditCache | None = None
) -> None:
    cache = cache or _AuditCache(root)
    helper_path = root / "app/src/widgets/popup_menu.rs"
    if not helper_path.is_file():
        return  # Minimal fixture or an older tree without the shared primitive.

    helper_text = cache.raw(helper_path)
    code = cache.prod_code(helper_path)

    def function_body(name: str) -> str:
        match = re.search(r"\bpub\s+fn\s+" + name + r"\b[^{}]*\{", code)
        if match is None:
            report.error(_rel(root, helper_path), f"missing shared menu factory `{name}`")
            return ""
        start = match.end() - 1
        end = _find_matching_delimiter(code, start, "{", "}")
        return code[start:end + 1]

    for name in ("button", "icon_button", "check_row"):
        body = function_body(name)
        for required in (r"\.halign\(gtk4::Align::Fill\)", r"\.hexpand\(true\)", r"\.vexpand\(false\)"):
            if re.search(required, body) is None:
                report.error(_rel(root, helper_path), f"menu `{name}` must fill its whole row without vertical expansion; see {PC_DESKTOP_SPEC}")
    avatar_body = function_body("avatar_button")
    if re.search(r"\bbutton\(child\)", avatar_body) is None or "theme::MENU_AVATAR_ROW" not in avatar_body:
        report.error(_rel(root, helper_path), "avatar menu rows must extend the shared button with MENU_AVATAR_ROW")
    if re.search(r"\.spacing\(0\)", function_body("section")) is None:
        report.error(_rel(root, helper_path), "menu sections must have zero spacing; separator margins own both gaps")
    if re.search(r"\.has_arrow\(false\)", function_body("popover")) is None:
        report.error(_rel(root, helper_path), "shared action menu must disable the popover arrow")
    if not any(lit == "menu" for _, lit, _ in extract_string_literals(helper_text)):
        report.error(_rel(root, helper_path), "custom action menu must inherit native `menu` contents styling")

    theme_path = root / "app/src/theme.rs"
    if not theme_path.is_file():
        report.error("app/src/theme.rs", "missing shared menu CSS")
        return
    rules: list[tuple[set[str], dict[str, str]]] = []
    for _, _, css, _, _ in cache.css_blocks(theme_path):
        for rule in re.finditer(r"([^{}]+)\{([^{}]*)\}", _strip_css_comments(css)):
            selectors = {" ".join(sel.split()) for sel in rule.group(1).split(",")}
            props = {key.strip(): " ".join(value.split()) for key, value in re.findall(r"([a-z-]+)\s*:\s*([^;]+);", rule.group(2))}
            rules.append((selectors, props))

    contracts = (
        ({"popover.menu > contents", "popover.bilinux-popup-menu > contents"},
         {"border-radius": "var(--bilinux-radius-xl)"}),
        ({"popover.menu > contents > stack > box", "popover.menu .bilinux-menu-body"},
         {"padding": "6px"}),
        ({"popover.menu modelbutton.flat", "popover.menu .bilinux-menu-row"},
         {"min-height": "34px", "min-width": "160px", "padding": "0 12px", "margin": "0", "border-radius": "var(--bilinux-radius-sm)"}),
        ({"popover.menu .bilinux-menu-row.bilinux-menu-avatar-row"},
         {"min-height": "32px", "padding": "6px 12px 6px 6px"}),
        ({"popover.menu .bilinux-menu-row.bilinux-menu-avatar-action-row"},
         {"min-height": "44px"}),
        ({"popover.menu modelbutton.flat:hover", "popover.menu .bilinux-menu-row:hover"},
         {"background-color": "var(--bilinux-fill-hover)"}),
        ({"popover.menu modelbutton.flat:active", "popover.menu .bilinux-menu-row:active"},
         {"background-color": "var(--bilinux-fill-press)"}),
        ({"popover.menu separator"}, {"min-height": "1px", "margin": "6px 0"}),
    )
    for selectors, expected in contracts:
        shared_rules = [props for candidates, props in rules if selectors <= candidates]
        if not shared_rules or not all(all(props.get(key) == value for key, value in expected.items()) for props in shared_rules):
            report.error("app/src/theme.rs", f"shared menu geometry/feedback must match native context menus: {sorted(selectors)} requires {expected}; see {PC_DESKTOP_SPEC}")

    for selectors, props in rules:
        if "popover.menu .bilinux-menu-row.bilinux-menu-avatar-action-row" in selectors:
            if "padding" in props and props["padding"] != "0 12px":
                report.error("app/src/theme.rs", "avatar action rows must inherit symmetric `0 12px` padding")

    account_path = root / "app/src/pages/account.rs"
    if account_path.is_file():
        account_code = cache.prod_code(account_path)
        if re.search(r"\blet\s+add_btn\s*=\s*(?:crate::widgets::)?popup_menu::icon_button\s*\(", account_code) is None:
            report.error(_rel(root, account_path), "account add action must use the full-width shared `popup_menu::icon_button`")
        if re.search(r"\badd_btn\.add_css_class\(theme::MENU_AVATAR_ACTION_ROW\)", account_code) is None:
            report.error(_rel(root, account_path), "account add action must use MENU_AVATAR_ACTION_ROW for equal 44px outer height")
        if re.search(r"\badd_btn\.add_css_class\(theme::MENU_AVATAR_ROW\)", account_code) is not None:
            report.error(_rel(root, account_path), "account add action must not use asymmetric MENU_AVATAR_ROW padding")


# ---------------------------------------------------------------------------
# Entrypoint
# ---------------------------------------------------------------------------


def audit(root: Path) -> AuditReport:
    report = AuditReport()
    cache = _AuditCache(root)
    check_icons(root, report, cache)
    check_provider_priorities(root, report, cache)
    check_hardcoded_colors(root, report, cache)
    check_border_radius(root, report, cache)
    check_css_classes(root, report, cache)
    check_status_pages(root, report, cache)
    check_menu_buttons(root, report, cache)
    check_interact_base_class(root, report, cache)
    check_borderless_surfaces(root, report, cache)
    check_pc_desktop_design(root, report, cache)
    check_popup_menus(root, report, cache)
    return report


def parse_args(argv: list[str]) -> Path | None:
    if not argv:
        return DEFAULT_ROOT
    if len(argv) == 2 and argv[0] == "--root":
        return Path(argv[1]).resolve()
    return None


def main(argv: list[str]) -> int:
    root = parse_args(argv)
    if root is None:
        print(f"usage: {Path(__file__).name} [--root <repo-root>]", file=sys.stderr)
        return 2
    report = audit(root)
    for line in report.errors + report.warnings + report.infos:
        print(line)
    status = "FAIL" if report.errors else "PASS"
    print(f"RESULT ui-audit {status} errors={len(report.errors)} warnings={len(report.warnings)}")
    return 1 if report.errors else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
