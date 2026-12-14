from pathlib import Path
import plistlib
import sys
import tempfile
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts"))
from install import install

with tempfile.TemporaryDirectory() as tmp:
    folder = Path(tmp)
    source = folder / "build.app"
    current = folder / "Yorishiro.app"
    exe = Path("Contents/MacOS/fixture")
    for app, version in [(source, "new"), (current, "old")]:
        (app / exe).parent.mkdir(parents=True)
        (app / exe).write_text(version)
        (app / exe).chmod(0o755)
        (app / "Contents/Info.plist").write_bytes(plistlib.dumps(dict(CFBundleExecutable="fixture", CFBundleIdentifier="dev.yorishiro.app")))
    rename = Path.rename

    def fail_stage(self, target):
        if self.name == "Yorishiro.app" and self != current:
            raise OSError("simulated failure")
        return rename(self, target)

    with patch.object(Path, "rename", fail_stage):
        try:
            install(source, folder)
        except OSError as error:
            assert str(error) == "simulated failure"
        else:
            raise AssertionError("replacement should fail")
    assert (current / exe).read_text() == "old"
    install(source, folder)
    assert (current / exe).read_text() == "new"
    assert (next(folder.glob("Yorishiro.previous-*.app")) / exe).read_text() == "old"
