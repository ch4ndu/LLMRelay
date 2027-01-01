"""Swift compiler inputs relative to the repository root."""

import re
import stat
from pathlib import Path


MAC = Path("macos")
SCRIPTS = Path("scripts")
DRIVER = SCRIPTS / "check-macos-fixtures.swift"
METADATA = (MAC / "Info.plist", MAC / "Preview/Info.plist", MAC / "Preview/Preview.entitlements")
VARIANTS = {
    "production": (MAC / "Production", "LiveMain.swift", "AGENTPANE_SLACK_FIXTURE"),
    "preview": (MAC / "Preview", "PreviewMain.swift", "AGENTPANE_PREVIEW_FIXTURE"),
}


def _entries(directory):
    if directory.is_symlink() or not directory.is_dir():
        raise ValueError(f"Expected source directory: {directory}")
    return sorted(directory.iterdir())


def _swift_files(directory):
    sources = []
    for path in _entries(directory):
        if path.is_symlink():
            raise ValueError(f"Linked input: {path}")
        if path in (MAC / "Production", MAC / "Preview") and path.is_dir():
            continue
        if path in (MAC / "Icons", MAC / "Preview/Examples"):
            for item in _entries(path):
                if item.is_symlink() or not item.is_file() or item.name.lower().endswith(".swift"):
                    raise ValueError(f"Unexpected nested input: {item}")
            continue
        if path in METADATA and path.is_file():
            continue
        if not re.fullmatch(r"[A-Za-z][A-Za-z0-9_]*\.swift", path.name) or path.name.lower() == "main.swift":
            raise ValueError(f"Unclassified Swift input: {path}")
        sources.append(path)
    return sources


def _validate_entries(paths, entry, condition):
    names = set()
    for path in paths:
        info = path.lstat()
        if not stat.S_ISREG(info.st_mode) or info.st_nlink != 1:
            raise ValueError(f"Expected a regular Swift file with one link: {path}")
        if path.name.lower() in names:
            raise ValueError(f"Duplicate Swift filename: {path}")
        names.add(path.name.lower())

        text = path.read_text(encoding="utf-8")
        expected = ["@main"] if path in (entry, DRIVER) else []
        if re.findall(r"@(?:main|NSApplicationMain|UIApplicationMain)\b", text) != expected:
            raise ValueError(f"Unexpected Swift entry declarations: {path}")
        if path == entry:
            guard = rf"^#if !{condition}\n@main\n"
            if not re.search(guard, text, re.MULTILINE) or not text.rstrip().endswith("\n#endif"):
                raise ValueError(f"Missing fixture exclusion: {path}")
        if path == DRIVER and condition == "AGENTPANE_PREVIEW_FIXTURE":
            if not any(line.strip() == f"#if {condition}" for line in text.splitlines()):
                raise ValueError("The Preview fixture driver is unavailable")


def swift_inputs(variant, *, fixture=False):
    """Return separate compiler defines and sorted source paths for one target."""
    if variant not in VARIANTS or type(fixture) is not bool:
        raise ValueError("Expected production or preview and a Boolean fixture selection")
    directory, main, condition = VARIANTS[variant]
    entry = directory / main
    shared = _swift_files(MAC)
    selected = _swift_files(directory)
    if MAC / "AgentPaneMenu.swift" not in shared:
        raise ValueError("Missing macos/AgentPaneMenu.swift")
    if entry not in selected:
        raise ValueError(f"Missing {entry}")

    paths = shared + selected
    if fixture:
        support = [DRIVER]
        if variant == "production":
            for name in ("background", "installation", "slack"):
                support.append(SCRIPTS / f"check-macos-{name}.swift")
        if not set(support).issubset(_entries(SCRIPTS)):
            raise ValueError(f"Missing {variant} fixture input")
        paths.extend(support)

    _validate_entries(paths, entry, condition)
    defines = [f"-D{condition}"] if fixture else []
    return defines, sorted(str(path) for path in paths)
