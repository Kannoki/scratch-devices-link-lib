"""Install the Arduino CLI core next to a prebuilt Windify ESP32 Classic HID SDK."""

import argparse
import json
from pathlib import Path
import subprocess

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("profile", type=Path)
parser.add_argument("--arduino-cli", default="arduino-cli")
args = parser.parse_args()
profile = args.profile.resolve()
sdk = profile / "esp32"
if not (sdk / "lib" / "libbt.a").is_file() or (
    "CONFIG_BT_HID_HOST_ENABLED=y"
    not in (sdk / "sdkconfig").read_text(encoding="utf-8").splitlines()
):
    parser.error("build the Classic HID SDK in the profile directory first")

config_path = profile / "arduino-cli.yaml"
config = {
    "board_manager": {
        "additional_urls": [
            "https://espressif.github.io/arduino-esp32/package_esp32_index.json",
        ],
    },
    "directories": {
        "data": str(profile / "arduino-data"),
        "user": str(profile / "arduino-user"),
    },
}
config_path.write_text(json.dumps(config, indent=2) + "\n", encoding="utf-8")
cli = [args.arduino_cli, "--config-file", str(config_path), "core"]
subprocess.run([*cli, "update-index"], check=True)
subprocess.run([*cli, "install", "esp32:esp32@3.1.3"], check=True)
print(f"Set WINDIFY_ESP32_CLASSIC_HID_PROFILE to {profile}")
