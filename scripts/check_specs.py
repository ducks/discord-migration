"""Validate the executable structure of the ARF roadmap, without dependencies."""
from pathlib import Path
import re
import tomllib

root = Path(__file__).resolve().parent.parent
specs = {}
for path in sorted((root / "specs").glob("*.arf")):
    text = path.read_text()
    assert "\u2014" not in text, f"{path}: use plain punctuation"
    document = tomllib.loads(text)
    assert set(document) == {"what", "why", "how", "backup", "context"}, path
    for field in ("what", "why", "how", "backup"):
        assert isinstance(document[field], str) and document[field].strip(), (path, field)
    context = document["context"]
    identifier = context["id"]
    assert path.name.startswith(identifier + "-"), path
    assert identifier not in specs, identifier
    assert context["status"] in {"planned", "in_progress", "implemented", "deferred"}, path
    for field in ("depends_on", "deliverables", "acceptance"):
        values = context[field]
        assert isinstance(values, list), (path, field)
        assert all(isinstance(value, str) and value.strip() for value in values), (path, field)
        assert len(values) == len(set(values)), (path, field)
    assert context["deliverables"] and context["acceptance"], path
    specs[identifier] = context

assert specs, "No specifications found"
visited = set()
active = set()

def visit(identifier):
    assert identifier in specs, f"Missing dependency {identifier}"
    assert identifier not in active, f"Dependency cycle at {identifier}"
    if identifier in visited:
        return
    active.add(identifier)
    for dependency in specs[identifier]["depends_on"]:
        visit(dependency)
    active.remove(identifier)
    visited.add(identifier)

for identifier in specs:
    visit(identifier)
roadmap = (root / "docs" / "development.md").read_text()
links = re.findall(r"\]\(\.\./(specs/[^)]+\.arf)\)", roadmap)
assert set(links) == {str(path.relative_to(root)) for path in (root / "specs").glob("*.arf")}, "Roadmap must link every spec"
for path in [root / "README.md", root / "docs" / "development.md", *sorted((root / "specs").glob("*.arf"))]:
    text = path.read_text()
    assert "\u2014" not in text, path
    assert text.endswith("\n"), path
    assert all(line.rstrip() == line for line in text.splitlines()), path
print(f"Validated {len(specs)} ARF specs, dependencies, roadmap links and whitespace.")
