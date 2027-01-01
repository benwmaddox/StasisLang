"""Run the opt-in SDL3 surface experiment from an x64 MSVC developer shell."""

import argparse
import hashlib
import json
from pathlib import Path
import shutil
import subprocess
import tempfile


HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]


def export(stasis, out):
    # Compile the checkout's stdlib rather than the installed SDK snapshot.
    src = out / "src"
    src.mkdir()
    for module in ("surface2d.stasis", "surface_compose.stasis"):
        shutil.copyfile(ROOT / "src" / "stdlib" / module, src / module)
    shutil.copyfile(HERE / "grass.stasis", src / "main.stasis")
    project = {
        "manifest_version": 3,
        "name": "GrassPixels",
        "entry": "src/main.stasis",
        "tests": "tests",
        "output": "build",
    }
    (out / "stasis.json").write_text(json.dumps(project), encoding="utf-8")
    run = subprocess.run(
        [stasis, "run", "--workspace", out],
        cwd=out, stdout=subprocess.PIPE, check=True, timeout=90,
    )
    lines = run.stdout.splitlines()
    for name, after, size in (
        ("plain", "flower", 102 * 52),
        ("flower", "block", 102 * 52),
        ("block", "end", 388 * 196),
    ):
        start = lines.index(f"PIXELS_{name.upper()}".encode()) + 1
        end = lines.index(f"PIXELS_{after.upper()}".encode())
        if end - start != size:
            raise ValueError(f"Unexpected pixel count for {name}: {end - start}")
        data = b"".join(int(v).to_bytes(4, "big", signed=True) for v in lines[start:end])
        if len(set(data[3::4])) < 3:
            raise ValueError(f"{name} lacks antialiased edges")
        print(name, hashlib.sha256(data).hexdigest())
        (out / f"{name}.rgba").write_bytes(data)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--stasis", default=shutil.which("stasis"))
    parser.add_argument("--soak", action="store_true", help="hold the target for 60 seconds")
    args = parser.parse_args()
    if not args.stasis or not shutil.which("cl"):
        parser.error("Run in an x64 MSVC developer shell with Stasis on PATH")
    stasis = Path(args.stasis).resolve()
    sdk = stasis.parent / "runtime" / "prebuilt" / "windows-x64"
    if not (sdk / "lib" / "SDL3-static.lib").is_file():
        parser.error("Expected an installed Windows Stasis SDK with SDL3-static.lib")
    artifacts = ROOT / "artifacts"
    artifacts.mkdir(exist_ok=True)
    out = Path(tempfile.mkdtemp(prefix="surface-rtt-", dir=artifacts))
    print("Results:", out, flush=True)
    export(stasis, out)
    subprocess.run(
        [
            "cl", "/nologo", "/O2", "/std:c++17", "/EHsc", "/MT",
            f"/I{sdk / 'include'}", HERE / "probe.cpp", "/link",
            f"/LIBPATH:{sdk / 'lib'}", "SDL3-static.lib", "user32.lib", "gdi32.lib",
            "winmm.lib", "imm32.lib", "ole32.lib", "oleaut32.lib", "version.lib",
            "uuid.lib", "advapi32.lib", "setupapi.lib", "shell32.lib", "cfgmgr32.lib",
            "d3d11.lib",
        ],
        check=True, cwd=out, timeout=120,
    )
    cmd = [out / "probe.exe"]
    if args.soak:
        cmd.append("--soak")
    result = subprocess.run(cmd, cwd=out, stdout=subprocess.PIPE, check=True, timeout=180)
    (out / "timings.csv").write_bytes(result.stdout)
    print(result.stdout.decode("ascii").strip().replace("\r\n", "\n"))


if __name__ == "__main__":
    main()
