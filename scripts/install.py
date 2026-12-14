"""Validate and stage a macOS bundle on the destination volume before replacing it."""
from pathlib import Path
import os
import plistlib
import subprocess
import sys
import tempfile
import uuid


def validate(app):
    with (app / "Contents/Info.plist").open("rb") as f:
        info = plistlib.load(f)
    exe = info["CFBundleExecutable"]
    if info.get("CFBundleIdentifier") != "dev.yorishiro.app" or Path(exe).name != exe:
        raise ValueError("应用标识或可执行文件不匹配")
    binary = app / "Contents/MacOS" / exe
    if not binary.is_file() or not os.access(binary, os.X_OK):
        raise ValueError("应用缺少可执行文件")


def install(source, folder):
    validate(source)
    current = folder / "Yorishiro.app"
    backup = folder / f"Yorishiro.previous-{uuid.uuid4().hex[:10]}.app"
    if current.is_symlink():
        raise ValueError("目标为符号链接，已停止安装")
    with tempfile.TemporaryDirectory(dir=folder) as tmp:
        staged = Path(tmp) / current.name
        subprocess.run(["/usr/bin/ditto", source, staged], check=True)
        validate(staged)
        if current.exists():
            validate(current)
            current.rename(backup)
        try:
            staged.rename(current)
        except BaseException:
            if backup.exists():
                backup.rename(current)
            raise
    if backup.exists():
        print("旧版本保留在", backup)


if __name__ == "__main__":
    install(Path(sys.argv[1]), Path(sys.argv[2]))
