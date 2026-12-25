#!/usr/bin/env python3
"""Build the signed-manifest input for a Friheim launcher payload release.

Usage:
  make_launcher_release.py VERSION BASE_URL ARTIFACT_DIR OUTPUT_JSON

ARTIFACT_DIR must contain rpatchur, friheim-fetch-data and mkpatch.
The manifest is pinned by size + SHA-256 (minimum hash). Sign the exact
output bytes outside any container/git, e.g. with the release key:
  openssl pkeyutl -sign -inkey release-key.pem -rawin \
      -in launcher-release.json -out launcher-release.json.sig.bin
  xxd -p -c 256 launcher-release.json.sig.bin > launcher-release.json.sig
Production BASE_URL must be HTTPS; loopback HTTP is local-test only.
"""
import hashlib
import json
import pathlib
import sys

ARTIFACTS = ["rpatchur", "friheim-fetch-data", "mkpatch"]


def main() -> int:
    if len(sys.argv) != 5:
        print(__doc__)
        return 2
    version, base_url, artifact_dir, output = sys.argv[1:5]
    base_url = base_url.rstrip("/")
    artifacts = []
    for name in ARTIFACTS:
        path = pathlib.Path(artifact_dir) / name
        data = path.read_bytes()
        artifacts.append(
            {
                "name": name,
                "url": f"{base_url}/{version}/{name}",
                "size": len(data),
                "sha256": hashlib.sha256(data).hexdigest(),
            }
        )
    manifest = {
        "name": "Friheim Launcher",
        "version": version,
        "channel": "stable",
        "min_bootstrap_version": "0.4.0",
        "artifacts": artifacts,
    }
    pathlib.Path(output).write_text(json.dumps(manifest, indent=2) + "\n")
    print(f"wrote {output} for launcher {version}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
