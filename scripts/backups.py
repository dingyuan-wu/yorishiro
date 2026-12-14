"""Inspect, export or remove legacy configuration backups by exact name."""
import argparse
import os
from pathlib import Path
import shutil
import stat


def backups(home):
    return {p.name: p for p in [home / "config.toml.bak", *home.glob("config.annotated*.yaml")]
            if not p.is_symlink() and p.is_file()}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("name", nargs="?")
    action = parser.add_mutually_exclusive_group()
    action.add_argument("--export", type=Path)
    action.add_argument("--delete", action="store_true")
    args = parser.parse_args()
    home = Path(os.environ.get("YORISHIRO_HOME", "~/.yorishiro")).expanduser()
    found = backups(home)
    if not args.name:
        for name, path in found.items():
            print(name, path.stat().st_size, "bytes")
        return
    if args.name not in found:
        parser.error("未找到该备份")
    path = found[args.name]
    if args.export:
        with os.fdopen(os.open(path, os.O_RDONLY | os.O_NOFOLLOW), "rb") as src:
            if not stat.S_ISREG(os.fstat(src.fileno()).st_mode):
                parser.error("备份不是常规文件")
            with os.fdopen(os.open(args.export, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o600), "wb") as dst:
                shutil.copyfileobj(src, dst)
    elif args.delete:
        if input(f"确认删除 {path}？请再次输入完整文件名 ") == args.name:
            path.unlink()
    else:
        print(path, path.stat().st_size, "bytes")


if __name__ == "__main__":
    main()
