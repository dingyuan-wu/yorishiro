"""Read-only checks for a signed, stapled macOS release bundle."""
from pathlib import Path
import subprocess
import sys

from install import validate

app = Path(sys.argv[1]).resolve(strict=True)
validate(app)
checks = [
    ("代码签名完整性", ["codesign", "--verify", "--deep", "--strict", str(app)]),
    ("Developer ID Application 签名", ["codesign", "--verify", "-R=anchor apple generic and certificate leaf[field.1.2.840.113635.100.6.1.13] exists", str(app)]),
    ("公证票据", ["xcrun", "stapler", "validate", str(app)]),
    ("Gatekeeper", ["spctl", "--assess", "--type", "execute", str(app)]),
]
failed = False
for name, cmd in checks:
    result = subprocess.run(cmd, capture_output=True, text=True)
    print(name, "通过" if not result.returncode else "未通过")
    if result.returncode:
        failed = True
        print(result.stderr.strip() or result.stdout.strip())
        if name == "Developer ID Application 签名":
            print("缺少有效的 Developer ID 签名，跳过公证票据和 Gatekeeper 检查")
            break
sys.exit(int(failed))
