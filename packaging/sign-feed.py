"""Sign Velopack metadata after checking every package hash."""
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile


def main(directory: Path, channel: str):
    feed = json.loads((directory / f"releases.{channel}.json").read_text())
    for asset in feed["Assets"]:
        name = asset["FileName"]
        if Path(name).name != name or asset["PackageId"] != "MSRP-Launcher":
            raise ValueError("Invalid asset name or channel")
        digest = hashlib.sha256((directory / name).read_bytes()).hexdigest()
        if digest.lower() != asset["SHA256"].lower():
            raise ValueError("Release package hash mismatch")
    payload = json.dumps({"channel": channel, "feed": feed}, separators=(",", ":"))
    pem = os.environ["MSRP_RELEASE_PRIVATE_KEY"]
    with tempfile.TemporaryDirectory() as temporary:
        key = Path(temporary) / "key.pem"
        key.write_text(pem)
        try:
            signature = subprocess.run(["openssl", "dgst", "-sha256", "-sign", str(key)],
                                       input=payload.encode(), capture_output=True, check=True).stdout.hex()
        finally:
            key.unlink(missing_ok=True)
    (directory / f"signed-{channel}.json").write_text(json.dumps({
        "payload": payload, "signature": signature}, separators=(",", ":")))


if __name__ == "__main__":
    main(Path(sys.argv[1]), sys.argv[2])
