#!/usr/bin/env bash
# Build the ESP32 Arduino 3.1.3 SDK used by Controller uploads.
set -eo pipefail

if [[ $# -ne 1 ]]; then
  echo "Usage: $0 PROFILE_DIR" >&2
  exit 2
fi

profile=$(realpath -m "$1")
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
