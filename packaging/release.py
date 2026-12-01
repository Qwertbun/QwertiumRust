"""Create an installable Velopack release on a native runner."""
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile


def rename_windows_installer(output: Path, channel: str):
    installer, = output.glob("*-Setup.exe")
    name = "MSRP-Launcher-Setup.exe"
    destination = output / name
    if destination.exists():
        raise FileExistsError(destination)
    manifest = output / f"assets.{channel}.json"
    assets = json.loads(manifest.read_text(encoding="utf-8"))
    for asset in assets:
        if asset["RelativeFileName"] == installer.name:
            asset["RelativeFileName"] = name
    installer.rename(destination)
    manifest.write_text(json.dumps(assets, indent=2) + "\n", encoding="utf-8")


def main():
    root = Path(__file__).resolve().parents[1]
    private = os.environ.get("MSRP_RELEASE_PRIVATE_KEY", "")
    if "BEGIN PRIVATE KEY" not in private:
        raise ValueError("A release signing key is required")
    with tempfile.TemporaryDirectory() as temporary:
        key_file = Path(temporary) / "signing.pem"
        key_file.write_text(private)
        try:
            public = subprocess.check_output(
                ["openssl", "pkey", "-in", str(key_file), "-pubout"], text=True)
        finally:
            key_file.unlink(missing_ok=True)
    os.environ["MSRP_RELEASE_PUBLIC_KEY"] = public
    host = next(line.split(": ")[1] for line in subprocess.check_output(
        ["rustc", "-vV"], text=True).splitlines() if line.startswith("host: "))
    channel = "msrp-launcher-" + host
    meta = json.loads(subprocess.check_output(
        ["cargo", "metadata", "--no-deps", "--locked", "--format-version=1"], cwd=root))
    package = next(p for p in meta["packages"] if p["name"] == "msrp-launcher")
    version = package["version"]
    if os.environ.get("GITHUB_REF_TYPE") == "tag" and os.environ["GITHUB_REF_NAME"] != "v" + version:
        raise ValueError("Release tag must match Cargo package version")
    build = subprocess.run(["cargo", "build", "--locked", "--release", "--bin", "MSRP-Launcher",
                            "--message-format=json-render-diagnostics"], cwd=root, check=True,
                           text=True, stdout=subprocess.PIPE)
    binary = next(Path(e["executable"]) for e in map(json.loads, build.stdout.splitlines())
                  if e.get("executable") and e["target"]["name"] == "MSRP-Launcher")
    output_root = Path(os.environ.get("MSRP_RELEASE_OUTPUT_DIR", root / "target" / "releases"))
    output = output_root / channel / version
    output.mkdir(parents=True, exist_ok=True)
    if any(output.iterdir()):
        raise ValueError(f"Release destination must be empty: {output}")
    with tempfile.TemporaryDirectory() as tmp:
        shutil.copy2(binary, tmp)
        appearance = []
        if "windows" in host:
            appearance = ["--icon", str(root / "assets" / "app.ico"),
                          "--splashImage", str(root / "packaging" / "installer.gif"),
                          "--splashProgressColor", "#FF681F"]
        subprocess.run([os.environ.get("VPK", "vpk"), "pack", "--packId", "MSRP-Launcher",
                        "--packTitle", "MSRP Launcher", "--packVersion", version, "--packDir", tmp,
                        "--mainExe", binary.name, "--channel", channel, "--outputDir", str(output),
                        "--delta", "None", *appearance], check=True)
    if not (output / f"releases.{channel}.json").is_file():
        sys.exit("Velopack did not produce the expected channel")
    if "windows" in host:
        rename_windows_installer(output, channel)
    subprocess.run([sys.executable, str(root / "packaging" / "sign-feed.py"), str(output), channel], check=True)
    if "GITHUB_OUTPUT" in os.environ:
        with open(os.environ["GITHUB_OUTPUT"], "a", encoding="utf-8") as f:
            print(f"directory={output}", f"channel={channel}", sep="\n", file=f)
    print(output)


if __name__ == "__main__":
    main()
