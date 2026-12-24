#!/usr/bin/env python3
"""Check packaging templates without installing or opening any input device."""
from pathlib import Path
import subprocess

root = Path(__file__).resolve().parent.parent
entry = (root / "packaging/padmap.desktop").read_text()
unit = (root / "packaging/padmap.service").read_text()
assert "Exec=@BINDIR@/padmap\n" in entry
assert "Type=Application\n" in entry
assert "NoDisplay=true\n" in entry
assert "X-KDE-Wayland-Interfaces=org_kde_plasma_window_management\n" in entry
assert "ExecStart=@BINDIR@/padmap start --foreground\n" in unit
assert "Restart=on-failure\n" in unit
rules = root / "examples/gpd-win-mini/71-padmap-gpd.rules"
lines = [line for line in rules.read_text().splitlines() if line and not line.startswith("#")]
assert len(lines) == 2
assert all('KERNEL=="event*"' in line and 'TAG+="uaccess"' in line for line in lines)
assert 'ATTRS{id/vendor}=="2f24"' in lines[0]
assert 'ATTRS{id/product}=="0135"' in lines[0]
assert 'ATTRS{phys}=="*/input1"' in lines[0]
assert 'ATTRS{id/vendor}=="045e"' in lines[1]
assert 'ATTRS{id/product}=="028e"' in lines[1]
assert 'DEVPATH!="/devices/virtual/*"' in lines[1]
subprocess.run(["udevadm", "verify", str(root / "packaging/70-padmap.rules"), str(rules)], check=True)
print('{"packaging":"ok"}')
