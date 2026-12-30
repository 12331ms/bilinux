#!/usr/bin/env python3
"""Palette-layer restatement audit and generator (bilinux).

Contract: docs/ui/palette-mode.md. Always run with `python3 -I`.

  python3 -I scripts/dev/palette_audit.py extract [<out.css>]
      Dump the runtime libadwaita stylesheet (PyGObject + GResource
      /org/gnome/Adwaita/styles/gtk.css). Default out: /tmp/adw.css.
  python3 -I scripts/dev/palette_audit.py user <user-gtk.css>
      Selector x property sets of the user gtk.css, dark vs light diff.
  python3 -I scripts/dev/palette_audit.py colors <libadwaita.css>
      Named colors + :root vars, light/dark defaults (markdown table).
  python3 -I scripts/dev/palette_audit.py restate <libadwaita.css> [<out.css>]
      Generate the widget-style layer per define_families(). Default out:
      app/src/theme/widget-style.css (the file bilinux include_str!s).

The parser is a minimal CSS tokenizer: comments, @define-color, @media blocks
(one level, as used by libadwaita and the Noctalia template), rules. No
nesting, no :is() / :where() expansion.
"""
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
DEFAULT_OUT = ROOT / "app" / "src" / "theme" / "widget-style.css"
ADW_RESOURCE = "/org/gnome/Adwaita/styles/gtk.css"
# Date and template of the user gtk.css the families below were audited against.
AUDIT_DATE = "2026-11-15"
AUDIT_TEMPLATE = "Noctalia (Material You, ~/.config/gtk-4.0/gtk.css)"

# ---------------------------------------------------------------- parsing


def strip_comments(text):
    return re.sub(r"/\*.*?\*/", "", text, flags=re.S)


def split_top(text):
    """Yield ('define', name, value, media) | ('rule', selectors, decls, media)."""
    text = strip_comments(text)
    out = []

    def parse_block(body, media):
        i = 0
        n = len(body)
        while i < n:
            while i < n and body[i] in " \t\r\n;":
                i += 1
            if i >= n:
                break
            if body.startswith("@define-color", i):
                j = body.index(";", i)
                stmt = body[i + len("@define-color"):j].strip()
                name, _, value = stmt.partition(" ")
                out.append(("define", name.strip(), " ".join(value.split()), media))
                i = j + 1
                continue
            if body.startswith("@media", i):
                j = body.index("{", i)
                cond = " ".join(body[i + len("@media"):j].split())
                depth = 1
                k = j + 1
                while depth:
                    if body[k] == "{":
                        depth += 1
                    elif body[k] == "}":
                        depth -= 1
                    k += 1
                inner = body[j + 1:k - 1]
                parse_block(inner, cond if media is None else media + " and " + cond)
                i = k
                continue
            if body.startswith("@", i):
                # @import / @keyframes etc.: skip statement or block
                j = min([x for x in (body.find(";", i), body.find("{", i)) if x != -1])
                if body[j] == ";":
                    i = j + 1
                    continue
                depth = 1
                k = j + 1
                while depth:
                    if body[k] == "{":
                        depth += 1
                    elif body[k] == "}":
                        depth -= 1
                    k += 1
                i = k
                continue
            j = body.index("{", i)
            sel = " ".join(body[i:j].split())
            k = body.index("}", j)
            decls = parse_decls(body[j + 1:k])
            sels = [s.strip() for s in split_commas(sel)]
            out.append(("rule", sels, decls, media))
            i = k + 1

    parse_block(text, None)
    return out


def split_commas(s):
    parts, depth, cur = [], 0, ""
    for ch in s:
        if ch == "(":
            depth += 1
        elif ch == ")":
            depth -= 1
        if ch == "," and depth == 0:
            parts.append(cur)
            cur = ""
        else:
            cur += ch
    parts.append(cur)
    return parts


def parse_decls(body):
    decls = []
    for part in split_semis(body):
        if ":" not in part:
            continue
        p, _, v = part.partition(":")
        p = p.strip()
        v = " ".join(v.split())
        if p:
            decls.append((p, v))
    return decls


def split_semis(s):
    parts, depth, cur = [], 0, ""
    for ch in s:
        if ch == "(":
            depth += 1
        elif ch == ")":
            depth -= 1
        if ch == ";" and depth == 0:
            parts.append(cur)
            cur = ""
        else:
            cur += ch
    parts.append(cur)
    return parts


# ---------------------------------------------------------------- properties

# Longhand groups: a user property P is "covered" by libadwaita declarations of
# any name in EXPAND[P] (shorthand <-> longhand both directions).
SIDES = ["top", "right", "bottom", "left"]
CORNERS = ["top-left", "top-right", "bottom-right", "bottom-left"]


def related_props(p):
    rel = {p}
    if p in ("margin", "padding"):
        rel |= {f"{p}-{s}" for s in SIDES}
    if p.startswith("margin-") or p.startswith("padding-"):
        rel.add(p.split("-")[0])
    if p == "border-radius":
        rel |= {f"border-{c}-radius" for c in CORNERS}
    if p in ("border", "border-color", "border-width", "border-style"):
        rel |= {"border", "border-color", "border-width", "border-style"}
        rel |= {f"border-{s}" for s in SIDES}
        rel |= {f"border-{s}-{x}" for s in SIDES for x in ("color", "width", "style")}
    if p in ("background", "background-color"):
        rel |= {"background", "background-color"}
    if p in ("outline",):
        rel |= {"outline", "outline-color", "outline-width", "outline-style", "outline-offset"}
    if p == "transition":
        rel |= {"transition", "transition-property", "transition-duration", "transition-timing-function"}
    return rel


# ---------------------------------------------------------------- user audit


def user_report(path):
    items = split_top(open(path, encoding="utf-8").read())
    by_media = {}
    for it in items:
        if it[0] != "rule":
            continue
        _, sels, decls, media = it
        key = media or "(none)"
        for s in sels:
            for p, v in decls:
                by_media.setdefault(key, {}).setdefault(s, {}).setdefault(p, []).append(v)
    for media, d in by_media.items():
        print(f"=== @media {media}: {len(d)} selectors, "
              f"{sum(len(x) for x in d.values())} selector/property pairs")
        for s, props in d.items():
            print(f"  {s}")
            for p, vs in props.items():
                print(f"      {p}: {' | '.join(vs)}")
    medias = [m for m in by_media if "prefers-color-scheme" in m]
    if len(medias) == 2:
        a, b = (by_media[m] for m in medias)
        pa = {(s, p) for s, ps in a.items() for p in ps}
        pb = {(s, p) for s, ps in b.items() for p in ps}
        print(f"=== diff {medias[0]} vs {medias[1]}")
        print("  only in first :", sorted(pa - pb))
        print("  only in second:", sorted(pb - pa))
        # rules whose value is identical in both blocks (mode-independent shape)
        same = sorted((s, p) for (s, p) in pa & pb if a[s][p] == b[s][p])
        print(f"  identical value in both ({len(same)}):")
        for s, p in same:
            print(f"      {s} {{ {p}: {' | '.join(a[s][p])} }}")
    defs = [it for it in items if it[0] == "define"]
    print(f"=== @define-color: {len(defs)}")
    for _, n, v, m in defs:
        print(f"  [{m or '-'}] {n} = {v}")


# ---------------------------------------------------------------- colors

PALETTE_NAMES = [
    "accent_bg_color", "accent_fg_color", "accent_color",
    "destructive_bg_color", "destructive_fg_color", "destructive_color",
    "success_bg_color", "success_fg_color", "success_color",
    "warning_bg_color", "warning_fg_color", "warning_color",
    "error_bg_color", "error_fg_color", "error_color",
    "window_bg_color", "window_fg_color",
    "view_bg_color", "view_fg_color",
    "headerbar_bg_color", "headerbar_fg_color", "headerbar_border_color",
    "headerbar_backdrop_color", "headerbar_shade_color", "headerbar_darker_shade_color",
    "sidebar_bg_color", "sidebar_fg_color", "sidebar_backdrop_color",
    "sidebar_border_color", "sidebar_shade_color",
    "secondary_sidebar_bg_color", "secondary_sidebar_fg_color",
    "secondary_sidebar_backdrop_color", "secondary_sidebar_border_color",
    "secondary_sidebar_shade_color",
    "card_bg_color", "card_fg_color", "card_shade_color",
    "dialog_bg_color", "dialog_fg_color",
    "popover_bg_color", "popover_fg_color", "popover_shade_color",
    "thumbnail_bg_color", "thumbnail_fg_color",
    "shade_color", "scrollbar_outline_color",
]


def colors_report(path):
    items = split_top(open(path, encoding="utf-8").read())
    defines = {}
    roots = {}
    for it in items:
        if it[0] == "define":
            _, n, v, m = it
            defines.setdefault(n, {})[m or "light"] = v
        elif it[0] == "rule" and ":root" in it[1]:
            for p, v in it[2]:
                if p.startswith("--"):
                    roots.setdefault(p, {})[it[3] or "light"] = v
    print("| name | @define-color default (light) | dark | contrast | :root var | var default | var dark |")
    print("|---|---|---|---|---|---|---|")
    for n in PALETTE_NAMES:
        d = defines.get(n, {})
        var = "--" + n.replace("_", "-")
        r = roots.get(var, {})
        dark = next((v for k, v in d.items() if "dark" in k and "contrast" not in k), "")
        hc = "; ".join(f"{k}: {v}" for k, v in d.items() if "contrast" in k)
        rdark = next((v for k, v in r.items() if "dark" in k and "contrast" not in k), "")
        print(f"| `{n}` | `{d.get('light', '-')}` | `{dark or '='}` | {hc or ''} | "
              f"`{var if r else '-'}` | `{r.get('light', '-')}` | `{rdark or '='}` |")
    print()
    print("other :root vars mentioning color/opacity (for reference):")
    for p, d in roots.items():
        if any(x in p for x in ("opacity", "shade", "border-color", "-bg-", "-fg-", "accent")):
            print(f"  {p}: {d}")


# ---------------------------------------------------------------- restate

# Family -> (selector predicate, property list). A libadwaita compound selector
# is included when its *subject* (last compound) matches the node and any of
# the properties (or related longhands) are set by the rule.

def subject(sel):
    # last compound selector after combinators
    parts = re.split(r"\s*[>+~]\s*|\s+", sel.strip())
    return parts[-1] if parts else sel


def node_of(compound):
    m = re.match(r"^([a-zA-Z][\w-]*|\*)", compound)
    return m.group(1) if m else None


def has_class(compound, cls):
    return re.search(r"\." + re.escape(cls) + r"(?![\w-])", compound) is not None


def S(node=None, cls=None, any_compound=None):
    """Predicate on selector: subject node == node (or None = any), subject has class cls."""
    def pred(sel):
        sub = subject(sel)
        n = node_of(sub)
        if node is not None:
            if isinstance(node, (list, tuple, set)):
                if n not in node:
                    return False
            elif n != node:
                return False
        if cls is not None and not has_class(sub, cls):
            return False
        if any_compound is not None and not re.search(any_compound, sel):
            return False
        return True
    return pred


def OR(*ps):
    return lambda sel: any(p(sel) for p in ps)


# Class-only libadwaita selectors (no node type in the subject, e.g. `.osd`,
# `.card`) can still land on a node. They are included for a family only when
# the subject carries a class from that family's set: classes bilinux sets on
# that widget type (rg -o '"<class>"' app/src) or that GTK/libadwaita add to it.
LABEL_CLASSES = {
    "caption", "dim-label", "dimmed", "heading", "error", "title-1", "title-2",
    "title-3", "title-4", "link", "accent", "warning", "success", "destructive",
    "osd", "title", "subtitle", "numeric", "monospace",
}
BUTTON_CLASSES = {
    "flat", "pill", "circular", "osd", "suggested-action", "destructive-action",
    "card", "activatable", "link", "image-button", "text-button", "toggle",
    "popup", "default", "image-text-button", "opaque", "raised", "toolbar",
}


def subj_node(sel):
    return node_of(subject(sel))


def subj_classes(sel):
    return set(re.findall(r"\.([\w-]+)", subject(sel)))


def in_ctx(sel, node):
    """`node` appears as an ancestor compound (not the subject)."""
    parts = re.split(r"\s*[>+~]\s*|\s+", sel.strip())[:-1]
    return any(node_of(x) == node for x in parts)


def node_pred(nodes, classes=None):
    nodes = set(nodes)

    def pred(sel):
        n = subj_node(sel)
        if n in nodes:
            return True
        if classes and n in (None, "*") and (subj_classes(sel) & classes):
            return True
        return False
    return pred


# family -> (predicate, properties, preamble). The preamble restates the CSS
# initial / inherited value for properties the user sets but libadwaita's base
# rule for that node does not; it is emitted first so libadwaita's own (equal
# or higher specificity, later) rules still win where they apply.
def define_families():
    F = {}
    F["label: color"] = (node_pred(["label"], LABEL_CLASSES), ["color"],
                         "label { color: inherit; }")
    F["tooltip"] = (node_pred(["tooltip"]), ["background-color", "color", "border-radius"], "")
    F["separator"] = (node_pred(["separator"]), ["color", "margin", "padding"],
                      "separator { color: inherit; margin: 0; padding: 0; }")
    F["button: radius / outline"] = (node_pred(["button"], BUTTON_CLASSES), ["border-radius", "outline"], "")
    F["entry: radius / outline"] = (node_pred(["entry"]), ["border-radius", "outline"], "")
    F["button: colors / opacity / filter / margin / shadow"] = (
        node_pred(["button"], BUTTON_CLASSES),
        ["background-color", "color", "opacity", "filter", "margin-top", "margin-bottom", "box-shadow"],
        "button { color: inherit; opacity: 1; margin-top: 0; margin-bottom: 0; box-shadow: none; }")
    F["image / .icon inside button: color"] = (
        lambda sel: subj_node(sel) == "image" or "icon" in subj_classes(sel),
        ["color"], "button image, button .icon { color: inherit; }")
    F["windowcontrols > button > image"] = (
        lambda sel: in_ctx(sel, "windowcontrols") and subj_node(sel) == "image",
        ["background", "border-radius"], "")
    F["scale"] = (
        lambda sel: subj_node(sel) in ("trough", "highlight", "slider") and in_ctx(sel, "scale"),
        ["background-color", "min-height", "min-width", "margin", "border-radius", "transform"],
        "scale trough { min-height: 0; min-width: 0; }\nscale slider { transform: none; }")
    F["switch"] = (
        lambda sel: subj_node(sel) == "switch" or (subj_node(sel) == "slider" and in_ctx(sel, "switch")),
        ["border", "border-radius", "background-color"], "switch { border: none; }")
    F["check / radio"] = (node_pred(["check", "radio"]),
                          ["color", "background-color", "border", "opacity", "padding"],
                          "check, radio { color: inherit; background-color: transparent; border: none; opacity: 1; }")
    F["progressbar"] = (
        lambda sel: subj_node(sel) == "progressbar"
        or (subj_node(sel) in ("trough", "progress") and in_ctx(sel, "progressbar")),
        ["min-height", "min-width", "background-color"],
        "progressbar, progressbar trough, progressbar progress { min-height: 0; min-width: 0; }")
    F["spinbutton > button.up/.down: radius"] = (
        lambda sel: in_ctx(sel, "spinbutton") and subj_node(sel) == "button", ["border-radius"], "")
    return F


def adw_version():
    try:
        out = subprocess.run(["pkg-config", "--modversion", "libadwaita-1"],
                             capture_output=True, text=True, check=True)
        return out.stdout.strip()
    except (OSError, subprocess.CalledProcessError):
        return "unknown"


def extract(out_path):
    import gi
    gi.require_version("Adw", "1")
    from gi.repository import Adw, Gio
    Adw.init()
    data = Gio.resources_lookup_data(ADW_RESOURCE, 0).get_data().decode()
    Path(out_path).write_text(data, encoding="utf-8")
    ver = f"{Adw.get_major_version()}.{Adw.get_minor_version()}.{Adw.get_micro_version()}"
    print(f"libadwaita {ver}: {ADW_RESOURCE} -> {out_path} ({len(data)} bytes)")


def restate(path, out_path, only=None):
    items = split_top(open(path, encoding="utf-8").read())
    fam = define_families()
    lines = [
        "/* GENERATED FILE -- do not edit by hand.",
        f" * Source: libadwaita {adw_version()} runtime gtk.css ({ADW_RESOURCE}).",
        f" * Families audited against user gtk.css: {AUDIT_TEMPLATE}, {AUDIT_DATE}.",
        " * Regenerate:",
        " *   python3 -I scripts/dev/palette_audit.py extract /tmp/adw.css",
        " *   python3 -I scripts/dev/palette_audit.py restate /tmp/adw.css",
        " * Contract: docs/ui/palette-mode.md. Selectors and order are",
        " * libadwaita's; only the audited properties are kept; colors are only",
        " * referenced, never defined. */",
        "",
    ]
    stats = {}
    for name, (pred, props, preamble) in fam.items():
        if only and name not in only:
            continue
        rel = set()
        for p in props:
            rel |= related_props(p)
        lines.append(f"/* ==== {name}  [props: {', '.join(props)}] ==== */")
        n_rules = 0
        if preamble:
            lines.append("/* initial / inherited values (libadwaita base sets none): */")
            lines.extend(preamble.split("\n"))
            n_rules += len(preamble.split("\n"))
        for it in items:
            if it[0] != "rule":
                continue
            _, sels, decls, media = it
            msel = [s for s in sels if pred(s)]
            if not msel:
                continue
            # The app layer owns card and menu surfaces in every palette.
            # Do not reintroduce Adwaita's decorative rings when regenerating.
            kd = [(p, v) for p, v in decls if p in rel]
            if all("card" in subj_classes(s) or ".circular-buttons" in s for s in msel):
                kd = [(p, v) for p, v in kd if "--accent-" in v or not (
                    (p == "box-shadow" and re.search(r"\b0 0 0 1px\b", v))
                    or (p == "outline" and v.startswith("1px "))
                )]
            if not kd:
                continue
            body = " ".join(f"{p}: {v};" for p, v in kd)
            rule = f"{', '.join(msel)} {{ {body} }}"
            if media:
                rule = f"@media {media} {{ {rule} }}"
            lines.append(rule)
            n_rules += 1
        stats[name] = n_rules
        lines.append("")
    text = "\n".join(lines).rstrip("\n") + "\n"
    Path(out_path).write_text(text, encoding="utf-8")
    for k, v in stats.items():
        print(f"{v:4d}  {k}")
    print(f"total rules {sum(stats.values())}, lines {len(lines)}, "
          f"{len(text.encode())} bytes -> {out_path}")


if __name__ == "__main__":
    if len(sys.argv) < 2:
        sys.exit(__doc__)
    cmd = sys.argv[1]
    if cmd == "extract":
        extract(sys.argv[2] if len(sys.argv) > 2 else "/tmp/adw.css")
    elif cmd == "user":
        user_report(sys.argv[2])
    elif cmd == "colors":
        colors_report(sys.argv[2])
    elif cmd == "restate":
        restate(sys.argv[2], sys.argv[3] if len(sys.argv) > 3 else DEFAULT_OUT)
    else:
        sys.exit(__doc__)
