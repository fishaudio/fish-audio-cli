"""Check copyable README examples without executing commands from Markdown."""

import os
from pathlib import Path
import re
import subprocess
import unittest


README = Path(__file__).resolve().parents[1] / "README.md"
FENCE = re.compile(r"^ *```(sh|bash|powershell)\b[^\n]*\n(.*?)^ *```", re.M | re.S)
# The short onboarding guide leaves destructive commands to dedicated guides.
UNSAFE = re.compile(
    r"\b(?:fa|fishaudio)\s+(?:"
    r"(?:self-)?update\b[^\n]*(?:--force|--version)\b|"
    r"auth\s+(?:token\s+mint|revoke-exposed)\b|"
    r"(?:voice|model|agent)\s+delete\b|"
    r"dictionary\s+(?:version\s+)?archive\b|"
    r"[^\n]*--yes\b)"
)


class ReadmeTest(unittest.TestCase):
    def test_copyable_examples(self):
        text = README.read_text(encoding="utf-8")
        blocks = list(FENCE.finditer(text))
        self.assertTrue(blocks)
        for block in blocks:
            language, code = block.groups()
            with self.subTest(line=text.count("\n", 0, block.start()) + 1):
                self.assertNotRegex(code.replace("\\\n", " "), UNSAFE)
                if language != "powershell" and os.name != "nt":
                    result = subprocess.run(
                        ["bash", "--noprofile", "--norc", "-n"],
                        input=code, text=True, capture_output=True, env={"PATH": os.defpath},
                    )
                    self.assertEqual(result.returncode, 0, result.stderr)

    def test_unsafe_examples_are_detected(self):
        for command in (
            "fa update --version 1.0.0 --force",
            "fishaudio auth token mint --json",
            "fa auth revoke-exposed --stdin",
            "fa voice delete VOICE_ID --yes",
            "fa dictionary version archive DICTIONARY_ID VERSION_ID",
        ):
            self.assertRegex(command, UNSAFE)
