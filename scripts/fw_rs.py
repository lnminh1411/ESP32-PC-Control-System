"""Builds, tests and lints the Rust firmware in firmware-rs, below normal priority.

    python scripts/fw_rs.py test [-- filter]     host crates, cargo test
    python scripts/fw_rs.py lint                 clippy -D warnings, host crates and board
    python scripts/fw_rs.py build [--bin NAME]   board firmware (esp toolchain), app image next to the ELF
    python scripts/fw_rs.py flash                build, then write the app over USB (saved settings stay)
    python scripts/fw_rs.py flash --gifs         the same, and the GIF pack (firmware/main/gifs.bin)
    --slot NAME                                  own build folder while another build runs (default esp32)
"""

import argparse
import os
import subprocess
import sys
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent / "firmware-rs"
BOARD = ROOT / "board"
SHARED = Path(r"K:\cache\br-target")
ESPFLASH = Path(r"K:\cache\esp-tools\espflash.exe")
IDF_PYTHON = r"C:\Espressif\python_env\idf5.5_py3.12_env\Scripts\python.exe"
TRIPLE = "xtensa-esp32s3-none-elf"
QUIET = 0x08000000 | 0x00004000


def environment(slot: str, board: bool) -> dict:
    env = dict(os.environ)
    base = SHARED if SHARED.parent.is_dir() else ROOT / "target"
    target = base / (slot + ("-board" if board else ""))
    target.mkdir(parents=True, exist_ok=True)
    (target / ".last-used").touch()
    env.setdefault("CARGO_TARGET_DIR", str(target))
    env.setdefault("CARGO_BUILD_JOBS", str(max(4, (os.cpu_count() or 6) * 6 // 10)))
    if board:
        tools = Path.home() / ".rustup" / "toolchains" / "esp"
        env["PATH"] = os.pathsep.join([str(tools / "xtensa-esp-elf/bin"), str(tools / "xtensa-esp32-elf-clang/esp-clang/bin"), env["PATH"]])
    else:
        env.setdefault("CARGO_INCREMENTAL", "1")
        env.setdefault("CARGO_PROFILE_DEV_DEBUG", "0")
        env.setdefault("CARGO_PROFILE_TEST_DEBUG", "0")
    return env


def run(cmd: list, cwd: Path, env: dict) -> int:
    return subprocess.run([str(c) for c in cmd], cwd=cwd, env=env, stdout=sys.stdout, stderr=sys.stderr,
                          creationflags=QUIET if os.name == "nt" else 0).returncode


def flash(image: Path, gifs: bool) -> int:
    pack = ["0x7F0000", ROOT.parent / "firmware/main/gifs.bin"] if gifs else []
    done = subprocess.run([IDF_PYTHON, "-u", __file__, "--write", "0x10000", image, *pack], cwd=ROOT)
    return done.returncode


def rom_port(usb) -> str | None:
    import serial

    try:
        with serial.Serial("COM12", 1200) as port:
            port.dtr = False
            time.sleep(0.2)
    except serial.SerialException:
        pass
    for _ in range(200):
        if found := usb.rom_port({"COM12"}):
            time.sleep(1)
            return found
        time.sleep(0.1)
    return None


def write(parts: list) -> int:
    import idf_flash as usb

    usb.service("stop")
    try:
        for _ in range(3):
            port = rom_port(usb)
            if port is None:
                print("no download-mode port appeared")
            elif usb.esptool(port, "default_reset", "hard_reset", "write_flash", *parts)[0] == 0:
                return 0
        return 1
    finally:
        usb.service("start")


def main() -> int:
    if sys.argv[1:2] == ["--write"]:
        return write(sys.argv[2:])
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("do", choices=("test", "lint", "build", "flash"))
    ap.add_argument("--slot", default="esp32")
    ap.add_argument("--bin", default="board")
    ap.add_argument("--gifs", action="store_true")
    given = sys.argv[1:]
    cut = given.index("--") if "--" in given else len(given)
    args, rest = ap.parse_args(given[:cut]), given[cut + 1:]
    if args.do == "test":
        return run(["cargo", "test", "--workspace", "--no-fail-fast", *rest], ROOT, environment(args.slot, False))
    if args.do == "lint":
        strict = ["--", "-D", "warnings"]
        a = run(["cargo", "clippy", "--workspace", "--all-targets", *strict], ROOT, environment(args.slot, False))
        b = run(["cargo", "clippy", "--release", *strict], BOARD, environment(args.slot, True))
        return a or b
    env = environment(args.slot, True)
    code = run(["cargo", "build", "--release", "--bin", args.bin], BOARD, env)
    if code:
        return code
    elf = Path(env["CARGO_TARGET_DIR"]) / TRIPLE / "release" / args.bin
    image = elf.with_suffix(".bin")
    code = run([ESPFLASH, "save-image", "--chip", "esp32s3", "--flash-size", "16mb", elf, image], BOARD, env)
    print(f"image: {image}")
    return code or (flash(image, args.gifs) if args.do == "flash" else 0)


if __name__ == "__main__":
    sys.exit(main())
