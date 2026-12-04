"""Service package inventory and artifact integrity checks."""

from pathlib import Path, PurePosixPath
import tarfile
import zipfile

from harness import sha256, sha256_stream

NODE_NAMES = {
    "node", "node.exe", "nodejs", "npm", "npm.cmd", "npx", "npx.cmd", "corepack",
    "node_modules", "package-lock.json", "npm-shrinkwrap.json", "libnode.so",
    "libnode.dylib", "node.dll",
}
SCRIPT_EXTENSIONS = {".js", ".mjs", ".cjs", ".ts", ".cts", ".mts", ".jsx", ".tsx"}
BROWSER_ROOTS = (
    ("public",),
    ("app-server", "public"),
    ("resources", "app-server", "public"),
    ("resources", "public"),
    ("contents", "resources", "app-server", "public"),
    ("contents", "resources", "public"),
)


def browser_resource(parts):
    if any(parts[:len(prefix)] == prefix for prefix in BROWSER_ROOTS):
        return True
    # Native service staging also copies plugins/<id>/ui and /public.
    for prefix in BROWSER_ROOTS:
        if prefix[-1] == "public":
            rest = parts[len(prefix) - 1:]
            if parts[:len(prefix) - 1] == prefix[:-1] and len(rest) >= 4:
                if rest[0] == "plugins" and rest[2] in ("ui", "public"):
                    return True
    return False


def inventory(folder):
    files, violations = {}, []
    for path in sorted(folder.rglob("*")):
        parts = tuple(part.lower() for part in path.relative_to(folder).parts)
        relative = path.relative_to(folder).as_posix()
        # macOS standalone is allowed to have a wrapper .app. It does not
        # receive an Electron exemption: only item 26 uses the Electron app.
        if parts[0].endswith(".app") and len(parts) > 1:
            parts = parts[1:]
        name = parts[-1]
        mode = path.lstat().st_mode
        if path.is_symlink():
            if not path.resolve().is_relative_to(folder):
                violations.append(f"external symlink: {relative}")
            files[relative] = {"link": str(path.readlink()), "mode": mode}
        elif path.is_file():
            files[relative] = {"sha256": sha256(path), "size": path.stat().st_size, "mode": mode}
        elif not path.is_dir():
            violations.append(f"special file: {relative}")
        if (any(part in NODE_NAMES for part in parts) or name.endswith(".node")
                or name.startswith("libnode.so.")):
            violations.append(f"Node runtime, dependency or addon: {relative}")
        if (Path(name).suffix in SCRIPT_EXTENSIONS or name == "package.json") and not browser_resource(parts):
            violations.append(f"server-side or unclassified script: {relative}")
    return files, violations


def _archive_entries(archive):
    if zipfile.is_zipfile(archive):
        with zipfile.ZipFile(archive) as bundle:
            for entry in bundle.infolist():
                if entry.is_dir():
                    continue
                with bundle.open(entry) as stream:
                    if (entry.external_attr >> 16) & 0o170000 == 0o120000:
                        yield entry.filename, {"link": stream.read(4096).decode("utf-8")}
                    else:
                        yield entry.filename, {"sha256": sha256_stream(stream),
                                               "size": entry.file_size}
        return
    with tarfile.open(archive, "r:*") as bundle:
        for entry in bundle:
            if entry.isdir():
                continue
            if entry.issym():
                yield entry.name, {"link": entry.linkname}
            elif entry.isfile():
                with bundle.extractfile(entry) as stream:
                    yield entry.name, {"sha256": sha256_stream(stream),
                                       "size": entry.size}
            else:
                raise AssertionError(f"unsupported special archive entry: {entry.name}")


def verify_archive(archive, folder, inventory_rows):
    entries = {}
    for raw, content in _archive_entries(archive):
        path = PurePosixPath(raw)
        if path.is_absolute() or ".." in path.parts or "\\" in raw or not path.parts:
            raise AssertionError(f"unsafe archive path: {raw}")
        key = path.as_posix()
        if key in entries:
            raise AssertionError(f"duplicate archive path: {raw}")
        entries[key] = content
    expanded = {path: {key: value for key, value in row.items() if key != "mode"}
                for path, row in inventory_rows.items()}
    if entries == expanded:
        return
    if entries and all(key.startswith(f"{folder.name}/") for key in entries):
        entries = {path.split("/", 1)[1]: value for path, value in entries.items()}
    if entries != expanded:
        differences = [key for key in sorted(entries.keys() | expanded.keys())
                       if entries.get(key) != expanded.get(key)]
        raise AssertionError(f"archive differs from extracted release: {differences[:20]}")
