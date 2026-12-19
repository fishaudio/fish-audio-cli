"""Exercise the installed command in a PTY with a silent, observable file player."""

import json
import os
from pathlib import Path
import re
import select
import subprocess
import sys
import tempfile
import time
import unittest

if os.name == "posix":
    import fcntl
    import struct
    import termios

BINARY = Path(os.environ.get("FISH_QA_BIN", "target/debug/fishaudio")).resolve()
TONE = (Path(__file__).parent / "fixtures/tone.mp3").read_bytes()


@unittest.skipUnless(os.name == "posix" and BINARY.is_file(), "requires a built CLI and POSIX PTY")
class CompareTest(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.log = self.root / "plays"
        for name in ("a.mp3", "试听 B.mp3"):
            (self.root / name).write_bytes(TONE)
        self.player = self.root / ("afplay" if sys.platform == "darwin" else "ffplay")
        self.player.write_text(
            '#!/bin/sh\nfor file do :; done\n'
            'echo "$$ ${file##*/}" >> plays\n'
            'if [ "$FAIL" = 1 ]; then echo "Failed to open device" >&2; exit 0; fi\n'
            'exec /bin/sleep 10\n'
        )
        self.player.chmod(0o755)
        self.env = dict(
            HOME=tmp.name, PATH=tmp.name, LANG="en_US.UTF-8", TERM="xterm-256color",
            FISHAUDIO_CONFIG_DIR=str(self.root / "config"), FISHAUDIO_UPDATE_CHECK="1",
        )
        self.args = [BINARY, "play", "a.mp3", "--compare", "试听 B.mp3"]

    def launch(self, rows=24, cols=92, **extra):
        self.master, self.slave = os.openpty()
        self.addCleanup(os.close, self.master)
        self.addCleanup(os.close, self.slave)
        fcntl.ioctl(self.slave, termios.TIOCSWINSZ, struct.pack("HHHH", rows, cols, 0, 0))
        self.initial = termios.tcgetattr(self.slave)
        self.out = bytearray()
        self.child = subprocess.Popen(
            self.args, stdin=self.slave, stdout=self.slave, stderr=self.slave,
            env={**self.env, **extra}, cwd=self.root,
        )
        self.addCleanup(self.child.wait, timeout=3)
        self.addCleanup(self.child.kill)

    def drain(self, timeout):
        if select.select([self.master], [], [], timeout)[0]:
            self.out.extend(os.read(self.master, 65536))
            return True
        return False

    def until(self, condition):
        deadline = time.monotonic() + 5
        while not condition():
            self.assertLess(time.monotonic(), deadline, self.out[-600:])
            self.drain(0.02)

    def plays(self):
        return self.log.read_text().splitlines() if self.log.exists() else []

    def text(self):
        return re.sub(rb"\x1b\[[0-9;?]*[a-zA-Z]", b"", self.out).decode(errors="replace")

    def check_exit(self, status):
        self.until(lambda: self.child.poll() is not None)
        while self.drain(0):
            pass
        self.assertEqual(self.child.returncode, status, self.out[-500:])
        # macOS can set PENDIN when canonical mode returns. Exercise the next
        # line of input before comparing all settings, including echo and flags.
        os.write(self.master, b"restored")
        self.assertFalse(select.select([self.slave], [], [], 0)[0])
        os.write(self.master, b"\n")
        self.assertTrue(select.select([self.slave], [], [], 1)[0])
        self.assertEqual(os.read(self.slave, 64), b"restored\n")
        echo_start = len(self.out)
        self.until(lambda: b"restored" in self.out[echo_start:])
        self.assertEqual(termios.tcgetattr(self.slave), self.initial)
        self.assertFalse((self.root / "config").exists())
        for line in self.plays():
            with self.assertRaises(ProcessLookupError):
                os.kill(int(line.split()[0]), 0)

    def test_switch_stop_replay_then_choose(self):
        self.launch()
        self.until(lambda: len(self.plays()) == 1 and b"Compare" in self.out)
        for i, key in enumerate((b"b", b"A", b"B"), 2):
            previous = int(self.plays()[-1].split()[0])
            os.write(self.master, key)
            self.until(lambda: len(self.plays()) == i)
            with self.assertRaises(ProcessLookupError):
                os.kill(previous, 0)
        os.write(self.master, b" ")
        self.until(lambda: "Space replay" in self.text())
        self.assertIn("■ B", self.text())
        self.assertIn(b"\x1b[1mEnter\x1b[0m pick", self.out)
        self.assertNotIn(b"\x1b[1;38;5;51m", self.out)
        os.write(self.master, b" ")
        self.until(lambda: len(self.plays()) == 5)
        os.write(self.master, b"\r")
        self.check_exit(0)
        self.assertIn("Selected B  ·  试听 B.mp3".encode(), self.out)
        self.assertEqual([s.split(" ", 1)[1] for s in self.plays()],
                         ["a.mp3", "试听 B.mp3", "a.mp3", "试听 B.mp3", "试听 B.mp3"])
        self.assertIn(b"\x1b[38;5;", self.out)
        self.assertIn(b"\x1b[?25h", self.out)
        self.assertEqual((self.root / "a.mp3").read_bytes(), TONE)
        self.assertEqual((self.root / "试听 B.mp3").read_bytes(), TONE)

    def test_esc_restores_terminal_without_colors(self):
        self.launch(NO_COLOR="1")
        self.until(lambda: b"Esc exit" in self.out)
        os.write(self.master, b"\x1b")
        self.check_exit(0)
        self.assertNotIn(b"Selected", self.out)
        self.assertNotIn(b"38;5;", self.out)

    def test_ctrl_c_restores_terminal(self):
        self.launch()
        self.until(lambda: b"Compare" in self.out)
        os.write(self.master, b"\x03")
        self.check_exit(130)

    def test_narrow_terminal_and_external_stop(self):
        self.launch(rows=6, cols=39, NO_COLOR="1")
        self.until(lambda: b"Enter pick" in self.out and self.plays())
        self.assertIn(b"Space stop", self.out)
        self.assertNotIn(b"38;5;", self.out)
        self.child.terminate()
        self.check_exit(130)

    def test_narrow_comparison_keeps_the_difference_and_returns_the_original_path(self):
        names = [f"launch-narration-s3-pro-{speed}.mp3" for speed in ("slow", "fast")]
        for name in names:
            (self.root / name).write_bytes(TONE)
        self.args = [BINARY, "play", names[0], "--compare", names[1]]
        self.launch(rows=8, cols=32)
        self.until(lambda: "Enter pick" in self.text())
        for part in ("▶ A", "slow.mp3", "fast.mp3", "A/B", "Space", "Esc"):
            self.assertIn(part, self.text())
        self.out.clear()
        os.write(self.master, b"b")
        self.until(lambda: "▶ B" in self.text() and "Enter pick" in self.text())
        self.assertIn("slow.mp3", self.text())
        self.assertIn("fast.mp3", self.text())
        os.write(self.master, b"\r")
        self.check_exit(0)
        self.assertIn("Selected B  ·  " + names[1], self.text())

    def test_failure_restores_terminal(self):
        self.launch(FAIL="1")
        self.check_exit(1)
        self.assertIn(b"Failed to open device", self.out)

    def test_invalid_b_never_plays_a(self):
        (self.root / "试听 B.mp3").write_bytes(b"invalid")
        self.launch()
        self.check_exit(2)
        self.assertFalse(self.plays())

    def test_doctor_missing_player(self):
        self.player.unlink()
        proc = subprocess.run([BINARY, "doctor", "audio", "--json"], env=self.env,
                              cwd=self.root, capture_output=True, timeout=5)
        self.assertEqual(proc.returncode, 2)
        self.assertEqual(json.loads(proc.stderr)["error"]["code"], "player_unavailable")
        self.assertFalse(self.plays())

    @unittest.skipUnless(sys.platform.startswith("linux"), "Linux player diagnostics")
    def test_doctor_only_probes_playback_on_request(self):
        args = [BINARY, "doctor", "audio", "--json"]
        silent = subprocess.run(args, env=self.env, cwd=self.root, capture_output=True,
                                check=True, timeout=5)
        self.assertFalse(json.loads(silent.stdout)["played"])
        self.assertFalse(self.plays())
        failed = subprocess.run([*args, "--play"], env={**self.env, "FAIL": "1"},
                                cwd=self.root, capture_output=True, timeout=5)
        self.assertEqual(failed.returncode, 2)
        self.assertEqual(json.loads(failed.stderr)["error"]["code"], "device_unavailable")
        self.assertEqual(len(self.plays()), 1)
        self.assertFalse((self.root / "config").exists())

    def test_scripts_never_wait_for_input(self):
        for args in [self.args, [*self.args, "--json"]]:
            proc = subprocess.run(args, cwd=self.root, env=self.env, capture_output=True, timeout=5)
            self.assertEqual(proc.returncode, 2)
            self.assertFalse(proc.stdout)
            if "--json" in args:
                self.assertEqual(json.loads(proc.stderr)["error"]["code"], "interactive_required")
        self.launch(CI="true")
        self.check_exit(2)
        self.assertFalse(self.plays())
