"""Builds, tests and lints the Rust firmware in firmware-rs, below normal priority.

    python scripts/fw_rs.py test [-- filter]     host crates, cargo test
    python scripts/fw_rs.py lint                 clippy -D warnings, host crates and board
    python scripts/fw_rs.py build [--bin NAME]   board firmware (esp toolchain), app image next to the ELF
    python scripts/fw_rs.py flash                build, then write the app over USB (saved settings stay)
    python scripts/fw_rs.py flash --gifs         the same, and the GIF pack (firmware-rs/gifs/gifs.bin)
    python scripts/fw_rs.py flash --full         a new board: bootloader, partition table, app and GIF pack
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
SAVE_IMAGE = [ESPFLASH, "save-image", "--chip", "esp32s3", "--flash-size", "16mb"]
FLASH_MAP = ROOT / "partitions.csv"
GIF_PACK = ROOT / "gifs/gifs.bin"
APP_PORT = "COM12"
SERVICE = "ESP32PcStats"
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


def boot_parts(elf: Path, env: dict) -> list:
    """espflash's bootloader and the partition table, cut from a merged image so the saved settings between them and the app stay."""
    merged = elf.with_suffix(".merged.bin")
    code = run([*SAVE_IMAGE, "--flash-mode", "dio", "--flash-freq", "80mhz", "--merge", "--skip-padding",
                "--partition-table", FLASH_MAP, elf, merged], BOARD, env)
    if code:
        sys.exit(code)
    data = merged.read_bytes()
    merged.unlink()
    parts = []
    for name, start, end in (("bootloader", 0, 0x8000), ("partitions", 0x8000, 0x9000)):
        part = elf.with_name(name + ".bin")
        part.write_bytes(data[start:end].rstrip(b"\xff"))
        parts += [hex(start), part]
    return parts


def service(action: str) -> None:
    """sc start/stop, elevated. Nothing to do when the service is missing or already in that state."""
    query = subprocess.run(["sc", "query", SERVICE], capture_output=True, text=True, check=False)
    state = next((line.split()[-1] for line in query.stdout.splitlines() if "STATE" in line), None)
    if state is None or state in (("STOPPED",) if action == "stop" else ("RUNNING", "START_PENDING")):
        return
    subprocess.run(["powershell", "-NoProfile", "-Command",
                    f"Start-Process sc.exe -Verb RunAs -Wait -WindowStyle Hidden -ArgumentList '{action}','{SERVICE}'"],
                   check=False)


def esptool(port: str, *cmd) -> int:
    done = subprocess.Popen([sys.executable, "-m", "esptool", "--chip", "esp32s3", "-p", port, "-b", "460800",
                             "--before", "default_reset", "--after", "hard_reset", *cmd],
                            stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
    for line in done.stdout:
        if not line.startswith("Writing at 0x"):
            print(line, end="")
    return done.wait()


def find_rom() -> str | None:
    """The ROM's USB-Serial-JTAG port (interface 0), else any Espressif port that is not the app's."""
    import serial.tools.list_ports

    ports = [p for p in serial.tools.list_ports.comports() if p.vid == 0x303A and p.device != APP_PORT]
    exact = [p for p in ports if p.pid == 0x1001 and "MI_00" in f"{p.hwid}{p.location}".upper()]
    return next((p.device for p in exact + ports), None)


def rom_port() -> str | None:
    import serial

    try:
        with serial.Serial(APP_PORT, 1200) as port:
            port.dtr = False
            time.sleep(0.2)
    except serial.SerialException:
        pass
    for _ in range(200):
        if found := find_rom():
            time.sleep(1)
            return found
        time.sleep(0.1)
    return None


def write(parts: list) -> int:
    service("stop")
    try:
        for _ in range(3):
            port = rom_port()
            if port is None:
                print("no download-mode port appeared")
            elif esptool(port, "write_flash", *parts) == 0:
                return 0
        return 1
    finally:
        service("start")


def main() -> int:
    if sys.argv[1:2] == ["--write"]:
        return write(sys.argv[2:])
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("do", choices=("test", "lint", "build", "flash"))
    ap.add_argument("--slot", default="esp32")
    ap.add_argument("--bin", default="board")
    ap.add_argument("--gifs", action="store_true")
    ap.add_argument("--full", action="store_true")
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
    code = run([*SAVE_IMAGE, elf, image], BOARD, env)
    print(f"image: {image}")
    if code or args.do == "build":
        return code
    parts = [*(boot_parts(elf, env) if args.full else []), "0x10000", image]
    if args.full or args.gifs:
        parts += ["0x7F0000", GIF_PACK]
    return subprocess.run([IDF_PYTHON, "-u", __file__, "--write", *parts], cwd=ROOT).returncode


if __name__ == "__main__":
    sys.exit(main())
