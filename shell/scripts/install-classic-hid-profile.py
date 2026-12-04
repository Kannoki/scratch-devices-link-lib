"""Install the Arduino CLI core next to a prebuilt Windify ESP32 Classic HID SDK.

Two targets:

``--target classic``
    Install the profile into the SRC Kit's own Arduino profile directory
    (``<user-data>/arduino-profiles/windifySRCKit/esp32-classic-hid-3.1.3``).
    The SRC Kit ships this profile as its default toolchain, so the
    DualShock 4 works out of the box on a fresh install.

``--target generic``
    Install the profile into the directory given on the command line.
"""

import argparse
import json
from pathlib import Path
import subprocess

SRC_KIT_PROFILE_DIR = "arduino-profiles/windifySRCKit"
CLASSIC_HID_DIR = "esp32-classic-hid-3.1.3"

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("profile", type=Path, nargs="?", help="profile directory (generic target)")
parser.add_argument("--target", choices=("classic", "generic"), default="generic")
parser.add_argument("--user-data", type=Path, help="user data root (classic target)")
parser.add_argument("--arduino-cli", default="arduino-cli")
args = parser.parse_args()

if args.target == "classic":
    user_data = args.user_data
    if user_data is None:
        raise SystemExit("--target classic needs --user-data.")
    profile = user_data / SRC_KIT_PROFILE_DIR / CLASSIC_HID_DIR
else:
    if args.profile is None:
        raise SystemExit("the generic target needs a profile directory.")
    profile = args.profile

profile = profile.resolve()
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
print(f"Classic HID profile installed at {profile}")
if args.target == "generic":
    print("Set WINDIFY_ESP32_CLASSIC_HID_PROFILE to that directory.")
