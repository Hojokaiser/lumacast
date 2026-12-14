#!/usr/bin/env python3
"""Generate cargo-sources.json (flatpak-builder sources) from Cargo.lock.

flatpak-builder builds without network access, so every crate is listed as a
download with its checksum and unpacked into a vendor directory that Cargo
uses instead of crates.io. Output is compatible with flatpak-cargo-generator.

Usage:  python3 gen-cargo-sources.py ../../Cargo.lock cargo-sources.json
Rerun whenever Cargo.lock changes.
"""
import json
import sys
import tomllib

CRATES_IO = "registry+https://github.com/rust-lang/crates.io-index"
VENDOR = "cargo/vendor"


def main(lock_path: str, out_path: str) -> None:
    with open(lock_path, "rb") as f:
        lock = tomllib.load(f)

    sources = []
    skipped = []
    for pkg in lock.get("package", []):
        source = pkg.get("source")
        if source is None:
            continue  # workspace member
        if source != CRATES_IO:
            skipped.append(f"{pkg['name']} ({source})")
            continue
        name, version, checksum = pkg["name"], pkg["version"], pkg["checksum"]
        dest = f"{VENDOR}/{name}-{version}"
        sources.append({
            "type": "archive",
            "archive-type": "tar-gzip",
            "url": f"https://static.crates.io/crates/{name}/{name}-{version}.crate",
            "sha256": checksum,
            "dest": dest,
        })
        sources.append({
            "type": "inline",
            "contents": json.dumps({"package": checksum, "files": {}}),
            "dest": dest,
            "dest-filename": ".cargo-checksum.json",
        })

    if skipped:
        sys.exit("unsupported (non crates.io) sources: " + ", ".join(skipped))

    sources.append({
        "type": "inline",
        "contents": (
            "[source.vendored-sources]\n"
            f'directory = "{VENDOR}"\n\n'
            "[source.crates-io]\n"
            'replace-with = "vendored-sources"\n'
        ),
        "dest": "cargo",
        "dest-filename": "config.toml",
    })

    with open(out_path, "w", encoding="utf-8", newline="\n") as f:
        json.dump(sources, f, indent=4)
        f.write("\n")
    print(f"{out_path}: {(len(sources) - 1) // 2} crates")


if __name__ == "__main__":
    if len(sys.argv) != 3:
        sys.exit(__doc__)
    main(sys.argv[1], sys.argv[2])
