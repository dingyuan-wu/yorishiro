"""Check embedded prompt sources and their Rust call sites without running the app."""
from pathlib import Path
import re

root = Path(__file__).resolve().parents[1]
prompts = root / "prompts"
sources = "\n".join(p.read_text() for p in (root / "crates/core/src").rglob("*.rs"))
calls = re.findall(r'prompt!\(\s*"([^"]+)"(?:,\s*"([^"]+)")?\s*\)', sources)
assert calls, "No embedded prompts found"
for path in prompts.glob("*.md"):
    if path.name == "README.md":
        continue
    text = path.read_text()
    assert text.strip(), f"{path} is empty"
    assert not re.search(r"\{(?:\{|%|[\w.]+\})", text), f"{path} contains a placeholder"
    headings = [h for name, h in calls if name == path.stem]
    assert headings, f"{path} is unused"
    if not any(headings):
        continue
    sections = {}
    for part in text.split("\n## ")[1:]:
        title, _, body = part.partition("\n")
        title = title.strip()
        assert title not in sections and body.strip(), f"{path} duplicate or empty section {title}"
        sections[title] = body
    assert set(headings) == sections.keys(), f"{path} mismatched sections {set(headings) ^ sections.keys()}"
print("Prompt references and Markdown sections verified.")
