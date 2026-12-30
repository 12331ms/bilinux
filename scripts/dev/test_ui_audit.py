#!/usr/bin/env python3
"""Unit and end-to-end regressions for scripts/dev/ui_audit.py.

Every synthetic repository lives in a temporary directory; the real repository
is only read (and verified by `RealRepositoryTests`).
"""

from __future__ import annotations

import importlib.util
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

sys.dont_write_bytecode = True  # importing ui_audit.py must not leave __pycache__

SCRIPT = Path(__file__).resolve().parent / "ui_audit.py"
REPO_ROOT = Path(__file__).resolve().parents[2]
ENV = {k: v for k, v in os.environ.items() if k not in {"PYTHONDONTWRITEBYTECODE", "PYTHONPYCACHEPREFIX"}}

SVG_HOME = (
    '<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 -960 960 960">'
    '<path fill="#222222" d="M160-120v-480l320-240 320 240v480H160Z"/>'
    "</svg>\n"
)
SVG_SEARCH = (
    '<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 -960 960 960">'
    '<path fill="#222222" d="M784-120 532-372q-30 24-69 38t-83 14Z"/>'
    "</svg>\n"
)


def load_ui_audit():
    spec = importlib.util.spec_from_file_location("ui_audit", SCRIPT)
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


ui_audit = load_ui_audit()


def build_clean_repo(root: Path) -> None:
    """Create a minimal valid repository tree that passes every ui_audit check."""
    src = root / "app" / "src"
    (src / "pages").mkdir(parents=True)
    (src / "widgets").mkdir(parents=True)
    actions = root / "app" / "assets" / "icons" / "scalable" / "actions"
    actions.mkdir(parents=True)
    spec_ui = root / "docs" / "ui"
    spec_ui.mkdir(parents=True)

    (src / "icons.rs").write_text(
        'pub const RESOURCE_PREFIX: &str = "/io/github/_12331ms/Bilinux/icons";\n'
        'pub const HOME: &str = "bilinux-home-symbolic";\n'
        'pub const SEARCH: &str = "bilinux-search-symbolic";\n'
        "pub const ALL: &[&str] = &[HOME, SEARCH];\n",
        encoding="utf-8",
    )
    (root / "app" / "assets" / "icons" / "icons.gresource.xml").write_text(
        '<?xml version="1.0" encoding="UTF-8"?>\n'
        "<gresources>\n"
        '  <gresource prefix="/io/github/_12331ms/Bilinux/icons">\n'
        "    <file>scalable/actions/bilinux-home-symbolic.svg</file>\n"
        "    <file>scalable/actions/bilinux-search-symbolic.svg</file>\n"
        "  </gresource>\n"
        "</gresources>\n",
        encoding="utf-8",
    )
    (actions / "bilinux-home-symbolic.svg").write_text(SVG_HOME, encoding="utf-8")
    (actions / "bilinux-search-symbolic.svg").write_text(SVG_SEARCH, encoding="utf-8")

    (src / "theme.rs").write_text(
        "pub const PALETTE_STYLE_PRIORITY: u32 = gtk4::STYLE_PROVIDER_PRIORITY_USER + 1;\n"
        "pub const APP_STYLE_PRIORITY: u32 = gtk4::STYLE_PROVIDER_PRIORITY_USER + 2;\n"
        'pub const STATUS_PAGE: &str = "bilinux-status-page";\n'
        'pub const CARD: &str = "bilinux-card";\n'
        'pub const REPLY_PICS: &str = "bilinux-reply-pics";\n'
        "const CSS: &str = \"\\\n"
        ":root, window {\n"
        "  --bilinux-radius-md: 8px;\n"
        "  --bilinux-radius-pill: 9999px;\n"
        "  --bilinux-qr-bg: #ffffff;\n"
        "}\n"
        ".boxed-list, .card, popover > contents { border: 0; box-shadow: none; }\n"
        ".bilinux-status-page {\n"
        "  border-radius: 0;\n"
        "}\n"
        "\";\n"
        "fn common_buttons_css() -> String {\n"
        '    format!(r".{CARD} {{ border-radius: var(--bilinux-radius-md); color: var(--window-fg-color); }}")\n'
        "}\n"
        "pub(crate) fn design_palette_css() -> String {\n"
        '    String::from("@define-color accent_color #f27aa6;")\n'
        "}\n",
        encoding="utf-8",
    )

    (src / "pages" / "home.rs").write_text(
        "use crate::{icons, theme};\n"
        "pub(crate) const CSS: &str = \"\\\n"
        ".bilinux-duration {\n"
        "  background-color: rgb(0 0 0 / 0.62); color: white;\n"
        "  border-radius: var(--bilinux-radius-pill);\n"
        "}\n"
        "\";\n"
        "pub fn build() {\n"
        "    let _ = (icons::HOME, icons::SEARCH);\n"
        "    gtk4::style_context_add_provider_for_display(&d, &p, theme::APP_STYLE_PRIORITY);\n"
        "    let status = adw::StatusPage::builder()\n"
        '        .title("Home")\n'
        "        .css_classes([theme::STATUS_PAGE])\n"
        "        .build();\n"
        '    card.add_css_class(theme::CARD);\n'
        '    badge.add_css_class("bilinux-duration");\n'
        "    pics.add_css_class(theme::REPLY_PICS);\n"
        "}\n",
        encoding="utf-8",
    )

    (src / "widgets" / "rail.rs").write_text(
        'pub(crate) const CSS: &str = r"\n'
        ".bilinux-rail-left { border-radius: var(--bilinux-radius-md) var(--bilinux-radius-md) 0 0; }\n"
        '";\n'
        "pub fn apply(side: &str) {\n"
        '    w.add_css_class(&format!("bilinux-rail-{side}"));\n'
        "}\n",
        encoding="utf-8",
    )

    (src / "pages" / "player.rs").write_text(
        'pub(crate) const CSS: &str = r"\n'
        ".bilinux-osd-track { min-height: 4px; border-radius: 2px; background: #111111; }\n"
        '";\n'
        "pub fn attach() {\n"
        '    t.add_css_class("bilinux-osd-track");\n'
        "}\n",
        encoding="utf-8",
    )

    (spec_ui / "design-system.md").write_text(
        "# UI\n\n`common_buttons_css()` and `design_palette_css()`\n"
        "[PC 桌面设计](./pc-desktop-design.md)\n",
        encoding="utf-8",
    )
    (spec_ui / "pc-desktop-design.md").write_text(
        "# PC 桌面端设计\n\n"
        "1. 大热区\n2. 去冗余\n3. 信息去重\n4. 带单位\n5. 对齐与对称\n6. 简约与呼吸感\n全局禁止灰线外描边\n弹出菜单 / popover 列表\n",
        encoding="utf-8",
    )
    (spec_ui / "index.md").write_text(
        "# ui\n\n- [pc-desktop-design](./pc-desktop-design.md)\n",
        encoding="utf-8",
    )
    (root / "AGENTS.md").write_text(
        "# AGENTS\n\n- `docs/ui/pc-desktop-design.md`\n",
        encoding="utf-8",
    )


class FixtureCase(unittest.TestCase):
    def make_repo(self) -> Path:
        tmp = tempfile.TemporaryDirectory(prefix="bilinux-ui-audit-test-")
        self.addCleanup(tmp.cleanup)
        root = Path(tmp.name)
        build_clean_repo(root)
        return root

    def run_cli(self, *args: str) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            [sys.executable, str(SCRIPT), *args],
            capture_output=True,
            text=True,
            timeout=120,
            check=False,
            env=ENV,
        )


class CleanAndCliTests(FixtureCase):
    def test_clean_fixture_passes_api_and_cli(self):
        root = self.make_repo()
        report = ui_audit.audit(root)
        self.assertEqual(report.errors, [])
        self.assertEqual(report.warnings, [])

        proc = self.run_cli("--root", str(root))
        self.assertEqual(proc.returncode, 0, proc.stdout + proc.stderr)
        lines = proc.stdout.splitlines()
        self.assertEqual(lines[-1:], ["RESULT ui-audit PASS errors=0 warnings=0"])

    def test_invalid_cli_args_return_exit_2(self):
        for args in (("--unknown",), ("--root",), ("--root", "/tmp", "--extra")):
            with self.subTest(args=args):
                proc = self.run_cli(*args)
                self.assertEqual(proc.returncode, 2, proc.stdout + proc.stderr)
                self.assertEqual(proc.stdout, "")
                self.assertIn("usage:", proc.stderr)


class IconGuardTests(FixtureCase):
    def test_empty_icon_arguments_and_fallbacks(self):
        root = self.make_repo()
        page = root / "app/src/pages/extra.rs"
        for call in (
            'btn.set_icon_name("")', 'row.icon_name(" ")', 'status.set_icon_name(Some(""))',
            'content.set_icon_name(icon.unwrap_or(""))', 'btn.set_icon_name(icon.unwrap_or_default())',
            'gtk4::Image::from_icon_name(r#""#)', 'stack.add_titled_with_icon(&page, None, "页", "",)',
            'image.set_from_icon_name(Some("image-missing"))',
        ):
            with self.subTest(call=call):
                page.write_text(f"fn bad() {{ {call}; }}", encoding="utf-8")
                self.assertTrue(any("empty icon name" in e for e in ui_audit.audit(root).errors))
        page.write_text(
            '// btn.set_icon_name("")\nfn ok() { label.set_label(""); image.set_icon_name(None);'
            ' stack.add_titled_with_icon(&page, None, "", icons::HOME); }',
            encoding="utf-8",
        )
        self.assertEqual(ui_audit.audit(root).errors, [])

    def test_raw_symbolic_string_fails_but_comment_passes(self):
        root = self.make_repo()
        page = root / "app" / "src" / "pages" / "extra.rs"
        page.write_text('// "go-home-symbolic"\npub fn ok() {}\n', encoding="utf-8")
        self.assertEqual(ui_audit.audit(root).errors, [])

        page.write_text('pub fn bad() { let _ = "go-home-symbolic"; }\n', encoding="utf-8")
        errors = ui_audit.audit(root).errors
        self.assertEqual(len(errors), 1, errors)
        self.assertIn("raw `-symbolic` string literal", errors[0])

    def test_iconless_add_titled_fails_but_with_icon_and_comment_pass(self):
        root = self.make_repo()
        page = root / "app" / "src" / "pages" / "extra.rs"
        page.write_text(
            '// stack.add_titled(&w, None, "A");\n'
            'pub fn ok() { stack.add_titled_with_icon(&w, None, "A", crate::icons::HOME); }\n',
            encoding="utf-8",
        )
        self.assertEqual(ui_audit.audit(root).errors, [])

        page.write_text('pub fn bad() { stack.add_titled(&w, None, "A"); }\n', encoding="utf-8")
        errors = ui_audit.audit(root).errors
        self.assertEqual(len(errors), 1, errors)
        self.assertIn("iconless `add_titled(`", errors[0])

    def test_svg_normalization_and_duplicate_content_checks(self):
        root = self.make_repo()
        svg = root / "app" / "assets" / "icons" / "scalable" / "actions" / "bilinux-search-symbolic.svg"

        # Duplicate content with home icon
        svg.write_text(SVG_HOME, encoding="utf-8")
        errors = ui_audit.audit(root).errors
        self.assertTrue(any("duplicate SVG glyph content" in e for e in errors), errors)

        # Missing attributes & forbidden tag
        svg.write_text('<svg><script>alert(1)</script><path fill="#000"/></svg>\n', encoding="utf-8")
        errors = ui_audit.audit(root).errors
        self.assertTrue(any('width="24" height="24"' in e for e in errors), errors)
        self.assertTrue(any('viewBox="0 -960 960 960"' in e for e in errors), errors)
        self.assertTrue(any('fill="#222222"' in e for e in errors), errors)
        self.assertTrue(any("<script" in e for e in errors), errors)

    def test_four_way_icon_mismatch_and_unused_icon_fail(self):
        root = self.make_repo()
        # Missing SVG on disk
        (root / "app" / "assets" / "icons" / "scalable" / "actions" / "bilinux-search-symbolic.svg").unlink()
        errors = ui_audit.audit(root).errors
        self.assertTrue(any("has no `.svg` file" in e for e in errors), errors)

        # Restore SVG, make SEARCH unused in production code — an unrelated local `SEARCH` ident must not mask it
        (root / "app" / "assets" / "icons" / "scalable" / "actions" / "bilinux-search-symbolic.svg").write_text(
            SVG_SEARCH, encoding="utf-8"
        )
        home = root / "app" / "src" / "pages" / "home.rs"
        home.write_text(
            home.read_text(encoding="utf-8").replace(", icons::SEARCH", "")
            + '\nconst SEARCH: &str = "unrelated";\n',
            encoding="utf-8",
        )
        errors = ui_audit.audit(root).errors
        self.assertEqual(len(errors), 1, errors)
        self.assertIn("unused icon constant `SEARCH`", errors[0])


class ProviderPriorityGuardTests(FixtureCase):
    def test_priority_constant_outside_theme_rs_fails(self):
        root = self.make_repo()
        page = root / "app" / "src" / "pages" / "extra.rs"
        page.write_text(
            "pub fn bad() { gtk4::style_context_add_provider_for_display(&d, &p, gtk4::STYLE_PROVIDER_PRIORITY_APPLICATION); }\n",
            encoding="utf-8",
        )
        errors = ui_audit.audit(root).errors
        self.assertTrue(any("only allowed in theme.rs" in e for e in errors), errors)
        self.assertTrue(any("PALETTE_STYLE_PRIORITY" in e for e in errors), errors)

    def test_priority_in_tests_rs_or_cfg_test_is_allowed(self):
        root = self.make_repo()
        (root / "app" / "src" / "pages" / "tests.rs").write_text(
            "fn t() { gtk4::style_context_add_provider_for_display(&d, &p, gtk4::STYLE_PROVIDER_PRIORITY_USER); }\n",
            encoding="utf-8",
        )
        (root / "app" / "src" / "pages" / "extra.rs").write_text(
            "#[cfg(test)]\nmod tests {\n"
            "    fn t() { gtk4::style_context_add_provider_for_display(&d, &p, gtk4::STYLE_PROVIDER_PRIORITY_USER); }\n"
            "}\n",
            encoding="utf-8",
        )
        self.assertEqual(ui_audit.audit(root).errors, [])


class HardcodedColorGuardTests(FixtureCase):
    def test_undocumented_colors_fail_case_insensitively(self):
        for bad_decl in (
            "color: #ff0000;",
            "background: RGB(10 20 30);",
            "color: rgba(1, 2, 3, 0.5);",
            "color: hsl(120, 50%, 50%);",
            "color: HSLA(0, 0%, 0%, 0.5);",
            "@define-color bad #112233;",
        ):
            with self.subTest(bad_decl=bad_decl):
                root = self.make_repo()
                rail = root / "app" / "src" / "widgets" / "rail.rs"
                rail.write_text(
                    'pub(crate) const CSS: &str = r"\n'
                    f".bilinux-rail-left {{ {bad_decl} }}\n"
                    '";\n'
                    'pub fn apply(side: &str) { w.add_css_class(&format!("bilinux-rail-{side}")); }\n',
                    encoding="utf-8",
                )
                errors = ui_audit.audit(root).errors
                self.assertEqual(len(errors), 1, errors)
                self.assertIn("undocumented hardcoded color", errors[0])

    def test_css_comment_containing_color_does_not_fail(self):
        root = self.make_repo()
        rail = root / "app" / "src" / "widgets" / "rail.rs"
        rail.write_text(
            'pub(crate) const CSS: &str = r"\n'
            "/* example #ff0000 rgb(1,2,3) */\n"
            ".bilinux-rail-left { color: var(--window-fg-color); }\n"
            '";\n'
            'pub fn apply(side: &str) { w.add_css_class(&format!("bilinux-rail-{side}")); }\n',
            encoding="utf-8",
        )
        self.assertEqual(ui_audit.audit(root).errors, [])


    def test_new_rust_file_css_is_audited_for_color_and_radius(self):
        root = self.make_repo()
        widget = root / "app" / "src" / "widgets" / "custom.rs"
        widget.write_text(
            'const CSS: &str = r"\n'
            ".bilinux-custom { color: #123456; border-radius: 7px; }\n"
            '";\n'
            'pub fn attach() { w.add_css_class("bilinux-custom"); }\n',
            encoding="utf-8",
        )
        errors = ui_audit.audit(root).errors
        self.assertTrue(any("undocumented hardcoded color `#123456`" in e for e in errors), errors)
        self.assertTrue(any("non-token border-radius `7px`" in e for e in errors), errors)


class BorderRadiusGuardTests(FixtureCase):
    def test_raw_pixel_border_radius_fails(self):
        for bad_decl in (
            "border-radius: 9px;",
            "border-top-left-radius: 14px;",
            "border-radius: var(--bilinux-radius-md) 6px 0 0;",
        ):
            with self.subTest(bad_decl=bad_decl):
                root = self.make_repo()
                rail = root / "app" / "src" / "widgets" / "rail.rs"
                rail.write_text(
                    'pub(crate) const CSS: &str = r"\n'
                    f".bilinux-rail-left {{ {bad_decl} }}\n"
                    '";\n'
                    'pub fn apply(side: &str) { w.add_css_class(&format!("bilinux-rail-{side}")); }\n',
                    encoding="utf-8",
                )
                errors = ui_audit.audit(root).errors
                self.assertEqual(len(errors), 1, errors)
                self.assertIn("non-token border-radius", errors[0])

    def test_allowed_radius_tokens_and_zero_or_2px_pass(self):
        root = self.make_repo()
        rail = root / "app" / "src" / "widgets" / "rail.rs"
        rail.write_text(
            'pub(crate) const CSS: &str = r"\n'
            ".bilinux-rail-left {\n"
            "  border-radius: var(--bilinux-radius-pill);\n"
            "  border-top-left-radius: var(--bilinux-radius-md, 0px);\n"
            "  border-bottom-left-radius: var(--bilinux-radius-2xl);\n"
            "  border-bottom-right-radius: 0;\n"
            "  border-top-right-radius: 2px;\n"
            "}\n"
            '";\n'
            'pub fn apply(side: &str) { w.add_css_class(&format!("bilinux-rail-{side}")); }\n',
            encoding="utf-8",
        )
        self.assertEqual(ui_audit.audit(root).errors, [])


class BorderlessTests(FixtureCase):
    def test_native_shadow_reset_cannot_be_deleted(self):
        root = self.make_repo()
        theme = root / "app/src/theme.rs"
        original = theme.read_text(encoding="utf-8")
        for selector in (".boxed-list", ".card", "popover > contents"):
            with self.subTest(selector=selector):
                theme.write_text(original.replace(selector, ".other"), encoding="utf-8")
                errors = ui_audit.audit(root).errors
                self.assertTrue(any(f"missing native perimeter reset for `{selector}`" in e for e in errors))

    def test_rejects_perimeters_in_embedded_and_standalone_styles(self):
        root = self.make_repo()
        for selector, decl in (
            (".boxed-list", "border: 1px solid var(--bilinux-line)"),
            ("button", "border: solid 1px color-mix(in srgb, currentColor 12%, transparent)"),
            (".card", "outline: 1px solid gray"),
            ("popover > contents", "box-shadow: 0 2px 8px gray,\n inset 0 0 0 1px var(--bilinux-line)"),
            ("label", "box-shadow: 0px 0px 0px 1px currentColor"),
            (".bilinux-rail-left", "border-left: 1px solid var(--bilinux-line)"),
            (".bilinux-rail-left", "border-right: 1px solid gray"),
            (".bilinux-rail-right", "border-right: 1px solid var(--bilinux-line)"),
            (".bilinux-rail-top", "border-top: 1px solid var(--bilinux-line)"),
            (".bilinux-rail-bottom", "border-bottom: 1px solid var(--bilinux-line)"),
            ("headerbar.bilinux-page-header", "border-top: 1px solid var(--bilinux-line)"),
            ("headerbar.bilinux-page-header", "border-bottom: 1px solid var(--bilinux-line)"),
            ("headerbar.bilinux-page-header, .card", "border-bottom: 1px solid var(--bilinux-line)"),
            (".bilinux-page-surface", "border-bottom: 1px solid var(--bilinux-line)"),
            (".bilinux-page-surface", "border: 1px solid var(--bilinux-line)"),
            (".bilinux-whisper-bubble-peer", "border-left: 1px solid var(--bilinux-line)"),
            ("button", "border-right: 1px solid var(--bilinux-line)"),
            ("popover > contents", "border-bottom: 1px solid var(--bilinux-line)"),
            (".bilinux-rail-left", "border-right: 1px solid var(--bilinux-line); border-top: 1px solid gray"),
            (".bilinux-rail-left", "border-right-width: 1px"),
            (".bilinux-player-surface", "border-top: 1px solid var(--bilinux-line)"),
            ("box", "border-left: 1px solid gray; border-right: 1px solid gray"),
            ("box", "border-style: solid; border-width: 1px; border-color: gray"),
        ):
            with self.subTest(decl=decl):
                css = f"{selector} {{ {decl}; }}"
                page = root / "app/src/widgets/example.rs"
                page.write_text(f'const EXTRA_CSS: &str = r"{css}";', encoding="utf-8")
                self.assertTrue(any("gray perimeter stroke" in e for e in ui_audit.audit(root).errors))
                page.unlink()
                path = root / "app/src/extra.css"
                path.write_text(css, encoding="utf-8")
                self.assertTrue(any("gray perimeter stroke" in e for e in ui_audit.audit(root).errors))
                path.unlink()

    def test_allows_content_facing_rail_and_fused_l_surface_dividers(self):
        root = self.make_repo()
        path = root / "app/src/dividers.css"
        path.write_text(
            ".bilinux-rail-left { border-right: 1px solid var(--bilinux-line); }"
            ".bilinux-rail-right { border-left: 1px solid var(--bilinux-line); }"
            ".bilinux-rail-top { border-bottom: 1px solid var(--bilinux-line); }"
            ".bilinux-rail-bottom { border-top: 1px solid var(--bilinux-line); }"
            ".bilinux-page-surface { border-style: solid; border-color: var(--bilinux-line); "
            "border-top-width: 1px; border-bottom-width: 0px; "
            "border-left-width: var(--bilinux-surface-bl-w, 0px); "
            "border-right-width: var(--bilinux-surface-br-w, 0px); }"
            ".bilinux-player-surface { border-style: solid; border-color: var(--bilinux-line); "
            "border-top-width: 1px; border-bottom-width: 0px; "
            "border-left-width: var(--bilinux-surface-bl-w, 0px); "
            "border-right-width: var(--bilinux-surface-br-w, 0px); }"
            "paned.bilinux-panel-paned > separator { background-color: var(--bilinux-line); }"
            ".bilinux-reply-composer { border-top: 1px solid var(--bilinux-line); }",
            encoding="utf-8",
        )
        self.assertEqual(ui_audit.audit(root).errors, [])

    def test_only_dedicated_handle_can_draw_player_seam(self):
        root = self.make_repo()
        path = root / "app/src/handle.css"
        line = " { background-image: image(var(--bilinux-line)); background-size: 1px 100%; }"
        handle = ".bilinux-player-tabs-splitter"
        path.write_text(handle + line, encoding="utf-8")
        self.assertEqual(ui_audit.audit(root).errors, [])
        for selector in (".bilinux-player-tabs", ".bilinux-player-surface", ".bilinux-rail-left",
                         ".card", handle + ", .bilinux-player-surface"):
            with self.subTest(selector=selector):
                path.write_text(selector + line, encoding="utf-8")
                self.assertTrue(any("gray perimeter stroke" in e for e in ui_audit.audit(root).errors))
        path.write_text(handle + " { border: 1px solid gray; }", encoding="utf-8")
        self.assertTrue(any("gray perimeter stroke" in e for e in ui_audit.audit(root).errors))

    def test_preserves_dividers_soft_shadows_and_state_feedback(self):
        root = self.make_repo()
        (root / "app/src/extra.css").write_text(
            "/* border: 1px solid gray; */ .card { border: 0; box-shadow: 0 1px 3px gray; }"
            " .boxed-list > row { border-bottom: 1px solid var(--bilinux-line); }"
            " button:checked { box-shadow: inset 0 0 0 2px var(--accent-bg-color); }"
            " button:focus-visible { outline: 2px solid var(--bilinux-focus-ring); }"
            " avatar:hover { border: 2px solid var(--bilinux-avatar-ring-hover); }",
            encoding="utf-8",
        )
        self.assertEqual(ui_audit.audit(root).errors, [])


class CssClassConsistencyTests(FixtureCase):
    def test_orphan_css_class_fails(self):
        root = self.make_repo()
        rail = root / "app" / "src" / "widgets" / "rail.rs"
        rail.write_text(
            'pub(crate) const CSS: &str = r"\n'
            ".bilinux-rail-left { color: var(--window-fg-color); }\n"
            ".bilinux-unused { color: var(--window-fg-color); }\n"
            '";\n'
            'pub fn apply(side: &str) { w.add_css_class(&format!("bilinux-rail-{side}")); }\n',
            encoding="utf-8",
        )
        errors = ui_audit.audit(root).errors
        self.assertEqual(len(errors), 1, errors)
        self.assertIn("orphan CSS class `.bilinux-unused`", errors[0])

    def test_dangling_css_class_fails(self):
        root = self.make_repo()
        page = root / "app" / "src" / "pages" / "extra.rs"
        page.write_text('pub fn bad() { w.add_css_class("bilinux-ghost"); }\n', encoding="utf-8")
        errors = ui_audit.audit(root).errors
        self.assertEqual(len(errors), 1, errors)
        self.assertIn("dangling CSS class `bilinux-ghost`", errors[0])

    def test_undocumented_theme_css_fn_fails(self):
        root = self.make_repo()
        theme = root / "app" / "src" / "theme.rs"
        theme.write_text(
            theme.read_text(encoding="utf-8")
            + 'fn undocumented_css() -> String { String::from(".bilinux-card { padding: 0; }") }\n',
            encoding="utf-8",
        )
        errors = ui_audit.audit(root).errors
        self.assertEqual(len(errors), 1, errors)
        self.assertIn("`undocumented_css()` is not documented", errors[0])


class StatusPageGuardTests(FixtureCase):
    def test_status_page_without_class_fails_even_with_comment(self):
        root = self.make_repo()
        page = root / "app" / "src" / "pages" / "extra.rs"
        page.write_text(
            'pub fn bad() {\n'
            '    let s = adw::StatusPage::builder().title("Empty").build();\n'
            "    // STATUS_PAGE\n"
            "}\n",
            encoding="utf-8",
        )
        errors = ui_audit.audit(root).errors
        self.assertEqual(len(errors), 1, errors)
        self.assertIn("missing `theme::STATUS_PAGE`", errors[0])

    def test_status_page_with_post_build_add_css_class_passes(self):
        root = self.make_repo()
        page = root / "app" / "src" / "pages" / "extra.rs"
        page.write_text(
            "use crate::theme;\n"
            "pub fn ok() {\n"
            '    let s = adw::StatusPage::builder().title("Empty").build();\n'
            "    s.add_css_class(theme::STATUS_PAGE);\n"
            "}\n",
            encoding="utf-8",
        )
        self.assertEqual(ui_audit.audit(root).errors, [])


    def test_status_page_branch_does_not_borrow_next_status_page_class(self):
        root = self.make_repo()
        page = root / "app" / "src" / "pages" / "extra.rs"
        page.write_text(
            "use crate::theme;\n"
            "pub fn bad(flag: bool) -> adw::StatusPage {\n"
            "    if flag {\n"
            '        adw::StatusPage::builder().title("Missing").build()\n'
            "    } else {\n"
            '        adw::StatusPage::builder().title("Ok").css_classes([theme::STATUS_PAGE]).build()\n'
            "    }\n"
            "}\n",
            encoding="utf-8",
        )
        errors = ui_audit.audit(root).errors
        self.assertEqual(len(errors), 1, errors)
        self.assertIn("extra.rs:4", errors[0])
        self.assertIn("missing `theme::STATUS_PAGE`", errors[0])


class MenuButtonGuardTests(FixtureCase):
    def test_raw_menu_model_builder_and_setter_fail_outside_theme_rs(self):
        for bad_body, expected in (
            (
                "pub fn bad(menu: &gio::Menu) {\n"
                "    let _ = gtk4::MenuButton::builder().menu_model(menu).build();\n"
                "}\n",
                "raw `.menu_model(...)` outside theme.rs",
            ),
            (
                "pub fn bad(btn: &gtk4::MenuButton, menu: &gio::Menu) {\n"
                "    btn.set_menu_model(Some(menu));\n"
                "}\n",
                "raw `set_menu_model(...)` outside theme.rs",
            ),
        ):
            with self.subTest(expected=expected):
                root = self.make_repo()
                page = root / "app" / "src" / "pages" / "extra.rs"
                page.write_text(bad_body, encoding="utf-8")
                errors = ui_audit.audit(root).errors
                self.assertEqual(len(errors), 1, errors)
                self.assertIn(expected, errors[0])

    def test_getter_popover_from_model_theme_factory_and_cfg_test_pass(self):
        root = self.make_repo()
        theme = root / "app" / "src" / "theme.rs"
        theme.write_text(
            theme.read_text(encoding="utf-8")
            + "pub fn menu_button(menu: &gio::Menu) -> gtk4::MenuButton {\n"
            + "    gtk4::MenuButton::builder().menu_model(menu).build()\n"
            + "}\n",
            encoding="utf-8",
        )
        page = root / "app" / "src" / "pages" / "extra.rs"
        page.write_text(
            "pub fn ok(btn: &gtk4::MenuButton, menu: &gio::Menu) {\n"
            "    let _ = btn.menu_model();\n"
            "    let _ = gtk4::PopoverMenu::from_model(Some(menu));\n"
            "    let _ = crate::theme::menu_button(menu);\n"
            "}\n"
            "#[cfg(test)]\n"
            "mod tests {\n"
            "    fn t(menu: &gio::Menu) {\n"
            "        let b = gtk4::MenuButton::builder().menu_model(menu).build();\n"
            "        b.set_menu_model(Some(menu));\n"
            "    }\n"
            "}\n",
            encoding="utf-8",
        )
        self.assertEqual(ui_audit.audit(root).errors, [])


class InteractBaseClassGuardTests(FixtureCase):
    def test_interact_done_without_interact_btn_fails(self):
        root = self.make_repo()
        theme = root / "app" / "src" / "theme.rs"
        theme.write_text(
            theme.read_text(encoding="utf-8")
            + 'pub const INTERACT_BTN: &str = "bilinux-interact-btn";\n'
            + 'pub const INTERACT_DONE: &str = "bilinux-interact-done";\n'
            + 'fn interact_css() -> String { String::from("button.bilinux-interact-btn {} button.bilinux-interact-done {}") }\n',
            encoding="utf-8",
        )
        spec = root / "docs" / "ui" / "design-system.md"
        spec.write_text(spec.read_text(encoding="utf-8") + "`interact_css()`\n", encoding="utf-8")
        # Keep INTERACT_BTN referenced in another file so Check 5 does not flag it as orphan.
        home = root / "app" / "src" / "pages" / "home.rs"
        home.write_text(
            home.read_text(encoding="utf-8")
            + "pub fn ok_btn(b: &gtk4::Button) {\n"
            + "    b.add_css_class(theme::INTERACT_BTN);\n"
            + "    b.add_css_class(theme::INTERACT_DONE);\n"
            + "}\n",
            encoding="utf-8",
        )
        page = root / "app" / "src" / "pages" / "extra.rs"
        page.write_text(
            "use crate::theme;\n"
            "pub fn bad(b: &gtk4::Button) {\n"
            "    b.add_css_class(theme::INTERACT_DONE);\n"
            "}\n",
            encoding="utf-8",
        )
        errors = ui_audit.audit(root).errors
        self.assertEqual(len(errors), 1, errors)
        self.assertIn("extra.rs:3", errors[0])
        self.assertIn("without base class `theme::INTERACT_BTN`", errors[0])

    def test_interact_done_with_interact_btn_or_in_cfg_test_passes(self):
        root = self.make_repo()
        theme = root / "app" / "src" / "theme.rs"
        theme.write_text(
            theme.read_text(encoding="utf-8")
            + 'pub const INTERACT_BTN: &str = "bilinux-interact-btn";\n'
            + 'pub const INTERACT_DONE: &str = "bilinux-interact-done";\n'
            + 'fn interact_css() -> String { String::from("button.bilinux-interact-btn {} button.bilinux-interact-done {}") }\n',
            encoding="utf-8",
        )
        spec = root / "docs" / "ui" / "design-system.md"
        spec.write_text(spec.read_text(encoding="utf-8") + "`interact_css()`\n", encoding="utf-8")
        page = root / "app" / "src" / "pages" / "extra.rs"
        page.write_text(
            "use crate::theme;\n"
            "pub fn ok(b: &gtk4::Button) {\n"
            "    b.add_css_class(theme::INTERACT_BTN);\n"
            "    b.add_css_class(theme::INTERACT_DONE);\n"
            "}\n",
            encoding="utf-8",
        )
        test_only = root / "app" / "src" / "pages" / "other.rs"
        test_only.write_text(
            "#[cfg(test)]\n"
            "mod tests {\n"
            "    fn t(b: &gtk4::Button) { b.add_css_class(crate::theme::INTERACT_DONE); }\n"
            "}\n",
            encoding="utf-8",
        )
        self.assertEqual(ui_audit.audit(root).errors, [])


class PcDesktopDesignTests(FixtureCase):
    def test_clean_repo_passes_check_9(self):
        root = self.make_repo()
        self.assertEqual(ui_audit.audit(root).errors, [])

    def test_missing_spec_file_fails(self):
        root = self.make_repo()
        (root / "docs" / "ui" / "pc-desktop-design.md").unlink()
        errors = ui_audit.audit(root).errors
        self.assertTrue(
            any("docs/ui/pc-desktop-design.md" in e for e in errors),
            errors,
        )

    def test_missing_principle_anchor_fails(self):
        root = self.make_repo()
        spec = root / "docs" / "ui" / "pc-desktop-design.md"
        spec.write_text(spec.read_text(encoding="utf-8").replace("大热区", ""), encoding="utf-8")
        errors = ui_audit.audit(root).errors
        self.assertTrue(any("大热区" in e for e in errors), errors)

    def test_missing_routes_or_agents_anchor_fail(self):
        cases = (
            (Path("AGENTS.md"), "AGENTS.md"),
            (Path("docs/ui/index.md"), "docs/ui/index.md"),
            (Path("docs/ui/design-system.md"), "docs/ui/design-system.md"),
        )
        for rel_path, expected in cases:
            with self.subTest(file=expected):
                root = self.make_repo()
                target = root / rel_path
                text = target.read_text(encoding="utf-8")
                target.write_text(text.replace("pc-desktop-design.md", "removed.md"), encoding="utf-8")
                errors = ui_audit.audit(root).errors
                self.assertTrue(any(e.startswith(f"ERROR {expected}:") for e in errors), errors)

    def test_d2_anti_regression_guards(self):
        cases = (
            (
                Path("app/src/panels/intro.rs"),
                "pub fn f() { panel_header(\"简介\"); }\n",
                "panel_header(",
            ),
            (
                Path("app/src/panels/intro.rs"),
                "pub fn f() { let _ = gtk4::FlowBox::new(); }\n",
                "WrapBox",
            ),
            (
                Path("app/src/layout_build.rs"),
                "pub fn f(switcher: &gtk4::Widget) { switcher.set_halign(gtk4::Align::Start); }\n",
                "Align::Start",
            ),
            (
                Path("app/src/player_window.rs"),
                "pub fn f() { let _ = focus_main_button(cb); }\n",
                "focus_main_button(",
            ),
        )
        for rel_path, bad_src, needle in cases:
            with self.subTest(file=rel_path.as_posix(), needle=needle):
                root = self.make_repo()
                target = root / rel_path
                target.parent.mkdir(parents=True, exist_ok=True)
                target.write_text(bad_src, encoding="utf-8")
                errors = ui_audit.audit(root).errors
                self.assertTrue(
                    any(e.startswith(f"ERROR {rel_path.as_posix()}:") and needle in e for e in errors),
                    errors,
                )

                # Comments and #[cfg(test)] items must not trigger the guard.
                target.write_text(
                    f"// {bad_src}#[cfg(test)]\nmod tests {{\n    {bad_src}}}\n",
                    encoding="utf-8",
                )
                self.assertEqual(ui_audit.audit(root).errors, [])

    def test_d3_anti_regression_guards(self):
        for rel_path in (Path("app/src/controls.rs"), Path("app/src/pages/player.rs")):
            with self.subTest(paused_label=rel_path.as_posix()):
                root = self.make_repo()
                target = root / rel_path
                target.parent.mkdir(parents=True, exist_ok=True)
                bad_src = "pub fn f() { let paused_label = 1; let _ = paused_label; }\n"
                target.write_text(bad_src, encoding="utf-8")
                errors = ui_audit.audit(root).errors
                self.assertTrue(
                    any(
                        e.startswith(f"ERROR {rel_path.as_posix()}:") and "paused_label" in e
                        for e in errors
                    ),
                    errors,
                )

                target.write_text(
                    f"// {bad_src}#[cfg(test)]\nmod tests {{\n    {bad_src}}}\n",
                    encoding="utf-8",
                )
                self.assertEqual(ui_audit.audit(root).errors, [])

        with self.subTest(osd_val_fill="resting"):
            root = self.make_repo()
            player_rs = root / "app" / "src" / "pages" / "player.rs"
            player_rs.parent.mkdir(parents=True, exist_ok=True)
            player_rs.write_text(
                'pub(crate) const CSS: &str = r"\n'
                '.bilinux-osd menubutton.bilinux-osd-val > button {\n'
                '  min-height: 32px; background-color: var(--osd-fill);\n'
                '}\n";\n'
                'pub fn used(w: &gtk4::Widget) { w.add_css_class("bilinux-osd"); '
                'w.add_css_class("bilinux-osd-val"); }\n',
                encoding="utf-8",
            )
            errors = ui_audit.audit(root).errors
            self.assertTrue(
                any(
                    e.startswith("ERROR app/src/pages/player.rs:")
                    and ".bilinux-osd-val > button" in e
                    for e in errors
                ),
                errors,
            )

            player_rs.write_text(
                'pub(crate) const CSS: &str = r"\n'
                '.bilinux-osd menubutton.bilinux-osd-val > button {\n'
                '  min-height: 32px; background-color: transparent;\n'
                '}\n'
                '.bilinux-osd menubutton.bilinux-osd-val > button:hover {\n'
                '  background-color: var(--osd-fill-hover);\n'
                '}\n";\n'
                'pub fn used(w: &gtk4::Widget) { w.add_css_class("bilinux-osd"); '
                'w.add_css_class("bilinux-osd-val"); }\n',
                encoding="utf-8",
            )
            self.assertEqual(ui_audit.audit(root).errors, [])

    def test_d4_anti_regression_guards(self):
        with self.subTest(dyn_action_row="claiming_cell"):
            root = self.make_repo()
            row_rs = root / "app" / "src" / "widgets" / "dyn_action_row.rs"
            row_rs.parent.mkdir(parents=True, exist_ok=True)
            row_rs.write_text(
                "fn claiming_cell(button: &gtk4::Button) -> gtk4::Box {\n"
                "    gtk4::Box::builder().halign(gtk4::Align::Center).build()\n"
                "}\n",
                encoding="utf-8",
            )
            errors = ui_audit.audit(root).errors
            self.assertTrue(
                any(
                    e.startswith("ERROR app/src/widgets/dyn_action_row.rs:")
                    and "`claiming_cell`" in e
                    for e in errors
                ),
                errors,
            )

            # Inner icon+label content box centering must stay allowed.
            row_rs.write_text(
                "fn claiming_cell(button: &gtk4::Button) -> gtk4::Box {\n"
                "    gtk4::Box::builder().hexpand(true).halign(gtk4::Align::Fill).build()\n"
                "}\n"
                "fn f() {\n"
                "    let content = gtk4::Box::builder().halign(gtk4::Align::Center).build();\n"
                "    let btn = gtk4::Button::builder().hexpand(true).halign(gtk4::Align::Fill).build();\n"
                "    let _ = (content, btn);\n"
                "}\n"
                "// gtk4::Button::builder().halign(gtk4::Align::Center).build();\n"
                "#[cfg(test)]\n"
                "mod tests { fn t() { let _ = gtk4::Button::builder().halign(gtk4::Align::Center).build(); } }\n",
                encoding="utf-8",
            )
            self.assertEqual(ui_audit.audit(root).errors, [])

        with self.subTest(dyn_action_row="button_builder"):
            root = self.make_repo()
            row_rs = root / "app" / "src" / "widgets" / "dyn_action_row.rs"
            row_rs.parent.mkdir(parents=True, exist_ok=True)
            row_rs.write_text(
                "fn f() {\n"
                "    let btn = gtk4::Button::builder().halign(gtk4::Align::Center).build();\n"
                "    let _ = btn;\n"
                "}\n",
                encoding="utf-8",
            )
            errors = ui_audit.audit(root).errors
            self.assertTrue(
                any(
                    e.startswith("ERROR app/src/widgets/dyn_action_row.rs:")
                    and "button builder" in e
                    for e in errors
                ),
                errors,
            )

        with self.subTest(theme_shadows="inset_and_spread"):
            root = self.make_repo()
            theme_rs = root / "app" / "src" / "theme.rs"
            base = theme_rs.read_text(encoding="utf-8")
            theme_rs.write_text(
                base
                + "\npub const CARD_SHADOWS_DARK: CardShadows = CardShadows {\n"
                + "    rest: &[layer(true, 1.0, 0.0, 0.0, WHITE, 0.05), layer(false, 0.0, 0.0, 1.0, BLACK, 0.35)],\n"
                + "    hover: &[], pressed: &[],\n"
                + "};\n",
                encoding="utf-8",
            )
            errors = ui_audit.audit(root).errors
            self.assertTrue(
                any("inset highlight layers" in e for e in errors),
                errors,
            )
            self.assertTrue(
                any("nonzero-spread border layers" in e for e in errors),
                errors,
            )

            theme_rs.write_text(
                base
                + "\npub const CARD_SHADOWS_DARK: CardShadows = CardShadows {\n"
                + "    rest: &[layer(false, 1.0, 4.0, 0.0, BLACK, 0.14)],\n"
                + "    hover: &[], pressed: &[],\n"
                + "};\n"
                + "pub const CARD_SHADOWS_LIGHT: CardShadows = CardShadows {\n"
                + "    rest: &[layer(false, 1.0, 3.0, 0.0, INK, 0.04)],\n"
                + "    hover: &[], pressed: &[],\n"
                + "};\n",
                encoding="utf-8",
            )
            self.assertEqual(ui_audit.audit(root).errors, [])

        with self.subTest(home_css="feed_card_padding"):
            root = self.make_repo()
            home_rs = root / "app" / "src" / "pages" / "home.rs"
            base_home = home_rs.read_text(encoding="utf-8")
            home_rs.write_text(
                base_home
                + '\npub(crate) const CSS: &str = r"\n'
                '.bilinux-feed-card {\n'
                '  background-color: var(--card-bg-color); padding: 4px;\n'
                '}\n";\n'
                'pub fn used_card(w: &gtk4::Widget) { w.add_css_class("bilinux-feed-card"); }\n',
                encoding="utf-8",
            )
            errors = ui_audit.audit(root).errors
            self.assertTrue(
                any(
                    e.startswith("ERROR app/src/pages/home.rs:")
                    and "must not set `padding`" in e
                    for e in errors
                ),
                errors,
            )

            home_rs.write_text(
                base_home
                + '\npub(crate) const CSS: &str = r"\n'
                '.bilinux-feed-card {\n'
                '  background-color: var(--card-bg-color);\n'
                '}\n'
                '.bilinux-feed-card.bilinux-media-card {\n'
                '  padding: 0;\n'
                '}\n";\n'
                'pub fn used_card(w: &gtk4::Widget) { w.add_css_class("bilinux-feed-card"); '
                'w.add_css_class("bilinux-media-card"); }\n',
                encoding="utf-8",
            )
            self.assertEqual(ui_audit.audit(root).errors, [])

    def test_dyn_flat_card_and_up_strip_guards(self):
        with self.subTest(dyn_card="snapshot_card"):
            root = self.make_repo()
            dyn_card_rs = root / "app" / "src" / "widgets" / "dyn_card.rs"
            dyn_card_rs.parent.mkdir(parents=True, exist_ok=True)
            dyn_card_rs.write_text(
                "fn snapshot(w: &gtk4::Widget, s: &gtk4::Widget, snap: &gtk4::Snapshot) {\n"
                "    snapshot_card(w, s, snap, 0.0, 0.0);\n"
                "}\n",
                encoding="utf-8",
            )
            errors = ui_audit.audit(root).errors
            self.assertTrue(
                any(
                    e.startswith("ERROR app/src/widgets/dyn_card.rs:")
                    and "snapshot_flat_card" in e
                    for e in errors
                ),
                errors,
            )

            # Comments, #[cfg(test)], and snapshot_flat_card must pass cleanly.
            dyn_card_rs.write_text(
                "// snapshot_card(w, s, snap, 0.0, 0.0);\n"
                "fn snapshot(w: &gtk4::Widget, s: &gtk4::Widget, snap: &gtk4::Snapshot) {\n"
                "    snapshot_flat_card(w, s, snap, 0.0);\n"
                "}\n"
                "#[cfg(test)]\n"
                "mod tests { fn t() { snapshot_card(w, s, snap, 0.0, 0.0); } }\n",
                encoding="utf-8",
            )
            self.assertEqual(ui_audit.audit(root).errors, [])

        with self.subTest(up_strip="border_bottom"):
            root = self.make_repo()
            design_md = root / "docs" / "ui" / "design-system.md"
            design_md.write_text(
                design_md.read_text(encoding="utf-8") + "\n`dynamics_css`\n",
                encoding="utf-8",
            )
            theme_rs = root / "app" / "src" / "theme.rs"
            base = theme_rs.read_text(encoding="utf-8")
            theme_rs.write_text(
                base
                + '\npub const UP_STRIP: &str = "bilinux-up-strip";\n'
                + 'pub(crate) fn dynamics_css() -> String {\n'
                + '    format!(r".{UP_STRIP} {{\n'
                + '  background-color: var(--window-bg-color);\n'
                + '  border-bottom: 1px solid var(--bilinux-line);\n'
                + '}}")\n'
                + '}\n'
                + 'pub fn used_strip(w: &gtk4::Widget) { w.add_css_class(UP_STRIP); }\n',
                encoding="utf-8",
            )
            errors = ui_audit.audit(root).errors
            self.assertTrue(
                any(
                    e.startswith("ERROR app/src/theme.rs:")
                    and ".bilinux-up-strip" in e
                    for e in errors
                ),
                errors,
            )

            theme_rs.write_text(
                base
                + '\npub const UP_STRIP: &str = "bilinux-up-strip";\n'
                + 'pub(crate) fn dynamics_css() -> String {\n'
                + '    format!(r".{UP_STRIP} {{\n'
                + '  background-color: var(--window-bg-color);\n'
                + '}}")\n'
                + '}\n'
                + 'pub fn used_strip(w: &gtk4::Widget) { w.add_css_class(UP_STRIP); }\n',
                encoding="utf-8",
            )
            self.assertEqual(ui_audit.audit(root).errors, [])


class PopupMenuTests(FixtureCase):
    def make_menu_repo(self):
        root = self.make_repo()
        for relative in ("app/src/widgets/popup_menu.rs", "app/src/theme.rs", "app/src/pages/account.rs"):
            target = root / relative
            target.write_text((REPO_ROOT / relative).read_text(encoding="utf-8"), encoding="utf-8")
        return root

    def errors(self, root):
        report = ui_audit.AuditReport()
        ui_audit.check_popup_menus(root, report)
        return report.errors

    def test_shared_native_and_custom_menu_contract_passes(self):
        self.assertEqual(self.errors(self.make_menu_repo()), [])

    def test_compact_or_centered_action_targets_fail(self):
        for old, new in ((".halign(gtk4::Align::Fill)", ".halign(gtk4::Align::Center)"),
                         (".hexpand(true)", ".hexpand(false)"),
                         (".vexpand(false)", ".vexpand(true)")):
            with self.subTest(change=new):
                root = self.make_menu_repo()
                helper = root / "app/src/widgets/popup_menu.rs"
                helper.write_text(helper.read_text(encoding="utf-8").replace(old, new), encoding="utf-8")
                self.assertTrue(any("whole row" in error for error in self.errors(root)))

    def test_menu_row_padding_or_asymmetric_separator_drift_fails(self):
        for old, new in (("min-height: 34px;", "min-height: 40px;"),
                         ("padding: 0 12px;", "padding: 0 16px;"),
                         ("margin: 6px 0;", "margin: 2px 0 8px;")):
            with self.subTest(change=new):
                root = self.make_menu_repo()
                theme = root / "app/src/theme.rs"
                theme.write_text(theme.read_text(encoding="utf-8").replace(old, new), encoding="utf-8")
                self.assertTrue(any("shared menu geometry" in error for error in self.errors(root)))

    def test_avatar_row_requires_symmetric_padding_and_shared_modifier(self):
        for padding in ("4px 12px", "6px 12px 6px 12px", "6px 6px 6px 6px"):
            with self.subTest(padding=padding):
                root = self.make_menu_repo()
                theme = root / "app/src/theme.rs"
                theme.write_text(theme.read_text(encoding="utf-8").replace(
                    "padding: 6px 12px 6px 6px;", f"padding: {padding};"), encoding="utf-8")
                self.assertTrue(any("bilinux-menu-avatar-row" in error for error in self.errors(root)))
        root = self.make_menu_repo()
        helper = root / "app/src/widgets/popup_menu.rs"
        helper.write_text(helper.read_text(encoding="utf-8").replace(
            "row.add_css_class(theme::MENU_AVATAR_ROW);", ""), encoding="utf-8")
        self.assertTrue(any("avatar menu rows" in error for error in self.errors(root)))

    def test_avatar_and_action_row_box_models_cannot_drift(self):
        for old, new in (("min-height: 32px;\n  padding: 6px 12px 6px 6px;", "min-height: 34px;\n  padding: 6px 12px 6px 6px;"),
                         ("min-height: 44px;", "min-height: 40px;"),
                         ("min-height: 44px;", "min-height: 44px;\n  padding: 6px 12px 6px 6px;")):
            with self.subTest(change=new):
                root = self.make_menu_repo()
                theme = root / "app/src/theme.rs"
                theme.write_text(theme.read_text(encoding="utf-8").replace(old, new), encoding="utf-8")
                self.assertTrue(self.errors(root))
        for replacement in ("", "add_btn.add_css_class(theme::MENU_AVATAR_ROW);"):
            with self.subTest(modifier=replacement):
                root = self.make_menu_repo()
                page = root / "app/src/pages/account.rs"
                page.write_text(page.read_text(encoding="utf-8").replace(
                    "add_btn.add_css_class(theme::MENU_AVATAR_ACTION_ROW);", replacement), encoding="utf-8")
                self.assertTrue(any("account add action" in error for error in self.errors(root)))

    def test_nested_menu_spacing_and_arrow_fail(self):
        for old, new in ((".spacing(0)", ".spacing(4)"), (".has_arrow(false)", ".has_arrow(true)")):
            with self.subTest(change=new):
                root = self.make_menu_repo()
                helper = root / "app/src/widgets/popup_menu.rs"
                helper.write_text(helper.read_text(encoding="utf-8").replace(old, new), encoding="utf-8")
                self.assertTrue(self.errors(root))

    def test_account_add_action_cannot_bypass_shared_row_factory(self):
        root = self.make_menu_repo()
        page = root / "app/src/pages/account.rs"
        page.write_text(page.read_text(encoding="utf-8").replace(
            "let add_btn = crate::widgets::popup_menu::icon_button", "let add_btn = compact_icon_button"), encoding="utf-8")
        self.assertTrue(any("account add action" in error for error in self.errors(root)))


class RealRepositoryTests(FixtureCase):
    def test_real_repository_passes_ui_audit(self):
        proc = self.run_cli("--root", str(REPO_ROOT))
        self.assertEqual(proc.returncode, 0, proc.stdout + proc.stderr)
        lines = proc.stdout.splitlines()
        self.assertEqual(lines[-1:], ["RESULT ui-audit PASS errors=0 warnings=0"], proc.stdout)
        self.assertFalse((SCRIPT.parent / "__pycache__").exists(), "test left __pycache__ in scripts/dev")


if __name__ == "__main__":
    unittest.main()
