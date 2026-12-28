#!/usr/bin/env python3
"""Offline regressions for the live measurement script; never opens a window."""

import shlex
import subprocess
import tempfile
import unittest
from pathlib import Path


SCRIPT = Path(__file__).resolve().parents[1] / "accept" / "live-onscreen.sh"


def shell(body: str, cwd: Path | None = None) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        ["bash", "-c", f"source {shlex.quote(str(SCRIPT))}\n{body}"],
        cwd=cwd,
        capture_output=True,
        text=True,
        timeout=5,
        check=False,
    )


class LiveOnscreenTests(unittest.TestCase):
    def test_source_only_loads_helpers(self):
        result = shell("declare -F main >/dev/null")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout, "")

    def test_valid_arguments_and_round_selection(self):
        result = shell(
            "parse_args --seconds 12 --only M,B --room 23929781 && "
            '[[ "$secs" == 12 && "$room" == 23929781 ]] && '
            "want M && want B && ! want I"
        )
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_invalid_arguments_fail_before_build_or_gui(self):
        for args in [
            ["--seconds"],
            ["--seconds", "11"],
            ["--seconds", "21"],
            ["--seconds", "000000000000000012"],
            ["--room", "0"],
            ["--room", "live:23929781"],
            ["--only"],
            ["--only", "I,X"],
            ["--only", "M,"],
            ["--only", ""],
            ["--only", "W"],
            ["--only", "B,BWX"],
        ]:
            with self.subTest(args=args):
                result = subprocess.run(
                    ["bash", str(SCRIPT), *args],
                    capture_output=True,
                    text=True,
                    timeout=5,
                    check=False,
                )
                self.assertEqual(result.returncode, 2, result.stdout + result.stderr)
                self.assertNotIn("Compiling", result.stderr)

    def test_fullscreen_failure_is_fatal(self):
        with tempfile.TemporaryDirectory(prefix="bilinux-live-test-") as tmp:
            result = shell(
                'niri_window() { echo "7 no 1280x720 eDP-1"; }\n'
                "sleep() { :; }\n"
                f"fullscreen {shlex.quote(tmp)} $$ mpv"
            )
            self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
            self.assertIn("fullscreen=no", (Path(tmp) / "meta.txt").read_text())

    def test_windowed_round_is_selectable(self):
        result = shell(
            "parse_args --only B,BW && want BW && want B && ! want M"
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        result = shell("parse_args --only BW && ! want B")
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_windowed_maximizes_once_and_records_state(self):
        with tempfile.TemporaryDirectory(prefix="bilinux-live-test-") as tmp:
            log = Path(tmp) / "niri.log"
            result = shell(
                'niri_window() { echo "7 no 1690x1040 eDP-1"; }\n'
                f'niri() {{ echo "$*" >>{shlex.quote(str(log))}; touch {shlex.quote(tmp)}/max; }}\n'
                f'niri_maximized() {{ [[ -e {shlex.quote(tmp)}/max ]] && echo yes || echo no; }}\n'
                "sleep() { :; }\n"
                f"windowed {shlex.quote(tmp)} $$ app"
            )
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            self.assertEqual(
                log.read_text().splitlines(),
                ["msg action focus-window --id 7", "msg action maximize-column"],
            )
            self.assertIn("fullscreen=no maximized=yes", (Path(tmp) / "meta.txt").read_text())

    def test_windowed_does_not_toggle_an_already_maximized_column(self):
        with tempfile.TemporaryDirectory(prefix="bilinux-live-test-") as tmp:
            result = shell(
                'niri_window() { echo "7 no 1690x1040 eDP-1"; }\n'
                'niri() { echo called; exit 9; }\n'
                "niri_maximized() { echo yes; }\n"
                f"windowed {shlex.quote(tmp)} $$ app"
            )
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            self.assertNotIn("called", result.stdout)

    def test_windowed_rejects_fullscreen_or_unmaximized(self):
        for fs, maximized in [("yes", "yes"), ("no", "no")]:
            with self.subTest(fs=fs, maximized=maximized), tempfile.TemporaryDirectory(
                prefix="bilinux-live-test-"
            ) as tmp:
                result = shell(
                    f'niri_window() {{ echo "7 {fs} 1706x1066 eDP-1"; }}\n'
                    "niri() { :; }\n"
                    f"niri_maximized() {{ echo {maximized}; }}\n"
                    "sleep() { :; }\n"
                    f"windowed {shlex.quote(tmp)} $$ app"
                )
                self.assertEqual(result.returncode, 1, result.stdout + result.stderr)

    def test_fullscreen_success(self):
        with tempfile.TemporaryDirectory(prefix="bilinux-live-test-") as tmp:
            result = shell(
                'niri_window() { echo "7 yes 1706x1066 eDP-1"; }\n'
                f"fullscreen {shlex.quote(tmp)} $$ mpv"
            )
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            self.assertIn("fullscreen=yes", (Path(tmp) / "meta.txt").read_text())

    def test_url_properties_are_rejected_before_ipc(self):
        for prop in ["path", "filename", "stream-open-filename"]:
            with self.subTest(prop=prop):
                result = shell(f"mpv_get /nonexistent-test.sock {prop}")
                self.assertEqual(result.returncode, 2, result.stderr)
                self.assertEqual(result.stdout, "")

    def measure(self, *, samples=12, gpu="16.4", match="") -> subprocess.CompletedProcess[str]:
        with tempfile.TemporaryDirectory(prefix="bilinux-live-test-") as tmp:
            cwd = Path(tmp)
            (cwd / "scripts" / "measure").mkdir(parents=True)
            cost = cwd / "scripts" / "measure" / "cost.py"
            cost.write_text(
                "#!/usr/bin/env python3\n"
                "import sys\n"
                "expected = " + repr(["--match", match] if match else []) + "\n"
                "assert sys.argv[5:] == expected, sys.argv\n"
                f"for i in range(1, {samples + 1}):\n"
                f' print(f"sample label=I t={{i}} cpu=2.0 gpu_w={gpu} gpu_util=1")\n'
                'print("cost label=I seconds=12 cpu_median=2.0 gpu_w_median=16.4 procs=1")\n'
            )
            cost.chmod(0o755)
            (cwd / "I").mkdir()
            return shell(
                "secs=12; PLANES=0; niri_pid=$$\n"
                'niri_cpu() { for (( i=1; i<=12; i++ )); do echo "t=$i total=2.0"; done; }\n'
                f"measure I {shlex.quote(match)}",
                cwd,
            )

    def test_complete_samples_and_space_in_match(self):
        result = self.measure(match="a synthetic process")
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_incomplete_samples_are_rejected(self):
        result = self.measure(samples=11)
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("incomplete", result.stderr)

    def test_missing_gpu_values_are_rejected(self):
        result = self.measure(gpu="nan")
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("missing values", result.stderr)

    def test_live_selection_must_match_without_using_urls(self):
        with tempfile.TemporaryDirectory(prefix="bilinux-live-test-") as tmp:
            a, b = Path(tmp) / "a.log", Path(tmp) / "b.log"
            line = (
                "INFO live stream selected room_id=23929781 qn=10000 "
                "accept_qn=[10000, 400] protocol=HttpStream format=Flv codec=Avc\n"
            )
            a.write_text(line)
            b.write_text(line)
            call = f"same_selection {shlex.quote(str(a))} {shlex.quote(str(b))}"
            self.assertEqual(shell(call).returncode, 0)
            b.write_text(line.replace("qn=10000", "qn=400"))
            self.assertEqual(shell(call).returncode, 1)
            b.write_text("INFO unrelated log\n")
            self.assertEqual(shell(call).returncode, 1)

    def test_video_statistics_reject_pause_missing_samples_and_mode_changes(self):
        with tempfile.TemporaryDirectory(prefix="bilinux-live-test-") as tmp:
            stats = Path(tmp) / "stats.txt"
            normal = "stats t=1 renders=60 hwdec=nvdec fps=60.000\n"
            call = f"secs=12; video_samples {shlex.quote(str(stats))} 1"
            stats.write_text(normal * 13)
            self.assertEqual(shell(call).returncode, 0)
            for bad in ["renders=0", "hwdec=no", "fps=30.000"]:
                with self.subTest(bad=bad):
                    key = bad.split("=")[0]
                    original = next(field for field in normal.split() if field.startswith(key + "="))
                    stats.write_text(normal * 12 + normal.replace(original, bad))
                    self.assertEqual(shell(call).returncode, 1)
            stats.write_text(normal * 5)
            self.assertEqual(shell(call).returncode, 1)

    def test_final_mpv_metadata_requires_actual_hwdec_dimensions_and_fps(self):
        good = (
            "hwdec-current=nvdec video-format=h264 video-params/w=1920 "
            "video-params/h=1080 container-fps=60.0"
        )
        self.assertEqual(shell(f"mpv_metadata_valid {shlex.quote(good)}").returncode, 0)
        for metadata in [
            good.replace("hwdec-current=nvdec", "hwdec-current=no"),
            good.replace("hwdec-current=nvdec", "hwdec-current=nvdec-copy"),
            good.replace("video-params/w=1920", "video-params/w=1280"),
            good.replace("video-params/h=1080", "video-params/h=720"),
            good.replace("container-fps=60.0", "container-fps=30.0"),
            good.replace("container-fps=60.0", "container-fps=nan"),
            good.replace("container-fps=60.0", "container-fps=None"),
            "",
        ]:
            with self.subTest(metadata=metadata):
                result = shell(f"mpv_metadata_valid {shlex.quote(metadata)}")
                self.assertEqual(result.returncode, 1, result.stdout + result.stderr)

    def test_run_mpv_does_not_summarize_when_final_mode_or_size_changed(self):
        good = (
            "hwdec-current=nvdec video-format=h264 video-params/w=1920 "
            "video-params/h=1080 container-fps=60.0 estimated-vf-fps=60.0 "
            "frame-drop-count=0 decoder-frame-drop-count=0 current-vo=gpu-next"
        )
        for metadata, expected in [
            (good, 0),
            (good.replace("hwdec-current=nvdec", "hwdec-current=no"), 1),
            (good.replace("video-params/w=1920", "video-params/w=1280"), 1),
            (good.replace("video-params/h=1080", "video-params/h=720"), 1),
        ]:
            with self.subTest(metadata=metadata), tempfile.TemporaryDirectory(
                prefix="bilinux-live-test-"
            ) as tmp:
                fake = Path(tmp) / "synthetic-player"
                # This process only waits; it never invokes mpv, GTK or the network.
                fake.write_text("#!/bin/sh\nexec /bin/sleep 30\n")
                fake.chmod(0o755)
                result = shell(
                    f"root={shlex.quote(tmp)}; bin={shlex.quote(str(fake))}\n"
                    f"final_metadata={shlex.quote(metadata)}\n"
                    'meta() { mkdir -p "$1"; : >"$1/meta.txt"; }\n'
                    "fullscreen() { return 0; }\n"
                    "sleep() { :; }\n"
                    "measure() { return 0; }\n"
                    'summarize() { echo "synthetic-valid-round"; }\n'
                    'stop() { kill -TERM "$1" 2>/dev/null || true; '
                    'wait "$1" 2>/dev/null || true; active_player=""; }\n'
                    'mpv_get() {\n'
                    '  if [[ "$2" == core-idle && $# == 2 ]]; then echo "core-idle=False";\n'
                    '  elif [[ "$2" == core-idle ]]; then '
                    'echo "core-idle=False hwdec-current=nvdec video-params/w=1920 video-params/h=1080";\n'
                    '  else echo "$final_metadata"; fi\n'
                    '}\n'
                    "trap cleanup EXIT\n"
                    'run_mpv "$root/M"; result=$?; exit "$result"\n'
                )
                self.assertEqual(result.returncode, expected, result.stdout + result.stderr)
                self.assertEqual("synthetic-valid-round" in result.stdout, expected == 0)
                saved = (Path(tmp) / "M" / "meta.txt").read_text()
                self.assertEqual("mpv " in saved, expected == 0)


if __name__ == "__main__":
    unittest.main()
