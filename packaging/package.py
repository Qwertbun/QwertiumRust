"""Build a portable archive for the current Rust host."""

import json
import os
from pathlib import Path
import plistlib
import shutil
import subprocess
import tarfile
import tempfile
from zipfile import ZIP_DEFLATED, ZipFile


def main():
    root = Path(__file__).resolve().parents[1]
    host = next(line.split(": ")[1] for line in subprocess.check_output(
        ["rustc", "-vV"], text=True
    ).splitlines() if line.startswith("host: "))
    metadata = json.loads(subprocess.check_output(
        ["cargo", "metadata", "--locked", "--no-deps", "--format-version=1"],
        cwd=root, text=True,
    ))
    package = next(p for p in metadata["packages"] if p["name"] == "msrp-launcher")
    version = package["version"]
    command = ["cargo", "build", "--release", "--locked", "--bin", "MSRP-Launcher",
               "--message-format=json-render-diagnostics"]
    result = subprocess.run(command, cwd=root, stdout=subprocess.PIPE, text=True, check=True)
    binary = next(Path(event["executable"]) for event in map(json.loads, result.stdout.splitlines())
                  if event.get("reason") == "compiler-artifact" and event.get("executable")
                  and event["target"]["name"] == "MSRP-Launcher")
    output = Path(metadata["target_directory"]) / "dist"
    output.mkdir(exist_ok=True)
    stem = f"MSRP-Launcher-{version}-{host}"
    with tempfile.TemporaryDirectory(dir=output) as temporary:
        staging = Path(temporary)
        payload = staging / stem
        payload.mkdir()
        if "apple-darwin" in host:
            contents = payload / "MSRP-Launcher.app" / "Contents"
            (contents / "MacOS").mkdir(parents=True)
            shutil.copy2(binary, contents / "MacOS" / "MSRP-Launcher")
            (contents / "Info.plist").write_bytes(plistlib.dumps(dict(
                CFBundleExecutable="MSRP-Launcher", CFBundleName="MSRP Launcher",
                CFBundleIdentifier="ru.mine-souls.msrp-launcher", CFBundlePackageType="APPL",
                CFBundleVersion=version, CFBundleShortVersionString=version,
            )))
        else:
            shutil.copy2(binary, payload / binary.name)
        if "windows" in host:
            archive = staging / (stem + ".zip")
            with ZipFile(archive, "w", ZIP_DEFLATED) as bundle:
                bundle.write(payload / binary.name, binary.name)
        else:
            archive = staging / (stem + ".tar.gz")
            with tarfile.open(archive, "w:gz") as bundle:
                bundle.add(payload, arcname=stem)
        os.replace(archive, output / archive.name)
        print(output / archive.name)


if __name__ == "__main__":
    main()
