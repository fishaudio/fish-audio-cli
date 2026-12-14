"""Generate the Fish Audio tap formula from a stable release checksum file."""

import re
import sys
from pathlib import Path


def formula(tag: str, checksums: str) -> str:
    if not re.fullmatch(r"v[0-9]+\.[0-9]+\.[0-9]+", tag):
        raise ValueError("Expected a stable version tag")
    sums = {}
    for line in checksums.splitlines():
        digest, name = line.split()
        if not re.fullmatch("[a-f0-9]{64}", digest) or name in sums:
            raise ValueError(f"Invalid checksum entry for {name}")
        sums[name] = digest

    lines = [
        "class Fishaudio < Formula",
        '  desc "Command-line client for Fish Audio"',
        '  homepage "https://fish.audio/"',
        f'  version "{tag[1:]}"',
        '  license "Apache-2.0"',
        "",
    ]
    for os_name, platform in [("macos", "apple-darwin"), ("linux", "unknown-linux-gnu")]:
        lines.append(f"  on_{os_name} do")
        for cpu, arch in [("arm", "aarch64"), ("intel", "x86_64")]:
            name = f"fishaudio-{tag}-{arch}-{platform}.tar.gz"
            url = f"https://github.com/fishaudio/fish-audio-cli/releases/download/{tag}/{name}"
            lines.extend([
                f"    on_{cpu} do",
                f'      url "{url}"',
                f'      sha256 "{sums[name]}"',
                "    end",
            ])
        lines.extend(["  end", ""])
    return "\n".join(lines) + """
  def install
    doc.install "LICENSE", "THIRD_PARTY_NOTICES.txt"
    bin.install "fishaudio"
    bin.install_symlink "fishaudio" => "fa"
    (share/"fishaudio").mkpath
    (share/"fishaudio/homebrew").write "managed by Homebrew\\n"
  end

  test do
    assert_equal "fishaudio #{version}", shell_output("#{bin}/fa --version").strip
    assert_match "tts", shell_output("#{bin}/fishaudio api list --json")
  end
end
"""


if __name__ == "__main__":
    print(formula(sys.argv[1], Path(sys.argv[2]).read_text()), end="")
