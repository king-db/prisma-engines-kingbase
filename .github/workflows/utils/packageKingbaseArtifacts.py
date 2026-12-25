#!/usr/bin/env python3
"""Verify and package native Prisma 5 engines for the download mirror."""

import argparse
import gzip
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile


def run(*args):
    return subprocess.check_output(args, text=True).strip()


def digest(path):
    result = hashlib.sha256()
    with path.open("rb") as source:
        for chunk in iter(lambda: source.read(1024 * 1024), b""):
            result.update(chunk)
    return result.hexdigest()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--platform", choices=["debian-openssl-3.0.x", "windows"], required=True)
    parser.add_argument("--build-dir", type=Path, required=True)
    parser.add_argument("--output-dir", type=Path, required=True)
    args = parser.parse_args()
    revision = run("git", "rev-parse", "HEAD")
    requested = os.environ.get("ENGINE_REVISION", revision)
    if run("git", "rev-parse", requested) != revision:
        raise RuntimeError("Checked-out commit differs from the requested engine revision")

    windows = args.platform == "windows"
    suffix = ".exe" if windows else ""
    library = "query_engine.dll" if windows else "libquery_engine.so"
    library_name = "query_engine.dll.node" if windows else "libquery_engine.so.node"
    files = [("schema-engine" + suffix, "schema-engine" + suffix),
             ("query-engine" + suffix, "query-engine" + suffix),
             (library, library_name)]

    for name, prefix in [("schema-engine", "schema-engine-cli"), ("query-engine", "query-engine")]:
        version = run(str((args.build_dir / (name + suffix)).resolve()), "--version")
        if version != f"{prefix} {revision}":
            raise RuntimeError(f"Wrong engine revision: {version}")

    # Node loads native addons only when the temporary filename ends in .node.
    with tempfile.TemporaryDirectory(prefix="prisma5-engine-verify-") as directory:
        addon = Path(directory) / library_name
        shutil.copyfile(args.build_dir / library, addon)
        metadata = json.loads(run("node", "-e", "console.log(JSON.stringify(require(process.argv[1]).version()))", str(addon)))
        if metadata["commit"] != revision:
            raise RuntimeError(f"Wrong query library revision: {metadata['commit']}")

    if not windows:
        for source_name, _ in files:
            dependencies = run("ldd", str((args.build_dir / source_name).resolve()))
            if "not found" in dependencies or "libssl.so.3 =>" not in dependencies:
                raise RuntimeError(f"Missing or incompatible OpenSSL dependencies: {source_name}\n{dependencies}")

    args.output_dir.mkdir(parents=True, exist_ok=True)
    for source_name, published_name in files:
        source = args.build_dir / source_name
        archive = args.output_dir / (published_name + ".gz")
        with source.open("rb") as raw, archive.open("wb") as output:
            with gzip.GzipFile(filename="", mode="wb", fileobj=output, compresslevel=9, mtime=0) as compressed:
                shutil.copyfileobj(raw, compressed)
        raw_hash = digest(source)
        decoded = hashlib.sha256()
        with gzip.open(archive, "rb") as stream:
            for chunk in iter(lambda: stream.read(1024 * 1024), b""):
                decoded.update(chunk)
        if decoded.hexdigest() != raw_hash:
            raise RuntimeError(f"Archive verification failed: {published_name}")
        (args.output_dir / (published_name + ".sha256")).write_text(f"{raw_hash}  {published_name}\n", encoding="ascii")
        (args.output_dir / (published_name + ".gz.sha256")).write_text(f"{digest(archive)}  {published_name}.gz\n", encoding="ascii")
        print(f"Verified {revision}/{args.platform}/{published_name}", flush=True)

    if os.environ.get("GITHUB_OUTPUT"):
        with open(os.environ["GITHUB_OUTPUT"], "a", encoding="utf-8") as output:
            output.write(f"revision={revision}\n")


if __name__ == "__main__":
    main()
