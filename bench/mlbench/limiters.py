"""The limiters the bench compares, and how each one's controls map to the common settings.

MINILOUD is defined here. Every other limiter is a third-party plugin and comes from the optional,
git-ignored file `bench/limiters.local.toml` (format: `bench/limiters.local.toml.example`). Reports,
result files and the website show each of them under the neutral label set in that file
("Reference A" and so on), never under the plugin's own name. Without the file, only MINILOUD is
measured. Limiters whose plugin file is missing are skipped.

Every limiter runs with its maker's defaults except for three settings: drive (dB into the limiter),
ceiling (dB) and true-peak limiting where the limiter has it.

`drive`: (parameter, sign). sign -1 means the parameter is a threshold (drive = -threshold).
`ceiling`: parameters set to the ceiling. `true_peak`: parameter switched on, or None.
`fixed`: parameters pinned for a fair comparison. Values are plain values as the plugin shows them;
switches are 0 / 1.
"""

import tomllib
from dataclasses import dataclass, field
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
LOCAL = ROOT / "bench" / "limiters.local.toml"


def first(*paths: Path) -> Path:
    """The first path that exists (the last one when none does)."""
    return next((p for p in paths if p.exists()), paths[-1])


def inner(bundle: Path) -> Path:
    """The binary inside a VST3 bundle folder (or the file itself for single-file VST3s)."""
    if bundle.is_file():
        return bundle
    return bundle / "Contents" / "x86_64-win" / bundle.name


@dataclass
class Spec:
    name: str
    path: Path
    drive: tuple
    ceiling: tuple
    true_peak: str | None = None
    fixed: dict = field(default_factory=dict)
    #: Free to download and use (the public report lists only these).
    free: bool = True
    #: The limiter being developed (measured every run, never cached).
    ours: bool = False

    def available(self) -> bool:
        return self.path.exists()


MINILOUD = Spec("MINILOUD", ROOT / "target" / "bundled" / "MiniLoud.vst3" / "Contents" / "x86_64-win" / "MiniLoud.vst3",
                drive=("threshold_db", -1), ceiling=("output_db",), true_peak="true_peak", ours=True)


def local_specs(path: Path = LOCAL) -> list[Spec]:
    """Third-party limiters from the local file; none when it does not exist."""
    if not path.exists():
        return []
    with path.open("rb") as stream:
        entries = tomllib.load(stream).get("limiter", [])
    specs = []
    for e in entries:
        listed = [e["path"]] if isinstance(e["path"], str) else e["path"]
        # Relative paths start at the repository root; a bundle folder stands for the binary inside it.
        found = first(*(inner(ROOT / p) for p in listed))
        specs.append(Spec(e["name"], found, drive=tuple(e["drive"]), ceiling=tuple(e["ceiling"]),
                          true_peak=e.get("true_peak"), fixed=dict(e.get("fixed", {})), free=e.get("free", True)))
    return specs


def available(free_only=False):
    return [s for s in [MINILOUD, *local_specs()] if s.available() and (s.free or not free_only)]
