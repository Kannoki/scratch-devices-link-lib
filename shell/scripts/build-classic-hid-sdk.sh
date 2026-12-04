#!/usr/bin/env bash
# Build the ESP32 Arduino 3.1.3 SDK used by Controller uploads.
#
# Two targets:
#
#   --target classic  the SRC Kit. The profile is installed inside the SRC
#                     Kit's own Arduino profile directory, so the board keeps
#                     its own toolchain, its own libraries and its own build
#                     cache, and a toolchain update of the shared profile
#                     cannot break it.
#
#   --target generic  any other board. The profile is installed into the
#                     directory given on the command line.
set -eo pipefail

usage() {
  cat >&2 <<'EOF'
Usage: $0 [--target classic|generic] [--user-data DIR] PROFILE_DIR

  --target classic   install the profile into the SRC Kit profile directory
                     (<user-data>/arduino-profiles/windifySRCKit/esp32-classic-hid-3.1.3).
                     PROFILE_DIR is then used as the scratch build directory.
  --target generic   install the profile into PROFILE_DIR (default).
  --user-data DIR    root of the user data directory used by --target classic.
EOF
}

target=generic
user_data=""
profile_arg=""

while [[ $# -gt 0 ]]; do
  case "$1" in
    --target)
      target="${2:-}"
      shift 2
      ;;
    --user-data)
      user_data="${2:-}"
      shift 2
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      if [[ -n "$profile_arg" ]]; then
        echo "Unexpected argument: $1" >&2
        usage
        exit 2
      fi
      profile_arg="$1"
      shift
      ;;
  esac
done

if [[ -z "$profile_arg" ]]; then
  usage
  exit 2
fi

case "$target" in
  classic|generic) ;;
  *)
    echo "Unknown target: $target" >&2
    usage
    exit 2
    ;;
esac

if [[ "$target" == "classic" ]]; then
  if [[ -z "$user_data" ]]; then
    user_data="${WINDY_USER_DATA:-}"
  fi
  if [[ -z "$user_data" ]]; then
    echo "--target classic needs --user-data (or WINDY_USER_DATA)." >&2
    exit 2
  fi
  profile=$(realpath -m "$user_data/arduino-profiles/windifySRCKit/esp32-classic-hid-3.1.3")
else
  profile=$(realpath -m "$profile_arg")
fi

if [[ -e "$profile/esp32" ]]; then
  echo "Choose a profile directory without an existing esp32 SDK." >&2
  exit 2
fi

scratch=$(mktemp -d)
echo "Building the Classic HID SDK in $scratch"
checkout_pinned() {
  git init --quiet "$2"
  git -C "$2" remote add origin "https://github.com/$1.git"
  git -C "$2" fetch --quiet --depth 1 origin "$3"
  git -C "$2" checkout --quiet --detach FETCH_HEAD
}

checkout_pinned espressif/esp32-arduino-lib-builder "$scratch/builder" 37d69cae6dd8bdbfa877528eb2f5076394b7fb6d
cd "$scratch/builder"
checkout_pinned espressif/arduino-esp32 components/arduino 4be3af4014e6caca0830ff48895ddcd58b7efeba
checkout_pinned hathach/tinyusb components/arduino_tinyusb/tinyusb 5afcfb7522c4fd8b50512cfb277d8a3ccdbc5453

export IDF_PATH="$scratch/esp-idf"
export IDF_TOOLS_PATH="$scratch/tools"
checkout_pinned espressif/esp-idf "$IDF_PATH" 489d7a2b3a90d0a744a85f533a386b9e7f8f4518
# The builder's PIO manifest step reads the IDF version from a named Git ref.
git -C "$IDF_PATH" branch windify-idf-v5.3.2 HEAD
git -C "$IDF_PATH" submodule update --init --recursive --depth 1 --jobs 6

"$IDF_PATH/install.sh" esp32
source "$IDF_PATH/export.sh"

printf '%s\n' CONFIG_BT_HID_ENABLED=y CONFIG_BT_HID_HOST_ENABLED=y >> configs/defconfig.esp32
# Match the SDK's original managed components where newer releases require a newer IDF.
sed -i '/^  espressif\/esp-tflite-micro:$/ { n; s/">=1\.2\.0"/"==1.3.3~1"/; }' main/idf_component.yml
sed -i '/^  espressif\/esp_matter:$/ { n; s/"\^1\.3\.0"/"==1.3.0"/; }' main/idf_component.yml
./build.sh -s -t esp32

sdk="$scratch/builder/out/tools/esp32-arduino-libs/esp32"
grep -qx CONFIG_BT_HID_HOST_ENABLED=y "$sdk/sdkconfig"
test -f "$sdk/lib/libbt.a"
mkdir -p "$profile"
cp -R "$sdk" "$profile/esp32"
echo "Classic HID SDK built at $profile/esp32"
